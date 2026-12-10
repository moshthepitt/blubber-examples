# Security and trust boundaries

Pinocchio gives you direct control over Solana account slices and zero macro overhead. That speed comes with a rule: every check Anchor hides in proc macros must be explicit.

This repository splits safety into two clean layers: checks Blubber runs automatically on every open, edit, and close, and checks each handler runs explicitly through [`crates/pinocchio-guard`](crates/pinocchio-guard/src/lib.rs).

## What Blubber enforces automatically

Every `T::with_read*`, `T::with_edit*`, `T::create_with_options`, and `T::with_close` call checks:

- Account ownership (`WrongOwner`), non-executable flag (`Unauthorized`), non-zero lamports (`Closed`, blocking same-transaction zero-lamport revival), writability (`NotWritable`), and exclusive borrows (`BorrowConflict`).
- Layout-bound 8-byte SHA-256 discriminator and account header lengths before any resize (`Discriminator`, `Truncated`, `UsedLength`, `AlreadyInitialized`).
- Live rent-exemption minimums, 10,240-byte single-transaction growth limits, 10 MiB storage cap, System Program identity + executable flag, and non-aliasing among `(state, payer, refund, system_program)`.
- Pre-funded PDA creation via `CreateAccountAllowPrefund`, neutralising 1-lamport dust front-running automatically.
- Header scrubbing (`[..12].fill(0)`), lamport drain with checked addition, owner transfer to System Program, and zero data length on `with_close`.
- Zero `unsafe` across `blubber`, `blubber-core`, `blubber-derive`, `pinocchio-guard`, and every example program (`#![forbid(unsafe_code)]`).

## What handlers enforce explicitly via `pinocchio-guard`

- **Signers and stored authorities:** `require_signer` + `require_authority` (including authorising close and refund destinations).
- **Canonical PDA derivation:** `require_canonical_pda` (`#[inline(never)]`, `find_program_address`) on creation, storing the canonical bump in the account's fixed prefix; `require_pda_address_with_bump` on every subsequent edit or close.
- **Domain account anti-aliasing:** `require_distinct` across domain roles (`vault_ata != beneficiary_ata`, `curve != fee_vault`, `state != authority`).
- **CPI program verification:** `require_program` checks exact program address and `executable()` before any SPL Token, ATA, or System CPI.
- **SPL Token validation:** `require_spl_token_account` checks owner is SPL Token, account is initialised and not frozen, mint matches, and authority matches.
- **Pre-created ATA griefing resistance:** `02-allowlist-vault` uses `CreateIdempotent` for the vault's Associated Token Account so an attacker cannot brick initialisation by creating the ATA first.
- **Exact instruction decoding:** cursor helpers (`take_*`, `take_str`, `require_eof`) reject truncated inputs, invalid UTF-8, invalid booleans, and trailing garbage bytes.
- **Fallible field reads and post-CPI checks:** handlers use `try_*` getters instead of panicking getters and call `with_read_checked` after external CPIs.

## Exploit classes tested in Mollusk

Every example's `tests/mollusk.rs` includes a `mod exploits` suite asserting both the exact expected `ProgramError` and atomic rollback (`resulting_accounts == input_accounts`, zero inner CPIs on preflight rejection):

- Missing required signer and wrong authority signer
- Wrong account owner and corrupted / cross-type discriminator (type cosplay)
- Re-initialisation of existing accounts and non-canonical PDA bumps
- 1-lamport dust pre-funded PDA and pre-created ATA griefing (must succeed cleanly)
- Duplicate / aliased accounts across roles
- Zero-lamport closed account revival and unauthorised close destination
- Spoofed System Program and SPL Token Program IDs
- Wrong mint, frozen token account, over-claim, expired quota, paused state, slippage exceeded, premature graduation
- Trailing garbage instruction bytes, rent shortfall, and 4,096-byte SBF stack-frame hygiene (`scripts/sbf-stack-check.sh`)

## Formal verification trust boundaries

| Layer | Mechanism | What is proved or checked |
| --- | --- | --- |
| Byte-moving storage core (`blubber-core`) | Verus (`--no-cheating`) + Kani + Miri + fuzzing | Layout integrity, bounds, UTF-8, sorted maps, no UB (see [`ASSURANCE.md`](https://github.com/moshthepitt/blubber/blob/main/ASSURANCE.md)) |
| `02-allowlist-vault/src/logic.rs` accounting | Verus (`--no-cheating`, directly on compiled Rust) | `total_claimed <= total_allocated`, `claimed <= max_amount`, exact outstanding conservation across upsert/claim/revoke, close safety, overflow-freedom across all `u64` inputs |
| `01-todo-notes` & `03-launchpad` pure logic | `proptest` stateful property tests | Monotonic IDs, headroom sufficiency, constant-product `k_after >= k_before` |
| Rust <-> TypeScript wire parity | `blubber-codegen --check` + `assert_ts_contract` + `.assertContract()` | Exact discriminator and minimum account length agreement between `rustc` and `ts/schema.ts` |
| Pinocchio entrypoint, PDA derivation, CPIs, rent, Solana runtime | Mollusk exploit suites + live `@solana/kit-plugin-litesvm` E2E | Explicitly outside Verus; verified end-to-end against compiled SBF `.so` binaries |

We verify `02-allowlist-vault/src/logic.rs` directly in Verus rather than maintaining a separate hand-translated Lean 4 model, so the verified source is the exact Rust compiled into the SBF binary.
