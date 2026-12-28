# 05-agent-wallet

Single-PDA AI-agent smart account and guardian multisig built with Pinocchio (`0.12`) and Blubber (`0.6.0`) on `@solana/kit` - featuring a 3-level nested Blubber schema (`Account -> FlatMap -> Record -> FlatMap + FlatSet + Str`).

The program enforces `#![forbid(unsafe_code)]`, runs with no heap allocator (`blubber::entrypoint!`), stays well within the `3,840 B` SBF stack-frame gate on both `v0` and `v3`, and proves all `25` rolling-window spend, expiry, pause, queue-cap, rejection, quorum, epoch-rotation and headroom items directly on `src/logic.rs` with Verus (`--no-cheating`).

## Why a single 3-level Blubber PDA?

Autonomous AI agents managing on-chain treasuries need delegated signing sessions with per-transaction caps, rolling time-window limits per SPL mint, target-program allowlists, expiries, and a guardian multisig escalation queue for above-cap transfers.

On Solana, traditional designs hit two walls:
- **Multi-PDA sprawl** - Splitting every `(agent, mint)` spending limit and every escalation proposal into its own PDA pays Solana's 128-byte account-header rent overhead on every account, explodes transaction account lists, and fragments RPC indexing.
- **Borsh 32 KiB SBF heap OOM** - Packing nested `BTreeMap` / `Vec` / `String` policies into one Borsh account forces the program to deserialize the entire tree onto Solana's 32 KiB default bump-allocator heap (`HEAP_LENGTH = 32,768 B`) just to increment a single `window_spent` counter. At 20 sessions x 4 mints + 24 proposals (~21 KiB on-chain), Borsh's deserialized heap footprint already exceeds `37,804 B` and OOMs.

Blubber edits nested maps, sets, lists, strings, and byte buffers directly in place on `&mut [u8]` with **0 B heap** and `O(log N)` binary search.

## Three-level nested layout

```text
AgentWallet PDA  (seeds = ["agent_wallet", owner, salt.to_le_bytes()])
discriminator: 1bc7a3bea2d091fe   MIN_ACCOUNT_LEN: 99 B
├── Fixed prefix (63 B + 16 B header = 79 B; RPC dataSlice / where: filterable)
│   ├── owner: Address
│   ├── salt: u64
│   ├── vault_bump: u8                  (canonical PDA bump; also SPL Token authority)
│   ├── threshold: u8                   (1 <= threshold <= guardians.len() <= 16)
│   ├── guardian_epoch: u32             (incremented on UpdateGuardians -> invalidates stale proposals)
│   ├── next_proposal_id: u64           (starts at 1, monotonically increasing)
│   ├── paused: bool                    (usable in RPC memcmp `where:` filters)
│   ├── active_sessions: u32            (fast fixed-prefix counter)
│   └── active_escalations: u32         (fast fixed-prefix counter)
├── guardians: FlatSet<Address>         (sorted unique guardian signer set, 0-byte values)
├── sessions: FlatMap<Address, AgentSession>            [Level 1]
│   └── AgentSession (#[blubber::record])               [Level 2]
│       ├── expires_at: FixedOption<i64>
│       ├── status: SessionStatus (#[blubber::record(fixed, padded)])
│       ├── label: Str                                  [Level 3]
│       ├── allowed_programs: FlatSet<Address>          [Level 3]
│       └── mint_limits: FlatMap<Address, SpendWindow>  [Level 3 -> Fixed]
│           └── SpendWindow { per_tx_cap, window_cap, window_secs, window_start, window_spent }
└── escalations: FlatMap<u64, Proposal>                 [Level 1]
    └── Proposal (#[blubber::record])                   [Level 2]
        ├── proposer, epoch, expires_at, amount, mint, destination
        ├── status: ProposalStatus (#[blubber::record(fixed, padded)])
        ├── memo: Str                                   [Level 3]
        ├── approvals: FlatSet<Address>                 [Level 3]
        └── calldata: FlatList<u8>                      [Level 3]
```

## Multi-PDA (Squads v4-style) vs Blubber 1-PDA rent comparison

Rent uses Solana's standard formula `((bytes + 128) * 6,960) / 1e9` SOL per account for a fleet of **5 guardians, 20 agent sessions x 4 mint limits (80 spending limits), and 24 escalation proposals (256 B calldata each)**:

| Architecture | Basis | Accounts (PDAs) | Account-header overhead (`128 B/acct`) | Total billable bytes | Rent (SOL) |
| --- | --- | ---: | ---: | ---: | ---: |
| Squads v4-style split PDAs (`1` multisig + `80` spending limits + `24` proposals + `24` vault txs) | **Modeled** (`~200 B` multisig, `~150 B` limit, `~160 B` proposal, `~500 B` vault tx) | 129 | 16,512 B (`0.1149 SOL`) | 44,552 B | 0.3101 SOL |
| Compact split PDAs (`1` multisig + `80` spending limits + `24` combined proposals) | **Modeled** (`~200 B` multisig, `~150 B` limit, `~450 B` combined proposal) | 105 | 13,440 B (`0.0935 SOL`) | 36,440 B | 0.2536 SOL |
| `05-agent-wallet` (`AgentWallet` 1-PDA) | **Measured** (`tests/contract.rs::borsh_32kib_heap_oom_comparison_vs_blubber`) | **1** | **128 B (`0.0009 SOL`)** | **22,103 B** (`21,975 B` data) | **0.1538 SOL** |

`RevokeSession` and `PruneProposals` also reclaim rent live via `.trim(RefundPolicy::IfRentExempt(recipient))`, refunding freed lamports directly to `owner`.

## Borsh 32 KiB SBF heap OOM comparison

Computed in `tests/contract.rs::borsh_32kib_heap_oom_comparison_vs_blubber` on the exact same 20-session x 4-mint + 24-proposal state: **wire sizes are directly measured** against `borsh` (`1.9.0`) and Blubber (`0.6.0`), while **Borsh SBF heap lower bounds are analytically computed** from `core::mem::size_of` and Rust `std::collections::BTreeMap` leaf node capacity (`B = 6`, 11 entries per leaf):

| Metric | Basis | Borsh (`BTreeMap` / `Vec` / `String`) | Blubber `0.6.0` (`AgentWallet`) |
| --- | --- | ---: | ---: |
| Serialized wire size | **Measured** | 21,255 B | 21,975 B (+3.4%) |
| Deserialize-only SBF heap lower bound | **Modeled** (`size_of` + `BTreeMap` leaves) | `>= 37,804 B` (**exceeds 32,768 B default heap -> OOM**) | **0 B** (`blubber::entrypoint!`) |
| Deserialize + `borsh::to_vec` heap lower bound | **Modeled** | `>= 59,059 B` | **0 B** (`blubber::entrypoint!`) |
| Mutate one nested `SpendWindow` | Architecture | Full tree deserialize + full account re-serialize | In-place `FlatMapMut::at_mut` (`Grow::None`) |

## Instructions

| Opcode | Name | Signers | Key accounts | Behaviour |
| --- | --- | --- | --- | --- |
| `0` | `InitWallet` | `owner`, `payer` | `wallet`, `owner`, `payer`, System | Creates canonical `AgentWallet` PDA (`[b"agent_wallet", owner, salt_le]`) with `INITIAL_SPARE_BYTES = 512` + guardian space and validates `1 <= threshold <= guardians.len() <= 16` into `FlatSet<Address>`. |
| `1` | `RegisterSession` | `owner`, `payer` | `wallet`, `owner`, `payer`, System | Owner-only (`.authorize(...)` before `Grow::Spare`) upsert of an `AgentSession` with nested `FlatSet<Address>` `allowed_programs` and `FlatMap<Address, SpendWindow>` `mint_limits`. |
| `2` | `RevokeSession` | `owner` or guardian | `wallet`, `authority`, `recipient` (`owner`) | Immediate kill switch removing an agent session and refunding freed rent to `owner` via `RefundPolicy::IfRentExempt`. |
| `3` | `AgentSpend` | `agent` | `wallet`, `agent`, `wallet_token`, `destination_token`, SPL Token | Enforces `!paused`, `Active`, expiry, program allowlist, `per_tx_cap`, and rolling `window_cap`; updates `SpendWindow` in place (`Grow::None`) and runs the signed SPL Token transfer CPI inside `cpi_locked`. |
| `4` | `ProposeEscalation` | `owner`, guardian, or active agent; `payer` | `wallet`, `proposer`, `payer`, System | Submits a `Proposal` (capped at `MAX_ESCALATIONS = 64` stored proposals) stamped with current `guardian_epoch`, UTF-8 `memo`, and binary `calldata` (`FlatList<u8>`). |
| `5` | `ApproveEscalation` | `guardian`, `payer` | `wallet`, `guardian`, `payer`, System | Records a guardian approval into `FlatSet<Address>` after checking `!paused`, `Pending`, matching `guardian_epoch`, non-expiry, and no double vote in `.authorize(...)` before `Grow::Spare`. |
| `6` | `ExecuteEscalation` | `owner` or guardian | `wallet`, `executor`, `wallet_token`, `destination_token`, SPL Token | Verifies `approvals.len() >= threshold`, matching `guardian_epoch`, non-expiry, and `destination_token == proposal.destination`; marks `Executed` before the SPL Token CPI inside `cpi_locked`. |
| `7` | `UpdateGuardians` | `owner`, `payer` | `wallet`, `owner`, `payer`, System | Rotates guardian `FlatSet<Address>` and threshold, incrementing `guardian_epoch` to invalidate all pending proposals from prior epochs (`Grow::None` when shrinking or keeping count). |
| `8` | `PruneProposals` | `owner` or guardian | `wallet`, `authority`, `recipient` (`owner`) | Drains up to `32` executed, rejected, stale-epoch, or expired proposals per instruction and refunds freed rent to `owner` via `RefundPolicy::IfRentExempt`. |
| `9` | `SetPaused` | `owner` or guardian | `wallet`, `authority` | Any guardian or owner may pause (`paused = true`); only `owner` may unpause (`paused = false`). |
| `10` | `CloseWallet` | `owner` | `wallet`, `owner`, `destination` (`owner`) | Closes an empty wallet (`sessions` and `escalations` both empty) via tombstone `close`, returning all lamports to `owner`. |
| `11` | `RejectEscalation` | `owner` or guardian | `wallet`, `authority` | Marks a `Pending` proposal `Rejected { rejected_at }` (`Grow::None`, allowed even while paused) so hostile proposals can be cancelled and drained by `PruneProposals` without rotating `guardian_epoch`. |

### Custom error codes (`AgentError`)

Disjoint from Blubber's `0xB100+` error codes and examples `01..04`:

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
| Read wallet dashboard or one agent limit off-chain | Decoding every session and escalation just to check status | Use `walletKit.fetchFixedPrefix` (`dataSlice`) for the 79-byte fixed prefix, or `walletKit.view(raw)` (`createAgentWalletKit(programId)`) for zero-decode 3-level nested lookups (`viewed.data.get('sessions').get(agent)?.get('mint_limits').get(mint)`). |

## What Verus checks

`examples/05-agent-wallet/src/logic.rs` is compiled directly into the SBF `.so` binary and verified directly with Verus (`--no-cheating`, `25 verified, 0 errors`):

- **Rolling spend window (`validate_spend_window`, `plan_agent_spend`)** - proves `spend_window_inv` preservation (`0 < per_tx_cap <= window_cap`, `window_secs > 0`, `window_spent <= window_cap`), exact cap enforcement (`amount <= per_tx_cap`, `new_spent <= window_cap`), collision-free `window_spent == 0` initialization (including `now == 0` and negative timestamps), overflow-free `i128` window-reset arithmetic, window-start monotonicity (`window_spent > 0 && now >= window_start ==> next.window_start >= window_start`), and rejection on pause, inactive session, expiry, disallowed program, or zero amount.
- **Guardian quorum, queue cap, rejection, and epoch rotation (`validate_guardian_config`, `check_can_propose`, `check_can_approve`, `check_can_execute`, `check_can_reject`, `next_guardian_epoch`, `should_prune_proposal`)** - proves `1 <= threshold <= guardians_len <= 16`, `MAX_ESCALATIONS = 64` queue bound, guardian/owner rejection of pending proposals, duplicate-approval rejection, strict `proposal_epoch == wallet_epoch` matching, expiry enforcement, `approvals_len >= threshold`, strict epoch increment, and exact pruning criteria.
- **Lifecycle, pause, and headroom (`can_set_paused`, `can_close_wallet`, `next_proposal_id`, `register_session_headroom`, `propose_escalation_headroom`, `verify_agent_wallet_lifecycle`)** - proves guardian-pause / owner-unpause separation, empty-wallet close guard, overflow-free spare-byte headroom bounds (`<= 1,024 B`), and end-to-end lifecycle transition soundness.

## SBF v3 compute unit benchmarks

Run `SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-agent-wallet --features sbf-tests sbf_v3_agent_wallet_cu_benchmarks -- --nocapture` after `bash scripts/sbf-stack-check.sh v3` to measure live per-instruction CU numbers against the compiled `blubber_example_agent_wallet.so`.

## Run the checks

```bash
# Schema contract check, host tests, Borsh 32 KiB comparison, and proptest
cargo run -p xtask -- codegen --check
cargo test -p blubber-example-agent-wallet

# SBF v3 build, 3,840-byte stack check, and Mollusk SBF exploit + CU suite
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-agent-wallet --features sbf-tests

# TypeScript typecheck and live LiteSVM E2E
npm run typecheck --workspace=@blubber-examples/agent-wallet
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/agent-wallet

# Verus formal verification of src/logic.rs (25 verified)
verus --crate-type=lib --no-cheating examples/05-agent-wallet/src/logic.rs
```
