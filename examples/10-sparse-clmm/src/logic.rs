//! Pure `#![no_std]` fixed-point pricing, zero-`U256` share accounting, and
//! constant-sum bin swap logic for `10-sparse-clmm`.
//!
//! These exact Rust functions both compile into the SBF `.so` binary and are
//! verified directly by Verus (`--no-cheating`), with no separate proof model.

#![allow(
    clippy::manual_range_contains,
    clippy::manual_div_ceil,
    clippy::assign_op_pattern,
    clippy::question_mark,
    clippy::too_many_arguments
)]

use crate::state::{BinId, BinState, Pool};
use vstd::prelude::*;

verus! {

/// Fixed-point unit `1.0` in Q64.64 (`2^64`).
pub const ONE_Q64: u128 = 0x1_0000_0000_0000_0000;
/// Minimum allowed bin price (`2^-32` in Q64.64).
pub const MIN_PRICE_Q64: u128 = 0x1_0000_0000;
/// Maximum allowed bin price (`2^+32` in Q64.64).
pub const MAX_PRICE_Q64: u128 = 0x1_0000_0000_0000_0000_0000_0000;
/// Exclusive upper bound on `initial_bin_shares` (`2^97`).
pub const MAX_INITIAL_SHARES: u128 = 0x2_0000_0000_0000_0000_0000_0000;
/// Basis-point denominator (`100%`).
pub const BPS_DENOM: u128 = 10_000;
/// Maximum bin step (`500 bps` = 5% per bin).
pub const MAX_BIN_STEP_BPS: u16 = 500;
/// Maximum swap fee (`1_000 bps` = 10%).
pub const MAX_FEE_BPS: u16 = 1_000;
/// Maximum protocol share of swap fees (`5_000 bps` = 50%).
pub const MAX_PROTOCOL_SHARE_BPS: u16 = 5_000;
/// Maximum absolute bin ID (`|bin_id| <= 221_818`, spanning `[2^-32, 2^32]` at `step = 1`).
pub const MAX_BIN_ID: i32 = 221_818;
/// Maximum bins in one `AddLiquidity` batch.
pub const MAX_ADD_BINS: usize = 16;
/// Maximum bins in one `RemoveLiquidity` batch.
pub const MAX_REMOVE_BINS: usize = 16;
/// Maximum bins traversed in one `Swap` instruction.
pub const MAX_SWAP_BINS: usize = 32;

const MASK_64: u128 = 0xFFFF_FFFF_FFFF_FFFF;

/// Errors returned by the pure CLMM math and state transition rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicError {
    InvalidParams,
    InvalidBinId,
    PriceOutOfBounds,
    ZeroAmount,
    WrongSideDeposit,
    InsufficientLiquidity,
    InsufficientShares,
    Overflow,
}

/// Result of planning a liquidity addition into a single bin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddPlan {
    pub next_bin: BinState,
    pub used_x: u64,
    pub used_y: u64,
    pub minted_shares: u128,
}

/// Result of planning a liquidity removal from a single bin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemovePlan {
    pub next_bin: BinState,
    pub out_x: u64,
    pub out_y: u64,
}

/// Result of executing one constant-sum swap step in a single bin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapStep {
    pub next_bin: BinState,
    pub used_in: u64,
    pub amount_out: u64,
    pub lp_fee: u64,
    pub protocol_fee: u64,
    pub exhausted: bool,
}

/// Bin invariant: shares are zero if and only if both reserves are zero.
pub open spec fn bin_inv(b: BinState) -> bool {
    (b.total_shares == 0) <==> (b.reserve_x == 0 && b.reserve_y == 0)
}

/// Non-empty bin predicate.
pub open spec fn bin_non_empty(b: BinState) -> bool {
    b.total_shares > 0 && (b.reserve_x > 0 || b.reserve_y > 0)
}

/// Price bounds predicate.
pub open spec fn valid_price(p: u128) -> bool {
    MIN_PRICE_Q64 <= p && p <= MAX_PRICE_Q64
}

/// Constant-sum bin value scaled by `2^64`: `price_q64 * reserve_x + 2^64 * reserve_y`.
pub open spec fn bin_value_q64(b: BinState, price_q64: u128) -> int {
    (price_q64 as int) * (b.reserve_x as int) + (ONE_Q64 as int) * (b.reserve_y as int)
}

/// 192-bit integer represented by `(hi: u64, lo: u128)`.
pub open spec fn val_192(hi: u64, lo: u128) -> int {
    (hi as int) * 0x1_0000_0000_0000_0000_0000_0000_0000_0000int + (lo as int)
}

/// Exact `ceil(num / den)` over mathematical integers (`num >= 0, den > 0`).
pub open spec fn ceil_div_int(num: int, den: int) -> int {
    (num + den - 1) / den
}

proof fn lemma_u64_mul_fits_u128(x: u128, y: u128)
    requires
        x <= u64::MAX as u128,
        y <= u64::MAX as u128,
    ensures
        (x as int) * (y as int) <= u128::MAX as int,
{
    assert((x as int) * (y as int) <= u128::MAX as int) by (nonlinear_arith)
        requires
            x <= u64::MAX as u128,
            y <= u64::MAX as u128;
}

/// Exact `floor((a * b) / 2^64)` for two Q64.64 numbers without `U256`.
///
/// Guards `p_hh > u64::MAX` explicitly rather than relying on `checked_shl(64)`.
pub fn mul_q64_floor(a: u128, b: u128) -> (res: Result<u128, LogicError>)
    ensures
        match res {
            Ok(v) => v as int == ((a as int) * (b as int)) / (ONE_Q64 as int),
            Err(LogicError::Overflow) => {
                ((a as int) * (b as int)) / (ONE_Q64 as int) > u128::MAX as int
            },
            Err(_) => false,
        },
{
    let a_hi: u128 = a >> 64;
    let a_lo: u128 = a & MASK_64;
    let b_hi: u128 = b >> 64;
    let b_lo: u128 = b & MASK_64;

    proof {
        assert(a_hi <= u64::MAX as u128 && a_lo <= u64::MAX as u128
            && b_hi <= u64::MAX as u128 && b_lo <= u64::MAX as u128) by (bit_vector)
            requires
                a_hi == a >> 64,
                a_lo == a & MASK_64,
                b_hi == b >> 64,
                b_lo == b & MASK_64;
        assert(a as int == (a_hi as int) * (ONE_Q64 as int) + (a_lo as int)) by (bit_vector)
            requires
                a_hi == a >> 64,
                a_lo == a & MASK_64;
        assert(b as int == (b_hi as int) * (ONE_Q64 as int) + (b_lo as int)) by (bit_vector)
            requires
                b_hi == b >> 64,
                b_lo == b & MASK_64;
        lemma_u64_mul_fits_u128(a_hi, b_hi);
        lemma_u64_mul_fits_u128(a_hi, b_lo);
        lemma_u64_mul_fits_u128(a_lo, b_hi);
        lemma_u64_mul_fits_u128(a_lo, b_lo);
    }

    let p_hh: u128 = a_hi * b_hi;
    let p_hl: u128 = a_hi * b_lo;
    let p_lh: u128 = a_lo * b_hi;
    let p_ll: u128 = a_lo * b_lo;
    let p_ll_hi: u128 = p_ll >> 64;

    proof {
        assert(p_ll_hi as int == (p_ll as int) / (ONE_Q64 as int)) by (bit_vector)
            requires p_ll_hi == p_ll >> 64;
        assert(((a as int) * (b as int)) / (ONE_Q64 as int)
            == (p_hh as int) * (ONE_Q64 as int) + (p_hl as int) + (p_lh as int) + (p_ll_hi as int))
            by (nonlinear_arith)
            requires
                a as int == (a_hi as int) * (ONE_Q64 as int) + (a_lo as int),
                b as int == (b_hi as int) * (ONE_Q64 as int) + (b_lo as int),
                p_hh as int == (a_hi as int) * (b_hi as int),
                p_hl as int == (a_hi as int) * (b_lo as int),
                p_lh as int == (a_lo as int) * (b_hi as int),
                p_ll as int == (a_lo as int) * (b_lo as int),
                p_ll_hi as int == (p_ll as int) / (ONE_Q64 as int),
                ONE_Q64 as int == 0x1_0000_0000_0000_0000int;
    }

    if p_hh > u64::MAX as u128 {
        return Err(LogicError::Overflow);
    }
    let high: u128 = p_hh << 64;
    proof {
        assert(high as int == (p_hh as int) * (ONE_Q64 as int)) by (bit_vector)
            requires
                p_hh <= u64::MAX as u128,
                high == p_hh << 64;
    }

    let s1 = match high.checked_add(p_hl) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    let s2 = match s1.checked_add(p_lh) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    match s2.checked_add(p_ll_hi) {
        Some(v) => Ok(v),
        None => Err(LogicError::Overflow),
    }
}

/// Exact `floor((amount * price_q64) / 2^64)` returning `u128`.
pub fn mul_u64_q64_to_u128_floor(amount: u64, price_q64: u128) -> (res: Result<u128, LogicError>)
    ensures
        match res {
            Ok(v) => v as int == ((amount as int) * (price_q64 as int)) / (ONE_Q64 as int),
            Err(LogicError::Overflow) => {
                ((amount as int) * (price_q64 as int)) / (ONE_Q64 as int) > u128::MAX as int
            },
            Err(_) => false,
        },
{
    let a: u128 = amount as u128;
    let p_hi: u128 = price_q64 >> 64;
    let p_lo: u128 = price_q64 & MASK_64;

    proof {
        assert(p_hi <= u64::MAX as u128 && p_lo <= u64::MAX as u128) by (bit_vector)
            requires
                p_hi == price_q64 >> 64,
                p_lo == price_q64 & MASK_64;
        assert(price_q64 as int == (p_hi as int) * (ONE_Q64 as int) + (p_lo as int)) by (bit_vector)
            requires
                p_hi == price_q64 >> 64,
                p_lo == price_q64 & MASK_64;
        lemma_u64_mul_fits_u128(a, p_hi);
        lemma_u64_mul_fits_u128(a, p_lo);
    }

    let hi_term: u128 = a * p_hi;
    let lo_prod: u128 = a * p_lo;
    let lo_carry: u128 = lo_prod >> 64;

    proof {
        assert(lo_carry as int == (lo_prod as int) / (ONE_Q64 as int)) by (bit_vector)
            requires lo_carry == lo_prod >> 64;
        assert(((amount as int) * (price_q64 as int)) / (ONE_Q64 as int)
            == (hi_term as int) + (lo_carry as int)) by (nonlinear_arith)
            requires
                a as int == amount as int,
                price_q64 as int == (p_hi as int) * (ONE_Q64 as int) + (p_lo as int),
                hi_term as int == (a as int) * (p_hi as int),
                lo_prod as int == (a as int) * (p_lo as int),
                lo_carry as int == (lo_prod as int) / (ONE_Q64 as int),
                ONE_Q64 as int == 0x1_0000_0000_0000_0000int;
    }

    match hi_term.checked_add(lo_carry) {
        Some(v) => Ok(v),
        None => Err(LogicError::Overflow),
    }
}

/// Exact `ceil((amount * price_q64) / 2^64)` returning `u64`.
pub fn mul_u64_q64_ceil(amount: u64, price_q64: u128) -> (res: Result<u64, LogicError>)
    ensures
        match res {
            Ok(v) => v as int == ceil_div_int((amount as int) * (price_q64 as int), ONE_Q64 as int),
            Err(LogicError::Overflow) => {
                ceil_div_int((amount as int) * (price_q64 as int), ONE_Q64 as int) > u64::MAX as int
            },
            Err(_) => false,
        },
{
    let a: u128 = amount as u128;
    let p_hi: u128 = price_q64 >> 64;
    let p_lo: u128 = price_q64 & MASK_64;

    proof {
        assert(p_hi <= u64::MAX as u128 && p_lo <= u64::MAX as u128) by (bit_vector)
            requires
                p_hi == price_q64 >> 64,
                p_lo == price_q64 & MASK_64;
        assert(price_q64 as int == (p_hi as int) * (ONE_Q64 as int) + (p_lo as int)) by (bit_vector)
            requires
                p_hi == price_q64 >> 64,
                p_lo == price_q64 & MASK_64;
        lemma_u64_mul_fits_u128(a, p_hi);
        lemma_u64_mul_fits_u128(a, p_lo);
    }

    let hi_term: u128 = a * p_hi;
    let lo_prod: u128 = a * p_lo;
    let lo_carry: u128 = lo_prod >> 64;
    let lo_rem: u128 = lo_prod & MASK_64;
    let round: u128 = if lo_rem != 0 { 1 } else { 0 };

    proof {
        assert(lo_carry as int == (lo_prod as int) / (ONE_Q64 as int)) by (bit_vector)
            requires lo_carry == lo_prod >> 64;
        assert(lo_rem as int == (lo_prod as int) % (ONE_Q64 as int)) by (bit_vector)
            requires lo_rem == lo_prod & MASK_64;
        assert(ceil_div_int((amount as int) * (price_q64 as int), ONE_Q64 as int)
            == (hi_term as int) + (lo_carry as int) + (round as int)) by (nonlinear_arith)
            requires
                a as int == amount as int,
                price_q64 as int == (p_hi as int) * (ONE_Q64 as int) + (p_lo as int),
                hi_term as int == (a as int) * (p_hi as int),
                lo_prod as int == (a as int) * (p_lo as int),
                lo_carry as int == (lo_prod as int) / (ONE_Q64 as int),
                lo_rem as int == (lo_prod as int) % (ONE_Q64 as int),
                round as int == (if lo_rem != 0 { 1int } else { 0int }),
                ONE_Q64 as int == 0x1_0000_0000_0000_0000int;
    }

    let s1 = match hi_term.checked_add(lo_carry) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    let s2 = match s1.checked_add(round) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    if s2 > u64::MAX as u128 {
        Err(LogicError::Overflow)
    } else {
        Ok(s2 as u64)
    }
}

/// Exact `floor((amount * 2^64) / price_q64)` returning `u128`.
pub fn div_u64_q64_to_u128_floor(amount: u64, price_q64: u128) -> (res: Result<u128, LogicError>)
    ensures
        match res {
            Ok(v) => {
                &&& price_q64 > 0
                &&& v as int == ((amount as int) * (ONE_Q64 as int)) / (price_q64 as int)
            },
            Err(LogicError::PriceOutOfBounds) => price_q64 == 0,
            Err(_) => false,
        },
{
    if price_q64 == 0 {
        return Err(LogicError::PriceOutOfBounds);
    }
    let num: u128 = (amount as u128) << 64;
    proof {
        assert(num as int == (amount as int) * (ONE_Q64 as int)) by (bit_vector)
            requires num == (amount as u128) << 64;
    }
    Ok(num / price_q64)
}

/// Exact `ceil((amount * 2^64) / price_q64)` returning `u64`.
pub fn div_u64_q64_ceil(amount: u64, price_q64: u128) -> (res: Result<u64, LogicError>)
    ensures
        match res {
            Ok(v) => {
                &&& price_q64 > 0
                &&& v as int
                    == ceil_div_int((amount as int) * (ONE_Q64 as int), price_q64 as int)
            },
            Err(LogicError::PriceOutOfBounds) => price_q64 == 0,
            Err(LogicError::Overflow) => {
                price_q64 > 0
                    && ceil_div_int((amount as int) * (ONE_Q64 as int), price_q64 as int)
                        > u64::MAX as int
            },
            Err(_) => false,
        },
{
    if price_q64 == 0 {
        return Err(LogicError::PriceOutOfBounds);
    }
    let num: u128 = (amount as u128) << 64;
    proof {
        assert(num as int == (amount as int) * (ONE_Q64 as int)) by (bit_vector)
            requires num == (amount as u128) << 64;
    }
    let q: u128 = num / price_q64;
    let r: u128 = num % price_q64;
    let round: u128 = if r != 0 { 1 } else { 0 };
    proof {
        assert(ceil_div_int(num as int, price_q64 as int) == (q as int) + (round as int))
            by (nonlinear_arith)
            requires
                price_q64 > 0,
                q as int == (num as int) / (price_q64 as int),
                r as int == (num as int) % (price_q64 as int),
                round as int == (if r != 0 { 1int } else { 0int });
    }
    let total = match q.checked_add(round) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    if total > u64::MAX as u128 {
        Err(LogicError::Overflow)
    } else {
        Ok(total as u64)
    }
}

/// Compute bin price `(1 + bin_step_bps / 10_000)^bin_id` in Q64.64 via binary
/// exponentiation, checking `[MIN_PRICE_Q64, MAX_PRICE_Q64]` on every step and
/// squaring `base` only while `exp > 0`.
pub fn bin_price_q64(bin_step_bps: u16, bin_id: i32) -> (res: Result<u128, LogicError>)
    ensures
        match res {
            Ok(p) => {
                &&& 1 <= bin_step_bps && bin_step_bps <= MAX_BIN_STEP_BPS
                &&& -MAX_BIN_ID <= bin_id && bin_id <= MAX_BIN_ID
                &&& valid_price(p)
                &&& (bin_id == 0 ==> p == ONE_Q64)
                &&& (bin_id >= 0 ==> p >= ONE_Q64)
                &&& (bin_id <= 0 ==> p <= ONE_Q64)
            },
            Err(LogicError::InvalidParams) => bin_step_bps == 0 || bin_step_bps > MAX_BIN_STEP_BPS,
            Err(LogicError::InvalidBinId) => {
                1 <= bin_step_bps && bin_step_bps <= MAX_BIN_STEP_BPS
                    && (bin_id < -MAX_BIN_ID || bin_id > MAX_BIN_ID)
            },
            Err(LogicError::PriceOutOfBounds) => true,
            Err(LogicError::Overflow) => true,
            Err(_) => false,
        },
{
    if bin_step_bps == 0 || bin_step_bps > MAX_BIN_STEP_BPS {
        return Err(LogicError::InvalidParams);
    }
    if bin_id < -MAX_BIN_ID || bin_id > MAX_BIN_ID {
        return Err(LogicError::InvalidBinId);
    }
    if bin_id == 0 {
        return Ok(ONE_Q64);
    }

    let positive: bool = bin_id > 0;
    let mut exp: u32 = if positive { bin_id as u32 } else { (-bin_id) as u32 };
    let step: u128 = bin_step_bps as u128;
    let denom_plus_step: u128 = BPS_DENOM + step;
    let mut base: u128 = if positive {
        (denom_plus_step << 64) / BPS_DENOM
    } else {
        (BPS_DENOM << 64) / denom_plus_step
    };
    let mut acc: u128 = ONE_Q64;

    proof {
        if positive {
            let num: u128 = denom_plus_step << 64;
            assert(num as int == (denom_plus_step as int) * (ONE_Q64 as int)) by (bit_vector)
                requires
                    10_001 <= denom_plus_step <= 10_500,
                    num == denom_plus_step << 64;
            assert(ONE_Q64 <= base && base <= MAX_PRICE_Q64) by (nonlinear_arith)
                requires
                    10_001 <= denom_plus_step <= 10_500,
                    num as int == (denom_plus_step as int) * (ONE_Q64 as int),
                    base as int == (num as int) / (BPS_DENOM as int),
                    BPS_DENOM == 10_000u128,
                    ONE_Q64 == 0x1_0000_0000_0000_0000u128,
                    MAX_PRICE_Q64 == 0x1_0000_0000_0000_0000_0000_0000u128;
        } else {
            let num: u128 = BPS_DENOM << 64;
            assert(num as int == (BPS_DENOM as int) * (ONE_Q64 as int)) by (bit_vector)
                requires num == BPS_DENOM << 64;
            assert(MIN_PRICE_Q64 <= base && base <= ONE_Q64) by (nonlinear_arith)
                requires
                    10_001 <= denom_plus_step <= 10_500,
                    num as int == (BPS_DENOM as int) * (ONE_Q64 as int),
                    base as int == (num as int) / (denom_plus_step as int),
                    BPS_DENOM == 10_000u128,
                    ONE_Q64 == 0x1_0000_0000_0000_0000u128,
                    MIN_PRICE_Q64 == 0x1_0000_0000u128;
        }
    }

    while exp > 0
        invariant
            valid_price(acc),
            valid_price(base),
            positive ==> (acc >= ONE_Q64 && base >= ONE_Q64),
            !positive ==> (acc <= ONE_Q64 && base <= ONE_Q64),
        decreases exp,
    {
        if (exp & 1) == 1 {
            let _prev_acc = acc;
            acc = mul_q64_floor(acc, base)?;
            if acc < MIN_PRICE_Q64 || acc > MAX_PRICE_Q64 {
                return Err(LogicError::PriceOutOfBounds);
            }
            proof {
                if positive {
                    assert(acc >= ONE_Q64) by (nonlinear_arith)
                        requires
                            _prev_acc >= ONE_Q64,
                            base >= ONE_Q64,
                            acc as int == ((_prev_acc as int) * (base as int)) / (ONE_Q64 as int),
                            ONE_Q64 > 0;
                } else {
                    assert(acc <= ONE_Q64) by (nonlinear_arith)
                        requires
                            _prev_acc <= ONE_Q64,
                            base <= ONE_Q64,
                            acc as int == ((_prev_acc as int) * (base as int)) / (ONE_Q64 as int),
                            ONE_Q64 > 0;
                }
            }
        }
        let _prev_exp = exp;
        exp = exp >> 1;
        proof {
            assert(exp < _prev_exp) by (bit_vector)
                requires _prev_exp > 0, exp == _prev_exp >> 1;
        }
        if exp > 0 {
            let _prev_base = base;
            base = mul_q64_floor(base, base)?;
            if base < MIN_PRICE_Q64 || base > MAX_PRICE_Q64 {
                return Err(LogicError::PriceOutOfBounds);
            }
            proof {
                if positive {
                    assert(base >= ONE_Q64) by (nonlinear_arith)
                        requires
                            _prev_base >= ONE_Q64,
                            base as int == ((_prev_base as int) * (_prev_base as int)) / (ONE_Q64 as int),
                            ONE_Q64 > 0;
                } else {
                    assert(base <= ONE_Q64) by (nonlinear_arith)
                        requires
                            _prev_base <= ONE_Q64,
                            base as int == ((_prev_base as int) * (_prev_base as int)) / (ONE_Q64 as int),
                            ONE_Q64 > 0;
                }
            }
        }
    }

    Ok(acc)
}

/// Validate pool creation parameters and check that `active_id` maps to an
/// in-bounds price.
pub fn validate_pool_params(
    bin_step_bps: u16,
    base_fee_bps: u16,
    protocol_share_bps: u16,
    active_id: i32,
) -> (res: Result<u128, LogicError>)
    ensures
        match res {
            Ok(p) => {
                &&& 1 <= bin_step_bps && bin_step_bps <= MAX_BIN_STEP_BPS
                &&& base_fee_bps <= MAX_FEE_BPS
                &&& protocol_share_bps <= MAX_PROTOCOL_SHARE_BPS
                &&& -MAX_BIN_ID <= active_id && active_id <= MAX_BIN_ID
                &&& valid_price(p)
            },
            Err(_) => true,
        },
{
    if bin_step_bps == 0
        || bin_step_bps > MAX_BIN_STEP_BPS
        || base_fee_bps > MAX_FEE_BPS
        || protocol_share_bps > MAX_PROTOCOL_SHARE_BPS
    {
        return Err(LogicError::InvalidParams);
    }
    bin_price_q64(bin_step_bps, active_id)
}

/// Exact `floor((a * b) / d)` for `a: u128`, `b: u64`, `d: u64` with zero `U256`.
pub fn mul_u128_u64_div_u64_floor(a: u128, b: u64, d: u64) -> (res: Result<u128, LogicError>)
    ensures
        match res {
            Ok(v) => d > 0 && v as int == ((a as int) * (b as int)) / (d as int),
            Err(LogicError::Overflow) => {
                d == 0 || ((a as int) * (b as int)) / (d as int) > u128::MAX as int
            },
            Err(_) => false,
        },
{
    if d == 0 {
        return Err(LogicError::Overflow);
    }
    let d128: u128 = d as u128;
    let b128: u128 = b as u128;
    let q: u128 = a / d128;
    let r: u128 = a % d128;

    proof {
        assert((r as int) * (b128 as int) <= u128::MAX as int) by (nonlinear_arith)
            requires
                r < d128,
                d128 <= u64::MAX as u128,
                b128 <= u64::MAX as u128;
    }

    let r_part: u128 = (r * b128) / d128;
    proof {
        assert(a as int == (q as int) * (d128 as int) + (r as int)) by (nonlinear_arith)
            requires
                d128 > 0,
                q as int == (a as int) / (d128 as int),
                r as int == (a as int) % (d128 as int);
        assert(((a as int) * (b as int)) / (d as int) == (q as int) * (b128 as int) + (r_part as int))
            by (nonlinear_arith)
            requires
                d128 > 0,
                d128 as int == d as int,
                b128 as int == b as int,
                a as int == (q as int) * (d128 as int) + (r as int),
                0 <= r && r < d128,
                r_part as int == ((r as int) * (b128 as int)) / (d128 as int);
    }

    let q_part = match q.checked_mul(b128) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    match q_part.checked_add(r_part) {
        Some(v) => Ok(v),
        None => Err(LogicError::Overflow),
    }
}

/// Exact 192-bit product `(hi: u64, lo: u128)` of `x: u128` and `y: u64`.
pub fn mul_u128_u64_wide(x: u128, y: u64) -> (res: (u64, u128))
    ensures
        val_192(res.0, res.1) == (x as int) * (y as int),
{
    let x_hi: u128 = x >> 64;
    let x_lo: u128 = x & MASK_64;
    let y128: u128 = y as u128;

    proof {
        assert(x_hi <= u64::MAX as u128 && x_lo <= u64::MAX as u128) by (bit_vector)
            requires
                x_hi == x >> 64,
                x_lo == x & MASK_64;
        assert(x as int == (x_hi as int) * (ONE_Q64 as int) + (x_lo as int)) by (bit_vector)
            requires
                x_hi == x >> 64,
                x_lo == x & MASK_64;
        lemma_u64_mul_fits_u128(x_lo, y128);
        lemma_u64_mul_fits_u128(x_hi, y128);
    }

    let p_lo: u128 = x_lo * y128;
    let p_hi: u128 = x_hi * y128;

    let p_lo_hi: u128 = p_lo >> 64;
    let p_lo_lo: u128 = p_lo & MASK_64;
    let p_hi_hi: u128 = p_hi >> 64;
    let p_hi_lo: u128 = p_hi & MASK_64;

    proof {
        assert(p_lo_hi < ONE_Q64 && p_lo_lo < ONE_Q64 && p_hi_hi < ONE_Q64 && p_hi_lo < ONE_Q64)
            by (bit_vector)
            requires
                p_lo_hi == p_lo >> 64,
                p_lo_lo == p_lo & MASK_64,
                p_hi_hi == p_hi >> 64,
                p_hi_lo == p_hi & MASK_64;
        assert(p_lo as int == (p_lo_hi as int) * (ONE_Q64 as int) + (p_lo_lo as int)) by (bit_vector)
            requires
                p_lo_hi == p_lo >> 64,
                p_lo_lo == p_lo & MASK_64;
        assert(p_hi as int == (p_hi_hi as int) * (ONE_Q64 as int) + (p_hi_lo as int)) by (bit_vector)
            requires
                p_hi_hi == p_hi >> 64,
                p_hi_lo == p_hi & MASK_64;
    }

    let mid: u128 = p_lo_hi + p_hi_lo;
    let mid_hi: u128 = mid >> 64;
    let mid_lo: u128 = mid & MASK_64;
    proof {
        assert(mid_hi <= 1 && mid_lo < ONE_Q64) by (bit_vector)
            requires
                p_lo_hi < ONE_Q64,
                p_hi_lo < ONE_Q64,
                mid == p_lo_hi + p_hi_lo,
                mid_hi == mid >> 64,
                mid_lo == mid & MASK_64;
    }
    let hi_u128: u128 = p_hi_hi + mid_hi;
    let lo: u128 = (mid_lo << 64) | p_lo_lo;

    proof {
        assert(mid as int == (mid_hi as int) * (ONE_Q64 as int) + (mid_lo as int)) by (bit_vector)
            requires
                mid_hi == mid >> 64,
                mid_lo == mid & MASK_64;
        assert(lo as int == (mid_lo as int) * (ONE_Q64 as int) + (p_lo_lo as int)) by (bit_vector)
            requires
                mid_lo < ONE_Q64,
                p_lo_lo < ONE_Q64,
                lo == (mid_lo << 64) | p_lo_lo;
        assert(hi_u128 <= u64::MAX as u128 && (hi_u128 as int) * 0x1_0000_0000_0000_0000_0000_0000_0000_0000int + (lo as int) == (x as int) * (y as int))
            by (nonlinear_arith)
            requires
                x as int == (x_hi as int) * (ONE_Q64 as int) + (x_lo as int),
                y128 as int == y as int,
                p_lo as int == (x_lo as int) * (y128 as int),
                p_hi as int == (x_hi as int) * (y128 as int),
                p_lo as int == (p_lo_hi as int) * (ONE_Q64 as int) + (p_lo_lo as int),
                p_hi as int == (p_hi_hi as int) * (ONE_Q64 as int) + (p_hi_lo as int),
                mid as int == (p_lo_hi as int) + (p_hi_lo as int),
                mid as int == (mid_hi as int) * (ONE_Q64 as int) + (mid_lo as int),
                hi_u128 as int == (p_hi_hi as int) + (mid_hi as int),
                lo as int == (mid_lo as int) * (ONE_Q64 as int) + (p_lo_lo as int),
                x <= u128::MAX,
                y <= u64::MAX,
                ONE_Q64 as int == 0x1_0000_0000_0000_0000int;
    }

    (hi_u128 as u64, lo)
}

#[inline(always)]
fn lt_192(h1: u64, l1: u128, h2: u64, l2: u128) -> (res: bool)
    ensures
        res <==> val_192(h1, l1) < val_192(h2, l2),
{
    h1 < h2 || (h1 == h2 && l1 < l2)
}

#[inline(always)]
fn le_192(h1: u64, l1: u128, h2: u64, l2: u128) -> (res: bool)
    ensures
        res <==> val_192(h1, l1) <= val_192(h2, l2),
{
    h1 < h2 || (h1 == h2 && l1 <= l2)
}

/// Exact `floor((a * b) / d)` returning `u64`: fast `u128` path + 192-bit binary
/// search slow path with zero `U256`.
pub fn mul_div_u128_u64_floor(a: u128, b: u64, d: u128) -> (res: Result<u64, LogicError>)
    ensures
        match res {
            Ok(v) => d > 0 && v as int == ((a as int) * (b as int)) / (d as int),
            Err(LogicError::Overflow) => {
                d == 0 || ((a as int) * (b as int)) / (d as int) > u64::MAX as int
            },
            Err(_) => false,
        },
{
    if d == 0 {
        return Err(LogicError::Overflow);
    }
    if a == 0 || b == 0 {
        return Ok(0);
    }
    if let Some(prod) = a.checked_mul(b as u128) {
        let q = prod / d;
        return if q > u64::MAX as u128 {
            Err(LogicError::Overflow)
        } else {
            Ok(q as u64)
        };
    }

    let (p_hi, p_lo) = mul_u128_u64_wide(a, b);
    let max_hi: u64 = (d >> 64) as u64;
    let max_lo: u128 = d << 64;
    proof {
        assert((d >> 64) <= u64::MAX as u128) by (bit_vector);
        assert(val_192(max_hi, max_lo) == (d as int) * (ONE_Q64 as int)) by (bit_vector)
            requires
                max_hi == (d >> 64) as u64,
                max_lo == d << 64;
    }
    if !lt_192(p_hi, p_lo, max_hi, max_lo) {
        proof {
            assert(((a as int) * (b as int)) / (d as int) > u64::MAX as int) by (nonlinear_arith)
                requires
                    d > 0,
                    val_192(p_hi, p_lo) == (a as int) * (b as int),
                    val_192(max_hi, max_lo) == (d as int) * (ONE_Q64 as int),
                    val_192(p_hi, p_lo) >= val_192(max_hi, max_lo),
                    ONE_Q64 as int == (u64::MAX as int) + 1;
        }
        return Err(LogicError::Overflow);
    }

    let mut lo: u128 = 0;
    let mut hi: u128 = ONE_Q64;
    while lo + 1 < hi
        invariant
            d > 0,
            lo < hi && hi <= ONE_Q64,
            val_192(p_hi, p_lo) == (a as int) * (b as int),
            (lo as int) * (d as int) <= val_192(p_hi, p_lo),
            val_192(p_hi, p_lo) < (hi as int) * (d as int),
        decreases hi - lo,
    {
        let diff: u128 = hi - lo;
        let half: u128 = diff >> 1;
        proof {
            assert(1 <= half && half < diff) by (bit_vector)
                requires diff >= 2, half == diff >> 1;
        }
        let mid: u128 = lo + half;
        let (m_hi, m_lo) = mul_u128_u64_wide(d, mid as u64);
        if le_192(m_hi, m_lo, p_hi, p_lo) {
            proof {
                assert((mid as int) * (d as int) == (d as int) * (mid as int)) by (nonlinear_arith);
            }
            lo = mid;
        } else {
            proof {
                assert((mid as int) * (d as int) == (d as int) * (mid as int)) by (nonlinear_arith);
            }
            hi = mid;
        }
    }

    proof {
        assert(lo as int == ((a as int) * (b as int)) / (d as int)) by (nonlinear_arith)
            requires
                d > 0,
                hi == lo + 1,
                (lo as int) * (d as int) <= (a as int) * (b as int),
                (a as int) * (b as int) < (hi as int) * (d as int);
    }
    Ok(lo as u64)
}

/// Exact `ceil((a * b) / d)` returning `u64`: fast `u128` path + 192-bit slow path.
pub fn mul_div_u128_u64_ceil(a: u128, b: u64, d: u128) -> (res: Result<u64, LogicError>)
    ensures
        match res {
            Ok(v) => d > 0 && v as int == ceil_div_int((a as int) * (b as int), d as int),
            Err(LogicError::Overflow) => {
                d == 0 || ceil_div_int((a as int) * (b as int), d as int) > u64::MAX as int
            },
            Err(_) => false,
        },
{
    if d == 0 {
        return Err(LogicError::Overflow);
    }
    if a == 0 || b == 0 {
        proof {
            assert(ceil_div_int((a as int) * (b as int), d as int) == 0) by (nonlinear_arith)
                requires d > 0, a == 0 || b == 0;
        }
        return Ok(0);
    }
    if let Some(prod) = a.checked_mul(b as u128) {
        let q = prod / d;
        let r = prod % d;
        let round: u128 = if r != 0 { 1 } else { 0 };
        proof {
            assert(ceil_div_int(prod as int, d as int) == (q as int) + (round as int))
                by (nonlinear_arith)
                requires
                    d > 0,
                    q as int == (prod as int) / (d as int),
                    r as int == (prod as int) % (d as int),
                    round as int == (if r != 0 { 1int } else { 0int });
        }
        let total = match q.checked_add(round) {
            Some(v) => v,
            None => return Err(LogicError::Overflow),
        };
        return if total > u64::MAX as u128 {
            Err(LogicError::Overflow)
        } else {
            Ok(total as u64)
        };
    }

    let q = match mul_div_u128_u64_floor(a, b, d) {
        Ok(v) => v,
        Err(_) => {
            proof {
                assert(ceil_div_int((a as int) * (b as int), d as int) > u64::MAX as int)
                    by (nonlinear_arith)
                    requires
                        d > 0,
                        ((a as int) * (b as int)) / (d as int) > u64::MAX as int;
            }
            return Err(LogicError::Overflow);
        },
    };
    let (p_hi, p_lo) = mul_u128_u64_wide(a, b);
    let (q_hi, q_lo) = mul_u128_u64_wide(d, q);
    if q_hi == p_hi && q_lo == p_lo {
        proof {
            assert(q as int == ceil_div_int((a as int) * (b as int), d as int))
                by (nonlinear_arith)
                requires
                    d > 0,
                    (q as int) * (d as int) == (a as int) * (b as int);
        }
        Ok(q)
    } else {
        proof {
            assert((q as int) * (d as int) < (a as int) * (b as int)) by (nonlinear_arith)
                requires
                    d > 0,
                    q as int == ((a as int) * (b as int)) / (d as int),
                    val_192(q_hi, q_lo) == (d as int) * (q as int),
                    val_192(p_hi, p_lo) == (a as int) * (b as int),
                    !(q_hi == p_hi && q_lo == p_lo);
            assert(ceil_div_int((a as int) * (b as int), d as int) == (q as int) + 1)
                by (nonlinear_arith)
                requires
                    d > 0,
                    q as int == ((a as int) * (b as int)) / (d as int),
                    (q as int) * (d as int) < (a as int) * (b as int);
        }
        match q.checked_add(1) {
            Some(v) => Ok(v),
            None => Err(LogicError::Overflow),
        }
    }
}

/// Canonical piecewise initial share supply for a fresh bin:
/// - `bin_id >= 0` (`P >= 1`): `floor(x * P) + y` (Y-denominated value)
/// - `bin_id < 0`  (`P <= 1`): `x + floor(y / P)` (X-denominated value)
///
/// Guarantees `1 <= shares < 2^97` for ANY non-zero `(amount_x, amount_y)`.
pub fn initial_bin_shares(
    amount_x: u64,
    amount_y: u64,
    bin_id: i32,
    price_q64: u128,
) -> (res: Result<u128, LogicError>)
    ensures
        match res {
            Ok(s) => {
                &&& valid_price(price_q64)
                &&& (bin_id >= 0 ==> price_q64 >= ONE_Q64)
                &&& (bin_id < 0 ==> price_q64 <= ONE_Q64)
                &&& (amount_x > 0 || amount_y > 0)
                &&& 1 <= s && s < MAX_INITIAL_SHARES
            },
            Err(LogicError::PriceOutOfBounds) => {
                !valid_price(price_q64)
                    || (bin_id >= 0 && price_q64 < ONE_Q64)
                    || (bin_id < 0 && price_q64 > ONE_Q64)
            },
            Err(LogicError::ZeroAmount) => amount_x == 0 && amount_y == 0,
            Err(_) => false,
        },
{
    if price_q64 < MIN_PRICE_Q64
        || price_q64 > MAX_PRICE_Q64
        || (bin_id >= 0 && price_q64 < ONE_Q64)
        || (bin_id < 0 && price_q64 > ONE_Q64)
    {
        return Err(LogicError::PriceOutOfBounds);
    }
    if amount_x == 0 && amount_y == 0 {
        return Err(LogicError::ZeroAmount);
    }

    if bin_id >= 0 {
        let x_val = match mul_u64_q64_to_u128_floor(amount_x, price_q64) {
            Ok(v) => v,
            Err(_) => {
                proof {
                    assert(false) by (nonlinear_arith)
                        requires
                            amount_x <= u64::MAX,
                            price_q64 <= MAX_PRICE_Q64,
                            ((amount_x as int) * (price_q64 as int)) / (ONE_Q64 as int)
                                > u128::MAX as int;
                }
                return Err(LogicError::Overflow);
            },
        };
        proof {
            assert(x_val < MAX_PRICE_Q64) by (nonlinear_arith)
                requires
                    amount_x <= u64::MAX,
                    price_q64 <= MAX_PRICE_Q64,
                    x_val as int == ((amount_x as int) * (price_q64 as int)) / (ONE_Q64 as int),
                    ONE_Q64 == 0x1_0000_0000_0000_0000u128,
                    MAX_PRICE_Q64 == 0x1_0000_0000_0000_0000_0000_0000u128;
            assert(amount_x > 0 ==> x_val >= 1) by (nonlinear_arith)
                requires
                    price_q64 >= ONE_Q64,
                    x_val as int == ((amount_x as int) * (price_q64 as int)) / (ONE_Q64 as int),
                    ONE_Q64 > 0;
        }
        Ok(x_val + (amount_y as u128))
    } else {
        let y_val = match div_u64_q64_to_u128_floor(amount_y, price_q64) {
            Ok(v) => v,
            Err(_) => {
                proof {
                    assert(false);
                }
                return Err(LogicError::PriceOutOfBounds);
            },
        };
        proof {
            assert(y_val < MAX_PRICE_Q64) by (nonlinear_arith)
                requires
                    amount_y <= u64::MAX,
                    price_q64 >= MIN_PRICE_Q64,
                    y_val as int == ((amount_y as int) * (ONE_Q64 as int)) / (price_q64 as int),
                    ONE_Q64 == 0x1_0000_0000_0000_0000u128,
                    MIN_PRICE_Q64 == 0x1_0000_0000u128,
                    MAX_PRICE_Q64 == 0x1_0000_0000_0000_0000_0000_0000u128;
            assert(amount_y > 0 ==> y_val >= 1) by (nonlinear_arith)
                requires
                    price_q64 > 0,
                    price_q64 <= ONE_Q64,
                    y_val as int == ((amount_y as int) * (ONE_Q64 as int)) / (price_q64 as int);
        }
        Ok((amount_x as u128) + y_val)
    }
}

/// Proof lemma: exact-pull (`used = ceil(minted * r / S)`) guarantees:
/// 1. `used <= amount` (never pulls more than user approved),
/// 2. `(r + used) * S >= r * (S + minted)` (zero dilution of existing LPs),
/// 3. `floor(S * (r + used) / (S + minted)) == r` (0-atom ERC-4626 inflation profit!).
proof fn lemma_exact_pull_zero_inflation(
    s: u128,
    r: u64,
    amount: u64,
    minted: u128,
    used: u64,
)
    requires
        s > 0,
        r > 0,
        minted >= 1,
        minted as int <= ((s as int) * (amount as int)) / (r as int),
        used as int == ceil_div_int((minted as int) * (r as int), s as int),
    ensures
        used <= amount,
        ((r as int) + (used as int)) * (s as int) >= (r as int) * ((s as int) + (minted as int)),
        ((s as int) * ((r as int) + (used as int))) / ((s as int) + (minted as int)) == r as int,
{
    assert((minted as int) * (r as int) <= (s as int) * (amount as int)) by (nonlinear_arith)
        requires
            r > 0,
            minted as int <= ((s as int) * (amount as int)) / (r as int);
    assert(used <= amount) by (nonlinear_arith)
        requires
            s > 0,
            (minted as int) * (r as int) <= (s as int) * (amount as int),
            used as int == ceil_div_int((minted as int) * (r as int), s as int);
    assert((used as int) * (s as int) >= (minted as int) * (r as int)) by (nonlinear_arith)
        requires
            s > 0,
            used as int == ceil_div_int((minted as int) * (r as int), s as int);
    assert((used as int) * (s as int) <= (minted as int) * (r as int) + (s as int) - 1)
        by (nonlinear_arith)
        requires
            s > 0,
            minted >= 1,
            r > 0,
            used as int == ceil_div_int((minted as int) * (r as int), s as int);
    assert(((r as int) + (used as int)) * (s as int) >= (r as int) * ((s as int) + (minted as int)))
        by (nonlinear_arith)
        requires (used as int) * (s as int) >= (minted as int) * (r as int);
    assert(((s as int) * ((r as int) + (used as int))) / ((s as int) + (minted as int)) == r as int)
        by (nonlinear_arith)
        requires
            s > 0,
            minted >= 1,
            (used as int) * (s as int) >= (minted as int) * (r as int),
            (used as int) * (s as int) <= (minted as int) * (r as int) + (s as int) - 1;
}

fn plan_single_side_add(
    total_shares: u128,
    reserve: u64,
    amount: u64,
) -> (res: Result<(u128, u64), LogicError>)
    requires
        total_shares > 0,
        reserve > 0,
    ensures
        match res {
            Ok((minted, used)) => {
                &&& minted >= 1
                &&& used <= amount
                &&& ((reserve as int) + (used as int)) * (total_shares as int)
                    >= (reserve as int) * ((total_shares as int) + (minted as int))
                &&& ((total_shares as int) * ((reserve as int) + (used as int)))
                    / ((total_shares as int) + (minted as int)) == reserve as int
            },
            Err(_) => true,
        },
{
    if amount == 0 {
        return Err(LogicError::WrongSideDeposit);
    }
    let minted = mul_u128_u64_div_u64_floor(total_shares, amount, reserve)?;
    if minted == 0 {
        return Err(LogicError::ZeroAmount);
    }
    let used = mul_div_u128_u64_ceil(minted, reserve, total_shares)?;
    proof {
        lemma_exact_pull_zero_inflation(total_shares, reserve, amount, minted, used);
    }
    Ok((minted, used))
}

/// Plan a liquidity deposit into a single bin with exact-pull share math.
///
/// Enforces single-sided off-active rules (`bin_id < active_id` -> Y-only,
/// `bin_id > active_id` -> X-only), exact-pull rounding up of deposits
/// (`used = ceil(minted * r / S)`), non-dilution, and 0-atom ERC-4626
/// share-inflation immunity.
pub fn plan_add_liquidity(
    bin: BinState,
    bin_id: i32,
    active_id: i32,
    price_q64: u128,
    amount_x: u64,
    amount_y: u64,
) -> (res: Result<AddPlan, LogicError>)
    ensures
        match res {
            Ok(plan) => {
                &&& bin_inv(bin)
                &&& valid_price(price_q64)
                &&& bin_non_empty(plan.next_bin)
                &&& plan.minted_shares >= 1
                &&& plan.used_x <= amount_x
                &&& plan.used_y <= amount_y
                &&& (plan.used_x > 0 || plan.used_y > 0)
                &&& plan.next_bin.reserve_x as int == (bin.reserve_x as int) + (plan.used_x as int)
                &&& plan.next_bin.reserve_y as int == (bin.reserve_y as int) + (plan.used_y as int)
                &&& plan.next_bin.total_shares as int
                    == (bin.total_shares as int) + (plan.minted_shares as int)
                &&& (bin_id < active_id ==> plan.used_x == 0)
                &&& (bin_id > active_id ==> plan.used_y == 0)
                // Existing LPs are never diluted and an attacker with all S shares
                // gains literally 0 atoms from any subsequent victim deposit.
                &&& (bin.total_shares > 0 && bin.reserve_x > 0 ==> (
                    (plan.next_bin.reserve_x as int) * (bin.total_shares as int)
                        >= (bin.reserve_x as int) * (plan.next_bin.total_shares as int)
                    && ((bin.total_shares as int) * (plan.next_bin.reserve_x as int))
                        / (plan.next_bin.total_shares as int) == bin.reserve_x as int
                ))
                &&& (bin.total_shares > 0 && bin.reserve_y > 0 ==> (
                    (plan.next_bin.reserve_y as int) * (bin.total_shares as int)
                        >= (bin.reserve_y as int) * (plan.next_bin.total_shares as int)
                    && ((bin.total_shares as int) * (plan.next_bin.reserve_y as int))
                        / (plan.next_bin.total_shares as int) == bin.reserve_y as int
                ))
            },
            Err(_) => true,
        },
{
    if (bin.total_shares == 0) != (bin.reserve_x == 0 && bin.reserve_y == 0) {
        return Err(LogicError::InvalidParams);
    }
    if price_q64 < MIN_PRICE_Q64
        || price_q64 > MAX_PRICE_Q64
        || (bin_id >= 0 && price_q64 < ONE_Q64)
        || (bin_id < 0 && price_q64 > ONE_Q64)
    {
        return Err(LogicError::PriceOutOfBounds);
    }
    if amount_x == 0 && amount_y == 0 {
        return Err(LogicError::ZeroAmount);
    }
    if bin_id < active_id && amount_x != 0 {
        return Err(LogicError::WrongSideDeposit);
    }
    if bin_id > active_id && amount_y != 0 {
        return Err(LogicError::WrongSideDeposit);
    }

    if bin.total_shares == 0 {
        let minted = initial_bin_shares(amount_x, amount_y, bin_id, price_q64)?;
        return Ok(AddPlan {
            next_bin: BinState {
                reserve_x: amount_x,
                reserve_y: amount_y,
                total_shares: minted,
            },
            used_x: amount_x,
            used_y: amount_y,
            minted_shares: minted,
        });
    }

    let (minted, used_x, used_y) = if bin.reserve_x > 0 && bin.reserve_y > 0 {
        if amount_x == 0 || amount_y == 0 {
            return Err(LogicError::ZeroAmount);
        }
        let s_x = mul_u128_u64_div_u64_floor(bin.total_shares, amount_x, bin.reserve_x);
        let s_y = mul_u128_u64_div_u64_floor(bin.total_shares, amount_y, bin.reserve_y);
        let minted = match (s_x, s_y) {
            (Ok(a), Ok(b)) => {
                if a <= b {
                    a
                } else {
                    b
                }
            },
            (Ok(a), Err(_)) => a,
            (Err(_), Ok(b)) => b,
            (Err(e), Err(_)) => return Err(e),
        };
        if minted == 0 {
            return Err(LogicError::ZeroAmount);
        }
        let ux = mul_div_u128_u64_ceil(minted, bin.reserve_x, bin.total_shares)?;
        let uy = mul_div_u128_u64_ceil(minted, bin.reserve_y, bin.total_shares)?;
        proof {
            lemma_exact_pull_zero_inflation(bin.total_shares, bin.reserve_x, amount_x, minted, ux);
            lemma_exact_pull_zero_inflation(bin.total_shares, bin.reserve_y, amount_y, minted, uy);
        }
        (minted, ux, uy)
    } else if bin.reserve_x > 0 {
        let (minted, ux) = plan_single_side_add(bin.total_shares, bin.reserve_x, amount_x)?;
        (minted, ux, 0u64)
    } else {
        let (minted, uy) = plan_single_side_add(bin.total_shares, bin.reserve_y, amount_y)?;
        (minted, 0u64, uy)
    };

    if used_x == 0 && used_y == 0 {
        return Err(LogicError::ZeroAmount);
    }

    let next_x = match bin.reserve_x.checked_add(used_x) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    let next_y = match bin.reserve_y.checked_add(used_y) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    let next_shares = match bin.total_shares.checked_add(minted) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };

    Ok(AddPlan {
        next_bin: BinState {
            reserve_x: next_x,
            reserve_y: next_y,
            total_shares: next_shares,
        },
        used_x,
        used_y,
        minted_shares: minted,
    })
}

/// Plan burning `burn_shares` from a single bin.
///
/// Drains 100% of remaining reserves cleanly when `burn_shares == bin.total_shares`
/// and strictly preserves non-emptiness whenever `0 < burn_shares < bin.total_shares`.
pub fn plan_remove_liquidity(
    bin: BinState,
    user_shares: u128,
    burn_shares: u128,
) -> (res: Result<RemovePlan, LogicError>)
    ensures
        match res {
            Ok(plan) => {
                &&& bin_inv(bin)
                &&& user_shares <= bin.total_shares
                &&& burn_shares > 0
                &&& burn_shares <= user_shares
                &&& bin_inv(plan.next_bin)
                &&& plan.out_x <= bin.reserve_x
                &&& plan.out_y <= bin.reserve_y
                &&& plan.next_bin.reserve_x == bin.reserve_x - plan.out_x
                &&& plan.next_bin.reserve_y == bin.reserve_y - plan.out_y
                &&& plan.next_bin.total_shares == bin.total_shares - burn_shares
                &&& (burn_shares == bin.total_shares ==> (
                    plan.out_x == bin.reserve_x
                        && plan.out_y == bin.reserve_y
                        && plan.next_bin.reserve_x == 0
                        && plan.next_bin.reserve_y == 0
                        && plan.next_bin.total_shares == 0
                ))
                &&& (burn_shares < bin.total_shares ==> bin_non_empty(plan.next_bin))
            },
            Err(LogicError::InvalidParams) => !bin_inv(bin),
            Err(LogicError::ZeroAmount) => bin_inv(bin) && burn_shares == 0,
            Err(LogicError::InsufficientShares) => {
                bin_inv(bin) && (user_shares > bin.total_shares || burn_shares > user_shares)
            },
            Err(_) => false,
        },
{
    if (bin.total_shares == 0) != (bin.reserve_x == 0 && bin.reserve_y == 0) {
        return Err(LogicError::InvalidParams);
    }
    if burn_shares == 0 {
        return Err(LogicError::ZeroAmount);
    }
    if user_shares > bin.total_shares || burn_shares > user_shares {
        return Err(LogicError::InsufficientShares);
    }
    if burn_shares == bin.total_shares {
        return Ok(RemovePlan {
            next_bin: BinState {
                reserve_x: 0,
                reserve_y: 0,
                total_shares: 0,
            },
            out_x: bin.reserve_x,
            out_y: bin.reserve_y,
        });
    }

    let out_x = match mul_div_u128_u64_floor(burn_shares, bin.reserve_x, bin.total_shares) {
        Ok(v) => v,
        Err(_) => {
            proof {
                assert(false) by (nonlinear_arith)
                    requires
                        burn_shares < bin.total_shares,
                        bin.reserve_x <= u64::MAX,
                        ((burn_shares as int) * (bin.reserve_x as int)) / (bin.total_shares as int)
                            > u64::MAX as int;
            }
            return Err(LogicError::Overflow);
        },
    };
    let out_y = match mul_div_u128_u64_floor(burn_shares, bin.reserve_y, bin.total_shares) {
        Ok(v) => v,
        Err(_) => {
            proof {
                assert(false) by (nonlinear_arith)
                    requires
                        burn_shares < bin.total_shares,
                        bin.reserve_y <= u64::MAX,
                        ((burn_shares as int) * (bin.reserve_y as int)) / (bin.total_shares as int)
                            > u64::MAX as int;
            }
            return Err(LogicError::Overflow);
        },
    };

    proof {
        assert(out_x <= bin.reserve_x && (bin.reserve_x > 0 ==> out_x < bin.reserve_x))
            by (nonlinear_arith)
            requires
                burn_shares < bin.total_shares,
                out_x as int == ((burn_shares as int) * (bin.reserve_x as int)) / (bin.total_shares as int);
        assert(out_y <= bin.reserve_y && (bin.reserve_y > 0 ==> out_y < bin.reserve_y))
            by (nonlinear_arith)
            requires
                burn_shares < bin.total_shares,
                out_y as int == ((burn_shares as int) * (bin.reserve_y as int)) / (bin.total_shares as int);
    }

    Ok(RemovePlan {
        next_bin: BinState {
            reserve_x: bin.reserve_x - out_x,
            reserve_y: bin.reserve_y - out_y,
            total_shares: bin.total_shares - burn_shares,
        },
        out_x,
        out_y,
    })
}

/// Fee rounding up: `ceil(gross * fee_bps / 10_000)`.
fn compute_fee_ceil(gross: u64, fee_bps: u16) -> (fee: u64)
    requires
        fee_bps <= MAX_FEE_BPS,
    ensures
        fee <= gross,
        fee as int == ceil_div_int((gross as int) * (fee_bps as int), BPS_DENOM as int),
        (fee_bps == 0 ==> fee == 0),
{
    if fee_bps == 0 || gross == 0 {
        return 0;
    }
    proof {
        assert((gross as int) * (fee_bps as int) + (BPS_DENOM as int) <= u128::MAX as int)
            by (nonlinear_arith)
            requires
                gross <= u64::MAX,
                fee_bps <= MAX_FEE_BPS;
    }
    let num: u128 = (gross as u128) * (fee_bps as u128);
    let f: u128 = (num + (BPS_DENOM - 1)) / BPS_DENOM;
    proof {
        assert(f <= gross as u128) by (nonlinear_arith)
            requires
                gross > 0,
                1 <= fee_bps && fee_bps <= MAX_FEE_BPS,
                MAX_FEE_BPS == 1_000u16,
                BPS_DENOM == 10_000u128,
                num as int == (gross as int) * (fee_bps as int),
                f as int == (num as int + (BPS_DENOM as int) - 1) / (BPS_DENOM as int);
    }
    f as u64
}

/// Split `total_fee` into `(protocol_fee, lp_fee)` conserving `protocol_fee + lp_fee == total_fee`.
fn split_protocol_fee(total_fee: u64, protocol_share_bps: u16) -> (res: (u64, u64))
    requires
        protocol_share_bps <= MAX_PROTOCOL_SHARE_BPS,
    ensures
        res.0 <= total_fee,
        res.1 <= total_fee,
        res.0 + res.1 == total_fee,
        res.0 as int == ((total_fee as int) * (protocol_share_bps as int)) / (BPS_DENOM as int),
{
    proof {
        assert((total_fee as int) * (protocol_share_bps as int) <= u128::MAX as int)
            by (nonlinear_arith)
            requires
                total_fee <= u64::MAX,
                protocol_share_bps <= MAX_PROTOCOL_SHARE_BPS;
    }
    let proto: u128 = ((total_fee as u128) * (protocol_share_bps as u128)) / BPS_DENOM;
    proof {
        assert(proto <= total_fee as u128) by (nonlinear_arith)
            requires
                protocol_share_bps <= MAX_PROTOCOL_SHARE_BPS,
                MAX_PROTOCOL_SHARE_BPS == 5_000u16,
                BPS_DENOM == 10_000u128,
                proto as int == ((total_fee as int) * (protocol_share_bps as int)) / (BPS_DENOM as int);
    }
    let p = proto as u64;
    (p, total_fee - p)
}

/// Gross up a required net input `req_net` by `fee_bps`:
/// `gross = ceil(req_net * 10_000 / (10_000 - fee_bps))`, `total_fee = gross - req_net`.
///
/// Proves `gross <= rem_in` whenever `req_net <= rem_in - ceil(rem_in * fee_bps / 10_000)`,
/// and `total_fee >= ceil(gross * fee_bps / 10_000)`.
fn gross_up_for_fee(req_net: u64, _rem_in: u64, fee_bps: u16) -> (res: (u64, u64))
    requires
        fee_bps <= MAX_FEE_BPS,
        req_net <= _rem_in - ceil_div_int((_rem_in as int) * (fee_bps as int), BPS_DENOM as int),
    ensures
        res.0 >= req_net,
        res.0 <= _rem_in,
        res.1 == res.0 - req_net,
        (res.1 as int) * (BPS_DENOM as int) >= (res.0 as int) * (fee_bps as int),
{
    if fee_bps == 0 {
        return (req_net, 0);
    }
    let df: u128 = BPS_DENOM - (fee_bps as u128);
    let num: u128 = (req_net as u128) * BPS_DENOM;
    let gross_u128: u128 = (num + (df - 1)) / df;
    proof {
        let fee_rem = ceil_div_int((_rem_in as int) * (fee_bps as int), BPS_DENOM as int);
        assert((req_net as int) * (BPS_DENOM as int) <= (_rem_in as int) * (df as int))
            by (nonlinear_arith)
            requires
                fee_bps <= MAX_FEE_BPS,
                BPS_DENOM == 10_000u128,
                df as int == (BPS_DENOM as int) - (fee_bps as int),
                fee_rem == ceil_div_int((_rem_in as int) * (fee_bps as int), BPS_DENOM as int),
                req_net as int <= (_rem_in as int) - fee_rem;
        assert(gross_u128 as int >= req_net as int && gross_u128 as int <= _rem_in as int)
            by (nonlinear_arith)
            requires
                df > 0,
                df <= BPS_DENOM,
                num as int == (req_net as int) * (BPS_DENOM as int),
                (req_net as int) * (BPS_DENOM as int) <= (_rem_in as int) * (df as int),
                gross_u128 as int == (num as int + (df as int) - 1) / (df as int);
        assert(((gross_u128 as int) - (req_net as int)) * (BPS_DENOM as int)
            >= (gross_u128 as int) * (fee_bps as int)) by (nonlinear_arith)
            requires
                df > 0,
                df as int == (BPS_DENOM as int) - (fee_bps as int),
                num as int == (req_net as int) * (BPS_DENOM as int),
                gross_u128 as int == (num as int + (df as int) - 1) / (df as int);
    }
    let gross = gross_u128 as u64;
    (gross, gross - req_net)
}

/// Execute one constant-sum swap step in a single bin (total function: validates
/// all domain bounds at runtime so untrusted off-chain inputs can never panic).
///
/// Unifies partial and exhausted fills through `req_net = ceil(amount_out / rate)`
/// and `gross_up_for_fee(req_net, rem_in, base_fee_bps)` so unconvertible
/// fractional input is NEVER confiscated from the trader and adding liquidity
/// never worsens `used_in` for identical output.
///
/// Guarantees:
/// - `used_in <= rem_in` and `(used_in > 0) <==> (amount_out > 0)`
/// - `exhausted ==> out_reserve' == 0`
/// - Fee rounds up (`(lp_fee + protocol_fee) * 10_000 >= used_in * base_fee_bps`)
/// - Output rounds down
/// - LP fee auto-compounds into the bin's input reserve
/// - Constant-sum invariant `P * x' + y' >= P * x + y`
/// - Non-empty bin invariant `bin_non_empty(next_bin)` preserved
pub fn plan_swap_bin(
    bin: BinState,
    price_q64: u128,
    x_for_y: bool,
    rem_in: u64,
    base_fee_bps: u16,
    protocol_share_bps: u16,
) -> (res: Result<SwapStep, LogicError>)
    ensures
        match res {
            Ok(step) => {
                &&& bin_non_empty(bin)
                &&& valid_price(price_q64)
                &&& rem_in > 0
                &&& base_fee_bps <= MAX_FEE_BPS
                &&& protocol_share_bps <= MAX_PROTOCOL_SHARE_BPS
                &&& bin_non_empty(step.next_bin)
                &&& step.next_bin.total_shares == bin.total_shares
                &&& step.used_in <= rem_in
                &&& ((step.used_in > 0) <==> (step.amount_out > 0))
                &&& (step.exhausted ==> (if x_for_y {
                    step.next_bin.reserve_y == 0
                } else {
                    step.next_bin.reserve_x == 0
                }))
                &&& (step.lp_fee as int) + (step.protocol_fee as int) <= step.used_in as int
                &&& ((step.lp_fee as int) + (step.protocol_fee as int)) * (BPS_DENOM as int)
                    >= (step.used_in as int) * (base_fee_bps as int)
                &&& bin_value_q64(step.next_bin, price_q64) >= bin_value_q64(bin, price_q64)
                &&& if x_for_y {
                    &&& step.amount_out <= bin.reserve_y
                    &&& step.next_bin.reserve_y == bin.reserve_y - step.amount_out
                    &&& step.next_bin.reserve_x as int
                        == (bin.reserve_x as int) + (step.used_in as int) - (step.protocol_fee as int)
                } else {
                    &&& step.amount_out <= bin.reserve_x
                    &&& step.next_bin.reserve_x == bin.reserve_x - step.amount_out
                    &&& step.next_bin.reserve_y as int
                        == (bin.reserve_y as int) + (step.used_in as int) - (step.protocol_fee as int)
                }
            },
            Err(LogicError::InvalidParams) => {
                base_fee_bps > MAX_FEE_BPS || protocol_share_bps > MAX_PROTOCOL_SHARE_BPS
            },
            Err(LogicError::PriceOutOfBounds) => !valid_price(price_q64),
            Err(LogicError::InsufficientLiquidity) => !bin_non_empty(bin),
            Err(LogicError::ZeroAmount) => rem_in == 0,
            Err(LogicError::Overflow) => true,
            Err(_) => false,
        },
{
    if base_fee_bps > MAX_FEE_BPS || protocol_share_bps > MAX_PROTOCOL_SHARE_BPS {
        return Err(LogicError::InvalidParams);
    }
    if price_q64 < MIN_PRICE_Q64 || price_q64 > MAX_PRICE_Q64 {
        return Err(LogicError::PriceOutOfBounds);
    }
    if bin.total_shares == 0 || (bin.reserve_x == 0 && bin.reserve_y == 0) {
        return Err(LogicError::InsufficientLiquidity);
    }
    if rem_in == 0 {
        return Err(LogicError::ZeroAmount);
    }

    let out_reserve = if x_for_y { bin.reserve_y } else { bin.reserve_x };
    if out_reserve == 0 {
        proof {
            assert((0int) * (base_fee_bps as int) == 0);
        }
        return Ok(SwapStep {
            next_bin: bin,
            used_in: 0,
            amount_out: 0,
            lp_fee: 0,
            protocol_fee: 0,
            exhausted: true,
        });
    }

    let fee_rem = compute_fee_ceil(rem_in, base_fee_bps);
    let net_rem = rem_in - fee_rem;

    let max_out_u128: u128 = if x_for_y {
        match mul_u64_q64_to_u128_floor(net_rem, price_q64) {
            Ok(v) => v,
            Err(_) => {
                proof {
                    assert(false) by (nonlinear_arith)
                        requires
                            net_rem <= u64::MAX,
                            price_q64 <= MAX_PRICE_Q64,
                            ((net_rem as int) * (price_q64 as int)) / (ONE_Q64 as int)
                                > u128::MAX as int;
                }
                return Err(LogicError::Overflow);
            },
        }
    } else {
        match div_u64_q64_to_u128_floor(net_rem, price_q64) {
            Ok(v) => v,
            Err(_) => {
                proof {
                    assert(false);
                }
                return Err(LogicError::Overflow);
            },
        }
    };

    let exhausted: bool = max_out_u128 >= out_reserve as u128;
    let amount_out: u64 = if exhausted {
        out_reserve
    } else {
        max_out_u128 as u64
    };
    if amount_out == 0 {
        proof {
            assert((0int) * (base_fee_bps as int) == 0);
        }
        return Ok(SwapStep {
            next_bin: bin,
            used_in: 0,
            amount_out: 0,
            lp_fee: 0,
            protocol_fee: 0,
            exhausted: false,
        });
    }

    let req_net: u64 = if x_for_y {
        match div_u64_q64_ceil(amount_out, price_q64) {
            Ok(v) => v,
            Err(_) => {
                proof {
                    assert(false) by (nonlinear_arith)
                        requires
                            net_rem <= u64::MAX,
                            price_q64 > 0,
                            ONE_Q64 > 0,
                            max_out_u128 as int
                                == ((net_rem as int) * (price_q64 as int)) / (ONE_Q64 as int),
                            (amount_out as u128) <= max_out_u128,
                            ceil_div_int((amount_out as int) * (ONE_Q64 as int), price_q64 as int)
                                > u64::MAX as int;
                }
                return Err(LogicError::Overflow);
            },
        }
    } else {
        match mul_u64_q64_ceil(amount_out, price_q64) {
            Ok(v) => v,
            Err(_) => {
                proof {
                    assert(false) by (nonlinear_arith)
                        requires
                            net_rem <= u64::MAX,
                            price_q64 > 0,
                            ONE_Q64 > 0,
                            max_out_u128 as int
                                == ((net_rem as int) * (ONE_Q64 as int)) / (price_q64 as int),
                            (amount_out as u128) <= max_out_u128,
                            ceil_div_int((amount_out as int) * (price_q64 as int), ONE_Q64 as int)
                                > u64::MAX as int;
                }
                return Err(LogicError::Overflow);
            },
        }
    };
    proof {
        if x_for_y {
            assert(req_net >= 1 && req_net <= net_rem) by (nonlinear_arith)
                requires
                    amount_out >= 1,
                    price_q64 > 0,
                    ONE_Q64 > 0,
                    max_out_u128 as int == ((net_rem as int) * (price_q64 as int)) / (ONE_Q64 as int),
                    (amount_out as u128) <= max_out_u128,
                    req_net as int == ceil_div_int((amount_out as int) * (ONE_Q64 as int), price_q64 as int);
        } else {
            assert(req_net >= 1 && req_net <= net_rem) by (nonlinear_arith)
                requires
                    amount_out >= 1,
                    price_q64 > 0,
                    ONE_Q64 > 0,
                    max_out_u128 as int == ((net_rem as int) * (ONE_Q64 as int)) / (price_q64 as int),
                    (amount_out as u128) <= max_out_u128,
                    req_net as int == ceil_div_int((amount_out as int) * (price_q64 as int), ONE_Q64 as int);
        }
    }
    let (used_in, total_fee) = gross_up_for_fee(req_net, rem_in, base_fee_bps);

    let (protocol_fee, lp_fee) = split_protocol_fee(total_fee, protocol_share_bps);
    let in_to_bin = used_in - protocol_fee;

    let next_bin = if x_for_y {
        let next_x = match bin.reserve_x.checked_add(in_to_bin) {
            Some(v) => v,
            None => return Err(LogicError::Overflow),
        };
        BinState {
            reserve_x: next_x,
            reserve_y: bin.reserve_y - amount_out,
            total_shares: bin.total_shares,
        }
    } else {
        let next_y = match bin.reserve_y.checked_add(in_to_bin) {
            Some(v) => v,
            None => return Err(LogicError::Overflow),
        };
        BinState {
            reserve_x: bin.reserve_x - amount_out,
            reserve_y: next_y,
            total_shares: bin.total_shares,
        }
    };

    proof {
        assert((in_to_bin as int) >= (req_net as int));
        assert(((lp_fee as int) + (protocol_fee as int)) * (BPS_DENOM as int)
            >= (used_in as int) * (base_fee_bps as int));
        if x_for_y {
            assert((price_q64 as int) * (req_net as int) >= (ONE_Q64 as int) * (amount_out as int))
                by (nonlinear_arith)
                requires
                    price_q64 > 0,
                    ONE_Q64 > 0,
                    req_net as int == ceil_div_int((amount_out as int) * (ONE_Q64 as int), price_q64 as int);
            assert(bin_value_q64(next_bin, price_q64) >= bin_value_q64(bin, price_q64))
                by (nonlinear_arith)
                requires
                    price_q64 > 0,
                    ONE_Q64 > 0,
                    (in_to_bin as int) >= (req_net as int),
                    (price_q64 as int) * (req_net as int) >= (ONE_Q64 as int) * (amount_out as int),
                    next_bin.reserve_x as int == (bin.reserve_x as int) + (in_to_bin as int),
                    next_bin.reserve_y as int == (bin.reserve_y as int) - (amount_out as int);
        } else {
            assert((ONE_Q64 as int) * (req_net as int) >= (price_q64 as int) * (amount_out as int))
                by (nonlinear_arith)
                requires
                    price_q64 > 0,
                    ONE_Q64 > 0,
                    req_net as int == ceil_div_int((amount_out as int) * (price_q64 as int), ONE_Q64 as int);
            assert(bin_value_q64(next_bin, price_q64) >= bin_value_q64(bin, price_q64))
                by (nonlinear_arith)
                requires
                    price_q64 > 0,
                    ONE_Q64 > 0,
                    (in_to_bin as int) >= (req_net as int),
                    (ONE_Q64 as int) * (req_net as int) >= (price_q64 as int) * (amount_out as int),
                    next_bin.reserve_x as int == (bin.reserve_x as int) - (amount_out as int),
                    next_bin.reserve_y as int == (bin.reserve_y as int) + (in_to_bin as int);
        }
    }

    Ok(SwapStep {
        next_bin,
        used_in,
        amount_out,
        lp_fee,
        protocol_fee,
        exhausted,
    })
}

/// Update pool custody totals after `AddLiquidity`, enforcing that
/// `total_reserve + protocol_fee` fits in `u64` on both sides.
pub fn check_totals_add(
    total_reserve_x: u64,
    total_reserve_y: u64,
    protocol_fee_x: u64,
    protocol_fee_y: u64,
    added_x: u64,
    added_y: u64,
) -> (res: Result<(u64, u64), LogicError>)
    ensures
        match res {
            Ok((rx, ry)) => {
                &&& rx as int == (total_reserve_x as int) + (added_x as int)
                &&& ry as int == (total_reserve_y as int) + (added_y as int)
                &&& (rx as int) + (protocol_fee_x as int) <= u64::MAX as int
                &&& (ry as int) + (protocol_fee_y as int) <= u64::MAX as int
            },
            Err(LogicError::Overflow) => {
                (total_reserve_x as int) + (added_x as int) + (protocol_fee_x as int)
                    > u64::MAX as int
                    || (total_reserve_y as int) + (added_y as int) + (protocol_fee_y as int)
                        > u64::MAX as int
            },
            Err(_) => false,
        },
{
    let rx = match total_reserve_x.checked_add(added_x) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    let ry = match total_reserve_y.checked_add(added_y) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    if rx.checked_add(protocol_fee_x).is_none() || ry.checked_add(protocol_fee_y).is_none() {
        return Err(LogicError::Overflow);
    }
    Ok((rx, ry))
}

/// Update pool custody totals after `RemoveLiquidity`.
pub fn check_totals_remove(
    total_reserve_x: u64,
    total_reserve_y: u64,
    removed_x: u64,
    removed_y: u64,
) -> (res: Result<(u64, u64), LogicError>)
    ensures
        match res {
            Ok((rx, ry)) => {
                &&& removed_x <= total_reserve_x
                &&& removed_y <= total_reserve_y
                &&& rx == total_reserve_x - removed_x
                &&& ry == total_reserve_y - removed_y
            },
            Err(LogicError::Overflow) => {
                removed_x > total_reserve_x || removed_y > total_reserve_y
            },
            Err(_) => false,
        },
{
    let rx = match total_reserve_x.checked_sub(removed_x) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    let ry = match total_reserve_y.checked_sub(removed_y) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    Ok((rx, ry))
}

/// Update pool custody totals after `Swap`, conserving exact vault solvency
/// and enforcing `total_reserve + protocol_fee <= u64::MAX` on both sides.
pub fn check_totals_swap(
    total_reserve_x: u64,
    total_reserve_y: u64,
    protocol_fee_x: u64,
    protocol_fee_y: u64,
    x_for_y: bool,
    total_in: u64,
    total_out: u64,
    total_proto_fee: u64,
) -> (res: Result<(u64, u64, u64, u64), LogicError>)
    ensures
        match res {
            Ok((rx, ry, px, py)) => {
                &&& total_proto_fee <= total_in
                &&& (rx as int) + (px as int) <= u64::MAX as int
                &&& (ry as int) + (py as int) <= u64::MAX as int
                &&& if x_for_y {
                    &&& (rx as int) + (px as int)
                        == (total_reserve_x as int) + (protocol_fee_x as int) + (total_in as int)
                    &&& ry as int == (total_reserve_y as int) - (total_out as int)
                    &&& py == protocol_fee_y
                } else {
                    &&& (ry as int) + (py as int)
                        == (total_reserve_y as int) + (protocol_fee_y as int) + (total_in as int)
                    &&& rx as int == (total_reserve_x as int) - (total_out as int)
                    &&& px == protocol_fee_x
                }
            },
            Err(LogicError::Overflow) => true,
            Err(_) => false,
        },
{
    let net_to_pool = match total_in.checked_sub(total_proto_fee) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    if x_for_y {
        let rx = match total_reserve_x.checked_add(net_to_pool) {
            Some(v) => v,
            None => return Err(LogicError::Overflow),
        };
        let px = match protocol_fee_x.checked_add(total_proto_fee) {
            Some(v) => v,
            None => return Err(LogicError::Overflow),
        };
        let ry = match total_reserve_y.checked_sub(total_out) {
            Some(v) => v,
            None => return Err(LogicError::Overflow),
        };
        if rx.checked_add(px).is_none() || ry.checked_add(protocol_fee_y).is_none() {
            return Err(LogicError::Overflow);
        }
        Ok((rx, ry, px, protocol_fee_y))
    } else {
        let ry = match total_reserve_y.checked_add(net_to_pool) {
            Some(v) => v,
            None => return Err(LogicError::Overflow),
        };
        let py = match protocol_fee_y.checked_add(total_proto_fee) {
            Some(v) => v,
            None => return Err(LogicError::Overflow),
        };
        let rx = match total_reserve_x.checked_sub(total_out) {
            Some(v) => v,
            None => return Err(LogicError::Overflow),
        };
        if rx.checked_add(protocol_fee_x).is_none() || ry.checked_add(py).is_none() {
            return Err(LogicError::Overflow);
        }
        Ok((rx, ry, protocol_fee_x, py))
    }
}

/// Claim all accrued protocol fees AND any direct token donations above
/// `total_reserve_{x,y}`, leaving `vault_balance - claim == total_reserve`.
pub fn check_collect_fees(
    total_reserve_x: u64,
    total_reserve_y: u64,
    vault_x_balance: u64,
    vault_y_balance: u64,
) -> (res: Result<(u64, u64), LogicError>)
    ensures
        match res {
            Ok((claim_x, claim_y)) => {
                &&& (claim_x > 0 || claim_y > 0)
                &&& (claim_x as int) + (total_reserve_x as int) == vault_x_balance as int
                &&& (claim_y as int) + (total_reserve_y as int) == vault_y_balance as int
            },
            Err(LogicError::Overflow) => {
                vault_x_balance < total_reserve_x || vault_y_balance < total_reserve_y
            },
            Err(LogicError::ZeroAmount) => {
                vault_x_balance == total_reserve_x && vault_y_balance == total_reserve_y
            },
            Err(_) => false,
        },
{
    let claim_x = match vault_x_balance.checked_sub(total_reserve_x) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    let claim_y = match vault_y_balance.checked_sub(total_reserve_y) {
        Some(v) => v,
        None => return Err(LogicError::Overflow),
    };
    if claim_x == 0 && claim_y == 0 {
        return Err(LogicError::ZeroAmount);
    }
    Ok((claim_x, claim_y))
}

// ===========================================================================
// Stateless `&mut [u8]` Blubber Wire Format v2 kernels directly on `Pool`
// ===========================================================================

/// Verus-verified in-place pause toggle directly on [`Pool`] account bytes.
///
/// Proves that ONLY `Pool::paused` changes while every other fixed field
/// (`authority`, mints, vaults, reserves, fees, `active_id`) and the entire
/// variable `bins` tail remain byte-for-byte identical.
pub fn pool_set_paused_in_place(bytes: &mut [u8], paused: bool) -> (res: Result<(), LogicError>)
    requires
        old(bytes)@.len() >= Pool::spec_min_account_len() as int,
    ensures
        match res {
            Ok(()) => {
                &&& final(bytes)@.len() == old(bytes)@.len()
                &&& Pool::spec_paused(final(bytes)@) == paused
                &&& Pool::spec_authority(final(bytes)@) == Pool::spec_authority(old(bytes)@)
                &&& Pool::spec_total_reserve_x(final(bytes)@) == Pool::spec_total_reserve_x(old(bytes)@)
                &&& Pool::spec_total_reserve_y(final(bytes)@) == Pool::spec_total_reserve_y(old(bytes)@)
                &&& Pool::spec_protocol_fee_x(final(bytes)@) == Pool::spec_protocol_fee_x(old(bytes)@)
                &&& Pool::spec_protocol_fee_y(final(bytes)@) == Pool::spec_protocol_fee_y(old(bytes)@)
                &&& Pool::spec_active_id(final(bytes)@) == Pool::spec_active_id(old(bytes)@)
                &&& final(bytes)@.subrange(16 + Pool::spec_fixed_prefix_len() as int, final(bytes)@.len() as int)
                    =~= old(bytes)@.subrange(16 + Pool::spec_fixed_prefix_len() as int, old(bytes)@.len() as int)
            },
            Err(_) => false,
        },
{
    match Pool::set_paused(bytes, paused) {
        Ok(()) => Ok(()),
        Err(_) => Err(LogicError::InvalidParams),
    }
}

/// Verus-verified in-place protocol fee collection directly on [`Pool`] account bytes.
///
/// Proves:
/// - Exact vault solvency conservation: `claim_x + total_reserve_x == vault_x_balance`
///   and `claim_y + total_reserve_y == vault_y_balance`.
/// - `protocol_fee_x` and `protocol_fee_y` are zeroed.
/// - `authority`, `total_reserve_x`, `total_reserve_y`, `active_id`, and the
///   entire variable `bins` tail remain byte-for-byte unchanged.
/// - Zero-write atomicity on any error (`bytes@ =~= old(bytes)@`).
pub fn pool_collect_fees_in_place(
    bytes: &mut [u8],
    vault_x_balance: u64,
    vault_y_balance: u64,
) -> (res: Result<(u64, u64), LogicError>)
    requires
        old(bytes)@.len() >= Pool::spec_min_account_len() as int,
    ensures
        match res {
            Ok((claim_x, claim_y)) => {
                &&& final(bytes)@.len() == old(bytes)@.len()
                &&& (claim_x > 0 || claim_y > 0)
                &&& (claim_x as int) + (Pool::spec_total_reserve_x(final(bytes)@) as int)
                    == vault_x_balance as int
                &&& (claim_y as int) + (Pool::spec_total_reserve_y(final(bytes)@) as int)
                    == vault_y_balance as int
                &&& Pool::spec_protocol_fee_x(final(bytes)@) == 0
                &&& Pool::spec_protocol_fee_y(final(bytes)@) == 0
                &&& Pool::spec_total_reserve_x(final(bytes)@) == Pool::spec_total_reserve_x(old(bytes)@)
                &&& Pool::spec_total_reserve_y(final(bytes)@) == Pool::spec_total_reserve_y(old(bytes)@)
                &&& Pool::spec_authority(final(bytes)@) == Pool::spec_authority(old(bytes)@)
                &&& final(bytes)@.subrange(16 + Pool::spec_fixed_prefix_len() as int, final(bytes)@.len() as int)
                    =~= old(bytes)@.subrange(16 + Pool::spec_fixed_prefix_len() as int, old(bytes)@.len() as int)
            },
            Err(_) => final(bytes)@ =~= old(bytes)@,
        },
{
    let rx = match Pool::get_total_reserve_x(bytes) {
        Ok(v) => v,
        Err(_) => return Err(LogicError::InvalidParams),
    };
    let ry = match Pool::get_total_reserve_y(bytes) {
        Ok(v) => v,
        Err(_) => return Err(LogicError::InvalidParams),
    };
    let (claim_x, claim_y) = match check_collect_fees(rx, ry, vault_x_balance, vault_y_balance) {
        Ok(pair) => pair,
        Err(e) => return Err(e),
    };
    let _ = Pool::set_protocol_fee_x(bytes, 0);
    let _ = Pool::set_protocol_fee_y(bytes, 0);
    Ok((claim_x, claim_y))
}

/// End-to-end verified `Pool` protocol fee collection on raw Solana account bytes
/// including full Blubber Wire Format v2 envelope open + `commit_edit` (`edit_gen++`),
/// vault solvency conservation, `bins` tail framing, and zero-write atomicity on error.
pub fn pool_collect_fees_committed(
    bytes: &mut [u8],
    disc: &[u8; 8],
    vault_x_balance: u64,
    vault_y_balance: u64,
) -> (res: Result<(u64, u64), LogicError>)
    ensures
        match res {
            Ok((claim_x, claim_y)) => {
                &&& Pool::spec_header_ok(final(bytes)@, *disc)
                &&& final(bytes)@.len() == old(bytes)@.len()
                &&& (claim_x > 0 || claim_y > 0)
                &&& (claim_x as int) + (Pool::spec_total_reserve_x(final(bytes)@) as int)
                    == vault_x_balance as int
                &&& (claim_y as int) + (Pool::spec_total_reserve_y(final(bytes)@) as int)
                    == vault_y_balance as int
                &&& Pool::spec_protocol_fee_x(final(bytes)@) == 0
                &&& Pool::spec_protocol_fee_y(final(bytes)@) == 0
                &&& Pool::spec_total_reserve_x(final(bytes)@) == Pool::spec_total_reserve_x(old(bytes)@)
                &&& Pool::spec_total_reserve_y(final(bytes)@) == Pool::spec_total_reserve_y(old(bytes)@)
                &&& Pool::spec_authority(final(bytes)@) == Pool::spec_authority(old(bytes)@)
                &&& final(bytes)@.subrange(16 + Pool::spec_fixed_prefix_len() as int, final(bytes)@.len() as int)
                    =~= old(bytes)@.subrange(16 + Pool::spec_fixed_prefix_len() as int, old(bytes)@.len() as int)
            },
            Err(_) => final(bytes)@ =~= old(bytes)@,
        },
{
    let hdr = match Pool::open_edit_with_disc(bytes, disc) {
        Ok(h) => h,
        Err(_) => return Err(LogicError::InvalidParams),
    };
    let rx = match Pool::get_total_reserve_x(bytes) {
        Ok(v) => v,
        Err(_) => return Err(LogicError::InvalidParams),
    };
    let ry = match Pool::get_total_reserve_y(bytes) {
        Ok(v) => v,
        Err(_) => return Err(LogicError::InvalidParams),
    };
    let (claim_x, claim_y) = match check_collect_fees(rx, ry, vault_x_balance, vault_y_balance) {
        Ok(pair) => pair,
        Err(e) => return Err(e),
    };
    let _ = Pool::set_protocol_fee_x(bytes, 0);
    let _ = Pool::set_protocol_fee_y(bytes, 0);
    let _ = Pool::commit_edit(bytes, disc, hdr.used_len);
    Ok((claim_x, claim_y))
}

/// End-to-end verified `Pool` swap custody-total update directly on raw account bytes.
///
/// Proves exact vault solvency conservation (`total_reserve + protocol_fee` delta == `total_in`
/// on input side, `-total_out` on output side), `active_id` update, `bins` tail framing,
/// header `edit_gen++` validity, and zero-write atomicity on any error.
pub fn pool_apply_swap_totals_committed(
    bytes: &mut [u8],
    disc: &[u8; 8],
    x_for_y: bool,
    total_in: u64,
    total_out: u64,
    total_proto_fee: u64,
    new_active_id: BinId,
) -> (res: Result<(), LogicError>)
    ensures
        match res {
            Ok(()) => {
                &&& Pool::spec_header_ok(final(bytes)@, *disc)
                &&& final(bytes)@.len() == old(bytes)@.len()
                &&& Pool::spec_active_id(final(bytes)@) == new_active_id
                &&& Pool::spec_authority(final(bytes)@) == Pool::spec_authority(old(bytes)@)
                &&& final(bytes)@.subrange(16 + Pool::spec_fixed_prefix_len() as int, final(bytes)@.len() as int)
                    =~= old(bytes)@.subrange(16 + Pool::spec_fixed_prefix_len() as int, old(bytes)@.len() as int)
                &&& if x_for_y {
                    &&& (Pool::spec_total_reserve_x(final(bytes)@) as int)
                        + (Pool::spec_protocol_fee_x(final(bytes)@) as int)
                        == (Pool::spec_total_reserve_x(old(bytes)@) as int)
                            + (Pool::spec_protocol_fee_x(old(bytes)@) as int)
                            + (total_in as int)
                    &&& Pool::spec_total_reserve_y(final(bytes)@) as int
                        == (Pool::spec_total_reserve_y(old(bytes)@) as int) - (total_out as int)
                    &&& Pool::spec_protocol_fee_y(final(bytes)@)
                        == Pool::spec_protocol_fee_y(old(bytes)@)
                } else {
                    &&& (Pool::spec_total_reserve_y(final(bytes)@) as int)
                        + (Pool::spec_protocol_fee_y(final(bytes)@) as int)
                        == (Pool::spec_total_reserve_y(old(bytes)@) as int)
                            + (Pool::spec_protocol_fee_y(old(bytes)@) as int)
                            + (total_in as int)
                    &&& Pool::spec_total_reserve_x(final(bytes)@) as int
                        == (Pool::spec_total_reserve_x(old(bytes)@) as int) - (total_out as int)
                    &&& Pool::spec_protocol_fee_x(final(bytes)@)
                        == Pool::spec_protocol_fee_x(old(bytes)@)
                }
            },
            Err(_) => final(bytes)@ =~= old(bytes)@,
        },
{
    let hdr = match Pool::open_edit_with_disc(bytes, disc) {
        Ok(h) => h,
        Err(_) => return Err(LogicError::InvalidParams),
    };
    let rx = match Pool::get_total_reserve_x(bytes) {
        Ok(v) => v,
        Err(_) => return Err(LogicError::InvalidParams),
    };
    let ry = match Pool::get_total_reserve_y(bytes) {
        Ok(v) => v,
        Err(_) => return Err(LogicError::InvalidParams),
    };
    let px = match Pool::get_protocol_fee_x(bytes) {
        Ok(v) => v,
        Err(_) => return Err(LogicError::InvalidParams),
    };
    let py = match Pool::get_protocol_fee_y(bytes) {
        Ok(v) => v,
        Err(_) => return Err(LogicError::InvalidParams),
    };
    let (nrx, nry, npx, npy) =
        match check_totals_swap(rx, ry, px, py, x_for_y, total_in, total_out, total_proto_fee) {
            Ok(quad) => quad,
            Err(e) => return Err(e),
        };
    let _ = Pool::set_active_id(bytes, new_active_id);
    let _ = Pool::set_total_reserve_x(bytes, nrx);
    let _ = Pool::set_total_reserve_y(bytes, nry);
    let _ = Pool::set_protocol_fee_x(bytes, npx);
    let _ = Pool::set_protocol_fee_y(bytes, npy);
    let _ = Pool::commit_edit(bytes, disc, hdr.used_len);
    Ok(())
}

/// Verus-verified lookup of a `BinState` directly inside `Pool`'s raw wire bytes.
pub fn pool_read_bin_bytes(
    bytes: &[u8],
    disc: &[u8; 8],
    bin_id: BinId,
) -> (res: Result<Option<BinState>, LogicError>)
    ensures
        res.is_ok() ==> Pool::spec_header_ok(bytes@, *disc),
{
    let hdr = match Pool::open_edit_with_disc(bytes, disc) {
        Ok(h) => h,
        Err(_) => return Err(LogicError::InvalidParams),
    };
    match Pool::bins_get(bytes, hdr.used_len, bin_id) {
        Ok(opt) => Ok(opt),
        Err(_) => Err(LogicError::InvalidParams),
    }
}

} // verus!
