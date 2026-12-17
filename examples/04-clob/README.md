# 04-clob

Crankless central limit order book built with Pinocchio and Blubber v0.5.0 on `@solana/kit`.

The program forbids `unsafe` (`#![forbid(unsafe_code)]`), runs without a heap allocator (`no_allocator!()`), settles maker fills inline with no crank or event queue, and verifies its matching, fee, key-ordering and custody logic directly in Rust with Verus (`--no-cheating`).

## Four-PDA layout

Every mutable collection sits as the sole variable-width field of its own static PDA. That layout keeps `pop_last_n`, single-open batch cancels/inserts, and in-place `SliceFixedMapMut` edits (`get_mut` and `get_disjoint_mut`) fast with zero heap allocation. Each book and seat PDA also starts with pre-reserved spare capacity (`BOOK_SPARE_BYTES = 2,048`, `SEAT_SPARE_BYTES = 1,024`) to cut down byte movement and realloc churn.

```text
                 +-------------------------------------------------------------------+
                 | MarketHeader PDA                                                  |
                 | seeds: ["market", authority, base_mint, quote_mint, params_seed]  |
                 | fixed prefix (250 B): config, bumps, vaults,                      |
                 |   lot, tick, fee, next_seq, totals                                |
                 | trailing variable field: label (Str)                              |
                 +------+------------+------------+------------+---------------------+
                        |            |            |            |
          +-------------+            |            |            +-------------+
          |                          |            |                          |
          v                          v            v                          v
+------------------+    +------------------+ +------------------+ +--------------------+
| BidsBook PDA     |    | AsksBook PDA     | | Seats PDA        | | SPL Token Vaults   |
| ["bids", market] |    | ["asks", market] | | ["seats",market] | | Canonical ATAs     |
| Map<u128,        |    | Map<u128,        | | Map<Address,     | | owner = market PDA |
|   OrderSlot>     |    |   OrderSlot>     | |   SeatBalance>   | | - base_vault       |
| Best bid at tail |    | Best ask at tail | | Settled in place | | - quote_vault      |
+------------------+    +------------------+ +------------------+ +--------------------+
```

### Price-time key encoding

Blubber maps store entries in ascending key order, so placing the best price and earliest sequence at the tail turns top-of-book sweeps into O(1) tail pops (`pop_last_n`) and O(1) BBO reads (`.last()` in TypeScript and `last_key_value()` in Rust):

- **Bid key (`BidsBook`)** - `((price_ticks as u128) << 64) | ((u64::MAX - seq) as u128)`
  - Higher `price_ticks` and smaller `seq` produce a larger `u128` key at the tail.
- **Ask key (`AsksBook`)** - `(((u64::MAX - price_ticks) as u128) << 64) | ((u64::MAX - seq) as u128)`
  - Lower `price_ticks` and smaller `seq` produce a larger `u128` key at the tail.

`ts/client.ts` exports `encodeBidKey`, `decodeBidKey`, `encodeAskKey`, and `decodeAskKey` matching `src/logic.rs` bit-for-bit.

## Tasks and traps

| Task | Trap to avoid | Correct behaviour |
| --- | --- | --- |
| Compute order key after `PlaceOrder` or `BatchUpdate` | Assuming `next_seq` starts at `0` or advances on IOC or filled orders | `next_seq` is initialised to `1` in `CreateMarket` and only increments when a resting order is posted (`post_lots > 0`). |
| Place a crossing `Limit` order across more than `max_fills` resting orders | Expecting the unfilled remainder to rest across unconsumed opposite orders | When a `Limit` order hits `max_fills` while resting opposite liquidity still crosses, the remainder is truncated instead of posted so the book can never become crossed. |
| Post dust or extreme-notional orders | Submitting tiny bids consumed by fees or asks whose quote notional plus fee overflows `u64` | `plan_lock_order` rejects asks where `quote_atoms + taker_fee` overflows `u64` and rejects bids whose quote notional is fully consumed by `taker_fee`. |
| Post many resting orders from one seat | Exceeding the per-seat open-order cap | Each seat is capped at `MAX_OPEN_ORDERS_PER_SEAT = 128` simultaneous resting orders; exceeding it fails with `MaxOpenOrdersExceeded` (`0x4013`). |
| Cancel multiple orders in `BatchUpdate` | Passing `cancelKeys` unsorted or with duplicates | `cancelKeys` must be strictly ascending `u128` keys (at most `MAX_BATCH_OPS = 16`); unsorted keys fail with `InvalidBatch` (`0x4010`). |
| Requote near the spread with `BatchUpdate` | Expecting `BatchUpdate` to cross and fill resting orders | `BatchUpdate` is PostOnly; any posted price crossing the opposite BBO aborts with `PostOnlyWouldCross` (`0x400A`). A net-zero or net-shrinking batch (`post_len <= cancel_len`) uses `Grow::None` with zero growth headroom. |
| Execute a one-shot taker trade | Opening a `Seats` entry for an aggregator or retail wallet | Use `Swap` (opcode `7`): settles directly against the SPL vaults with no seat entry, enforces both `max_in_atoms` and `min_out_atoms > 0`, and aborts on self-trade. |
| Pause the market in an emergency | Assuming `SetPaused(true)` freezes user withdrawals or batch cancels | Pausing blocks `OpenSeat`, `Deposit`, `PlaceOrder`, `Swap`, and any `BatchUpdate` with `post_len > 0`. `CancelOrder`, cancel-only `BatchUpdate` (`post_len == 0`), `Withdraw`, and `CloseSeat` stay open so trader funds are never trapped. Evicting another user's empty seat while paused permanently latches `closing = true` and blocks `SetPaused(false)`. |
| Shrink sparse book or seat accounts | Calling `ReclaimRent` before spare capacity reaches 4,096 bytes | `ReclaimRent` enforces strict rent hysteresis (`spare >= 4,096` bytes, no override flag) and returns `BelowReclaimThreshold` (`0x4011`) below threshold. Growth rent paid into the shared book and seat PDAs is pooled and reclaimed to `recipient` instead of refunded per user. |
| Collect accrued taker fees | Passing a third-party quote token account to `WithdrawFees` | `fee_destination_ata` must be an SPL Token account for `quote_mint` owned by `market.authority` (any authority-owned SPL Token account for `quote_mint` works, not only the canonical ATA). |
| Close a market | Calling `CloseMarket` while seats, orders, custody totals, or fees remain | The authority can evict only empty seats (`base_free == 0 && base_locked == 0 && quote_free == 0 && quote_locked == 0 && open_orders == 0`) while paused, which permanently latches `closing = true`. It never cancels or seizes non-empty user orders or balances, so non-empty seats stay withdrawable by their owners (operators should size `base_lot_size` and `quote_lot_size` to price out dust spam). Once all fees are withdrawn and all seats are closed, `CloseMarket` sweeps any unsolicited vault dust above 0 to `authority`'s SPL Token accounts for `base_mint` and `quote_mint` (any authority-owned SPL Token account for the mint works, not only the canonical ATA; each destination is validated only when its vault holds dust above 0), closes both SPL Token vaults, and closes all four Blubber PDAs. |
| Read BBO or one order off-chain | Decoding the entire `BidsBook` or `AsksBook` to inspect one key | Use `viewBlubberAccount` (`blubber-client/kit`) for RPC and SVM accounts to get O(1) `.last()` BBO reads and O(log N) `MapView.get(orderKey)` lookups on raw wire bytes. Raw `viewAccount` (`blubber-client/view`) skips `account.owner` and `!account.executable` checks, so callers must verify both before calling it. |
| Poll market config and counters | Fetching trailing `label` bytes on every RPC poll | Use `fetchAllMarketHeaderFixedPrefixes` or `fetchProgramMarketHeaderFixedPrefixes` to stream fixed-prefix fields via RPC `dataSlice`. |

## Instructions

| Opcode | Name | Signers | Key accounts | Behaviour |
| --- | --- | --- | --- | --- |
| `0` | `CreateMarket` | `authority`, `payer` | `market`, `bids`, `asks`, `seats`, mints, vault ATAs, System, Token, ATA | Initialises the four PDAs with spare headroom and creates canonical SPL vaults via `CreateIdempotent`. |
| `1` | `OpenSeat` | `trader` | `market`, `seats`, `trader`, System | Inserts a zeroed `SeatBalance` for `trader` in `Seats` (`Grow::Spare`). |
| `2` | `Deposit` | `trader` | `market`, `seats`, `trader`, trader token accounts, vault ATAs, Token | Transfers base or quote SPL tokens (or both) into vaults and credits free seat balances. |
| `3` | `Withdraw` | `trader` | `market`, `seats`, `trader`, trader token accounts, vault ATAs, Token | Debits free seat balances and transfers base or quote SPL tokens (or both) from vaults (allowed while paused). |
| `4` | `PlaceOrder` | `trader` | `market`, `bids`, `asks`, `seats`, `trader`, System | Matches up to 16 fills against the opposite book tail (`Limit`, `PostOnly`, `ImmediateOrCancel`, `FillOrKill`), settles seats in one pass, and posts any non-crossing remainder (the remainder never rests across unconsumed opposite liquidity). |
| `5` | `CancelOrder` | `trader` | `market`, `book`, `seats`, `trader` | Removes one resting order in a single search via `orders.remove_if` and unlocks locked funds (allowed while paused). |
| `6` | `BatchUpdate` | `trader` | `market`, `own_book`, `opposite_book`, `seats`, `trader`, System | Atomic PostOnly market-maker requote: single-pass `remove_sorted` (up to 16 cancels) and single-pass `extend_sorted` (up to 16 posts) in one book edit. Cancel-only batches (`post_len == 0`) are allowed while paused, and net-zero or net-shrinking batches (`post_len <= cancel_len`) use `Grow::None`. |
| `7` | `Swap` | `taker` | `market`, `opposite_book`, `seats`, `taker`, taker token accounts, vault ATAs, Token | Crankless wallet-to-wallet IOC swap with two-sided slippage guard (`max_in_atoms` and `min_out_atoms > 0`); requires no `Seats` entry for the taker. |
| `8` | `ReclaimRent` | `authority` | `market`, `target`, `authority`, `recipient` | Calls `pinocchio::trim` on `BidsBook`, `AsksBook`, or `Seats` once spare bytes reach 4,096 B and refunds freed rent lamports to `recipient`. |
| `9` | `CloseSeat` | `signer` (`seat_owner` or paused `authority`) | `market`, `seats`, `signer` | Removes a zero-balance, zero-open-order seat from `Seats` (self-close allowed any time; authority eviction of abandoned empty seats allowed while paused and permanently latches `closing = true`). |
| `10` | `WithdrawFees` | `authority` | `market`, `authority`, `quote_vault`, `fee_destination_ata`, Token | Transfers accrued `collected_quote_fees` from `quote_vault` to any SPL Token account for `quote_mint` owned by `authority` (not only the canonical ATA). |
| `11` | `SetPaused` | `authority` | `market`, `authority` | Toggles `paused` in `MarketHeader` (unpausing is blocked once `closing` is latched). |
| `12` | `CloseMarket` | `authority` | `market`, `bids`, `asks`, `seats`, `base_vault`, `quote_vault`, `authority_base_ata`, `authority_quote_ata`, `authority`, `recipient`, Token | Verifies zero orders, seats, fees and custody totals, sweeps any unsolicited vault dust above 0 to `authority`'s SPL Token accounts for `base_mint` and `quote_mint` (any authority-owned SPL Token account for the mint works, not only the canonical ATA), closes both SPL Token vaults, closes all four Blubber PDAs, and refunds rent to `recipient`. |

### Custom error codes (`ClobError`)

Disjoint from Blubber's `0xB101..=0xB122`:

- `0x4001` `Paused`, `0x4002` `SameMint`, `0x4003` `InvalidFeeBps`, `0x4004` `ZeroAmount`, `0x4005` `ZeroPrice`, `0x4006` `InsufficientFunds`
- `0x4007` `SeatAlreadyExists`, `0x4008` `SeatNotFound`, `0x4009` `OrderNotFound`, `0x400A` `PostOnlyWouldCross`, `0x400B` `FokUnfilled`, `0x400C` `SelfTradeAborted`
- `0x400D` `SlippageExceeded`, `0x400E` `OpenOrdersRemaining`, `0x400F` `MarketNotEmpty`, `0x4010` `InvalidBatch`, `0x4011` `BelowReclaimThreshold`, `0x4012` `InvalidMint`, `0x4013` `MaxOpenOrdersExceeded`

## What Verus checks

`examples/04-clob/src/logic.rs` is compiled directly into the SBF `.so` binary and verified directly with Verus (`--no-cheating`, no separate proof model, no `assume` or `admit`):

- **Price-time key ordering (`encode_bid_key`, `decode_bid_key`, `encode_ask_key`, `decode_ask_key`, `bid_key_price_time_order`, `ask_key_price_time_order`)** - exact round-trip bit layout and strict tail priority for higher bid prices, lower ask prices, and earlier sequence numbers.
- **Exact lot and fee arithmetic (`base_atoms`, `quote_atoms`, `quote_atoms_additive`, `compute_taker_fee`)** - zero rounding drift across partial fills (`quote_atoms(a + b) == quote_atoms(a) + quote_atoms(b)`), ceiling taker fee bounded by `0 <= fee <= quote`, and checked `u64` overflow handling.
- **Custody conservation (`plan_deposit`, `plan_withdraw`, `plan_lock_order`, `plan_unlock_cancel`, `plan_fill_distinct`, `plan_fill_self_trade`, `plan_wallet_swap_fill`)** - exact conservation of base and quote atoms across maker and taker seats, market custody totals, and accrued fees, plus `open_orders` count preservation, `MAX_OPEN_ORDERS_PER_SEAT = 128` enforcement, ask `quote_atoms + taker_fee` overflow rejection, and dust-bid fee rejection.
- **Lifecycle and rent guards (`check_seat_closeable`, `should_reclaim_rent`, `verify_full_clob_lifecycle_conservation`)** - seats close if and only if all balances and open orders are zero, rent hysteresis matches the 4,096-byte threshold, and an end-to-end deposit -> lock -> partial fill -> cancel sequence conserves both vaults identically.

Runtime wiring outside Verus (entrypoints, PDA derivations, SPL Token CPIs, rent top-ups, and SBF stack bounds) is checked by `scripts/sbf-stack-check.sh`, Mollusk tests, and the LiteSVM TypeScript suite.

## TypeScript SDK and zero-decode wire views

- `ts/schema.ts`: generated by `blubber-codegen` with `.assertContract(...)` guards on `MarketHeader`, `BidsBook`, `AsksBook`, `Seats`, and `AccountsRegistry`.
- `ts/client.ts`: `@solana/kit` PDA helpers (`findMarketPda`, `findBidsPda`, `findAsksPda`, `findSeatsPda`, `findAta`), bit-exact key encoders (`encodeBidKey`, `decodeBidKey`, `encodeAskKey`, `decodeAskKey`), and typed builders for all 13 instructions.
- `ts/e2e.test.ts`: off-chain codec and key tests plus a live LiteSVM lifecycle test that exercises all 13 instructions, `viewBlubberAccount` and `viewAccount` raw-wire `MapView.get(orderKey)` and `.last()` lookups, and `fetchAllMarketHeaderFixedPrefixes`.

## SBF v3 compute unit benchmarks

Measured against the compiled `blubber_example_clob.so` (`v3` target, 0 stack-frame warnings and max stack frame within the 3,840-byte gate) via `tests/mollusk.rs::sbf_v3_clob_cu_benchmarks` at `N = 500`, `2,048`, and `10,000` resting orders per side (with pre-reserved `BOOK_SPARE_BYTES` headroom, plus 8 KiB spare for `ReclaimRent`):

| Operation | N = 500 CU | N = 2,048 CU | N = 10,000 CU |
| --- | ---: | ---: | ---: |
| `OpenSeat` | 1,744 | 1,744 | 1,744 |
| `Deposit` (single-leg quote, incl. SPL CPI) | 7,930 | 7,930 | 7,930 |
| `Withdraw` (single-leg quote, incl. SPL CPI) | 7,966 | 7,966 | 7,966 |
| `PlaceOrder` Limit BBO (tail append) | 3,499 | 3,559 | 3,599 |
| `PlaceOrder` Limit Mid (mid-book insert) | 4,139 | 5,805 | 14,104 |
| `CancelOrder` BBO (`orders.remove_if`) | 2,402 | 2,462 | 2,502 |
| `CancelOrder` Mid (`orders.remove_if`) | 2,776 | 4,092 | 10,766 |
| `PlaceOrder` IOC 1-fill | 3,586 | 3,586 | 3,586 |
| `PlaceOrder` IOC 10-fill BBO sweep (`pop_last_n(10)`) | 12,159 | 12,159 | 12,159 |
| `Swap` wallet-to-wallet 1-fill (incl. 2 SPL Token CPIs) | 11,550 | 11,550 | 11,550 |
| `BatchUpdate` 10-cancel + 10-post at BBO (`remove_sorted` + `extend_sorted`) | 24,252 | 25,151 | 26,412 |
| `BatchUpdate` 10-cancel + 10-post spread (`remove_sorted` + `extend_sorted`) | 31,326 | 40,638 | 71,068 |
| `ReclaimRent` (`pinocchio::trim`, 8 KiB reclaimed) | 894 | 894 | 894 |

## How 04-clob compares to Phoenix and Manifest

`04-clob` is a reference example built on a general-purpose storage crate. [Phoenix](https://github.com/Ellipsis-Labs/phoenix-v1) (commit `6ae54af`, pinning `lib-sokoban` `0.3.0`; [`sokoban`](https://github.com/Ellipsis-Labs/sokoban) inspected at `f8ecce2`, `0.3.3`) and [Manifest](https://github.com/CKS-Systems/manifest) (commit `5f4272e`) are audited mainnet venues with bespoke red-black trees.

Rent figures in the table use Solana's standard formula `((bytes + 128) * 6,960) / 1e9` SOL per account and include two 165-byte SPL Token vaults.

| Dimension | `04-clob` (Blubber v0.5.0) | Phoenix v1 (`sokoban`) | Manifest (`hypertree`) |
| --- | --- | --- | --- |
| Core data structure | Three flat sorted `blubber::Map` arrays across separate PDAs (`BidsBook`, `AsksBook`, `Seats`), best price at tail | Three fixed-capacity array-backed red-black trees inside one market account | Three interleaved red-black trees and a free list sharing 80-byte blocks inside one dynamic market account |
| Bytes per resting order | 64 B (16 B key + 48 B `OrderSlot`) | 64 B (16 B tree registers + 16 B key + 32 B order) | 80 B (16 B `RBNode` + 64 B `RestingOrder`) |
| Bytes per seat | 72 B (32 B `Address` + 40 B `SeatBalance`) | 144 B inline + 128 B external `Seat` PDA | 80 B (16 B `RBNode` + 64 B `ClaimedSeat`) |
| Market creation rent | 0.046 SOL (8 B label, default spare headroom, 4 PDAs + 2 vaults) | 0.596 to 12.000 SOL across 12 fixed `(bids, asks, seats)` sizes | 0.0073 SOL (336 B market + 2 vaults) |
| Rent at N = 2,048 orders per side, 128 seats | 1.899 SOL exact (1.935 SOL with spare) | 1.965 SOL market + vaults (2.193 SOL with 128 `Seat` PDAs) | 2.360 SOL (with 2 spare blocks) |
| Rent at N = 10,000 orders per side, 1,000 seats | 9.420 SOL exact (9.456 SOL with spare) | Unsupported (hardcoded max is 4,096 per side) | 11.701 SOL (with 2 spare blocks) |
| Shrinking live accounts | `ReclaimRent` (`pinocchio::trim`) trims freed tail spare in 894 CU once spare reaches 4,096 B (does not evict abandoned empty seats while live) | Never shrinks while live (`realloc(0)` only after tombstoning) | Collector-only `Defrag` evicts empty seats, compacts and rebuilds trees (~750,000 to ~1,330,000 CU on large markets of 2,202 to 6,402 blocks; capped at 65,536 blocks and ~2,000 surviving seats) |
| Byte-format ceiling (10 MiB per account) | 163,839 orders per side + 145,634 seats across 3 PDAs | 4,096 bids + 4,096 asks + 8,321 seats (hardcoded) | 131,068 shared nodes across bids, asks and seats |
| Accounts for `Swap` and batch update | 9 for `Swap`, 6 for single-side `BatchUpdate` (cancel + post) | 9 for `Swap` (5 with free funds), 10 for two-side `PlaceMultiplePostOnlyOrders` (5 with free funds; cancels are separate) | 8 for `Swap`, 3 for two-side non-global `BatchUpdate` (cancel + post) |
| `unsafe` syntax tokens | 0 in `04-clob`, `pinocchio-guard` and Blubber crates (`#![forbid(unsafe_code)]`; Pinocchio runtime excluded) | 1 in `phoenix-v1` + 29 in `sokoban` (8 in `RedBlackTree` and `NodeAllocator`) | 12 in on-chain `manifest` core (+ 6 in off-chain `jupiter_account.rs`; excludes tests and Certora mocks) + 6 non-test (7 total) in `hypertree` |
| SBF heap allocator | None (`no_allocator!()`) | Uses SBF heap | Uses SBF heap |
| Formal verification | Verus (`--no-cheating`) directly on `src/logic.rs` (handlers, PDA checks and SPL CPIs sit outside Verus), plus Blubber core's Verus and Kani suites | None (external audits and fuzzing) | Certora Solana Prover gates core matching, balance, reverse-order, global-order and seat-integrity rules in CI (`docs/market-defrag.md` notes `hypertree`, processor and most defrag rules are blocked on SBPF v3) |

### Where 04-clob's layout wins

At 64 bytes per order and 72 bytes per seat with zero tree pointers, `04-clob` uses less rent than both Phoenix and Manifest once a book fills up (`1.899` to `1.935` SOL at 2,048 orders per side and 128 seats; `9.420` to `9.456` SOL at 10,000 orders per side and 1,000 seats). Splitting `BidsBook`, `AsksBook` and `Seats` into separate 10 MiB PDAs also pushes the byte-format ceiling to 163,839 orders per side and 145,634 seats, compared with 131,068 shared nodes in Manifest and 4,096 per side in Phoenix.

Because entries stay packed with no internal node indices to rewrite, `ReclaimRent` trims idle tail capacity in 894 CU. In Manifest's mainnet rent census across 3,717 markets (priced at the observed 5,080 lamports per byte live Rent sysvar rate), free-list fragmentation alone accounted for 15,809 free blocks (22.0% of allocated nodes, 6.42 SOL), alongside 28,422 abandoned empty seats (11.55 SOL) and 10.82 SOL in pre-existing excess lamports. `ReclaimRent` eliminates free-list fragmentation on live markets cheaply, while empty-seat eviction in `04-clob` only runs during permanent market wind-down.

On the execution path, putting the best bid and best ask at the tail turns a 10-fill BBO sweep into a single `pop_last_n(10)` call (`12,159 CU` flat from `N = 500` to `10,000`). The program, `pinocchio-guard`, and Blubber crates compile with `#![forbid(unsafe_code)]` and `no_allocator!()`.

### Where Phoenix and Manifest win

- **Upfront creation rent and account count** - Manifest opens a market in 666 bytes (`0.0073 SOL`) and updates both sides in a 3-account non-global `BatchUpdate`. `04-clob` opens 4 PDAs (`0.046 SOL` with default spare headroom), updates one side per 6-account `BatchUpdate`, and passes 9 accounts to `Swap`.
- **Random and deep-book writes** - Red-black trees already beat packed sorted arrays on mid-map inserts and single removals at `N = 1,000` (see `COMPARE.md` below), and Manifest adds O(1) index hints on cancels. Blubber shifts trailing bytes through its Verus-proved chunked mover (`move_bytes`), so single mid-book writes stay modest through `N = 10,000` (`PlaceOrder` Mid is `14,104 CU`; `CancelOrder` Mid is `10,766 CU`) and single-pass `remove_sorted` + `extend_sorted` keeps a 20-op spread `BatchUpdate` at `71,068 CU` at `N = 10,000`, scaling linearly as book depth grows.
- **Live empty-seat cleanup** - Manifest's `Defrag` and Phoenix's `EvictSeat` can clear abandoned empty seats while a market stays open. `04-clob` only lets the authority evict empty seats after latching `closing = true`.
- **Production venue features** - Phoenix ships self-CPI event logging (`EventRecorder`), seat approval and governance, tail order eviction when a fixed book fills, and order expiry. Manifest ships zero protocol fees, Token-2022 support, global cross-market liquidity, reverse orders, tickless pricing, and order expiry. `04-clob` omits these so the example stays small and directly verifiable.

Neither Phoenix nor Manifest publishes a matching Mollusk SBF v3 table for full CLOB instructions, so end-to-end instruction CU numbers are not placed side by side here. For a direct SBF v3 benchmark of the underlying map engines (`blubber`, `hypertree` and `sokoban`), see [Blubber's `benchmarks/COMPARE.md`](https://github.com/moshthepitt/blubber/blob/main/benchmarks/COMPARE.md).

## Run the checks

```bash
# Schema contract check, host tests, and indexer tests
cargo run -p xtask -- codegen --check
cargo test -p blubber-example-clob -p blubber-example-clob-indexer --locked

# SBF v3 build, 3,840-byte stack check, and Mollusk SBF, exploit and CU suite
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-clob --features sbf-tests --locked

# TypeScript typecheck and live LiteSVM E2E
npm run typecheck --workspace=@blubber-examples/clob
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/clob

# Verus formal verification of src/logic.rs (needs Rust 1.99.1)
verus --crate-type=lib --no-cheating examples/04-clob/src/logic.rs
```
