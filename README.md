# blubber-examples

Five Solana programs built with [Pinocchio](https://github.com/anza-xyz/pinocchio) (`0.12`) and [`blubber`](https://crates.io/crates/blubber) (`0.7.0`), plus a drop-in library for existing Anchor codebases.

On Solana you usually end up picking between three awkward storage patterns: overpaying upfront rent for fixed-size `#[account(zero_copy)]` arrays, copying whole Borsh accounts onto the 32 KiB heap until they run out of memory, or spawning one PDA (program-owned address) per record and paying 128 bytes of account-header rent every time. These examples show how programs look when accounts hold growable maps, lists and strings directly in place on raw account bytes, grow on demand, and refund rent when they shrink.

Every program here forbids `unsafe`, runs with no heap allocator, generates its `@solana/kit` TypeScript client straight from Rust, and ships with exploit tests and live LiteSVM runs. Three of them verify their core maths and custody rules directly in Rust with [Verus](https://github.com/verus-lang/verus). I haven't run an external audit on these examples, so treat them as reference code.

Jump straight in:

- **Using Anchor** - Start at [`06-anchor-dropin`](examples/06-anchor-dropin/README.md) to drop Blubber onto `try_borrow_mut_data()?` and shrink existing PDAs in place.
- **New to Blubber** - Start at [`01-todo-notes`](examples/01-todo-notes/README.md), a 5-minute starter covering growable strings, lists, rent refunds and safe account close.
- **Bigger programs** - Open [`04-clob`](examples/04-clob/README.md) (on-chain order book) or [`05-agent-wallet`](examples/05-agent-wallet/README.md) (single-PDA AI-agent smart account).

## Examples

### [`06-anchor-dropin`](examples/06-anchor-dropin/README.md) - Cut Anchor rent 80-90% without leaving Anchor
Fixed 256-slot `#[account(zero_copy)]` arrays lock `0.072 SOL` upfront even when an account only holds 20 entries. Drop Blubber into an existing Anchor handler via `try_borrow_mut_data()?`, migrate live Borsh or zero-copy accounts at the same PDA address (`10,280 B -> 876 B`, refunding `0.065 SOL` on the spot), and generate `@solana/kit` and Codama clients.

### [`04-clob`](examples/04-clob/README.md) - On-chain order book with inline settlement and no crank
A central limit order book (limit, immediate-or-cancel, fill-or-kill, maker-only, 16-op batch requotes, wallet-to-wallet swaps) across 4 static PDAs with zero `unsafe` and no heap. At `64 B/order` and `72 B/seat`, it takes less rent than both Phoenix and Manifest once a book fills up (`1.90 SOL` at 2,048 orders/side; `9.42 SOL` at 10,000/side), reclaims idle rent live without rebuilding trees, and proves all 63 matching and custody rules in Verus.

### [`05-agent-wallet`](examples/05-agent-wallet/README.md) - Single-PDA AI-agent smart account and guardian multisig
Per-tx caps, rolling per-mint spend windows, program allowlists, and guardian escalation proposals nested 3 levels deep inside **one PDA**. It holds 20 agent sessions (80 mint limits) and 24 proposals for `0.154 SOL` instead of `0.25-0.31 SOL` across 105-129 split PDAs, and edits spend windows in place with `0 B` heap where Borsh hits out-of-memory past Solana's 32 KiB limit (`>= 37.8 KiB`). Verified with 25 Verus proofs.

### [`03-launchpad`](examples/03-launchpad/README.md) - Bonding-curve launchpad built for fast RPC price feeds
Keeps every reserve counter and status flag in a 126-byte fixed prefix so price feeds and indexers stream curves with RPC `dataSlice(0, 126)` without downloading URIs, tags, fee splits, or presale maps. Buyer SOL stays in a separate vault PDA so metadata edits never touch reserves, graduation wipes the presale map and refunds its rent, and `indexer/` ships a Rust decoder for Carbon and Yellowstone Vixen.

### [`02-allowlist-vault`](examples/02-allowlist-vault/README.md) - Token claim vault without one PDA per user
Packs every beneficiary into one sorted map (`57 B/user`) instead of paying 128 B of account-header rent for every claimer. Early entries fit in spare bytes with zero resizes, a PDA rent payer funds growth automatically, SPL Token CPIs (cross-program calls) run under a reentrancy lock, clients look up one user in `O(log N)` without decoding the map, and Verus proves 8 accounting rules.

### [`01-todo-notes`](examples/01-todo-notes/README.md) - The 5-minute starter: growable strings, lists and rent refunds
Packs a board title and an unbounded list of variable-length tasks into one PDA per user instead of hardcoding `[u8; 64]` arrays or spawning a PDA per task. Status updates edit in place with zero resizes or CPIs, pruning completed tasks shrinks the account and refunds rent, and the workspace walks through the full Rust -> Solana bytecode -> `@solana/kit` loop.

## Security and verification

Safety is split between Blubber's per-operation header, owner and reentrancy checks and each handler's `blubber::guard::*` checks (signers, PDAs, duplicate accounts, token vaults). Every Pinocchio example runs a Mollusk exploit suite and live LiteSVM tests, stays well below Solana's 4 KiB stack limit (`<= 3,840 B` gate), and proves its core maths in Verus on `02`, `04` and `05` (`96` verified items total). Read [`SECURITY.md`](SECURITY.md) for the threat model and Verus scope.

| Example | Peak SBF stack (`<= 3,840 B` gate) | Verus proofs (`--no-cheating`) |
| --- | ---: | ---: |
| `01-todo-notes` | 1,728 B | - |
| `02-allowlist-vault` | 1,536 B | 8 |
| `03-launchpad` | 896 B | - |
| `04-clob` | 2,816 B | 63 |
| `05-agent-wallet` | 1,728 B | 25 |
| **Total** | **max 2,816 B** | **96** |

## Run locally

Host tests, lints and generated TypeScript schema check (no Solana toolchain needed):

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

For coding agents, start at [`llms.txt`](llms.txt).
