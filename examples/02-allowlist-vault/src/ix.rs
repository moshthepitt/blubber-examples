//! Typed Wire Format v2 instruction payloads for `02-allowlist-vault`.

use blubber::{Address, FixedOption};

/// Typed instruction enum for `02-allowlist-vault` (`0..=6`).
#[blubber::record]
#[repr(u8)]
pub enum VaultIx {
    InitVault = 0,
    UpsertQuota {
        beneficiary: Address,
        max_amount: u64,
        expires_at: FixedOption<i64>,
    } = 1,
    Claim {
        amount: u64,
    } = 2,
    RevokeQuota {
        beneficiary: Address,
    } = 3,
    PurgeExpired = 4,
    SetPaused {
        paused: bool,
    } = 5,
    CloseVault = 6,
}
