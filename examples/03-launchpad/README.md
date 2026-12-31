# 03-launchpad

A bonding-curve launchpad that keeps every reserve counter and status flag in a 126-byte fixed prefix (fixed fields up front), so price feeds and indexers stream curves with RPC `dataSlice(0, 126)` without downloading token URIs, tags, fee splits, or presale maps. Buyer SOL stays in a dedicated vault PDA (program-owned address) so metadata edits never touch reserves, graduation wipes the presale map and refunds its rent, and `indexer/` ships a standalone Rust decoder for Carbon and Yellowstone Vixen.

## Account layout

One singleton `GlobalConfig` PDA stores protocol defaults, while each launched token gets a `Curve` PDA and a separate System-owned `sol_vault` PDA holding buyer SOL:

```text
+-------------------------------------------------------------------+
| GlobalConfig PDA   seeds: ["global"]   min size: 108 B            |
|   fixed prefix (108 B): header + admin, fee_vault, bump,          |
|     default_fee_bps, paused, initial virtual reserves & threshold |
|   variable tail: protocol_name: Str (<= 64 B)                     |
+-------------------------------------------------------------------+

+-------------------------------------------------------------------+
| Curve PDA   seeds: ["curve", mint]   min size: 163 B              |
+-------------------------------------------------------------------+
| Fixed prefix (126 B) - streamable via RPC dataSlice(0, 126)       |
|   16 B  Blubber header                                            |
|   64 B  mint: Address, creator: Address                           |
|    3 B  bump, sol_vault_bump, complete (RPC `where:` filterable)  |
|   32 B  virtual/real SOL & token reserves (4 x u64)               |
|   11 B  total_fee_bps: u16, graduation_ts: FixedOption<i64>       |
+-------------------------------------------------------------------+
| Variable tail (skipped by fixed-prefix `dataSlice` decoders)      |
|   name (<= 64 B), symbol (<= 16 B), uri (<= 200 B)                |
|   tags: List<Str>                 fee_splits: List<FeeShare>      |
|   presale_allowlist: Map<Address, u64> (cleared on graduate)      |
|   graduation_target: Pending | Raydium { pool } | CustomDex {..}  |
+---------------------------+---------------------------------------+
                            |
                            v
                +----------------------------------+
                | sol_vault PDA                    |
                | seeds: ["sol_vault", mint]       |
                | System-owned, prefunded to 0-B   |
                | rent floor; holds buyer net SOL  |
                +----------------------------------+
```

## Why it's built this way

- **126-byte RPC price feeds:** Putting all four reserve counters and `complete` ahead of the first variable field lets UIs and indexers stream `dataSlice(0, 126)` per curve instead of pulling URIs, tags, and presale maps.
- **Buyer SOL isolated from account rent:** Holding buyer SOL in `sol_vault` instead of `Curve` ensures later metadata or graduation resizes charge `payer` and never silently consume buyer reserves. `LaunchCurve` prefunds `sol_vault` to Solana's 0-byte rent floor so tiny first buys (`< 890,880` lamports) don't fail rent exemption.
- **Zero-resize presale enforcement & automatic rent refund:** When `presale_allowlist` is non-empty, `Buy` decrements the buyer's remaining cap in place via `at_mut(&buyer)` with zero resizes or heap allocations. Calling `SetPresaleCap` with `max_sol = 0` removes an entry and trims rent; `Graduate` clears the whole map and refunds freed rent to `creator` (falling back to `payer` if `creator` is below the rent-exempt floor).
- **Mint-signed launches & conservative curve maths:** `LaunchCurve` requires `mint` to sign so nobody can squat another mint's curve PDA. `logic::quote_buy` uses checked `u128` maths, rounds protocol fees up and tokens out down so constant-product `k` never drops (`proptest`-checked in `tests/contract.rs`).
- **Variable-width graduation enum:** `GraduationTarget` stays 1 byte (`Pending`) while trading and only grows to `Raydium` or `CustomDex { label, pool }` on `Graduate`, after which both `UpdateMetadata` and re-graduation are locked out.

## Instructions

| Instruction | What it does |
| --- | --- |
| `0` `InitGlobal` | Creates the singleton `GlobalConfig` PDA (caps `default_fee_bps <= 2,000` and requires non-zero defaults). |
| `1` `LaunchCurve` | Requires `mint` and `creator` to sign, validates `<= 4` fee splits (`<= 10,000 bps`), creates `Curve`, and prefunds `sol_vault`. |
| `2` `SetPresaleCap` | Creator-only while `!complete`; `max_sol > 0` upserts `(buyer, max_sol)`, `max_sol == 0` removes and refunds rent. |
| `3` `Buy` | Edits reserves and optional presale cap in place (`Handle::edit`), enforces `min_tokens_out`, flips `complete` at threshold, and transfers SOL to `sol_vault` and `fee_vault` inside `cpi_locked`. |
| `4` `UpdateMetadata` | Rejected after graduation; replaces `uri` in place, optionally appends a tag, and trims excess rent back to `payer`. |
| `5` `Graduate` | Requires `complete == true`; records `graduation_ts`, clears `presale_allowlist`, sets `GraduationTarget`, and refunds freed rent. |

## Rust indexer & multi-account TypeScript client

- **Rust indexer ([`indexer/src/lib.rs`](indexer/src/lib.rs))** - built for Carbon / Yellowstone Vixen with `blubber` (`alloc`, `derive`, no Pinocchio dep). Use `decode_launchpad_account_checked` and `decode_curve_fixed_prefix_checked` so wrong `owner`, `executable == true`, or truncated headers are rejected before trusting decoded data.
- **TypeScript client (`ts/schema.ts`, `ts/client.ts`)** - pairs `Curve.decodeFixedPrefix` (for `dataSlice(0, 126)` streams) and lazy `curveKit.view(raw)` / `curveKit.viewVerified(raw)` reads with `AccountsRegistry` (`createAccountsRegistryKit`) to scan and decode both `GlobalConfig` and `Curve` accounts in one program query.

## Run the checks

Peak SBF stack frame: `960 B` (`<= 3,840 B` gate).

```bash
cargo test -p blubber-example-launchpad -p blubber-example-launchpad-indexer
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-launchpad --features sbf-tests
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/launchpad
```
