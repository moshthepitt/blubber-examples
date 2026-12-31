# 10-sparse-clmm

Meteora DLMM forces liquidity providers to rent a **`10,136 B` `BinArray` (`0.071 SOL`, non-refundable)** for every 70-bin price band and an **`8,120 B` `PositionV2` (`0.057 SOL`)** capped at 70 bins. Put 10 active bins across 10 price bands and you burn **`0.726 SOL` (`102.6 KiB`)** paying rent on 690 empty bins. Orca's legacy `TickArray`s burn `0.704 SOL` across 10 sparse bands, and Raydium burns `0.361 SOL` on 5 `TickArray`s.

This single-PDA (program-owned address) sparse CLMM (concentrated liquidity market maker) refuses to cache prices on-chain (`36 B/bin`, **4.0x denser than Meteora's `144 B/bin`**) and stores only active non-empty bins in one sorted `Map<BinId, BinState>`. Those same 10 sparse bins fit in **one `916 B` PDA (`0.00905 SOL`, 98.8% cheaper)**, a 1-bin LP (liquidity provider) position shrinks **`97.2%`** (`105 B` vs `8,120 B`) with **no 70-bin cap**, swaps teleport across 200 empty bins in **7 accounts total**, **`233` Verus proofs** (via `#[blubber::account(verus)]`, `0` mirror structs) prove 0-atom ERC-4626 share-inflation immunity without burning dead initial shares, and [`indexer/`](indexer/src/lib.rs) ships a Rust decoder for Carbon and Yellowstone Vixen.

## How it compares to Meteora DLMM, Orca Whirlpools, and Raydium CLMM

Measured in [`tests/contract.rs`](tests/contract.rs) at Solana's `6,960` lamports/byte rent rate:

| Dimension | `10-sparse-clmm` (Blubber `0.8.0`) | Meteora DLMM | Orca Whirlpools (Legacy / 2025 Dynamic) | Raydium CLMM |
| --- | --- | --- | --- | --- |
| Bytes per active bin / tick | **36 B/bin** (`price_q64` derived) | 144 B/bin (**4.0x larger**) | 113 B/tick | ~170 B/tick |
| Pool: 10 sparse bins across 10 bands | **916 B (`0.00905 SOL`)** | 102,594 B (`0.72564 SOL`, **98.8% saved**) | Bins only: `0.704 SOL` (**99.3%**) / `0.027 SOL` (**81.6%**) | 10 arrays (`~0.72 SOL`) |
| Pool state: 70 contiguous bins | **2,746 B (`0.02000 SOL`)** | 10,136 B (`0.07144 SOL`, **72.0% saved**) | 1 TickArray | 2 TickArrays |
| Pool state: 300 active bins | **11,026 B (`0.07763 SOL`)** | 5 BinArrays (`~0.357 SOL`) | 4 TickArrays | 51,200 B (`0.36081 SOL`, **78.5% saved**) |
| LP Position (1 bin / bin cap) | **105 B (`0.00162 SOL`)**, **No 70-bin cap** | 8,120 B (`0.05741 SOL`, **97.2% saved**), 70-bin cap | Separate position + NFT | Separate position + NFT |
| Accounts for 200-bin sparse swap | **7 accounts total** (1 Pool PDA) | Pool + multiple `BinArray`s | Pool + multiple `TickArray`s | Pool + multiple `TickArray`s |
| `unsafe` / heap / formal proofs | **0 `unsafe`**, **0 B heap**, **233 Verus** (`#[blubber::account(verus)]`, `0` mirror structs) | Audits | Audits | Audits |

- **Where `10-sparse-clmm` wins:** `72-99%` cheaper pool rent, `97.2%` cheaper LP positions with no 70-bin ceiling, zero empty-bin arrays to initialize or pass into swap transactions, `222 B` RPC `dataSlice` price feeds, live `Position` rent refunds on withdrawal, and Verus-proved 0-atom share-inflation immunity via exact-pull math.
- **Where Meteora, Orca, and Raydium still win:** Packing every bin into one `Pool` PDA means concurrent swaps against the same pool share one Solana account write lock, and inserting/deleting in the middle of a `> 300`-bin packed array shifts trailing `36 B` entries linearly. Sharded `BinArray` / `TickArray` layouts still win on extreme single-pair throughput (like SOL/USDC), and incumbents ship dynamic volatility fees, liquidity mining rewards, and Token-2022 support omitted here. (Per-call caps here are `16` bins for add/remove and `32` active bins for `Swap`.)

## Measured SBF v3 CU (compute units)

Measured live in Mollusk (`tests/mollusk.rs`) on one `Pool` PDA with 7 accounts across `N = 10`, `70`, and `300` active bins:

| Operation | `N = 10` bins | `N = 70` bins | `N = 300` bins |
| --- | ---: | ---: | ---: |
| `Swap` (1 bin) | `7,657 CU` | `11,991 CU` | `27,079 CU` |
| `Swap` (5-bin sparse teleport, 200-bin span) | `24,442 CU` | `29,213 CU` | `44,621 CU` |
| `AddLiquidity` (last batch) | `46,042 CU` | `36,265 CU` | `82,003 CU` |

Peak SBF stack frame (`v0` & `v3`): `1,792 B` (`<= 3,840 B` gate). Verus (`--no-cheating --rlimit 60` via `cargo verus verify -p blubber-example-sparse-clmm`): `233` verified, `0` errors.

## Account layout

Each pool uses one `Pool` PDA plus two SPL Token vault PDAs (`vault_x` and `vault_y`). Each LP opens one `Position` PDA per pool with no 70-bin cap:

```text
+-----------------------------------------------------------------------+
| Pool PDA   seeds: ["pool", authority, mint_x, mint_y, bin_step_bps]   |
| min size: 226 B   grows by 36 B per active bin                        |
+-----------------------------------------------------------------------+
| Fixed prefix (222 B) - streamable via RPC dataSlice(0, 222)           |
|   16 B  Blubber header                                                |
|  160 B  authority, token_x_mint, token_y_mint, vault_x, vault_y       |
|    4 B  bump, vault_x_bump, vault_y_bump, paused                      |
|    6 B  bin_step_bps, base_fee_bps, protocol_share_bps (3 x u16)      |
|    4 B  active_id: BinId (i32)                                        |
|   32 B  protocol_fee_x/y, total_reserve_x/y (4 x u64)                 |
+-----------------------------------------------------------------------+
| Variable tail (0 B variable directory)                                |
|   bins: Map<BinId, BinState>    (36 B/bin: 4 B BinId + 32 B BinState) |
|     BinState { reserve_x: u64, reserve_y: u64, total_shares: u128 }   |
+-----------------------------------------------------------------------+

+-----------------------------------------------------------------------+
| Position PDA   seeds: ["position", pool, owner]   min size: 85 B      |
+-----------------------------------------------------------------------+
| Fixed prefix (81 B)                                                   |
|   16 B  Blubber header                                                |
|   65 B  pool: Address, owner: Address, bump: u8                       |
+-----------------------------------------------------------------------+
| Variable tail (0 B variable directory)                                |
|   shares: Map<BinId, u128>      (20 B/bin, no 70-bin cap)             |
+-----------------------------------------------------------------------+
```

## Why it's built this way

- **`36 B/bin` by deriving price on demand:** Each entry stores `BinId(i32)` (`4 B`) and `BinState` (`32 B`). Q64.64 (64-bit integer + 64-bit fractional fixed-point) bin prices compute on demand from `(bin_step_bps, bin_id)` instead of wasting 16-32 bytes per bin caching them.
- **Single-PDA swaps across sparse gaps:** `Swap` takes 7 accounts total, finds the starting bin in `O(log N)` (`find_first_swap_bin`), and walks up to 32 active bins via `get_by_index` and `upsert`. Empty gaps of hundreds or thousands of bin IDs cost zero extra accounts and zero extra loops.
- **Rent-sniping-safe shrinking & live `Position` refunds:** When `RemoveLiquidity` empties a bin, it deletes the key with `remove_sorted`, trims single-owner `Position` with `Handle::trim(Some(owner))` for immediate rent refunds, and trims shared `Pool` with `Handle::trim(None)`. `Pool` shrinks `data_len` and recycles high-water lamports on future bin inserts (`0 SOL`) instead of handing rent to bot sandwich attacks; all remaining `Pool` rent returns to `authority` on `ClosePool`.
- **Zero-atom share-inflation immunity:** `plan_add_liquidity` uses exact-pull rounding (`used = ceil(minted * reserve / total_shares)`). Verus proves a deposit can't steal even 1 atom through ERC-4626-style share inflation, without burning dead initial shares.
- **`222 B` RPC price feeds & pause-safe exits:** Because `bins` is the sole variable field on `Pool`, every config field, `active_id`, and reserve total sits in the first `222 B`, streamable via `dataSlice(0, 222)`. `SetPaused` only halts `AddLiquidity` and `Swap`; `RemoveLiquidity` and `ClosePosition` stay open so LPs can never be trapped.

## Instructions

| Instruction | What it does |
| --- | --- |
| `0` `InitializePool` | Creates `Pool` and both PDA vaults (`CreateAccountAllowPrefund` + `InitializeAccount3`, immune to 1-lamport prefund griefing). |
| `1` `OpenPosition` | Creates an `85 B` `Position` PDA for `(pool, owner)`. |
| `2` `AddLiquidity` | Authorizes `Position` before growing `Pool`, adds liquidity to `1..=16` strictly ascending bins via exact-pull math and `extend_sorted`, then transfers tokens under `cpi_locked`. |
| `3` `RemoveLiquidity` | Burns shares from `1..=16` bins (works while paused), deletes empty bins with `remove_sorted`, transfers tokens out, shrinks `Pool` (`Handle::trim(None)`), and trims `Position` (`Handle::trim(Some(owner))`) to refund rent live. |
| `4` `ClosePosition` | Requires empty `shares` (works while paused), writes `[0xFF; 8]`, and refunds all rent to `owner`. |
| `5` `Swap` | Single-PDA swap across up to 32 active bins in 7 accounts with auto-compounding LP fees and `min_amount_out` slippage guard. |
| `6` `SetPaused` | Pool authority toggles `paused` (`AddLiquidity` and `Swap` only). |
| `7` `CollectProtocolFees` | Pool authority withdraws accrued protocol fees under `cpi_locked`. |
| `8` `ClosePool` | Requires empty `bins` and zero uncollected fees, closes both vaults, writes `[0xFF; 8]`, and refunds rent to `authority`. |

## Rust indexer

[`indexer/src/lib.rs`](indexer/src/lib.rs) is a standalone Rust crate (`blubber-example-sparse-clmm-indexer`, no Pinocchio dependency) for Carbon or Yellowstone Vixen pipelines:

- `decode_clmm_account` / `decode_clmm_account_checked` decodes `Pool` and `Position` straight from raw bytes and reports `first_key_value` / `last_key_value` bin bounds.
- `decode_pool_fixed_prefix` / `decode_pool_fixed_prefix_checked` reads `Pool`'s `222 B` fixed prefix (`POOL_FIXED_PREFIX_SLICE_LEN`) from RPC `dataSlice(0, 222)` without downloading `bins`.
- `quote_swap` / `quote_swap_checked` simulates multi-bin swaps off-chain using the exact Verus-verified math in [`src/logic.rs`](src/logic.rs).

Use the `*_checked` helpers on untrusted streams so wrong `owner`, `executable == true`, tombstones, or truncated headers fail fast.

## Run the checks

```bash
cargo test -p blubber-example-sparse-clmm -p blubber-example-sparse-clmm-indexer
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-sparse-clmm --features sbf-tests
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/sparse-clmm
cargo verus verify -p blubber-example-sparse-clmm -- --no-cheating --rlimit 60
```
