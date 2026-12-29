# Security

Pinocchio doesn't run Anchor's account checks for you. If a handler skips a signer check, a PDA (program-owned address) check or a duplicate-account check, Solana will run the instruction anyway.

These examples split safety into two layers: checks Blubber runs on every account open, edit, CPI (cross-program call) lock and close, and application rules each handler checks with `blubber::guard::*`. I haven't run an external audit on these examples, so treat them as reference code.

## What Blubber checks

Every `pinocchio::create` and `pinocchio::account::<A>` call checks account ownership, writability, non-executable status, non-zero lamports (blocking same-transaction account revival), the 16-byte header (8-byte account type tag, used length, flags), pre-funded PDA creation, authorise-before-grow ordering, `cpi_locked` reentrancy locking across external calls, rent-exempt refund floors (`RefundPolicy::IfRentExempt`), and permanent closed markers (`[0xFF; 8]`) on `close`. Every crate forbids `unsafe` (`#![forbid(unsafe_code)]`).

For Blubber's full byte-engine trust model and formal proof inventory, see [`docs/trust-model.md`](https://github.com/moshthepitt/blubber/blob/main/docs/trust-model.md) and [`ASSURANCE.md`](https://github.com/moshthepitt/blubber/blob/main/ASSURANCE.md) in the main `blubber` repo.

## What each handler checks

Each handler uses `blubber::guard::*` for application rules Blubber can't infer on its own:

- **Signers, roles and refund pins** - `require_signer` and `require_authority` verify who can mutate state, pause, revoke, or receive rent refunds (`01`, `02` and `05` pin refunds to the stored owner/authority; `05` separates guardian pause/revoke from owner-only unpause/rotation).
- **PDA boundaries and token vaults** - creation handlers verify default PDA bumps with `require_canonical_pda`, create SPL Token vault ATAs (standard token accounts) with `CreateIdempotent` (safe even if pre-created), and reject any delegate or close authority on program vaults. `03-launchpad` isolates buyer SOL in a separate `sol_vault` PDA so account growth never touches user reserves.
- **Account aliasing and CPI targets** - `require_distinct` / `require_all_distinct` stop the same account from being passed in two roles; `require_program` checks both address and executable flag before calling System, SPL Token or ATA programs.
- **Exact payload parsing and custody rules** - `IxCursor` rejects short inputs, invalid booleans, bad UTF-8 and trailing bytes. Domain guards protect order-book custody (`04-clob` never lets the authority seize active user funds or trap withdrawals while paused), guardian epochs and queue limits (`05-agent-wallet`), and SPL Token transfers wrapped in `cpi_locked`.

## Attack classes tested

Every Pinocchio example's `tests/mollusk.rs` runs an exploit suite asserting both the exact `ProgramError` and that failed calls leave every account untouched:

- **Auth and account substitution** - missing signers, wrong authorities, foreign-owned accounts, wrong account type tags, swapped accounts, duplicate-role aliasing, and rent-refund redirects.
- **PDA and setup griefing** - non-default PDA bumps, re-init of live accounts, 1-lamport pre-funded PDAs (must succeed), and pre-created vault ATAs (must succeed).
- **Closed accounts and fake programs** - touching zero-lamport closed accounts, fake System / SPL Token / ATA program IDs, decoy non-ATA vaults, wrong mints, and frozen token accounts.
- **Order-book and custody attacks (`04-clob`)** - maker cancel hijacks, crossing maker-only orders, unfilled fill-or-kill orders, fee-eaten dust bids, ask quote+fee overflow, self-trade aborts, swap slippage violations, reclaiming rent below the 4 KiB minimum spare threshold, and closing non-empty seats or markets.
- **Smart-account and multisig attacks (`05-agent-wallet`)** - per-tx and rolling-window breaches (including timestamp `0`), disallowed programs/mints, guardian unpause attempts, double votes, below-quorum execution, destination swaps, replayed or stale-epoch proposals, and queue-limit overflow.
- **Malformed inputs and SBF limits** - trailing instruction bytes, rent shortfalls, and Solana stack frames over `3,840 B` (`scripts/sbf-stack-check.sh` on both `v0` and `v3`; measured v0.7 peaks: `01` `1,600 B`, `02` `1,536 B`, `03` `896 B`, `04` `2,816 B`, `05` `1,728 B`).

## What Verus checks (and doesn't check)

| Layer | Tool | What it checks |
| --- | --- | --- |
| Blubber storage core (`blubber-core`) | Verus (`--no-cheating`), Kani, Miri, fuzzing | Byte layout, bounds, UTF-8, sorted maps/sets and no undefined behaviour ([`ASSURANCE.md`](https://github.com/moshthepitt/blubber/blob/main/ASSURANCE.md)) |
| `02-allowlist-vault/src/logic.rs` | Verus (`--no-cheating`) | `total_claimed <= total_allocated`, `claimed <= max_amount`, exact totals and expiry preservation across upsert/claim/revoke, close safety, no `u64` overflow (`8` verified) |
| `04-clob/src/logic.rs` | Verus (`--no-cheating`) | Price-time key round-trips and tail order, additive lot and ceiling fee maths, per-seat order cap, ask overflow and dust-bid guards, base/quote/fee custody conservation, close and 4 KiB shrink guards (`63` verified) |
| `05-agent-wallet/src/logic.rs` | Verus (`--no-cheating`) | Rolling spend-window rules (clock skew, `i128` reset, per-tx and window caps), pause/expiry/program guards, guardian quorum, queue cap, duplicate-vote and stale-epoch rejection, lifecycle soundness (`25` verified) |
| Property tests (`01` to `05`) | `proptest` | Map/vault conservation, constant-product `k` never drops, split-fill additivity, rolling-window clock-skew safety |
| Rust & TypeScript schema match | `xtask codegen --check`, `.assertContract()` | Exact account type tag, minimum length, fixed-prefix length and schema match between `rustc` and `ts/schema.ts` |
| Entrypoints, PDAs, CPIs, rent & runtime | Mollusk & LiteSVM | Outside Verus; verified against the compiled `.so` binaries |

Verus runs directly on `02`, `04` and `05`'s `src/logic.rs` files (`96` verified items total, no separate proof model), so the proved code is the exact Rust compiled into the SBF binaries.
