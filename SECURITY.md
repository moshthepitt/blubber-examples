# Security

Pinocchio doesn't run Anchor's account checks for you. If a handler skips a signer check, a PDA (program-owned address) check or a duplicate-account check, Solana will run the instruction anyway.

These examples split safety into two layers: checks Blubber `0.8.1` runs on every account create, open, edit, elastic grow, capped trim, `cpi_locked`, migration, typed instruction decode (`guard::decode_ix`) and close, and domain rules each handler checks with `blubber::guard::*` and Anza's `pinocchio-token` / `pinocchio-token-2022`.

## What Blubber `0.8.1` checks

Every `pinocchio::create` and `pinocchio::open::<A>` call checks account ownership, writability, non-executable status, non-zero lamports (blocking same-transaction account revival), the 16-byte header (8-byte account type tag, used length, flags), pre-funded PDA creation, mandatory authorization before returning a persistent `Handle<'a, A>` (`40 B`, zero auth bypasses), monotonic `(data_len, edit_gen)` latching, eager funding validation on `reserve` / `edit_grow`, fail-closed `O(1)` `cpi_locked` across 1..=4 handles, Verus-verified surplus-safe capped rent refunds on `trim(Some(recipient))` preventing surplus SOL or CPI-deposit siphoning, stale-byte-proof zero-filled `Handle::migrate`, and permanent closed tombstones (`[0xFF; 8]`) on `close` / `tombstone`. Every crate forbids `unsafe` (`#![forbid(unsafe_code)]`).

For Blubber's full byte-engine trust model and formal proof inventory, see [`docs/trust-model.md`](https://github.com/moshthepitt/blubber/blob/main/docs/trust-model.md) and [`ASSURANCE.md`](https://github.com/moshthepitt/blubber/blob/main/ASSURANCE.md) in the main `blubber` repo.

## What each handler checks

Each handler uses `blubber::guard::*` (domain-agnostic account guards plus `guard::decode_ix::<Ix>` for Wire Format v2 instruction enums) and Anza's `pinocchio-token` / `pinocchio-token-2022` for application rules Blubber keeps out of core:

- **Signers, roles and refund pins** - `require_signer` and `require_authority` run inside `pinocchio::open`'s mandatory auth closure before any mutation or resize. Single-owner shrinks (`01`, `02`, `05`, `07`, `09`, `10` `Position`, `11`) pass `Some(owner)` to `Handle::trim` (with surplus-SOL capping); shared or permissionless shrinks (`WriteAppData`, `DisputeOutcome`, `SettlePnl`, `Liquidate`, `10` `Pool`, `07` `Asset` with `AppData`, `08` executable `bond_recipient`) pass `None`.
- **PDA boundaries and SPL Token vaults** - creation handlers verify canonical PDA bumps via `require_canonical_pda` / `pinocchio::create(..., Some(seeds), ...)`, create vault ATAs with `CreateIdempotent`, and validate every SPL Token account with Anza's `pinocchio_token::state::Account::from_account_view` (enforcing exact 165 B SPL Token ownership rejecting Token-2022 TLVs, `AccountState::Initialized`, mint, owner, and `!has_delegate() && !has_close_authority()` on vaults; `12-percolator` additionally pairs `pinocchio-token-2022` with a strict TLV allowlist).
- **Account aliasing and CPI targets** - `require_distinct(&[&Address])` prevents same-account role aliasing; `require_program` verifies both address and executable flag before calling System, SPL Token or ATA programs.
- **Universal `cpi_locked` discipline** - EVERY CPI while holding any open `Handle` is wrapped in `pinocchio::cpi_locked` (1..=4 handles) and audited statically by `cargo run -p xtask -- check-handlers`.
- **Never `trim(Some(recipient))` before a CPI touching `recipient`** - commit edits, run CPIs inside `cpi_locked`, then call `handle.trim(Some(recipient))` afterward so Solana's pre-CPI lamport-balance check never sees a one-sided debit.

## Automated 22-vector compiled-`.so` adversarial audit (`test-support::Harness`)

`crates/test-support` wraps `mollusk-svm`'s `MolluskContext` with mainnet `6_960` lamports/byte rent, embedded `token.so` & `token_2022.so`, and automatic post-step invariant checks (exact lamport & SPL supply conservation, `A::verify` on every live Blubber account, monotonic `edit_gen`, zero leaked `FLAG_CPI_LOCK`, and rent-exemption). `Harness::audit` / `Harness::audit_with` automatically dry-runs 22 differential exploit probes against compiled `.so` binaries:
- Signer stripping & substitution, writability stripping, wrong owner, bad discriminator, cross-schema cosplay, canonical tombstone & zero-lamport revival, armed `FLAG_CPI_LOCK`, surplus-SOL rent siphoning, spare-hit fake-System / unsigned-payer bypass, dirty-spare migration, 1-lamport prefund & re-init replay, executable CPI program spoofing, frozen/delegated/close-authority/Token-2022-TLV vault hijacking, 1-atom close dust DoS, pairwise account aliasing, and instruction wire truncation/trailing-byte fuzzing.

## What Verus checks (and doesn't check)

| Layer | Tool | What it checks |
| --- | --- | --- |
| Blubber storage core (`blubber-core` + `verus-consumer`) | Verus (`--no-cheating --rlimit 60`), Kani (37), Miri (6 shards), fuzzing | Byte layout, `chunked_list` 2-layer framing, `envelope`, `rent_math`, `transform`, `struct_dir`, `strided`, `codec`, and zero UB (`827` verified items) |
| `02-allowlist-vault/src/logic.rs` | Verus (`--no-cheating`) | Quota totals, expiry preservation, close safety, no `u64` overflow (`8` verified) |
| `04-clob/src/logic.rs` | Verus (`--no-cheating`) | Price-time keys, additive lot/ceiling fee math, custody conservation (`63` verified) |
| `05-agent-wallet/src/logic.rs` | Verus (`--no-cheating`) | Rolling spend-window rules, guardian quorum, queue cap, epoch checks (`25` verified) |
| `07-plugin-asset/src/logic.rs` | Verus (`--no-cheating`) | Transfer isolation, freeze locks, royalty schedules, `ItemStack` conservation (`45` verified) |
| `08-prediction-market/src/logic.rs` | Verus (`--no-cheating`) | Ceiling fees, FPMM monotonicity, NegRisk bounds, dispute & payout solvency (`81` verified) |
| `09-margin-account/src/logic.rs` | Verus (`--no-cheating`) | Drift-mirror risk weights, funding rounding, zero-sum perp trades, liquidations (`90` verified) |
| `10-sparse-clmm` (`src/state.rs` + `src/logic.rs`) | `cargo verus verify` (`--no-cheating --rlimit 60`) | Stateless `#[blubber::account(verus)]` (`Pool`, `Position`, `BinState`, `BinId`; **0 mirror structs**), Q64.64 pricing, exact-pull 0-atom inflation immunity, constant-sum swaps, and direct `&mut [u8]` `Pool` byte kernels (`233` verified) |
| `11-ore-clone/src/logic.rs` | Verus (`--no-cheating`) | Deploy mass, Solo/Split conservation, void/refund fallback, 5M ORE supply cap (`87` verified) |
| `12-percolator` (`src/state.rs` + `src/engine.rs`) | `cargo verus verify` (`--no-cheating --rlimit 60`) | Stateless `#[blubber::account(verus)]` (`Clearinghouse`, `TraderAccountV1`, `TraderAccount`; **0 mirror structs**), fee waterfall, dead-share + epoch LP insurance, linear warmup (upstream `percolator-lean` `#22`), monotonic haircut, `O(1)` ADL + lossless `wiped_epochs`, Sybil non-extraction (upstream `percolator-lean` `#24`), strict oracle cap/slot (upstream `percolator-lean` `#82/#36/#78`), flat-exit liveness, and direct `&mut [u8]` kernels (`256` verified) |
| Rust & TypeScript schema match | `xtask codegen --check`, `.assertContract()` | Exact discriminator, min length, fixed-prefix length, and schema match between `rustc` and `ts/schema.ts` |
| Static handler & doc audit | `xtask check-handlers` & `check-docs` | Zero auth bypasses, zero deleted legacy APIs, zero stale Blubber versions, zero `.copy_within(`, `#![forbid(unsafe_code)]`, `cpi_locked` discipline, and stack-table parity |
| Entrypoints, PDAs, CPIs, rent & runtime | Mollusk & LiteSVM | Verified directly against compiled SBF `.so` binaries (`<= 3,840 B` stack on both v0 and v3) |
