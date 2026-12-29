//! Blubber account schemas for the Anchor `&mut [u8]` drop-in example.

use blubber::prelude::*;

/// Compact growable ledger replacing a fixed-capacity `#[account(zero_copy)]` slab.
///
/// Stores balances in a compact sorted `Map<Address, u64>` (`40 B` per active entry,
/// supporting `get_disjoint_mut`) and variable-length audit notes in a `List<Str>`
/// without paying upfront for unused slots.
#[blubber::account]
pub struct TreasuryLedger {
    pub authority: Address,
    pub fee_bps: u16,
    pub balances: Map<Address, u64>,
    pub notes: List<Str>,
}

/// Single-collection ledger whose trailing `Map<Address, u64>` matches Anchor's Borsh
/// `BTreeMap<Pubkey, u64>` payload byte-for-byte, allowing in-place migration with no heap
/// allocation via [`blubber::transform::migrate_from_prefix`].
#[blubber::account]
pub struct BalanceLedger {
    pub authority: Address,
    pub fee_bps: u16,
    pub balances: Map<Address, u64>,
}
