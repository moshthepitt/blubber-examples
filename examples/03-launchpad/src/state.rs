//! Blubber schemas for the Pump.fun-style bonding curve launchpad.
//!
//! Two `#[blubber::schema(account)]` roots live here so `blubber-codegen --kit`
//! automatically emits `AccountsRegistry = b.registry([GlobalConfig, Curve])`.
//!
//! All hot trading reserves sit in `Curve`'s fixed prefix (`[12..fixedPrefixLen)`),
//! so UIs and indexers stream prices via RPC `dataSlice` without downloading
//! variable metadata, tags, fee splits, or presale allowlists.

use blubber::{Address, FixedOption, List, Map, Str};

/// Fixed-width fee split recipient entry (`List<FeeShare>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, blubber::Fixed)]
pub struct FeeShare {
    /// Wallet receiving this share of launchpad fees.
    pub recipient: Address,
    /// Share expressed in basis points (10,000 = 100%).
    pub share_bps: u16,
}

/// Variable-width graduation target enum (`#[blubber::schema]` enum).
#[blubber::schema]
#[repr(u8)]
pub enum GraduationTarget {
    /// Curve is still actively trading on the bonding curve.
    Pending = 0,
    /// Graduated to a canonical Raydium liquidity pool.
    Raydium { pool: Address } = 1,
    /// Graduated to a named custom DEX venue.
    CustomDex { label: Str, pool: Address } = 2,
}

/// Singleton launchpad configuration PDA (`seeds = [b"global"]`).
#[blubber::schema(account)]
pub struct GlobalConfig {
    /// Admin signer authorised to initialise and update protocol parameters.
    pub admin: Address,
    /// Fee collection wallet.
    pub fee_vault: Address,
    /// Canonical PDA bump.
    pub bump: u8,
    /// Default swap fee in basis points.
    pub default_fee_bps: u16,
    /// Emergency pause switch.
    pub paused: bool,
    /// Default initial virtual SOL reserves (lamports).
    pub initial_virtual_sol: u64,
    /// Default initial virtual token reserves (base units).
    pub initial_virtual_tokens: u64,
    /// Real SOL threshold (lamports) triggering graduation eligibility.
    pub graduation_sol_threshold: u64,
    /// Human-readable launchpad brand stored in the variable tail.
    pub protocol_name: Str,
}

/// Per-mint bonding curve + metadata + fee splits + presale allowlist PDA
/// (`seeds = [b"curve", mint]`).
#[blubber::schema(account)]
pub struct Curve {
    /// Token mint governed by this bonding curve.
    pub mint: Address,
    /// Creator signer authorised to update metadata, presale caps, and graduation.
    pub creator: Address,
    /// Canonical PDA bump.
    pub bump: u8,
    /// Whether the curve has graduated (filterable via `where: { complete: false }`).
    pub complete: bool,
    /// Virtual SOL reserves for constant-product pricing (`k = v_sol * v_tok`).
    pub virtual_sol_reserves: u64,
    /// Virtual token reserves for constant-product pricing.
    pub virtual_token_reserves: u64,
    /// Actual SOL lamports accumulated on this curve.
    pub real_sol_reserves: u64,
    /// Remaining real token inventory on this curve.
    pub real_token_reserves: u64,
    /// Total swap fee in basis points.
    pub total_fee_bps: u16,
    /// Unix timestamp of graduation (`None` while active).
    pub graduation_ts: FixedOption<i64>,
    /// Token display name.
    pub name: Str,
    /// Token ticker symbol.
    pub symbol: Str,
    /// Metadata JSON URI (updatable in place).
    pub uri: Str,
    /// Growable discovery tags.
    pub tags: List<Str>,
    /// Growable collaborator / referral fee splits.
    pub fee_splits: List<FeeShare>,
    /// Optional presale allowlist (buyer -> remaining max lamports); cleared on graduation.
    pub presale_allowlist: Map<Address, u64>,
    /// Graduation venue record (variable-width enum).
    pub graduation_target: GraduationTarget,
}
