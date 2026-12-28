//! Account schemas for the bonding-curve token launchpad.
//!
//! Defining two `#[blubber::account]` structs in this file causes
//! `blubber-codegen --kit` to emit `AccountsRegistry = b.registry([GlobalConfig, Curve])`.
//!
//! All trading reserves sit in the fixed part of `Curve` before the first
//! variable field, so clients and indexers can fetch prices with RPC `dataSlice`
//! without downloading metadata, tags, fee splits, or the presale map.

use blubber::{Address, ChunkedList, FixedOption, FlatList, FlatMap, Str};

/// Fixed-size fee split entry stored in `Curve.fee_splits`.
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeeShare {
    /// Wallet receiving this share of launchpad fees.
    pub recipient: Address,
    /// Share expressed in basis points (10,000 = 100%).
    pub share_bps: u16,
}

/// Variable-size graduation target enum.
#[blubber::record]
#[repr(u8)]
pub enum GraduationTarget {
    /// Still trading on the bonding curve.
    Pending = 0,
    /// Graduated to a Raydium pool.
    Raydium { pool: Address } = 1,
    /// Graduated to a named custom DEX pool.
    CustomDex { label: Str, pool: Address } = 2,
}

/// Singleton launchpad settings PDA (`seeds = [b"global"]`).
#[blubber::account]
pub struct GlobalConfig {
    /// Admin signer allowed to initialise and update protocol settings.
    pub admin: Address,
    /// Wallet receiving protocol fees.
    pub fee_vault: Address,
    /// Canonical PDA bump.
    pub bump: u8,
    /// Default swap fee in basis points.
    pub default_fee_bps: u16,
    /// Pause switch.
    pub paused: bool,
    /// Default starting virtual SOL reserves (lamports).
    pub initial_virtual_sol: u64,
    /// Default starting virtual token reserves (base units).
    pub initial_virtual_tokens: u64,
    /// Real SOL threshold (lamports) required before graduation.
    pub graduation_sol_threshold: u64,
    /// Launchpad display name.
    pub protocol_name: Str,
}

/// Per-mint bonding curve, metadata, fee splits, and presale allowlist PDA
/// (`seeds = [b"curve", mint]`).
#[blubber::account]
pub struct Curve {
    /// Token mint governed by this curve.
    pub mint: Address,
    /// Creator signer allowed to update metadata, presale caps, and graduation.
    pub creator: Address,
    /// Canonical PDA bump.
    pub bump: u8,
    /// Canonical PDA bump for the System-owned SOL reserve vault (`[b"sol_vault", mint]`).
    pub sol_vault_bump: u8,
    /// True once the curve hits its graduation threshold (filterable via `where: { complete: false }`).
    pub complete: bool,
    /// Virtual SOL reserves for constant-product pricing (`k = v_sol * v_tok`).
    pub virtual_sol_reserves: u64,
    /// Virtual token reserves for constant-product pricing.
    pub virtual_token_reserves: u64,
    /// Real SOL lamports held by this curve.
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
    /// Metadata JSON URI (editable in place).
    pub uri: Str,
    /// Growable chunked list of tags.
    pub tags: ChunkedList<Str>,
    /// Growable list of collaborator or referral fee splits.
    pub fee_splits: FlatList<FeeShare>,
    /// Optional presale allowlist (buyer -> remaining max lamports), cleared on graduation.
    pub presale_allowlist: FlatMap<Address, u64>,
    /// Graduation venue record.
    pub graduation_target: GraduationTarget,
}
