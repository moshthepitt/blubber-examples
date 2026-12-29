# 05-agent-wallet

Autonomous AI agents managing on-chain treasuries need per-tx caps, rolling per-mint spend windows, program allowlists, and a guardian multisig for above-cap transfers. Splitting every limit and proposal into its own PDA (program-owned address) bloats rent and transaction accounts, while packing them into one Borsh account blows past Solana's 32 KiB heap on deserialisation. This example nests the entire wallet 3 levels deep inside **one PDA**, edits rolling spend windows in place with `0 B` heap, and proves all 25 policy rules directly on `src/logic.rs` with Verus.

## Multi-PDA rent vs 1-PDA Blubber

Fleet benchmark: **5 guardians, 20 agent sessions x 4 mint limits (80 spending limits), and 24 escalation proposals (256 B calldata each)** at `((bytes + 128) * 6,960) / 1e9` SOL:

| Architecture | Accounts (PDAs) | Header overhead (`128 B/acct`) | Total billable bytes | Rent (SOL) |
| --- | ---: | ---: | ---: | ---: |
| Squads v4-style split PDAs (`1` + `80` + `24` + `24`) | 129 | 16,512 B (`0.1149 SOL`) | 44,552 B | 0.3101 SOL |
| Compact split PDAs (`1` + `80` + `24`) | 105 | 13,440 B (`0.0935 SOL`) | 36,440 B | 0.2536 SOL |
| **`05-agent-wallet` (`AgentWallet` 1-PDA)** | **1** | **128 B (`0.0009 SOL`)** | **22,103 B** (`21,975 B` data) | **0.1538 SOL** |

*Split-PDA rows are modelled (`~200 B` multisig, `~150 B` limit, `~160 B` proposal + `~500 B` vault tx, or `~450 B` combined proposal); `05-agent-wallet` is measured directly in `tests/contract.rs`. `RevokeSession` and `PruneProposals` also shrink live and refund freed rent to `owner`.*

## Borsh 32 KiB heap OOM vs Blubber

Same 20-session x 4-mint + 24-proposal state compared in `tests/contract.rs::borsh_32kib_heap_oom_comparison_vs_blubber`:

| Metric | Borsh (`BTreeMap` / `Vec` / `String`) | Blubber `0.7.0` (`AgentWallet`) |
| --- | ---: | ---: |
| Serialised account size | 21,255 B | 21,975 B (+3.4%) |
| Deserialise-only heap lower bound | `>= 37,804 B` (**exceeds 32,768 B heap -> OOM**) | **0 B** (no heap allocator) |
| Deserialise + `borsh::to_vec` heap lower bound | `>= 59,059 B` | **0 B** |
| Update one nested `SpendWindow` | Full tree deserialise + re-serialise | In-place `at_mut` (`Grow::None`) |

*Account sizes are directly measured (`borsh 1.9.0` vs `blubber 0.7.0`); Borsh heap lower bounds are analytically computed from `size_of` and Rust `BTreeMap` leaf capacity (`B = 6`, 11 entries/leaf).*

## Three-level nested layout

```text
AgentWallet PDA   seeds: ["agent_wallet", owner, salt_le]   min size: 99 B
├── Fixed prefix (79 B: 16 B header + 63 B fields - RPC dataSlice / where: filterable)
│   └── owner, salt, vault_bump, threshold (1..=16), guardian_epoch,
│       next_proposal_id (starts at 1), paused, active_sessions, active_escalations
├── guardians: Set<Address>                     (sorted unique signers)
├── sessions: Map<Address, AgentSession>                        [Level 1]
│   └── AgentSession                                            [Level 2]
│       ├── expires_at: FixedOption<i64>, status: SessionStatus (fixed, padded)
│       ├── label: Str, allowed_programs: Set<Address>          [Level 3]
│       └── mint_limits: Map<Address, SpendWindow>              [Level 3 -> Fixed]
│           └── SpendWindow { per_tx_cap, window_cap, window_secs, window_start, window_spent }
└── escalations: Map<u64, Proposal>                             [Level 1]
    └── Proposal                                                [Level 2]
        ├── proposer, epoch, expires_at, amount, mint, destination, status (fixed, padded)
        └── memo: Str, approvals: Set<Address>, calldata: List<u8>           [Level 3]
```

## Security & design highlights

- **Guardian rotation invalidates stale proposals:** `UpdateGuardians` bumps `guardian_epoch`. Any proposal from an older epoch can no longer be approved or executed and becomes immediately prunable via `PruneProposals`.
- **Emergency brake vs owner-only recovery:** Any guardian can immediately pause (`SetPaused(true)`), revoke a compromised agent (`RevokeSession`), or reject a hostile pending proposal (`RejectEscalation`, even while paused). Only `owner` can register sessions, rotate guardians, unpause, or close the wallet.
- **Clock-skew-safe rolling spend windows:** `plan_agent_spend` uses `window_spent == 0` as the uninitialised marker (safe even at `unix_timestamp == 0`), widens elapsed time to `i128` to avoid overflow, and never resets an active window if the clock moves backwards.
- **Pinned rent refunds & safe close:** `RevokeSession`, `PruneProposals`, and `CloseWallet` pin rent refunds to `wallet.owner` so guardians can't redirect lamports. Drain wallet-owned SPL Token ATAs (standard token accounts) before calling `CloseWallet`, which checks that `sessions` and `escalations` are empty and writes a permanent closed marker (`[0xFF; 8]`).
- **Zero-decode 3-level client reads:** Off-chain code can stream the 79-byte status prefix with `walletKit.fetchFixedPrefix` or read a single nested spend window directly from raw account bytes with `walletKit.view(raw).data.get('sessions').get(agent)?.get('mint_limits').get(mint)` (or `walletKit.viewVerified(raw)` for full validation).

## Instructions

| Instruction | What it does |
| --- | --- |
| `0` `InitWallet` | Creates `AgentWallet` with `512 B` spare bytes + guardian space and validates `1 <= threshold <= guardians.len() <= 16`. |
| `1` `RegisterSession` | Owner-only upsert of an `AgentSession` with nested `allowed_programs` and `mint_limits`. |
| `2` `RevokeSession` | Owner or guardian kill switch removing an agent session and refunding freed rent to `owner`. |
| `3` `AgentSpend` | Enforces pause, session status, expiry, program allowlist, per-tx and rolling window caps; updates `SpendWindow` in place and transfers SPL tokens inside `cpi_locked`. |
| `4` `ProposeEscalation` | Owner, guardian, or active agent submits an above-cap `Proposal` (capped at `64` stored proposals) stamped with `guardian_epoch`. |
| `5` `ApproveEscalation` | Guardian records approval into `Set<Address>` after checking pause, epoch, expiry, and no double vote. |
| `6` `ExecuteEscalation` | Verifies quorum (`>= threshold`), epoch, expiry, and destination match; marks `Executed` before the `cpi_locked` SPL Token CPI (cross-program call). |
| `7` `UpdateGuardians` | Owner rotates guardians/threshold and bumps `guardian_epoch` (`Grow::None` when not growing). |
| `8` `PruneProposals` | Removes up to `32` executed, rejected, stale-epoch, or expired proposals and refunds freed rent to `owner`. |
| `9` `SetPaused` | Owner or guardian may pause; only `owner` may unpause. |
| `10` `CloseWallet` | Owner closes an empty wallet (`sessions` and `escalations` empty) and reclaims all lamports. |
| `11` `RejectEscalation` | Owner or guardian marks a pending proposal `Rejected` (allowed while paused) so it can be pruned without rotating epochs. |

## Formal proofs & CU benchmarks

- **Verus (`25` verified, `--no-cheating`):** Proves directly on [`src/logic.rs`](src/logic.rs) (peak SBF stack frame `1,728 B`, `<= 3,840 B` gate) rolling spend-window bounds, `i128` reset maths, always-increasing window starts under clock skew, pause/expiry/allowlist guards, `1 <= threshold <= 16`, `MAX_ESCALATIONS = 64`, duplicate-vote and stale-epoch rejection, guardian/owner role separation, spare-byte bounds, and full lifecycle soundness.
- **CU (Solana compute cost) benchmarks:** Measure per-instruction SBF v3 CU with:
  `SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-agent-wallet --features sbf-tests sbf_v3_agent_wallet_cu_benchmarks -- --nocapture`

## Run the checks

```bash
cargo test -p blubber-example-agent-wallet
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-agent-wallet --features sbf-tests
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/agent-wallet
verus --crate-type=lib --no-cheating examples/05-agent-wallet/src/logic.rs
```
