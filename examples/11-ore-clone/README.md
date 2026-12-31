# 11-ore-clone

ORE v4 forces every miner to rent **3 separate PDAs** (`Miner` + `Automation` + `Stake` = `896 B` / `0.00891 SOL`), locks you out of deploying to the next round until you checkpoint your last one, and allocates a brand-new `Round` PDA every 60 seconds. That's **`525,600` PDAs a year**, burning **`3.41 SOL`** for every 720 rounds of history.

This example runs the **entire ORE v4 rulebook** (`ore-api 3.9+`: 5x5 grid, 15 Split / 10 Solo, `1.0x-2.0x` time-weighted mass, 2026 99% win / 89.1% lose Independent Return, 1-in-625 Motherlode, 5M cap, 10% Q80.48 refining tax, 90/10 Buyback and Bury, auto-reload `Payer::Pda` automation) inside **one `142 B` miner PDA** (`78.9%` cheaper idle) and **one rolling `RoundArchive` PDA** (`42 B/round`, `93.8%` cheaper over 720 rounds, `0` annual PDA churn). Miners bet across multiple rounds without blocking on a checkpoint, and the crate ships **`0` `unsafe`**, **`0 B` heap**, and **`87` Verus proofs** straight on `src/logic.rs`.

## How it compares to ORE v4 (Steel)

Measured in [`tests/contract.rs`](tests/contract.rs) using Solana's `((bytes + 128) * 6,960) / 1e9` SOL rent formula:

| Dimension | `11-ore-clone` (Blubber `0.8.0`) | ORE v4 (`regolith-labs/ore` on Steel `59f8e9a`) |
| --- | --- | --- |
| User setup (idle) | **1 PDA** (`142 B`, **0.00188 SOL**) | 3 PDAs: `Miner` + `Automation` + `Stake` (`896 B`, `0.00891 SOL`, **78.9% saved**) |
| Active miner + automation + 25 pending bets | **1 PDA** (`1,004 B`, **0.00788 SOL**) | 3 PDAs (`896 B` + 384 B headers, `0.00891 SOL`, **11.6% saved**) |
| 720-round history (~12 hours) | **1 `RoundArchive` PDA** (`30,293 B`, **0.21173 SOL**) | 720 `Round` PDAs (`397,440 B`, `3.40762 SOL`, **93.8% saved**) |
| Annual `Round` PDA churn (1/min) | **0 new PDAs/year** (ring-style rolling map, tested to `65,536` rounds) | **525,600 PDAs/year** |
| Multi-round betting UX | **Unblocked** (up to 512 pending bets across rounds) | Blocked until you checkpoint the previous round |
| Stalled randomness oracle | **100%-SOL void/push refund** (`0` ORE minted, zero grinding/withholding) | Dependent on external Entropy VRF |
| `unsafe` / heap / formal proofs | **0 `unsafe`**, **0 B heap**, **87 Verus** (`src/logic.rs`) | 6 `unsafe` in Steel, Audits |

- **Where `11-ore-clone` wins:** `78.9%` less idle user rent, `93.8%` less round-history rent, zero per-minute PDA churn, unblocked multi-round deploying, automated cranks funded strictly from the miner's escrowed SOL via `Payer::Pda` (without bleeding `automation.balance` on permissionless checkpoints), and 87 Verus proofs covering every payout, Q80.48 accumulator, supply cap, and Bury invariant.
- **Where ORE v4 still wins:** ORE v4 uses a live external Entropy VRF (verifiable random function) oracle rather than pure-Rust SHA-256 commit-reveal with a void/refund grace timeout, and keeps every settled `Round` PDA forever until closed (here, miners must call `Checkpoint` before a round ages out of `archive_retention`, up to `65,536` rounds; expired bets forfeit cleanly so `MinerAccount` never bricks). Both architectures share a single write lock on the active 5x5 board during deploys.

## Measured SBF v3 CU (compute units)

Measured live in Mollusk (`tests/mollusk.rs`):

| Instruction | SBF v3 CU |
| --- | ---: |
| `Initialize` | `48,682 CU` |
| `CreateMiner` (`142 B`) | `5,442 CU` |
| `Deploy` (Manual, 2 squares) | `11,441 CU` |
| `Deploy` (Manual, 25 squares) | `15,722 CU` |
| `ConfigureAutomation` (enable) | `10,283 CU` |
| `Deploy` (Automated + auto-reload) | `14,053 CU` |
| `Reset` (Split + MintTo) | `40,830 CU` |
| `Reset` (Solo + Motherlode) | `40,872 CU` |
| `Reset` (Grace fallback) | `28,652 CU` |
| `Checkpoint` (4 bets, 2 rounds) | `9,803 CU` |
| `Checkpoint` (25 bets + trim) | `24,906 CU` |
| `ClaimSol` | `7,136 CU` |
| `ClaimOre` (10% refining tax) | `6,992 CU` |
| `ManageStake` (Deposit) | `6,480 CU` |
| `Bury` (90/10 + fee sweep) | `10,733 CU` |
| `ManageStake` (ClaimYield) | `6,717 CU` |
| `CloseMiner` (tombstone) | `2,760 CU` |

Peak SBF stack frame: `2,112 B` on `v3`, `2,048 B` on `v0` (`<= 3,840 B` gate). Verus (`--no-cheating` on [`src/logic.rs`](src/logic.rs)): `87` verified, `0` errors.

## Account layout

Global state sits in `Protocol` and `RoundArchive`, SOL custody stays in a `0 B` System-owned `SolVault` PDA, ORE sits in a canonical SPL Token `OreVault` ATA (standard token account) owned by `Protocol`, and each miner owns one `MinerAccount` PDA:

```text
+-----------------------------------------------------------------------+
| Protocol PDA   seeds: ["protocol"]   constant size: 890 B             |
+-----------------------------------------------------------------------+
| Fixed prefix (386 B) - streamable via RPC dataSlice(0, 386)           |
|   16 B  Blubber header                                                |
|  160 B  admin, fee_recipient, entropy_authority, ore_mint, ore_vault  |
|    2 B  bump, sol_vault_bump                                          |
|   48 B  round_id, slots, duration, grace, retention, solo_mask        |
|   32 B  entropy_commit: [u8; 32] (SHA-256 hash)                       |
|  128 B  ORE & SOL ledgers + Q80.48 refined_ore & stake_yield factors  |
+-----------------------------------------------------------------------+
| Variable tail (fixed 25 entries, 504 B)                               |
|   squares: List<SquareSlot>     (25 x 20 B: sol, mass, miners)        |
+-----------------------------------------------------------------------+

+-----------------------------------------------------------------------+
| RoundArchive PDA   seeds: ["archive"]   min size: 53 B                |
|   Fixed prefix (49 B): header + protocol: Address + bump: u8          |
|   rounds: Map<RoundId, RoundResult>   (42 B/round, up to 65,536)      |
+-----------------------------------------------------------------------+

+-----------------------------------------------------------------------+
| MinerAccount PDA   seeds: ["miner", authority]   idle size: 142 B     |
+-----------------------------------------------------------------------+
| Fixed prefix (133 B)                                                  |
|   16 B  Blubber header                                                |
|   33 B  authority: Address, bump: u8                                  |
|   12 B  last_deployed_round: RoundId, last_deployed_mask: u32         |
|   72 B  rewards_sol, rewards_ore, refined_ore, ore_rewards_factor,    |
|         staked_ore, stake_yield_ore, stake_yield_factor               |
+-----------------------------------------------------------------------+
| Variable tail                                                         |
|   automation: Option<AutomationConfig>  (1 B if None, 63 B if Some)   |
|   pending_bets: Map<BetKey, SquareBet>  (32 B/bet, up to 512 bets)    |
+-----------------------------------------------------------------------+
```

## Why it's built this way

- **Faithful ORE v4 mining economics:** 5x5 grid (15 Split / 10 Solo tiles), `1.0x` to `2.0x` time-weighted deploy mass, 2026 Independent Return (`99%` gross return on winning tiles, `89.1%` on losing tiles after the `1%` admin fee and `10%` vault cut), and the 1-in-625 Motherlode jackpot under the `5,000,000 ORE` supply cap.
- **Refining tax & Buyback and Bury:** Claiming unrefined ORE pays a `10%` refining tax redistributed via an unsigned Q80.48 (80-bit integer + 48-bit fractional) `refined_ore_factor` (routing last-claimer tax to `motherlode_ore`). `Bury` burns `90%` of bought ORE and credits `10%` to stakers via Q80.48 `stake_yield_factor` (burning `100%` if `total_staked_ore == 0`).
- **One PDA per miner instead of three:** `MinerAccount` starts at `142 B` idle (`automation = None` takes `1 B`). Enabling automation grows it in place by `62 B`, disabling trims and refunds rent, and `pending_bets` lets miners deploy across multiple rounds without checkpointing first.
- **Zero-churn rolling round archive:** `Reset` appends settled non-empty rounds to `RoundArchive` (`42 B/round`) and evicts the oldest head entry in `O(1)` when full. Empty 0-bet rounds skip insertion so they can't push active history out of the window.
- **Executor-safe automation with `Payer::Pda`:** Automated deploys (`Preferred`, `AllSquares`, or 128-bit Fisher-Yates `Random` with `< 6e-12%` bias) optionally auto-reload `rewards_sol` into `automation.balance` and fund `MinerAccount` growth straight from the miner's escrowed SOL in `SolVault` via `Payer::Pda`. Active automated miners keep their high-water byte capacity on `Checkpoint` (refunding 100% of spare rent when automation is disabled) so permissionless cranks can't bleed `automation.balance`.
- **Commit-reveal with void/refund fallback:** `Reset` verifies pure-Rust SHA-256 commit-reveal (`seed || round_id || round_end_slot || round_total_sol`). If the entropy authority stalls past `entropy_grace_slots`, anyone can settle the round as a clean `100%`-SOL void/push refund (`0` ORE minted, `0` vault cut), killing both last-slot grinding and selective seed withholding. Every `MintTo`, `Transfer`, and `Burn` CPI (cross-program call) runs inside `cpi_locked`.

## Instructions

Handlers live in [`src/instructions/`](src/instructions/mod.rs) (`setup.rs`, `mining.rs`, `round.rs`, `rewards.rs`):

| Instruction | What it does |
| --- | --- |
| `0` `Initialize` | Creates `Protocol`, `RoundArchive`, `SolVault` (prefunded to the 0-byte rent floor), and idempotent `OreVault` ATA. |
| `1` `CreateMiner` | Creates a `142 B` `MinerAccount` PDA for `authority`. |
| `2` `Deploy` | Places manual or automated bets onto 1..=25 squares, enforces the `O(1)` duplicate-square guard, records `1.0x..2.0x` time-weighted mass, and funds automated growth via `Payer::Pda`. |
| `3` `ConfigureAutomation` | Enables or updates `Option<AutomationConfig>` (`Preferred`, `AllSquares`, `Random`), deposits or withdraws escrowed SOL, or disables and trims `-62 B` with a rent refund. |
| `4` `Reset` | Settles the finished round via SHA-256 commit-reveal (or permissionless void/refund grace-timeout fallback), mints ORE under the `5,000,000 ORE` cap, updates `RoundArchive`, and resets all 25 squares with `squares.fill(SquareSlot::ZERO)`. |
| `5` `Checkpoint` | Permissionlessly settles up to 32 pending bets against read-only `RoundArchive`, applies Independent Return (`99%` win / `89.1%` lose, or `100%` refund on voided rounds), removes settled bets, and trims rent back to `authority` when automation is off. |
| `6` `ClaimSol` | Transfers `amount` (or full `rewards_sol` when `amount == 0`) from `SolVault` to `authority`. |
| `7` `ClaimOre` | Claims `All`, `RefinedOnly` (`0%` tax), or `UnrefinedOnly` (`10%` refining tax via Q80.48 `refined_ore_factor`, routing last-claimer tax to `motherlode_ore`). |
| `8` `ManageStake` | Handles `Deposit`, `Withdraw`, and `ClaimYield` against Q80.48 `stake_yield_factor` under `cpi_locked`. |
| `9` `Bury` | Admin buyback-and-bury: pulls bought ORE into `OreVault`, pays `<= vaulted_sol`, burns `90%` (`100%` if `total_staked_ore == 0`), credits `10%` to stakers, and optionally sweeps `admin_fees_sol`. |
| `10` `CloseMiner` | Requires zero balances, no automation, and empty `pending_bets`, writes `[0xFF; 8]`, and drains all rent. |

## Run the checks

```bash
cargo test -p blubber-example-ore-clone
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-ore-clone --features sbf-tests
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/ore-clone
verus --crate-type=lib --no-cheating examples/11-ore-clone/src/logic.rs
```
