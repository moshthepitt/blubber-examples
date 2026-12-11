//! Pure `#![no_std]` accounting functions for `02-allowlist-vault`.
//!
//! These exact Rust functions both compile into the SBF `.so` binary and are
//! checked directly by Verus (`--no-cheating`), with no separate proof model.

use vstd::prelude::*;

verus! {

/// Errors returned by the vault accounting rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountingError {
    /// Vault is paused by its authority.
    VaultPaused,
    /// Claim amount must be strictly positive.
    ZeroAmount,
    /// Beneficiary quota has expired.
    QuotaExpired,
    /// Claim exceeds remaining quota allowance.
    ExceedsQuota,
    /// New quota cap is below what the beneficiary already claimed.
    BelowClaimed,
    /// Arithmetic overflow or underflow in accounting totals.
    Overflow,
}

/// Vault-wide allocation and claim totals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VaultTotals {
    pub total_allocated: u64,
    pub total_claimed: u64,
}

/// Pure copy of one beneficiary's quota entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuotaState {
    pub max_amount: u64,
    pub claimed: u64,
    pub has_expiry: bool,
    pub expires_at: i64,
}

/// Vault invariant: claimed tokens never exceed allocated totals.
pub open spec fn vault_inv(t: VaultTotals) -> bool {
    t.total_claimed <= t.total_allocated
}

/// Per-beneficiary invariant: claimed tokens never exceed the beneficiary's cap.
pub open spec fn quota_inv(q: QuotaState) -> bool {
    q.claimed <= q.max_amount
}

/// Unclaimed allowance left on a single beneficiary quota.
pub open spec fn quota_remaining(q: QuotaState) -> int {
    q.max_amount - q.claimed
}

/// Total unclaimed tokens still owed across the vault.
pub open spec fn vault_outstanding(t: VaultTotals) -> int {
    t.total_allocated - t.total_claimed
}

/// Insert or update a beneficiary's quota while maintaining `vault_inv` and `quota_inv`.
pub fn plan_upsert_quota(
    totals: VaultTotals,
    existing: Option<QuotaState>,
    new_max: u64,
    has_expiry: bool,
    expires_at: i64,
) -> (res: Result<(VaultTotals, QuotaState), AccountingError>)
    requires
        vault_inv(totals),
        match existing {
            Some(q) => quota_inv(q) && quota_remaining(q) <= vault_outstanding(totals),
            None => true,
        },
    ensures
        match res {
            Ok((next_totals, next_quota)) => {
                &&& vault_inv(next_totals)
                &&& quota_inv(next_quota)
                &&& next_totals.total_claimed == totals.total_claimed
                &&& next_quota.max_amount == new_max
                &&& next_quota.has_expiry == has_expiry
                &&& next_quota.expires_at == expires_at
                &&& match existing {
                    Some(old) => {
                        &&& next_quota.claimed == old.claimed
                        &&& new_max >= old.claimed
                        &&& vault_outstanding(next_totals)
                            == vault_outstanding(totals) - quota_remaining(old)
                                + quota_remaining(next_quota)
                    },
                    None => {
                        &&& next_quota.claimed == 0
                        &&& vault_outstanding(next_totals)
                            == vault_outstanding(totals) + (new_max as int)
                    },
                }
            },
            Err(AccountingError::BelowClaimed) => match existing {
                Some(old) => new_max < old.claimed,
                None => false,
            },
            Err(AccountingError::Overflow) => match existing {
                Some(old) => {
                    new_max >= old.claimed
                        && (totals.total_allocated as int) - quota_remaining(old)
                            + ((new_max - old.claimed) as int) > u64::MAX as int
                },
                None => (totals.total_allocated as int) + (new_max as int) > u64::MAX as int,
            },
            Err(_) => false,
        },
{
    match existing {
        Some(old) => {
            if new_max < old.claimed {
                return Err(AccountingError::BelowClaimed);
            }
            let old_remaining = old.max_amount - old.claimed;
            let new_remaining = new_max - old.claimed;
            let base = totals
                .total_allocated
                .checked_sub(old_remaining)
                .ok_or(AccountingError::Overflow)?;
            let new_allocated = base
                .checked_add(new_remaining)
                .ok_or(AccountingError::Overflow)?;
            Ok((
                VaultTotals {
                    total_allocated: new_allocated,
                    total_claimed: totals.total_claimed,
                },
                QuotaState {
                    max_amount: new_max,
                    claimed: old.claimed,
                    has_expiry,
                    expires_at,
                },
            ))
        }
        None => {
            let new_allocated = totals
                .total_allocated
                .checked_add(new_max)
                .ok_or(AccountingError::Overflow)?;
            Ok((
                VaultTotals {
                    total_allocated: new_allocated,
                    total_claimed: totals.total_claimed,
                },
                QuotaState {
                    max_amount: new_max,
                    claimed: 0,
                    has_expiry,
                    expires_at,
                },
            ))
        }
    }
}

/// Validate and compute updated counters for a beneficiary token claim.
pub fn plan_claim(
    totals: VaultTotals,
    quota: QuotaState,
    amount: u64,
    now: i64,
    paused: bool,
) -> (res: Result<(VaultTotals, QuotaState), AccountingError>)
    requires
        vault_inv(totals),
        quota_inv(quota),
        quota_remaining(quota) <= vault_outstanding(totals),
    ensures
        match res {
            Ok((next_totals, next_quota)) => {
                &&& !paused
                &&& amount > 0
                &&& (!quota.has_expiry || now <= quota.expires_at)
                &&& vault_inv(next_totals)
                &&& quota_inv(next_quota)
                &&& next_quota.claimed == quota.claimed + amount
                &&& next_quota.max_amount == quota.max_amount
                &&& next_quota.has_expiry == quota.has_expiry
                &&& next_quota.expires_at == quota.expires_at
                &&& next_totals.total_allocated == totals.total_allocated
                &&& next_totals.total_claimed == totals.total_claimed + amount
                &&& vault_outstanding(next_totals) == vault_outstanding(totals) - (amount as int)
            },
            Err(AccountingError::VaultPaused) => paused,
            Err(AccountingError::ZeroAmount) => !paused && amount == 0,
            Err(AccountingError::QuotaExpired) => {
                !paused && amount > 0 && quota.has_expiry && now > quota.expires_at
            },
            Err(AccountingError::ExceedsQuota) => {
                !paused
                    && amount > 0
                    && (!quota.has_expiry || now <= quota.expires_at)
                    && (amount as int) > quota_remaining(quota)
            },
            Err(_) => false,
        },
{
    if paused {
        return Err(AccountingError::VaultPaused);
    }
    if amount == 0 {
        return Err(AccountingError::ZeroAmount);
    }
    if quota.has_expiry && now > quota.expires_at {
        return Err(AccountingError::QuotaExpired);
    }
    let remaining = quota.max_amount - quota.claimed;
    if amount > remaining {
        return Err(AccountingError::ExceedsQuota);
    }
    let new_claimed = quota
        .claimed
        .checked_add(amount)
        .ok_or(AccountingError::Overflow)?;
    let new_total_claimed = totals
        .total_claimed
        .checked_add(amount)
        .ok_or(AccountingError::Overflow)?;
    if new_total_claimed > totals.total_allocated {
        return Err(AccountingError::Overflow);
    }
    Ok((
        VaultTotals {
            total_allocated: totals.total_allocated,
            total_claimed: new_total_claimed,
        },
        QuotaState {
            max_amount: quota.max_amount,
            claimed: new_claimed,
            has_expiry: quota.has_expiry,
            expires_at: quota.expires_at,
        },
    ))
}

/// Release a removed or expired beneficiary's unclaimed allowance from `total_allocated`.
pub fn plan_revoke_quota(
    totals: VaultTotals,
    quota: QuotaState,
) -> (res: Result<VaultTotals, AccountingError>)
    requires
        vault_inv(totals),
        quota_inv(quota),
        quota_remaining(quota) <= vault_outstanding(totals),
    ensures
        match res {
            Ok(next_totals) => {
                &&& vault_inv(next_totals)
                &&& next_totals.total_claimed == totals.total_claimed
                &&& vault_outstanding(next_totals)
                    == vault_outstanding(totals) - quota_remaining(quota)
            },
            Err(_) => false,
        },
{
    let unclaimed = quota.max_amount - quota.claimed;
    let new_allocated = totals
        .total_allocated
        .checked_sub(unclaimed)
        .ok_or(AccountingError::Overflow)?;
    if new_allocated < totals.total_claimed {
        return Err(AccountingError::Overflow);
    }
    Ok(VaultTotals {
        total_allocated: new_allocated,
        total_claimed: totals.total_claimed,
    })
}

/// Vault can close only when no active quotas remain, no unclaimed allowance
/// is left, and the SPL Token vault balance is zero.
pub fn can_close_vault(
    totals: VaultTotals,
    active_entries: u32,
    vault_token_balance: u64,
) -> (ok: bool)
    requires
        vault_inv(totals),
    ensures
        ok <==> (active_entries == 0
            && vault_token_balance == 0
            && vault_outstanding(totals) == 0),
{
    active_entries == 0
        && vault_token_balance == 0
        && totals.total_allocated == totals.total_claimed
}

/// End-to-end Verus verification calling the actual executable transitions:
/// allocate `cap`, claim `amt` (`0 < amt <= cap`), revoke the remaining quota,
/// and confirm `can_close_vault` returns `true` with `total_claimed == amt`.
#[cfg(verus_only)]
pub fn verify_lifecycle_conservation(cap: u64, amt: u64)
    requires
        0 < amt && amt <= cap,
{
    let t0 = VaultTotals { total_allocated: 0, total_claimed: 0 };
    let (t1, q1) = match plan_upsert_quota(t0, None, cap, false, 0) {
        Ok(pair) => pair,
        Err(_) => {
            assert(false);
            return;
        },
    };
    let (t2, q2) = match plan_claim(t1, q1, amt, 0, false) {
        Ok(pair) => pair,
        Err(_) => {
            assert(false);
            return;
        },
    };
    let t3 = match plan_revoke_quota(t2, q2) {
        Ok(t) => t,
        Err(_) => {
            assert(false);
            return;
        },
    };
    assert(t3.total_claimed == amt);
    assert(vault_outstanding(t3) == 0);
    let closable = can_close_vault(t3, 0, 0);
    assert(closable);
}

} // verus!
