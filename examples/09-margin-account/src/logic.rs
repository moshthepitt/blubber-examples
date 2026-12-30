//! Pure `#![no_std]` margin risk, funding, settlement, and liquidation math for
//! `09-margin-account`.
//!
//! These exact Rust functions compile into the SBF `.so` binary and are checked
//! directly by Verus (`verus --crate-type=lib --no-cheating`) with no separate model.

#![allow(
    clippy::manual_div_ceil,
    clippy::manual_range_contains,
    clippy::implicit_saturating_sub,
    clippy::too_many_arguments
)]

use vstd::prelude::*;

verus! {

/// Basis-points denominator (`100% = 10_000 bps`).
pub const BPS_DENOM: u64 = 10_000;
/// Maximum allowed liability weight (`200% = 20_000 bps`).
pub const MAX_LIAB_WEIGHT_BPS: u16 = 20_000;
/// Maximum allowed liquidation bonus (`20% = 2_000 bps`).
pub const MAX_LIQ_BONUS_BPS: u16 = 2_000;
/// Oracle price and base-unit scale (`1e6`).
pub const PRICE_SCALE: u64 = 1_000_000;
/// Maximum oracle price (`$1,000,000` per unit at `1e6` scale), guaranteeing overflow-free `i128` math.
pub const MAX_PRICE_E6: u64 = 1_000_000_000_000;
/// Maximum absolute cumulative funding index (`±$1,000,000` per unit at `1e6` scale).
pub const MAX_CUM_FUNDING_E6: i64 = 1_000_000_000_000;
/// Combined price and basis-point scale (`1e10`).
pub const WEIGHT_PRICE_SCALE: i128 = 10_000_000_000;
/// Maximum allowed perp trade price deviation from oracle (`5% = 500 bps`).
pub const MAX_ORACLE_BAND_BPS: u64 = 500;
/// Safe symmetric `i128` bound for exact floor/ceil division (`10^36`, well inside `i128`).
pub const SAFE_I128_BOUND: i128 = 1_000_000_000_000_000_000_000_000_000_000_000_000i128;
/// Safe aggregate health/notional bound for exact `check_leverage_cap` (`10^33 * 10^4 < i128::MAX`).
pub const SAFE_HEALTH_BOUND: i128 = 1_000_000_000_000_000_000_000_000_000_000_000i128;

/// Pure accounting errors mapped to program custom error codes (`0x9001..`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicError {
    InvalidMarketParams,
    InvalidQuoteMarket,
    ZeroAmount,
    InsufficientVaultLiquidity,
    ReduceOnlyViolation,
    PriceOutOfBand,
    NothingToSettle,
    CollateralRemaining,
    InvalidLiquidation,
    Overflow,
}

/// Pure copy of market oracle and risk parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarketParams {
    pub price_e6: u64,
    pub init_asset_weight_bps: u16,
    pub maint_asset_weight_bps: u16,
    pub init_liab_weight_bps: u16,
    pub maint_liab_weight_bps: u16,
    pub liq_bonus_bps: u16,
}

/// Pure copy of a perpetual position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PerpState {
    pub base_size: i64,
    pub quote_entry_e6: i64,
    pub last_cum_funding_e6: i64,
}

/// Single-position health contribution in quote base units (`1e6` USD).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PositionHealth {
    pub init_e6: i128,
    pub maint_e6: i128,
    pub equity_e6: i128,
    pub notional_e6: i128,
}

/// Aggregated account health totals across all spot and perp positions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HealthTotals {
    pub init_health_e6: i128,
    pub maint_health_e6: i128,
    pub equity_e6: i128,
    pub notional_e6: i128,
    pub has_positive_collateral: bool,
}

/// Safe defaults applied during permissionless V1 -> V2 in-place migration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MigrationDefaults {
    pub is_cross: bool,
    pub max_margin_ratio_bps: u16,
    pub reduce_only: bool,
    pub liquidation_count: u16,
}

/// Mathematical floor division `floor(n / d)` for positive `d`.
pub open spec fn floor_div_spec(n: int, d: int) -> int {
    if n >= 0 {
        n / d
    } else {
        -((-n + d - 1) / d)
    }
}

/// Mathematical ceil division `ceil(n / d)` for positive `d`.
pub open spec fn ceil_div_spec(n: int, d: int) -> int {
    -floor_div_spec(-n, d)
}

/// Validity predicate for any listed market's oracle and risk parameters.
pub open spec fn market_params_valid(p: MarketParams) -> bool {
    &&& 0 < p.price_e6 && p.price_e6 <= MAX_PRICE_E6
    &&& p.init_asset_weight_bps <= p.maint_asset_weight_bps
    &&& p.maint_asset_weight_bps <= BPS_DENOM as u16
    &&& BPS_DENOM as u16 <= p.maint_liab_weight_bps
    &&& p.maint_liab_weight_bps <= p.init_liab_weight_bps
    &&& p.init_liab_weight_bps <= MAX_LIAB_WEIGHT_BPS
    &&& p.liq_bonus_bps <= MAX_LIQ_BONUS_BPS
    &&& (p.maint_asset_weight_bps as int) * ((BPS_DENOM as int) + (p.liq_bonus_bps as int))
        <= (p.maint_liab_weight_bps as int) * (BPS_DENOM as int)
}

/// Validity predicate for any perp-enabled market: strictly positive margin and perp anti-bad-debt gap.
pub open spec fn perp_market_params_valid(p: MarketParams) -> bool {
    &&& market_params_valid(p)
    &&& p.maint_asset_weight_bps < BPS_DENOM as u16
    &&& (p.maint_asset_weight_bps as int) + (p.liq_bonus_bps as int) <= BPS_DENOM as int
}

/// Validity predicate for the canonical quote market (`MarketId(0)` / USDC).
pub open spec fn quote_market_valid(p: MarketParams) -> bool {
    &&& market_params_valid(p)
    &&& p.price_e6 == PRICE_SCALE
    &&& p.init_asset_weight_bps == BPS_DENOM as u16
    &&& p.maint_asset_weight_bps == BPS_DENOM as u16
    &&& p.init_liab_weight_bps == BPS_DENOM as u16
    &&& p.maint_liab_weight_bps == BPS_DENOM as u16
    &&& p.liq_bonus_bps == 0
}

/// Health accumulator invariant: `init <= maint <= equity` (`maint >= 0 ==> equity >= 0`) and `notional >= 0`.
pub open spec fn health_inv(h: HealthTotals) -> bool {
    h.init_health_e6 <= h.maint_health_e6
        && h.maint_health_e6 <= h.equity_e6
        && h.notional_e6 >= 0
}

/// Pure spec for exact mark-to-market perp PnL: `floor(base * price / 1e6) + quote_entry`.
pub open spec fn mark_pnl_spec(base: int, quote_entry: int, price_e6: int) -> int {
    floor_div_spec(base * price_e6, PRICE_SCALE as int) + quote_entry
}

/// Pure spec for exact rounded maintenance health contribution of a single spot position.
pub open spec fn spot_maint_e6_spec(balance: int, p: MarketParams) -> int {
    if balance == 0 {
        0
    } else if balance > 0 {
        floor_div_spec(
            balance * (p.price_e6 as int) * (p.maint_asset_weight_bps as int),
            WEIGHT_PRICE_SCALE as int,
        )
    } else {
        floor_div_spec(
            balance * (p.price_e6 as int) * (p.maint_liab_weight_bps as int),
            WEIGHT_PRICE_SCALE as int,
        )
    }
}

/// Exact mathematical floor division `floor(num / den)` for `den > 0`.
pub fn div_floor_i128(num: i128, den: i128) -> (q: i128)
    requires
        0 < den && den <= SAFE_I128_BOUND,
        -SAFE_I128_BOUND <= num && num <= SAFE_I128_BOUND,
    ensures
        q as int == floor_div_spec(num as int, den as int),
        (q as int) * (den as int) <= num as int,
        (num as int) < ((q as int) + 1) * (den as int),
        -SAFE_I128_BOUND <= q && q <= SAFE_I128_BOUND,
{
    let d = den as u128;
    if num >= 0 {
        let q_u = (num as u128) / d;
        let q = q_u as i128;
        proof {
            assert((q as int) * (den as int) <= num as int
                && (num as int) < ((q as int) + 1) * (den as int)
                && 0 <= q && q <= num) by (nonlinear_arith)
                requires
                    den > 0,
                    0 <= num <= SAFE_I128_BOUND,
                    d == den as u128,
                    q_u == (num as u128) / d,
                    q == q_u as i128;
        }
        q
    } else {
        let mag = (-num) as u128;
        let q_abs = (mag + (d - 1)) / d;
        proof {
            assert(q_abs <= mag) by (nonlinear_arith)
                requires
                    d >= 1,
                    mag >= 1,
                    q_abs as int == (mag + (d - 1)) / (d as int);
        }
        let q = -(q_abs as i128);
        proof {
            assert((q as int) * (den as int) <= num as int
                && (num as int) < ((q as int) + 1) * (den as int)) by (nonlinear_arith)
                requires
                    den > 0,
                    -SAFE_I128_BOUND <= num < 0,
                    d == den as u128,
                    mag == (-num) as u128,
                    q_abs as int == (mag + (d - 1)) / (d as int),
                    q_abs <= mag,
                    q == -(q_abs as i128);
        }
        q
    }
}

/// Exact mathematical ceil division `ceil(num / den)` for `den > 0`.
pub fn div_ceil_i128(num: i128, den: i128) -> (q: i128)
    requires
        0 < den && den <= SAFE_I128_BOUND,
        -SAFE_I128_BOUND <= num && num <= SAFE_I128_BOUND,
    ensures
        q as int == ceil_div_spec(num as int, den as int),
        ((q as int) - 1) * (den as int) < num as int,
        (num as int) <= (q as int) * (den as int),
        -SAFE_I128_BOUND <= q && q <= SAFE_I128_BOUND,
{
    let q_neg = div_floor_i128(-num, den);
    let q = -q_neg;
    proof {
        assert(((q as int) - 1) * (den as int) < num as int
            && (num as int) <= (q as int) * (den as int)) by (nonlinear_arith)
            requires
                den > 0,
                q as int == -(q_neg as int),
                (q_neg as int) * (den as int) <= -(num as int),
                -(num as int) < ((q_neg as int) + 1) * (den as int);
    }
    q
}

/// Floor division is monotone in its numerator.
proof fn lemma_floor_div_monotone(a: int, b: int, d: int)
    requires
        d > 0,
        a <= b,
    ensures
        floor_div_spec(a, d) <= floor_div_spec(b, d),
{
    assert(floor_div_spec(a, d) <= floor_div_spec(b, d)) by (nonlinear_arith)
        requires
            d > 0,
            a <= b;
}

/// Scaling both numerator and denominator by `k > 0` leaves `floor_div_spec` unchanged.
proof fn lemma_floor_div_scale(n: int, d: int, k: int)
    requires
        d > 0,
        k > 0,
    ensures
        floor_div_spec(n * k, d * k) == floor_div_spec(n, d),
{
    if n >= 0 {
        assert((n * k) / (d * k) == n / d) by (nonlinear_arith)
            requires
                n >= 0,
                d > 0,
                k > 0;
    } else {
        let m = -n;
        assert(m > 0 && n * k < 0 && -(n * k) == m * k) by (nonlinear_arith)
            requires
                n < 0,
                m == -n,
                k > 0;
        let q = (m + d - 1) / d;
        assert((q - 1) * d < m && m <= q * d) by (nonlinear_arith)
            requires
                m > 0,
                d > 0,
                q == (m + d - 1) / d;
        assert((q - 1) * (d * k) < m * k && m * k <= q * (d * k)) by (nonlinear_arith)
            requires
                d > 0,
                k > 0,
                (q - 1) * d < m,
                m <= q * d;
        assert((m * k + d * k - 1) / (d * k) == q) by (nonlinear_arith)
            requires
                d > 0,
                k > 0,
                m > 0,
                (q - 1) * (d * k) < m * k,
                m * k <= q * (d * k);
    }
}

/// Ceil division is monotone in its numerator.
proof fn lemma_ceil_div_monotone(a: int, b: int, d: int)
    requires
        d > 0,
        a <= b,
    ensures
        ceil_div_spec(a, d) <= ceil_div_spec(b, d),
{
    lemma_floor_div_monotone(-b, -a, d);
}

/// Opposite-sign floor divisions always sum to `<= 0` (exact rounding conservatism).
proof fn lemma_floor_opposite_nonpositive(x: int, d: int)
    requires
        d > 0,
    ensures
        floor_div_spec(-x, d) + floor_div_spec(x, d) <= 0,
{
    assert(floor_div_spec(-x, d) + floor_div_spec(x, d) <= 0) by (nonlinear_arith)
        requires
            d > 0;
}

/// Validate oracle price, weight ordering, and spot anti-bad-debt liquidation gap.
pub fn validate_market_params(p: MarketParams) -> (res: Result<(), LogicError>)
    ensures
        res.is_ok() <==> market_params_valid(p),
{
    if p.price_e6 == 0
        || p.price_e6 > MAX_PRICE_E6
        || p.init_asset_weight_bps > p.maint_asset_weight_bps
        || p.maint_asset_weight_bps > BPS_DENOM as u16
        || p.maint_liab_weight_bps < BPS_DENOM as u16
        || p.maint_liab_weight_bps > p.init_liab_weight_bps
        || p.init_liab_weight_bps > MAX_LIAB_WEIGHT_BPS
        || p.liq_bonus_bps > MAX_LIQ_BONUS_BPS
    {
        return Err(LogicError::InvalidMarketParams);
    }
    proof {
        assert((p.maint_asset_weight_bps as u64) * (BPS_DENOM + (p.liq_bonus_bps as u64))
            <= (BPS_DENOM as u64) * (BPS_DENOM + (MAX_LIQ_BONUS_BPS as u64))) by (nonlinear_arith)
            requires
                p.maint_asset_weight_bps <= BPS_DENOM as u16,
                p.liq_bonus_bps <= MAX_LIQ_BONUS_BPS;
    }
    let lhs = (p.maint_asset_weight_bps as u64) * (BPS_DENOM + (p.liq_bonus_bps as u64));
    let rhs = (p.maint_liab_weight_bps as u64) * BPS_DENOM;
    if lhs > rhs {
        return Err(LogicError::InvalidMarketParams);
    }
    Ok(())
}

/// Validate perp-enabled market params: strictly positive initial & maintenance margin
/// (`maint_asset_weight_bps < 10_000`) and perp anti-bad-debt gap (`maint_asset_w + liq_bonus <= 10_000`).
pub fn validate_perp_market_params(p: MarketParams) -> (res: Result<(), LogicError>)
    ensures
        res.is_ok() <==> perp_market_params_valid(p),
{
    validate_market_params(p)?;
    if p.maint_asset_weight_bps >= BPS_DENOM as u16 {
        return Err(LogicError::InvalidMarketParams);
    }
    if (p.maint_asset_weight_bps as u64) + (p.liq_bonus_bps as u64) > BPS_DENOM {
        return Err(LogicError::InvalidMarketParams);
    }
    Ok(())
}

/// Validate canonical quote market (`MarketId(0)`, USDC pinned at `$1.00`, 100% weights, 0 bonus).
pub fn validate_quote_market(p: MarketParams) -> (res: Result<(), LogicError>)
    ensures
        res.is_ok() <==> quote_market_valid(p),
{
    if validate_market_params(p).is_err() {
        return Err(LogicError::InvalidQuoteMarket);
    }
    if p.price_e6 != PRICE_SCALE
        || p.init_asset_weight_bps != BPS_DENOM as u16
        || p.maint_asset_weight_bps != BPS_DENOM as u16
        || p.init_liab_weight_bps != BPS_DENOM as u16
        || p.maint_liab_weight_bps != BPS_DENOM as u16
        || p.liq_bonus_bps != 0
    {
        return Err(LogicError::InvalidQuoteMarket);
    }
    Ok(())
}

/// Validate cumulative funding index lies within `[-MAX_CUM_FUNDING_E6, MAX_CUM_FUNDING_E6]`.
pub fn validate_cum_funding(cum_funding_e6: i64) -> (res: Result<(), LogicError>)
    ensures
        res.is_ok() <==> (-MAX_CUM_FUNDING_E6 <= cum_funding_e6 && cum_funding_e6 <= MAX_CUM_FUNDING_E6),
{
    if cum_funding_e6 < -MAX_CUM_FUNDING_E6 || cum_funding_e6 > MAX_CUM_FUNDING_E6 {
        return Err(LogicError::InvalidMarketParams);
    }
    Ok(())
}

/// Bound per-update cumulative funding step to `|new_cum - prev_cum| <= price_e6`.
pub fn validate_funding_step(
    prev_cum_funding_e6: i64,
    new_cum_funding_e6: i64,
    price_e6: u64,
) -> (res: Result<(), LogicError>)
    requires
        0 < price_e6 && price_e6 <= MAX_PRICE_E6,
    ensures
        res.is_ok() <==> (
            -((price_e6 as int)) <= (new_cum_funding_e6 as int) - (prev_cum_funding_e6 as int)
                && (new_cum_funding_e6 as int) - (prev_cum_funding_e6 as int) <= (price_e6 as int)
        ),
{
    let diff = (new_cum_funding_e6 as i128) - (prev_cum_funding_e6 as i128);
    let max_step = price_e6 as i128;
    if diff < -max_step || diff > max_step {
        return Err(LogicError::InvalidMarketParams);
    }
    Ok(())
}

#[cfg(verus_only)]
pub open spec fn effective_spot_liq_bonus_bps_spec(coll: MarketParams, debt: MarketParams) -> int {
    let cand = if coll.liq_bonus_bps > 0 {
        coll.liq_bonus_bps as int
    } else {
        debt.liq_bonus_bps as int
    };
    if coll.maint_asset_weight_bps == 0 {
        cand
    } else if (coll.maint_asset_weight_bps as int) * ((BPS_DENOM as int) + cand)
        <= (debt.maint_liab_weight_bps as int) * (BPS_DENOM as int)
    {
        cand
    } else {
        let max_total = ((debt.maint_liab_weight_bps as int) * (BPS_DENOM as int))
            / (coll.maint_asset_weight_bps as int);
        let capped = if max_total > (BPS_DENOM as int) {
            max_total - (BPS_DENOM as int)
        } else {
            0
        };
        if capped > (MAX_LIQ_BONUS_BPS as int) {
            MAX_LIQ_BONUS_BPS as int
        } else {
            capped
        }
    }
}

/// Compute a cross-market-safe spot liquidation bonus so seizing `coll` to repay `debt`
/// unconditionally satisfies `coll.maint_asset_w * (10_000 + bonus) <= debt.maint_liab_w * 10_000`.
pub fn effective_spot_liq_bonus_bps(coll: MarketParams, debt: MarketParams) -> (bonus: u16)
    requires
        market_params_valid(coll),
        market_params_valid(debt),
    ensures
        bonus <= MAX_LIQ_BONUS_BPS,
        bonus as int == effective_spot_liq_bonus_bps_spec(coll, debt),
        (coll.maint_asset_weight_bps as int) * ((BPS_DENOM as int) + (bonus as int))
            <= (debt.maint_liab_weight_bps as int) * (BPS_DENOM as int),
{
    let cand = if coll.liq_bonus_bps > 0 {
        coll.liq_bonus_bps
    } else {
        debt.liq_bonus_bps
    };
    if coll.maint_asset_weight_bps == 0 {
        return cand;
    }
    proof {
        assert((coll.maint_asset_weight_bps as u64) * (BPS_DENOM + (cand as u64))
            <= (BPS_DENOM as u64) * (BPS_DENOM + (MAX_LIQ_BONUS_BPS as u64))) by (nonlinear_arith)
            requires
                coll.maint_asset_weight_bps <= BPS_DENOM as u16,
                cand <= MAX_LIQ_BONUS_BPS;
    }
    let lhs = (coll.maint_asset_weight_bps as u64) * (BPS_DENOM + (cand as u64));
    let rhs = (debt.maint_liab_weight_bps as u64) * BPS_DENOM;
    if lhs <= rhs {
        cand
    } else {
        let max_total = rhs / (coll.maint_asset_weight_bps as u64);
        let capped = if max_total > BPS_DENOM {
            max_total - BPS_DENOM
        } else {
            0
        };
        let bonus = if capped > (MAX_LIQ_BONUS_BPS as u64) {
            MAX_LIQ_BONUS_BPS
        } else {
            capped as u16
        };
        proof {
            assert((coll.maint_asset_weight_bps as int) * ((BPS_DENOM as int) + (bonus as int))
                <= (debt.maint_liab_weight_bps as int) * (BPS_DENOM as int)) by (nonlinear_arith)
                requires
                    coll.maint_asset_weight_bps > 0,
                    rhs == (debt.maint_liab_weight_bps as u64) * BPS_DENOM,
                    max_total == rhs / (coll.maint_asset_weight_bps as u64),
                    capped == if max_total > BPS_DENOM { max_total - BPS_DENOM } else { 0 },
                    bonus as int <= capped as int,
                    (coll.maint_asset_weight_bps as int) <= (BPS_DENOM as int),
                    (BPS_DENOM as int) <= (debt.maint_liab_weight_bps as int);
        }
        bonus
    }
}

/// Compute a perp liquidation bonus capped by the market's maintenance margin (`10_000 - maint_asset_w`).
pub fn effective_perp_liq_bonus_bps(p: MarketParams) -> (bonus: u16)
    requires
        market_params_valid(p),
    ensures
        bonus <= p.liq_bonus_bps,
        (bonus as int) <= (BPS_DENOM as int) - (p.maint_asset_weight_bps as int),
{
    let maint_margin = (BPS_DENOM as u16) - p.maint_asset_weight_bps;
    if p.liq_bonus_bps <= maint_margin {
        p.liq_bonus_bps
    } else {
        maint_margin
    }
}

/// Enforce that `trade_price_e6` lies within `±MAX_ORACLE_BAND_BPS` (5%) of `oracle_price_e6`.
pub fn check_price_band(trade_price_e6: u64, oracle_price_e6: u64) -> (res: Result<(), LogicError>)
    requires
        0 < oracle_price_e6 && oracle_price_e6 <= MAX_PRICE_E6,
    ensures
        res.is_ok() <==> (
            trade_price_e6 > 0
                && (trade_price_e6 as int) * (BPS_DENOM as int)
                    >= (oracle_price_e6 as int) * ((BPS_DENOM - MAX_ORACLE_BAND_BPS) as int)
                && (trade_price_e6 as int) * (BPS_DENOM as int)
                    <= (oracle_price_e6 as int) * ((BPS_DENOM + MAX_ORACLE_BAND_BPS) as int)
        ),
        res.is_ok() ==> trade_price_e6 <= MAX_PRICE_E6 * 2,
{
    if trade_price_e6 == 0 {
        return Err(LogicError::PriceOutOfBand);
    }
    let lo_bps = (BPS_DENOM - MAX_ORACLE_BAND_BPS) as u128;
    let hi_bps = (BPS_DENOM + MAX_ORACLE_BAND_BPS) as u128;
    let op = oracle_price_e6 as u128;
    let tp = trade_price_e6 as u128;
    proof {
        assert(tp * (BPS_DENOM as u128) <= u128::MAX
            && op * lo_bps <= u128::MAX
            && op * hi_bps <= u128::MAX)
            by (nonlinear_arith)
            requires
                tp <= u64::MAX as u128,
                op <= MAX_PRICE_E6 as u128,
                lo_bps == 9_500u128,
                hi_bps == 10_500u128;
    }
    let scaled = tp * (BPS_DENOM as u128);
    let lo = op * lo_bps;
    let hi = op * hi_bps;
    if scaled < lo || scaled > hi {
        return Err(LogicError::PriceOutOfBand);
    }
    Ok(())
}

/// Compute conservative spot position health contribution (`init_e6 <= maint_e6 <= equity_e6` ALWAYS).
pub fn spot_health_contribution(balance: i64, p: MarketParams) -> (h: PositionHealth)
    requires
        market_params_valid(p),
    ensures
        h.init_e6 <= h.maint_e6,
        h.maint_e6 <= h.equity_e6,
        h.maint_e6 as int == spot_maint_e6_spec(balance as int, p),
        -SAFE_I128_BOUND <= h.maint_e6 && h.maint_e6 <= SAFE_I128_BOUND,
        h.notional_e6 >= 0,
        balance == 0 ==> (h.init_e6 == 0 && h.maint_e6 == 0 && h.equity_e6 == 0 && h.notional_e6 == 0),
        balance > 0 ==> (h.init_e6 >= 0 && h.maint_e6 >= 0 && h.equity_e6 >= 0 && h.notional_e6 == 0),
        balance < 0 ==> (h.init_e6 <= 0 && h.maint_e6 <= 0 && h.equity_e6 <= 0),
{
    if balance == 0 {
        return PositionHealth {
            init_e6: 0,
            maint_e6: 0,
            equity_e6: 0,
            notional_e6: 0,
        };
    }
    let bal = balance as i128;
    let price = p.price_e6 as i128;
    proof {
        assert(-10_000_000_000_000_000_000_000_000_000_000i128 <= bal * price
            && bal * price <= 10_000_000_000_000_000_000_000_000_000_000i128
            && (bal > 0 ==> bal * price > 0)
            && (bal < 0 ==> bal * price < 0)) by (nonlinear_arith)
            requires
                i64::MIN as i128 <= bal <= i64::MAX as i128,
                0 < price <= MAX_PRICE_E6 as i128;
    }
    let raw_val = bal * price;
    let equity_e6 = div_floor_i128(raw_val, PRICE_SCALE as i128);
    if balance > 0 {
        let init_w = p.init_asset_weight_bps as i128;
        let maint_w = p.maint_asset_weight_bps as i128;
        proof {
            assert(0 <= raw_val * init_w
                && raw_val * init_w <= raw_val * maint_w
                && raw_val * maint_w <= raw_val * (BPS_DENOM as i128)
                && raw_val * maint_w <= SAFE_I128_BOUND) by (nonlinear_arith)
                requires
                    0 < raw_val <= 10_000_000_000_000_000_000_000_000_000_000i128,
                    0 <= init_w <= maint_w <= BPS_DENOM as i128;
        }
        let init_num = raw_val * init_w;
        let maint_num = raw_val * maint_w;
        let init_e6 = div_floor_i128(init_num, WEIGHT_PRICE_SCALE);
        let maint_e6 = div_floor_i128(maint_num, WEIGHT_PRICE_SCALE);
        proof {
            lemma_floor_div_monotone(0, init_num as int, WEIGHT_PRICE_SCALE as int);
            lemma_floor_div_monotone(init_num as int, maint_num as int, WEIGHT_PRICE_SCALE as int);
            lemma_floor_div_monotone(
                maint_num as int,
                (raw_val as int) * (BPS_DENOM as int),
                WEIGHT_PRICE_SCALE as int,
            );
            lemma_floor_div_scale(raw_val as int, PRICE_SCALE as int, BPS_DENOM as int);
            lemma_floor_div_monotone(0, raw_val as int, PRICE_SCALE as int);
        }
        PositionHealth {
            init_e6,
            maint_e6,
            equity_e6,
            notional_e6: 0,
        }
    } else {
        let init_w = p.init_liab_weight_bps as i128;
        let maint_w = p.maint_liab_weight_bps as i128;
        proof {
            assert(-SAFE_I128_BOUND <= raw_val * init_w
                && raw_val * init_w <= raw_val * maint_w
                && raw_val * maint_w <= raw_val * (BPS_DENOM as i128)
                && raw_val * maint_w < 0) by (nonlinear_arith)
                requires
                    -10_000_000_000_000_000_000_000_000_000_000i128 <= raw_val < 0,
                    BPS_DENOM as i128 <= maint_w <= init_w <= MAX_LIAB_WEIGHT_BPS as i128;
        }
        let init_num = raw_val * init_w;
        let maint_num = raw_val * maint_w;
        let init_e6 = div_floor_i128(init_num, WEIGHT_PRICE_SCALE);
        let maint_e6 = div_floor_i128(maint_num, WEIGHT_PRICE_SCALE);
        let neg_raw = -raw_val;
        let notional_e6 = div_ceil_i128(neg_raw, PRICE_SCALE as i128);
        proof {
            lemma_floor_div_monotone(init_num as int, maint_num as int, WEIGHT_PRICE_SCALE as int);
            lemma_floor_div_monotone(
                maint_num as int,
                (raw_val as int) * (BPS_DENOM as int),
                WEIGHT_PRICE_SCALE as int,
            );
            lemma_floor_div_scale(raw_val as int, PRICE_SCALE as int, BPS_DENOM as int);
            lemma_floor_div_monotone(maint_num as int, 0, WEIGHT_PRICE_SCALE as int);
            lemma_floor_div_monotone(raw_val as int, 0, PRICE_SCALE as int);
            lemma_ceil_div_monotone(0, neg_raw as int, PRICE_SCALE as int);
        }
        PositionHealth {
            init_e6,
            maint_e6,
            equity_e6,
            notional_e6,
        }
    }
}

/// Compute funding delta to add to `quote_entry_e6`:
/// `floor(-base_size * (cum_funding_e6 - last_cum_funding_e6) / 1e6)`.
///
/// Payers round up (`ceil` paid) and receivers round down (`floor` received),
/// guaranteeing `funding_delta(long) + funding_delta(short) <= 0`.
pub fn perp_funding_delta_i128(
    base_size: i64,
    cum_funding_e6: i64,
    last_cum_funding_e6: i64,
) -> (delta: i128)
    requires
        -MAX_CUM_FUNDING_E6 <= cum_funding_e6 && cum_funding_e6 <= MAX_CUM_FUNDING_E6,
        -MAX_CUM_FUNDING_E6 <= last_cum_funding_e6 && last_cum_funding_e6 <= MAX_CUM_FUNDING_E6,
    ensures
        delta as int == floor_div_spec(
            -((base_size as int) * ((cum_funding_e6 as int) - (last_cum_funding_e6 as int))),
            PRICE_SCALE as int,
        ),
        -SAFE_HEALTH_BOUND <= delta && delta <= SAFE_HEALTH_BOUND,
        base_size == 0 ==> delta == 0,
        cum_funding_e6 == last_cum_funding_e6 ==> delta == 0,
{
    if base_size == 0 || cum_funding_e6 == last_cum_funding_e6 {
        proof {
            assert(-((base_size as int) * ((cum_funding_e6 as int) - (last_cum_funding_e6 as int))) == 0)
                by (nonlinear_arith)
                requires
                    base_size == 0 || cum_funding_e6 == last_cum_funding_e6;
            assert(floor_div_spec(0, PRICE_SCALE as int) == 0);
        }
        return 0;
    }
    let df = (cum_funding_e6 as i128) - (last_cum_funding_e6 as i128);
    let b = base_size as i128;
    proof {
        assert(-100_000_000_000_000_000_000_000_000_000_000i128 <= -(b * df)
            && -(b * df) <= 100_000_000_000_000_000_000_000_000_000_000i128) by (nonlinear_arith)
            requires
                i64::MIN as i128 <= b <= i64::MAX as i128,
                -2 * (MAX_CUM_FUNDING_E6 as i128) <= df <= 2 * (MAX_CUM_FUNDING_E6 as i128);
    }
    let neg_num = -(b * df);
    let delta = div_floor_i128(neg_num, PRICE_SCALE as i128);
    proof {
        assert(-SAFE_HEALTH_BOUND <= delta && delta <= SAFE_HEALTH_BOUND) by (nonlinear_arith)
            requires
                -100_000_000_000_000_000_000_000_000_000_000i128 <= neg_num
                    <= 100_000_000_000_000_000_000_000_000_000_000i128,
                (delta as int) * (PRICE_SCALE as int) <= neg_num as int,
                (neg_num as int) < ((delta as int) + 1) * (PRICE_SCALE as int);
    }
    delta
}

/// Settle accrued perp funding into `quote_entry_e6` and advance `last_cum_funding_e6`.
pub fn settle_perp_funding(
    pos: PerpState,
    cum_funding_e6: i64,
) -> (res: Result<PerpState, LogicError>)
    requires
        -MAX_CUM_FUNDING_E6 <= cum_funding_e6 && cum_funding_e6 <= MAX_CUM_FUNDING_E6,
        -MAX_CUM_FUNDING_E6 <= pos.last_cum_funding_e6 && pos.last_cum_funding_e6 <= MAX_CUM_FUNDING_E6,
    ensures
        match res {
            Ok(next) => {
                &&& next.base_size == pos.base_size
                &&& next.last_cum_funding_e6 == cum_funding_e6
                &&& next.quote_entry_e6 as int == (pos.quote_entry_e6 as int)
                    + floor_div_spec(
                        -((pos.base_size as int) * ((cum_funding_e6 as int) - (pos.last_cum_funding_e6 as int))),
                        PRICE_SCALE as int,
                    )
            },
            Err(LogicError::Overflow) => true,
            Err(_) => false,
        },
{
    let delta = perp_funding_delta_i128(pos.base_size, cum_funding_e6, pos.last_cum_funding_e6);
    let next_q128 = (pos.quote_entry_e6 as i128) + delta;
    if next_q128 < (i64::MIN as i128) || next_q128 > (i64::MAX as i128) {
        return Err(LogicError::Overflow);
    }
    Ok(PerpState {
        base_size: pos.base_size,
        quote_entry_e6: next_q128 as i64,
        last_cum_funding_e6: cum_funding_e6,
    })
}

/// Exact mark-to-market perpetual PnL: `floor(base_size * price_e6 / 1e6) + quote_entry_e6`.
pub fn perp_mark_pnl(base_size: i64, quote_entry_e6: i64, price_e6: u64) -> (pnl: i128)
    requires
        0 < price_e6 && price_e6 <= MAX_PRICE_E6,
    ensures
        pnl as int == mark_pnl_spec(base_size as int, quote_entry_e6 as int, price_e6 as int),
        -SAFE_HEALTH_BOUND <= pnl && pnl <= SAFE_HEALTH_BOUND,
{
    let b = base_size as i128;
    let p = price_e6 as i128;
    proof {
        assert(-10_000_000_000_000_000_000_000_000_000_000i128 <= b * p
            && b * p <= 10_000_000_000_000_000_000_000_000_000_000i128) by (nonlinear_arith)
            requires
                i64::MIN as i128 <= b <= i64::MAX as i128,
                0 < p <= MAX_PRICE_E6 as i128;
    }
    let mark = div_floor_i128(b * p, PRICE_SCALE as i128);
    proof {
        assert(-10_000_000_000_000_000_000_000_000_000i128 <= mark
            && mark <= 10_000_000_000_000_000_000_000_000_000i128) by (nonlinear_arith)
            requires
                -10_000_000_000_000_000_000_000_000_000_000i128 <= b * p
                    <= 10_000_000_000_000_000_000_000_000_000_000i128,
                (mark as int) * (PRICE_SCALE as int) <= (b * p) as int,
                ((b * p) as int) < ((mark as int) + 1) * (PRICE_SCALE as int);
    }
    mark + (quote_entry_e6 as i128)
}

/// Compute conservative perp position health contribution (`init_e6 <= maint_e6 <= 0`,
/// `maint_e6 <= equity_e6` ALWAYS).
///
/// Applies Drift-style 0% initial collateral weight on unsettled positive perp PnL
/// (`init_pnl = min(pnl, 0)`) and clamps `maint_e6 = min(pnl - maint_req, 0)` so winning open
/// perps still offset their own maintenance margin without shielding underwater spot borrows
/// until `SettlePnl` / `SettleFlatPerp` realizes backed PnL into `spots[QUOTE]`.
pub fn perp_health_contribution(
    pos: PerpState,
    p: MarketParams,
    cum_funding_e6: i64,
) -> (h: PositionHealth)
    requires
        market_params_valid(p),
        -MAX_CUM_FUNDING_E6 <= cum_funding_e6 && cum_funding_e6 <= MAX_CUM_FUNDING_E6,
        -MAX_CUM_FUNDING_E6 <= pos.last_cum_funding_e6 && pos.last_cum_funding_e6 <= MAX_CUM_FUNDING_E6,
    ensures
        h.init_e6 <= h.maint_e6,
        h.maint_e6 <= 0,
        h.maint_e6 <= h.equity_e6,
        h.init_e6 <= 0,
        h.notional_e6 >= 0,
{
    let funding = perp_funding_delta_i128(pos.base_size, cum_funding_e6, pos.last_cum_funding_e6);
    let mark_pnl = perp_mark_pnl(pos.base_size, pos.quote_entry_e6, p.price_e6);
    let pnl = mark_pnl + funding;

    let base = pos.base_size as i128;
    let price = p.price_e6 as i128;
    let abs_base = if base >= 0 { base } else { -base };
    proof {
        assert(0 <= abs_base * price
            && abs_base * price <= 10_000_000_000_000_000_000_000_000_000_000i128) by (nonlinear_arith)
            requires
                0 <= abs_base <= -(i64::MIN as i128),
                0 < price <= MAX_PRICE_E6 as i128;
    }
    let abs_val = abs_base * price;
    let notional_e6 = div_ceil_i128(abs_val, PRICE_SCALE as i128);

    let init_margin_bps = ((BPS_DENOM as u16) - p.init_asset_weight_bps) as i128;
    let maint_margin_bps = ((BPS_DENOM as u16) - p.maint_asset_weight_bps) as i128;
    proof {
        assert(0 <= abs_val * maint_margin_bps
            && abs_val * maint_margin_bps <= abs_val * init_margin_bps
            && abs_val * init_margin_bps <= SAFE_I128_BOUND) by (nonlinear_arith)
            requires
                0 <= abs_val <= 10_000_000_000_000_000_000_000_000_000_000i128,
                0 <= maint_margin_bps <= init_margin_bps <= BPS_DENOM as i128;
    }
    let init_req = div_ceil_i128(abs_val * init_margin_bps, WEIGHT_PRICE_SCALE);
    let maint_req = div_ceil_i128(abs_val * maint_margin_bps, WEIGHT_PRICE_SCALE);

    proof {
        lemma_ceil_div_monotone(0, (abs_val * maint_margin_bps) as int, WEIGHT_PRICE_SCALE as int);
        lemma_ceil_div_monotone(
            (abs_val * maint_margin_bps) as int,
            (abs_val * init_margin_bps) as int,
            WEIGHT_PRICE_SCALE as int,
        );
        lemma_ceil_div_monotone(0, abs_val as int, PRICE_SCALE as int);
    }

    let init_pnl = if pnl < 0 { pnl } else { 0 };
    let raw_maint = pnl - maint_req;
    let maint_e6 = if raw_maint < 0 { raw_maint } else { 0 };
    PositionHealth {
        init_e6: init_pnl - init_req,
        maint_e6,
        equity_e6: pnl,
        notional_e6,
    }
}

/// Inductive health accumulator step preserving `init_health_e6 <= maint_health_e6 <= equity_e6`.
pub fn accumulate_health(
    acc: HealthTotals,
    delta: PositionHealth,
    marks_positive_collateral: bool,
) -> (res: Result<HealthTotals, LogicError>)
    requires
        health_inv(acc),
        delta.init_e6 <= delta.maint_e6,
        delta.maint_e6 <= delta.equity_e6,
        delta.notional_e6 >= 0,
    ensures
        match res {
            Ok(next) => {
                &&& health_inv(next)
                &&& next.init_health_e6 == acc.init_health_e6 + delta.init_e6
                &&& next.maint_health_e6 == acc.maint_health_e6 + delta.maint_e6
                &&& next.equity_e6 == acc.equity_e6 + delta.equity_e6
                &&& next.notional_e6 == acc.notional_e6 + delta.notional_e6
                &&& next.has_positive_collateral
                    == (acc.has_positive_collateral || marks_positive_collateral)
            },
            Err(LogicError::Overflow) => true,
            Err(_) => false,
        },
{
    let init_health_e6 = acc
        .init_health_e6
        .checked_add(delta.init_e6)
        .ok_or(LogicError::Overflow)?;
    let maint_health_e6 = acc
        .maint_health_e6
        .checked_add(delta.maint_e6)
        .ok_or(LogicError::Overflow)?;
    let equity_e6 = acc
        .equity_e6
        .checked_add(delta.equity_e6)
        .ok_or(LogicError::Overflow)?;
    let notional_e6 = acc
        .notional_e6
        .checked_add(delta.notional_e6)
        .ok_or(LogicError::Overflow)?;
    Ok(HealthTotals {
        init_health_e6,
        maint_health_e6,
        equity_e6,
        notional_e6,
        has_positive_collateral: acc.has_positive_collateral || marks_positive_collateral,
    })
}

/// Check user-configured leverage cap: `equity * 10_000 >= notional * max_margin_ratio_bps`.
pub fn check_leverage_cap(
    equity_e6: i128,
    notional_e6: i128,
    max_margin_ratio_bps: u16,
) -> (ok: bool)
    requires
        -SAFE_HEALTH_BOUND <= equity_e6 && equity_e6 <= SAFE_HEALTH_BOUND,
        0 <= notional_e6 && notional_e6 <= SAFE_HEALTH_BOUND,
        max_margin_ratio_bps <= BPS_DENOM as u16,
    ensures
        ok <==> (
            max_margin_ratio_bps == 0
                || notional_e6 == 0
                || (equity_e6 >= 0
                    && (equity_e6 as int) * (BPS_DENOM as int)
                        >= (notional_e6 as int) * (max_margin_ratio_bps as int))
        ),
{
    if max_margin_ratio_bps == 0 || notional_e6 == 0 {
        return true;
    }
    if equity_e6 < 0 {
        return false;
    }
    proof {
        assert(0 <= equity_e6 * (BPS_DENOM as i128)
            && equity_e6 * (BPS_DENOM as i128) <= SAFE_HEALTH_BOUND * (BPS_DENOM as i128)
            && 0 <= notional_e6 * (max_margin_ratio_bps as i128)
            && notional_e6 * (max_margin_ratio_bps as i128)
                <= SAFE_HEALTH_BOUND * (BPS_DENOM as i128)) by (nonlinear_arith)
            requires
                0 <= equity_e6 <= SAFE_HEALTH_BOUND,
                0 < notional_e6 <= SAFE_HEALTH_BOUND,
                0 < max_margin_ratio_bps <= BPS_DENOM as u16;
    }
    let Some(lhs) = equity_e6.checked_mul(BPS_DENOM as i128) else {
        return false;
    };
    let Some(rhs) = notional_e6.checked_mul(max_margin_ratio_bps as i128) else {
        return false;
    };
    lhs >= rhs
}

/// True iff moving from `old_base` to `new_base` strictly reduces `|base|` without crossing zero.
pub fn is_perp_reducing(old_base: i64, new_base: i64) -> (ok: bool)
    ensures
        ok <==> (
            (old_base > 0 && 0 <= new_base && new_base < old_base)
                || (old_base < 0 && old_base < new_base && new_base <= 0)
        ),
{
    (old_base > 0 && new_base >= 0 && new_base < old_base)
        || (old_base < 0 && new_base > old_base && new_base <= 0)
}

/// Exemption check for an ALREADY distressed account (`init_health < 0` or already violating
/// `max_margin_ratio_bps`) closing a perpetual position: must strictly reduce `|base|`,
/// improve/preserve both `init` and `maint` health, AND keep `new_h.maint_health_e6 >= 0`
/// or non-decreasing `equity_e6` (so 0%-weight spot tokens cannot mask off-oracle quote bleeds).
pub fn is_risk_reducing_trade_allowed(
    old_h: HealthTotals,
    new_h: HealthTotals,
    old_base: i64,
    new_base: i64,
    max_margin_ratio_bps: u16,
) -> (ok: bool)
    requires
        -SAFE_HEALTH_BOUND <= old_h.equity_e6 && old_h.equity_e6 <= SAFE_HEALTH_BOUND,
        0 <= old_h.notional_e6 && old_h.notional_e6 <= SAFE_HEALTH_BOUND,
        max_margin_ratio_bps <= BPS_DENOM as u16,
    ensures
        ok <==> (
            (old_h.init_health_e6 < 0
                || !(max_margin_ratio_bps == 0
                    || old_h.notional_e6 == 0
                    || (old_h.equity_e6 >= 0
                        && (old_h.equity_e6 as int) * (BPS_DENOM as int)
                            >= (old_h.notional_e6 as int) * (max_margin_ratio_bps as int))))
            && ((old_base > 0 && 0 <= new_base && new_base < old_base)
                || (old_base < 0 && old_base < new_base && new_base <= 0))
            && new_h.init_health_e6 >= old_h.init_health_e6
            && new_h.maint_health_e6 >= old_h.maint_health_e6
            && (new_h.maint_health_e6 >= 0 || new_h.equity_e6 >= old_h.equity_e6)
        ),
{
    let was_distressed = old_h.init_health_e6 < 0
        || !check_leverage_cap(old_h.equity_e6, old_h.notional_e6, max_margin_ratio_bps);
    was_distressed
        && is_perp_reducing(old_base, new_base)
        && new_h.init_health_e6 >= old_h.init_health_e6
        && new_h.maint_health_e6 >= old_h.maint_health_e6
        && (new_h.maint_health_e6 >= 0 || new_h.equity_e6 >= old_h.equity_e6)
}

/// Deposit `amount` into a spot position and market vault, preserving `Δbalance == Δnet_balance`.
pub fn apply_deposit(
    old_balance: i64,
    old_net_balance: u64,
    amount: u64,
) -> (res: Result<(i64, u64), LogicError>)
    ensures
        match res {
            Ok((new_bal, new_net)) => {
                &&& amount > 0
                &&& (new_bal as int) - (old_balance as int) == amount as int
                &&& (new_net as int) - (old_net_balance as int) == amount as int
            },
            Err(LogicError::ZeroAmount) => amount == 0,
            Err(LogicError::Overflow) => amount > 0,
            Err(_) => false,
        },
{
    if amount == 0 {
        return Err(LogicError::ZeroAmount);
    }
    let new_bal_128 = (old_balance as i128) + (amount as i128);
    if new_bal_128 > (i64::MAX as i128) {
        return Err(LogicError::Overflow);
    }
    let new_net = old_net_balance
        .checked_add(amount)
        .ok_or(LogicError::Overflow)?;
    Ok((new_bal_128 as i64, new_net))
}

/// Withdraw `amount` from a spot position and market vault, preserving `Δbalance == Δnet_balance`.
pub fn apply_withdraw(
    old_balance: i64,
    old_net_balance: u64,
    amount: u64,
    reduce_only: bool,
) -> (res: Result<(i64, u64), LogicError>)
    ensures
        match res {
            Ok((new_bal, new_net)) => {
                &&& !reduce_only
                &&& amount > 0
                &&& old_net_balance >= amount
                &&& (old_balance as int) - (new_bal as int) == amount as int
                &&& (old_net_balance as int) - (new_net as int) == amount as int
            },
            Err(LogicError::ReduceOnlyViolation) => reduce_only,
            Err(LogicError::ZeroAmount) => !reduce_only && amount == 0,
            Err(LogicError::InsufficientVaultLiquidity) => {
                !reduce_only && amount > 0 && old_net_balance < amount
            },
            Err(LogicError::Overflow) => !reduce_only && amount > 0 && old_net_balance >= amount,
            Err(_) => false,
        },
{
    if reduce_only {
        return Err(LogicError::ReduceOnlyViolation);
    }
    if amount == 0 {
        return Err(LogicError::ZeroAmount);
    }
    if old_net_balance < amount {
        return Err(LogicError::InsufficientVaultLiquidity);
    }
    let new_bal_128 = (old_balance as i128) - (amount as i128);
    if new_bal_128 < (i64::MIN as i128) {
        return Err(LogicError::Overflow);
    }
    Ok((new_bal_128 as i64, old_net_balance - amount))
}

/// Execute a bilateral zero-sum perpetual trade between `long` (buyer) and `short` (seller).
///
/// Both positions must have funding settled to `cum_funding_e6` prior to calling.
pub fn apply_trade_perp_pair(
    long_pos: PerpState,
    short_pos: PerpState,
    base_qty: u64,
    trade_price_e6: u64,
    oracle_price_e6: u64,
    long_reduce_only: bool,
    short_reduce_only: bool,
) -> (res: Result<(PerpState, PerpState), LogicError>)
    requires
        0 < oracle_price_e6 && oracle_price_e6 <= MAX_PRICE_E6,
        long_pos.last_cum_funding_e6 == short_pos.last_cum_funding_e6,
    ensures
        match res {
            Ok((next_long, next_short)) => {
                &&& base_qty > 0
                &&& (next_long.base_size as int) + (next_short.base_size as int)
                    == (long_pos.base_size as int) + (short_pos.base_size as int)
                &&& (next_long.quote_entry_e6 as int) + (next_short.quote_entry_e6 as int)
                    == (long_pos.quote_entry_e6 as int) + (short_pos.quote_entry_e6 as int)
                &&& next_long.base_size as int == (long_pos.base_size as int) + (base_qty as int)
                &&& next_short.base_size as int == (short_pos.base_size as int) - (base_qty as int)
                &&& next_long.quote_entry_e6 < long_pos.quote_entry_e6
                &&& (!long_reduce_only || (long_pos.base_size < 0 && next_long.base_size <= 0))
                &&& (!short_reduce_only || (short_pos.base_size > 0 && next_short.base_size >= 0))
            },
            Err(_) => true,
        },
{
    if base_qty == 0 {
        return Err(LogicError::ZeroAmount);
    }
    check_price_band(trade_price_e6, oracle_price_e6)?;

    let qty_128 = base_qty as i128;
    let next_long_base_128 = (long_pos.base_size as i128) + qty_128;
    let next_short_base_128 = (short_pos.base_size as i128) - qty_128;
    if next_long_base_128 > (i64::MAX as i128) || next_short_base_128 < (i64::MIN as i128) {
        return Err(LogicError::Overflow);
    }
    let next_long_base = next_long_base_128 as i64;
    let next_short_base = next_short_base_128 as i64;

    if long_reduce_only && !is_perp_reducing(long_pos.base_size, next_long_base) {
        return Err(LogicError::ReduceOnlyViolation);
    }
    if short_reduce_only && !is_perp_reducing(short_pos.base_size, next_short_base) {
        return Err(LogicError::ReduceOnlyViolation);
    }

    let tp_128 = trade_price_e6 as i128;
    proof {
        assert(0 <= qty_128 * tp_128 && qty_128 * tp_128 <= SAFE_I128_BOUND) by (nonlinear_arith)
            requires
                0 < qty_128 <= u64::MAX as i128,
                0 < tp_128 <= (MAX_PRICE_E6 as i128) * 2;
    }
    let quote_delta_128 = div_floor_i128(qty_128 * tp_128, PRICE_SCALE as i128);
    if quote_delta_128 <= 0 {
        return Err(LogicError::ZeroAmount);
    }
    let next_long_quote_128 = (long_pos.quote_entry_e6 as i128) - quote_delta_128;
    let next_short_quote_128 = (short_pos.quote_entry_e6 as i128) + quote_delta_128;
    if next_long_quote_128 < (i64::MIN as i128)
        || next_long_quote_128 > (i64::MAX as i128)
        || next_short_quote_128 < (i64::MIN as i128)
        || next_short_quote_128 > (i64::MAX as i128)
    {
        return Err(LogicError::Overflow);
    }

    Ok((
        PerpState {
            base_size: next_long_base,
            quote_entry_e6: next_long_quote_128 as i64,
            last_cum_funding_e6: long_pos.last_cum_funding_e6,
        },
        PerpState {
            base_size: next_short_base,
            quote_entry_e6: next_short_quote_128 as i64,
            last_cum_funding_e6: short_pos.last_cum_funding_e6,
        },
    ))
}

/// Permissionlessly settle perpetual PnL between a losing and winning account.
///
/// Computes accrued funding in `i128` BEFORE applying `± settled_128` (avoiding premature
/// `i64` funding overflow), bounds settlement by `loser_backing_e6` (maintenance-weighted
/// collateral minus open perp margin), blocks any false drain of healthy longs, and leaves
/// both accounts' total equity (`perp_mark_pnl + spot_quote`) 100% invariant.
pub fn apply_settle_pnl_pair(
    loser_perp: PerpState,
    winner_perp: PerpState,
    loser_quote_spot: i64,
    winner_quote_spot: i64,
    loser_backing_e6: i128,
    oracle_price_e6: u64,
    cum_funding_e6: i64,
    max_amount: u64,
) -> (res: Result<(PerpState, PerpState, i64, i64, u64), LogicError>)
    requires
        0 < oracle_price_e6 && oracle_price_e6 <= MAX_PRICE_E6,
        -MAX_CUM_FUNDING_E6 <= cum_funding_e6 && cum_funding_e6 <= MAX_CUM_FUNDING_E6,
        -MAX_CUM_FUNDING_E6 <= loser_perp.last_cum_funding_e6
            && loser_perp.last_cum_funding_e6 <= MAX_CUM_FUNDING_E6,
        -MAX_CUM_FUNDING_E6 <= winner_perp.last_cum_funding_e6
            && winner_perp.last_cum_funding_e6 <= MAX_CUM_FUNDING_E6,
    ensures
        match res {
            Ok((next_loser, next_winner, next_loser_spot, next_winner_spot, settled)) => {
                let loser_pre_q = (loser_perp.quote_entry_e6 as int)
                    + floor_div_spec(
                        -((loser_perp.base_size as int)
                            * ((cum_funding_e6 as int) - (loser_perp.last_cum_funding_e6 as int))),
                        PRICE_SCALE as int,
                    );
                let winner_pre_q = (winner_perp.quote_entry_e6 as int)
                    + floor_div_spec(
                        -((winner_perp.base_size as int)
                            * ((cum_funding_e6 as int) - (winner_perp.last_cum_funding_e6 as int))),
                        PRICE_SCALE as int,
                    );
                let loser_pnl_before = mark_pnl_spec(loser_perp.base_size as int, loser_pre_q, oracle_price_e6 as int);
                let winner_pnl_before = mark_pnl_spec(winner_perp.base_size as int, winner_pre_q, oracle_price_e6 as int);
                let loser_pnl_after = mark_pnl_spec(next_loser.base_size as int, next_loser.quote_entry_e6 as int, oracle_price_e6 as int);
                let winner_pnl_after = mark_pnl_spec(next_winner.base_size as int, next_winner.quote_entry_e6 as int, oracle_price_e6 as int);

                &&& loser_pnl_before < 0
                &&& winner_pnl_before > 0
                &&& loser_backing_e6 > 0
                &&& 0 < settled && settled <= max_amount
                &&& (settled as int) <= -loser_pnl_before
                &&& (settled as int) <= winner_pnl_before
                &&& (settled as int) <= (loser_backing_e6 as int)
                &&& next_loser.base_size == loser_perp.base_size
                &&& next_winner.base_size == winner_perp.base_size
                &&& (next_loser.quote_entry_e6 as int) + (next_winner.quote_entry_e6 as int)
                    == loser_pre_q + winner_pre_q
                &&& (next_loser_spot as int) + (next_winner_spot as int)
                    == (loser_quote_spot as int) + (winner_quote_spot as int)
                &&& loser_pnl_after + (next_loser_spot as int)
                    == loser_pnl_before + (loser_quote_spot as int)
                &&& winner_pnl_after + (next_winner_spot as int)
                    == winner_pnl_before + (winner_quote_spot as int)
                &&& loser_pnl_after <= 0
                &&& winner_pnl_after >= 0
            },
            Err(_) => true,
        },
{
    if max_amount == 0 {
        return Err(LogicError::ZeroAmount);
    }
    if loser_backing_e6 <= 0 {
        return Err(LogicError::NothingToSettle);
    }

    let loser_df = perp_funding_delta_i128(
        loser_perp.base_size,
        cum_funding_e6,
        loser_perp.last_cum_funding_e6,
    );
    let winner_df = perp_funding_delta_i128(
        winner_perp.base_size,
        cum_funding_e6,
        winner_perp.last_cum_funding_e6,
    );
    let loser_pre_q = (loser_perp.quote_entry_e6 as i128) + loser_df;
    let winner_pre_q = (winner_perp.quote_entry_e6 as i128) + winner_df;

    let loser_pnl = perp_mark_pnl(loser_perp.base_size, loser_perp.quote_entry_e6, oracle_price_e6)
        + loser_df;
    let winner_pnl =
        perp_mark_pnl(winner_perp.base_size, winner_perp.quote_entry_e6, oracle_price_e6)
            + winner_df;
    if loser_pnl >= 0 || winner_pnl <= 0 {
        return Err(LogicError::NothingToSettle);
    }

    let loser_loss = -loser_pnl;
    let avail_pair = if loser_loss < winner_pnl {
        loser_loss
    } else {
        winner_pnl
    };
    let avail = if avail_pair < loser_backing_e6 {
        avail_pair
    } else {
        loser_backing_e6
    };
    let max_128 = max_amount as i128;
    let settled_128 = if avail < max_128 { avail } else { max_128 };
    let settled = settled_128 as u64;

    let next_loser_q_128 = loser_pre_q + settled_128;
    let next_winner_q_128 = winner_pre_q - settled_128;
    let next_loser_spot_128 = (loser_quote_spot as i128) - settled_128;
    let next_winner_spot_128 = (winner_quote_spot as i128) + settled_128;

    if next_loser_q_128 < (i64::MIN as i128)
        || next_loser_q_128 > (i64::MAX as i128)
        || next_winner_q_128 < (i64::MIN as i128)
        || next_winner_q_128 > (i64::MAX as i128)
        || next_loser_spot_128 < (i64::MIN as i128)
        || next_winner_spot_128 > (i64::MAX as i128)
    {
        return Err(LogicError::Overflow);
    }

    Ok((
        PerpState {
            base_size: loser_perp.base_size,
            quote_entry_e6: next_loser_q_128 as i64,
            last_cum_funding_e6: cum_funding_e6,
        },
        PerpState {
            base_size: winner_perp.base_size,
            quote_entry_e6: next_winner_q_128 as i64,
            last_cum_funding_e6: cum_funding_e6,
        },
        next_loser_spot_128 as i64,
        next_winner_spot_128 as i64,
        settled,
    ))
}

/// Flat-perp settlement (`base_size == 0 && quote_entry_e6 != 0`) against this market's
/// segregated quote surplus (`market_perp_surplus_e6`, bounded by global vault surplus
/// `quote_vault_bal - quote_net_balance`).
///
/// - When `pos.quote_entry_e6 < 0`: realizes `amt` (bounded by `max_debit_backing_e6` when `Some`,
///   `quote_net_balance`, and optional `amount_arg > 0`) into `spots[QUOTE] -= amt`,
///   `quote_net_balance -= amt`, and `market_perp_surplus_e6 += amt`.
/// - When `pos.quote_entry_e6 > 0` (`max_debit_backing_e6 == None`, owner-only): claims
///   `paid = min(claim, market_perp_surplus_e6, quote_vault_bal - quote_net_balance)`, enforcing
///   `paid >= amount_arg` (`min_payout`), `spots[QUOTE] += paid`, `quote_net_balance += paid`,
///   and `market_perp_surplus_e6 -= paid`.
///
/// Proves exact conservation (`next_market_surplus + next_net == old_market_surplus + old_net`),
/// vault solvency (`next_net <= quote_vault_bal`), and zero cross-market surplus leakage.
pub fn apply_flat_perp_self_settle(
    pos: PerpState,
    quote_spot_bal: i64,
    quote_net_balance: u64,
    quote_vault_bal: u64,
    market_perp_surplus_e6: u64,
    amount_arg: u64,
    max_debit_backing_e6: Option<i128>,
) -> (res: Result<(PerpState, i64, u64, u64, u64), LogicError>)
    requires
        quote_vault_bal >= quote_net_balance,
    ensures
        match res {
            Ok((next_perp, next_spot, next_net, next_market_surplus, amount)) => {
                &&& pos.base_size == 0
                &&& pos.quote_entry_e6 != 0
                &&& next_perp.base_size == 0
                &&& next_net <= quote_vault_bal
                &&& (next_market_surplus as int) + (next_net as int)
                    == (market_perp_surplus_e6 as int) + (quote_net_balance as int)
                &&& ((market_perp_surplus_e6 as int)
                    <= (quote_vault_bal as int) - (quote_net_balance as int)
                    ==> (next_market_surplus as int)
                        <= (quote_vault_bal as int) - (next_net as int))
                &&& (pos.quote_entry_e6 < 0 ==> (
                    0 < amount
                        && (amount as int) <= -(pos.quote_entry_e6 as int)
                        && (amount as int) <= (quote_net_balance as int)
                        && (amount_arg == 0 || amount <= amount_arg)
                        && (match max_debit_backing_e6 {
                            Some(backing) => backing > 0 && (amount as int) <= (backing as int),
                            None => true,
                        })
                        && (next_perp.quote_entry_e6 as int)
                            == (pos.quote_entry_e6 as int) + (amount as int)
                        && (next_perp.quote_entry_e6 as int) - (pos.quote_entry_e6 as int)
                            == (quote_net_balance as int) - (next_net as int)
                        && next_perp.quote_entry_e6 <= 0
                        && (next_spot as int) == (quote_spot_bal as int) - (amount as int)
                        && (next_net as int) == (quote_net_balance as int) - (amount as int)
                        && (next_market_surplus as int)
                            == (market_perp_surplus_e6 as int) + (amount as int)
                ))
                &&& (pos.quote_entry_e6 > 0 ==> (
                    max_debit_backing_e6.is_none()
                        && next_perp.quote_entry_e6 == 0
                        && (amount as int) >= (amount_arg as int)
                        && (amount as int) <= (pos.quote_entry_e6 as int)
                        && (amount as int) <= (market_perp_surplus_e6 as int)
                        && (amount as int) <= (quote_vault_bal as int) - (quote_net_balance as int)
                        && (next_spot as int) == (quote_spot_bal as int) + (amount as int)
                        && (next_net as int) == (quote_net_balance as int) + (amount as int)
                        && (next_market_surplus as int)
                            == (market_perp_surplus_e6 as int) - (amount as int)
                ))
            },
            Err(_) => true,
        },
{
    if pos.base_size != 0 || pos.quote_entry_e6 == 0 {
        return Err(LogicError::NothingToSettle);
    }
    if pos.quote_entry_e6 < 0 {
        let loss_128 = -(pos.quote_entry_e6 as i128);
        let arg_capped_128 = if amount_arg > 0 && (amount_arg as i128) < loss_128 {
            amount_arg as i128
        } else {
            loss_128
        };
        let amt_128 = match max_debit_backing_e6 {
            Some(backing) => {
                if backing <= 0 {
                    return Err(LogicError::NothingToSettle);
                }
                let backed_128 = if arg_capped_128 < backing {
                    arg_capped_128
                } else {
                    backing
                };
                let net_128 = quote_net_balance as i128;
                let final_128 = if backed_128 < net_128 {
                    backed_128
                } else {
                    net_128
                };
                if final_128 <= 0 {
                    return Err(LogicError::InsufficientVaultLiquidity);
                }
                final_128
            }
            None => {
                if (quote_net_balance as i128) < arg_capped_128 {
                    return Err(LogicError::InsufficientVaultLiquidity);
                }
                arg_capped_128
            }
        };
        let amt = amt_128 as u64;
        let next_market_surplus = market_perp_surplus_e6
            .checked_add(amt)
            .ok_or(LogicError::Overflow)?;
        let next_perp_q_128 = (pos.quote_entry_e6 as i128) + amt_128;
        let next_spot_128 = (quote_spot_bal as i128) - amt_128;
        if next_spot_128 < (i64::MIN as i128) {
            return Err(LogicError::Overflow);
        }
        Ok((
            PerpState {
                base_size: 0,
                quote_entry_e6: next_perp_q_128 as i64,
                last_cum_funding_e6: pos.last_cum_funding_e6,
            },
            next_spot_128 as i64,
            quote_net_balance - amt,
            next_market_surplus,
            amt,
        ))
    } else {
        if max_debit_backing_e6.is_some() {
            return Err(LogicError::NothingToSettle);
        }
        let claim = pos.quote_entry_e6 as u64;
        let global_surplus = quote_vault_bal - quote_net_balance;
        let avail = if market_perp_surplus_e6 < global_surplus {
            market_perp_surplus_e6
        } else {
            global_surplus
        };
        let paid = if claim < avail { claim } else { avail };
        if paid < amount_arg {
            return Err(LogicError::InsufficientVaultLiquidity);
        }
        let next_spot_128 = (quote_spot_bal as i128) + (paid as i128);
        if next_spot_128 > (i64::MAX as i128) {
            return Err(LogicError::Overflow);
        }
        Ok((
            PerpState {
                base_size: 0,
                quote_entry_e6: 0,
                last_cum_funding_e6: pos.last_cum_funding_e6,
            },
            next_spot_128 as i64,
            quote_net_balance + paid,
            market_perp_surplus_e6 - paid,
            paid,
        ))
    }
}

/// Absorb unbacked spot bad debt (`seize == 0`) from a bankrupt borrower with ZERO remaining
/// positive collateral (`!borrower_has_positive_collateral`).
pub fn apply_bankrupt_spot_pair(
    borrower_debt_bal: i64,
    liq_debt_bal: i64,
    max_repay: u64,
    borrower_has_positive_collateral: bool,
) -> (res: Result<(i64, i64, u64), LogicError>)
    ensures
        match res {
            Ok((b_debt, l_debt, repay)) => {
                &&& !borrower_has_positive_collateral
                &&& max_repay > 0
                &&& borrower_debt_bal < 0
                &&& 0 < repay && repay <= max_repay
                &&& (b_debt as int) == (borrower_debt_bal as int) + (repay as int)
                &&& b_debt <= 0
                &&& (b_debt as int) + (l_debt as int) == (borrower_debt_bal as int) + (liq_debt_bal as int)
            },
            Err(LogicError::CollateralRemaining) => borrower_has_positive_collateral,
            Err(_) => true,
        },
{
    if max_repay == 0 {
        return Err(LogicError::ZeroAmount);
    }
    if borrower_debt_bal >= 0 {
        return Err(LogicError::InvalidLiquidation);
    }
    if borrower_has_positive_collateral {
        return Err(LogicError::CollateralRemaining);
    }
    let debt_abs_128 = -(borrower_debt_bal as i128);
    let max_repay_128 = max_repay as i128;
    let repay_128 = if debt_abs_128 < max_repay_128 {
        debt_abs_128
    } else {
        max_repay_128
    };
    let next_b_debt_128 = (borrower_debt_bal as i128) + repay_128;
    let next_l_debt_128 = (liq_debt_bal as i128) - repay_128;
    if next_l_debt_128 < (i64::MIN as i128) {
        return Err(LogicError::Overflow);
    }
    Ok((next_b_debt_128 as i64, next_l_debt_128 as i64, repay_128 as u64))
}

/// Liquidate an underwater borrower's spot debt against positive collateral (`seize > 0`).
///
/// When `allow_convert_to_quote` is true (`debt_mid == QUOTE_MARKET_ID`), permits
/// `borrower_debt_bal <= 0` and converts `1` indivisible unit of `coll` at exact fair
/// `repay_for_one = ceil(coll_price * 10_000 / (debt_price * (10_000 + bonus_bps)))` whenever
/// `raw_seize == 0` (eliminating multi-debt dust deadlocks AND preventing `0%`-weight collateral
/// over-seizure). Proves exact conservation, exact fair-bonus bound, exact maintenance-weighted
/// value bound, AND exact rounded maintenance-health non-worsening.
pub fn apply_liquidate_spot_pair(
    borrower_debt_bal: i64,
    borrower_coll_bal: i64,
    liq_debt_bal: i64,
    liq_coll_bal: i64,
    debt_params: MarketParams,
    coll_params: MarketParams,
    max_repay: u64,
    allow_convert_to_quote: bool,
) -> (res: Result<(i64, i64, i64, i64, u64, u64), LogicError>)
    requires
        market_params_valid(debt_params),
        market_params_valid(coll_params),
    ensures
        match res {
            Ok((b_debt, b_coll, l_debt, l_coll, repay, seize)) => {
                let bonus_bps = effective_spot_liq_bonus_bps_spec(coll_params, debt_params);
                &&& max_repay > 0
                &&& (if allow_convert_to_quote {
                    borrower_debt_bal <= 0
                } else {
                    borrower_debt_bal < 0
                })
                &&& borrower_coll_bal > 0
                &&& 0 < repay && repay <= max_repay
                &&& seize > 0
                &&& (b_debt as int) == (borrower_debt_bal as int) + (repay as int)
                &&& (!allow_convert_to_quote ==> b_debt <= 0)
                &&& 0 <= b_coll && b_coll < borrower_coll_bal
                &&& (b_debt as int) + (l_debt as int) == (borrower_debt_bal as int) + (liq_debt_bal as int)
                &&& (b_coll as int) + (l_coll as int) == (borrower_coll_bal as int) + (liq_coll_bal as int)
                &&& (seize as int) * (coll_params.price_e6 as int) * (BPS_DENOM as int)
                    <= (repay as int) * (debt_params.price_e6 as int)
                        * ((BPS_DENOM as int) + bonus_bps)
                &&& (b_debt > 0 ==> (
                    (borrower_debt_bal == 0 ==> (repay as int) * (debt_params.price_e6 as int)
                        >= (seize as int) * (coll_params.price_e6 as int))
                    && ((repay as int) - (-(borrower_debt_bal as int)))
                        * (debt_params.price_e6 as int) * (BPS_DENOM as int)
                        + (-(borrower_debt_bal as int)) * (debt_params.price_e6 as int)
                            * ((BPS_DENOM as int) + bonus_bps)
                        >= (seize as int) * (coll_params.price_e6 as int) * (BPS_DENOM as int)
                ))
                &&& (seize as int) * (coll_params.price_e6 as int)
                    * (coll_params.maint_asset_weight_bps as int)
                    <= (repay as int) * (debt_params.price_e6 as int)
                        * (debt_params.maint_liab_weight_bps as int)
                &&& spot_maint_e6_spec(b_debt as int, debt_params)
                    + spot_maint_e6_spec(b_coll as int, coll_params)
                    >= spot_maint_e6_spec(borrower_debt_bal as int, debt_params)
                        + spot_maint_e6_spec(borrower_coll_bal as int, coll_params)
            },
            Err(_) => true,
        },
{
    if max_repay == 0 {
        return Err(LogicError::ZeroAmount);
    }
    if borrower_coll_bal <= 0 {
        return Err(LogicError::InvalidLiquidation);
    }
    if allow_convert_to_quote {
        if borrower_debt_bal > 0 {
            return Err(LogicError::InvalidLiquidation);
        }
    } else if borrower_debt_bal >= 0 {
        return Err(LogicError::InvalidLiquidation);
    }

    let debt_abs_128 = -(borrower_debt_bal as i128);
    let max_repay_128 = max_repay as i128;
    let capped_repay_128 = if debt_abs_128 < max_repay_128 {
        debt_abs_128
    } else {
        max_repay_128
    };

    let bonus_bps = effective_spot_liq_bonus_bps(coll_params, debt_params);
    let bonus_mul = (BPS_DENOM + (bonus_bps as u64)) as i128;
    let debt_price = debt_params.price_e6 as i128;
    let coll_price = coll_params.price_e6 as i128;
    let avail_coll = borrower_coll_bal as i128;

    proof {
        assert(0 < coll_price * (BPS_DENOM as i128)
            && coll_price * (BPS_DENOM as i128) <= SAFE_I128_BOUND
            && 0 < debt_price * (BPS_DENOM as i128)
            && debt_price * (BPS_DENOM as i128) <= SAFE_I128_BOUND
            && 0 < max_repay_128 * debt_price
            && max_repay_128 * debt_price <= SAFE_I128_BOUND
            && 0 < avail_coll * coll_price
            && avail_coll * coll_price <= SAFE_I128_BOUND
            && 0 <= capped_repay_128 * debt_price
            && capped_repay_128 * debt_price <= 10_000_000_000_000_000_000_000_000_000_000i128
            && 0 < debt_price * bonus_mul && debt_price * bonus_mul <= SAFE_I128_BOUND
            && 0 <= (capped_repay_128 * debt_price) * bonus_mul
            && (capped_repay_128 * debt_price) * bonus_mul <= SAFE_I128_BOUND
            && 0 < avail_coll * (coll_price * (BPS_DENOM as i128))
            && avail_coll * (coll_price * (BPS_DENOM as i128)) <= SAFE_I128_BOUND)
            by (nonlinear_arith)
            requires
                0 < max_repay_128 <= u64::MAX as i128,
                0 <= capped_repay_128 <= -(i64::MIN as i128),
                0 < avail_coll <= i64::MAX as i128,
                0 < debt_price <= MAX_PRICE_E6 as i128,
                0 < coll_price <= MAX_PRICE_E6 as i128,
                BPS_DENOM as i128 <= bonus_mul <= (BPS_DENOM + MAX_LIQ_BONUS_BPS as u64) as i128;
    }
    let denom = coll_price * (BPS_DENOM as i128);
    let repay_val = capped_repay_128 * debt_price;
    let raw_seize = div_floor_i128(repay_val * bonus_mul, denom);
    proof {
        assert(raw_seize > 0 ==> capped_repay_128 > 0) by (nonlinear_arith)
            requires
                denom > 0,
                debt_price > 0,
                bonus_mul > 0,
                capped_repay_128 >= 0,
                repay_val == capped_repay_128 * debt_price,
                (raw_seize as int) * (denom as int) <= (repay_val * bonus_mul) as int;
    }

    let (repay_128, base_seize_128) = if borrower_debt_bal == 0 {
        // Multi-atom oracle (0%-bonus) collateral-to-quote conversion when borrower holds
        // zero quote debt (`allow_convert_to_quote` is guaranteed true). Prevents both
        // 1-atom/tx DoS on 0%-weight collateral AND double-bonus ping-pong.
        let raw_oracle_seize = div_floor_i128(max_repay_128 * debt_price, coll_price);
        if raw_oracle_seize <= 0 {
            return Err(LogicError::InvalidLiquidation);
        }
        let seize_cand = if raw_oracle_seize < avail_coll {
            raw_oracle_seize
        } else {
            avail_coll
        };
        proof {
            assert(0 < seize_cand * coll_price && seize_cand * coll_price <= avail_coll * coll_price)
                by (nonlinear_arith)
                requires
                    0 < seize_cand <= avail_coll,
                    coll_price > 0;
        }
        let repay_oracle = div_ceil_i128(seize_cand * coll_price, debt_price);
        proof {
            assert(0 < repay_oracle && repay_oracle <= max_repay_128) by (nonlinear_arith)
                requires
                    0 < seize_cand <= raw_oracle_seize,
                    coll_price > 0,
                    debt_price > 0,
                    (raw_oracle_seize as int) * (coll_price as int)
                        <= (max_repay_128 * debt_price) as int,
                    ((repay_oracle as int) - 1) * (debt_price as int)
                        < (seize_cand * coll_price) as int,
                    (seize_cand * coll_price) as int <= (repay_oracle as int) * (debt_price as int);
        }
        (repay_oracle, seize_cand)
    } else if raw_seize == 0 {
        if !allow_convert_to_quote || max_repay_128 < debt_abs_128 {
            return Err(LogicError::InvalidLiquidation);
        }
        // `capped_repay_128 == debt_abs_128` and `raw_seize == 0` => `covered_denom < denom`.
        // Apply `bonus_bps` ONLY to existing quote debt (`debt_abs_128`), and price any
        // excess converted into positive `spots[QUOTE]` at oracle (0% bonus) so two-leg
        // `COLL -> QUOTE -> DEBT` liquidations can never compound bonuses.
        let covered_denom = repay_val * bonus_mul;
        let debt_oracle_denom = debt_price * (BPS_DENOM as i128);
        proof {
            assert(0 <= covered_denom && covered_denom < denom) by (nonlinear_arith)
                requires
                    raw_seize == 0,
                    denom > 0,
                    covered_denom == repay_val * bonus_mul,
                    covered_denom >= 0,
                    (covered_denom as int) < ((raw_seize as int) + 1) * (denom as int);
        }
        let surplus_repay = div_ceil_i128(denom - covered_denom, debt_oracle_denom);
        proof {
            assert(0 < surplus_repay && surplus_repay <= denom) by (nonlinear_arith)
                requires
                    0 < denom - covered_denom <= denom,
                    debt_oracle_denom >= 1,
                    ((surplus_repay as int) - 1) * (debt_oracle_denom as int)
                        < (denom - covered_denom) as int,
                    (denom - covered_denom) as int <= (surplus_repay as int) * (debt_oracle_denom as int);
        }
        let repay_for_one = debt_abs_128 + surplus_repay;
        if repay_for_one > max_repay_128 {
            return Err(LogicError::InvalidLiquidation);
        }
        (repay_for_one, 1i128)
    } else if raw_seize < avail_coll {
        (capped_repay_128, raw_seize)
    } else {
        let repay_for_coll = div_ceil_i128(avail_coll * denom, debt_price * bonus_mul);
        proof {
            assert(repay_for_coll <= capped_repay_128) by (nonlinear_arith)
                requires
                    raw_seize >= avail_coll,
                    denom > 0,
                    debt_price > 0,
                    bonus_mul > 0,
                    repay_val == capped_repay_128 * debt_price,
                    (raw_seize as int) * (denom as int) <= (repay_val * bonus_mul) as int,
                    ((repay_for_coll as int) - 1) * ((debt_price * bonus_mul) as int)
                        < (avail_coll * denom) as int;
        }
        if repay_for_coll <= 0 {
            return Err(LogicError::InvalidLiquidation);
        }
        (repay_for_coll, avail_coll)
    };

    let next_b_debt_128 = (borrower_debt_bal as i128) + repay_128;
    if next_b_debt_128 > (i64::MAX as i128) {
        return Err(LogicError::Overflow);
    }
    let next_b_debt = next_b_debt_128 as i64;
    let before_maint = spot_health_contribution(borrower_debt_bal, debt_params).maint_e6
        + spot_health_contribution(borrower_coll_bal, coll_params).maint_e6;
    let cand_b_coll = (avail_coll - base_seize_128) as i64;
    let cand_maint = spot_health_contribution(next_b_debt, debt_params).maint_e6
        + spot_health_contribution(cand_b_coll, coll_params).maint_e6;

    let seize_128 = if cand_maint >= before_maint {
        base_seize_128
    } else if base_seize_128 > 1 {
        let reduced_seize = base_seize_128 - 1;
        let reduced_b_coll = (avail_coll - reduced_seize) as i64;
        let reduced_maint = spot_health_contribution(next_b_debt, debt_params).maint_e6
            + spot_health_contribution(reduced_b_coll, coll_params).maint_e6;
        if reduced_maint >= before_maint {
            reduced_seize
        } else {
            return Err(LogicError::InvalidLiquidation);
        }
    } else {
        return Err(LogicError::InvalidLiquidation);
    };

    proof {
        assert((base_seize_128 as int) * (coll_price as int) * (BPS_DENOM as int)
            <= (repay_128 as int) * (debt_price as int) * (bonus_mul as int)
            && (next_b_debt > 0 ==> (
                (borrower_debt_bal == 0 ==> (repay_128 as int) * (debt_price as int)
                    >= (seize_128 as int) * (coll_price as int))
                && ((repay_128 as int) - (debt_abs_128 as int))
                    * (debt_price as int) * (BPS_DENOM as int)
                    + (debt_abs_128 as int) * (debt_price as int) * (bonus_mul as int)
                    >= (seize_128 as int) * (coll_price as int) * (BPS_DENOM as int)
            ))) by (nonlinear_arith)
            requires
                denom == coll_price * (BPS_DENOM as i128),
                repay_val == capped_repay_128 * debt_price,
                debt_abs_128 == -(borrower_debt_bal as i128),
                next_b_debt as int == (borrower_debt_bal as int) + (repay_128 as int),
                0 < seize_128 <= base_seize_128,
                bonus_mul >= BPS_DENOM as i128,
                BPS_DENOM > 0,
                debt_price > 0,
                coll_price > 0,
                (borrower_debt_bal == 0
                    && debt_abs_128 == 0
                    && repay_128 > 0
                    && (base_seize_128 as int) * (coll_price as int)
                        <= (repay_128 as int) * (debt_price as int))
                || (borrower_debt_bal < 0 && raw_seize == 0 && base_seize_128 == 1
                    && capped_repay_128 == debt_abs_128
                    && repay_128 > debt_abs_128
                    && ((repay_128 as int) - (debt_abs_128 as int))
                        * ((debt_price * (BPS_DENOM as i128)) as int)
                        >= (denom as int) - ((repay_val * bonus_mul) as int))
                || (borrower_debt_bal < 0 && raw_seize > 0 && raw_seize < avail_coll
                    && repay_128 == capped_repay_128 && repay_128 <= debt_abs_128
                    && base_seize_128 == raw_seize
                    && (raw_seize as int) * (denom as int) <= (repay_val * bonus_mul) as int)
                || (borrower_debt_bal < 0 && raw_seize > 0 && raw_seize >= avail_coll
                    && repay_128 <= capped_repay_128 && repay_128 <= debt_abs_128
                    && base_seize_128 == avail_coll
                    && (avail_coll * denom) as int
                        <= (repay_128 as int) * ((debt_price * bonus_mul) as int));
        assert((seize_128 as int) * (coll_params.price_e6 as int) * (BPS_DENOM as int)
            <= (repay_128 as int) * (debt_params.price_e6 as int)
                * ((BPS_DENOM as int) + (bonus_bps as int))
            && (seize_128 as int) * (coll_params.price_e6 as int)
                * (coll_params.maint_asset_weight_bps as int)
                <= (repay_128 as int) * (debt_params.price_e6 as int)
                    * (debt_params.maint_liab_weight_bps as int))
            by (nonlinear_arith)
            requires
                0 < seize_128 <= base_seize_128,
                repay_128 > 0,
                coll_price == coll_params.price_e6 as i128,
                debt_price == debt_params.price_e6 as i128,
                bonus_mul == (BPS_DENOM + (bonus_bps as u64)) as i128,
                (base_seize_128 as int) * (coll_price as int) * (BPS_DENOM as int)
                    <= (repay_128 as int) * (debt_price as int) * (bonus_mul as int),
                (coll_params.maint_asset_weight_bps as int) * ((BPS_DENOM as int) + (bonus_bps as int))
                    <= (debt_params.maint_liab_weight_bps as int) * (BPS_DENOM as int),
                coll_params.maint_asset_weight_bps >= 0,
                coll_params.price_e6 > 0,
                BPS_DENOM > 0;
    }

    let next_l_debt_128 = (liq_debt_bal as i128) - repay_128;
    let next_b_coll_128 = avail_coll - seize_128;
    let next_l_coll_128 = (liq_coll_bal as i128) + seize_128;

    if next_l_debt_128 < (i64::MIN as i128) || next_l_coll_128 > (i64::MAX as i128) {
        return Err(LogicError::Overflow);
    }

    Ok((
        next_b_debt,
        next_b_coll_128 as i64,
        next_l_debt_128 as i64,
        next_l_coll_128 as i64,
        repay_128 as u64,
        seize_128 as u64,
    ))
}

/// Liquidate an underwater borrower's perpetual position by transferring `takeover_base`
/// toward zero onto `liquidator` at oracle mark minus a maintenance-safe, equity-backed bonus.
///
/// Both positions must have funding settled to `cum_funding_e6` prior to calling.
/// Clamps the liquidation bonus to `min(raw_bonus, maint_freed, max(bonus_cap_e6, 0))` so
/// insolvent accounts liquidate at `bonus = 0` without printing unbacked claims, proving
/// exact zero-sum conservation AND non-worsening borrower maintenance health.
pub fn apply_liquidate_perp_pair(
    borrower: PerpState,
    liquidator: PerpState,
    max_base_qty: u64,
    p: MarketParams,
    bonus_cap_e6: i128,
) -> (res: Result<(PerpState, PerpState, u64), LogicError>)
    requires
        market_params_valid(p),
        borrower.last_cum_funding_e6 == liquidator.last_cum_funding_e6,
    ensures
        match res {
            Ok((next_b, next_l, taken_abs)) => {
                let b_maint_before =
                    mark_pnl_spec(borrower.base_size as int, borrower.quote_entry_e6 as int, p.price_e6 as int)
                    - ceil_div_spec(
                        (if borrower.base_size >= 0 { borrower.base_size as int } else { -(borrower.base_size as int) })
                            * (p.price_e6 as int)
                            * ((BPS_DENOM as int) - (p.maint_asset_weight_bps as int)),
                        WEIGHT_PRICE_SCALE as int,
                    );
                let b_maint_after =
                    mark_pnl_spec(next_b.base_size as int, next_b.quote_entry_e6 as int, p.price_e6 as int)
                    - ceil_div_spec(
                        (if next_b.base_size >= 0 { next_b.base_size as int } else { -(next_b.base_size as int) })
                            * (p.price_e6 as int)
                            * ((BPS_DENOM as int) - (p.maint_asset_weight_bps as int)),
                        WEIGHT_PRICE_SCALE as int,
                    );
                let capped_cap = if bonus_cap_e6 > 0 { bonus_cap_e6 as int } else { 0 };
                let mark_delta = floor_div_spec((borrower.base_size as int) * (p.price_e6 as int), PRICE_SCALE as int)
                    - floor_div_spec((next_b.base_size as int) * (p.price_e6 as int), PRICE_SCALE as int);
                let paid_bonus = mark_delta - ((next_b.quote_entry_e6 as int) - (borrower.quote_entry_e6 as int));
                &&& max_base_qty > 0
                &&& borrower.base_size != 0
                &&& 0 < taken_abs && taken_abs <= max_base_qty
                &&& (next_b.base_size as int) + (next_l.base_size as int)
                    == (borrower.base_size as int) + (liquidator.base_size as int)
                &&& (next_b.quote_entry_e6 as int) + (next_l.quote_entry_e6 as int)
                    == (borrower.quote_entry_e6 as int) + (liquidator.quote_entry_e6 as int)
                &&& ((borrower.base_size > 0 && 0 <= next_b.base_size && next_b.base_size < borrower.base_size)
                    || (borrower.base_size < 0 && borrower.base_size < next_b.base_size && next_b.base_size <= 0))
                &&& 0 <= paid_bonus && paid_bonus <= capped_cap
                &&& b_maint_after >= b_maint_before
            },
            Err(_) => true,
        },
{
    if max_base_qty == 0 {
        return Err(LogicError::ZeroAmount);
    }
    if borrower.base_size == 0 {
        return Err(LogicError::InvalidLiquidation);
    }

    let b_base = borrower.base_size as i128;
    let abs_b = if b_base >= 0 { b_base } else { -b_base };
    let max_128 = max_base_qty as i128;
    let taken_abs_128 = if abs_b < max_128 { abs_b } else { max_128 };
    let takeover_base = if b_base > 0 {
        taken_abs_128
    } else {
        -taken_abs_128
    };

    let next_b_base_128 = b_base - takeover_base;
    let next_l_base_128 = (liquidator.base_size as i128) + takeover_base;
    if next_l_base_128 < (i64::MIN as i128) || next_l_base_128 > (i64::MAX as i128) {
        return Err(LogicError::Overflow);
    }

    let price = p.price_e6 as i128;
    let abs_next_b = if next_b_base_128 >= 0 {
        next_b_base_128
    } else {
        -next_b_base_128
    };
    let maint_margin_bps = ((BPS_DENOM as u16) - p.maint_asset_weight_bps) as i128;
    let eff_bonus_bps = effective_perp_liq_bonus_bps(p) as i128;

    proof {
        assert(-SAFE_I128_BOUND <= b_base * price && b_base * price <= SAFE_I128_BOUND
            && -SAFE_I128_BOUND <= next_b_base_128 * price && next_b_base_128 * price <= SAFE_I128_BOUND
            && 0 <= abs_b * price && abs_b * price <= 10_000_000_000_000_000_000_000_000_000_000i128
            && 0 <= abs_next_b * price && abs_next_b * price <= 10_000_000_000_000_000_000_000_000_000_000i128
            && 0 <= taken_abs_128 * price && taken_abs_128 * price <= 10_000_000_000_000_000_000_000_000_000_000i128
            && 0 <= (abs_next_b * price) * maint_margin_bps
            && (abs_next_b * price) * maint_margin_bps <= (abs_b * price) * maint_margin_bps
            && (abs_b * price) * maint_margin_bps <= SAFE_I128_BOUND
            && 0 <= (taken_abs_128 * price) * eff_bonus_bps
            && (taken_abs_128 * price) * eff_bonus_bps <= SAFE_I128_BOUND) by (nonlinear_arith)
            requires
                i64::MIN as i128 <= b_base <= i64::MAX as i128,
                0 < abs_b <= -(i64::MIN as i128),
                0 <= abs_next_b < abs_b,
                0 < taken_abs_128 <= abs_b,
                -abs_b <= next_b_base_128 <= abs_b,
                0 < price <= MAX_PRICE_E6 as i128,
                0 <= eff_bonus_bps <= maint_margin_bps <= BPS_DENOM as i128;
    }

    let mark_before = div_floor_i128(b_base * price, PRICE_SCALE as i128);
    let mark_after = div_floor_i128(next_b_base_128 * price, PRICE_SCALE as i128);
    let mark_delta = mark_before - mark_after;

    let abs_b_val = abs_b * price;
    let abs_next_val = abs_next_b * price;
    let taken_val = taken_abs_128 * price;

    let maint_before = div_ceil_i128(abs_b_val * maint_margin_bps, WEIGHT_PRICE_SCALE);
    let maint_after = div_ceil_i128(abs_next_val * maint_margin_bps, WEIGHT_PRICE_SCALE);
    let maint_freed = maint_before - maint_after;

    let raw_bonus = div_floor_i128(taken_val * eff_bonus_bps, WEIGHT_PRICE_SCALE);
    let capped_cap = if bonus_cap_e6 > 0 { bonus_cap_e6 } else { 0 };
    let bonus_a = if raw_bonus <= maint_freed {
        raw_bonus
    } else {
        maint_freed
    };
    let bonus = if bonus_a <= capped_cap {
        bonus_a
    } else {
        capped_cap
    };
    proof {
        lemma_floor_div_monotone(0, (taken_val * eff_bonus_bps) as int, WEIGHT_PRICE_SCALE as int);
        lemma_ceil_div_monotone(
            (abs_next_b * price * maint_margin_bps) as int,
            (abs_b * price * maint_margin_bps) as int,
            WEIGHT_PRICE_SCALE as int,
        );
    }

    let quote_to_borrower = mark_delta - bonus;
    let next_b_q_128 = (borrower.quote_entry_e6 as i128) + quote_to_borrower;
    let next_l_q_128 = (liquidator.quote_entry_e6 as i128) - quote_to_borrower;
    if next_b_q_128 < (i64::MIN as i128)
        || next_b_q_128 > (i64::MAX as i128)
        || next_l_q_128 < (i64::MIN as i128)
        || next_l_q_128 > (i64::MAX as i128)
    {
        return Err(LogicError::Overflow);
    }

    Ok((
        PerpState {
            base_size: next_b_base_128 as i64,
            quote_entry_e6: next_b_q_128 as i64,
            last_cum_funding_e6: borrower.last_cum_funding_e6,
        },
        PerpState {
            base_size: next_l_base_128 as i64,
            quote_entry_e6: next_l_q_128 as i64,
            last_cum_funding_e6: liquidator.last_cum_funding_e6,
        },
        taken_abs_128 as u64,
    ))
}

/// Canonical safe defaults written when migrating a `MarginAccountV1` into `MarginAccountV2`.
pub fn v1_to_v2_defaults() -> (d: MigrationDefaults)
    ensures
        d.is_cross,
        d.max_margin_ratio_bps == 0,
        !d.reduce_only,
        d.liquidation_count == 0,
{
    MigrationDefaults {
        is_cross: true,
        max_margin_ratio_bps: 0,
        reduce_only: false,
        liquidation_count: 0,
    }
}

/// Verus proof: matched long/short funding deltas never over-credit the pool (`sum <= 0`).
#[cfg(verus_only)]
pub proof fn verify_funding_rounding_conservative(
    base_long: i64,
    cum_funding_e6: i64,
    last_cum_funding_e6: i64,
)
    requires
        base_long > i64::MIN,
    ensures
        floor_div_spec(
            -((base_long as int) * ((cum_funding_e6 as int) - (last_cum_funding_e6 as int))),
            PRICE_SCALE as int,
        ) + floor_div_spec(
            -((-base_long as int) * ((cum_funding_e6 as int) - (last_cum_funding_e6 as int))),
            PRICE_SCALE as int,
        ) <= 0,
{
    let x = (base_long as int) * ((cum_funding_e6 as int) - (last_cum_funding_e6 as int));
    assert(-((-base_long as int) * ((cum_funding_e6 as int) - (last_cum_funding_e6 as int))) == x)
        by (nonlinear_arith)
        requires
            x == (base_long as int) * ((cum_funding_e6 as int) - (last_cum_funding_e6 as int)),
            base_long > i64::MIN;
    lemma_floor_opposite_nonpositive(x, PRICE_SCALE as int);
}

/// Verus proof: matched zero-sum long/short mark-to-market PnLs never over-credit (`sum <= 0`).
#[cfg(verus_only)]
pub proof fn verify_mark_pnl_zero_sum_conservative(
    base_long: i64,
    quote_long: i64,
    price_e6: u64,
)
    requires
        base_long > i64::MIN,
        quote_long > i64::MIN,
    ensures
        mark_pnl_spec(base_long as int, quote_long as int, price_e6 as int)
            + mark_pnl_spec(-(base_long as int), -(quote_long as int), price_e6 as int) <= 0,
{
    let x = (base_long as int) * (price_e6 as int);
    assert((-(base_long as int)) * (price_e6 as int) == -x) by (nonlinear_arith)
        requires
            x == (base_long as int) * (price_e6 as int);
    lemma_floor_opposite_nonpositive(x, PRICE_SCALE as int);
}

/// Verus proof: a profitable long (`base > 0`, `quote_entry < 0`, `mark_pnl >= 0`) can NEVER
/// be drained as the `loser` of `apply_settle_pnl_pair`.
#[cfg(verus_only)]
pub fn verify_no_false_drain_on_healthy_long(
    base_long: i64,
    quote_long: i64,
    winner: PerpState,
    loser_backing_e6: i128,
    oracle_price_e6: u64,
    cum_funding_e6: i64,
    max_amount: u64,
)
    requires
        0 < oracle_price_e6 && oracle_price_e6 <= MAX_PRICE_E6,
        -MAX_CUM_FUNDING_E6 <= cum_funding_e6 && cum_funding_e6 <= MAX_CUM_FUNDING_E6,
        -MAX_CUM_FUNDING_E6 <= winner.last_cum_funding_e6
            && winner.last_cum_funding_e6 <= MAX_CUM_FUNDING_E6,
        base_long > 0,
        mark_pnl_spec(base_long as int, quote_long as int, oracle_price_e6 as int) >= 0,
{
    let healthy_long = PerpState {
        base_size: base_long,
        quote_entry_e6: quote_long,
        last_cum_funding_e6: cum_funding_e6,
    };
    let res = apply_settle_pnl_pair(
        healthy_long,
        winner,
        1_000_000,
        0,
        loser_backing_e6,
        oracle_price_e6,
        cum_funding_e6,
        max_amount,
    );
    proof {
        assert(-((base_long as int) * ((cum_funding_e6 as int) - (cum_funding_e6 as int))) == 0);
        assert(floor_div_spec(0, PRICE_SCALE as int) == 0);
    }
    assert(res.is_err());
}

} // verus!
