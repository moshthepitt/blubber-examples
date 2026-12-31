//! Pure `#![no_std]` matching, pricing, fee and balance conservation logic for `04-clob`.
//!
//! These exact Rust functions both compile into the SBF `.so` binary and are
//! verified directly by Verus (`--no-cheating`), with no separate proof model.

use vstd::prelude::*;

verus! {

/// Maximum protocol taker fee in basis points (10%).
pub const MAX_TAKER_FEE_BPS: u16 = 1_000;
/// Basis-point denominator (100%).
pub const BPS_DENOM: u128 = 10_000;
/// Maximum market label length in UTF-8 bytes.
pub const MAX_LABEL_BYTES: usize = 32;
/// Maximum maker fills processed in a single instruction (bounds stack & CU).
pub const MAX_FILLS_PER_IX: usize = 16;
/// Maximum cancels or posts in one `BatchUpdate` requote instruction.
pub const MAX_BATCH_OPS: usize = 16;
/// Maximum simultaneous resting orders allowed per trader seat.
pub const MAX_OPEN_ORDERS_PER_SEAT: u64 = 128;
/// Encoded size of one `Map<u128, OrderSlot>` entry (16 B key + 48 B value).
pub const ORDER_ENTRY_BYTES: usize = 64;
/// Encoded size of one `Map<Address, SeatBalance>` entry (32 B key + 40 B value).
pub const SEAT_ENTRY_BYTES: usize = 72;
/// Initial spare bytes pre-allocated in each book PDA on `CreateMarket`.
pub const BOOK_SPARE_BYTES: u32 = 2_048;
/// Initial spare bytes pre-allocated in the seats PDA on `CreateMarket`.
pub const SEAT_SPARE_BYTES: u32 = 1_024;
/// 4 KiB minimum spare threshold above which `ReclaimRent` shrinks an account to exact fit.
pub const RECLAIM_SPARE_THRESHOLD: usize = 4_096;

/// Order side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Bid,
    Ask,
}

impl Side {
    /// Return the opposite side of the book.
    pub fn opposite(self) -> (opp: Side)
        ensures
            match self {
                Side::Bid => opp == Side::Ask,
                Side::Ask => opp == Side::Bid,
            },
    {
        match self {
            Side::Bid => Side::Ask,
            Side::Ask => Side::Bid,
        }
    }
}

/// Errors returned by the pure CLOB accounting and matching rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicError {
    ZeroAmount,
    ZeroPrice,
    InvalidFeeBps,
    InsufficientFunds,
    Overflow,
    OpenOrdersRemaining,
    InvalidOrderCount,
    MaxOpenOrdersExceeded,
}

/// Pure copy of market lot, tick and fee parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarketParams {
    pub base_lot_size: u64,
    pub quote_lot_size: u64,
    pub tick_size: u64,
    pub taker_fee_bps: u16,
}

/// Pure copy of market-wide token custody totals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarketTotals {
    pub total_base_locked: u64,
    pub total_quote_locked: u64,
    pub collected_quote_fees: u64,
}

/// Pure copy of a trader's seat balances.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeatState {
    pub base_free: u64,
    pub base_locked: u64,
    pub quote_free: u64,
    pub quote_locked: u64,
    pub open_orders: u64,
}

/// Valid market parameter invariant.
pub open spec fn params_valid(p: MarketParams) -> bool {
    p.base_lot_size > 0
        && p.quote_lot_size > 0
        && p.tick_size > 0
        && p.taker_fee_bps <= MAX_TAKER_FEE_BPS
}

/// Total base atoms credited to a single seat.
pub open spec fn seat_base(s: SeatState) -> int {
    (s.base_free as int) + (s.base_locked as int)
}

/// Total quote atoms credited to a single seat.
pub open spec fn seat_quote(s: SeatState) -> int {
    (s.quote_free as int) + (s.quote_locked as int)
}

/// Total quote atoms held in the quote vault (all seats plus accrued fees).
pub open spec fn market_quote_custody(t: MarketTotals) -> int {
    (t.total_quote_locked as int) + (t.collected_quote_fees as int)
}

/// Exact integer base atoms for `base_lots`.
pub open spec fn base_atoms_spec(base_lots: u64, base_lot_size: u64) -> int {
    (base_lots as int) * (base_lot_size as int)
}

/// Exact integer quote atoms for `base_lots` at `price_ticks`.
pub open spec fn quote_atoms_spec(
    base_lots: u64,
    price_ticks: u64,
    p: MarketParams,
) -> int {
    (base_lots as int) * (price_ticks as int) * (p.tick_size as int) * (p.quote_lot_size as int)
}

/// Encode a bid key so the highest price and earliest sequence sit at the map tail.
pub fn encode_bid_key(price_ticks: u64, seq: u64) -> (key: u128)
    ensures
        key == (((price_ticks as u128) << 64u128) | ((u64::MAX - seq) as u128)),
        (key >> 64) as u64 == price_ticks,
        (u64::MAX - (key as u64)) == seq,
{
    let hi = (price_ticks as u128) << 64u128;
    let lo = (u64::MAX - seq) as u128;
    let key = hi | lo;
    assert((key >> 64u128) as u64 == price_ticks) by (bit_vector)
        requires
            key == (((price_ticks as u128) << 64u128) | ((u64::MAX - seq) as u128));
    assert((key as u64) == (u64::MAX - seq)) by (bit_vector)
        requires
            key == (((price_ticks as u128) << 64u128) | ((u64::MAX - seq) as u128));
    key
}

/// Decode `(price_ticks, seq)` from a bid key.
pub fn decode_bid_key(key: u128) -> (pair: (u64, u64))
    ensures
        pair.0 == (key >> 64) as u64,
        pair.1 == u64::MAX - (key as u64),
{
    let price_ticks = (key >> 64u128) as u64;
    let seq = u64::MAX - (key as u64);
    (price_ticks, seq)
}

/// Encode an ask key so the lowest price and earliest sequence sit at the map tail.
pub fn encode_ask_key(price_ticks: u64, seq: u64) -> (key: u128)
    ensures
        key == ((((u64::MAX - price_ticks) as u128) << 64u128) | ((u64::MAX - seq) as u128)),
        u64::MAX - ((key >> 64) as u64) == price_ticks,
        u64::MAX - (key as u64) == seq,
{
    let hi = ((u64::MAX - price_ticks) as u128) << 64u128;
    let lo = (u64::MAX - seq) as u128;
    let key = hi | lo;
    assert((key >> 64u128) as u64 == (u64::MAX - price_ticks)) by (bit_vector)
        requires
            key == ((((u64::MAX - price_ticks) as u128) << 64u128) | ((u64::MAX - seq) as u128));
    assert((key as u64) == (u64::MAX - seq)) by (bit_vector)
        requires
            key == ((((u64::MAX - price_ticks) as u128) << 64u128) | ((u64::MAX - seq) as u128));
    key
}

/// Decode `(price_ticks, seq)` from an ask key.
pub fn decode_ask_key(key: u128) -> (pair: (u64, u64))
    ensures
        pair.0 == u64::MAX - ((key >> 64) as u64),
        pair.1 == u64::MAX - (key as u64),
{
    let price_ticks = u64::MAX - ((key >> 64u128) as u64);
    let seq = u64::MAX - (key as u64);
    (price_ticks, seq)
}

/// Encode a side-specific order key.
pub fn encode_order_key(side: Side, price_ticks: u64, seq: u64) -> (key: u128)
    ensures
        match side {
            Side::Bid => {
                &&& key == (((price_ticks as u128) << 64u128) | ((u64::MAX - seq) as u128))
                &&& (key >> 64) as u64 == price_ticks
                &&& u64::MAX - (key as u64) == seq
            },
            Side::Ask => {
                &&& key == ((((u64::MAX - price_ticks) as u128) << 64u128)
                    | ((u64::MAX - seq) as u128))
                &&& u64::MAX - ((key >> 64) as u64) == price_ticks
                &&& u64::MAX - (key as u64) == seq
            },
        },
{
    match side {
        Side::Bid => encode_bid_key(price_ticks, seq),
        Side::Ask => encode_ask_key(price_ticks, seq),
    }
}

/// Decode a side-specific order key into `(price_ticks, seq)`.
pub fn decode_order_key(side: Side, key: u128) -> (pair: (u64, u64))
    ensures
        match side {
            Side::Bid => {
                &&& pair.0 == (key >> 64) as u64
                &&& pair.1 == u64::MAX - (key as u64)
            },
            Side::Ask => {
                &&& pair.0 == u64::MAX - ((key >> 64) as u64)
                &&& pair.1 == u64::MAX - (key as u64)
            },
        },
{
    match side {
        Side::Bid => decode_bid_key(key),
        Side::Ask => decode_ask_key(key),
    }
}

/// Check whether a taker order at `limit_price_ticks` crosses a resting maker order at `maker_price_ticks`.
pub fn prices_cross(taker_side: Side, limit_price_ticks: u64, maker_price_ticks: u64) -> (crosses: bool)
    ensures
        match taker_side {
            Side::Bid => crosses == (maker_price_ticks <= limit_price_ticks),
            Side::Ask => crosses == (maker_price_ticks >= limit_price_ticks),
        },
{
    match taker_side {
        Side::Bid => maker_price_ticks <= limit_price_ticks,
        Side::Ask => maker_price_ticks >= limit_price_ticks,
    }
}

/// Convert `base_lots` into atomic base tokens.
pub fn base_atoms(base_lots: u64, base_lot_size: u64) -> (res: Result<u64, LogicError>)
    requires
        base_lot_size > 0,
    ensures
        match res {
            Ok(atoms) => {
                &&& base_lots > 0
                &&& atoms > 0
                &&& (atoms as int) == (base_lots as int) * (base_lot_size as int)
            },
            Err(LogicError::ZeroAmount) => base_lots == 0,
            Err(LogicError::Overflow) => {
                base_lots > 0 && (base_lots as int) * (base_lot_size as int) > u64::MAX as int
            },
            Err(_) => false,
        },
{
    if base_lots == 0 {
        return Err(LogicError::ZeroAmount);
    }
    let atoms = base_lots
        .checked_mul(base_lot_size)
        .ok_or(LogicError::Overflow)?;
    assert(atoms > 0) by (nonlinear_arith)
        requires
            base_lots > 0,
            base_lot_size > 0,
            atoms == base_lots * base_lot_size;
    Ok(atoms)
}

/// Convert `(base_lots, price_ticks)` into exact atomic quote tokens (zero rounding drift).
pub fn quote_atoms(
    base_lots: u64,
    price_ticks: u64,
    params: MarketParams,
) -> (res: Result<u64, LogicError>)
    requires
        params_valid(params),
    ensures
        match res {
            Ok(atoms) => {
                &&& base_lots > 0
                &&& price_ticks > 0
                &&& atoms > 0
                &&& (atoms as int) == quote_atoms_spec(base_lots, price_ticks, params)
            },
            Err(LogicError::ZeroAmount) => base_lots == 0,
            Err(LogicError::ZeroPrice) => base_lots > 0 && price_ticks == 0,
            Err(LogicError::Overflow) => {
                base_lots > 0 && price_ticks > 0
                    && quote_atoms_spec(base_lots, price_ticks, params) > u64::MAX as int
            },
            Err(_) => false,
        },
{
    if base_lots == 0 {
        return Err(LogicError::ZeroAmount);
    }
    if price_ticks == 0 {
        return Err(LogicError::ZeroPrice);
    }
    assert((base_lots as int) * (price_ticks as int) <= u128::MAX as int) by (nonlinear_arith)
        requires
            base_lots <= u64::MAX,
            price_ticks <= u64::MAX;
    let lot_ticks: u128 = (base_lots as u128) * (price_ticks as u128);
    let quote_lots: u128 = match lot_ticks.checked_mul(params.tick_size as u128) {
        Some(v) => v,
        None => {
            assert(quote_atoms_spec(base_lots, price_ticks, params) > u64::MAX as int)
                by (nonlinear_arith)
                requires
                    base_lots > 0,
                    price_ticks > 0,
                    params.tick_size > 0,
                    params.quote_lot_size > 0,
                    lot_ticks == (base_lots as u128) * (price_ticks as u128),
                    (lot_ticks as int) * (params.tick_size as int) > u128::MAX as int;
            return Err(LogicError::Overflow);
        }
    };
    let quote_atoms: u128 = match quote_lots.checked_mul(params.quote_lot_size as u128) {
        Some(v) => v,
        None => {
            assert(quote_atoms_spec(base_lots, price_ticks, params) > u64::MAX as int)
                by (nonlinear_arith)
                requires
                    base_lots > 0,
                    price_ticks > 0,
                    params.tick_size > 0,
                    params.quote_lot_size > 0,
                    lot_ticks == (base_lots as u128) * (price_ticks as u128),
                    quote_lots == lot_ticks * (params.tick_size as u128),
                    (quote_lots as int) * (params.quote_lot_size as int) > u128::MAX as int;
            return Err(LogicError::Overflow);
        }
    };
    if quote_atoms > u64::MAX as u128 {
        assert(quote_atoms_spec(base_lots, price_ticks, params) > u64::MAX as int)
            by (nonlinear_arith)
            requires
                lot_ticks == (base_lots as u128) * (price_ticks as u128),
                quote_lots == lot_ticks * (params.tick_size as u128),
                quote_atoms == quote_lots * (params.quote_lot_size as u128),
                quote_atoms > u64::MAX as u128;
        return Err(LogicError::Overflow);
    }
    let atoms = quote_atoms as u64;
    assert(atoms > 0 && (atoms as int) == quote_atoms_spec(base_lots, price_ticks, params)) by (nonlinear_arith)
        requires
            base_lots > 0,
            price_ticks > 0,
            params.tick_size > 0,
            params.quote_lot_size > 0,
            lot_ticks == (base_lots as u128) * (price_ticks as u128),
            quote_lots == lot_ticks * (params.tick_size as u128),
            quote_atoms == quote_lots * (params.quote_lot_size as u128),
            quote_atoms <= u64::MAX as u128,
            atoms == quote_atoms as u64;
    Ok(atoms)
}

/// Ceiling taker fee in quote atoms: `ceil(quote * taker_fee_bps / 10_000)`.
/// Bounded by `0 <= fee <= quote` for all valid `taker_fee_bps <= MAX_TAKER_FEE_BPS`.
pub fn compute_taker_fee(quote: u64, taker_fee_bps: u16) -> (res: Result<u64, LogicError>)
    ensures
        match res {
            Ok(fee) => {
                &&& taker_fee_bps <= MAX_TAKER_FEE_BPS
                &&& fee <= quote
                &&& (fee as int) * (BPS_DENOM as int) >= (quote as int) * (taker_fee_bps as int)
                &&& (fee as int) * (BPS_DENOM as int)
                    < (quote as int) * (taker_fee_bps as int) + (BPS_DENOM as int)
            },
            Err(LogicError::InvalidFeeBps) => taker_fee_bps > MAX_TAKER_FEE_BPS,
            Err(_) => false,
        },
{
    if taker_fee_bps > MAX_TAKER_FEE_BPS {
        return Err(LogicError::InvalidFeeBps);
    }
    if quote == 0 || taker_fee_bps == 0 {
        return Ok(0);
    }
    assert(
        (quote as int) * (taker_fee_bps as int) + (BPS_DENOM as int) - 1 <= u128::MAX as int
    ) by (nonlinear_arith)
        requires
            quote <= u64::MAX,
            taker_fee_bps <= MAX_TAKER_FEE_BPS;
    let num: u128 = (quote as u128) * (taker_fee_bps as u128);
    let rounded: u128 = num + (BPS_DENOM - 1u128);
    let fee_u128: u128 = rounded / BPS_DENOM;
    assert(fee_u128 <= quote as u128) by (nonlinear_arith)
        requires
            quote > 0,
            taker_fee_bps > 0,
            taker_fee_bps <= MAX_TAKER_FEE_BPS,
            num == (quote as u128) * (taker_fee_bps as u128),
            rounded == num + (BPS_DENOM - 1u128),
            fee_u128 == rounded / BPS_DENOM;
    let fee = fee_u128 as u64;
    assert(
        (fee as int) * (BPS_DENOM as int) >= (quote as int) * (taker_fee_bps as int)
            && (fee as int) * (BPS_DENOM as int)
                < (quote as int) * (taker_fee_bps as int) + (BPS_DENOM as int)
    ) by (nonlinear_arith)
        requires
            quote > 0,
            taker_fee_bps > 0,
            taker_fee_bps <= MAX_TAKER_FEE_BPS,
            num == (quote as u128) * (taker_fee_bps as u128),
            rounded == num + (BPS_DENOM - 1u128),
            fee_u128 == rounded / BPS_DENOM,
            fee == fee_u128 as u64;
    Ok(fee)
}

/// Deposit base and/or quote atoms into a trader's seat.
pub fn plan_deposit(
    seat: SeatState,
    totals: MarketTotals,
    base_delta: u64,
    quote_delta: u64,
) -> (res: Result<(SeatState, MarketTotals), LogicError>)
    ensures
        match res {
            Ok((next_seat, next_totals)) => {
                &&& (base_delta > 0 || quote_delta > 0)
                &&& seat_base(next_seat) == seat_base(seat) + (base_delta as int)
                &&& seat_quote(next_seat) == seat_quote(seat) + (quote_delta as int)
                &&& next_seat.base_locked == seat.base_locked
                &&& next_seat.quote_locked == seat.quote_locked
                &&& next_seat.open_orders == seat.open_orders
                &&& (next_totals.total_base_locked as int)
                    == (totals.total_base_locked as int) + (base_delta as int)
                &&& (next_totals.total_quote_locked as int)
                    == (totals.total_quote_locked as int) + (quote_delta as int)
                &&& next_totals.collected_quote_fees == totals.collected_quote_fees
            },
            Err(LogicError::ZeroAmount) => base_delta == 0 && quote_delta == 0,
            Err(LogicError::Overflow) => base_delta > 0 || quote_delta > 0,
            Err(_) => false,
        },
{
    if base_delta == 0 && quote_delta == 0 {
        return Err(LogicError::ZeroAmount);
    }
    let next_base_free = seat
        .base_free
        .checked_add(base_delta)
        .ok_or(LogicError::Overflow)?;
    let next_quote_free = seat
        .quote_free
        .checked_add(quote_delta)
        .ok_or(LogicError::Overflow)?;
    let next_total_base = totals
        .total_base_locked
        .checked_add(base_delta)
        .ok_or(LogicError::Overflow)?;
    let next_total_quote = totals
        .total_quote_locked
        .checked_add(quote_delta)
        .ok_or(LogicError::Overflow)?;
    Ok((
        SeatState {
            base_free: next_base_free,
            base_locked: seat.base_locked,
            quote_free: next_quote_free,
            quote_locked: seat.quote_locked,
            open_orders: seat.open_orders,
        },
        MarketTotals {
            total_base_locked: next_total_base,
            total_quote_locked: next_total_quote,
            collected_quote_fees: totals.collected_quote_fees,
        },
    ))
}

/// Withdraw free base and/or quote atoms from a trader's seat.
pub fn plan_withdraw(
    seat: SeatState,
    totals: MarketTotals,
    base_delta: u64,
    quote_delta: u64,
) -> (res: Result<(SeatState, MarketTotals), LogicError>)
    ensures
        match res {
            Ok((next_seat, next_totals)) => {
                &&& (base_delta > 0 || quote_delta > 0)
                &&& base_delta <= seat.base_free
                &&& quote_delta <= seat.quote_free
                &&& seat_base(next_seat) == seat_base(seat) - (base_delta as int)
                &&& seat_quote(next_seat) == seat_quote(seat) - (quote_delta as int)
                &&& next_seat.base_locked == seat.base_locked
                &&& next_seat.quote_locked == seat.quote_locked
                &&& next_seat.open_orders == seat.open_orders
                &&& (next_totals.total_base_locked as int)
                    == (totals.total_base_locked as int) - (base_delta as int)
                &&& (next_totals.total_quote_locked as int)
                    == (totals.total_quote_locked as int) - (quote_delta as int)
                &&& next_totals.collected_quote_fees == totals.collected_quote_fees
            },
            Err(LogicError::ZeroAmount) => base_delta == 0 && quote_delta == 0,
            Err(LogicError::InsufficientFunds) => {
                (base_delta > 0 || quote_delta > 0)
                    && (base_delta > seat.base_free || quote_delta > seat.quote_free)
            },
            Err(LogicError::Overflow) => {
                (base_delta > 0 || quote_delta > 0)
                    && base_delta <= seat.base_free
                    && quote_delta <= seat.quote_free
                    && (base_delta > totals.total_base_locked
                        || quote_delta > totals.total_quote_locked)
            },
            Err(_) => false,
        },
{
    if base_delta == 0 && quote_delta == 0 {
        return Err(LogicError::ZeroAmount);
    }
    if base_delta > seat.base_free || quote_delta > seat.quote_free {
        return Err(LogicError::InsufficientFunds);
    }
    let next_base_free = seat.base_free - base_delta;
    let next_quote_free = seat.quote_free - quote_delta;
    let next_total_base = totals
        .total_base_locked
        .checked_sub(base_delta)
        .ok_or(LogicError::Overflow)?;
    let next_total_quote = totals
        .total_quote_locked
        .checked_sub(quote_delta)
        .ok_or(LogicError::Overflow)?;
    Ok((
        SeatState {
            base_free: next_base_free,
            base_locked: seat.base_locked,
            quote_free: next_quote_free,
            quote_locked: seat.quote_locked,
            open_orders: seat.open_orders,
        },
        MarketTotals {
            total_base_locked: next_total_base,
            total_quote_locked: next_total_quote,
            collected_quote_fees: totals.collected_quote_fees,
        },
    ))
}

/// Lock free seat funds to post a resting order on `side`.
/// Preserves total base and total quote on the seat identically.
pub fn plan_lock_order(
    seat: SeatState,
    side: Side,
    base_lots: u64,
    price_ticks: u64,
    params: MarketParams,
) -> (res: Result<SeatState, LogicError>)
    requires
        params_valid(params),
    ensures
        match res {
            Ok(next) => {
                &&& base_lots > 0
                &&& price_ticks > 0
                &&& seat_base(next) == seat_base(seat)
                &&& seat_quote(next) == seat_quote(seat)
                &&& next.open_orders == seat.open_orders + 1
                &&& next.open_orders <= MAX_OPEN_ORDERS_PER_SEAT
                &&& match side {
                    Side::Bid => {
                        &&& next.base_free == seat.base_free
                        &&& next.base_locked == seat.base_locked
                        &&& (next.quote_locked as int)
                            == (seat.quote_locked as int)
                                + quote_atoms_spec(base_lots, price_ticks, params)
                        &&& (next.quote_free as int)
                            + quote_atoms_spec(base_lots, price_ticks, params)
                            == (seat.quote_free as int)
                        &&& (params.taker_fee_bps > 0
                            ==> quote_atoms_spec(1, price_ticks, params) >= 2)
                    },
                    Side::Ask => {
                        &&& (next.base_locked as int)
                            == (seat.base_locked as int)
                                + base_atoms_spec(base_lots, params.base_lot_size)
                        &&& (next.base_free as int)
                            + base_atoms_spec(base_lots, params.base_lot_size)
                            == (seat.base_free as int)
                        &&& next.quote_free == seat.quote_free
                        &&& next.quote_locked == seat.quote_locked
                    },
                }
            },
            Err(LogicError::MaxOpenOrdersExceeded) => seat.open_orders >= MAX_OPEN_ORDERS_PER_SEAT,
            Err(_) => true,
        },
{
    if seat.open_orders >= MAX_OPEN_ORDERS_PER_SEAT {
        return Err(LogicError::MaxOpenOrdersExceeded);
    }
    let next_open = seat.open_orders + 1;
    match side {
        Side::Bid => {
            // Also validate base_atoms fits in u64 so any future fill can never overflow base accounting.
            let _ = base_atoms(base_lots, params.base_lot_size)?;
            let q = quote_atoms(base_lots, price_ticks, params)?;
            if params.taker_fee_bps > 0 {
                // Enforce single-lot net-positive settlement so partial fills can never leave
                // an unfillable 1-lot dust bid (`q == fee`) that bricks crossing asks or CloseMarket.
                let quote_atoms = quote_atoms(1, price_ticks, params)?;
                let taker_fee = compute_taker_fee(quote_atoms, params.taker_fee_bps)?;
                if quote_atoms <= taker_fee {
                    return Err(LogicError::ZeroAmount);
                }
                proof {
                    assert(quote_atoms >= 2) by (nonlinear_arith)
                        requires
                            quote_atoms > 0,
                            params.taker_fee_bps > 0,
                            params.taker_fee_bps <= MAX_TAKER_FEE_BPS,
                            quote_atoms > taker_fee,
                            (taker_fee as int) * (BPS_DENOM as int)
                                >= (quote_atoms as int) * (params.taker_fee_bps as int);
                }
            }
            if seat.quote_free < q {
                return Err(LogicError::InsufficientFunds);
            }
            let next_quote_locked = seat.quote_locked.checked_add(q).ok_or(LogicError::Overflow)?;
            Ok(SeatState {
                base_free: seat.base_free,
                base_locked: seat.base_locked,
                quote_free: seat.quote_free - q,
                quote_locked: next_quote_locked,
                open_orders: next_open,
            })
        }
        Side::Ask => {
            // Validate `q + fee` fits in u64 so no resting Ask can poison matching with an overflow.
            let q = quote_atoms(base_lots, price_ticks, params)?;
            let fee = compute_taker_fee(q, params.taker_fee_bps)?;
            let _ = q.checked_add(fee).ok_or(LogicError::Overflow)?;
            let b = base_atoms(base_lots, params.base_lot_size)?;
            if seat.base_free < b {
                return Err(LogicError::InsufficientFunds);
            }
            let next_base_locked = seat.base_locked.checked_add(b).ok_or(LogicError::Overflow)?;
            Ok(SeatState {
                base_free: seat.base_free - b,
                base_locked: next_base_locked,
                quote_free: seat.quote_free,
                quote_locked: seat.quote_locked,
                open_orders: next_open,
            })
        }
    }
}

/// Unlock locked seat funds when cancelling a resting order on `side`.
/// Preserves total base and total quote on the seat identically.
pub fn plan_unlock_cancel(
    seat: SeatState,
    side: Side,
    base_lots: u64,
    price_ticks: u64,
    params: MarketParams,
) -> (res: Result<SeatState, LogicError>)
    requires
        params_valid(params),
    ensures
        match res {
            Ok(next) => {
                &&& base_lots > 0
                &&& price_ticks > 0
                &&& seat_base(next) == seat_base(seat)
                &&& seat_quote(next) == seat_quote(seat)
                &&& next.open_orders + 1 == seat.open_orders
                &&& match side {
                    Side::Bid => {
                        &&& next.base_free == seat.base_free
                        &&& next.base_locked == seat.base_locked
                        &&& (next.quote_locked as int)
                            + quote_atoms_spec(base_lots, price_ticks, params)
                            == (seat.quote_locked as int)
                        &&& (next.quote_free as int)
                            == (seat.quote_free as int)
                                + quote_atoms_spec(base_lots, price_ticks, params)
                    },
                    Side::Ask => {
                        &&& (next.base_locked as int)
                            + base_atoms_spec(base_lots, params.base_lot_size)
                            == (seat.base_locked as int)
                        &&& (next.base_free as int)
                            == (seat.base_free as int)
                                + base_atoms_spec(base_lots, params.base_lot_size)
                        &&& next.quote_free == seat.quote_free
                        &&& next.quote_locked == seat.quote_locked
                    },
                }
            },
            Err(_) => {
                ||| seat.open_orders == 0
                ||| base_lots == 0
                ||| price_ticks == 0
                ||| match side {
                    Side::Bid => {
                        ||| quote_atoms_spec(base_lots, price_ticks, params) > u64::MAX as int
                        ||| (seat.quote_locked as int)
                            < quote_atoms_spec(base_lots, price_ticks, params)
                        ||| (seat.quote_free as int)
                            + quote_atoms_spec(base_lots, price_ticks, params)
                            > u64::MAX as int
                    },
                    Side::Ask => {
                        ||| base_atoms_spec(base_lots, params.base_lot_size) > u64::MAX as int
                        ||| (seat.base_locked as int)
                            < base_atoms_spec(base_lots, params.base_lot_size)
                        ||| (seat.base_free as int)
                            + base_atoms_spec(base_lots, params.base_lot_size)
                            > u64::MAX as int
                    },
                }
            },
        },
{
    let next_open = seat
        .open_orders
        .checked_sub(1)
        .ok_or(LogicError::InvalidOrderCount)?;
    match side {
        Side::Bid => {
            let q = quote_atoms(base_lots, price_ticks, params)?;
            let next_quote_locked = seat
                .quote_locked
                .checked_sub(q)
                .ok_or(LogicError::Overflow)?;
            let next_quote_free = seat.quote_free.checked_add(q).ok_or(LogicError::Overflow)?;
            Ok(SeatState {
                base_free: seat.base_free,
                base_locked: seat.base_locked,
                quote_free: next_quote_free,
                quote_locked: next_quote_locked,
                open_orders: next_open,
            })
        }
        Side::Ask => {
            if price_ticks == 0 {
                return Err(LogicError::ZeroPrice);
            }
            let b = base_atoms(base_lots, params.base_lot_size)?;
            let next_base_locked = seat
                .base_locked
                .checked_sub(b)
                .ok_or(LogicError::Overflow)?;
            let next_base_free = seat.base_free.checked_add(b).ok_or(LogicError::Overflow)?;
            Ok(SeatState {
                base_free: next_base_free,
                base_locked: next_base_locked,
                quote_free: seat.quote_free,
                quote_locked: seat.quote_locked,
                open_orders: next_open,
            })
        }
    }
}

/// Settle one fill step between distinct maker and taker seats.
///
/// Exact conservation guarantees:
/// - `seat_base(next_maker) + seat_base(next_taker) == seat_base(maker) + seat_base(taker)`
/// - `seat_quote(next_maker) + seat_quote(next_taker) + next_totals.collected_quote_fees
///     == seat_quote(maker) + seat_quote(taker) + totals.collected_quote_fees`
/// - `next_totals.total_base_locked == totals.total_base_locked`
/// - `market_quote_custody(next_totals) == market_quote_custody(totals)`
#[allow(clippy::too_many_arguments)]
pub fn plan_fill_distinct(
    maker: SeatState,
    taker: SeatState,
    totals: MarketTotals,
    taker_side: Side,
    fill_lots: u64,
    maker_price_ticks: u64,
    maker_fully_filled: bool,
    params: MarketParams,
) -> (res: Result<(SeatState, SeatState, MarketTotals), LogicError>)
    requires
        params_valid(params),
    ensures
        match res {
            Ok((next_maker, next_taker, next_totals)) => {
                &&& fill_lots > 0
                &&& maker_price_ticks > 0
                &&& seat_base(next_maker) + seat_base(next_taker)
                    == seat_base(maker) + seat_base(taker)
                &&& seat_quote(next_maker) + seat_quote(next_taker)
                    + (next_totals.collected_quote_fees as int)
                    == seat_quote(maker) + seat_quote(taker) + (totals.collected_quote_fees as int)
                &&& next_totals.total_base_locked == totals.total_base_locked
                &&& market_quote_custody(next_totals) == market_quote_custody(totals)
                &&& next_taker.open_orders == taker.open_orders
                &&& next_taker.base_locked == taker.base_locked
                &&& next_taker.quote_locked == taker.quote_locked
                &&& (if maker_fully_filled {
                    next_maker.open_orders + 1 == maker.open_orders
                } else {
                    next_maker.open_orders == maker.open_orders
                })
                &&& match taker_side {
                    Side::Bid => {
                        &&& next_maker.base_free == maker.base_free
                        &&& (next_maker.base_locked as int)
                            + base_atoms_spec(fill_lots, params.base_lot_size)
                            == (maker.base_locked as int)
                        &&& (next_maker.quote_free as int)
                            == (maker.quote_free as int)
                                + quote_atoms_spec(fill_lots, maker_price_ticks, params)
                        &&& next_maker.quote_free > maker.quote_free
                        &&& next_maker.quote_locked == maker.quote_locked
                        &&& (next_taker.base_free as int)
                            == (taker.base_free as int)
                                + base_atoms_spec(fill_lots, params.base_lot_size)
                        &&& next_taker.base_free > taker.base_free
                    },
                    Side::Ask => {
                        &&& (next_maker.base_free as int)
                            == (maker.base_free as int)
                                + base_atoms_spec(fill_lots, params.base_lot_size)
                        &&& next_maker.base_free > maker.base_free
                        &&& next_maker.base_locked == maker.base_locked
                        &&& next_maker.quote_free == maker.quote_free
                        &&& (next_maker.quote_locked as int)
                            + quote_atoms_spec(fill_lots, maker_price_ticks, params)
                            == (maker.quote_locked as int)
                        &&& (next_taker.base_free as int)
                            + base_atoms_spec(fill_lots, params.base_lot_size)
                            == (taker.base_free as int)
                        &&& next_taker.quote_free > taker.quote_free
                    },
                }
            },
            Err(_) => true,
        },
{
    let b = base_atoms(fill_lots, params.base_lot_size)?;
    let q = quote_atoms(fill_lots, maker_price_ticks, params)?;
    let fee = compute_taker_fee(q, params.taker_fee_bps)?;
    let next_maker_open = if maker_fully_filled {
        maker
            .open_orders
            .checked_sub(1)
            .ok_or(LogicError::InvalidOrderCount)?
    } else {
        maker.open_orders
    };
    let next_total_quote = totals
        .total_quote_locked
        .checked_sub(fee)
        .ok_or(LogicError::Overflow)?;
    let next_fees = totals
        .collected_quote_fees
        .checked_add(fee)
        .ok_or(LogicError::Overflow)?;
    match taker_side {
        Side::Bid => {
            // Taker buys base from resting Ask maker. Taker pays `q + fee` quote, receives `b` base.
            let total_debit = q.checked_add(fee).ok_or(LogicError::Overflow)?;
            if taker.quote_free < total_debit {
                return Err(LogicError::InsufficientFunds);
            }
            let next_maker_base_locked = maker
                .base_locked
                .checked_sub(b)
                .ok_or(LogicError::Overflow)?;
            let next_maker_quote_free = maker
                .quote_free
                .checked_add(q)
                .ok_or(LogicError::Overflow)?;
            let next_taker_base_free = taker
                .base_free
                .checked_add(b)
                .ok_or(LogicError::Overflow)?;
            Ok((
                SeatState {
                    base_free: maker.base_free,
                    base_locked: next_maker_base_locked,
                    quote_free: next_maker_quote_free,
                    quote_locked: maker.quote_locked,
                    open_orders: next_maker_open,
                },
                SeatState {
                    base_free: next_taker_base_free,
                    base_locked: taker.base_locked,
                    quote_free: taker.quote_free - total_debit,
                    quote_locked: taker.quote_locked,
                    open_orders: taker.open_orders,
                },
                MarketTotals {
                    total_base_locked: totals.total_base_locked,
                    total_quote_locked: next_total_quote,
                    collected_quote_fees: next_fees,
                },
            ))
        }
        Side::Ask => {
            // Taker sells base to resting Bid maker. Taker pays `b` base, receives `q - fee` quote.
            if taker.base_free < b {
                return Err(LogicError::InsufficientFunds);
            }
            if q <= fee {
                return Err(LogicError::ZeroAmount);
            }
            let net_quote = q - fee;
            let next_maker_quote_locked = maker
                .quote_locked
                .checked_sub(q)
                .ok_or(LogicError::Overflow)?;
            let next_maker_base_free = maker
                .base_free
                .checked_add(b)
                .ok_or(LogicError::Overflow)?;
            let next_taker_quote_free = taker
                .quote_free
                .checked_add(net_quote)
                .ok_or(LogicError::Overflow)?;
            Ok((
                SeatState {
                    base_free: next_maker_base_free,
                    base_locked: maker.base_locked,
                    quote_free: maker.quote_free,
                    quote_locked: next_maker_quote_locked,
                    open_orders: next_maker_open,
                },
                SeatState {
                    base_free: taker.base_free - b,
                    base_locked: taker.base_locked,
                    quote_free: next_taker_quote_free,
                    quote_locked: taker.quote_locked,
                    open_orders: taker.open_orders,
                },
                MarketTotals {
                    total_base_locked: totals.total_base_locked,
                    total_quote_locked: next_total_quote,
                    collected_quote_fees: next_fees,
                },
            ))
        }
    }
}

/// Self-trade prevention (`CancelMaker`): unlock `fill_lots` of the maker's own
/// resting order back into free balance with zero fee and zero net balance change.
pub fn plan_fill_self_trade(
    maker: SeatState,
    resting_side: Side,
    fill_lots: u64,
    maker_price_ticks: u64,
    maker_fully_filled: bool,
    params: MarketParams,
) -> (res: Result<SeatState, LogicError>)
    requires
        params_valid(params),
    ensures
        match res {
            Ok(next) => {
                &&& fill_lots > 0
                &&& maker_price_ticks > 0
                &&& seat_base(next) == seat_base(maker)
                &&& seat_quote(next) == seat_quote(maker)
                &&& (if maker_fully_filled {
                    next.open_orders + 1 == maker.open_orders
                } else {
                    next.open_orders == maker.open_orders
                })
                &&& match resting_side {
                    Side::Bid => {
                        &&& next.base_free == maker.base_free
                        &&& next.base_locked == maker.base_locked
                        &&& (next.quote_locked as int)
                            + quote_atoms_spec(fill_lots, maker_price_ticks, params)
                            == (maker.quote_locked as int)
                        &&& (next.quote_free as int)
                            == (maker.quote_free as int)
                                + quote_atoms_spec(fill_lots, maker_price_ticks, params)
                    },
                    Side::Ask => {
                        &&& (next.base_locked as int)
                            + base_atoms_spec(fill_lots, params.base_lot_size)
                            == (maker.base_locked as int)
                        &&& (next.base_free as int)
                            == (maker.base_free as int)
                                + base_atoms_spec(fill_lots, params.base_lot_size)
                        &&& next.quote_free == maker.quote_free
                        &&& next.quote_locked == maker.quote_locked
                    },
                }
            },
            Err(_) => true,
        },
{
    let next_open = if maker_fully_filled {
        maker
            .open_orders
            .checked_sub(1)
            .ok_or(LogicError::InvalidOrderCount)?
    } else {
        maker.open_orders
    };
    match resting_side {
        Side::Bid => {
            let q = quote_atoms(fill_lots, maker_price_ticks, params)?;
            let next_quote_locked = maker
                .quote_locked
                .checked_sub(q)
                .ok_or(LogicError::Overflow)?;
            let next_quote_free = maker.quote_free.checked_add(q).ok_or(LogicError::Overflow)?;
            Ok(SeatState {
                base_free: maker.base_free,
                base_locked: maker.base_locked,
                quote_free: next_quote_free,
                quote_locked: next_quote_locked,
                open_orders: next_open,
            })
        }
        Side::Ask => {
            if maker_price_ticks == 0 {
                return Err(LogicError::ZeroPrice);
            }
            let b = base_atoms(fill_lots, params.base_lot_size)?;
            let next_base_locked = maker
                .base_locked
                .checked_sub(b)
                .ok_or(LogicError::Overflow)?;
            let next_base_free = maker.base_free.checked_add(b).ok_or(LogicError::Overflow)?;
            Ok(SeatState {
                base_free: next_base_free,
                base_locked: next_base_locked,
                quote_free: maker.quote_free,
                quote_locked: maker.quote_locked,
                open_orders: next_open,
            })
        }
    }
}

/// Settlement result for one fill step of a wallet-to-wallet `Swap` (no taker seat).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalletSwapStep {
    pub next_maker: SeatState,
    pub next_totals: MarketTotals,
    /// Tokens transferred from taker wallet into the vault (quote for Bid, base for Ask).
    pub taker_in_atoms: u64,
    /// Tokens transferred from the vault to the taker wallet (base for Bid, quote for Ask).
    pub taker_out_atoms: u64,
    pub fee_atoms: u64,
}

/// Settle one fill step for a crankless wallet-to-wallet swap where the taker
/// settles directly against SPL vaults without opening a seat.
pub fn plan_wallet_swap_fill(
    maker: SeatState,
    totals: MarketTotals,
    taker_side: Side,
    fill_lots: u64,
    maker_price_ticks: u64,
    maker_fully_filled: bool,
    params: MarketParams,
) -> (res: Result<WalletSwapStep, LogicError>)
    requires
        params_valid(params),
    ensures
        match res {
            Ok(step) => {
                &&& fill_lots > 0
                &&& maker_price_ticks > 0
                &&& step.taker_in_atoms > 0
                &&& step.taker_out_atoms > 0
                &&& (step.next_totals.collected_quote_fees as int)
                    == (totals.collected_quote_fees as int) + (step.fee_atoms as int)
                &&& (if maker_fully_filled {
                    step.next_maker.open_orders + 1 == maker.open_orders
                } else {
                    step.next_maker.open_orders == maker.open_orders
                })
                &&& match taker_side {
                    Side::Bid => {
                        &&& step.next_maker.base_free == maker.base_free
                        &&& (step.next_maker.base_locked as int)
                            + base_atoms_spec(fill_lots, params.base_lot_size)
                            == (maker.base_locked as int)
                        &&& (step.next_maker.quote_free as int)
                            == (maker.quote_free as int)
                                + quote_atoms_spec(fill_lots, maker_price_ticks, params)
                        &&& step.next_maker.quote_locked == maker.quote_locked
                        &&& (step.taker_out_atoms as int)
                            == base_atoms_spec(fill_lots, params.base_lot_size)
                        &&& (step.taker_in_atoms as int)
                            == quote_atoms_spec(fill_lots, maker_price_ticks, params)
                                + (step.fee_atoms as int)
                        // Vault base delta == -taker_out; seat base delta == -taker_out.
                        &&& seat_base(step.next_maker) + (step.taker_out_atoms as int)
                            == seat_base(maker)
                        &&& (step.next_totals.total_base_locked as int)
                            + (step.taker_out_atoms as int)
                            == (totals.total_base_locked as int)
                        // Vault quote delta == +taker_in == +maker_credit + fee.
                        &&& seat_quote(step.next_maker) + (step.fee_atoms as int)
                            == seat_quote(maker) + (step.taker_in_atoms as int)
                        &&& market_quote_custody(step.next_totals)
                            == market_quote_custody(totals) + (step.taker_in_atoms as int)
                    },
                    Side::Ask => {
                        &&& (step.next_maker.base_free as int)
                            == (maker.base_free as int)
                                + base_atoms_spec(fill_lots, params.base_lot_size)
                        &&& step.next_maker.base_locked == maker.base_locked
                        &&& step.next_maker.quote_free == maker.quote_free
                        &&& (step.next_maker.quote_locked as int)
                            + quote_atoms_spec(fill_lots, maker_price_ticks, params)
                            == (maker.quote_locked as int)
                        &&& (step.taker_in_atoms as int)
                            == base_atoms_spec(fill_lots, params.base_lot_size)
                        &&& (step.taker_out_atoms as int) + (step.fee_atoms as int)
                            == quote_atoms_spec(fill_lots, maker_price_ticks, params)
                        // Vault base delta == +taker_in; seat base delta == +taker_in.
                        &&& seat_base(step.next_maker)
                            == seat_base(maker) + (step.taker_in_atoms as int)
                        &&& (step.next_totals.total_base_locked as int)
                            == (totals.total_base_locked as int) + (step.taker_in_atoms as int)
                        // Vault quote delta == -taker_out; maker_debit == taker_out + fee.
                        &&& seat_quote(step.next_maker) + (step.taker_out_atoms as int)
                            + (step.fee_atoms as int)
                            == seat_quote(maker)
                        &&& market_quote_custody(step.next_totals) + (step.taker_out_atoms as int)
                            == market_quote_custody(totals)
                    },
                }
            },
            Err(_) => true,
        },
{
    let b = base_atoms(fill_lots, params.base_lot_size)?;
    let q = quote_atoms(fill_lots, maker_price_ticks, params)?;
    let fee = compute_taker_fee(q, params.taker_fee_bps)?;
    let next_maker_open = if maker_fully_filled {
        maker
            .open_orders
            .checked_sub(1)
            .ok_or(LogicError::InvalidOrderCount)?
    } else {
        maker.open_orders
    };
    let next_fees = totals
        .collected_quote_fees
        .checked_add(fee)
        .ok_or(LogicError::Overflow)?;
    match taker_side {
        Side::Bid => {
            // Taker sends `q + fee` quote to quote_vault, receives `b` base from base_vault.
            let taker_in = q.checked_add(fee).ok_or(LogicError::Overflow)?;
            let next_maker_base_locked = maker
                .base_locked
                .checked_sub(b)
                .ok_or(LogicError::Overflow)?;
            let next_maker_quote_free = maker
                .quote_free
                .checked_add(q)
                .ok_or(LogicError::Overflow)?;
            let next_total_base = totals
                .total_base_locked
                .checked_sub(b)
                .ok_or(LogicError::Overflow)?;
            let next_total_quote = totals
                .total_quote_locked
                .checked_add(q)
                .ok_or(LogicError::Overflow)?;
            Ok(WalletSwapStep {
                next_maker: SeatState {
                    base_free: maker.base_free,
                    base_locked: next_maker_base_locked,
                    quote_free: next_maker_quote_free,
                    quote_locked: maker.quote_locked,
                    open_orders: next_maker_open,
                },
                next_totals: MarketTotals {
                    total_base_locked: next_total_base,
                    total_quote_locked: next_total_quote,
                    collected_quote_fees: next_fees,
                },
                taker_in_atoms: taker_in,
                taker_out_atoms: b,
                fee_atoms: fee,
            })
        }
        Side::Ask => {
            // Taker sends `b` base to base_vault, receives `q - fee` quote from quote_vault.
            if q <= fee {
                return Err(LogicError::ZeroAmount);
            }
            let taker_out = q - fee;
            let next_maker_quote_locked = maker
                .quote_locked
                .checked_sub(q)
                .ok_or(LogicError::Overflow)?;
            let next_maker_base_free = maker
                .base_free
                .checked_add(b)
                .ok_or(LogicError::Overflow)?;
            let next_total_base = totals
                .total_base_locked
                .checked_add(b)
                .ok_or(LogicError::Overflow)?;
            let next_total_quote = totals
                .total_quote_locked
                .checked_sub(q)
                .ok_or(LogicError::Overflow)?;
            Ok(WalletSwapStep {
                next_maker: SeatState {
                    base_free: next_maker_base_free,
                    base_locked: maker.base_locked,
                    quote_free: maker.quote_free,
                    quote_locked: next_maker_quote_locked,
                    open_orders: next_maker_open,
                },
                next_totals: MarketTotals {
                    total_base_locked: next_total_base,
                    total_quote_locked: next_total_quote,
                    collected_quote_fees: next_fees,
                },
                taker_in_atoms: b,
                taker_out_atoms: taker_out,
                fee_atoms: fee,
            })
        }
    }
}

/// Check that a seat has zero balances and zero open orders before closing.
pub fn check_seat_closeable(seat: SeatState) -> (res: Result<(), LogicError>)
    ensures
        res.is_ok()
            <==> (seat.base_free == 0 && seat.base_locked == 0 && seat.quote_free == 0
                && seat.quote_locked == 0 && seat.open_orders == 0),
{
    if seat.open_orders != 0 {
        return Err(LogicError::OpenOrdersRemaining);
    }
    if seat.base_free != 0 || seat.base_locked != 0 || seat.quote_free != 0 || seat.quote_locked != 0 {
        return Err(LogicError::InsufficientFunds);
    }
    Ok(())
}

/// Minimum spare threshold check: shrink an account when spare bytes reach `RECLAIM_SPARE_THRESHOLD`.
pub fn should_reclaim_rent(physical_len: usize, used_len: usize) -> (reclaim: bool)
    ensures
        reclaim == (physical_len >= used_len && physical_len - used_len >= RECLAIM_SPARE_THRESHOLD),
{
    physical_len >= used_len && (physical_len - used_len) >= RECLAIM_SPARE_THRESHOLD
}

/// Verus proof: bid keys strictly order higher prices and earlier sequences at the tail.
#[cfg(verus_only)]
pub proof fn bid_key_price_time_order(p1: u64, s1: u64, p2: u64, s2: u64)
    requires
        p1 > p2 || (p1 == p2 && s1 < s2),
    ensures
        (((p1 as u128) << 64u128) | ((u64::MAX - s1) as u128))
            > (((p2 as u128) << 64u128) | ((u64::MAX - s2) as u128)),
{
    assert((((p1 as u128) << 64u128) | ((u64::MAX - s1) as u128))
        > (((p2 as u128) << 64u128) | ((u64::MAX - s2) as u128))) by (bit_vector)
        requires
            p1 > p2 || (p1 == p2 && s1 < s2);
}

/// Verus proof: ask keys strictly order lower prices and earlier sequences at the tail.
#[cfg(verus_only)]
pub proof fn ask_key_price_time_order(p1: u64, s1: u64, p2: u64, s2: u64)
    requires
        p1 < p2 || (p1 == p2 && s1 < s2),
    ensures
        ((((u64::MAX - p1) as u128) << 64u128) | ((u64::MAX - s1) as u128))
            > ((((u64::MAX - p2) as u128) << 64u128) | ((u64::MAX - s2) as u128)),
{
    assert(((((u64::MAX - p1) as u128) << 64u128) | ((u64::MAX - s1) as u128))
        > ((((u64::MAX - p2) as u128) << 64u128) | ((u64::MAX - s2) as u128))) by (bit_vector)
        requires
            p1 < p2 || (p1 == p2 && s1 < s2);
}

/// Verus proof: exact additivity of quote atoms across split/partial fills (zero rounding drift).
#[cfg(verus_only)]
pub proof fn quote_atoms_additive(a: u64, b: u64, price_ticks: u64, params: MarketParams)
    requires
        (a as int) + (b as int) <= u64::MAX as int,
    ensures
        quote_atoms_spec((a + b) as u64, price_ticks, params)
            == quote_atoms_spec(a, price_ticks, params) + quote_atoms_spec(b, price_ticks, params),
{
    assert(
        (((a + b) as int) * (price_ticks as int) * (params.tick_size as int) * (params.quote_lot_size as int))
            == ((a as int) * (price_ticks as int) * (params.tick_size as int) * (params.quote_lot_size as int))
                + ((b as int) * (price_ticks as int) * (params.tick_size as int) * (params.quote_lot_size as int))
    ) by (nonlinear_arith);
}

/// Verus proof: exact additivity of base atoms across split/partial fills.
#[cfg(verus_only)]
pub proof fn base_atoms_additive(a: u64, b: u64, base_lot_size: u64)
    requires
        (a as int) + (b as int) <= u64::MAX as int,
    ensures
        base_atoms_spec((a + b) as u64, base_lot_size)
            == base_atoms_spec(a, base_lot_size) + base_atoms_spec(b, base_lot_size),
{
    assert(
        (((a + b) as int) * (base_lot_size as int))
            == ((a as int) * (base_lot_size as int)) + ((b as int) * (base_lot_size as int))
    ) by (nonlinear_arith);
}

/// Verus proof: `encode_order_key` and `decode_order_key` round-trip and preserve
/// strict price-time priority for both Bid and Ask sides.
#[cfg(verus_only)]
pub fn verify_order_key_roundtrip_and_priority(side: Side, p1: u64, s1: u64, p2: u64, s2: u64) {
    let k1 = encode_order_key(side, p1, s1);
    let k2 = encode_order_key(side, p2, s2);
    let (decoded_price, decoded_seq) = decode_order_key(side, k1);
    assert(decoded_price == p1 && decoded_seq == s1);
    match side {
        Side::Bid => {
            if p1 > p2 || (p1 == p2 && s1 < s2) {
                proof {
                    bid_key_price_time_order(p1, s1, p2, s2);
                }
                assert(k1 > k2);
            }
        }
        Side::Ask => {
            if p1 < p2 || (p1 == p2 && s1 < s2) {
                proof {
                    ask_key_price_time_order(p1, s1, p2, s2);
                }
                assert(k1 > k2);
            }
        }
    }
}

/// End-to-end non-vacuous Verus composition proof (Bid maker + Ask taker):
/// deposit -> lock bid -> deposit -> partial fill -> cancel remainder (asserted `Ok`
/// with `quote_locked == 0`) -> full withdrawal (asserted `Ok`) -> `check_seat_closeable(m5).is_ok()`.
#[cfg(verus_only)]
pub fn verify_full_clob_lifecycle_conservation(
    params: MarketParams,
    price_ticks: u64,
    bid_lots: u64,
    fill_lots: u64,
    maker_quote_deposit: u64,
    taker_base_deposit: u64,
)
    requires
        params_valid(params),
        fill_lots > 0,
        bid_lots > fill_lots,
        price_ticks > 0,
{
    let empty_seat = SeatState {
        base_free: 0,
        base_locked: 0,
        quote_free: 0,
        quote_locked: 0,
        open_orders: 0,
    };
    let t0 = MarketTotals {
        total_base_locked: 0,
        total_quote_locked: 0,
        collected_quote_fees: 0,
    };
    if let Ok((m1, t1)) = plan_deposit(empty_seat, t0, 0, maker_quote_deposit) {
        if let Ok((tk1, t2)) = plan_deposit(empty_seat, t1, taker_base_deposit, 0) {
            if let Ok(m2) = plan_lock_order(m1, Side::Bid, bid_lots, price_ticks, params) {
                if let Ok((m3, tk2, t3)) = plan_fill_distinct(
                    m2,
                    tk1,
                    t2,
                    Side::Ask,
                    fill_lots,
                    price_ticks,
                    false,
                    params,
                ) {
                    let rem = bid_lots - fill_lots;
                    proof {
                        quote_atoms_additive(fill_lots, rem, price_ticks, params);
                    }
                    let cancel_res = plan_unlock_cancel(m3, Side::Bid, rem, price_ticks, params);
                    assert(cancel_res.is_ok());
                    let m4 = cancel_res.unwrap();
                    assert(m4.base_locked == 0);
                    assert(m4.quote_locked == 0);
                    assert(m4.open_orders == 0);
                    assert(seat_base(m4) + seat_base(tk2) == taker_base_deposit as int);
                    assert(t3.total_base_locked as int == taker_base_deposit as int);
                    assert(
                        seat_quote(m4) + seat_quote(tk2) + (t3.collected_quote_fees as int)
                            == maker_quote_deposit as int
                    );
                    assert(market_quote_custody(t3) == maker_quote_deposit as int);

                    let wd_maker = plan_withdraw(m4, t3, m4.base_free, m4.quote_free);
                    assert(wd_maker.is_ok());
                    let (m5, t4) = wd_maker.unwrap();
                    let close_maker = check_seat_closeable(m5);
                    assert(close_maker.is_ok());

                    let wd_taker = plan_withdraw(tk2, t4, tk2.base_free, tk2.quote_free);
                    assert(wd_taker.is_ok());
                    let (tk3, t5) = wd_taker.unwrap();
                    let close_taker = check_seat_closeable(tk3);
                    assert(close_taker.is_ok());
                    assert(t5.total_base_locked == 0);
                    assert(t5.total_quote_locked == 0);
                    assert(
                        (m4.base_free as int) + (tk2.base_free as int)
                            == taker_base_deposit as int
                    );
                    assert(
                        (m4.quote_free as int) + (tk2.quote_free as int)
                            + (t5.collected_quote_fees as int)
                            == maker_quote_deposit as int
                    );
                }
            }
        }
    }
}

/// Companion non-vacuous Verus composition proof (Ask maker + Bid taker + Bid wallet swap):
/// deposit -> lock ask -> Bid taker partial fill -> Bid wallet swap partial fill ->
/// cancel remainder (asserted `Ok` with `base_locked == 0`) -> full withdrawal -> `check_seat_closeable`.
#[cfg(verus_only)]
pub fn verify_ask_maker_and_wallet_swap_conservation(
    params: MarketParams,
    price_ticks: u64,
    ask_lots: u64,
    fill_lots: u64,
    swap_lots: u64,
    maker_base_deposit: u64,
    taker_quote_deposit: u64,
)
    requires
        params_valid(params),
        fill_lots > 0,
        swap_lots > 0,
        (fill_lots as int) + (swap_lots as int) < (ask_lots as int),
        price_ticks > 0,
{
    let empty_seat = SeatState {
        base_free: 0,
        base_locked: 0,
        quote_free: 0,
        quote_locked: 0,
        open_orders: 0,
    };
    let t0 = MarketTotals {
        total_base_locked: 0,
        total_quote_locked: 0,
        collected_quote_fees: 0,
    };
    if let Ok((m1, t1)) = plan_deposit(empty_seat, t0, maker_base_deposit, 0) {
        if let Ok((tk1, t2)) = plan_deposit(empty_seat, t1, 0, taker_quote_deposit) {
            if let Ok(m2) = plan_lock_order(m1, Side::Ask, ask_lots, price_ticks, params) {
                if let Ok((m3, tk2, t3)) = plan_fill_distinct(
                    m2,
                    tk1,
                    t2,
                    Side::Bid,
                    fill_lots,
                    price_ticks,
                    false,
                    params,
                ) {
                    if let Ok(step) = plan_wallet_swap_fill(
                        m3,
                        t3,
                        Side::Bid,
                        swap_lots,
                        price_ticks,
                        false,
                        params,
                    ) {
                        let filled_total = fill_lots + swap_lots;
                        let rem = ask_lots - filled_total;
                        proof {
                            base_atoms_additive(fill_lots, swap_lots, params.base_lot_size);
                            base_atoms_additive(filled_total, rem, params.base_lot_size);
                        }
                        let cancel_res = plan_unlock_cancel(
                            step.next_maker,
                            Side::Ask,
                            rem,
                            price_ticks,
                            params,
                        );
                        assert(cancel_res.is_ok());
                        let m4 = cancel_res.unwrap();
                        assert(m4.base_locked == 0);
                        assert(m4.quote_locked == 0);
                        assert(m4.open_orders == 0);
                        assert(
                            seat_base(m4) + seat_base(tk2) + (step.taker_out_atoms as int)
                                == maker_base_deposit as int
                        );
                        assert(
                            (step.next_totals.total_base_locked as int)
                                + (step.taker_out_atoms as int)
                                == maker_base_deposit as int
                        );
                        assert(
                            seat_quote(m4) + seat_quote(tk2)
                                + (step.next_totals.collected_quote_fees as int)
                                == (taker_quote_deposit as int) + (step.taker_in_atoms as int)
                        );
                        assert(
                            market_quote_custody(step.next_totals)
                                == (taker_quote_deposit as int) + (step.taker_in_atoms as int)
                        );

                        let wd_maker =
                            plan_withdraw(m4, step.next_totals, m4.base_free, m4.quote_free);
                        assert(wd_maker.is_ok());
                        let (m5, t4) = wd_maker.unwrap();
                        let close_maker = check_seat_closeable(m5);
                        assert(close_maker.is_ok());
                        assert(
                            (t4.total_base_locked as int) == seat_base(tk2)
                        );
                        assert(
                            (t4.total_quote_locked as int) == seat_quote(tk2)
                        );
                    }
                }
            }
        }
    }
}

/// Companion non-vacuous Verus composition proof (Bid maker + Ask wallet swap):
/// deposit -> lock bid -> Ask wallet swap partial fill -> cancel remainder (asserted `Ok`
/// with `quote_locked == 0`) -> full withdrawal -> `check_seat_closeable`.
#[cfg(verus_only)]
pub fn verify_bid_maker_wallet_swap_conservation(
    params: MarketParams,
    price_ticks: u64,
    bid_lots: u64,
    swap_lots: u64,
    maker_quote_deposit: u64,
)
    requires
        params_valid(params),
        swap_lots > 0,
        bid_lots > swap_lots,
        price_ticks > 0,
{
    let empty_seat = SeatState {
        base_free: 0,
        base_locked: 0,
        quote_free: 0,
        quote_locked: 0,
        open_orders: 0,
    };
    let t0 = MarketTotals {
        total_base_locked: 0,
        total_quote_locked: 0,
        collected_quote_fees: 0,
    };
    if let Ok((m1, t1)) = plan_deposit(empty_seat, t0, 0, maker_quote_deposit) {
        if let Ok(m2) = plan_lock_order(m1, Side::Bid, bid_lots, price_ticks, params) {
            if let Ok(step) = plan_wallet_swap_fill(
                m2,
                t1,
                Side::Ask,
                swap_lots,
                price_ticks,
                false,
                params,
            ) {
                let rem = bid_lots - swap_lots;
                proof {
                    quote_atoms_additive(swap_lots, rem, price_ticks, params);
                }
                let cancel_res = plan_unlock_cancel(
                    step.next_maker,
                    Side::Bid,
                    rem,
                    price_ticks,
                    params,
                );
                assert(cancel_res.is_ok());
                let m3 = cancel_res.unwrap();
                assert(m3.base_locked == 0);
                assert(m3.quote_locked == 0);
                assert(m3.open_orders == 0);
                assert(seat_base(m3) == step.taker_in_atoms as int);
                assert(step.next_totals.total_base_locked == step.taker_in_atoms);
                assert(
                    seat_quote(m3) + (step.taker_out_atoms as int)
                        + (step.next_totals.collected_quote_fees as int)
                        == maker_quote_deposit as int
                );
                assert(
                    market_quote_custody(step.next_totals) + (step.taker_out_atoms as int)
                        == maker_quote_deposit as int
                );

                let wd = plan_withdraw(m3, step.next_totals, m3.base_free, m3.quote_free);
                assert(wd.is_ok());
                let (m4, t2) = wd.unwrap();
                let close_maker = check_seat_closeable(m4);
                assert(close_maker.is_ok());
                assert(t2.total_base_locked == 0);
                assert(t2.total_quote_locked == 0);
            }
        }
    }
}

} // verus!
