# 04-clob

Crankless central limit order book built with Pinocchio and Blubber v0.4.1 on `@solana/kit`.

The program forbids `unsafe` (`#![forbid(unsafe_code)]`), runs without a heap allocator (`no_allocator!()`), settles maker fills inline with no crank or event queue, and verifies its matching, fee, key-ordering and custody logic directly in Rust with Verus (`--no-cheating`).

## Four-PDA layout

Every mutable collection sits as the sole variable-width field of its own static PDA. That layout triggers Blubber v0.4.1's `Offset::Tail` fast paths (`pop_last_n`, `extend_sorted`, `remove_sorted`, and in-place `FixedMapMut` edits through `get_mut` and `get_two_mut`). Each book and seat PDA also starts with pre-reserved spare capacity (`BOOK_SPARE_BYTES = 2,048`, `SEAT_SPARE_BYTES = 1,024`) to cut down byte movement and realloc churn.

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

Blubber maps store entries in ascending key order, so placing the best price and earliest sequence at the tail turns top-of-book sweeps into O(1) tail pops (`pop_last_n`) and O(1) BBO reads (`.last()` in TypeScript and `try_last_key_value()` in Rust):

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
| Requote near the spread with `BatchUpdate` | Expecting `BatchUpdate` to cross and fill resting orders | `BatchUpdate` is PostOnly; any posted price crossing the opposite BBO aborts with `PostOnlyWouldCross` (`0x400A`). A net-zero or net-shrinking batch (`post_len <= cancel_len`) uses `Funding::Prepaid` with zero growth headroom. |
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
| `1` | `OpenSeat` | `trader` | `market`, `seats`, `trader`, System | Inserts a zeroed `SeatBalance` for `trader` in `Seats` (`Headroom::EnsureSpare`). |
| `2` | `Deposit` | `trader` | `market`, `seats`, `trader`, trader token accounts, vault ATAs, Token | Transfers base or quote SPL tokens (or both) into vaults and credits free seat balances. |
| `3` | `Withdraw` | `trader` | `market`, `seats`, `trader`, trader token accounts, vault ATAs, Token | Debits free seat balances and transfers base or quote SPL tokens (or both) from vaults (allowed while paused). |
| `4` | `PlaceOrder` | `trader` | `market`, `bids`, `asks`, `seats`, `trader`, System | Matches up to 16 fills against the opposite book tail (`Limit`, `PostOnly`, `ImmediateOrCancel`, `FillOrKill`), settles seats in one pass, and posts any non-crossing remainder (the remainder never rests across unconsumed opposite liquidity). |
| `5` | `CancelOrder` | `trader` | `market`, `book`, `seats`, `trader` | Removes one resting order via `remove_sorted(&[key])` and unlocks locked funds (allowed while paused). |
| `6` | `BatchUpdate` | `trader` | `market`, `own_book`, `opposite_book`, `seats`, `trader`, System | Atomic PostOnly market-maker requote: batch-cancels up to 16 sorted keys and inserts up to 16 new orders via `extend_sorted` in one book edit. Cancel-only batches (`post_len == 0`) are allowed while paused, and net-zero or net-shrinking batches (`post_len <= cancel_len`) use `Funding::Prepaid` with zero growth headroom. |
| `7` | `Swap` | `taker` | `market`, `opposite_book`, `seats`, `taker`, taker token accounts, vault ATAs, Token | Crankless wallet-to-wallet IOC swap with two-sided slippage guard (`max_in_atoms` and `min_out_atoms > 0`); requires no `Seats` entry for the taker. |
| `8` | `ReclaimRent` | `authority` | `market`, `target`, `authority`, `recipient` | Calls `shrink_to_fit()` on `BidsBook`, `AsksBook`, or `Seats` once spare bytes reach 4,096 B and refunds freed rent lamports to `recipient`. |
| `9` | `CloseSeat` | `signer` (`seat_owner` or paused `authority`) | `market`, `seats`, `signer` | Removes a zero-balance, zero-open-order seat from `Seats` (self-close allowed any time; authority eviction of abandoned empty seats allowed while paused and permanently latches `closing = true`). |
| `10` | `WithdrawFees` | `authority` | `market`, `authority`, `quote_vault`, `fee_destination_ata`, Token | Transfers accrued `collected_quote_fees` from `quote_vault` to any SPL Token account for `quote_mint` owned by `authority` (not only the canonical ATA). |
| `11` | `SetPaused` | `authority` | `market`, `authority` | Toggles `paused` in `MarketHeader` (unpausing is blocked once `closing` is latched). |
| `12` | `CloseMarket` | `authority` | `market`, `bids`, `asks`, `seats`, `base_vault`, `quote_vault`, `authority_base_ata`, `authority_quote_ata`, `authority`, `recipient`, Token | Verifies zero orders, seats, fees and custody totals, sweeps any unsolicited vault dust above 0 to `authority`'s SPL Token accounts for `base_mint` and `quote_mint` (any authority-owned SPL Token account for the mint works, not only the canonical ATA), closes both SPL Token vaults, closes all four Blubber PDAs, and refunds rent to `recipient`. |

### Custom error codes (`ClobError`)

Disjoint from Blubber's `0xB101..=0xB121`:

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
| `OpenSeat` | 4,682 | 4,682 | 4,682 |
| `Deposit` (single-leg quote, incl. SPL CPI) | 10,555 | 10,555 | 10,555 |
| `Withdraw` (single-leg quote, incl. SPL CPI) | 10,587 | 10,587 | 10,587 |
| `PlaceOrder` Limit BBO (tail append) | 10,337 | 10,613 | 10,797 |
| `PlaceOrder` Limit Mid (mid-book insert) | 11,749 | 13,067 | 18,407 |
| `CancelOrder` BBO (`remove_sorted(&[key])`) | 6,875 | 7,172 | 7,370 |
| `CancelOrder` Mid (`remove_sorted(&[key])`) | 6,352 | 6,550 | 7,568 |
| `PlaceOrder` IOC 1-fill | 9,725 | 9,725 | 9,725 |
| `PlaceOrder` IOC 10-fill BBO sweep (`pop_last_n(10)`) | 24,066 | 24,066 | 24,066 |
| `Swap` wallet-to-wallet 1-fill (incl. 2 SPL Token CPIs) | 16,493 | 16,493 | 16,493 |
| `BatchUpdate` 10-cancel + 10-post at BBO | 29,400 | 30,011 | 30,941 |
| `BatchUpdate` 10-cancel + 10-post spread | 39,721 | 47,051 | 52,510 |
| `ReclaimRent` (`shrink_to_fit`, 8 KiB reclaimed) | 2,682 | 2,682 | 2,682 |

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
