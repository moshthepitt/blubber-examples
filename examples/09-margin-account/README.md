# 09-margin-account

Open an empty margin account on Drift and you lock **`0.03135 SOL` (`4,376 B`)** for 16 fixed slots, then hit a hard wall at position #17. Kamino Lend locks **`3,344 B` (`0.024 SOL`)**, Marginfi locks **`2,312 B` (`0.017 SOL`)**, Jupiter Perps spawns a brand-new PDA (program-owned address) for every single position (`0.048 SOL` at 20 positions), and Mango v4 reached for **`16` `unsafe` blocks** (`sol_memmove`) and broke v1/v2 IDL compatibility along the way.

This single-PDA cross-margin perp and multi-collateral borrow program starts at **`107 B` (`0.00164 SOL`, 94.8% cheaper than Drift)**, grows on demand at `10 B/spot` and `26 B/perp` with no 16-position cap, upgrades live `V1 -> V2` accounts at the **exact same PDA** in **`4,542 CU`** (compute units), isolates bad debt per market via `perp_surplus_e6`, and backs its entire risk and liquidation engine with **`0` `unsafe`**, **`0 B` heap**, and **`90` Verus proofs** straight on `src/logic.rs`.

## How it compares to Drift, Kamino, Marginfi, Mango v4, and Jupiter Perps

Measured in [`tests/contract.rs`](tests/contract.rs) (`incumbent_rent_comparison_table`) using `((bytes + 128) * 6,960) / 1e9` SOL:

| Dimension | `09-margin-account` (Blubber `0.7.0`) | Drift v2 (`13e8e9b`) | Kamino / Marginfi | Mango v4 (`ee671d2`) | Jupiter Perps |
| --- | --- | --- | --- | --- | --- |
| Empty account | **107 B (`0.00164 SOL`)** | 4,376 B (`0.03135 SOL`, **94.8% saved**) | 3,344 / 2,312 B (`0.024` / `0.017 SOL`) | 520 B hdr (`0.00451 SOL`, **63.7% saved**) | 1 PDA per pos |
| 4 positions (2 spot + 2 perp) | **179 B (`0.00214 SOL`)** | 4,376 B (`0.03135 SOL`) | Marginfi: 2,312 B (`0.01698 SOL`, **87.4% saved**) | Dynamic slab | 4 PDAs |
| 8 positions (4 spot + 4 perp) | **251 B (`0.00264 SOL`)** | 4,376 B (`0.03135 SOL`) | Kamino: 3,344 B (`0.02417 SOL`, **89.1% saved**) | Dynamic slab | 8 PDAs |
| 20 positions (10 spot + 10 perp) | **467 B (`0.00414 SOL`)** | Unsupported (max 16) | Fixed caps | Dynamic slab | 20 PDAs (`0.04788 SOL`, **91.4% saved**) |
| 30 positions (15 spot + 15 perp) | **647 B (`0.00539 SOL`)** | Unsupported (max 16, **82.8% cheaper than 16**) | Fixed caps | Dynamic slab | 30 PDAs |
| Live same-PDA schema upgrade | **Yes (`V1 -> V2` in `4,542 CU`, `0 B` heap)** | Fixed padding fields | Fixed padding fields | Dropped v1/v2 IDL | Separate versions |
| `unsafe` in program `src/` | **0** (`#![forbid(unsafe_code)]`) | **9** | Anchor / zero-copy | **16** (`sol_memmove`) | Anchor / zero-copy |
| Formal proofs | **90 Verus** (`--no-cheating` on `src/logic.rs`) | Audits | Audits | Audits | Audits |

- **Where `09-margin-account` wins:** `87-95%` lower rent across every realistic portfolio size, no arbitrary 16-position ceiling, zero `unsafe` pointer shifting, live permissionless `V1 -> V2` upgrades decoded automatically by `AccountsRegistry`, and mathematically proved solvency (phantom positive perp PnL (profit and loss) can't borrow vault funds or shield underwater spot debt, insolvent perp markets can't raid healthy markets' `perp_surplus_e6`, and spot liquidations can't ping-pong compound bonuses).
- **Where incumbents still win:** Drift, Kamino, Marginfi, and Jupiter Perps ship mainnet features omitted here: dynamic spot borrow interest rates (spot borrows are `0%` interest here; perp funding is live), live Pyth/Switchboard pull-oracle verification (oracles are admin-pushed via `UpsertMarket`), insurance funds, AMM/JIT liquidity, and trigger/stop orders.

## Measured SBF v3 CU (compute units)

Measured live in `tests/mollusk.rs::full_lifecycle_v1_upgrade_settle_liquidate_and_cu_benchmarks`:

| Instruction | Measured CU |
| --- | ---: |
| `InitMarginV1` (with SPL USDC deposit) | `15,375 CU` |
| `UpgradeV1ToV2` (live in-place same-PDA) | `4,542 CU` |
| `InitMargin` V2 (`Payer::Signer`) | `15,270 CU` |
| `InitMargin` V2 (`Payer::Prepaid`) | `7,692 CU` |
| `Deposit` (new spot market + SPL CPI) | `11,618 CU` |
| `Withdraw` (cross-margin health + SPL CPI) | `13,152 CU` |
| `TradePerp` (bilateral `edit_pair` + pre-grow) | `26,288 CU` |
| `SettlePnl` (permissionless mark-to-market) | `12,413 CU` |
| `Liquidate::Perp` (takeover + `edit_pair`) | `21,621 CU` |
| `Liquidate::Spot` (repay + seize with bonus) | `26,445 CU` |
| `UpdateConfig` (shrink label + rent refund) | `5,226 CU` |
| `CloseMargin` (tombstone + 100% rent drain) | `2,821 CU` |

Peak SBF stack frame (`v0` & `v3`): `1,152 B` (`<= 3,840 B` gate). Verus (`--no-cheating` on [`src/logic.rs`](src/logic.rs)): `90` verified, `0` errors.

## Account layout

One `MarketRegistry` PDA (`seeds = ["registry", admin]`, min `85 B`) holds every market config and owns the SPL Token vault ATAs (standard token accounts). Each trader subaccount lives in one `MarginAccount` PDA (`seeds = ["margin", registry, owner, subaccount_id_le]`), upgradeable live in place from `V1` (`epoch 1`, `99 B`) to `V2` (`epoch 2`, `107 B`):

```text
+-----------------------------------------------------------------------+
| MarketRegistry PDA   seeds: ["registry", admin]   min size: 85 B      |
+-----------------------------------------------------------------------+
| Fixed prefix (81 B)                                                   |
|   16 B  Blubber header                                                |
|   32 B  admin: Address                                                |
|   32 B  quote_mint: Address                                           |
|    1 B  bump: u8                                                      |
+-----------------------------------------------------------------------+
| Variable tail                                                         |
|   markets: Map<MarketId, MarketConfig>   (78 B/market, fixed layout)  |
|     flags: u8 = FLAG_SPOT (1) | FLAG_PERP (2) | FLAG_PAUSED (4)       |
|     perp_surplus_e6: u64 (per-market segregated bad-debt isolation)   |
+-----------------------------------------------------------------------+

+-----------------------------------------------------------------------+
| MarginAccountV1 (epoch 1, 99 B)  ->  MarginAccountV2 (epoch 2, 107 B) |
| seeds: ["margin", registry, owner, subaccount_id_le]                  |
+-----------------------------------------------------------------------+
| Fixed prefix: V1 = 83 B, V2 = 91 B (+8 B prefix delta)                |
|   16 B  Blubber header                                                |
|   32 B  registry: Address                                             |
|   32 B  owner: Address                                                |
|    2 B  subaccount_id: u16                                            |
|    1 B  bump: u8                                                      |
|   -- V2 appended fields (+8 B) --                                     |
|    3 B  margin_mode: MarginMode    (Cross | Isolated { market })      |
|    2 B  max_margin_ratio_bps: u16  (optional user leverage cap)       |
|    1 B  reduce_only: bool                                             |
|    2 B  liquidation_count: u16                                        |
+-----------------------------------------------------------------------+
| Variable tail (byte-for-byte identical between V1 and V2)             |
|   spots: Map<MarketId, SpotPos>   (10 B/pos: 2 B id + 8 B balance)    |
|   perps: Map<MarketId, PerpPos>   (26 B/pos: 2 B id + 24 B pos)       |
|   label: Str                      (UTF-8, max 64 B)                   |
+-----------------------------------------------------------------------+
```

## Why it's built this way

- **Fixed-layout `MarketConfig` for `O(1)` `cpi_locked`:** Packing `spot_enabled`, `perp_enabled`, and `paused` into `flags: u8` keeps `MarketConfig` (`76 B`, including `perp_surplus_e6`) fixed-layout with zero per-entry scan. `MarketRegistry::cpi_locked` validates in `O(1)` across SPL Token vault CPIs (cross-program calls) even with dozens of listed markets.
- **Permissionless same-PDA `V1 -> V2` live upgrades:** `UpgradeV1ToV2` pre-grows an existing `MarginAccountV1` by `+8 B` (`Payer::Prepaid` or `Payer::Signer`) and calls `blubber::transform::migrate_from_prefix::<MarginAccountV2, _>`, shifting `spots`, `perps`, and `label` verbatim with `0 B` heap and `0` `unsafe`. `AccountsRegistry` in [`ts/schema.ts`](ts/schema.ts) decodes both epochs automatically.
- **Phantom PnL isolation:** Unsettled positive perp PnL gets `0%` initial collateral weight and clamps maintenance contribution at `<= 0`. Traders can't borrow vault funds or shield underwater spot debt off unbacked perp gains, while winning open perps still cover their own maintenance margin.
- **Exact `SettlePnl` & segregated per-market surplus:** `SettlePnl` settles funding in `i128` (conservatively floored per side so `sum(quote_entry) <= 0`), caps transfers by the loser's maintenance-weighted spot collateral (`0%`-weight collateral contributes `0`), and preserves exact equity (`pnl' + spot_quote' == pnl + spot_quote`). A flat-perp path settles orphaned losses, rounding dust, or bankrupt claims strictly against that market's own `perp_surplus_e6` so one blown-up market can't drain another or brick `CloseMargin`.
- **Anti-bad-debt weight gap & liquidation guards:** Every market enforces `maint_asset_w * (10_000 + liq_bonus_bps) <= maint_liab_w * 10_000`, `maint_asset_w + liq_bonus_bps <= 10_000`, and `|delta cum_funding| <= price_e6`. Both spot and perp liquidations prove `maint_after >= maint_before` to the smallest unit, spot bonuses apply only to existing quote debt (blocking compound bonus ping-pong), perp bonuses cap at real maintenance-weighted equity (`bonus_cap_e6`, paying `0` on bankrupt accounts), and `seize == 0` bankruptcy absorption rejects (`CollateralRemaining`) if any positive collateral or open perp remains.
- **Zero third-party rent siphoning:** Permissionless `SettlePnl`, bilateral `TradePerp`, and third-party `Liquidate` trim with `RefundPolicy::Keep` so callers can't siphon a borrower's PDA lamports. Owner-signed `Deposit`, `Withdraw`, and `UpdateConfig` refund shrink rent via `RefundPolicy::IfRentExempt(owner)`.

## Instructions

Handlers live in [`src/instructions/`](src/instructions/mod.rs) (`registry.rs`, `margin.rs`, `perp.rs`, `liquidate.rs`):

| Instruction | What it does |
| --- | --- |
| `0` `InitRegistry` | Creates `MarketRegistry` and idempotent quote USDC vault ATA (`MarketId(0)`). |
| `1` `UpsertMarket` | Lists a new spot/perp market (creating its vault ATA) or updates oracle price, `cum_funding_e6`, risk weights, and flags (`mint` and `vault_bump` immutable). |
| `2` `InitMarginV1` | Creates a legacy `MarginAccountV1` (`epoch 1`) PDA with optional SPL USDC deposit under `MarketRegistry::cpi_locked` and `label`. |
| `3` `UpgradeV1ToV2` | Permissionless in-place same-PDA upgrade from `V1` to `V2` (`+8 B`, `Payer::Prepaid` or `Payer::Signer`), keeping all positions and `label` verbatim. |
| `4` `InitMargin` | Creates a native `MarginAccountV2` (`epoch 2`) PDA (`Payer::Prepaid` or `Payer::Signer`) with `MarginMode`, `max_margin_ratio_bps`, and `label`. |
| `5` `Deposit` | Transfers SPL collateral into the registry vault under `O(1)` `MarketRegistry::cpi_locked`; always allowed even when underwater. |
| `6` `Withdraw` | Checks `init_health >= 0`, `max_margin_ratio_bps`, `!reduce_only`, and `net_balance >= amount`; trims zeroed spot slots and transfers SPL out via the registry PDA. |
| `7` `TradePerp` | Bilateral zero-sum `edit_pair(long, short)` within a `+/-5%` oracle band; enforces `MarginMode`, `reduce_only`, and health or risk-reducing rules. |
| `8` `SettlePnl` | Permissionless `edit_pair(loser, winner)` settling funding and mark-to-market PnL into `spots[QUOTE]` (`RefundPolicy::Keep`), or flat-perp settlement (permissionless for negative perps, owner-only with `min_payout` for positive perps) against that market's `perp_surplus_e6`. |
| `9` `Liquidate` | `edit_pair(borrower, liquidator)` for `Spot` debt repay + collateral seize (or `seize == 0` bankruptcy absorption once zero positive collateral remains) and `Perp` takeover. |
| `10` `UpdateConfig` | Owner updates `margin_mode`, `max_margin_ratio_bps`, `reduce_only`, and `label`, refunding shrink rent via `IfRentExempt(owner)`. |
| `11` `CloseMargin` | Requires empty `spots` and `perps`, writes `[0xFF; 8]`, and drains `100%` of rent to `destination`. |

## Run the checks

```bash
cargo test -p blubber-example-margin-account
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-margin-account --features sbf-tests
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/margin-account
verus --crate-type=lib --no-cheating examples/09-margin-account/src/logic.rs
```
