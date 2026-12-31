# blubber-examples

Eleven Solana programs built with [Pinocchio](https://github.com/anza-xyz/pinocchio) (`0.12`) and [`blubber`](https://crates.io/crates/blubber) (`0.8.1`), plus a drop-in library & `.so` for existing Anchor codebases. Calling them "examples" is a bit polite: across rent, `unsafe` code, heap survival, and formal proofs, they beat the storage layouts of most Solana mainnet protocols.

Solana teams have spent five years picking their poison: lock huge upfront rent in fixed `#[account(zero_copy)]` slabs full of zeroes, deserialize whole Borsh accounts onto Solana's 32 KiB heap until they crash out of memory, or spawn one PDA (program-owned address) per record and pay 128 bytes of account-header tax on every single item. Or, if you're feeling brave, write hundreds of `unsafe` pointer casts by hand and hope the audit catches the off-by-one.

Every program in this repo does none of that. Accounts hold growable lists, maps, sets, and strings straight on raw `&mut [u8]` bytes, grow when they need space, and refund rent when they shrink. Every crate forbids `unsafe` (`#![forbid(unsafe_code)]`), runs with `0 B` heap (`#![no_std]`), stays at or under `2,496 B` peak SBF stack (Solana's limit is 4 KiB), generates its `@solana/kit` TypeScript client straight from Rust, and runs 22-vector compiled-`.so` adversarial audits plus live LiteSVM tests. Nine of them verify their core maths and custody rules straight on the compiled Rust with [Verus](https://github.com/verus-lang/verus) (`888` proofs total, `--no-cheating`), with `10-sparse-clmm` and `12-percolator` proving stateless `&mut [u8]` transitions directly via `#[blubber::account(verus)]` (`0` mirror structs).

## The scoreboard

Every number below comes straight from `tests/contract.rs`, `tests/mollusk.rs`, and commit-pinned source counts in this repo. Shorthand used below: **CU** (compute units), **CPI** (cross-program call), **ATA** (standard token account), **ECS** (entity-component-system), **CLMM** (concentrated liquidity market maker), **PnL** (profit and loss), **ADL** (auto-deleveraging), and **TLV** (Token-2022 type-length-value extension).

| Example | Mainnet incumbent(s) | Headline win | `unsafe` | Verus proofs |
| --- | --- | --- | ---: | ---: |
| [`04-clob`](examples/04-clob/README.md) | Phoenix v1, Manifest | Lower mature-book rent (`1.90 SOL` at 2,048/side), `O(1)` live tail shrink without `1M CU` tree defrags | **0** vs 18-30 | **63** |
| [`05-agent-wallet`](examples/05-agent-wallet/README.md) | Squads v4 split PDAs, Swig Wallet | `1 PDA` (`0.154 SOL`) vs `105-129 PDAs` (`0.25-0.31 SOL`), `7,441 CU` spend incl. SPL CPI | **0** vs 396 | **25** |
| [`06-anchor-dropin`](examples/06-anchor-dropin/README.md) | Anchor `#[account(zero_copy)]` | `90.5%` less rent at 20 entries; live same-PDA migration refunds `0.065 SOL` without leaving Anchor | **0** | - |
| [`07-plugin-asset`](examples/07-plugin-asset/README.md) | Metaplex Core, fixed ECS, 1-PDA/item | Constant `29 B` attr update past 100 attrs (Core hits the `1,232 B` tx wall at 34), `0` burn leak vs `897,840` lamports | **0** vs 15 | **45** |
| [`08-prediction-market`](examples/08-prediction-market/README.md) | `N`-mint + `N`-ATA markets, NegRisk | **19x** cheaper 100-outcome setup, **113x** cheaper for 1,000 `NO` traders (`1.78` vs `201.9 SOL`), `< 1 KiB` live odds | **0** | **81** |
| [`09-margin-account`](examples/09-margin-account/README.md) | Drift, Kamino, Marginfi, Mango v4, Jupiter | `107 B` empty vs Drift's `4,376 B` (**94.8%** less), no 16-pos cap, live same-PDA `V1 -> V2` upgrade in `4,339 CU` | **0** vs 9-16 | **90** |
| [`10-sparse-clmm`](examples/10-sparse-clmm/README.md) | Meteora DLMM, Orca, Raydium CLMM | `36 B/bin` (**4x** denser than Meteora), **98.8%** less rent on 10 sparse bins, **97.2%** smaller positions, `#[blubber::account(verus)]` (`0` mirror structs) | **0** | **233** |
| [`11-ore-clone`](examples/11-ore-clone/README.md) | ORE v4 (Steel) | Full ORE v4 rules in **1** miner PDA (`78.9%` less) + **1** rolling archive (`93.8%` less, `0` vs `525,600` PDAs/yr) | **0** vs 6 | **87** |
| [`12-percolator`](examples/12-percolator/README.md) | Percolator-lean (`976 B` slab) | `136 B` empty trader PDA (**86.1%** smaller), dual SPL + Token-2022 vaults, `O(1)` ADL + lossless `wiped_epochs`, upstream `percolator-lean` Bug C-1 `V1 -> V2` `Handle::migrate`, `#[blubber::account(verus)]` (`0` mirror structs) | **0** | **256** |

Jump straight in:

- **Already on Anchor?** Open [`06-anchor-dropin`](examples/06-anchor-dropin/README.md) to drop Blubber onto `try_borrow_mut_data()?` and shrink live PDAs in place.
- **New to Blubber?** Start at [`01-todo-notes`](examples/01-todo-notes/README.md), a 5-minute starter covering growable strings, lists, rent refunds, and safe account close.
- **Want the heavy hitters?** Open [`12-percolator`](examples/12-percolator/README.md), [`09-margin-account`](examples/09-margin-account/README.md), [`10-sparse-clmm`](examples/10-sparse-clmm/README.md), [`08-prediction-market`](examples/08-prediction-market/README.md), [`11-ore-clone`](examples/11-ore-clone/README.md), or [`04-clob`](examples/04-clob/README.md).

## Examples

### [`04-clob`](examples/04-clob/README.md) - On-chain order book that beats Phoenix and Manifest on mature-book rent
Limit, post-only, immediate-or-cancel, fill-or-kill, 16-op batch requotes, and crankless wallet-to-wallet swaps across 4 static PDAs with zero `unsafe` and no heap. At `64 B/order` and `72 B/seat` (zero tree pointers), it beats both Phoenix and Manifest once a book fills up (`1.90 SOL` at 2,048 orders/side; `9.42 SOL` at 10,000/side), pops 10 fills in one `pop_last_n` call, reclaims idle tail rent without Manifest's `1M CU` tree defrag, and proves 63 matching and custody rules in Verus.

### [`05-agent-wallet`](examples/05-agent-wallet/README.md) - Single-PDA AI-agent wallet: 0 `unsafe` vs Swig's 396
Per-tx caps, rolling per-mint spend windows, program allowlists, and a guardian multisig nested 3 levels deep inside **one PDA**. Holds 20 agent sessions (80 mint limits) and 24 proposals for `0.154 SOL` instead of `0.25-0.31 SOL` across 105-129 split PDAs, runs `AgentSpend` incl. SPL Token CPI (cross-program call) in `7,441 CU`, edits spend windows in place with `0 B` heap where Borsh OOMs at `37.8 KiB`, and ships `0` `unsafe` (Swig Wallet uses `396` across `program/` and `state/`). Verified with 25 Verus proofs.

### [`06-anchor-dropin`](examples/06-anchor-dropin/README.md) - Cut Anchor rent 80-90% without leaving Anchor
Fixed 256-slot `#[account(zero_copy)]` arrays lock `0.072 SOL` even when you only have 20 entries. Drop Blubber into your existing Anchor handler via `try_borrow_mut_data()?`, migrate live Borsh or zero-copy accounts at the exact same PDA address (`10,280 B -> 876 B`, refunding `0.065 SOL` on the spot), and generate `@solana/kit` and Codama clients.

### [`07-plugin-asset`](examples/07-plugin-asset/README.md) - Plugin NFT & RPG character that skips Metaplex Core's tx cliff and burn leak
Metaplex Core re-sends the whole attribute list on every edit (hitting Solana's `1,232 B` tx cliff around 34 attributes) and leaves a 1-byte tombstone on burn that leaks `897,840` lamports forever. `07-plugin-asset` updates one attribute in a constant `29 B` past 100 attributes, drains `100%` of rent on close, runs `25.6 KiB` live edits with `0 B` heap where Borsh dies, cuts spawn rent `86.6%` vs fixed ECS arrays, ships `@solana/kit`, Codama, and `blubber-client/json`, and proves 45 rules in Verus.

### [`08-prediction-market`](examples/08-prediction-market/README.md) - 100-outcome prediction markets without 100 mints or 99 ATAs per `NO` bet
Standard SPL-mint prediction markets burn `0.355 SOL` to open 100 outcomes and `201.9 SOL` across 1,000 `NO` traders (99 token accounts each) unless you bolt on a separate NegRisk adapter. This program runs `2` to `128` outcomes in one `Market` PDA (`19x` cheaper setup) and one global `UserPortfolio` PDA per trader (`113x` cheaper for `NO` traders), streams all 100 live odds in a `1,001 B` (`< 1 KiB`) RPC `dataSlice`, batches setup inside `1,232 B` txs, runs optimistic + arbiter disputes, and proves 81 rules in Verus.

### [`09-margin-account`](examples/09-margin-account/README.md) - Cross-margin perps starting at `107 B` instead of Drift's `4,376 B`
Drift locks `0.03135 SOL` on every empty wallet and caps it at 16 positions; Kamino locks `3,344 B`; Marginfi locks `2,312 B`; Mango v4 wrote 16 `unsafe` blocks and dropped v1/v2 IDL compatibility. `09-margin-account` starts at `107 B` (`0.00164 SOL`, `94.8%` cheaper than Drift), grows at `10 B/spot` and `26 B/perp` with no 16-position cap, upgrades live `V1 -> V2` accounts at the exact same PDA in `4,339 CU`, isolates bad debt per market via `perp_surplus_e6`, and backs its risk engine with 90 Verus proofs.

### [`10-sparse-clmm`](examples/10-sparse-clmm/README.md) - Single-PDA sparse CLMM: `4x` denser than Meteora, `98.8%` less rent
Meteora DLMM locks `0.071 SOL` per 70-bin `BinArray` (non-refundable) and `0.057 SOL` per 70-bin `PositionV2`. Spread 10 active bins across 10 bands and you burn `0.726 SOL` on mostly zeroes. `10-sparse-clmm` derives `price_q64` on demand (`36 B/bin` vs Meteora's `144 B/bin`), runs 10 sparse bins in one `916 B` PDA (`0.00905 SOL`, `98.8%` cheaper), cuts 1-bin LP positions `97.2%` with no 70-bin cap, teleports swaps across 200 empty bins in 7 accounts, proves 0-atom share-inflation immunity in Verus (`233` proofs on stateless `#[blubber::account(verus)]`, `0` mirror structs), and ships a Carbon/Vixen Rust indexer.

### [`11-ore-clone`](examples/11-ore-clone/README.md) - Full ORE v4 without 3 user PDAs or 525,600 round PDAs a year
ORE v4 forces every miner into 3 PDAs (`0.00891 SOL`), blocks deploying until you checkpoint the last round, and spawns a fresh `Round` PDA every minute (`525,600` PDAs/year, `3.41 SOL` per 720 rounds). `11-ore-clone` runs the entire ORE v4 rulebook (5x5 grid, 15 Split / 10 Solo, `1.0x-2.0x` time-weighted mass, 2026 99%/89.1% Independent Return, 1-in-625 Motherlode, 10% refining tax, 90/10 Buyback and Bury, `Payer::Pda` auto-reload automation, SHA-256 commit-reveal with a 100%-refund fallback) in **one `142 B` miner PDA** (`78.9%` less rent) and **one rolling archive PDA** (`93.8%` less rent, `0` PDA churn), with 87 Verus proofs.

### [`12-percolator`](examples/12-percolator/README.md) - Percolator-class clearinghouse: `136 B` trader PDA (`86.1%` smaller), 256 Verus proofs on `&mut [u8]`
A perpetual clearinghouse modeled on Percolator's risk engine (keeping `09-margin-account` a Drift-mirror): isolated per-domain vaults supporting classic SPL Token (`pinocchio-token`) and Token-2022 (`pinocchio-token-2022`, strict TLV allowlist + exact post-CPI `received` delta for upstream `percolator-lean` `#183`), capital-senior waterfall with paused flat-exit liveness, linear PnL warmup (upstream `percolator-lean` `#22` liquidator bonuses too), proved-monotonic uniform haircut (`h_d' >= h_d`), dead-share + epoch-invalidated LP insurance, `O(1)` opposing ADL with lossless `wiped_epochs`, live same-PDA `V1 -> V2` `Handle::migrate` closing upstream `percolator-lean` Bug C-1 (`ins_shares` at offset `80..88`), a 1,000,000-step stateful wire-byte soak, and `256` Verus proofs straight on `&mut [u8]` via `#[blubber::account(verus)]` (`0` mirror structs).

### [`03-launchpad`](examples/03-launchpad/README.md) - Bonding-curve launchpad with 126-byte RPC price feeds
Keeps every reserve counter and status flag in a 126-byte fixed prefix so price feeds stream curves with RPC `dataSlice(0, 126)` without downloading URIs, tags, fee splits, or presale maps. Buyer SOL sits in an isolated vault PDA, graduation wipes the presale map and refunds rent, and `indexer/` ships a Rust decoder for Carbon and Yellowstone Vixen.

### [`02-allowlist-vault`](examples/02-allowlist-vault/README.md) - Token claim vault at `57 B/user` instead of 1 PDA per claimer
Packs every beneficiary into one sorted map instead of paying 128 B of account-header rent on every user. Spare bytes absorb early entries with zero resizes, a PDA rent payer funds growth automatically, SPL Token CPIs run inside `cpi_locked`, clients do `O(log N)` lookups without decoding the map, and Verus proves 8 accounting rules.

### [`01-todo-notes`](examples/01-todo-notes/README.md) - The 5-minute starter
Packs a board title and an unbounded list of variable-length tasks into one PDA per user instead of hardcoding `[u8; 64]` arrays or spawning a PDA per task. Status updates edit in place with zero resizes or CPIs, pruning refunds rent live, and the workspace walks through the full Rust -> Solana bytecode -> `@solana/kit` loop.

## Security and verification

Safety splits cleanly between Blubber `0.8.1`'s persistent `Handle` / `cpi_locked` / `rent_math` / `transform` / `decode_ix` guarantees and each handler's `blubber::guard::*` + Anza `pinocchio-token` / `pinocchio-token-2022` checks. Every Pinocchio example runs a Mollusk exploit suite, 22-vector compiled-`.so` adversarial audits, and live LiteSVM tests, stays well below Solana's 4 KiB stack limit (`<= 3,840 B` gate on both `v0` and `v3`), passes `cargo run -p xtask -- check-handlers` (`0` auth bypasses, `0` unlocked CPIs) and `check-docs`, and proves its core maths in Verus on `02`, `04`, `05`, `07`, `08`, `09`, `10`, `11`, and `12` (`888` verified items total). Read [`SECURITY.md`](SECURITY.md) for the exact threat model and Verus scope.

| Example | Peak SBF stack (`<= 3,840 B` gate) | Verus proofs (`--no-cheating`) |
| --- | ---: | ---: |
| `01-todo-notes` | 1,600 B | - |
| `02-allowlist-vault` | 1,280 B | 8 |
| `03-launchpad` | 960 B | - |
| `04-clob` | 2,496 B | 63 |
| `05-agent-wallet` | 1,600 B | 25 |
| `06-anchor-dropin` | 2,048 B | - |
| `07-plugin-asset` | 1,664 B | 45 |
| `08-prediction-market` | 2,048 B | 81 |
| `09-margin-account` | 1,536 B | 90 |
| `10-sparse-clmm` | 1,792 B | 233 |
| `11-ore-clone` | 2,112 B | 87 |
| `12-percolator` | 1,600 B | 256 |
| **Total** | **max 2,496 B** | **888** |

## Run locally

Host tests, lints, and generated TypeScript schema check (no Solana toolchain needed):

```bash
cargo fmt --all -- --check
cargo run -p xtask -- codegen --check   # regenerates & checks all ts/schema.ts + Codama adapters
cargo run -p xtask -- check-handlers    # static security audit (0 auth bypasses, 0 unlocked CPIs)
cargo run -p xtask -- check-docs        # doc-drift guard (0 retired APIs, 0 stale versions, stack parity)
cargo test --workspace
```

<details>
<summary>Full verification matrix (SBF v0/v3 stack checks, Mollusk exploit suites, LiteSVM E2E, Verus proofs)</summary>

```bash
# 1. Host lints, schema drift check and unit/property tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --features sbf-tests -- -D warnings
cargo run -p xtask -- codegen --check
cargo run -p xtask -- check-handlers
cargo run -p xtask -- check-docs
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
verus --crate-type=lib --no-cheating examples/07-plugin-asset/src/logic.rs
verus --crate-type=lib --no-cheating examples/08-prediction-market/src/logic.rs
verus --crate-type=lib --no-cheating examples/09-margin-account/src/logic.rs
cargo verus verify -p blubber-example-sparse-clmm -- --no-cheating --rlimit 60
verus --crate-type=lib --no-cheating examples/11-ore-clone/src/logic.rs
cargo verus verify -p blubber-example-percolator -- --no-cheating --rlimit 60
```

</details>

For coding agents, start at [`llms.txt`](llms.txt).
