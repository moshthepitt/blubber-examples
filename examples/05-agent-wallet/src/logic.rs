//! Pure `#![no_std]` policy, rolling-window spend, quorum, and headroom logic
//! for `05-agent-wallet`.
//!
//! These exact Rust functions both compile into the SBF `.so` binary and are
//! verified directly by Verus (`--no-cheating`), with no separate proof model.

use vstd::prelude::*;

verus! {

/// Maximum number of guardians allowed in one wallet.
pub const MAX_GUARDIANS: u8 = 16;
/// Maximum allowlisted target programs per agent session.
pub const MAX_ALLOWED_PROGRAMS: u8 = 8;
/// Maximum per-mint spend policies per agent session.
pub const MAX_MINT_LIMITS: u8 = 8;
/// Maximum number of stored escalation proposals in one wallet (bounds queue growth).
pub const MAX_ESCALATIONS: u32 = 64;
/// Maximum UTF-8 byte length of a session label.
pub const MAX_LABEL_BYTES: usize = 64;
/// Maximum UTF-8 byte length of a proposal memo.
pub const MAX_MEMO_BYTES: usize = 128;
/// Maximum byte length of proposal audit calldata.
pub const MAX_CALLDATA_BYTES: usize = 512;
/// Maximum expired/stale/finalized proposals pruned per instruction.
pub const MAX_PRUNE_PER_IX: usize = 32;

/// Pure domain errors returned by `05-agent-wallet` policy checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyError {
    /// Wallet is paused.
    WalletPaused,
    /// Guardian count or threshold violates `1 <= threshold <= guardians_len <= MAX_GUARDIANS`.
    InvalidGuardianConfig,
    /// Spend window parameters are invalid (`per_tx_cap == 0`, `window_cap < per_tx_cap`, or `window_secs <= 0`).
    InvalidSpendWindow,
    /// Agent session is suspended.
    SessionInactive,
    /// Agent session has expired.
    SessionExpired,
    /// Target CPI program is not on the session allowlist.
    ProgramNotAllowed,
    /// Transfer amount must be strictly positive.
    ZeroAmount,
    /// Transfer exceeds `per_tx_cap`.
    ExceedsPerTxCap,
    /// Transfer exceeds remaining `window_cap` budget.
    ExceedsWindowCap,
    /// Signer is not authorized for this guardian/executor action.
    Unauthorized,
    /// Proposal is no longer in `Pending` status.
    ProposalNotPending,
    /// Proposal has expired (`now > expires_at` or `expires_at <= now` at creation).
    ProposalExpired,
    /// Proposal belongs to an older guardian epoch invalidated by rotation.
    StaleProposalEpoch,
    /// Guardian already approved this proposal.
    AlreadyApproved,
    /// Proposal has fewer approvals than `threshold`.
    InsufficientApprovals,
    /// Escalation queue has reached `MAX_ESCALATIONS`; prune finalized/expired proposals first.
    TooManyEscalations,
    /// Counter or arithmetic overflow.
    Overflow,
}

/// Pure copy of `SpendWindow` used inside Verus-verified policy transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpendWindowState {
    pub per_tx_cap: u64,
    pub window_cap: u64,
    pub window_secs: i64,
    pub window_start: i64,
    pub window_spent: u64,
}

/// Invariant maintained by every valid `SpendWindowState`.
pub open spec fn spend_window_inv(w: SpendWindowState) -> bool {
    &&& w.per_tx_cap > 0
    &&& w.window_cap >= w.per_tx_cap
    &&& w.window_secs > 0
    &&& w.window_spent <= w.window_cap
}

/// Invariant maintained by every valid guardian configuration.
pub open spec fn guardian_config_inv(threshold: u8, guardians_len: u8) -> bool {
    1 <= threshold && threshold <= guardians_len && guardians_len <= MAX_GUARDIANS
}

/// Whether a rolling spend window starts fresh at timestamp `now`.
///
/// Uses `window_spent == 0` as the exact, collision-free uninitialized marker
/// (since every accepted spend has `amount > 0`, an active window always has
/// `window_spent > 0` regardless of whether `window_start` is `0` or negative).
pub open spec fn window_elapsed(window: SpendWindowState, now: i64) -> bool {
    window.window_spent == 0 || (now as int) >= (window.window_start as int) + (window.window_secs as int)
}

/// Validate guardian count and threshold (`1 <= threshold <= guardians_len <= MAX_GUARDIANS`).
pub fn validate_guardian_config(threshold: u8, guardians_len: u8) -> (res: Result<(), PolicyError>)
    ensures
        res.is_ok() <==> guardian_config_inv(threshold, guardians_len),
        res.is_err() ==> res == Err(PolicyError::InvalidGuardianConfig),
{
    if threshold == 0 || guardians_len == 0 || guardians_len > MAX_GUARDIANS || threshold > guardians_len {
        return Err(PolicyError::InvalidGuardianConfig);
    }
    Ok(())
}

/// Validate and construct a fresh `SpendWindowState`.
pub fn validate_spend_window(
    per_tx_cap: u64,
    window_cap: u64,
    window_secs: i64,
) -> (res: Result<SpendWindowState, PolicyError>)
    ensures
        match res {
            Ok(w) => {
                &&& spend_window_inv(w)
                &&& w.per_tx_cap == per_tx_cap
                &&& w.window_cap == window_cap
                &&& w.window_secs == window_secs
                &&& w.window_start == 0
                &&& w.window_spent == 0
            },
            Err(PolicyError::InvalidSpendWindow) => {
                per_tx_cap == 0 || window_cap < per_tx_cap || window_secs <= 0
            },
            Err(_) => false,
        },
{
    if per_tx_cap == 0 || window_cap < per_tx_cap || window_secs <= 0 {
        return Err(PolicyError::InvalidSpendWindow);
    }
    Ok(SpendWindowState {
        per_tx_cap,
        window_cap,
        window_secs,
        window_start: 0,
        window_spent: 0,
    })
}

/// Enforce pause, session activity, expiry, program allowlist, per-tx cap, and
/// rolling-window spend cap, returning the updated `SpendWindowState`.
#[allow(clippy::too_many_arguments)]
pub fn plan_agent_spend(
    paused: bool,
    is_active: bool,
    has_expiry: bool,
    expires_at: i64,
    program_allowed: bool,
    window: SpendWindowState,
    amount: u64,
    now: i64,
) -> (res: Result<SpendWindowState, PolicyError>)
    requires
        spend_window_inv(window),
    ensures
        match res {
            Ok(next) => {
                &&& !paused
                &&& is_active
                &&& (!has_expiry || now <= expires_at)
                &&& program_allowed
                &&& amount > 0
                &&& amount <= window.per_tx_cap
                &&& spend_window_inv(next)
                &&& next.per_tx_cap == window.per_tx_cap
                &&& next.window_cap == window.window_cap
                &&& next.window_secs == window.window_secs
                &&& next.window_spent > 0
                &&& next.window_spent <= window.window_cap
                &&& if window_elapsed(window, now) {
                    next.window_start == now && next.window_spent == amount
                } else {
                    next.window_start == window.window_start
                        && (next.window_spent as int) == (window.window_spent as int) + (amount as int)
                }
                &&& ((window.window_spent > 0 && now >= window.window_start)
                    ==> next.window_start >= window.window_start)
                &&& ((window.window_spent > 0 && now < window.window_start)
                    ==> (next.window_start == window.window_start
                        && (next.window_spent as int) == (window.window_spent as int) + (amount as int)))
            },
            Err(PolicyError::WalletPaused) => paused,
            Err(PolicyError::SessionInactive) => !paused && !is_active,
            Err(PolicyError::SessionExpired) => !paused && is_active && has_expiry && now > expires_at,
            Err(PolicyError::ProgramNotAllowed) => {
                !paused && is_active && (!has_expiry || now <= expires_at) && !program_allowed
            },
            Err(PolicyError::ZeroAmount) => {
                !paused && is_active && (!has_expiry || now <= expires_at) && program_allowed
                    && amount == 0
            },
            Err(PolicyError::ExceedsPerTxCap) => {
                !paused && is_active && (!has_expiry || now <= expires_at) && program_allowed
                    && amount > window.per_tx_cap
            },
            Err(PolicyError::ExceedsWindowCap) => {
                &&& !paused
                &&& is_active
                &&& (!has_expiry || now <= expires_at)
                &&& program_allowed
                &&& amount > 0
                &&& amount <= window.per_tx_cap
                &&& !window_elapsed(window, now)
                &&& (window.window_spent as int) + (amount as int) > (window.window_cap as int)
            },
            Err(_) => false,
        },
{
    if paused {
        return Err(PolicyError::WalletPaused);
    }
    if !is_active {
        return Err(PolicyError::SessionInactive);
    }
    if has_expiry && now > expires_at {
        return Err(PolicyError::SessionExpired);
    }
    if !program_allowed {
        return Err(PolicyError::ProgramNotAllowed);
    }
    if amount == 0 {
        return Err(PolicyError::ZeroAmount);
    }
    if amount > window.per_tx_cap {
        return Err(PolicyError::ExceedsPerTxCap);
    }

    // `window_spent == 0` is an exact uninitialized sentinel (all accepted spends have `amount > 0`).
    // Overflow-free elapsed check uses `i128` widening; backwards timestamps never reset active windows.
    let reset = if window.window_spent == 0 {
        true
    } else {
        let now_i128 = now as i128;
        let end_i128 = (window.window_start as i128) + (window.window_secs as i128);
        now_i128 >= end_i128
    };

    let (eff_start, eff_spent) = if reset {
        (now, 0u64)
    } else {
        (window.window_start, window.window_spent)
    };

    let remaining = window.window_cap - eff_spent;
    if amount > remaining {
        return Err(PolicyError::ExceedsWindowCap);
    }
    let new_spent = eff_spent + amount;

    Ok(SpendWindowState {
        per_tx_cap: window.per_tx_cap,
        window_cap: window.window_cap,
        window_secs: window.window_secs,
        window_start: eff_start,
        window_spent: new_spent,
    })
}

/// Validate that a proposer may enqueue a new escalation proposal without exceeding `MAX_ESCALATIONS`.
pub fn check_can_propose(
    paused: bool,
    is_authorized: bool,
    escalations_len: u32,
    amount: u64,
    now: i64,
    expires_at: i64,
) -> (res: Result<(), PolicyError>)
    ensures
        res.is_ok() <==> (
            !paused
                && is_authorized
                && escalations_len < MAX_ESCALATIONS
                && amount > 0
                && expires_at > now
        ),
        match res {
            Ok(()) => true,
            Err(PolicyError::WalletPaused) => paused,
            Err(PolicyError::Unauthorized) => !paused && !is_authorized,
            Err(PolicyError::TooManyEscalations) => {
                !paused && is_authorized && escalations_len >= MAX_ESCALATIONS
            },
            Err(PolicyError::ZeroAmount) => {
                !paused && is_authorized && escalations_len < MAX_ESCALATIONS && amount == 0
            },
            Err(PolicyError::ProposalExpired) => {
                !paused && is_authorized && escalations_len < MAX_ESCALATIONS
                    && amount > 0 && expires_at <= now
            },
            Err(_) => false,
        },
{
    if paused {
        return Err(PolicyError::WalletPaused);
    }
    if !is_authorized {
        return Err(PolicyError::Unauthorized);
    }
    if escalations_len >= MAX_ESCALATIONS {
        return Err(PolicyError::TooManyEscalations);
    }
    if amount == 0 {
        return Err(PolicyError::ZeroAmount);
    }
    if expires_at <= now {
        return Err(PolicyError::ProposalExpired);
    }
    Ok(())
}

/// Validate that a guardian may record a new approval on an escalation proposal.
#[allow(clippy::too_many_arguments)]
pub fn check_can_approve(
    paused: bool,
    is_guardian: bool,
    is_pending: bool,
    proposal_epoch: u32,
    wallet_epoch: u32,
    now: i64,
    expires_at: i64,
    already_approved: bool,
) -> (res: Result<(), PolicyError>)
    ensures
        res.is_ok() <==> (
            !paused
                && is_guardian
                && is_pending
                && proposal_epoch == wallet_epoch
                && now <= expires_at
                && !already_approved
        ),
        match res {
            Ok(()) => true,
            Err(PolicyError::WalletPaused) => paused,
            Err(PolicyError::Unauthorized) => !paused && !is_guardian,
            Err(PolicyError::ProposalNotPending) => !paused && is_guardian && !is_pending,
            Err(PolicyError::StaleProposalEpoch) => {
                !paused && is_guardian && is_pending && proposal_epoch != wallet_epoch
            },
            Err(PolicyError::ProposalExpired) => {
                !paused && is_guardian && is_pending && proposal_epoch == wallet_epoch
                    && now > expires_at
            },
            Err(PolicyError::AlreadyApproved) => {
                !paused && is_guardian && is_pending && proposal_epoch == wallet_epoch
                    && now <= expires_at && already_approved
            },
            Err(_) => false,
        },
{
    if paused {
        return Err(PolicyError::WalletPaused);
    }
    if !is_guardian {
        return Err(PolicyError::Unauthorized);
    }
    if !is_pending {
        return Err(PolicyError::ProposalNotPending);
    }
    if proposal_epoch != wallet_epoch {
        return Err(PolicyError::StaleProposalEpoch);
    }
    if now > expires_at {
        return Err(PolicyError::ProposalExpired);
    }
    if already_approved {
        return Err(PolicyError::AlreadyApproved);
    }
    Ok(())
}

/// Validate that an escalation proposal satisfies guardian quorum and may execute.
#[allow(clippy::too_many_arguments)]
pub fn check_can_execute(
    paused: bool,
    is_authorized_executor: bool,
    is_pending: bool,
    proposal_epoch: u32,
    wallet_epoch: u32,
    now: i64,
    expires_at: i64,
    approvals_len: u32,
    threshold: u8,
) -> (res: Result<(), PolicyError>)
    requires
        threshold >= 1,
    ensures
        res.is_ok() <==> (
            !paused
                && is_authorized_executor
                && is_pending
                && proposal_epoch == wallet_epoch
                && now <= expires_at
                && (approvals_len as int) >= (threshold as int)
        ),
        match res {
            Ok(()) => true,
            Err(PolicyError::WalletPaused) => paused,
            Err(PolicyError::Unauthorized) => !paused && !is_authorized_executor,
            Err(PolicyError::ProposalNotPending) => !paused && is_authorized_executor && !is_pending,
            Err(PolicyError::StaleProposalEpoch) => {
                !paused && is_authorized_executor && is_pending && proposal_epoch != wallet_epoch
            },
            Err(PolicyError::ProposalExpired) => {
                !paused && is_authorized_executor && is_pending && proposal_epoch == wallet_epoch
                    && now > expires_at
            },
            Err(PolicyError::InsufficientApprovals) => {
                !paused && is_authorized_executor && is_pending && proposal_epoch == wallet_epoch
                    && now <= expires_at && (approvals_len as int) < (threshold as int)
            },
            Err(_) => false,
        },
{
    if paused {
        return Err(PolicyError::WalletPaused);
    }
    if !is_authorized_executor {
        return Err(PolicyError::Unauthorized);
    }
    if !is_pending {
        return Err(PolicyError::ProposalNotPending);
    }
    if proposal_epoch != wallet_epoch {
        return Err(PolicyError::StaleProposalEpoch);
    }
    if now > expires_at {
        return Err(PolicyError::ProposalExpired);
    }
    if approvals_len < (threshold as u32) {
        return Err(PolicyError::InsufficientApprovals);
    }
    Ok(())
}

/// Validate that the owner or any guardian may reject a pending escalation proposal
/// (allowed even while paused so hostile proposals can be cancelled without rotating guardians).
pub fn check_can_reject(
    is_owner_or_guardian: bool,
    is_pending: bool,
) -> (res: Result<(), PolicyError>)
    ensures
        res.is_ok() <==> (is_owner_or_guardian && is_pending),
        match res {
            Ok(()) => true,
            Err(PolicyError::Unauthorized) => !is_owner_or_guardian,
            Err(PolicyError::ProposalNotPending) => is_owner_or_guardian && !is_pending,
            Err(_) => false,
        },
{
    if !is_owner_or_guardian {
        return Err(PolicyError::Unauthorized);
    }
    if !is_pending {
        return Err(PolicyError::ProposalNotPending);
    }
    Ok(())
}

/// Determine whether a proposal may be pruned to reclaim SOL rent:
/// finalized (executed/rejected), invalidated by a guardian epoch rotation, or expired.
pub fn should_prune_proposal(
    is_pending: bool,
    proposal_epoch: u32,
    wallet_epoch: u32,
    now: i64,
    expires_at: i64,
) -> (prune: bool)
    ensures
        prune <==> (!is_pending || proposal_epoch != wallet_epoch || now > expires_at),
{
    !is_pending || proposal_epoch != wallet_epoch || now > expires_at
}

/// Owner or any guardian may pause (`target_paused == true`); only the owner may unpause.
pub fn can_set_paused(is_owner: bool, is_guardian: bool, target_paused: bool) -> (ok: bool)
    ensures
        ok <==> (is_owner || (target_paused && is_guardian)),
{
    if target_paused {
        is_owner || is_guardian
    } else {
        is_owner
    }
}

/// Wallet can close only when both `sessions` and `escalations` are empty.
pub fn can_close_wallet(sessions_len: u32, escalations_len: u32) -> (ok: bool)
    ensures
        ok <==> (sessions_len == 0 && escalations_len == 0),
{
    sessions_len == 0 && escalations_len == 0
}

/// Increment `guardian_epoch`, checking for `u32` overflow.
pub fn next_guardian_epoch(current: u32) -> (res: Result<u32, PolicyError>)
    ensures
        match res {
            Ok(next) => next == current + 1 && next > current,
            Err(PolicyError::Overflow) => current == u32::MAX,
            Err(_) => false,
        },
{
    current.checked_add(1).ok_or(PolicyError::Overflow)
}

/// Increment `next_proposal_id`, checking for `u64` overflow.
pub fn next_proposal_id(current: u64) -> (res: Result<u64, PolicyError>)
    ensures
        match res {
            Ok(next) => next == current + 1 && next > current,
            Err(PolicyError::Overflow) => current == u64::MAX,
            Err(_) => false,
        },
{
    current.checked_add(1).ok_or(PolicyError::Overflow)
}

/// Conservative spare-byte headroom needed to insert/replace one `AgentSession`.
pub fn register_session_headroom(
    label_len: usize,
    programs_count: u8,
    limits_count: u8,
) -> (bytes: u32)
    requires
        label_len <= MAX_LABEL_BYTES,
        programs_count <= MAX_ALLOWED_PROGRAMS,
        limits_count <= MAX_MINT_LIMITS,
    ensures
        bytes == 102 + (label_len as u32) + (programs_count as u32) * 32 + (limits_count as u32) * 72,
        bytes <= 1024,
{
    102u32 + (label_len as u32) + (programs_count as u32) * 32u32 + (limits_count as u32) * 72u32
}

/// Conservative spare-byte headroom needed to insert one `Proposal`.
pub fn propose_escalation_headroom(memo_len: usize, calldata_len: usize) -> (bytes: u32)
    requires
        memo_len <= MAX_MEMO_BYTES,
        calldata_len <= MAX_CALLDATA_BYTES,
    ensures
        bytes == 185 + (memo_len as u32) + (calldata_len as u32),
        bytes <= 1024,
{
    185u32 + (memo_len as u32) + (calldata_len as u32)
}

/// End-to-end Verus verification calling the actual executable transitions:
/// 1. Validates a 2-of-3 guardian set and rolling spend window, including `now == 0` enforcement.
/// 2. Executes two spends inside the window, proves a third exceeding `window_cap` fails,
///    advances time past `window_secs`, and proves the window resets cleanly.
/// 3. Proves `MAX_ESCALATIONS` cap, `RejectEscalation` + pruning, 2-of-3 quorum execution,
///    and guardian rotation epoch invalidation.
#[cfg(verus_only)]
pub fn verify_agent_wallet_lifecycle() {
    let cfg = validate_guardian_config(2, 3);
    assert(cfg.is_ok());

    let w0 = match validate_spend_window(500, 700, 3_600) {
        Ok(w) => w,
        Err(_) => {
            assert(false);
            return;
        },
    };
    // Verify `now == 0` enforces `window_cap` (no `window_start == 0` sentinel collision).
    let w1 = match plan_agent_spend(false, true, true, 10_000, true, w0, 500, 0) {
        Ok(w) => w,
        Err(_) => {
            assert(false);
            return;
        },
    };
    assert(w1.window_start == 0 && w1.window_spent == 500);
    let over_cap = plan_agent_spend(false, true, true, 10_000, true, w1, 201, 0);
    assert(over_cap == Err(PolicyError::ExceedsWindowCap));

    let w2 = match plan_agent_spend(false, true, true, 10_000, true, w1, 200, 1_000) {
        Ok(w) => w,
        Err(_) => {
            assert(false);
            return;
        },
    };
    assert(w2.window_start == 0 && w2.window_spent == 700);

    let w3 = match plan_agent_spend(false, true, true, 10_000, true, w2, 500, 3_600) {
        Ok(w) => w,
        Err(_) => {
            assert(false);
            return;
        },
    };
    assert(w3.window_start == 3_600 && w3.window_spent == 500);

    // Pause and expiry enforcement.
    let paused_res = plan_agent_spend(true, true, false, 0, true, w3, 100, 3_600);
    assert(paused_res == Err(PolicyError::WalletPaused));
    let expired_res = plan_agent_spend(false, true, true, 3_500, true, w3, 100, 3_600);
    assert(expired_res == Err(PolicyError::SessionExpired));

    // Escalation queue cap + rejection + quorum + guardian rotation epoch invalidation.
    let prop_ok = check_can_propose(false, true, 0, 500, 4_000, 9_000);
    assert(prop_ok.is_ok());
    let prop_full = check_can_propose(false, true, MAX_ESCALATIONS, 500, 4_000, 9_000);
    assert(prop_full == Err(PolicyError::TooManyEscalations));

    let reject_ok = check_can_reject(true, true);
    assert(reject_ok.is_ok());
    let prune_rejected = should_prune_proposal(false, 1, 1, 4_000, 9_000);
    assert(prune_rejected);

    let approve_ok = check_can_approve(false, true, true, 1, 1, 5_000, 9_000, false);
    assert(approve_ok.is_ok());
    let approve_dup = check_can_approve(false, true, true, 1, 1, 5_000, 9_000, true);
    assert(approve_dup == Err(PolicyError::AlreadyApproved));
    let exec_low = check_can_execute(false, true, true, 1, 1, 5_000, 9_000, 1, 2);
    assert(exec_low == Err(PolicyError::InsufficientApprovals));
    let exec_ok = check_can_execute(false, true, true, 1, 1, 5_000, 9_000, 2, 2);
    assert(exec_ok.is_ok());

    let next_epoch = match next_guardian_epoch(1) {
        Ok(e) => e,
        Err(_) => {
            assert(false);
            return;
        },
    };
    assert(next_epoch == 2);
    let exec_stale = check_can_execute(false, true, true, 1, next_epoch, 5_000, 9_000, 2, 2);
    assert(exec_stale == Err(PolicyError::StaleProposalEpoch));
    let prune_stale = should_prune_proposal(true, 1, next_epoch, 5_000, 9_000);
    assert(prune_stale);
    let closable_empty = can_close_wallet(0, 0);
    assert(closable_empty);
    let closable_nonempty = can_close_wallet(1, 0);
    assert(!closable_nonempty);
}

} // verus!
