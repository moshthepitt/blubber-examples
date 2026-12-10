# blubber-examples

Solana program examples built with Pinocchio (`0.12`), [`blubber`](https://crates.io/crates/blubber) (`0.3`), [`blubber-codegen`](https://crates.io/crates/blubber-codegen) (`0.3.1`), and [`blubber-client`](https://www.npmjs.com/package/blubber-client) (`0.3.1`) on `@solana/kit`.

Every program in this repository uses `#![forbid(unsafe_code)]`, runs without a heap allocator (`no_allocator!()`), passes a 4,096-byte SBF stack-frame gate, generates its TypeScript client directly from Rust via `blubber-codegen --kit`, anchors that TypeScript to `rustc` via `assert_ts_contract`, and ships with a Mollusk adversarial exploit suite plus live LiteSVM `@solana/kit` end-to-end tests.

## Find the example

| Example | What it builds | Why Blubber fits | Key features |
| --- | --- | --- | --- |
| [`examples/01-todo-notes`](examples/01-todo-notes/src/lib.rs) | Per-owner on-chain task board (Anchor-parity Day-1 starter) | Tasks and UTF-8 notes grow and shrink in place without `#[max_len]` or manual `realloc` | `List<Task>`, `Str`, `Option<Str>` vs `FixedOption<i64>`, `#[blubber(padded)]` enum, `try_retain`, `shrink_to_fit` + `with_refund`, `with_close`, `where:` RPC filters |
| [`examples/02-allowlist-vault`](examples/02-allowlist-vault/src/lib.rs) | SPL Token compliance & quota vault (with Verus-verified accounting) | Dynamic `Map<Address, QuotaEntry>` inside one account instead of one PDA per user | `Map<Address, Fixed>`, `CreateOptions::with_reserve`, `PdaPayer` + `EnsureSpare`, SPL Token CPI + post-CPI `with_read_checked`, idempotent ATA creation (`CreateIdempotent`), **Verus proof on `src/logic.rs`** |
| [`examples/03-launchpad`](examples/03-launchpad/src/lib.rs) | Pump.fun-style bonding curve launchpad + Rust indexer | Unifies curve reserves, metadata, fee splits, presale caps, and graduation target in one account while streaming hot prices via fixed prefix | Fixed-prefix RPC streaming (`fetchProgramCurveFixedPrefixes`), 0-heap lazy swaps, `List<Str>`, `List<FeeShare>`, `Map<Address, u64>`, variable `#[blubber::schema]` enum, `AccountsRegistry`, Rust indexer in [`indexer/`](examples/03-launchpad/indexer/src/lib.rs) |

Shared crates:
- [`crates/pinocchio-guard`](crates/pinocchio-guard/src/lib.rs) (single-file, zero-macro, `#![no_std]`, `#![forbid(unsafe_code)]`): explicit signer, authority, canonical PDA, anti-aliasing, CPI program ID, SPL Token, and exact-payload cursor helpers. To extract a single example into its own repo, copy `crates/pinocchio-guard/src/lib.rs` as `src/guard.rs`.
- [`crates/test-support`](crates/test-support/src/lib.rs): host-only Mollusk atomic-rollback and non-canonical PDA test helpers.
- [`xtask`](xtask/src/main.rs): `cargo run -p xtask -- codegen [--check]` using the `Cargo.lock`-pinned `blubber-codegen` library.

## Quickstart

### 1. Host Rust tests, contract parity, and property tests

No Solana SBF tools are required for this layer:

```bash
cargo run -p xtask -- codegen --check
cargo test --workspace --locked
```

### 2. SBF build, stack-frame gate, and Mollusk exploit suites

Requires `cargo-build-sbf` with `platform-tools v1.53`:

```bash
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR=target/sbf-out cargo test --workspace --features sbf-tests --locked
```

### 3. TypeScript typecheck and live LiteSVM end-to-end tests

Requires Node `>=22.18.0`:

```bash
npm ci --ignore-scripts
REQUIRE_SBF=1 npm test
```

### 4. Flagship Verus proof (`02-allowlist-vault/src/logic.rs`)

Verifies the exact executable Rust accounting functions compiled into `blubber_example_allowlist_vault.so` with zero `assume` or `admit`:

```bash
verus --crate-type=lib --no-cheating examples/02-allowlist-vault/src/logic.rs
```

## Security and trust boundaries

Raw Pinocchio does not run Anchor's macro checks. See [`SECURITY.md`](SECURITY.md) for the exact split between what Blubber enforces automatically, what `pinocchio-guard` enforces explicitly, what the 18-class Mollusk exploit suites test, and what Verus proves.
