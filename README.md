# blubber-examples

Real Solana programs built with [`blubber`](https://crates.io/crates/blubber) (`0.6.0`) — five standalone [Pinocchio](https://github.com/anza-xyz/pinocchio) (`0.12`) programs plus a drop-in library for existing Anchor codebases.

Solana state normally forces an ugly choice: overpay rent for fixed `#[account(zero_copy)]` arrays, deserialise whole Borsh accounts onto a 32 KiB heap until they OOM, or spawn a separate PDA (program-owned address) per record and pay 128 B of header rent every time. These examples edit growable maps, lists and strings directly in place on raw account bytes — growing on demand and refunding rent when they shrink.

Every program here forbids `unsafe`, runs with no heap allocator, generates its `@solana/kit` TypeScript client straight from Rust, and ships with exploit tests and live LiteSVM runs. Three prove their core maths and custody rules directly in Rust with [Verus](https://github.com/verus-lang/verus). I haven't had these externally audited, so treat them as reference code.

## Where to start

- **Already on Anchor?** Start with [`06-anchor-dropin`](examples/06-anchor-dropin/README.md) — drop Blubber onto `try_borrow_mut_data()?` and shrink existing PDAs in place.
- **New to Blubber?** Start with [`01-todo-notes`](examples/01-todo-notes/README.md) — a 5-minute task board showing growable strings, lists, rent refunds and safe account close.
- **Building under real pressure?** Jump straight to [`04-clob`](examples/04-clob/README.md) (crankless order book) or [`05-agent-wallet`](examples/05-agent-wallet/README.md) (single-PDA AI-agent smart account).

## Showcase

### [`06-anchor-dropin`](examples/06-anchor-dropin/README.md) — Cut Anchor rent 80–90% without leaving Anchor
Stop paying `0.072 SOL` upfront for 256-slot `#[account(zero_copy)]` fixed-size arrays holding 20 entries. Drop Blubber into an existing Anchor handler via `try_borrow_mut_data()?`, migrate live Borsh or zero-copy accounts at the exact same PDA address (`10,280 B -> 876 B`, refunding `0.065 SOL` immediately), and generate `@solana/kit` + Codama clients.

### [`04-clob`](examples/04-clob/README.md) — On-chain order book with inline settlement and no crank
Full central limit order book (limit, immediate-or-cancel, fill-or-kill, maker-only, 16-op batch requotes, wallet-to-wallet swaps) across 4 static PDAs with zero `unsafe` and no heap. At `64 B/order` and `72 B/seat`, beats both Phoenix and Manifest on mature-book rent (`1.90 SOL` at 2,048 orders/side; `9.42 SOL` at 10,000/side), reclaims idle rent live without rebuilding trees, and proves all 63 matching and custody checks in Verus.

### [`05-agent-wallet`](examples/05-agent-wallet/README.md) — Single-PDA AI-agent smart account & guardian multisig
Per-tx caps, rolling per-mint spend windows, program allowlists, and guardian escalation proposals nested 3 levels deep in **one PDA**. Holds 20 agent sessions (80 mint limits) and 24 proposals for `0.154 SOL` instead of `0.25–0.31 SOL` across 105–129 split PDAs, and edits spend windows in place with `0 B` heap where Borsh OOMs past Solana's 32 KiB limit (`>= 37.8 KiB`). Verified with 25 Verus proofs.

### [`03-launchpad`](examples/03-launchpad/README.md) — Bonding-curve launchpad built for fast RPC price feeds
Keeps every reserve counter and status flag in a 126-byte fixed prefix so price feeds and indexers stream curves with RPC `dataSlice(0, 126)` without pulling URIs, tags, fee splits, or presale maps. Isolates buyer SOL in a separate vault PDA so metadata edits never touch reserves, refunds presale map rent on graduation, and ships a Rust indexer for Carbon / Yellowstone Vixen.

### [`02-allowlist-vault`](examples/02-allowlist-vault/README.md) — Token claim vault without one PDA per user
Packs every beneficiary into one sorted map (`57 B/user`) instead of burning 128 B of account-header rent per user. Absorbs early entries from spare bytes with zero resizes, auto-funds growth from a PDA rent payer, locks SPL Token cross-program calls against reentrancy, supports `O(log N)` client lookups without full decoding, and proves 8 accounting rules in Verus.

### [`01-todo-notes`](examples/01-todo-notes/README.md) — The 5-minute starter: growable strings, lists and rent refunds
Most Solana tutorials dodge strings and lists with `[u8; 64]` or one PDA per item. Packs a title and unbounded variable-length tasks into one PDA per user, edits statuses in place with zero resizes or cross-program calls, shrinks to refund rent when pruning, and walks through the full Rust -> Solana bytecode -> `@solana/kit` loop.

## Security & verification

Safety is split cleanly between Blubber's per-operation header, owner and reentrancy checks and each handler's `blubber::guard::*` checks (signers, PDAs, duplicate accounts, token vaults). Every Pinocchio example runs a Mollusk exploit suite and live LiteSVM tests, stays under Solana's 4 KiB stack limit, and proves its core maths in Verus on `02`, `04` and `05`. Read [`SECURITY.md`](SECURITY.md) for the full threat model and Verus scope.

## Run locally

Quickstart (host tests, lints and generated TypeScript schema check — no Solana toolchain needed):

```bash
cargo fmt --all -- --check
cargo run -p xtask -- codegen --check   # regenerates & checks all ts/schema.ts + Codama adapters
cargo test --workspace
```

<details>
<summary>Full verification matrix (SBF v0/v3 stack checks, Mollusk exploit suites, LiteSVM E2E, Verus proofs)</summary>

```bash
# 1. Host lints, schema drift check and unit/property tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --features sbf-tests -- -D warnings
cargo run -p xtask -- codegen --check
cargo test --workspace

# 2. SBF builds, 3,840 B stack-frame checks (v0 and v3) and Mollusk exploit + lifecycle suites
SBF_OUT_DIR="$PWD/target/sbf-out-v0" bash scripts/sbf-stack-check.sh v0
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test --workspace --features sbf-tests

# 3. TypeScript typecheck and tests against the compiled .so binaries (Node 22.18+)
npm ci --ignore-scripts
REQUIRE_SBF=1 npm test

# 4. Verus proofs directly on the compiled SBF logic files
verus --crate-type=lib --no-cheating examples/02-allowlist-vault/src/logic.rs
verus --crate-type=lib --no-cheating examples/04-clob/src/logic.rs
verus --crate-type=lib --no-cheating examples/05-agent-wallet/src/logic.rs
```

</details>

**Using a coding agent?** Point it at [`llms.txt`](llms.txt).
