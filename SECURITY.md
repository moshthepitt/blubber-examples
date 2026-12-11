# Security

Pinocchio does not run Anchor's account checks for you. If a handler skips a signer check, a PDA check, or a duplicate-account check, Solana will run the instruction anyway.

These examples split safety into two layers: checks Blubber runs on every account open, edit and close, and checks each handler runs through [`crates/pinocchio-guard`](crates/pinocchio-guard/src/lib.rs).

## Checks Blubber runs

Every call to `with_read*`, `with_edit*`, `create_with_options` and `with_close` checks:

- **Account state:** the account is owned by this program, is not executable, has non-zero lamports (blocking same-transaction revival of closed accounts), is writable for edits, and has no conflicting runtime borrow.
- **Account header:** the 8-byte discriminator and used byte length match the Rust schema before any resize happens.
- **Creation and growth:** the account meets rent exemption, stays within Solana's 10,240-byte single-transaction growth limit and 10 MiB max size, uses the real executable System Program, and does not alias the state account with the payer, refund recipient, or System Program.
- **Pre-funded PDAs:** `create_with_options` handles accounts that already hold lamports, so sending 1 lamport to a PDA before creation cannot block initialisation.
- **Closing:** `with_close` zeroes the 12-byte header, moves all lamports with checked addition, assigns the account back to the System Program, and shrinks data length to zero.
- **Memory safety:** `blubber`, `blubber-core`, `blubber-derive`, `pinocchio-guard` and every example program forbid `unsafe` (`#![forbid(unsafe_code)]`).

## Checks each handler runs

Each instruction handler uses `pinocchio-guard` for application rules Blubber cannot infer on its own:

- **Signers and authorities:** `require_signer` checks that an account signed the transaction, and `require_authority` matches that signer against the stored authority. Close handlers check both the signer and the rent refund destination.
- **PDAs:** creation handlers derive the canonical bump with `require_canonical_pda` (`find_program_address`) and store it in the account. Later instructions verify the address cheaply with `require_pda_address_with_bump` using the stored bump.
- **Duplicate accounts:** `require_distinct` rejects passing the same account in two roles, such as source and destination token accounts or curve and fee vault.
- **CPI targets:** `require_program` checks both the address and executable flag before calling SPL Token, the Associated Token Account program, or the System Program.
- **SPL Token accounts:** `require_spl_token_account` checks that an account is owned by SPL Token, is initialised, is not frozen, holds the expected mint, and has the expected owner. Program vault ATAs use `require_spl_token_vault_ata`, which also checks the canonical ATA address from the stored bump and rejects any delegate or close authority.
- **Separate SOL reserve vault:** `03-launchpad` holds buyers' SOL reserves in a dedicated System-owned PDA (`[b"sol_vault", mint]`) instead of co-mingling them with `Curve`'s rent balance, so post-buy account growth charges `payer` rather than absorbing buyer reserves.
- **Pre-created token accounts:** `02-allowlist-vault` creates the vault's Associated Token Account with `CreateIdempotent`, so pre-creating that token account cannot block vault setup.
- **Exact instruction parsing:** cursor helpers (`take_*`, `take_str`, `require_eof`) reject short payloads, invalid booleans, invalid UTF-8, and trailing bytes.
- **Fallible reads and post-CPI checks:** handlers use `try_*` field getters instead of panicking getters, and `02-allowlist-vault`'s claim handler calls `with_read_checked` after its SPL Token CPI.

## Attacks covered by the tests

Every example's `tests/mollusk.rs` has an `exploits` module that checks both the exact `ProgramError` and that failed instructions leave every account untouched:

- Missing signer and wrong authority signer
- Account owned by another program, wrong discriminator, or swapped account type
- Re-creating an already initialised account and using a non-canonical PDA bump
- Sending 1 lamport to a PDA before creation and pre-creating the vault ATA before setup (both must succeed)
- Passing the same account twice in different roles
- Touching a zero-lamport closed account and redirecting close rent to an attacker
- Passing a fake System Program or fake SPL Token Program
- Wrong token mint, decoy non-ATA vault token account, frozen token account, claiming above quota, claiming after expiry, acting while paused, breaking slippage limits, graduating early, re-graduating, and launching a curve without the mint signing
- Trailing bytes in instruction data, underfunded rent, and SBF stack frames over 4,096 bytes (`scripts/sbf-stack-check.sh`)

## What Verus checks (and does not check)

| Layer | Tool | What it checks |
| --- | --- | --- |
| Blubber storage core (`blubber-core`) | Verus (`--no-cheating`), Kani, Miri, fuzzing | Byte layout, bounds, UTF-8, sorted maps and no UB (see [`ASSURANCE.md`](https://github.com/moshthepitt/blubber/blob/main/ASSURANCE.md)) |
| `02-allowlist-vault/src/logic.rs` | Verus (`--no-cheating`) | Single-step transition invariants under the vault/quota preconditions: `total_claimed <= total_allocated`, `claimed <= max_amount`, exact totals and expiry preservation across upsert, claim and revoke, close safety, and no `u64` overflow |
| `01-todo-notes`, `02-allowlist-vault` and `03-launchpad` properties | `proptest` | Next task ID overflow, headroom sizing, multi-entry map conservation (`sum(quota_remaining) == vault_outstanding`), and `virtual_sol * virtual_tokens` never shrinking on buys |
| Rust and TypeScript schema match | `xtask codegen --check`, `assert_ts_contract`, `.assertContract()` | Exact discriminator and minimum account length match between `rustc` and `ts/schema.ts` |
| Entrypoints, PDAs, CPIs, rent and runtime | Mollusk and `@solana/kit-plugin-litesvm` | Outside Verus; tested against the compiled `.so` binaries |

Verus checks `02-allowlist-vault/src/logic.rs` directly instead of a separate proof file, so the code being proved is the exact Rust compiled into the SBF binary.
