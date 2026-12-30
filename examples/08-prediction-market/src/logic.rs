//! Pure `#![no_std]` Complete-Set FPMM, algebraic NegRisk, dispute bond, and
//! solvency math for `08-prediction-market`.
//!
//! These exact Rust functions both compile into the SBF `.so` binary and are
//! verified directly by Verus (`--no-cheating`), with no separate proof model.

use vstd::prelude::*;

verus! {

/// Fixed-point reserve accumulator scale (`10^6`) used while streaming the `O(N)` FPMM product.
pub const SCALE: u128 = 1_000_000;
/// Minimum allowed reserve per outcome to prevent division-by-zero and extreme precision loss.
pub const MIN_RESERVE: u64 = 1_000;
/// Maximum allowed reserve per outcome (`10^15`), guaranteeing `ending * r_j <= 10^36 < u128::MAX`.
pub const MAX_RESERVE: u64 = 1_000_000_000_000_000;
/// Maximum allowed complete sets per market (`10^15`), guaranteeing `128 * 10^15 < u64::MAX`.
pub const MAX_TOTAL_SETS: u64 = 1_000_000_000_000_000;
/// Maximum scaled reserve accumulator (`MAX_RESERVE * SCALE = 10^21`).
pub const MAX_RESERVE_SCALED: u128 = 1_000_000_000_000_000_000_000;
/// Maximum trading fee in basis points (`10%`).
pub const MAX_FEE_BPS: u16 = 1_000;
/// Basis points denominator (`100%`).
pub const BPS_DENOM: u128 = 10_000;
/// Minimum number of categorical outcomes in a seeded market.
pub const MIN_OUTCOMES: u8 = 2;
/// Maximum number of categorical outcomes in a market.
pub const MAX_OUTCOMES: u8 = 128;
/// Maximum optimistic challenge liveness window (`30` days).
pub const MAX_LIVENESS_SECS: u32 = 2_592_000;
/// Maximum UTF-8 byte length of a market question or evidence/dispute URI.
pub const MAX_TEXT_BYTES: usize = 256;
/// Maximum UTF-8 byte length of an individual outcome label.
pub const MAX_LABEL_BYTES: usize = 64;

/// Pure domain errors returned by `08-prediction-market` math and transition rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicError {
    InvalidOutcomeCount,
    InvalidFeeBps,
    InvalidLiveness,
    InvalidCloseTs,
    InvalidOutcome,
    ZeroAmount,
    MarketNotOpen,
    MarketNotSeeded,
    MarketAlreadySeeded,
    MarketNotClosed,
    InvalidResolutionState,
    LivenessNotElapsed,
    DisputeWindowClosed,
    SelfDispute,
    OutcomeMismatch,
    ReserveBelowMin,
    ReserveOverflow,
    SlippageExceeded,
    InsufficientShares,
    Unauthorized,
    Overflow,
}

/// Overflow-free exact ceiling division for `num >= 1` and `den >= 1`.
pub fn ceil_div_u128(num: u128, den: u128) -> (q: u128)
    requires
        num >= 1,
        den >= 1,
    ensures
        q >= 1,
        (q as int) * (den as int) >= (num as int),
        ((q as int) - 1) * (den as int) < (num as int),
{
    let q = (num - 1) / den + 1;
    proof {
        let a = (num - 1) as int;
        let d = den as int;
        let k = a / d;
        assert(a == k * d + (a % d)) by(nonlinear_arith)
            requires a >= 0, d >= 1, k == a / d;
        assert(0 <= a % d && a % d < d) by(nonlinear_arith)
            requires a >= 0, d >= 1;
        assert((k + 1) * d == k * d + d) by(nonlinear_arith);
        assert((k + 1) * d >= num as int);
        assert(k * d <= a && a < num as int);
    }
    q
}

/// Compute trading fee rounded up in favor of the protocol (`fee <= amount`).
pub fn calc_fee_up(amount: u64, fee_bps: u16) -> (fee: u64)
    requires
        fee_bps <= MAX_FEE_BPS,
    ensures
        fee <= amount,
        (fee_bps == 0 || amount == 0) ==> fee == 0,
        (fee_bps > 0 && amount > 0) ==> (fee as int) * (BPS_DENOM as int) >= (amount as int) * (fee_bps as int),
        (fee_bps > 0 && amount > 0) ==> ((fee as int) - 1) * (BPS_DENOM as int) < (amount as int) * (fee_bps as int),
{
    if fee_bps == 0 || amount == 0 {
        return 0;
    }
    proof {
        assert(1 <= (amount as int) * (fee_bps as int)
            && (amount as int) * (fee_bps as int) <= (u64::MAX as int) * (MAX_FEE_BPS as int))
            by(nonlinear_arith)
            requires amount >= 1, fee_bps >= 1, fee_bps <= MAX_FEE_BPS;
    }
    let num = (amount as u128) * (fee_bps as u128);
    let q = ceil_div_u128(num, BPS_DENOM);
    proof {
        assert(num <= (amount as u128) * BPS_DENOM) by(nonlinear_arith)
            requires fee_bps <= MAX_FEE_BPS, num == (amount as u128) * (fee_bps as u128);
        assert(((q as int) - 1) * (BPS_DENOM as int) < (amount as int) * (BPS_DENOM as int));
        assert((q as int) <= (amount as int)) by(nonlinear_arith)
            requires ((q as int) - 1) * (BPS_DENOM as int) < (amount as int) * (BPS_DENOM as int);
    }
    q as u64
}

/// Compute exact fee gross-up for `BuyNo` so `gross - fee == net_collateral` and
/// `fee * 10_000 >= gross * fee_bps`, handling `fee_bps == 0` cleanly.
pub fn calc_buy_no_fee(net_collateral: u64, fee_bps: u16) -> (res: Result<(u64, u64), LogicError>)
    requires
        fee_bps <= MAX_FEE_BPS,
        net_collateral <= MAX_RESERVE,
    ensures
        match res {
            Ok((fee, gross)) => {
                &&& gross == net_collateral + fee
                &&& (fee_bps == 0 || net_collateral == 0) ==> fee == 0
                &&& (fee as int) * (BPS_DENOM as int) >= (gross as int) * (fee_bps as int)
            },
            Err(_) => false,
        },
{
    if fee_bps == 0 || net_collateral == 0 {
        return Ok((0, net_collateral));
    }
    proof {
        assert(1 <= (net_collateral as int) * (fee_bps as int)
            && (net_collateral as int) * (fee_bps as int) <= (MAX_RESERVE as int) * (MAX_FEE_BPS as int))
            by(nonlinear_arith)
            requires net_collateral >= 1, net_collateral <= MAX_RESERVE,
                fee_bps >= 1, fee_bps <= MAX_FEE_BPS;
    }
    let num = (net_collateral as u128) * (fee_bps as u128);
    let den = BPS_DENOM - (fee_bps as u128);
    let fee_u128 = ceil_div_u128(num, den);
    proof {
        assert(den >= 9_000);
        assert(num <= (MAX_RESERVE as u128) * 1_000) by(nonlinear_arith)
            requires net_collateral <= MAX_RESERVE, fee_bps <= MAX_FEE_BPS,
                num == (net_collateral as u128) * (fee_bps as u128);
        assert(((fee_u128 as int) - 1) * (den as int) < (num as int));
        assert(fee_u128 <= MAX_RESERVE as u128) by(nonlinear_arith)
            requires ((fee_u128 as int) - 1) * (den as int) < (num as int),
                den >= 9_000, num <= (MAX_RESERVE as u128) * 1_000;
        let f = fee_u128 as int;
        let n = net_collateral as int;
        let b = fee_bps as int;
        assert(f * (10_000 - b) >= n * b);
        assert(f * 10_000 >= (n + f) * b) by(nonlinear_arith)
            requires f * (10_000 - b) >= n * b;
    }
    let fee = fee_u128 as u64;
    let gross = net_collateral + fee;
    Ok((fee, gross))
}

/// Validate market creation parameters (`bond_amount >= 1` prevents free proposal/dispute griefing).
#[allow(clippy::too_many_arguments)]
pub fn validate_market_params(
    fee_bps: u16,
    liveness_secs: u32,
    close_ts: i64,
    now: i64,
    bond_amount: u64,
    initial_liquidity: u64,
    outcome_count: u8,
) -> (res: Result<(), LogicError>)
    ensures
        res.is_ok() <==> (
            fee_bps <= MAX_FEE_BPS
                && liveness_secs >= 1
                && liveness_secs <= MAX_LIVENESS_SECS
                && close_ts > now
                && bond_amount >= 1
                && bond_amount <= MAX_TOTAL_SETS
                && outcome_count <= MAX_OUTCOMES
                && (initial_liquidity == 0
                    || (outcome_count >= MIN_OUTCOMES
                        && MIN_RESERVE <= initial_liquidity
                        && initial_liquidity <= MAX_RESERVE))
        ),
{
    if fee_bps > MAX_FEE_BPS {
        return Err(LogicError::InvalidFeeBps);
    }
    if liveness_secs == 0 || liveness_secs > MAX_LIVENESS_SECS {
        return Err(LogicError::InvalidLiveness);
    }
    if close_ts <= now {
        return Err(LogicError::InvalidCloseTs);
    }
    if bond_amount == 0 {
        return Err(LogicError::ZeroAmount);
    }
    if bond_amount > MAX_TOTAL_SETS {
        return Err(LogicError::Overflow);
    }
    if outcome_count > MAX_OUTCOMES {
        return Err(LogicError::InvalidOutcomeCount);
    }
    if initial_liquidity > 0 {
        if outcome_count < MIN_OUTCOMES {
            return Err(LogicError::InvalidOutcomeCount);
        }
        if initial_liquidity < MIN_RESERVE {
            return Err(LogicError::ReserveBelowMin);
        }
        if initial_liquidity > MAX_RESERVE {
            return Err(LogicError::ReserveOverflow);
        }
    }
    Ok(())
}

/// Validate an `AddOutcomes` batch (biconditional iff specification).
pub fn validate_add_outcomes(
    current_count: u8,
    add_count: u8,
    total_sets: u64,
    initial_liquidity: u64,
    close_ts: i64,
    now: i64,
) -> (res: Result<u8, LogicError>)
    ensures
        res.is_ok() <==> (
            total_sets == 0
                && close_ts > now
                && (add_count > 0 || initial_liquidity > 0)
                && (current_count as int) + (add_count as int) <= MAX_OUTCOMES as int
                && (initial_liquidity == 0
                    || ((current_count as int) + (add_count as int) >= MIN_OUTCOMES as int
                        && MIN_RESERVE <= initial_liquidity
                        && initial_liquidity <= MAX_RESERVE))
        ),
        match res {
            Ok(next_count) => next_count as int == (current_count as int) + (add_count as int),
            Err(_) => true,
        },
{
    if total_sets != 0 {
        return Err(LogicError::MarketAlreadySeeded);
    }
    if close_ts <= now {
        return Err(LogicError::InvalidCloseTs);
    }
    if add_count == 0 && initial_liquidity == 0 {
        return Err(LogicError::ZeroAmount);
    }
    let next = current_count
        .checked_add(add_count)
        .ok_or(LogicError::InvalidOutcomeCount)?;
    if next > MAX_OUTCOMES {
        return Err(LogicError::InvalidOutcomeCount);
    }
    if initial_liquidity > 0 {
        if next < MIN_OUTCOMES {
            return Err(LogicError::InvalidOutcomeCount);
        }
        if initial_liquidity < MIN_RESERVE {
            return Err(LogicError::ReserveBelowMin);
        }
        if initial_liquidity > MAX_RESERVE {
            return Err(LogicError::ReserveOverflow);
        }
    }
    Ok(next)
}

/// Single streaming Complete-Set FPMM step for `BuyYes` over an opposing reserve `r_j` (`j != i`).
pub fn fpmm_buy_step(
    ending: u128,
    r_j: u64,
    net_in: u64,
) -> (res: Result<(u128, u64), LogicError>)
    requires
        1 <= ending && ending <= MAX_RESERVE_SCALED,
        MIN_RESERVE <= r_j && r_j <= MAX_RESERVE,
        1 <= net_in && net_in <= MAX_RESERVE,
    ensures
        match res {
            Ok((ending_next, r_j_new)) => {
                &&& r_j_new == r_j + net_in
                &&& r_j_new <= MAX_RESERVE
                &&& 1 <= ending_next && ending_next <= ending
                &&& ending_next <= MAX_RESERVE_SCALED
                &&& (ending_next as int) * (r_j_new as int) >= (ending as int) * (r_j as int)
            },
            Err(LogicError::ReserveOverflow) => (r_j as int) + (net_in as int) > MAX_RESERVE as int,
            Err(_) => false,
        },
{
    let r_j_new = r_j.checked_add(net_in).ok_or(LogicError::ReserveOverflow)?;
    if r_j_new > MAX_RESERVE {
        return Err(LogicError::ReserveOverflow);
    }
    proof {
        assert(1 <= (ending as int) * (r_j as int)
            && (ending as int) * (r_j as int) <= (MAX_RESERVE_SCALED as int) * (MAX_RESERVE as int))
            by(nonlinear_arith)
            requires 1 <= ending, ending <= MAX_RESERVE_SCALED,
                MIN_RESERVE <= r_j, r_j <= MAX_RESERVE;
    }
    let num = ending * (r_j as u128);
    let den = r_j_new as u128;
    let ending_next = ceil_div_u128(num, den);
    proof {
        assert((num as int) < (ending as int) * (den as int)) by(nonlinear_arith)
            requires ending >= 1, (r_j as int) < (den as int), num == ending * (r_j as u128);
        assert(((ending_next as int) - 1) * (den as int) < (ending as int) * (den as int));
        assert(ending_next <= ending) by(nonlinear_arith)
            requires ((ending_next as int) - 1) * (den as int) < (ending as int) * (den as int),
                den >= 1;
    }
    Ok((ending_next, r_j_new))
}

/// Finalize `BuyYes`: unscales `ending` upward, verifies `MIN_RESERVE` and slippage,
/// and proves `shares_out >= net_in` and exact conservation.
pub fn plan_buy_yes_finish(
    r_i: u64,
    net_in: u64,
    ending: u128,
    min_shares_out: u64,
) -> (res: Result<(u64, u64), LogicError>)
    requires
        MIN_RESERVE <= r_i && r_i <= MAX_RESERVE,
        1 <= net_in && net_in <= MAX_RESERVE,
        1 <= ending && ending <= (r_i as u128) * SCALE,
    ensures
        match res {
            Ok((r_i_new, shares_out)) => {
                &&& MIN_RESERVE <= r_i_new && r_i_new <= r_i
                &&& (r_i_new as int) * (SCALE as int) >= (ending as int)
                &&& shares_out == net_in + (r_i - r_i_new)
                &&& shares_out >= net_in
                &&& shares_out >= min_shares_out
                &&& (r_i_new as int) - (r_i as int) + (shares_out as int) == (net_in as int)
            },
            Err(LogicError::ReserveBelowMin) => (ending as int) <= ((MIN_RESERVE as int) - 1) * (SCALE as int),
            Err(LogicError::SlippageExceeded) => {
                (ending as int) > ((MIN_RESERVE as int) - 1) * (SCALE as int)
                    && min_shares_out > net_in
            },
            Err(_) => false,
        },
{
    let r_i_new_u128 = ceil_div_u128(ending, SCALE);
    proof {
        assert(((r_i_new_u128 as int) - 1) * (SCALE as int) < (r_i as int) * (SCALE as int));
        assert(r_i_new_u128 <= r_i as u128) by(nonlinear_arith)
            requires ((r_i_new_u128 as int) - 1) * (SCALE as int) < (r_i as int) * (SCALE as int);
    }
    let r_i_new = r_i_new_u128 as u64;
    if r_i_new < MIN_RESERVE {
        proof {
            assert((r_i_new as int) * (SCALE as int) >= (ending as int));
            assert((ending as int) <= ((MIN_RESERVE as int) - 1) * (SCALE as int)) by(nonlinear_arith)
                requires r_i_new < MIN_RESERVE, (r_i_new as int) * (SCALE as int) >= (ending as int);
        }
        return Err(LogicError::ReserveBelowMin);
    }
    proof {
        assert(((r_i_new as int) - 1) * (SCALE as int) < (ending as int));
        assert((ending as int) > ((MIN_RESERVE as int) - 1) * (SCALE as int)) by(nonlinear_arith)
            requires r_i_new >= MIN_RESERVE, ((r_i_new as int) - 1) * (SCALE as int) < (ending as int);
    }
    let bonus = r_i - r_i_new;
    let shares_out = net_in + bonus;
    if shares_out < min_shares_out {
        return Err(LogicError::SlippageExceeded);
    }
    Ok((r_i_new, shares_out))
}

/// Shared streaming Complete-Set FPMM reserve-drain step for both `SellYes` and `BuyNo`.
pub fn fpmm_drain_step(
    ending: u128,
    r_j: u64,
    drain: u64,
) -> (res: Result<(u128, u64), LogicError>)
    requires
        1 <= ending && ending <= MAX_RESERVE_SCALED,
        MIN_RESERVE <= r_j && r_j <= MAX_RESERVE,
        drain >= 1,
    ensures
        match res {
            Ok((ending_next, r_j_new)) => {
                &&& MIN_RESERVE <= r_j_new && r_j_new == r_j - drain
                &&& r_j_new < r_j
                &&& ending < ending_next && ending_next <= MAX_RESERVE_SCALED
                &&& (ending_next as int) * (r_j_new as int) >= (ending as int) * (r_j as int)
            },
            Err(LogicError::ReserveBelowMin) => (r_j as int) < (drain as int) + (MIN_RESERVE as int),
            Err(LogicError::ReserveOverflow) => (r_j as int) >= (drain as int) + (MIN_RESERVE as int),
            Err(_) => false,
        },
{
    let min_needed = drain.checked_add(MIN_RESERVE);
    let r_j_new = match min_needed {
        Some(req) if r_j >= req => r_j - drain,
        _ => return Err(LogicError::ReserveBelowMin),
    };
    proof {
        assert(1 <= (ending as int) * (r_j as int)
            && (ending as int) * (r_j as int) <= (MAX_RESERVE_SCALED as int) * (MAX_RESERVE as int))
            by(nonlinear_arith)
            requires 1 <= ending, ending <= MAX_RESERVE_SCALED,
                MIN_RESERVE <= r_j, r_j <= MAX_RESERVE;
    }
    let num = ending * (r_j as u128);
    let den = r_j_new as u128;
    let ending_next = ceil_div_u128(num, den);
    proof {
        assert((num as int) > (ending as int) * (den as int)) by(nonlinear_arith)
            requires ending >= 1, (r_j as int) > (den as int), num == ending * (r_j as u128);
        assert((ending_next as int) * (den as int) >= (num as int));
        assert(ending_next > ending) by(nonlinear_arith)
            requires (ending_next as int) * (den as int) > (ending as int) * (den as int),
                den >= 1;
    }
    if ending_next > MAX_RESERVE_SCALED {
        return Err(LogicError::ReserveOverflow);
    }
    Ok((ending_next, r_j_new))
}

/// Unscale a drained FPMM reserve upward, proving `r_i < r_i_new <= MAX_RESERVE`
/// and `r_i_new * SCALE >= ending`. Shared by `plan_sell_yes_finish` and `plan_buy_no_finish`.
#[allow(unused_variables)]
pub fn unscale_drained_reserve(r_i: u64, ending: u128) -> (r_i_new: u64)
    requires
        MIN_RESERVE <= r_i && r_i <= MAX_RESERVE,
        (r_i as u128) * SCALE < ending && ending <= MAX_RESERVE_SCALED,
    ensures
        r_i < r_i_new && r_i_new <= MAX_RESERVE,
        (r_i_new as int) * (SCALE as int) >= (ending as int),
{
    let r_i_new_u128 = ceil_div_u128(ending, SCALE);
    proof {
        assert(((r_i_new_u128 as int) - 1) * (SCALE as int) < (MAX_RESERVE as int) * (SCALE as int));
        assert(r_i_new_u128 <= MAX_RESERVE as u128) by(nonlinear_arith)
            requires ((r_i_new_u128 as int) - 1) * (SCALE as int) < (MAX_RESERVE as int) * (SCALE as int);
        assert((r_i_new_u128 as int) * (SCALE as int) > (r_i as int) * (SCALE as int));
        assert(r_i_new_u128 > r_i as u128) by(nonlinear_arith)
            requires (r_i_new_u128 as int) * (SCALE as int) > (r_i as int) * (SCALE as int);
    }
    r_i_new_u128 as u64
}

/// Finalize `SellYes` after streaming `fpmm_drain_step` across all `j != i`.
pub fn plan_sell_yes_finish(
    r_i: u64,
    drain: u64,
    ending: u128,
    fee_bps: u16,
    max_shares_in: u64,
) -> (res: Result<(u64, u64, u64, u64), LogicError>)
    requires
        MIN_RESERVE <= r_i && r_i <= MAX_RESERVE,
        1 <= drain && drain <= MAX_RESERVE,
        (r_i as u128) * SCALE < ending && ending <= MAX_RESERVE_SCALED,
        fee_bps <= MAX_FEE_BPS,
    ensures
        match res {
            Ok((r_i_new, shares_in, fee, net_payout)) => {
                &&& r_i < r_i_new && r_i_new <= MAX_RESERVE
                &&& (r_i_new as int) * (SCALE as int) >= (ending as int)
                &&& shares_in == (r_i_new - r_i) + drain
                &&& shares_in <= max_shares_in
                &&& fee + net_payout == drain
                &&& net_payout > 0
                &&& (r_i_new as int) - (r_i as int) - (shares_in as int) == -(drain as int)
            },
            Err(LogicError::SlippageExceeded) => true,
            Err(LogicError::ZeroAmount) => true,
            Err(_) => false,
        },
{
    let r_i_new = unscale_drained_reserve(r_i, ending);
    let delta_i = r_i_new - r_i;
    let shares_in = delta_i + drain;
    if shares_in > max_shares_in {
        return Err(LogicError::SlippageExceeded);
    }
    let fee = calc_fee_up(drain, fee_bps);
    let net_payout = drain - fee;
    if net_payout == 0 {
        return Err(LogicError::ZeroAmount);
    }
    Ok((r_i_new, shares_in, fee, net_payout))
}

/// Finalize `BuyNo` after streaming `fpmm_drain_step` across all `j != i`.
pub fn plan_buy_no_finish(
    r_i: u64,
    drain: u64,
    ending: u128,
    fee_bps: u16,
    max_collateral_in: u64,
) -> (res: Result<(u64, u64, u64, u64, u64), LogicError>)
    requires
        MIN_RESERVE <= r_i && r_i <= MAX_RESERVE,
        1 <= drain && drain <= MAX_RESERVE,
        (r_i as u128) * SCALE < ending && ending <= MAX_RESERVE_SCALED,
        fee_bps <= MAX_FEE_BPS,
    ensures
        match res {
            Ok((r_i_new, net_collateral, fee, gross_collateral, no_shares_out)) => {
                &&& r_i < r_i_new && r_i_new <= MAX_RESERVE
                &&& (r_i_new as int) * (SCALE as int) >= (ending as int)
                &&& net_collateral == r_i_new - r_i
                &&& net_collateral > 0
                &&& gross_collateral == net_collateral + fee
                &&& gross_collateral <= max_collateral_in
                &&& no_shares_out == net_collateral + drain
                &&& (no_shares_out as int) - (drain as int) == (net_collateral as int)
                &&& (fee as int) * (BPS_DENOM as int) >= (gross_collateral as int) * (fee_bps as int)
            },
            Err(LogicError::SlippageExceeded) => true,
            Err(_) => false,
        },
{
    let r_i_new = unscale_drained_reserve(r_i, ending);
    let net_collateral = r_i_new - r_i;
    let (fee, gross_collateral) = calc_buy_no_fee(net_collateral, fee_bps)?;
    if gross_collateral > max_collateral_in {
        return Err(LogicError::SlippageExceeded);
    }
    let no_shares_out = net_collateral + drain;
    Ok((r_i_new, net_collateral, fee, gross_collateral, no_shares_out))
}

/// Compute non-negative effective outcome balance `base_shares + delta`.
pub fn checked_outcome_balance(base_shares: u64, delta: i64) -> (res: Result<u64, LogicError>)
    ensures
        match res {
            Ok(bal) => (bal as int) == (base_shares as int) + (delta as int),
            Err(LogicError::InsufficientShares) => (base_shares as int) + (delta as int) < 0,
            Err(LogicError::Overflow) => (base_shares as int) + (delta as int) > u64::MAX as int,
            Err(_) => false,
        },
{
    let sum = (base_shares as i128) + (delta as i128);
    if sum < 0 {
        return Err(LogicError::InsufficientShares);
    }
    if sum > (u64::MAX as i128) {
        return Err(LogicError::Overflow);
    }
    Ok(sum as u64)
}

/// Validate and compute total user shares across all `N` outcomes for `Invalid` redemption:
/// `N * base_shares + delta_sum`, proven to lie in `[0, N * MAX_TOTAL_SETS] <= u64::MAX`.
pub fn compute_invalid_user_shares(
    base_shares: u64,
    outcome_count: u8,
    delta_sum: i128,
) -> (res: Result<u64, LogicError>)
    requires
        MIN_OUTCOMES <= outcome_count && outcome_count <= MAX_OUTCOMES,
    ensures
        res.is_ok() <==> (
            base_shares <= MAX_TOTAL_SETS
                && 0 <= (base_shares as int) * (outcome_count as int) + (delta_sum as int)
                && (base_shares as int) * (outcome_count as int) + (delta_sum as int)
                    <= (MAX_TOTAL_SETS as int) * (outcome_count as int)
        ),
        match res {
            Ok(shares) => {
                &&& (shares as int) == (base_shares as int) * (outcome_count as int) + (delta_sum as int)
                &&& (shares as int) <= (MAX_TOTAL_SETS as int) * (MAX_OUTCOMES as int)
            },
            Err(LogicError::Overflow) => true,
            Err(_) => false,
        },
{
    if base_shares > MAX_TOTAL_SETS {
        return Err(LogicError::Overflow);
    }
    let n = outcome_count as i128;
    proof {
        assert(0 <= (base_shares as int) * (n as int)
            && (base_shares as int) * (n as int) <= (MAX_TOTAL_SETS as int) * (MAX_OUTCOMES as int))
            by(nonlinear_arith)
            requires base_shares <= MAX_TOTAL_SETS,
                MIN_OUTCOMES <= outcome_count && outcome_count <= MAX_OUTCOMES,
                n == outcome_count as i128;
        assert((MAX_TOTAL_SETS as int) * (n as int) <= (MAX_TOTAL_SETS as int) * (MAX_OUTCOMES as int))
            by(nonlinear_arith)
            requires MIN_OUTCOMES <= outcome_count && outcome_count <= MAX_OUTCOMES,
                n == outcome_count as i128;
    }
    let base_total = (base_shares as i128) * n;
    let max_total = (MAX_TOTAL_SETS as i128) * n;
    let total = base_total.checked_add(delta_sum).ok_or(LogicError::Overflow)?;
    if total < 0 || total > max_total {
        return Err(LogicError::Overflow);
    }
    Ok(total as u64)
}

/// Algebraic NegRisk complete-set release in `O(1)`: subtracts `released` from `base_shares`.
/// Total over any `(base_shares, min_delta <= 0)` via `checked_outcome_balance`.
pub fn plan_release_collateral(
    base_shares: u64,
    min_delta: i64,
    requested: u64,
) -> (res: Result<(u64, u64), LogicError>)
    requires
        min_delta <= 0,
    ensures
        match res {
            Ok((new_base, released)) => {
                &&& (base_shares as int) + (min_delta as int) >= 0
                &&& released > 0
                &&& (released as int) <= (base_shares as int) + (min_delta as int)
                &&& (requested == 0 ==> (released as int) == (base_shares as int) + (min_delta as int))
                &&& (requested > 0 ==> released == requested)
                &&& new_base == base_shares - released
                &&& (new_base as int) + (min_delta as int) >= 0
            },
            Err(LogicError::ZeroAmount) => {
                requested == 0 && (base_shares as int) + (min_delta as int) == 0
            },
            Err(LogicError::InsufficientShares) => {
                (base_shares as int) + (min_delta as int) < 0
                    || (requested > 0 && (requested as int) > (base_shares as int) + (min_delta as int))
            },
            Err(_) => false,
        },
{
    let max_releasable = checked_outcome_balance(base_shares, min_delta)?;
    let released = if requested == 0 {
        if max_releasable == 0 {
            return Err(LogicError::ZeroAmount);
        }
        max_releasable
    } else {
        if requested > max_releasable {
            return Err(LogicError::InsufficientShares);
        }
        requested
    };
    let new_base = base_shares - released;
    Ok((new_base, released))
}

/// Shift `(base_shares, delta)` by `shift` during canonical `deltas.len() < outcome_count`
/// normalization (biconditional iff specification proving exact balance preservation).
pub fn normalize_shift_pair(
    base_shares: u64,
    delta: i64,
    shift: i64,
) -> (res: Result<(u64, i64), LogicError>)
    ensures
        res.is_ok() <==> (
            0 <= (base_shares as int) + (shift as int)
                && (base_shares as int) + (shift as int) <= u64::MAX as int
                && i64::MIN as int <= (delta as int) - (shift as int)
                && (delta as int) - (shift as int) <= i64::MAX as int
        ),
        match res {
            Ok((new_base, new_delta)) => {
                &&& (new_base as int) == (base_shares as int) + (shift as int)
                &&& (new_delta as int) == (delta as int) - (shift as int)
                &&& (new_base as int) + (new_delta as int) == (base_shares as int) + (delta as int)
            },
            Err(LogicError::Overflow) => true,
            Err(_) => false,
        },
{
    let new_base_i = (base_shares as i128) + (shift as i128);
    if new_base_i < 0 || new_base_i > (u64::MAX as i128) {
        return Err(LogicError::Overflow);
    }
    let new_delta_i = (delta as i128) - (shift as i128);
    if new_delta_i < (i64::MIN as i128) || new_delta_i > (i64::MAX as i128) {
        return Err(LogicError::Overflow);
    }
    Ok((new_base_i as u64, new_delta_i as i64))
}

/// Validate `ProposeOutcome` preconditions.
pub fn check_can_propose(
    total_sets: u64,
    is_open: bool,
    now: i64,
    close_ts: i64,
    has_outcome: bool,
    outcome: u8,
    outcome_count: u8,
) -> (res: Result<(), LogicError>)
    ensures
        res.is_ok() <==> (
            total_sets > 0
                && is_open
                && now >= close_ts
                && (!has_outcome || outcome < outcome_count)
        ),
{
    if total_sets == 0 {
        return Err(LogicError::MarketNotSeeded);
    }
    if !is_open {
        return Err(LogicError::MarketNotOpen);
    }
    if now < close_ts {
        return Err(LogicError::MarketNotClosed);
    }
    if has_outcome && outcome >= outcome_count {
        return Err(LogicError::InvalidOutcome);
    }
    Ok(())
}

/// Validate `UpdateEvidence` liveness window: edits are permitted only while
/// `now < proposed_ts + liveness_secs`.
pub fn check_can_update_evidence(
    now: i64,
    proposed_ts: i64,
    liveness_secs: u32,
) -> (res: Result<(), LogicError>)
    ensures
        res.is_ok() <==> (now as int) < (proposed_ts as int) + (liveness_secs as int),
        match res {
            Ok(()) => true,
            Err(LogicError::DisputeWindowClosed) => true,
            Err(_) => false,
        },
{
    let deadline = (proposed_ts as i128) + (liveness_secs as i128);
    if (now as i128) >= deadline {
        return Err(LogicError::DisputeWindowClosed);
    }
    Ok(())
}

/// Validate `DisputeOutcome` preconditions (disallowing self-dispute and post-liveness disputes).
pub fn check_can_dispute(
    is_proposed: bool,
    is_same_party: bool,
    now: i64,
    proposed_ts: i64,
    liveness_secs: u32,
) -> (res: Result<(), LogicError>)
    ensures
        res.is_ok() <==> (
            is_proposed
                && !is_same_party
                && (now as int) < (proposed_ts as int) + (liveness_secs as int)
        ),
{
    if !is_proposed {
        return Err(LogicError::InvalidResolutionState);
    }
    if is_same_party {
        return Err(LogicError::SelfDispute);
    }
    check_can_update_evidence(now, proposed_ts, liveness_secs)
}

/// Validate permissionless optimistic finalization after the liveness window elapses.
#[allow(clippy::too_many_arguments)]
pub fn plan_optimistic_finalize(
    now: i64,
    proposed_ts: i64,
    liveness_secs: u32,
    proposed_has: bool,
    proposed_outcome: u8,
    arg_has: bool,
    arg_outcome: u8,
    bond_amount: u64,
) -> (res: Result<u64, LogicError>)
    ensures
        match res {
            Ok(payout) => {
                &&& (now as int) >= (proposed_ts as int) + (liveness_secs as int)
                &&& proposed_has == arg_has
                &&& (!proposed_has || proposed_outcome == arg_outcome)
                &&& payout == bond_amount
            },
            Err(LogicError::LivenessNotElapsed) => {
                (now as int) < (proposed_ts as int) + (liveness_secs as int)
            },
            Err(LogicError::OutcomeMismatch) => {
                (now as int) >= (proposed_ts as int) + (liveness_secs as int)
                    && (proposed_has != arg_has || (proposed_has && proposed_outcome != arg_outcome))
            },
            Err(_) => false,
        },
{
    let deadline = (proposed_ts as i128) + (liveness_secs as i128);
    if (now as i128) < deadline {
        return Err(LogicError::LivenessNotElapsed);
    }
    if proposed_has != arg_has || (proposed_has && proposed_outcome != arg_outcome) {
        return Err(LogicError::OutcomeMismatch);
    }
    Ok(bond_amount)
}

/// Universal arbiter dispute resolution rule:
/// `winner_party = if resolved == proposed { proposer } else { disputer }`,
/// awarding the full `2 * bond_amount` escrow.
pub fn plan_arbiter_resolve(
    is_arbiter: bool,
    proposed_has: bool,
    proposed_outcome: u8,
    resolved_has: bool,
    resolved_outcome: u8,
    outcome_count: u8,
    bond_amount: u64,
) -> (res: Result<(bool, u64), LogicError>)
    requires
        bond_amount <= MAX_TOTAL_SETS,
    ensures
        match res {
            Ok((proposer_wins, total_bond)) => {
                &&& is_arbiter
                &&& (!resolved_has || resolved_outcome < outcome_count)
                &&& proposer_wins <==> (
                    proposed_has == resolved_has
                        && (!proposed_has || proposed_outcome == resolved_outcome)
                )
                &&& total_bond == 2 * bond_amount
            },
            Err(LogicError::Unauthorized) => !is_arbiter,
            Err(LogicError::InvalidOutcome) => is_arbiter && resolved_has && resolved_outcome >= outcome_count,
            Err(_) => false,
        },
{
    if !is_arbiter {
        return Err(LogicError::Unauthorized);
    }
    if resolved_has && resolved_outcome >= outcome_count {
        return Err(LogicError::InvalidOutcome);
    }
    let proposer_wins = proposed_has == resolved_has
        && (!proposed_has || proposed_outcome == resolved_outcome);
    let total_bond = bond_amount * 2;
    Ok((proposer_wins, total_bond))
}

/// Snapshot LP and user claims for `Resolved { winner }`: `lp_claimable + outstanding_claims == total_sets`.
pub fn plan_resolved_snapshot(
    total_sets: u64,
    winner_reserve: u64,
) -> (res: Result<(u64, u64), LogicError>)
    ensures
        match res {
            Ok((lp_claimable, outstanding_claims)) => {
                &&& winner_reserve <= total_sets
                &&& lp_claimable == winner_reserve
                &&& lp_claimable + outstanding_claims == total_sets
            },
            Err(LogicError::Overflow) => winner_reserve > total_sets,
            Err(_) => false,
        },
{
    let outstanding_claims = total_sets
        .checked_sub(winner_reserve)
        .ok_or(LogicError::Overflow)?;
    Ok((winner_reserve, outstanding_claims))
}

/// Snapshot LP collateral and remaining user share units for `Invalid` `1 / N` settlement.
pub fn plan_invalid_snapshot(
    total_sets: u64,
    outcome_count: u8,
    sum_reserves: u64,
) -> (res: Result<(u64, u64), LogicError>)
    requires
        total_sets <= MAX_TOTAL_SETS,
        MIN_OUTCOMES <= outcome_count && outcome_count <= MAX_OUTCOMES,
    ensures
        match res {
            Ok((lp_claimable, outstanding_user_shares)) => {
                let n = outcome_count as int;
                &&& (sum_reserves as int) <= n * (total_sets as int)
                &&& (lp_claimable as int) == (sum_reserves as int) / n
                &&& (outstanding_user_shares as int) == n * (total_sets as int) - (sum_reserves as int)
                &&& (lp_claimable as int) + (outstanding_user_shares as int) / n <= (total_sets as int)
            },
            Err(LogicError::Overflow) => (sum_reserves as int) > (outcome_count as int) * (total_sets as int),
            Err(_) => false,
        },
{
    let n = outcome_count as u64;
    proof {
        assert((total_sets as int) * (n as int) <= (MAX_TOTAL_SETS as int) * (MAX_OUTCOMES as int))
            by(nonlinear_arith)
            requires total_sets <= MAX_TOTAL_SETS, n <= MAX_OUTCOMES;
    }
    let total_all_shares = total_sets * n;
    let outstanding_user_shares = total_all_shares
        .checked_sub(sum_reserves)
        .ok_or(LogicError::Overflow)?;
    let lp_claimable = sum_reserves / n;
    proof {
        let ni = n as int;
        let a = sum_reserves as int;
        let b = outstanding_user_shares as int;
        assert(a + b == ni * (total_sets as int));
        assert((a / ni) * ni <= a) by(nonlinear_arith)
            requires a >= 0, ni >= 2;
        assert((b / ni) * ni <= b) by(nonlinear_arith)
            requires b >= 0, ni >= 2;
        assert(((a / ni) + (b / ni)) * ni <= ni * (total_sets as int)) by(nonlinear_arith)
            requires (a / ni) * ni <= a, (b / ni) * ni <= b, a + b == ni * (total_sets as int);
        assert((a / ni) + (b / ni) <= total_sets as int) by(nonlinear_arith)
            requires ((a / ni) + (b / ni)) * ni <= ni * (total_sets as int), ni >= 2;
    }
    Ok((lp_claimable, outstanding_user_shares))
}

/// Compute user collateral payout and updated `outstanding_claims` on `Invalid` redemption.
pub fn plan_invalid_redeem(
    user_total_shares: u64,
    outcome_count: u8,
    outstanding_claims: u64,
) -> (res: Result<(u64, u64), LogicError>)
    requires
        MIN_OUTCOMES <= outcome_count && outcome_count <= MAX_OUTCOMES,
    ensures
        match res {
            Ok((payout, next_outstanding)) => {
                &&& user_total_shares <= outstanding_claims
                &&& next_outstanding == outstanding_claims - user_total_shares
                &&& (payout as int) == (user_total_shares as int) / (outcome_count as int)
                &&& (payout as int) + (next_outstanding as int) / (outcome_count as int)
                    <= (outstanding_claims as int) / (outcome_count as int)
            },
            Err(LogicError::Overflow) => user_total_shares > outstanding_claims,
            Err(_) => false,
        },
{
    let next_outstanding = outstanding_claims
        .checked_sub(user_total_shares)
        .ok_or(LogicError::Overflow)?;
    let n = outcome_count as u64;
    let payout = user_total_shares / n;
    proof {
        let ni = n as int;
        let a = user_total_shares as int;
        let b = next_outstanding as int;
        let s = outstanding_claims as int;
        assert(a + b == s);
        assert((a / ni) * ni <= a) by(nonlinear_arith)
            requires a >= 0, ni >= 2;
        assert((b / ni) * ni <= b) by(nonlinear_arith)
            requires b >= 0, ni >= 2;
        assert(((a / ni) + (b / ni)) * ni <= s) by(nonlinear_arith)
            requires (a / ni) * ni <= a, (b / ni) * ni <= b, a + b == s;
        assert((a / ni) + (b / ni) <= s / ni) by(nonlinear_arith)
            requires ((a / ni) + (b / ni)) * ni <= s, ni >= 2;
    }
    Ok((payout, next_outstanding))
}

/// Market can close either when unseeded (`Open && total_sets == 0`) or after settlement
/// once LP has withdrawn and `outstanding_claims < min_claimable_units` (`1` for `Resolved`,
/// `outcome_count` for `Invalid`, where any remaining `u <= outstanding_claims < N` pays `u / N == 0`).
pub fn can_close_market(
    total_sets: u64,
    is_open: bool,
    is_settled: bool,
    lp_withdrawn: bool,
    outstanding_claims: u64,
    min_claimable_units: u64,
) -> (ok: bool)
    requires
        min_claimable_units >= 1,
    ensures
        ok <==> (
            (is_open && total_sets == 0)
                || (is_settled && lp_withdrawn && outstanding_claims < min_claimable_units)
        ),
        (ok && is_settled && !(is_open && total_sets == 0)) ==> (
            forall|u: int| 0 <= u && u <= outstanding_claims as int
                ==> #[trigger] (u / (min_claimable_units as int)) == 0
        ),
{
    let ok = (is_open && total_sets == 0)
        || (is_settled && lp_withdrawn && outstanding_claims < min_claimable_units);
    proof {
        if ok && is_settled && !(is_open && total_sets == 0) {
            assert forall|u: int| 0 <= u && u <= outstanding_claims as int
                implies #[trigger] (u / (min_claimable_units as int)) == 0 by {
                assert(0 <= u && u < min_claimable_units as int);
                assert(u / (min_claimable_units as int) == 0) by(nonlinear_arith)
                    requires 0 <= u, u < min_claimable_units as int, min_claimable_units >= 1;
            };
        }
    }
    ok
}

/// Inductive FPMM product monotonicity lemma:
/// if each streaming step preserves `ending_next * r_j_new >= ending * r_j` over positive
/// reserves and the final unscale satisfies `r_i_new * SCALE >= ending_final`, then
/// `r_i_new * prod_new >= r_i * prod_old` (the AMM invariant K never decreases).
#[cfg(verus_only)]
pub proof fn lemma_fpmm_product_monotonic(
    r_i: int,
    r_i_new: int,
    ending_prev: int,
    ending_next: int,
    r_j: int,
    r_j_new: int,
    prod_old_prefix: int,
    prod_new_prefix: int,
)
    requires
        r_i >= 1,
        r_i_new >= 1,
        ending_prev >= 1,
        ending_next >= 1,
        r_j >= 1,
        r_j_new >= 1,
        prod_old_prefix >= 1,
        prod_new_prefix >= 1,
        ending_prev * prod_new_prefix >= (r_i * (SCALE as int)) * prod_old_prefix,
        ending_next * r_j_new >= ending_prev * r_j,
        r_i_new * (SCALE as int) >= ending_next,
    ensures
        ending_next * (prod_new_prefix * r_j_new)
            >= (r_i * (SCALE as int)) * (prod_old_prefix * r_j),
        r_i_new * (prod_new_prefix * r_j_new) >= r_i * (prod_old_prefix * r_j),
{
    assert(ending_next * (prod_new_prefix * r_j_new) == (ending_next * r_j_new) * prod_new_prefix)
        by(nonlinear_arith);
    assert((ending_next * r_j_new) * prod_new_prefix >= (ending_prev * r_j) * prod_new_prefix)
        by(nonlinear_arith)
        requires ending_next * r_j_new >= ending_prev * r_j, prod_new_prefix >= 1;
    assert((ending_prev * r_j) * prod_new_prefix == (ending_prev * prod_new_prefix) * r_j)
        by(nonlinear_arith);
    assert((ending_prev * prod_new_prefix) * r_j >= ((r_i * (SCALE as int)) * prod_old_prefix) * r_j)
        by(nonlinear_arith)
        requires ending_prev * prod_new_prefix >= (r_i * (SCALE as int)) * prod_old_prefix, r_j >= 1;
    assert(ending_next * (prod_new_prefix * r_j_new)
        >= (r_i * (SCALE as int)) * (prod_old_prefix * r_j))
        by(nonlinear_arith)
        requires ending_next * (prod_new_prefix * r_j_new) >= ((r_i * (SCALE as int)) * prod_old_prefix) * r_j;
    assert((r_i_new * (SCALE as int)) * (prod_new_prefix * r_j_new)
        >= ending_next * (prod_new_prefix * r_j_new))
        by(nonlinear_arith)
        requires r_i_new * (SCALE as int) >= ending_next, prod_new_prefix >= 1, r_j_new >= 1;
    assert(r_i_new * (prod_new_prefix * r_j_new) >= r_i * (prod_old_prefix * r_j))
        by(nonlinear_arith)
        requires (r_i_new * (SCALE as int)) * (prod_new_prefix * r_j_new)
            >= (r_i * (SCALE as int)) * (prod_old_prefix * r_j),
            (SCALE as int) >= 1;
}

/// Canonical sparse NegRisk bound theorem:
/// if every outcome balance `b_k = base_shares + d_k` lies in `[0, MAX_TOTAL_SETS]` and
/// `deltas.len() < outcome_count` (so at least one outcome `j` has `d_j == 0`),
/// then `0 <= base_shares <= MAX_TOTAL_SETS` and every `d_k` lies in `[-MAX_TOTAL_SETS, +MAX_TOTAL_SETS]`.
#[cfg(verus_only)]
pub proof fn lemma_canonical_sparse_bounds(
    base_shares: int,
    d_missing: int,
    d_k: int,
)
    requires
        d_missing == 0,
        0 <= base_shares + d_missing && base_shares + d_missing <= MAX_TOTAL_SETS as int,
        0 <= base_shares + d_k && base_shares + d_k <= MAX_TOTAL_SETS as int,
    ensures
        0 <= base_shares && base_shares <= MAX_TOTAL_SETS as int,
        -(MAX_TOTAL_SETS as int) <= d_k && d_k <= MAX_TOTAL_SETS as int,
{
}

/// End-to-end Verus verification exercising the actual compiled SBF transitions.
#[cfg(verus_only)]
pub fn verify_prediction_market_lifecycle() {
    let p_zero_bond = validate_market_params(100, 3_600, 10_000, 1_000, 0, 100_000, 3);
    assert(p_zero_bond.is_err());
    let p_ok = validate_market_params(100, 3_600, 10_000, 1_000, 50_000, 100_000, 3);
    assert(p_ok.is_ok());

    let fee_by = calc_fee_up(10_102, 100);
    assert(fee_by == 102);
    let e0: u128 = 100_000u128 * SCALE;
    let (e1, r1_new) = match fpmm_buy_step(e0, 100_000, 10_000) {
        Ok(v) => v,
        Err(_) => { assert(false); return; },
    };
    let (e2, r2_new) = match fpmm_buy_step(e1, 100_000, 10_000) {
        Ok(v) => v,
        Err(_) => { assert(false); return; },
    };
    assert(r1_new == 110_000 && r2_new == 110_000);
    proof {
        assert((e1 as int) * 110_000 >= (e0 as int) * 100_000);
        assert((e2 as int) * 110_000 >= (e1 as int) * 100_000);
        assert((e2 as int) > ((MIN_RESERVE as int) - 1) * (SCALE as int)) by(nonlinear_arith)
            requires (e1 as int) * 110_000 >= (e0 as int) * 100_000,
                (e2 as int) * 110_000 >= (e1 as int) * 100_000,
                e0 == 100_000u128 * SCALE;
    }
    let (r0_new, shares_out) = match plan_buy_yes_finish(100_000, 10_000, e2, 10_000) {
        Ok(v) => v,
        Err(_) => { assert(false); return; },
    };
    assert(shares_out >= 10_000 && r0_new >= MIN_RESERVE);

    let bn_zero = calc_buy_no_fee(50_000, 0);
    assert(bn_zero == Ok((0u64, 50_000u64)));
    let d0: u128 = 100_000u128 * SCALE;
    let (d1, _) = match fpmm_drain_step(d0, 100_000, 1_000) {
        Ok(v) => v,
        Err(_) => { return; },
    };
    let (d2, _) = match fpmm_drain_step(d1, 100_000, 1_000) {
        Ok(v) => v,
        Err(_) => { return; },
    };
    let _sell_res = plan_sell_yes_finish(100_000, 1_000, d2, 100, 100_000);
    let _buy_no_res = plan_buy_no_finish(100_000, 1_000, d2, 100, 100_000);

    let add_expired = validate_add_outcomes(2, 1, 0, 0, 1_000, 1_000);
    assert(add_expired.is_err());

    let rel = plan_release_collateral(200, -100, 0);
    assert(rel == Ok((100u64, 100u64)));
    let rel_neg = plan_release_collateral(50, -100, 0);
    assert(rel_neg.is_err());

    let ev_ok = check_can_update_evidence(10_599, 10_000, 600);
    assert(ev_ok.is_ok());
    let ev_late = check_can_update_evidence(10_600, 10_000, 600);
    assert(ev_late.is_err());

    let arb = plan_arbiter_resolve(true, true, 0, true, 1, 3, 50_000);
    assert(arb == Ok((false, 100_000u64)));

    let u_shares = compute_invalid_user_shares(30_000, 3, 0);
    assert(u_shares == Ok(90_000u64));
    let inv = plan_invalid_snapshot(100_000, 3, 210_000);
    assert(inv == Ok((70_000u64, 90_000u64)));
    let red = plan_invalid_redeem(90_000, 3, 90_000);
    assert(red == Ok((30_000u64, 0u64)));
    let closable_resolved = can_close_market(100_000, false, true, true, 0, 1);
    assert(closable_resolved);
    let closable_invalid_dust = can_close_market(100_000, false, true, true, 2, 3);
    assert(closable_invalid_dust);
    let not_closable_invalid = can_close_market(100_000, false, true, true, 3, 3);
    assert(!not_closable_invalid);
}

} // verus!
