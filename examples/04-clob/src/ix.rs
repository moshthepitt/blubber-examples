//! Typed Wire Format v2 instruction payloads for `04-clob`.

use blubber::{Address, List, Str};

use crate::logic::Side;

/// Order side (`1 B` fixed) matching `logic::Side`.
#[blubber::record(fixed)]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderSide {
    Bid = 0,
    Ask = 1,
}

impl From<OrderSide> for Side {
    #[inline(always)]
    fn from(s: OrderSide) -> Self {
        match s {
            OrderSide::Bid => Side::Bid,
            OrderSide::Ask => Side::Ask,
        }
    }
}

impl From<Side> for OrderSide {
    #[inline(always)]
    fn from(s: Side) -> Self {
        match s {
            Side::Bid => OrderSide::Bid,
            Side::Ask => OrderSide::Ask,
        }
    }
}

/// Execution time-in-force mode (`1 B` fixed).
#[blubber::record(fixed)]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderType {
    Limit = 0,
    PostOnly = 1,
    ImmediateOrCancel = 2,
    FillOrKill = 3,
}

/// Self-trade prevention policy (`1 B` fixed).
#[blubber::record(fixed)]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelfTradeBehavior {
    CancelMaker = 0,
    Abort = 1,
}

/// Target account for [`ClobIx::ReclaimRent`] (`1 B` fixed).
#[blubber::record(fixed)]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReclaimTarget {
    Bids = 0,
    Asks = 1,
    Seats = 2,
}

/// Single PostOnly order inside [`BatchUpdateParams`] (`24 B` fixed).
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PostOrder {
    pub price_ticks: u64,
    pub base_lots: u64,
    pub client_order_id: u64,
}

/// Parameters for [`ClobIx::CreateMarket`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct CreateMarketParams {
    pub base_lot_size: u64,
    pub quote_lot_size: u64,
    pub tick_size: u64,
    pub taker_fee_bps: u16,
    pub label: Str,
}

/// Parameters for [`ClobIx::BatchUpdate`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct BatchUpdateParams {
    pub side: OrderSide,
    pub cancel_keys: List<u128>,
    pub post_orders: List<PostOrder>,
}

/// Typed instruction enum for `04-clob` (`0..=12`).
#[blubber::record]
#[repr(u8)]
pub enum ClobIx {
    CreateMarket(CreateMarketParams) = 0,
    OpenSeat = 1,
    Deposit {
        base_amount: u64,
        quote_amount: u64,
    } = 2,
    Withdraw {
        base_amount: u64,
        quote_amount: u64,
    } = 3,
    PlaceOrder {
        side: OrderSide,
        order_type: OrderType,
        price_ticks: u64,
        base_lots: u64,
        client_order_id: u64,
        max_fills: u8,
        stp: SelfTradeBehavior,
    } = 4,
    CancelOrder {
        side: OrderSide,
        order_key: u128,
    } = 5,
    BatchUpdate(BatchUpdateParams) = 6,
    Swap {
        side: OrderSide,
        limit_price_ticks: u64,
        base_lots: u64,
        max_in_atoms: u64,
        min_out_atoms: u64,
        max_fills: u8,
    } = 7,
    ReclaimRent {
        target: ReclaimTarget,
    } = 8,
    CloseSeat {
        seat_owner: Address,
    } = 9,
    WithdrawFees {
        amount: u64,
    } = 10,
    SetPaused {
        paused: bool,
    } = 11,
    CloseMarket = 12,
}
