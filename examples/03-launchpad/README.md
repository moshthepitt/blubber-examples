# 03-launchpad

Bonding-curve token launchpad built with Pinocchio (`0.12`) and Blubber (`0.5.0`) on `@solana/kit`.

The program enforces `#![forbid(unsafe_code)]`, runs with no heap allocator (`no_allocator!()`), keeps its peak SBF stack frame at `1,280 B` (`<= 3,840 B` gate on both `v0` and `v3`), and pairs a multi-account TypeScript `AccountsRegistry` with a standalone Rust indexer (`indexer/src/lib.rs`).

## When to pick this

Use `03-launchpad` when you need:

- Fixed-prefix RPC byte-range streaming (`dataSlice(0, 122)` / `Curve::load_fixed_prefix`) so price feeds skip variable metadata, tags, fee splits and allowlists
- In-place fixed map mutations during swaps (`SliceFixedMapMut`) with zero resize and zero heap allocation
- Variable-width enums (`GraduationTarget`: `Pending`, `Raydium`, `CustomDex`) that grow only when graduated
- Separating user SOL reserves into a dedicated System-owned PDA (`sol_vault`) so account growth never absorbs buyer SOL
- Multi-account `AccountsRegistry` scanning in TypeScript and Carbon / Yellowstone Vixen indexing in Rust

## Account layout

One singleton `GlobalConfig` PDA stores protocol defaults, while every launched token gets a `Curve` PDA and a separate System-owned `sol_vault` PDA holding buyer SOL reserves.

```text
+-------------------------------------------------------------------+
| GlobalConfig PDA                                                  |
| seeds: ["global"]                                                 |
| discriminator: bb96aef9c761fecc   MIN_ACCOUNT_LEN: 104 B          |
| fixed prefix (104 B): admin, fee_vault, bump, default_fee_bps,    |
|   paused, initial_virtual_sol, initial_virtual_tokens,            |
|   graduation_sol_threshold                                        |
| trailing variable field: protocol_name: Str (max 64 B)            |
+-------------------------------------------------------------------+

+-------------------------------------------------------------------+
| Curve PDA                                                         |
| seeds: ["curve", mint]                                            |
| discriminator: df6711df31356885   MIN_ACCOUNT_LEN: 159 B          |
+-------------------------------------------------------------------+
| Fixed prefix (122 B) -- streamable via RPC dataSlice(0, 122)      |
|   12 B  Blubber header (8 B discriminator + 4 B used_len)         |
|   32 B  mint: Address                                             |
|   32 B  creator: Address                                          |
|    1 B  bump: u8                                                  |
|    1 B  sol_vault_bump: u8                                        |
|    1 B  complete: bool             (filterable via RPC `where:`)  |
|    8 B  virtual_sol_reserves: u64                                 |
|    8 B  virtual_token_reserves: u64                               |
|    8 B  real_sol_reserves: u64                                    |
|    8 B  real_token_reserves: u64                                  |
|    2 B  total_fee_bps: u16                                        |
|    9 B  graduation_ts: FixedOption<i64>                           |
+-------------------------------------------------------------------+
| Variable tail (skipped by load_fixed_prefix / dataSlice)          |
|   name: Str (<= 64 B), symbol: Str (<= 16 B), uri: Str (<= 200 B) |
|   tags: List<Str>                  (<= 32 B per tag)              |
|   fee_splits: List<FeeShare>       (34 B each; <= 4 on launch)    |
|   presale_allowlist: Map<Address, u64>  (40 B each; cleared on    |
|                                          graduation)              |
|   graduation_target: GraduationTarget (#[blubber::record] enum)   |
|     Pending = 0                                                   |
|     Raydium { pool: Address } = 1                                 |
|     CustomDex { label: Str (<= 48 B), pool: Address } = 2         |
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

Placing all reserve counters and `complete` ahead of the first variable field lets indexers and UIs fetch `122 B` per curve instead of downloading URIs, tags and presale maps. Keeping buyer SOL in `sol_vault` instead of `Curve` stops post-buy account growth (`UpdateMetadata`, `Graduate`) from silently consuming buyer reserves as rent.

## Tasks and traps

| Task | Trap to avoid | Correct behaviour |
| --- | --- | --- |
| Launch a curve for a mint | Letting any caller squat another mint's `["curve", mint]` PDA | `LaunchCurve` requires `mint` to sign (`require_signer(mint)`). |
| Execute a small first buy (`< 890,880` lamports) | Leaving `sol_vault` at `0` lamports and failing runtime rent exemption on the first buy | `LaunchCurve` prefunds `sol_vault` up to `Rent::minimum_balance(0)` so tiny first buys succeed. |
| Gate early buys with a presale allowlist | Trying to clear public-sale gating with a separate boolean | When `presale_allowlist` is non-empty, `Buy` decrements the buyer's remaining SOL cap in place via `SliceFixedMapMut` and rejects unlisted or over-cap buyers with `PresaleCapExceeded` (`0x3008`). Calling `SetPresaleCap` with `max_sol = 0` removes a buyer and trims rent; once empty, trading is open to anyone. |
| Quote constant-product buys without draining `k` | Truncating protocol fees down or rounding tokens out up | `logic::quote_buy` uses checked `u128` arithmetic, rounds `fee_lamports` up (`ceil`) and `tokens_out` down (`floor`) so `virtual_sol * virtual_tokens` never decreases (`proptest`-checked in `tests/contract.rs`). |
| Update metadata or re-graduate after `Graduate` | Mutating `uri`, `tags` or `graduation_target` after the curve graduates | Both `UpdateMetadata` and `Graduate` reject graduated curves with `LaunchpadError::AlreadyGraduated` (`0x3009`). |
| Reclaim presale allowlist rent on graduation | Trapping freed rent when `creator` is a 0-lamport signer | `Graduate` clears `presale_allowlist` and refunds freed rent to `creator` if `creator.lamports() >= Rent::minimum_balance(0)`, otherwise falling back to `payer`. |
| Decode raw bytes in an off-chain indexer | Calling `decode_launchpad_account` or `decode_curve_fixed_prefix` without authenticating account metadata | Use `decode_launchpad_account_checked` and `decode_curve_fixed_prefix_checked` so wrong `owner`, `executable == true`, and `used_len > full_account_len` are rejected before trusting decoded data. |

## Instructions

| Opcode | Name | Signers | Key accounts | Behaviour |
| --- | --- | --- | --- | --- |
| `0` | `InitGlobal` | `admin`, `payer` | `global`, `admin`, `payer`, System | Creates singleton `GlobalConfig` PDA; caps `default_fee_bps <= 2,000` (`20%`) and requires non-zero initial reserves and graduation threshold. |
| `1` | `LaunchCurve` | `mint`, `creator`, `payer` | `global`, `curve`, `sol_vault`, `mint`, `creator`, `payer`, System | Reads defaults from `GlobalConfig` (rejects if paused), validates `<= 4` `fee_splits` summing `<= 10,000 bps`, creates `Curve` PDA, and prefunds `sol_vault` to the 0-byte rent floor. |
| `2` | `SetPresaleCap` | `creator`, `payer` | `curve`, `creator`, `payer`, System | Creator-only while `!complete`; `max_sol > 0` grows by `40 B` and upserts `(buyer, max_sol)`; `max_sol == 0` removes `buyer` with `Grow::None` and trims + refunds freed rent. |
| `3` | `Buy` | `buyer` | `global`, `curve`, `sol_vault`, `buyer`, `fee_vault`, System | Edits `Curve` with `Grow::None`, enforces/decrements `presale_allowlist` in place via `SliceFixedMapMut`, runs `logic::quote_buy` with `min_tokens_out` slippage guard, sets `complete = true` at threshold, and transfers `net_sol_in` to `sol_vault` and `fee_lamports` to `fee_vault`. |
| `4` | `UpdateMetadata` | `creator`, `payer` | `curve`, `creator`, `payer`, System | Rejected if already graduated; replaces `uri` in place, optionally appends a tag to `tags`, and trims excess headroom back to `payer`. |
| `5` | `Graduate` | `creator`, `payer` | `curve`, `creator`, `payer`, System | Requires `complete == true` and not yet graduated; records `graduation_ts` from `Clock`, clears `presale_allowlist`, sets `GraduationTarget` (`1` = `Raydium`, `2` = `CustomDex`), and trims + refunds freed rent. |

### Custom error codes (`LaunchpadError`)

Disjoint from Blubber's `0xB101..=0xB122`:

- `0x3001` `Paused`, `0x3002` `CurveComplete`, `0x3003` `CurveNotReady`, `0x3004` `ZeroAmount`, `0x3005` `InvalidFeeBps`
- `0x3006` `InsufficientLiquidity`, `0x3007` `SlippageExceeded`, `0x3008` `PresaleCapExceeded`, `0x3009` `AlreadyGraduated`

## Rust indexer (`indexer/src/lib.rs`)

`blubber-example-launchpad-indexer` shows the Carbon / Yellowstone Vixen indexing pattern using `blubber` with `features = ["alloc", "derive"]` (no `pinocchio` dependency):

- **`decode_launchpad_account_checked(owner, expected_program_id, executable, data)`** - checks account owner and `!executable`, matches `GlobalConfig::DISCRIMINATOR` or `Curve::DISCRIMINATOR`, validates full bytes with `GlobalConfig::read` / `Curve::read`, and returns `Option<IndexedAccount>`.
- **`decode_curve_fixed_prefix_checked(owner, expected_program_id, executable, full_account_len, data)`** - calls `Curve::load_fixed_prefix` on a `122 B` RPC `dataSlice` (or full account buffer), verifies `used_len <= full_account_len`, and returns `CurveReserveSnapshot` without touching the variable tail.
- Raw `&[u8]` helpers (`decode_launchpad_account`, `decode_curve_fixed_prefix`) are also exported for pipelines that already authenticated account metadata upstream.

## TypeScript SDK

- `ts/schema.ts` - generated by `blubber-codegen --kit` with `.assertContract` guards on `GlobalConfig` (`bb96aef9c761fecc`, `104 B`) and `Curve` (`df6711df31356885`, `159 B`), `fetchProgramCurveFixedPrefixes`, `fetchAllCurveFixedPrefixes`, and `AccountsRegistry = b.registry([GlobalConfig, Curve])` (`fetchProgramAccountsRegistry`, `decodeAccountsRegistry`).
- `ts/client.ts` - exports `findGlobalPda`, `findCurvePda`, `findSolVaultPda` and typed `@solana/kit` builders for all 6 instructions.
- `ts/e2e.test.ts` - off-chain `AccountsRegistry` + variable enum test and live LiteSVM E2E exercising all 6 instructions, `sol_vault` rent isolation, presale add/reject/remove, `dataSlice` fixed-prefix streaming, both `Raydium` and `CustomDex` graduations, `viewBlubberAccount`, and `fetchProgramAccountsRegistry`.

## Run the checks

```bash
# Schema contract check, host + proptest suite, and Rust indexer tests
cargo run -p xtask -- codegen --check
cargo test -p blubber-example-launchpad -p blubber-example-launchpad-indexer --locked

# SBF v3 build, 3,840-byte stack check, and Mollusk SBF + exploit suite
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-launchpad --features sbf-tests --locked

# TypeScript typecheck and live LiteSVM E2E
npm run typecheck --workspace=@blubber-examples/launchpad
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/launchpad
```
