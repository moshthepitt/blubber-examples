# 02-allowlist-vault

Spawning one PDA (program-owned address) per allowlisted user burns 128 bytes of Solana account-header rent on every beneficiary and forces your client to track hundreds of accounts. This claim vault packs every beneficiary into one sorted map (`57 B/user`), auto-funds map growth from a PDA rent payer, locks SPL Token CPIs (cross-program calls) against reentrancy, and proves all 8 accounting rules directly on the compiled Rust with Verus.

## Account layout

Each `(authority, mint)` pair owns one `VaultConfig` PDA, one System-owned `rent_payer` PDA that funds map growth and receives shrink refunds, and one standard SPL Token ATA (standard token account) `vault_ata`:

```text
+-------------------------------------------------------------------+
| VaultConfig PDA   seeds: ["vault", authority, mint]               |
| min size: 104 B   initial spare: 256 B (covers first 4 quotas)    |
+-------------------------------------------------------------------+
| Fixed prefix (100 B)                                              |
|   16 B  Blubber header                                            |
|   64 B  authority: Address, mint: Address                         |
|    4 B  bump, rent_payer_bump, vault_ata_bump, paused             |
|   16 B  total_allocated: u64, total_claimed: u64                  |
+-------------------------------------------------------------------+
| Variable tail                                                     |
|   quotas: Map<Address, QuotaEntry>       (57 B per user)          |
|     +-- QuotaEntry (25 B fixed): max_amount, claimed, expires_at  |
+-------------------------+-----------------------------------------+
                          |
          +---------------+-------------------+
          v                                   v
+-----------------------------+     +---------------------------------+
| rent_payer PDA              |     | vault_ata (SPL Token ATA)       |
| seeds: ["rent_payer",vault] |     | owner = VaultConfig PDA         |
| System-owned; pays growth   |     | mint  = VaultConfig.mint        |
| rent & gets shrink refunds  |     | created via CreateIdempotent    |
+-----------------------------+     +---------------------------------+
```

## Why it's built this way

- **First 4 entries cost zero resizes, then PDA-funded growth takes over:** Because `quotas` is the sole variable field, each entry adds exactly `57 B` with zero directory overhead. The `256 B` initial spare buffer absorbs the first 4 entries (`228 B`) with zero `resize` or `Rent::get()` calls; entry #5 triggers a signed `Payer::Pda` transfer from `rent_payer` (so fund `rent_payer` before exceeding 4 users).
- **Grief-proof vault setup:** `InitVault` uses `pinocchio::create` (handles 1-lamport pre-funded PDAs) and `CreateIdempotent` (safe even if pre-created) for `vault_ata`, then verifies the default ATA address, mint, owner, and that no delegate or close authority is set.
- **Reentrancy-locked SPL Token claims:** `Claim` updates the user's quota and `total_claimed` in place (`Handle::edit`) *before* calling SPL Token `Transfer` inside `cpi_locked`, which locks the 16-byte header during the external call and re-verifies it on return.
- **Batched expired cleanup with live rent refunds:** `PurgeExpired` removes up to 32 expired entries per call (two 16-key sorted passes via `remove_sorted`), updates `total_allocated`, and returns freed rent to `rent_payer` via `Handle::trim(Some(rent_payer))`.
- **`O(log N)` client lookups without decoding the map:** Off-chain code can call `vaultKit.view(raw).data.get('quotas').get(beneficiary)` to binary-search raw account bytes directly instead of deserialising every user (or `vaultKit.viewVerified(raw)` for full validation).

## Instructions

| Instruction | What it does |
| --- | --- |
| `0` `InitVault` | Creates `VaultConfig` with `256 B` spare bytes, runs `CreateIdempotent` on `vault_ata`, and validates the vault ATA. |
| `1` `UpsertQuota` | Authority-only insert/update of a beneficiary quota (rejects `max_amount < claimed`); grows from `rent_payer` when spare runs out. |
| `2` `Claim` | Beneficiary-signed claim; checks pause, expiry and remaining quota, updates accounting in place, and transfers tokens inside `cpi_locked`. |
| `3` `RevokeQuota` | Releases unclaimed allowance, removes the beneficiary, and refunds freed rent to `rent_payer`. |
| `4` `PurgeExpired` | Removes up to 32 expired quotas (`now > expires_at`) and refunds freed rent to `rent_payer`. |
| `5` `SetPaused` | Toggles `paused` in place (`Handle::edit`, zero CPIs). |
| `6` `CloseVault` | Requires zero active quotas and `destination == authority`; sweeps any remaining dust tokens to `destination_ata`, closes `vault_ata`, sweeps `rent_payer`, and closes `VaultConfig`. |

## Formal proofs & tests

`examples/02-allowlist-vault/src/logic.rs` is compiled straight into the `.so` binary and proved with `verus --crate-type=lib --no-cheating` (`8` verified, no separate proof model): `total_claimed <= total_allocated`, `claimed <= max_amount`, exact outstanding totals and expiry preservation across upsert/claim/revoke, overflow-free `u64` maths, and close safety. Peak SBF stack frame is `1,280 B` (`<= 3,840 B` gate). `tests/contract.rs` adds a stateful `proptest` checking map sum conservation, and `tests/mollusk.rs` + `ts/e2e.test.ts` test entrypoints, PDAs, CPIs and exploits against the live `.so`.

## Run the checks

```bash
cargo test -p blubber-example-allowlist-vault
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-allowlist-vault --features sbf-tests
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/allowlist-vault
verus --crate-type=lib --no-cheating examples/02-allowlist-vault/src/logic.rs
```
