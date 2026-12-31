//! Typed Wire Format v2 instruction payloads for `09-margin-account`.

use blubber::{Address, Str};

use crate::state::{MarginMode, MarketId};

/// Parameters for [`MarginIx::UpsertMarket`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct UpsertMarketParams {
    pub market_id: MarketId,
    pub mint: Address,
    pub price_e6: u64,
    pub cum_funding_e6: i64,
    pub init_asset_weight_bps: u16,
    pub maint_asset_weight_bps: u16,
    pub init_liab_weight_bps: u16,
    pub maint_liab_weight_bps: u16,
    pub liq_bonus_bps: u16,
    pub flags: u8,
}

/// Liquidation action for [`MarginIx::Liquidate`] (`13 B` fixed, padded).
#[blubber::record(fixed, padded)]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiqAction {
    Spot {
        debt: MarketId,
        coll: MarketId,
        max_repay: u64,
    } = 0,
    Perp {
        market: MarketId,
        max_base: u64,
    } = 1,
}

/// Typed instruction enum for `09-margin-account` (`0..=11`).
#[blubber::record]
#[repr(u8)]
pub enum MarginIx {
    InitRegistry = 0,
    UpsertMarket(UpsertMarketParams) = 1,
    InitMarginV1 {
        subaccount_id: u16,
        initial_deposit: u64,
        label: Str,
    } = 2,
    UpgradeV1ToV2 = 3,
    InitMargin {
        subaccount_id: u16,
        margin_mode: MarginMode,
        max_margin_ratio_bps: u16,
        label: Str,
    } = 4,
    Deposit {
        market_id: MarketId,
        amount: u64,
    } = 5,
    Withdraw {
        market_id: MarketId,
        amount: u64,
    } = 6,
    TradePerp {
        market_id: MarketId,
        base_qty: u64,
        trade_price_e6: u64,
    } = 7,
    SettlePnl {
        market_id: MarketId,
        amount_arg: u64,
    } = 8,
    Liquidate(LiqAction) = 9,
    UpdateConfig {
        margin_mode: MarginMode,
        max_margin_ratio_bps: u16,
        reduce_only: bool,
        label: Str,
    } = 10,
    CloseMargin = 11,
}
