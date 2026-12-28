# 02-allowlist-vault

SPL Token allowlist and claim vault built with Pinocchio (`0.12`) and Blubber (`0.6.0`) on `@solana/kit`.

The program enforces `#![forbid(unsafe_code)]`, runs with no heap allocator (`blubber::entrypoint!`), stays well within the `3,840 B` SBF stack-frame gate on both `v0` and `v3`, and proves all `8` accounting items directly on the compiled `src/logic.rs` file with [Verus](https://github.com/verus-lang/verus) (`--no-cheating`).

## When to pick this

Use `02-allowlist-vault` when you need:

- One sorted on-chain map (`FlatMap<Address, QuotaEntry>`) instead of one PDA per allowlisted user
- Pre-reserved spare capacity (`INITIAL_SPARE_BYTES = 256`) and a System-owned PDA paying growth rent (`Payer::Pda` + `Grow::Spare`)
- Idempotent SPL Token vault ATA creation (`CreateIdempotent`) plus strict vault ATA validation (canonical ATA derivation, mint, owner, zero delegate and zero close authority)
- SPL Token `Transfer` CPIs wrapped in `cpi_locked` so reentrant calls fail closed
- Verus `--no-cheating` accounting proofs directly on the exact Rust compiled into the `.so` binary

## Account layout

Each `(authority, mint)` pair owns one `VaultConfig` PDA, one System-owned `rent_payer` PDA that funds map growth and receives shrink refunds, and one canonical SPL Token Associated Token Account (`vault_ata`).

```text
+-----------------------------------------------------------------------+
| VaultConfig PDA                                                       |
| seeds: ["vault", authority, mint]                                     |
| discriminator: bdadaa72dbfa7ad3   MIN_ACCOUNT_LEN: 104 B              |
| created with INITIAL_SPARE_BYTES = 256 B (covers 4 initial quotas)    |
+-----------------------------------------------------------------------+
| Fixed prefix (100 B)                                                  |
|   16 B  Blubber header (disc, used_len, version, flags, edit_gen)     |
|   32 B  authority: Address                                            |
|   32 B  mint: Address                                                 |
|    1 B  bump: u8                                                      |
|    1 B  rent_payer_bump: u8                                           |
|    1 B  vault_ata_bump: u8                                            |
|    1 B  paused: bool              (filterable via RPC `where:`)       |
|    8 B  total_allocated: u64                                          |
|    8 B  total_claimed: u64                                            |
+-----------------------------------------------------------------------+
| Variable tail                                                         |
|   quotas: FlatMap<Address, QuotaEntry>  (57 B per entry: 32 B + 25 B) |
|     +-- QuotaEntry (#[blubber::record(fixed)], 25 B)                  |
|           8 B  max_amount: u64                                        |
|           8 B  claimed: u64                                           |
|           9 B  expires_at: FixedOption<i64>                           |
+-------------------------+---------------------------------------------+
                          |
          +---------------+-------------------+
          v                                   v
+-----------------------------+     +---------------------------------+
| rent_payer PDA              |     | vault_ata (SPL Token ATA)       |
| seeds: ["rent_payer",vault] |     | owner = VaultConfig PDA         |
| System-owned                |     | mint  = VaultConfig.mint        |
| pays Grow::Spare via        |     | created with CreateIdempotent   |
| Payer::Pda; gets trim rent  |     | no delegate or close authority  |
+-----------------------------+     +---------------------------------+
```

Because `quotas` is the only variable-width field, inserting a `57 B` entry takes zero directory overhead. The initial `256 B` spare reserve covers the first 4 entries (`4 * 57 = 228 B`) with zero `resize` or `Rent::get()` calls; the 5th insert crosses the reserve and triggers a signed `Payer::Pda` System transfer from `rent_payer`.

## Tasks and traps

| Task | Trap to avoid | Correct behaviour |
| --- | --- | --- |
| Initialise a vault when an attacker pre-creates `vault_ata` or sends 1 lamport to `vault` | Using plain ATA `Create` or raw `CreateAccount` and blocking setup | `InitVault` uses `pinocchio::create` (handles pre-funded PDAs) and `CreateIdempotent` for `vault_ata`, then validates canonical ATA derivation, mint, owner and zero delegate/close authority. |
| Add more than 4 beneficiaries with `UpsertQuota` | Leaving `rent_payer` unfunded after `InitVault` | `INITIAL_SPARE_BYTES = 256` absorbs 4 entries; fund `rent_payer` before entry #5 so `Payer::Pda` can cover growth rent. |
| Lower a beneficiary's quota cap | Setting `max_amount < already_claimed` | `logic::plan_upsert_quota` rejects `new_max < old.claimed` with `VaultError::BelowClaimed` (`0x2005`). |
| Transfer SPL tokens inside `Claim` | Holding a Blubber `&mut [u8]` borrow across the CPI or allowing reentrancy | `Claim` commits the `quotas.at_mut(&beneficiary)` update before invoking SPL Token `Transfer` inside `cpi_locked`, which locks the 16-byte header during the CPI and clears + re-verifies it on return. |
| Clean up a large backlog of expired quotas | Scanning and removing unbounded entries in one transaction | `PurgeExpired` removes up to `32` expired entries per instruction (2 passes of `16`) via `remove_sorted`, updating `total_allocated` and refunding freed rent to `rent_payer` via `RefundPolicy::IfRentExempt` on each call. |
| Close a vault | Closing while quotas remain, unclaimed allowance is non-zero, vault tokens remain, or sending rent to a third party | `CloseVault` pins `destination` to `vault.authority`, requires `logic::can_close_vault` (`active_entries == 0 && vault_token_balance == 0 && total_allocated == total_claimed`), closes `vault_ata`, sweeps `rent_payer` SOL, and closes `VaultConfig`. |
| Inspect one beneficiary's quota off-chain | Decoding the entire `quotas` map on every lookup | Use `vaultKit.view(raw)` (`createVaultConfigKit(programId)`) for an `O(log N)` binary search directly on raw account bytes (`viewed.data.get('quotas').get(beneficiary)`). |

## Instructions

| Opcode | Name | Signers | Key accounts | Behaviour |
| --- | --- | --- | --- | --- |
| `0` | `InitVault` | `authority`, `payer` | `vault`, `rent_payer`, `vault_ata`, `mint`, `authority`, `payer`, System, Token, ATA | Verifies canonical PDAs, creates `VaultConfig` with `256 B` spare capacity, runs `CreateIdempotent` on `vault_ata`, and validates `vault_ata`. |
| `1` | `UpsertQuota` | `authority` | `vault`, `authority`, `rent_payer`, System | Reads `VaultConfig` to verify authority, PDAs and `rent_payer_bump` before resizing; inserts or updates `(beneficiary, QuotaEntry)` via `logic::plan_upsert_quota` using `Grow::Spare { bytes: 64, payer: Payer::Pda { .. } }`. |
| `2` | `Claim` | `beneficiary` | `vault`, `beneficiary`, `vault_ata`, `beneficiary_ata`, Token | Updates quota and `total_claimed` in place (`Grow::None`) via `logic::plan_claim`, checks `vault_ata` and `beneficiary_ata`, and invokes signed SPL Token `Transfer` inside `cpi_locked`. |
| `3` | `RevokeQuota` | `authority` | `vault`, `authority`, `rent_payer` | Releases unclaimed allowance via `logic::plan_revoke_quota`, removes `beneficiary` from `quotas`, and trims + refunds freed rent to `rent_payer` via `RefundPolicy::IfRentExempt`. |
| `4` | `PurgeExpired` | `authority` | `vault`, `authority`, `rent_payer` | Removes up to `32` expired entries (`now > expires_at`) via `logic::plan_revoke_quota` and `remove_sorted`, then trims + refunds freed rent to `rent_payer`. |
| `5` | `SetPaused` | `authority` | `vault`, `authority` | Toggles `paused` in place with `Grow::None` (zero resize, zero CPI). |
| `6` | `CloseVault` | `authority` | `vault`, `vault_ata`, `rent_payer`, `authority`, `destination`, Token, System | Requires `destination == authority` and `logic::can_close_vault`, closes `vault_ata`, sweeps remaining `rent_payer` lamports, and closes `VaultConfig`. |

### Custom error codes (`VaultError`)

Disjoint from Blubber's `0xB100+` error codes:

- `0x2001` `VaultPaused`, `0x2002` `ZeroAmount`, `0x2003` `QuotaExpired`, `0x2004` `ExceedsQuota`
- `0x2005` `BelowClaimed`, `0x2006` `QuotaNotFound`, `0x2007` `VaultNotEmpty`

## What Verus checks

`examples/02-allowlist-vault/src/logic.rs` is compiled directly into `blubber_example_allowlist_vault.so` and verified directly with `verus --crate-type=lib --no-cheating` (`8` verified items, no separate proof model):

- **Invariant preservation (`vault_inv`, `quota_inv`)** - proves `total_claimed <= total_allocated` and `claimed <= max_amount` across `plan_upsert_quota`, `plan_claim` and `plan_revoke_quota`.
- **Exact accounting conservation** - proves `vault_outstanding` (`total_allocated - total_claimed`) changes by the exact quota delta on upsert, claim and revoke, preserves `expires_at` on claims, and catches all `u64` overflow/underflow paths.
- **Exact error guards** - proves `BelowClaimed`, `VaultPaused`, `ZeroAmount`, `QuotaExpired` and `ExceedsQuota` return under their exact domain conditions.
- **Close safety and lifecycle (`can_close_vault`, `verify_lifecycle_conservation`)** - proves a vault is closeable iff `active_entries == 0 && vault_token_balance == 0 && vault_outstanding == 0`, and verifies an end-to-end allocate -> claim -> revoke -> close sequence.

In addition, `tests/contract.rs` runs a stateful `proptest` checking `sum(quota_remaining) == vault_outstanding` across arbitrary sequences of upserts, claims and revokes. Entrypoints, PDA checks, SPL Token CPIs and rent transfers sit outside Verus and are tested against the compiled `.so` in `tests/mollusk.rs` and `ts/e2e.test.ts`.

## TypeScript SDK

- `ts/schema.ts` - generated by `blubber-codegen` with `.assertContract({ discriminatorHex: 'bdadaa72dbfa7ad3', minAccountLen: 104, fixedPrefixLen: 84 })` and `createVaultConfigKit(programId)` (`fetch`, `fetchProgram` with `where: { mint, paused }`, `view`, `decode`).
- `ts/client.ts` - exports `findVaultPda`, `findRentPayerPda`, `findAta` and typed `@solana/kit` builders for all 7 instructions.
- `ts/e2e.test.ts` - off-chain map codec test plus a live LiteSVM E2E covering all 7 instructions, crossing the `256 B` reserve with `Payer::Pda`, `where:` pause filtering, `vaultKit.view` `O(log N)` raw-wire lookup, clock-driven `PurgeExpired` with rent refund, and full close.

## Run the checks

```bash
# Schema contract check and host + proptest suite
cargo run -p xtask -- codegen --check
cargo test -p blubber-example-allowlist-vault

# SBF v3 build, 3,840-byte stack check, and Mollusk SBF + exploit suite
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-allowlist-vault --features sbf-tests

# TypeScript typecheck and live LiteSVM E2E
npm run typecheck --workspace=@blubber-examples/allowlist-vault
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/allowlist-vault

# Verus formal verification of src/logic.rs (8 verified)
verus --crate-type=lib --no-cheating examples/02-allowlist-vault/src/logic.rs
```
