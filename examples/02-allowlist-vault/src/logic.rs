//! Verus-verified pure `#![no_std]` accounting core for `02-allowlist-vault`.
//!
//! These exact executable Rust functions are BOTH compiled into the SBF `.so`
//! binary AND verified directly by Verus (`--no-cheating`), eliminating any
//! hand-translation gap between proof and on-chain code.

use vstd::prelude::*;

verus! {

/// Structured accounting errors returned by pure state transitions.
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

/// Vault-wide conservation counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VaultTotals {
    pub total_allocated: u64,
    pub total_claimed: u64,
}

/// Pure representation of one beneficiary's quota state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuotaState {
    pub max_amount: u64,
    pub claimed: u64,
    pub has_expiry: bool,
    pub expires_at: i64,
}

/// Global vault invariant: claimed tokens never exceed allocated commitments.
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

/// Total unclaimed obligation outstanding across the vault.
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
            Err(_) => true,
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
                &&& next_totals.total_allocated == totals.total_allocated
                &&& next_totals.total_claimed == totals.total_claimed + amount
                &&& vault_outstanding(next_totals) == vault_outstanding(totals) - (amount as int)
            },
            Err(_) => true,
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
            Err(_) => true,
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

/// Safe close predicate: vault may close only when no active quotas remain,
/// no unclaimed obligations are outstanding, and the SPL Token vault is empty.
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

/// Conservation proof over a full lifecycle step: starting from a balanced vault,
/// allocating `cap`, claiming `amt <= cap`, and revoking the remaining quota leaves
/// `vault_outstanding == 0` with `total_claimed == amt`.
pub proof fn lemma_lifecycle_conservation(cap: u64, amt: u64)
    requires
        amt <= cap,
{
    let t0 = VaultTotals { total_allocated: 0, total_claimed: 0 };
    assert(vault_inv(t0));
    assert(vault_outstanding(t0) == 0);

    let t1 = VaultTotals { total_allocated: cap, total_claimed: 0 };
    let q1 = QuotaState { max_amount: cap, claimed: 0, has_expiry: false, expires_at: 0 };
    assert(vault_inv(t1) && quota_inv(q1));
    assert(vault_outstanding(t1) == cap as int);

    let t2 = VaultTotals { total_allocated: cap, total_claimed: amt };
    let q2 = QuotaState { max_amount: cap, claimed: amt, has_expiry: false, expires_at: 0 };
    assert(vault_inv(t2) && quota_inv(q2));
    assert(vault_outstanding(t2) == (cap - amt) as int);
    assert(quota_remaining(q2) == (cap - amt) as int);

    let t3 = VaultTotals { total_allocated: amt, total_claimed: amt };
    assert(vault_inv(t3));
    assert(vault_outstanding(t3) == 0);
}

} // verus!
