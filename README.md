# blubber-examples

Four Solana programs built with [Pinocchio](https://github.com/anza-xyz/pinocchio) (`0.12`) and [`blubber`](https://crates.io/crates/blubber) (`0.5.0`): a task board, an allowlist vault, a token launchpad and an on-chain order book.

Every program in this repo enforces `#![forbid(unsafe_code)]` and runs with no heap allocator (`no_allocator!()`). Peak SBF (Solana's on-chain bytecode) stack frames stay at or below `3,008 B` on both v0 and v3, well under Solana's `4,096 B` limit. Each example generates its `@solana/kit` TypeScript client straight from Rust metadata (`blubber-codegen`) and includes an adversarial exploit suite plus live LiteSVM (in-process Solana VM) tests. I haven't run an external audit on these examples, so treat them as reference code.

The flagship example (`04-clob`) is a central limit order book that settles maker fills inline with no off-chain crank. A 10-fill sweep runs in **12,159 CU** (compute units) flat from 500 to 10,000 resting orders per side, and `ReclaimRent` trims idle tail space in **894 CU**. At 2,048 orders per side and 128 seats, rent beats both Phoenix and Manifest (two mainnet Solana order books). [Verus](https://github.com/verus-lang/verus) (`--no-cheating`) proves all 63 matching, fee and custody items on the exact Rust compiled into the `.so` program binary.

- **Security model, exploit tests and Verus scope** - Read [`SECURITY.md`](SECURITY.md).
- **Coding agents** - Start at [`llms.txt`](llms.txt).

## Pick an example

| Example | Pick this when you need | Key techniques and checks |
| --- | --- | --- |
| [`01-todo-notes`](examples/01-todo-notes/src/lib.rs) | Growable strings/lists, padded enums, rent refunds, safe account close | `List<Task>`, `#[blubber(padded)]` enum, `Option<Str>` vs `FixedOption<i64>`, `pinocchio::trim`, `pinocchio::close`, fixed-field RPC filters (`where:`), max `1,920 B` stack |
| [`02-allowlist-vault`](examples/02-allowlist-vault/src/lib.rs) | Sorted maps, SPL Token Cross-Program Invocations (CPIs), Program Derived Address (PDA) rent payers, Verus accounting proofs | `Map<Address, QuotaEntry>`, `Payer::Pda`, `CreateIdempotent`, SPL Token CPIs, Verus `--no-cheating` on `src/logic.rs` (`8` verified), max `1,920 B` stack |
| [`03-launchpad`](examples/03-launchpad/src/lib.rs) | Fixed-prefix RPC byte-range streaming (`dataSlice`), multi-account registries, Rust indexer | `load_fixed_prefix` price streaming, in-place fixed map updates (`SliceFixedMapMut`), separate SOL reserve PDA, variable graduation enum, `AccountsRegistry`, [Rust indexer](examples/03-launchpad/indexer/src/lib.rs), max `1,280 B` stack |
| [`04-clob`](examples/04-clob/README.md) | Full order book, batch map updates, disjoint slot edits, Phoenix/Manifest comparison | 4 static PDAs, best-at-tail `Map<u128, OrderSlot>`, `pop_last_n` sweeps, `remove_sorted`/`extend_sorted` requotes, multi-slot settlement (`get_disjoint_by_index_mut`), inline `Swap`, lazy wire views (`blubber-client/view`), Verus `--no-cheating` (`63` verified), [Rust indexer](examples/04-clob/indexer/src/lib.rs), max `3,008 B` stack |

## Shared helpers

- [`crates/pinocchio-guard`](crates/pinocchio-guard/src/lib.rs) - Single-file `#![no_std]` guard crate for signers, stored authorities, PDAs, duplicate accounts, CPI program IDs, SPL Token accounts and exact payload parsing. If you fork an example into its own repo, copy this file as `src/guard.rs`, remove `#![no_std]`, and remove `#[cfg(feature = "spl-token")]` when using SPL Token.
- [`crates/test-support`](crates/test-support/src/lib.rs) - Host-only Mollusk (SBF test harness) helpers.
- [`xtask`](xtask/src/main.rs) - Regenerates and checks all four `ts/schema.ts` files (`cargo run -p xtask -- codegen [--check]`).

## Run the checks

This workspace points `Cargo.toml` and `examples/*/ts/package.json` at a sibling `../blubber` checkout for local development (run `npm --prefix ../blubber/clients/typescript ci --ignore-scripts && npm --prefix ../blubber/clients/typescript run build` first so `dist/` exists). Standalone forks outside this workspace can depend on `0.5.0` from crates.io and npm.

Everything is green when every command below exits 0 with zero clippy warnings, zero SBF stack warnings (`<= 3,840 B` on v0 and v3), zero Verus errors, and all 14 TypeScript tests passing (6 off-chain codec tests plus 8 live LiteSVM tests):

```bash
# 1. Host tests, lints and schema drift check (Rust 1.100.0; no SBF tools needed)
cargo run -p xtask -- codegen --check
cargo clippy --workspace --all-targets --features sbf-tests --locked -- -D warnings
cargo test --workspace --locked

# 2. SBF builds, 3,840 B stack-frame checks (v0 and v3) and Mollusk exploit + lifecycle suites (cargo-build-sbf 4.0.0 / platform-tools v1.53)
SBF_OUT_DIR="$PWD/target/sbf-out-v0" bash scripts/sbf-stack-check.sh v0
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test --workspace --features sbf-tests --locked

# 3. TypeScript typecheck and tests against the compiled .so files (Node 22.18+)
npm ci --ignore-scripts
REQUIRE_SBF=1 npm test

# 4. Verus proofs on the exact SBF logic files (Verus 0.2026.10.18.7d82994 + Rust 1.99.1)
verus --crate-type=lib --no-cheating examples/02-allowlist-vault/src/logic.rs
verus --crate-type=lib --no-cheating examples/04-clob/src/logic.rs
```
