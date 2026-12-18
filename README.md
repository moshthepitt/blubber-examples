# blubber-examples

Four Solana programs built with [Pinocchio](https://github.com/anza-xyz/pinocchio) (`0.12`), [`blubber`](https://crates.io/crates/blubber) (`0.5.0`), [`blubber-codegen`](https://crates.io/crates/blubber-codegen) (`0.5.0`) and [`blubber-client`](https://www.npmjs.com/package/blubber-client) (`0.5.0`) on `@solana/kit`.

Pinocchio gives you direct control over account bytes with low compute cost, while Blubber lets you store growable lists, strings and maps inside one account. Because Pinocchio doesn't run Anchor's account checks for you, every example wires its safety checks explicitly, generates its TypeScript client from the Rust schema, and runs security and end-to-end tests against compiled SBF binaries.

All four programs forbid `unsafe`, run without a heap allocator (`no_allocator!()`), and pass a 3,840-byte SBF stack-frame check on both `v0` and `v3`.

Jump straight to what you need:

- **Checking security rules, exploit tests or Verus proof scope** - Read [`SECURITY.md`](SECURITY.md).
- **Working as a coding agent** - Start at [`llms.txt`](llms.txt).
- **Need lists, strings, padded enums, `trim` or `close`** - Open [`examples/01-todo-notes`](examples/01-todo-notes/src/lib.rs).
- **Need SPL Token CPIs, PDA rent payers or Verus accounting proofs** - Open [`examples/02-allowlist-vault`](examples/02-allowlist-vault/src/lib.rs).
- **Need fixed-prefix RPC streaming (`dataSlice`), multi-account registries or a Rust indexer** - Open [`examples/03-launchpad`](examples/03-launchpad/src/lib.rs).
- **Need a full order book, batch map updates, disjoint slot edits or benchmarks vs Phoenix and Manifest** - Open [`examples/04-clob`](examples/04-clob/README.md).

## Examples

| Example | What it builds | What it shows |
| --- | --- | --- |
| [`examples/01-todo-notes`](examples/01-todo-notes/src/lib.rs) | Per-owner task board | Growing and editing strings and task lists in place, padded enums, `Option<Str>` vs `FixedOption<i64>`, pruning tasks with `pinocchio::trim` rent refunds, filtering accounts with `where:`, and safe account closing with `pinocchio::close` |
| [`examples/02-allowlist-vault`](examples/02-allowlist-vault/src/lib.rs) | SPL Token allowlist and claim vault | Storing per-user quotas in one `Map<Address, QuotaEntry>`, reserving spare bytes up front, paying rent growth from a PDA (`Payer::Pda`), creating the vault token account with `CreateIdempotent`, SPL Token CPIs, and verifying `src/logic.rs` directly with Verus |
| [`examples/03-launchpad`](examples/03-launchpad/src/lib.rs) | Bonding-curve token launchpad and Rust indexer | Keeping swap reserves in the fixed prefix so clients can stream prices over RPC with `dataSlice` (partial byte-range fetches via `load_fixed_prefix`), updating presale caps in place with `SliceFixedMapMut`, holding buyer SOL in a separate vault PDA, storing fee splits and growing tags in the same account, switching to a variable enum on graduation, decoding multiple account types with `AccountsRegistry`, and decoding raw bytes in Rust ([`indexer/`](examples/03-launchpad/indexer/src/lib.rs)) |
| [`examples/04-clob`](examples/04-clob/README.md) | Central limit order book (settles inline with no crank/keeper) and Rust indexer | Four static PDAs (`MarketHeader`, `BidsBook`, `AsksBook`, `Seats`) with best-at-tail `Map<u128, OrderSlot>` books, `pop_last_n` best-bid/best-ask (BBO) sweeps, atomic batch cancel-and-post market-maker requotes, `SliceFixedMapMut::get_disjoint_by_index_mut` multi-maker settlement, inline wallet-to-wallet `Swap`, threshold-gated `pinocchio::trim` (shrinking unused tail space to refund rent), `blubber-client/view` (reading single fields straight from raw bytes), Verus-verified `src/logic.rs`, and a Rust indexer ([`indexer/`](examples/04-clob/indexer/src/lib.rs)) |

## Shared helpers

- [`crates/pinocchio-guard`](crates/pinocchio-guard/src/lib.rs) - single-file `#![no_std]` crate with explicit checks for signers, stored authorities, PDAs, duplicate accounts, CPI program IDs, SPL Token accounts and exact instruction parsing. To copy one example into its own repo, copy this file as `src/guard.rs` (drop `#![no_std]`, and for SPL Token examples remove `#[cfg(feature = "spl-token")]`).
- [`crates/test-support`](crates/test-support/src/lib.rs) - host-only test helpers for Mollusk.
- [`xtask`](xtask/src/main.rs) - runs `blubber-codegen` using the version pinned in `Cargo.lock` (`cargo run -p xtask -- codegen [--check]`).

## Run the checks

Pre-release development checkouts point `Cargo.toml` and `package.json` at a sibling `../blubber` checkout (with `../blubber/clients/typescript/dist/` built via `npm run build`). Once `0.5.0` is published on crates.io and npm, standalone checkouts install dependencies directly from those registries.

### 1. Rust unit tests, property tests and schema drift check

Needs Rust `1.100.0` (from `rust-toolchain.toml`). No Solana SBF tools required:

```bash
cargo run -p xtask -- codegen --check
cargo test --workspace --locked
```

### 2. SBF build, stack-frame check and Mollusk tests

Needs Agave `cargo-build-sbf` `4.0.0` with `platform-tools v1.53`:

```bash
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test --workspace --features sbf-tests --locked
```

### 3. TypeScript typecheck and LiteSVM end-to-end tests

Needs Node `22.18.0` or newer and the compiled `.so` files from step 2:

```bash
npm ci --ignore-scripts
REQUIRE_SBF=1 npm test
```

### 4. Verus proofs for `02-allowlist-vault` and `04-clob`

Needs Verus `0.2026.10.18.7d82994` and Rust toolchain `1.99.1` (`rustup toolchain install 1.99.1`). Checks the exact Rust accounting and matching functions that compile into the SBF binaries (with no `assume` or `admit`):

```bash
verus --crate-type=lib --no-cheating examples/02-allowlist-vault/src/logic.rs
verus --crate-type=lib --no-cheating examples/04-clob/src/logic.rs
```
