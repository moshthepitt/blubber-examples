//! Account and fixed-size value schemas for the SPL Token allowlist vault.
//!
//! `xtask` exports compiled `EXPORT` metadata via `blubber::export_schema_json`
//! and passes that JSON to `blubber-codegen` to generate `ts/schema.ts`.

use blubber::{Address, FixedOption, FlatMap};

/// Per-beneficiary claim quota stored in `VaultConfig.quotas`.
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuotaEntry {
    /// Maximum cumulative base units this beneficiary may claim.
    pub max_amount: u64,
    /// Cumulative base units already claimed by this beneficiary.
    pub claimed: u64,
    /// Optional Unix expiry timestamp (always 9 bytes, zeroed when `None`).
    pub expires_at: FixedOption<i64>,
}

/// Allowlist and claim vault PDA (`seeds = [b"vault", authority, mint]`).
#[blubber::account]
pub struct VaultConfig {
    /// Admin signer allowed to manage quotas, pause, and close the vault.
    pub authority: Address,
    /// SPL Token mint held in the vault's Associated Token Account.
    pub mint: Address,
    /// Canonical PDA bump for this `VaultConfig` account.
    pub bump: u8,
    /// Canonical PDA bump for the System-owned rent payer (`[b"rent_payer", vault]`).
    pub rent_payer_bump: u8,
    /// Canonical ATA bump for the vault's SPL Token account.
    pub vault_ata_bump: u8,
    /// Pause switch (usable in RPC `memcmp` filters via `where:`).
    pub paused: bool,
    /// Sum of `max_amount` across active quotas plus historical claimed amounts.
    pub total_allocated: u64,
    /// Cumulative tokens claimed across all beneficiaries.
    pub total_claimed: u64,
    /// Sorted map of allowlisted beneficiaries to their quota entries.
    pub quotas: FlatMap<Address, QuotaEntry>,
}
