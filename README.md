# blubber-examples

Five full Solana programs built with [Pinocchio](https://github.com/anza-xyz/pinocchio) (`0.12`) and [`blubber`](https://crates.io/crates/blubber) (`0.6.0`) - a task board, an allowlist vault, a token launchpad, an on-chain order book and a single-PDA AI-agent smart account - plus an Anchor `&mut [u8]` drop-in library (`06-anchor-dropin`) with same-PDA migration and Codama codegen.

Every program in this repo enforces `#![forbid(unsafe_code)]`, runs with no heap allocator (`blubber::entrypoint!`), and uses Blubber's built-in `blubber::guard::*` checks directly. Peak SBF (Solana's on-chain bytecode) stack frames stay under Solana's `4,096 B` limit (`<= 3,840 B` gate on both v0 and v3). All six examples generate their `@solana/kit` TypeScript clients straight from Rust metadata (`blubber-codegen`), and the five Pinocchio programs (`01` to `05`) each include an adversarial exploit suite plus live LiteSVM (in-process Solana VM) tests. I haven't run an external audit on these examples, so treat them as reference code.

The flagship example (`04-clob`) is a central limit order book that settles maker fills inline with no off-chain crank. [Verus](https://github.com/verus-lang/verus) (`--no-cheating`) proves all 63 matching, fee and custody items on the exact Rust compiled into the `.so` program binary.

- **Security model, exploit tests and Verus scope** - Read [`SECURITY.md`](SECURITY.md).
- **Coding agents** - Start at [`llms.txt`](llms.txt).

## Pick an example

| Example | Pick this when you need | Key techniques and checks |
| --- | --- | --- |
| [`01-todo-notes`](examples/01-todo-notes/README.md) | Growable strings/lists, padded enums, rent refunds, safe account close | `FlatList<Task>`, `#[blubber::record(fixed, padded)]` enum, `Option<Str>` vs `FixedOption<i64>`, `pinocchio::account().authorize().grow().edit()`, `RefundPolicy::IfRentExempt`, tombstone `close`, fixed-field RPC filters (`where:`) |
| [`02-allowlist-vault`](examples/02-allowlist-vault/README.md) | Sorted maps, SPL Token Cross-Program Invocations (CPIs), Program Derived Address (PDA) rent payers, Verus accounting proofs | `FlatMap<Address, QuotaEntry>`, `Payer::Pda`, `CreateIdempotent`, `cpi_locked` around SPL Token CPIs, `RefundPolicy::IfRentExempt`, Verus `--no-cheating` on `src/logic.rs` (`8` verified) |
| [`03-launchpad`](examples/03-launchpad/README.md) | Fixed-prefix RPC byte-range streaming (`dataSlice`), multi-account registries, Rust indexer | Fixed-prefix price streaming (`Curve.decodeFixedPrefix` / `decode_curve_fixed_prefix`), `ChunkedList<Str>`, `FlatList<FeeShare>`, `FlatMap<Address, u64>`, separate SOL reserve PDA, variable graduation enum, `AccountsRegistry`, [Rust indexer](examples/03-launchpad/indexer/src/lib.rs) |
| [`04-clob`](examples/04-clob/README.md) | Full order book, batch map updates, disjoint slot edits, Phoenix/Manifest comparison | 4 static PDAs, best-at-tail `FlatMap<u128, OrderSlot>`, `pop_last_n` sweeps, `remove_sorted`/`extend_sorted` requotes, multi-slot settlement (`get_disjoint_mut`), inline `Swap` with `cpi_locked`, lazy wire views (`kitAccount.view`), Verus `--no-cheating` (`63` verified), [Rust indexer](examples/04-clob/indexer/src/lib.rs) |
| [`05-agent-wallet`](examples/05-agent-wallet/README.md) | 3-level nested smart account, AI-agent rolling spend limits, guardian multisig, Borsh 32 KiB heap comparison | Single `AgentWallet` PDA (`Account -> FlatMap -> Record -> FlatMap + FlatSet + Str`), sorted unique `FlatSet<Address>` for guardians/programs/approvals, `FlatList<u8>` calldata, epoch-based stale proposal invalidation, in-place `SpendWindow` edits, `cpi_locked`, `RefundPolicy::IfRentExempt`, Verus `--no-cheating` on `src/logic.rs` (`25` verified) |
| [`06-anchor-dropin`](examples/06-anchor-dropin/README.md) | Cut Anchor rent 80-90% without leaving Anchor or changing PDA addresses | Drop-in library for Anchor `try_borrow_mut_data()?`, `FlatMap<Address, u64>` + `ChunkedList<Str>`, 3-key `get_disjoint_mut`, same-PDA Borsh (`migrate_from_prefix`) and `#[account(zero_copy)]` slab (`write_migrated_slice`) migrations with rent refund, generated `@solana/kit` + Codama (`codama-accounts.ts`) adapters |

## Shared helpers

- [`blubber::guard`](https://crates.io/crates/blubber) - Built into `blubber` (`0.6.0`): `#![no_std]` checks for signers, stored authorities, PDAs, duplicate accounts, CPI program IDs, SPL Token accounts and exact payload parsing (`IxCursor`). No local guard crate needed.
- [`crates/test-support`](crates/test-support/src/lib.rs) - Host-only Mollusk (SBF test harness) helpers.
- [`xtask`](xtask/src/main.rs) - Regenerates and checks all six `ts/schema.ts` files plus `06-anchor-dropin/ts/codama-accounts.ts` (`cargo run -p xtask -- codegen [--check]`).

## Run the checks

Everything is green when every command below exits 0 with zero clippy warnings, zero SBF stack warnings (`<= 3,840 B` on v0 and v3), zero Verus errors, and all 18 TypeScript tests passing (9 off-chain codec tests plus 9 live LiteSVM tests):

```bash
# 1. Host tests, lints and schema drift check (no SBF tools needed)
cargo fmt --all -- --check
cargo run -p xtask -- codegen --check
cargo clippy --workspace --all-targets --features sbf-tests -- -D warnings
cargo test --workspace

# 2. SBF builds, 3,840 B stack-frame checks (v0 and v3) and Mollusk exploit + lifecycle suites
SBF_OUT_DIR="$PWD/target/sbf-out-v0" bash scripts/sbf-stack-check.sh v0
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test --workspace --features sbf-tests

# 3. TypeScript typecheck and tests against the compiled .so files (Node 22.18+)
npm ci --ignore-scripts
REQUIRE_SBF=1 npm test

# 4. Verus proofs on the exact SBF logic files
verus --crate-type=lib --no-cheating examples/02-allowlist-vault/src/logic.rs
verus --crate-type=lib --no-cheating examples/04-clob/src/logic.rs
verus --crate-type=lib --no-cheating examples/05-agent-wallet/src/logic.rs
```
