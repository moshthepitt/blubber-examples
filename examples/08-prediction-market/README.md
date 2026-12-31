# 08-prediction-market

Try launching a 100-outcome election or sports market with standard SPL Token outcome mints on Solana. Before anyone places a $1 bet, you burn **`0.355 SOL`** deploying 100 mints and 100 pool ATAs (standard token accounts). Then every trader who bets `NO` has to open **99 token accounts** (**`201.9 SOL`** of pure rent across just 1,000 traders) unless you bolt on a second NegRisk adapter program and pay extra CPI (cross-program call) hops on every trade. Pack all 100 outcomes into one Borsh account instead and Solana's 32 KiB heap taps out.

This example runs `2` to `128` categorical outcomes in **one `Market` PDA (program-owned address) + one collateral vault ATA** and **one global `UserPortfolio` PDA per trader**. Setup is **19x cheaper**, 1,000 `NO` traders are **113x cheaper** (`1.78 SOL` vs `201.9 SOL`, saving **`200 SOL`** per 1,000 traders), all 100 live odds stream in **`1,001 B` (`< 1 KiB`)** via RPC `dataSlice`, and **`81` Verus proofs** verify the AMM, NegRisk, dispute, and vault math straight on `src/logic.rs`.

## How it compares to `N`-mint SPL markets (Polymarket CTF / Solana SPL-mint clones)

Measured in [`tests/contract.rs`](tests/contract.rs) using Solana's rent formula `((bytes + 128) * 6,960) / 1e9` SOL against standard SPL Mint (`82 B`) and SPL Token Account (`165 B`) baselines:

| Dimension | `08-prediction-market` (Blubber `0.8.1`) | `N`-mint + `N`-ATA incumbent |
| --- | --- | --- |
| Market setup (`N = 100` outcomes) | **1 Market PDA + 1 vault** (`2,431 B`, **0.01870 SOL**) | 100 mints + 100 pool ATAs (`25,121 B`, `0.35480 SOL`, **19.0x more**) |
| 1,000 `NO` / NegRisk traders (`N = 100`) | **1,000 portfolio PDAs** (`128 KiB`, **1.78176 SOL**) | 99,000 trader ATAs (`16.3 MB`, `201.88872 SOL`, **113.3x more**) |
| 1 trader across 20 markets | **1 PDA** (`1,477 B`, **0.01117 SOL**) | 40 ATAs (`6,600 B`, `0.08157 SOL`, **7.3x more**) |
| Buying `NO` on outcome `i` | **O(1)** algebraic (`base_shares += x`, `deltas[i] -= x`) | Mint `N - 1` tokens or route through separate NegRisk adapter |
| Live odds RPC fetch (`N = 100`) | **`dataSlice(0, 1001)`** (`< 1 KiB`, skips question/labels) | Fetch 100 pool ATAs (`16.5 KiB` across 100 accounts) |
| Dispute evidence edit | **0 B shifted** (`5,920 CU` at `N = 100`) | Separate dispute PDA or full account rewrite |
| `unsafe` / heap / formal proofs | **0 `unsafe`**, **0 B heap**, **81 Verus** (`src/logic.rs`) | Varies, SPL Token mints, Audits |

- **Where `08-prediction-market` wins:** `94.7%` cheaper setup, `99.1%` cheaper `NO` traders, zero separate NegRisk adapter program, `< 1 KiB` live odds feeds at `N = 100`, multi-tx setup that fits cleanly inside Solana's `1,232 B` transaction limit, and zero chance of stale-share replay if a `(authority, market_id)` PDA is ever closed and recreated.
- **Where SPL-mint markets still win:** Outcome tokens as standard SPL mints are immediately composable with external DEXs, wallets, and lending protocols without custom integration; this single-PDA design keeps positions inside `UserPortfolio`. Also, creating a 128-outcome market in one tx or triggering full normalization at `N = 128` crosses Solana's default `200,000 CU` budget, so pass `SetComputeUnitLimit` (and use `AddOutcomes` batches for large setups).

## Measured SBF v3 CU (compute units)

Measured live in `tests/mollusk.rs::sbf_v3_cu_benchmark_table` across `N = 2`, `10`, `50`, and `100` outcomes:

| Instruction | `N = 2` | `N = 10` | `N = 50` | `N = 100` |
| --- | ---: | ---: | ---: | ---: |
| `Trade::BuyYes` | `15,571 CU` | `22,575 CU` | `48,595 CU` | `81,495 CU` |
| `Trade::BuyNo` | `24,727 CU` | `26,309 CU` | `52,249 CU` | `85,049 CU` |
| `Trade::SellYes` | `17,017 CU` | `23,591 CU` | `49,534 CU` | `82,337 CU` |
| `ReleaseCollateral` | `12,636 CU` | `13,648 CU` | `12,151 CU` | `10,654 CU` |
| `UpdateEvidence` (`0 B` shift) | `5,925 CU` | `5,925 CU` | `5,928 CU` | `5,920 CU` |
| `ResolveMarket` | `9,329 CU` | `10,829 CU` | `9,332 CU` | `7,824 CU` |
| `Redeem` | `12,104 CU` | `13,636 CU` | `12,139 CU` | `10,642 CU` |

Peak SBF stack frame (`v0` & `v3`): `2,048 B` (`<= 3,840 B` gate). Verus (`--no-cheating` on [`src/logic.rs`](src/logic.rs)): `81` verified, `0` errors.

## Account layout

Each market uses one `Market` PDA (`seeds = ["market", authority, market_id_le]`, min `206 B`) plus its collateral vault ATA. Each trader uses one global `UserPortfolio` PDA (`seeds = ["portfolio", owner]`, min `53 B`) across all markets:

```text
+-----------------------------------------------------------------------+
| Market PDA   seeds: ["market", authority, market_id_le]               |
| min size: 206 B                                                       |
+-----------------------------------------------------------------------+
| Fixed prefix + header + var dir (197 B: 16 B hdr + 169 B + 12 B dir)  |
|   authority, arbiter, collateral_mint, market_id, close_ts,           |
|   liveness_secs, fee_bps, outcome_count, bump, lp_withdrawn,          |
|   bond_amount, total_sets, accrued_fees, lp_claimable,                |
|   outstanding_claims, created_slot                                    |
+-----------------------------------------------------------------------+
| Variable tail                                                         |
|   reserves:       List<u64>     [FIRST -> 1,001 B dataSlice at N=100] |
|   question:       Str                                                 |
|   outcome_labels: List<Str>                                           |
|   resolution:     ResolutionState   [LAST -> 0 B shift on evidence]   |
|     +-- Open                                                          |
|     +-- Proposed { outcome, proposer, proposed_ts, evidence_uri }     |
|     +-- Disputed { proposed_outcome, proposer, disputer,              |
|                    proposed_ts, dispute_reason }                      |
|     +-- Resolved { winner }                                           |
|     +-- Invalid                                                       |
+-----------------------------------------------------------------------+

+-----------------------------------------------------------------------+
| UserPortfolio PDA   seeds: ["portfolio", owner]   min size: 53 B      |
+-----------------------------------------------------------------------+
| Fixed prefix (49 B: 16 B header + 32 B owner + 1 B bump)              |
| Variable tail                                                         |
|   markets: Map<Address, MarketPosition>                               |
|     +-- MarketPosition { created_slot, close_ts, base_shares,         |
|                          deltas: Map<u8, i64> }                       |
|         (deltas.len() < outcome_count always; zero deltas omitted)    |
+-----------------------------------------------------------------------+
```

## Why it's built this way

- **Sub-1 KiB live odds & `0 B` evidence edits:** Putting `reserves: List<u64>` first makes `dataSlice(0, 197 + 4 + 8*N)` just `1,001 B` at `N = 100`, so price feeds skip `question`, `outcome_labels`, and dispute text completely. Putting `resolution` last means `UpdateEvidence` edits `evidence_uri` in place while shifting `0 B` of sibling fields (`5,920 CU` even at `N = 100`).
- **Algebraic NegRisk in `O(1)`:** A trader's balance on outcome `k` is `base_shares + deltas.get(k).unwrap_or(0)`. Buying `NO` on outcome `i` adds `no_shares` to `base_shares` and subtracts `no_shares` from `deltas[i]` (one map entry instead of `N - 1` ATAs). `ReleaseCollateral` merges complete sets back into collateral by decrementing `base_shares` alone, while canonical normalization keeps `deltas.len() < outcome_count` and strips zero entries.
- **Streaming `O(N)` FPMM (fixed-product market maker) with zero stack arrays:** `BuyYes`, `SellYes`, and `BuyNo` stream over `reserves` in pure `u128` without allocating `[u64; 128]` stack arrays. `SellYes` and `BuyNo` share `fpmm_drain_step` with an early overflow guard, and [`ts/client.ts`](ts/client.ts) ships exact off-chain quoting (`quoteBuyYes`, `quoteSellYes`, `quoteBuyNo`).
- **Multi-tx setup inside `1,232 B`:** Passing `initial_liquidity == 0` to `CreateMarket` leaves the market unseeded so `AddOutcomes` appends batches of 25 unique labels across transactions until the final batch seeds liquidity and opens trading.
- **Incarnation-bound positions & dust-proof cleanup:** Every `MarketPosition` snapshots `(created_slot, close_ts)`, so closing and recreating a `(authority, market_id)` PDA can never honor old shares. `Redeem` purges stale entries with `0` tokens transferred, and `Invalid` `1/N` floor dust (`< N` smallest units) sweeps cleanly to `authority` on `CloseMarket` even if someone sends unsolicited SOL dust to the PDA.
- **Optimistic + arbiter resolution with rent protection:** Markets require `bond_amount >= 1` and unique non-empty outcome labels, block self-disputes and post-liveness evidence edits, trim `DisputeOutcome` with `Handle::trim(None)` (blocking proposer rent siphoning), and send freed resolution rent to `bond_recipient` on `ResolveMarket` (falling back to `Handle::trim(None)` if `bond_recipient` is executable so settlement can never freeze). Every vault CPI runs after all state commits and rejects any vault ATA with a delegate or close authority.

## Instructions

Handlers live in [`src/instructions/`](src/instructions/mod.rs) (`setup.rs`, `trading.rs`, `resolution.rs`):

| Instruction | What it does |
| --- | --- |
| `0` `CreateMarket` | Creates `Market` and idempotent vault ATA; seeds reserves immediately if `initial_liquidity > 0`. |
| `1` `AddOutcomes` | Appends unique outcome labels while unseeded (`total_sets == 0`); passing `initial_liquidity > 0` on the final batch seeds reserves and opens trading. |
| `2` `InitPortfolio` | Creates the trader's global `UserPortfolio` PDA (`53 B`). |
| `3` `Trade` | Runs `BuyYes`, `SellYes`, or `BuyNo`, committing `Market` then `UserPortfolio` before any SPL Token CPI. |
| `4` `ReleaseCollateral` | Merges complete sets back into collateral in `O(1)` (`Open`, `Proposed`, or `Disputed`). |
| `5` `ProposeOutcome` | Submits a winning outcome (`Some(k)`) or `Invalid` (`None`) + `evidence_uri` after `close_ts` with `bond_amount`. |
| `6` `UpdateEvidence` | Proposer updates non-empty `evidence_uri` in place within liveness via `as_proposed_mut()` (`0 B` shifted). |
| `7` `DisputeOutcome` | Non-proposer challenges before `proposed_ts + liveness_secs` with a matching bond. |
| `8` `ResolveMarket` | Permissionless finalization after liveness, or arbiter ruling on `Disputed`; pays the bond, snapshots claims, and refunds freed rent to `bond_recipient` (or `trim(None)` if executable). |
| `9` `Redeem` | Pays `Resolved` winning shares or `Invalid` `1/N` share value, deletes the market entry from `UserPortfolio`, and refunds rent. |
| `10` `WithdrawLpAndFees` | Authority withdraws `lp_claimable + accrued_fees` once settled. |
| `11` `CloseMarket` | Closes an unseeded or settled (`lp_withdrawn` and `outstanding_claims < min_claimable_units`) market, sweeps dust, closes the vault ATA, and writes `[0xFF; 8]`. |
| `12` `ClosePortfolio` | Requires `markets.is_empty()`, writes `[0xFF; 8]`, and drains `100%` of rent to `owner`. |

## Run the checks

```bash
cargo test -p blubber-example-prediction-market
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-prediction-market --features sbf-tests
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-prediction-market --features sbf-tests sbf_v3_cu_benchmark_table -- --nocapture
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/prediction-market
verus --crate-type=lib --no-cheating examples/08-prediction-market/src/logic.rs
```
