//! Typed Wire Format v2 instruction payloads for `12-percolator`.

use crate::state::{DomainId, MarketId};

/// Typed instruction enum for `12-percolator` (`0..=14`).
#[blubber::record]
#[repr(u8)]
pub enum PercolatorIx {
    InitializeClearinghouse {
        max_price_cap_bps: u16,
        min_warmup_slots: u32,
    } = 0,
    AddDomain {
        fee_bps: u16,
        warmup_slots: u32,
    } = 1,
    AddMarket {
        domain_id: DomainId,
        oracle_price_e6: u64,
        oracle_price_cap_bps: u16,
        imr_bps: u16,
        mmr_bps: u16,
    } = 2,
    OpenTrader {
        domain_id: DomainId,
    } = 3,
    DepositCapital {
        amount: u64,
    } = 4,
    WithdrawCapital {
        amount: u64,
    } = 5,
    UpdateOracle {
        market_id: MarketId,
        new_price_e6: u64,
        funding_delta_e9: i64,
    } = 6,
    TradePerp {
        market_id: MarketId,
        delta_size_e6: i64,
    } = 7,
    WarmupAndWithdrawPnl {
        claim_e6: u64,
    } = 8,
    Liquidate {
        market_id: MarketId,
    } = 9,
    LpInsurance {
        is_deposit: bool,
        amount_or_shares: u64,
    } = 10,
    MigrateTraderV1ToV2 = 11,
    CloseTrader = 12,
    SetPaused {
        paused: bool,
    } = 13,
    OpenTraderV1 {
        domain_id: DomainId,
    } = 14,
}
