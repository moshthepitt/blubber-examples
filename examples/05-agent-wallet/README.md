# 05-agent-wallet

AI agents managing on-chain treasuries need per-tx caps, rolling per-mint spend windows, program allowlists, and a guardian multisig for above-cap transfers. Today you're told to either spawn a hundred separate PDAs (program-owned addresses) and pay 128 bytes of header tax on every rule, serialize everything in Borsh until Solana's 32 KiB heap blows up, or hand-roll `396` `unsafe` pointer casts like Swig Wallet.

This example packs the entire smart wallet 3 levels deep inside **one PDA** (`0.154 SOL` for 20 agents, 80 mint limits, and 24 proposals), runs `AgentSpend` including the SPL Token CPI (cross-program call) in **`8,428 CU`** (compute units), edits rolling spend windows in place with **`0 B` heap** and **`0` `unsafe`**, and proves all 25 policy rules straight on `src/logic.rs` in Verus.

## How it compares to Squads-style split PDAs, Swig Wallet, and Borsh

Fleet benchmark: **5 guardians, 20 agent sessions x 4 mint limits (80 spending limits), and 24 escalation proposals (256 B calldata each)** at `((bytes + 128) * 6,960) / 1e9` SOL:

| Dimension | `05-agent-wallet` (Blubber `0.8.0`) | Squads v4-style split PDAs [1] | Swig Wallet (`42f1662`) | Borsh (`BTreeMap` / `Vec`) |
| --- | --- | --- | --- | --- |
| Accounts for 20 agents + 80 limits + 24 proposals | **1 PDA** (`21,975 B` data) | 105-129 PDAs (`36.4-44.6 KiB` billable) | 1 PDA (+ sub-accounts) | 1 PDA (`21,255 B` data) |
| Account-header overhead (`128 B/acct`) | **128 B (`0.0009 SOL`)** | 13,440-16,512 B (`0.094-0.115 SOL`) | 128 B+ | 128 B |
| Fleet rent | **0.1538 SOL** (shrinks live) | 0.2536-0.3101 SOL | Dynamic byte buffer | 0.1488 SOL |
| 32 KiB heap survival (edit 1 `SpendWindow`) | **0 B heap** (in-place `at_mut`) | Low heap, high account count | Custom raw pointer buffer | **OOM** (`>= 37,804 B` decode, `>= 59,059 B` roundtrip) |
| `unsafe` in non-test `src/` | **0** (`#![forbid(unsafe_code)]`) | Anchor / Solana SDK | **396** (`265` `program/` + `131` `state/`; `408` workspace) | 6 in `borsh` |
| Formal proofs | **25 Verus** (`--no-cheating` on `src/logic.rs`) | Audits | Audits | None |

- **Where `05-agent-wallet` wins:** One PDA instead of 105-129 cuts fleet rent 39-50% while killing PDA-tracking sprawl. Where Borsh explodes past Solana's 32 KiB heap just trying to deserialize this state (`>= 37.8 KiB` read-only, `>= 59.1 KiB` read+write), Blubber edits one nested `SpendWindow` in place with `0 B` heap (`Handle::edit`). And you get dynamic packed smart-account storage without Swig Wallet's `396` `unsafe` blocks.
- **Where incumbents still win:** Squads v4 and Swig Wallet ship mainnet features omitted here: Secp256r1/passkey/Ed25519 session keys, arbitrary CPI execution with arbitrary remaining accounts, timelocks, and full wallet SDKs. Split PDAs also allow parallel writes across independent proposals without sharing one account write lock.

*[1] Split-PDA rows model `~200 B` multisig, `~150 B` limit, and `~160 B` proposal + `~500 B` vault tx (129 PDAs) or `~450 B` combined proposal (105 PDAs). `05-agent-wallet` and Borsh (`1.9.0`) sizes are measured directly in `tests/contract.rs::borsh_32kib_heap_oom_comparison_vs_blubber`; Borsh heap lower bounds come from `size_of` and Rust `BTreeMap` leaf capacity (`B = 6`, 11 entries/leaf). Swig Wallet `unsafe` counts are from `anagrambuild/swig-wallet` HEAD `42f1662`.*

## Measured SBF v3 CU (compute units)

Measured straight on the compiled `.so` binary via `SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-agent-wallet --features sbf-tests sbf_v3_agent_wallet_cu_benchmarks -- --nocapture`:

| Instruction | SBF v3 Compute Units |
| --- | ---: |
| `InitWallet` (3 guardians) | 8,778 CU |
| `RegisterSession` (1 program, 1 mint) | 13,142 CU |
| `AgentSpend` (incl. SPL Token CPI) | 8,428 CU |
| `ProposeEscalation` (4 B calldata) | 5,398 CU |
| `ApproveEscalation` | 6,996 CU |
| `ExecuteEscalation` (incl. SPL Token CPI) | 8,855 CU |
| `UpdateGuardians` (3 guardians) | 6,257 CU |
| `PruneProposals` (+ trim refund) | 5,183 CU |
| `RevokeSession` (+ trim refund) | 4,830 CU |
| `CloseWallet` | 2,833 CU |

Peak SBF stack frame (`v0` & `v3`): `1,600 B` (`<= 3,840 B` gate). Verus (`--no-cheating` on [`src/logic.rs`](src/logic.rs)): `25` verified, `0` errors.

## Three-level nested layout

```text
AgentWallet PDA   seeds: ["agent_wallet", owner, salt_le]   min size: 99 B
+-- Fixed prefix (79 B: 16 B header + 63 B fields - RPC dataSlice / where: filterable)
|   +-- owner, salt, vault_bump, threshold (1..=16), guardian_epoch,
|       next_proposal_id (starts at 1), paused, active_sessions, active_escalations
+-- guardians: Set<Address>                     (sorted unique signers)
+-- sessions: Map<Address, AgentSession>                        [Level 1]
|   +-- AgentSession                                            [Level 2]
|       +-- expires_at: FixedOption<i64>, status: SessionStatus (fixed, padded)
|       +-- label: Str, allowed_programs: Set<Address>          [Level 3]
|       +-- mint_limits: Map<Address, SpendWindow>              [Level 3 -> Fixed]
|           +-- SpendWindow { per_tx_cap, window_cap, window_secs, window_start, window_spent }
+-- escalations: Map<u64, Proposal>                             [Level 1]
    +-- Proposal                                                [Level 2]
        +-- proposer, epoch, expires_at, amount, mint, destination, status (fixed, padded)
        +-- memo: Str, approvals: Set<Address>, calldata: List<u8>           [Level 3]
```

## Why it's built this way

- **Guardian rotation invalidates stale proposals:** `UpdateGuardians` bumps `guardian_epoch`. Any proposal from an older epoch can no longer be approved or executed and becomes immediately prunable via `PruneProposals`.
- **Emergency brake vs owner-only recovery:** Any guardian can pause (`SetPaused(true)`), kill a compromised agent (`RevokeSession`), or reject a hostile pending proposal (`RejectEscalation`, even while paused). Only `owner` can register sessions, rotate guardians, unpause, or close the wallet.
- **Clock-skew-safe rolling spend windows:** `plan_agent_spend` uses `window_spent == 0` as the uninitialised marker (safe even at `unix_timestamp == 0`), widens elapsed time to `i128` to prevent overflow, and never resets an active window if the clock moves backwards.
- **Pinned rent refunds & safe close:** `RevokeSession`, `PruneProposals`, and `CloseWallet` pin rent refunds to `wallet.owner` so guardians can't redirect lamports. Drain wallet-owned SPL Token ATAs (standard token accounts) before calling `CloseWallet`, which requires empty `sessions` and `escalations` and writes a permanent `[0xFF; 8]` tombstone.
- **Zero-decode 3-level client reads:** Off-chain code streams the 79-byte status prefix with `walletKit.fetchFixedPrefix` or reads one nested spend window straight from raw bytes with `walletKit.view(raw).data.get('sessions').get(agent)?.get('mint_limits').get(mint)` (or `walletKit.viewVerified(raw)` for full validation).

## Instructions

| Instruction | What it does |
| --- | --- |
| `0` `InitWallet` | Creates `AgentWallet` with `512 B` spare bytes + guardian space and checks `1 <= threshold <= guardians.len() <= 16`. |
| `1` `RegisterSession` | Owner-only upsert of an `AgentSession` with nested `allowed_programs` and `mint_limits`. |
| `2` `RevokeSession` | Owner or guardian kill switch removing an agent session and refunding freed rent to `owner`. |
| `3` `AgentSpend` | Checks pause, session status, expiry, program allowlist, per-tx and rolling window caps; updates `SpendWindow` in place and transfers SPL tokens inside `cpi_locked`. |
| `4` `ProposeEscalation` | Owner, guardian, or active agent submits an above-cap `Proposal` (capped at `64` stored proposals) stamped with `guardian_epoch`. |
| `5` `ApproveEscalation` | Guardian records approval into `Set<Address>` after checking pause, epoch, expiry, and no double vote. |
| `6` `ExecuteEscalation` | Checks quorum (`>= threshold`), epoch, expiry, and destination match; marks `Executed` before the `cpi_locked` SPL Token CPI. |
| `7` `UpdateGuardians` | Owner rotates guardians/threshold and bumps `guardian_epoch` (`Handle::edit` when not growing). |
| `8` `PruneProposals` | Removes up to `32` executed, rejected, stale-epoch, or expired proposals and refunds freed rent to `owner`. |
| `9` `SetPaused` | Owner or guardian may pause; only `owner` may unpause. |
| `10` `CloseWallet` | Owner closes an empty wallet (`sessions` and `escalations` empty) and reclaims all lamports. |
| `11` `RejectEscalation` | Owner or guardian marks a pending proposal `Rejected` (allowed while paused) so it can be pruned without rotating epochs. |

## Run the checks

```bash
cargo test -p blubber-example-agent-wallet
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-agent-wallet --features sbf-tests
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/agent-wallet
verus --crate-type=lib --no-cheating examples/05-agent-wallet/src/logic.rs
```
