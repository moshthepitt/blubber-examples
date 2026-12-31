//! Typed Wire Format v2 instruction payloads for `08-prediction-market`.

use blubber::{Address, FixedOption, List, Str};

/// Trade side (`1 B` fixed).
#[blubber::record(fixed)]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TradeSide {
    BuyYes = 0,
    SellYes = 1,
    BuyNo = 2,
}

/// Parameters for [`MarketIx::CreateMarket`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct CreateMarketParams {
    pub market_id: u64,
    pub arbiter: Address,
    pub close_ts: i64,
    pub liveness_secs: u32,
    pub fee_bps: u16,
    pub bond_amount: u64,
    pub initial_liquidity: u64,
    pub question: Str,
    pub labels: List<Str>,
}

/// Typed instruction enum for `08-prediction-market` (`0..=12`).
#[blubber::record]
#[repr(u8)]
pub enum MarketIx {
    CreateMarket(CreateMarketParams) = 0,
    AddOutcomes {
        initial_liquidity: u64,
        labels: List<Str>,
    } = 1,
    InitPortfolio = 2,
    Trade {
        side: TradeSide,
        outcome: u8,
        amount: u64,
        limit: u64,
    } = 3,
    ReleaseCollateral {
        amount: u64,
    } = 4,
    ProposeOutcome {
        outcome: FixedOption<u8>,
        evidence_uri: Str,
    } = 5,
    UpdateEvidence {
        evidence_uri: Str,
    } = 6,
    DisputeOutcome {
        dispute_reason: Str,
    } = 7,
    ResolveMarket {
        outcome: FixedOption<u8>,
    } = 8,
    Redeem = 9,
    WithdrawLpAndFees = 10,
    CloseMarket = 11,
    ClosePortfolio = 12,
}
