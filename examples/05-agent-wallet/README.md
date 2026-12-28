# 05-agent-wallet

Single-PDA AI-agent smart account and guardian multisig built with Pinocchio (`0.12`) and Blubber (`0.5.0`) on `@solana/kit` — featuring the first **3-level recursively nested** Blubber schema in `blubber-examples`.

The program enforces `#![forbid(unsafe_code)]`, runs with no heap allocator (`no_allocator!()`), keeps peak SBF stack frames at **`1,920 B`** on both v0 and v3 (50% of the `3,840 B` gate), and proves all `25` rolling-window spend, expiry, pause, queue-cap, rejection, quorum, epoch-rotation and headroom items directly on `src/logic.rs` with Verus (`--no-cheating`).

## Why a single 3-level Blubber PDA?

Autonomous AI agents managing on-chain treasuries need delegated signing sessions with per-transaction caps, rolling time-window limits per SPL mint, target-program allowlists, expiries, and a guardian multisig escalation queue for above-cap transfers.

On Solana, traditional designs hit two walls:
- **Multi-PDA sprawl** — Splitting every `(agent, mint)` spending limit and every escalation proposal into its own PDA pays Solana's 128-byte account-header rent overhead on every account, explodes transaction account lists, and fragments RPC indexing.
- **Borsh 32 KiB SBF heap OOM** — Packing nested `BTreeMap` / `Vec` / `String` policies into one Borsh account forces the program to deserialize the entire tree onto Solana's 32 KiB default bump-allocator heap (`HEAP_LENGTH = 32,768 B`) just to increment a single `window_spent` counter. At 20 sessions × 4 mints + 24 proposals (~21 KiB on-chain), Borsh's deserialized heap footprint already exceeds `37,804 B` and OOMs.

Blubber edits nested maps, lists, strings, and byte buffers directly in place on `&mut [u8]` with **0 B heap** and `O(log N)` binary search.

## Three-level nested layout

```text
AgentWallet PDA  (seeds = ["agent_wallet", owner, salt.to_le_bytes()])
├── Fixed prefix (63 B + 12 B header = 75 B; RPC dataSlice / where: filterable)
│   ├── owner: Address
│   ├── salt: u64
│   ├── vault_bump: u8                  (canonical PDA bump; also SPL Token authority)
│   ├── threshold: u8                   (1 <= threshold <= guardians.len() <= 16)
│   ├── guardian_epoch: u32             (incremented on UpdateGuardians -> invalidates stale proposals)
│   ├── next_proposal_id: u64           (starts at 1, monotonically increasing)
│   ├── paused: bool                    (usable in RPC memcmp `where:` filters)
│   ├── active_sessions: u32            (fast fixed-prefix counter)
│   └── active_escalations: u32         (fast fixed-prefix counter)
├── guardians: List<Address>            (deduplicated guardian signer set)
├── sessions: Map<Address, AgentSession>                [Level 1]
│   └── AgentSession (#[blubber::record])               [Level 2]
│       ├── expires_at: FixedOption<i64>
│       ├── status: SessionStatus (#[blubber(padded)])
│       ├── label: Str                                  [Level 3]
│       ├── allowed_programs: List<Address>             [Level 3]
│       └── mint_limits: Map<Address, SpendWindow>      [Level 3 -> Fixed]
│           └── SpendWindow { per_tx_cap, window_cap, window_secs, window_start, window_spent }
└── escalations: Map<u64, Proposal>                     [Level 1]
    └── Proposal (#[blubber::record])                   [Level 2]
        ├── proposer, epoch, expires_at, amount, mint, destination
        ├── status: ProposalStatus (#[blubber(padded)])
        ├── memo: Str                                   [Level 3]
        ├── approvals: List<Address>                    [Level 3]
        └── calldata: List<u8>  (b.byteList() -> Uint8Array in TS)   [Level 3]
```

## Multi-PDA (Squads v4-style) vs Blubber 1-PDA rent comparison

Rent uses Solana's standard formula `((bytes + 128) * 6,960) / 1e9` SOL per account for a fleet of **5 guardians, 20 agent sessions × 4 mint limits (80 spending limits), and 24 escalation proposals (256 B calldata each)**:

| Architecture | Basis | Accounts (PDAs) | Account-header overhead (`128 B/acct`) | Total billable bytes | Rent (SOL) |
| --- | --- | ---: | ---: | ---: | ---: |
| Squads v4-style split PDAs (`1` multisig + `80` spending limits + `24` proposals + `24` vault txs) | **Modeled** (`~200 B` multisig, `~150 B` limit, `~160 B` proposal, `~500 B` vault tx) | 129 | 16,512 B (`0.1149 SOL`) | 44,552 B | 0.3101 SOL |
| Compact split PDAs (`1` multisig + `80` spending limits + `24` combined proposals) | **Modeled** (`~200 B` multisig, `~150 B` limit, `~450 B` combined proposal) | 105 | 13,440 B (`0.0935 SOL`) | 36,440 B | 0.2536 SOL |
| `05-agent-wallet` (`AgentWallet` 1-PDA) | **Measured** (`tests/contract.rs::borsh_32kib_heap_oom_comparison_vs_blubber`) | **1** | **128 B (`0.0009 SOL`)** | **22,099 B** (`21,971 B` data) | **0.1538 SOL** |

`RevokeSession` and `PruneProposals` also reclaim rent live via `pinocchio_guard::trim_with_safe_refund`, refunding freed lamports directly to `owner`.

## Borsh 32 KiB SBF heap OOM comparison

Computed in `tests/contract.rs::borsh_32kib_heap_oom_comparison_vs_blubber` on the exact same 20-session × 4-mint + 24-proposal state: **wire sizes are directly measured** against `borsh` (`1.9.0`) and Blubber (`0.5.0`), while **Borsh SBF heap lower bounds are analytically computed** from `core::mem::size_of` and Rust `std::collections::BTreeMap` leaf node capacity (`B = 6`, 11 entries per leaf):

| Metric | Basis | Borsh (`BTreeMap` / `Vec` / `String`) | Blubber v0.5.0 (`AgentWallet`) |
| --- | --- | ---: | ---: |
| Serialized wire size | **Measured** | 21,255 B | 21,971 B (+3.4%) |
| Deserialize-only SBF heap lower bound | **Modeled** (`size_of` + `BTreeMap` leaves) | `>= 37,804 B` (**exceeds 32,768 B default heap -> OOM**) | **0 B** (`no_allocator!()`) |
| Deserialize + `borsh::to_vec` heap lower bound | **Modeled** | `>= 59,059 B` | **0 B** (`no_allocator!()`) |
| Mutate one nested `SpendWindow` | Architecture | Full tree deserialize + full account re-serialize | In-place `SliceFixedMapMut::get_mut` (`Grow::None`) |

## Instructions

| Opcode | Name | Signers | Key accounts | Behaviour |
| --- | --- | --- | --- | --- |
| `0` | `InitWallet` | `owner`, `payer` | `wallet`, `owner`, `payer`, System | Creates canonical `AgentWallet` PDA (`[b"agent_wallet", owner, salt_le]`) with `INITIAL_SPARE_BYTES = 512` + guardian space and validates `1 <= threshold <= guardians.len() <= 16`. |
| `1` | `RegisterSession` | `owner`, `payer` | `wallet`, `owner`, `payer`, System | Owner-only (`read_unchecked` auth BEFORE `Grow::Spare`) upsert of an `AgentSession` with nested `allowed_programs` and `mint_limits` (`SpendWindow`). |
| `2` | `RevokeSession` | `owner` or guardian | `wallet`, `authority`, `recipient` (`owner`) | Immediate kill switch removing an agent session and refunding freed rent to `owner` via `trim_with_safe_refund`. |
| `3` | `AgentSpend` | `agent` | `wallet`, `agent`, `wallet_token`, `destination_token`, SPL Token | Enforces `!paused`, `Active`, expiry, program allowlist, `per_tx_cap`, and rolling `window_cap`; updates `SpendWindow` in place (`Grow::None`), executes signed SPL Token transfer CPI, and runs post-CPI checked `pinocchio::read`. |
| `4` | `ProposeEscalation` | `owner`, guardian, or active agent; `payer` | `wallet`, `proposer`, `payer`, System | Submits a `Proposal` (capped at `MAX_ESCALATIONS = 64` stored proposals) stamped with current `guardian_epoch`, UTF-8 `memo`, and binary `calldata` (`b.byteList()`). |
| `5` | `ApproveEscalation` | `guardian`, `payer` | `wallet`, `guardian`, `payer`, System | Records a guardian approval after checking `!paused`, `Pending`, matching `guardian_epoch`, non-expiry, and no double vote (`read_unchecked` auth before `Grow::Spare`). |
| `6` | `ExecuteEscalation` | `owner` or guardian | `wallet`, `executor`, `wallet_token`, `destination_token`, SPL Token | Verifies `approvals.len() >= threshold`, matching `guardian_epoch`, non-expiry, and `destination_token == proposal.destination`; marks `Executed` before SPL Token CPI, then runs post-CPI checked `pinocchio::read`. |
| `7` | `UpdateGuardians` | `owner`, `payer` | `wallet`, `owner`, `payer`, System | Rotates guardian set and threshold, incrementing `guardian_epoch` to invalidate all pending proposals from prior epochs (`Grow::None` when shrinking or keeping count). |
| `8` | `PruneProposals` | `owner` or guardian | `wallet`, `authority`, `recipient` (`owner`) | Drains up to `32` executed, rejected, stale-epoch, or expired proposals per instruction and refunds freed rent to `owner` via `trim_with_safe_refund`. |
| `9` | `SetPaused` | `owner` or guardian | `wallet`, `authority` | Any guardian or owner may pause (`paused = true`); only `owner` may unpause (`paused = false`). |
| `10` | `CloseWallet` | `owner` | `wallet`, `owner`, `destination` (`owner`) | Closes an empty wallet (`sessions` and `escalations` both empty) via `pinocchio::close`, returning all lamports to `owner`. |
| `11` | `RejectEscalation` | `owner` or guardian | `wallet`, `authority` | Marks a `Pending` proposal `Rejected { rejected_at }` (`Grow::None`, allowed even while paused) so hostile proposals can be cancelled and drained by `PruneProposals` without rotating `guardian_epoch`. |

### Custom error codes (`AgentError`)

Disjoint from Blubber's `0xB101..=0xB122` and examples `01..04`:

- `0x5001` `WalletPaused`, `0x5002` `InvalidGuardianConfig`, `0x5003` `DuplicateEntry`, `0x5004` `InvalidSpendWindow`, `0x5005` `SessionNotFound`, `0x5006` `SessionInactive`, `0x5007` `SessionExpired`
- `0x5008` `ProgramNotAllowed`, `0x5009` `MintNotAllowed`, `0x500A` `ZeroAmount`, `0x500B` `ExceedsPerTxCap`, `0x500C` `ExceedsWindowCap`, `0x500D` `ProposalNotFound`, `0x500E` `ProposalNotPending`
- `0x500F` `ProposalExpired`, `0x5010` `StaleProposalEpoch`, `0x5011` `AlreadyApproved`, `0x5012` `InsufficientApprovals`, `0x5013` `DestinationMismatch`, `0x5014` `WalletNotEmpty`, `0x5015` `TooManyEscalations`

## Tasks and traps

| Task | Trap to avoid | Correct behaviour |
| --- | --- | --- |
| Rotate guardians with open proposals | Expecting old approvals to remain valid after `UpdateGuardians` | `UpdateGuardians` increments `guardian_epoch`. Any proposal from an older epoch is rejected with `StaleProposalEpoch` (`0x5010`) and becomes immediately prunable via `PruneProposals`. |
| Emergency brake vs recovery | Assuming a guardian can unpause a wallet it paused | Any guardian can pause (`SetPaused(true)`) or revoke an agent (`RevokeSession`) immediately, but only `owner` can register sessions (`RegisterSession`), unpause (`SetPaused(false)`), rotate guardians, or close the wallet. |
| Clock skew or `unix_timestamp == 0` on rolling spend windows | Assuming `window_start == 0` means uninitialized or that an earlier timestamp resets `window_spent` | `plan_agent_spend` uses `window_spent == 0` as the exact collision-free uninitialized marker (every accepted spend has `amount > 0`), computes elapsed time with `i128` widening, and never resets an active window when `now < window_start`. |
| Cancel a hostile pending proposal | Rotating guardians just to clear one bad proposal | Any guardian or `owner` can call `RejectEscalation` (opcode `11`, even while paused) to mark a proposal `Rejected`, then call `PruneProposals` to remove it and refund rent to `owner`. |
| Close a wallet that still holds tokens in SPL Token ATAs | Calling `CloseWallet` before draining wallet-owned SPL Token accounts | `AgentWallet` supports arbitrary SPL mints without storing a fixed mint list on-chain, so `CloseWallet` verifies `sessions` and `escalations` are empty and closes the `AgentWallet` PDA itself. Always transfer out / drain wallet-owned SPL Token ATAs via `AgentSpend` or `ExecuteEscalation` before closing the wallet (though the PDA can be re-created with the same `(owner, salt)` if needed). |
| Reclaim rent from `RevokeSession` / `PruneProposals` | Passing a third-party address as `recipient` | `recipient` is pinned to `wallet.owner` so a guardian cannot redirect rent refunds. |
| Read wallet dashboard or one agent limit off-chain | Decoding every session and escalation just to check status | Use `fetchAllAgentWalletFixedPrefixes` (`dataSlice`) for the 75-byte fixed prefix, or `viewBlubberAccount` (`blubber-client/kit`) for zero-decode 3-level nested lookups (`viewed.data.get('sessions').get(agent)?.get('mint_limits').get(mint)`). |

## What Verus checks

`examples/05-agent-wallet/src/logic.rs` is compiled directly into the SBF `.so` binary and verified directly with Verus (`--no-cheating`, `25 verified, 0 errors`):

- **Rolling spend window (`validate_spend_window`, `plan_agent_spend`)** — proves `spend_window_inv` preservation (`0 < per_tx_cap <= window_cap`, `window_secs > 0`, `window_spent <= window_cap`), exact cap enforcement (`amount <= per_tx_cap`, `new_spent <= window_cap`), collision-free `window_spent == 0` initialization (including `now == 0` and negative timestamps), overflow-free `i128` window-reset arithmetic, window-start monotonicity (`window_spent > 0 && now >= window_start ==> next.window_start >= window_start`), and rejection on pause, inactive session, expiry, disallowed program, or zero amount.
- **Guardian quorum, queue cap, rejection, and epoch rotation (`validate_guardian_config`, `check_can_propose`, `check_can_approve`, `check_can_execute`, `check_can_reject`, `next_guardian_epoch`, `should_prune_proposal`)** — proves `1 <= threshold <= guardians_len <= 16`, `MAX_ESCALATIONS = 64` queue bound, guardian/owner rejection of pending proposals, duplicate-approval rejection, strict `proposal_epoch == wallet_epoch` matching, expiry enforcement, `approvals_len >= threshold`, strict epoch increment, and exact pruning criteria.
- **Lifecycle, pause, and headroom (`can_set_paused`, `can_close_wallet`, `next_proposal_id`, `register_session_headroom`, `propose_escalation_headroom`, `verify_agent_wallet_lifecycle`)** — proves guardian-pause / owner-unpause separation, empty-wallet close guard, overflow-free spare-byte headroom bounds (`<= 1,024 B`), and end-to-end lifecycle transition soundness.

## SBF v3 compute unit benchmarks

Measured against the compiled `blubber_example_agent_wallet.so` (`v3` target, `0` stack-frame warnings, max stack frame **`1,920 B`** on both v0 and v3) via `tests/mollusk.rs::sbf_v3_agent_wallet_cu_benchmarks`:

| Instruction | SBF v3 CU |
| --- | ---: |
| `InitWallet` (3 guardians, 512 B initial spare) | 8,458 |
| `RegisterSession` (1 program, 1 mint limit) | 8,228 |
| `AgentSpend` (3-level nested in-place update + SPL Token CPI + post-CPI full check) | 11,735 |
| `ProposeEscalation` (memo + 4 B calldata) | 5,134 |
| `ApproveEscalation` | 5,858 |
| `ExecuteEscalation` (quorum check + SPL Token CPI + post-CPI full check) | 15,132 |
| `UpdateGuardians` (3 guardians + epoch bump, `Grow::None`) | 6,399 |
| `PruneProposals` (1 proposal + `trim_with_safe_refund`) | 8,162 |
| `RevokeSession` (1 session + `trim_with_safe_refund`) | 6,321 |
| `CloseWallet` | 2,681 |

## Run the checks

```bash
# Schema contract check, host tests, Borsh 32 KiB comparison, and proptest
cargo run -p xtask -- codegen --check
cargo test -p blubber-example-agent-wallet --locked

# SBF v3 build, 3,840-byte stack check, and Mollusk SBF exploit + CU suite
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-agent-wallet --features sbf-tests --locked

# TypeScript typecheck and live LiteSVM E2E
npm run typecheck --workspace=@blubber-examples/agent-wallet
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/agent-wallet

# Verus formal verification of src/logic.rs (needs Rust 1.99.1)
verus --crate-type=lib --no-cheating examples/05-agent-wallet/src/logic.rs
```
