# 04-clob

Most on-chain Solana order books reach for custom `unsafe` red-black trees, an SBF heap allocator, or an off-chain crank to settle maker fills. This central limit order book runs across 4 static PDAs (program-owned addresses) with limit, post-only, IOC (immediate-or-cancel), FOK (fill-or-kill), 16-op batch requotes, and wallet-to-wallet swaps. It settles maker fills inline with zero `unsafe`, no heap allocator, lower mature-book rent than both Phoenix and Manifest, and 63 Verus proofs directly on the compiled matching logic.

## How it compares to Phoenix and Manifest

`04-clob` is a reference example built on a general-purpose storage library; [Phoenix](https://github.com/Ellipsis-Labs/phoenix-v1) (`6ae54af`) and [Manifest](https://github.com/CKS-Systems/manifest) (`5f4272e`) are audited mainnet venues with custom red-black trees. Rent uses Solana's standard formula `((bytes + 128) * 6,960) / 1e9` SOL including two 165-byte SPL Token vaults:

| Dimension | `04-clob` (Blubber `0.6.0`) | Phoenix v1 (`sokoban`) | Manifest (`hypertree`) |
| --- | --- | --- | --- |
| Core data structure | Three flat sorted `FlatMap` arrays across separate PDAs, best price at tail | Three fixed-size array red-black trees in one account | Three interleaved red-black trees + free list in one dynamic account |
| Bytes per order / seat | **64 B** order · **72 B** seat | 64 B order · 144 B + 128 B PDA seat | 80 B order · 80 B seat |
| Market creation rent | 0.046 SOL (4 PDAs + 2 vaults) | 0.596–12.000 SOL (12 fixed sizes) | **0.0073 SOL** (1 market + 2 vaults) |
| Rent at 2,048 orders/side, 128 seats | **1.899 SOL** exact (1.935 w/ spare) | 1.965 SOL (2.193 w/ `Seat` PDAs) | 2.360 SOL (w/ 2 spare blocks) |
| Rent at 10,000 orders/side, 1,000 seats | **9.420 SOL** exact (9.456 w/ spare) | Unsupported (max 4,096/side) | 11.701 SOL (w/ 2 spare blocks) |
| Live rent shrink | `ReclaimRent` trims idle tail in `O(1)` at 4 KiB spare [1] | Never shrinks while live | Collector `Defrag` rebuilds trees (`~750k–1.33M` CU) [2] |
| 10 MiB format ceiling | **163,839**/side + **145,634** seats | 4,096/side + 8,321 seats | 131,068 shared nodes |
| Accounts (`Swap` / `BatchUpdate`) | 9 / 6 (single-side) | 9 (5 w/ free funds) / 10 (two-side) | **8** / **3** (two-side non-global) |
| `unsafe` source tokens | **0** (`#![forbid(unsafe_code)]`) [3] | 1 in `phoenix-v1` + 29 in `sokoban` | 12 in `manifest` + 6 in `hypertree` [3] |
| SBF heap / formal proofs | **No heap** · **63 Verus** (`logic.rs`) [4] | SBF heap · Audits + fuzzing | SBF heap · Certora CI rules [4] |

- **Where `04-clob` wins:** At `64 B/order` and `72 B/seat` with zero tree pointers, it uses less rent than both venues once a book fills up, splits books and seats across separate 10 MiB PDAs, and reclaims idle tail rent without rebuilding trees. (In Manifest's mainnet census of 3,717 markets, free-list fragmentation alone held 15,809 blocks / `22.0%` of allocated nodes / `6.42 SOL`.) Putting best prices at the tail also makes a 10-fill sweep one flat `pop_last_n(10)` call regardless of depth.
- **Where Phoenix and Manifest win:** Manifest opens a market for `0.0073 SOL` and updates both sides in 3 accounts; red-black trees beat packed sorted arrays on random mid-book inserts and deep single cancels; both venues can evict abandoned empty seats while live; and both ship full mainnet features (event logs, order expiry, Token-2022, global liquidity, tickless pricing) omitted here to keep the example small and verifiable.

*[1] `ReclaimRent` reclaims free-tail fragmentation while live; abandoned empty seats are only evicted during permanent wind-down. [2] Manifest `Defrag` handles up to 65,536 blocks and ~2,000 surviving seats. [3] Source tokens in program + data-structure crates (excluding Pinocchio runtime, tests, Certora mocks, and off-chain `jupiter_account.rs`). [4] `04-clob` handlers/PDAs/CPIs sit outside Verus; Manifest notes `hypertree`, processor, and most defrag Certora rules are blocked on SBF v3.*

## Four-PDA layout & best-at-tail keys

Every mutable map is the sole variable field of its own PDA (`BOOK_SPARE_BYTES = 2,048`, `SEAT_SPARE_BYTES = 1,024` at creation to cut resize churn):

```text
                  +------------------------------------------------------------------+
                  | MarketHeader PDA  ["market", authority, base, quote, params]     |
                  | 254 B fixed prefix (config, vaults, next_seq, totals)            |
                  | + trailing variable label: Str                                   |
                  +--------+-----------------+-----------------+-----------------+---+
                           |                 |                 |                 |
                           v                 v                 v                 v
                +------------------+ +------------------+ +------------------+ +------------------+
                | BidsBook PDA     | | AsksBook PDA     | | Seats PDA        | | SPL Token Vaults |
                | ["bids", market] | | ["asks", market] | | ["seats",market] | | Standard ATAs    |
                | FlatMap<u128,    | | FlatMap<u128,    | | FlatMap<Address, | | owner = market   |
                |  OrderSlot>      | |  OrderSlot>      | |  SeatBalance>    | | base + quote     |
                | Best at tail     | | Best at tail     | | In-place edit    | | CreateIdempotent |
                +------------------+ +------------------+ +------------------+ +------------------+
```

Blubber maps sort keys ascending, so encoding the best price and earliest sequence at the **tail** turns BBO (best bid/ask) reads into `last_key_value()` and multi-fill sweeps into `O(1)` tail pops (`pop_last_n`):
- **Bid key:** `((price_ticks as u128) << 64) | ((u64::MAX - seq) as u128)` (higher price, earlier `seq` -> tail)
- **Ask key:** `(((u64::MAX - price_ticks) as u128) << 64) | ((u64::MAX - seq) as u128)` (lower price, earlier `seq` -> tail)

## Why it's built this way

- **Inline multi-seat settlement with zero heap:** `PlaceOrder` matches up to 16 fills off the opposite tail, settles maker and taker seats in one pass using `get_disjoint_mut`, and drops any remainder that would still cross after hitting `max_fills` so the book can never become crossed. `next_seq` starts at `1` and only advances when a resting order actually posts.
- **Atomic 16-op market-maker requotes & crankless `Swap`:** `BatchUpdate` runs single-pass `remove_sorted` (strictly ascending keys, up to 16 cancels) and `extend_sorted` (up to 16 maker-only posts) in one book edit, using `Grow::None` whenever `post_len <= cancel_len`. Retail/aggregator takers use `Swap` to trade wallet-to-wallet inside `cpi_locked` (reentrancy-locked cross-program call) without opening a `Seats` entry.
- **Dust, overflow & per-seat order guards:** Rejects asks where `quote_atoms + taker_fee` overflows `u64`, rejects tiny bids whose single-lot quote value is eaten by fees, caps every seat at `128` resting orders, and aborts on self-trades when requested.
- **Pause never traps user funds:** `SetPaused(true)` halts new orders, deposits and swaps while leaving `CancelOrder`, cancel-only `BatchUpdate`, `Withdraw`, and `CloseSeat` open. Authority eviction only removes *empty* seats while paused and permanently latches `closing = true` so the authority can't bounce pause to harvest pooled rent.
- **4 KiB minimum spare threshold on shrink:** `ReclaimRent` only trims a book or seats PDA once idle spare bytes reach `4,096 B`, preventing resize thrashing while returning freed rent to `recipient`.
- **Zero-decode client & indexer reads:** `bidsBookKit.viewUnchecked(raw)` / `asksBookKit.viewUnchecked(raw)` run `O(log N)` key lookups straight on raw account bytes (still verifying owner, non-executable status, and the 16-byte header; use `.view(raw)` when you want full-account validation first), `marketHeaderKit.fetchFixedPrefix` skips trailing labels, and [`indexer/src/lib.rs`](indexer/src/lib.rs) decodes accounts for Rust pipelines.

## Instructions

| Instruction | What it does |
| --- | --- |
| `0` `CreateMarket` | Creates the 4 PDAs with initial spare bytes and creates both SPL Token vault ATAs (standard token accounts) via `CreateIdempotent` (safe even if pre-created). |
| `1` `OpenSeat` | Adds a zeroed `SeatBalance` entry for `trader` in `Seats`. |
| `2` `Deposit` | Transfers base and/or quote tokens into vaults inside `cpi_locked` and credits free seat balances. |
| `3` `Withdraw` | Debits free seat balances and transfers tokens out inside `cpi_locked` (stays open while paused). |
| `4` `PlaceOrder` | Matches up to 16 fills (`Limit`, `PostOnly`, `IOC`, `FOK`), settles seats inline via `get_disjoint_mut`, and posts any non-crossing remainder. |
| `5` `CancelOrder` | Checks maker ownership, removes the resting order, and unlocks funds (stays open while paused). |
| `6` `BatchUpdate` | Atomic maker-only requote: up to 16 sorted cancels + 16 sorted posts in one edit (cancel-only allowed while paused). |
| `7` `Swap` | Wallet-to-wallet IOC swap inside `cpi_locked` with `max_in_atoms` and `min_out_atoms > 0` slippage guards; no seat needed. |
| `8` `ReclaimRent` | Shrinks `BidsBook`, `AsksBook`, or `Seats` once spare bytes reach `4,096 B` and refunds rent to `recipient`. |
| `9` `CloseSeat` | Removes an empty seat (self-close any time; paused authority eviction latches `closing = true`). |
| `10` `WithdrawFees` | Transfers accrued quote fees inside `cpi_locked` to any authority-owned quote token account. |
| `11` `SetPaused` | Toggles `paused` (unpausing is blocked once `closing` is latched). |
| `12` `CloseMarket` | Requires zero orders, seats, custody and fees; sweeps unsolicited vault dust, closes both vaults and all 4 PDAs. |

## Formal proofs, Rust indexer & CU benchmarks

- **Verus (`63` verified, `--no-cheating`):** Runs directly on [`src/logic.rs`](src/logic.rs) (the exact Rust compiled into the `.so` binary) proving price-time key round-trips and tail ordering, zero rounding drift across partial fills, ceiling fee bounds, `128`-order cap, ask overflow and dust-bid guards, base/quote/fee custody conservation across every fill/swap/cancel path, and close/shrink rules. Entrypoints, PDAs and CPIs are tested in Mollusk and LiteSVM.
- **CU (Solana compute cost) benchmarks:** Reproduce live SBF v3 CU numbers at `N = 500`, `2,048`, and `10,000` resting orders per side with:
  `SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-clob --features sbf-tests sbf_v3_clob_cu_benchmarks -- --nocapture`

## Run the checks

```bash
cargo test -p blubber-example-clob -p blubber-example-clob-indexer
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-clob --features sbf-tests
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/clob
verus --crate-type=lib --no-cheating examples/04-clob/src/logic.rs
```
