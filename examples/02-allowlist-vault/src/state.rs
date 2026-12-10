//! Blubber account and fixed-value schemas for the RWA / compliance allowlist vault.
//!
//! `blubber-codegen` parses this file directly to generate `ts/schema.ts`.

use blubber::{Address, FixedOption, Map};

/// Per-beneficiary claim quota stored in `VaultConfig.quotas`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, blubber::Fixed)]
pub struct QuotaEntry {
    /// Maximum cumulative base units this beneficiary may claim.
    pub max_amount: u64,
    /// Cumulative base units already claimed by this beneficiary.
    pub claimed: u64,
    /// Optional Unix expiry timestamp (always 9 bytes, zeroed when `None`).
    pub expires_at: FixedOption<i64>,
}

/// On-chain compliance & quota vault PDA (`seeds = [b"vault", authority, mint]`).
#[blubber::schema(account)]
pub struct VaultConfig {
    /// Admin signer authorised to manage quotas, pause, and close the vault.
    pub authority: Address,
    /// SPL Token mint held in the vault's Associated Token Account.
    pub mint: Address,
    /// Canonical PDA bump for this `VaultConfig` account.
    pub bump: u8,
    /// Canonical PDA bump for the System-owned rent payer (`[b"rent_payer", vault]`).
    pub rent_payer_bump: u8,
    /// Emergency circuit-breaker flag (queryable via fixed-prefix `memcmp` `where:`).
    pub paused: bool,
    /// Sum of `max_amount` across active quotas plus historical claimed totals.
    pub total_allocated: u64,
    /// Cumulative tokens claimed across all beneficiaries.
    pub total_claimed: u64,
    /// Sorted map of allowlisted beneficiaries to their fixed-width quota entries.
    pub quotas: Map<Address, QuotaEntry>,
}
