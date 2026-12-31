//! Blubber account and record schemas for `09-margin-account`.
//!
//! Layout highlights:
//! - `MarketConfig` is pure `Pod` (`76 B`, `flags: u8` instead of `bool`), so
//!   `MarketRegistry::cpi_locked` validates in `O(1)` even with 50+ markets.
//! - `MarginAccountV1` (`semantic_epoch = 1`, `99 B` empty) and `MarginAccountV2`
//!   (`semantic_epoch = 2`, `107 B` empty, `+8 B` fixed prefix) share an identical
//!   variable tail (`spots`, `perps`, `label`) so `UpgradeV1ToV2` migrates live
//!   same-PDA accounts in place with zero heap and zero `unsafe`.

use blubber::{Address, Map, Str};

/// Domain-separated 16-bit market identifier (`0` is always the quote USDC market).
#[blubber::newtype(repr = u16)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MarketId(pub u16);

/// Canonical market identifier for the quote asset (USDC, $1.00 fixed weight).
pub const QUOTE_MARKET_ID: MarketId = MarketId(0);

/// `MarketConfig.flags` bit: spot deposits, borrows, and withdrawals are enabled.
pub const FLAG_SPOT: u8 = 1 << 0;
/// `MarketConfig.flags` bit: perpetual futures trading and PnL settlement are enabled.
pub const FLAG_PERP: u8 = 1 << 1;
/// `MarketConfig.flags` bit: market is paused (blocks deposits, withdrawals, trades, settlements, liquidations).
pub const FLAG_PAUSED: u8 = 1 << 2;
/// Mask of all recognized `MarketConfig.flags` bits.
pub const VALID_MARKET_FLAGS: u8 = FLAG_SPOT | FLAG_PERP | FLAG_PAUSED;

/// Account margin isolation mode (`3 B` fixed padded enum).
#[blubber::record(fixed, padded)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MarginMode {
    /// All spot and perp positions share unified cross-margin collateral.
    Cross = 0,
    /// Only the quote market and `market` may hold spot or perp positions.
    Isolated { market: MarketId } = 1,
}

/// Pure `Pod` per-market oracle, risk, and vault accounting configuration (`76 B`).
///
/// Using a `flags: u8` bitfield instead of `bool` fields keeps `MarketConfig` pure `Pod`,
/// making `Map<MarketId, MarketConfig>` verify in `O(1)` inside `MarketRegistry::cpi_locked`.
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarketConfig {
    /// SPL Token mint for spot collateral/borrows (`Address::default()` for perp-only markets).
    pub mint: Address,
    /// Oracle mark price in quote base units per `1_000_000` base units (`1e6` scale).
    pub price_e6: u64,
    /// Cumulative funding index per `1_000_000` base units (positive = longs pay shorts).
    pub cum_funding_e6: i64,
    /// Net SPL token liquidity accounted in the registry vault (`sum(deposits) - sum(withdraws)`).
    pub net_balance: u64,
    /// Segregated quote surplus funded by flat negative perp realizations on THIS market.
    /// Prevents insolvent perp markets from draining flat-perp surplus funded on solvent markets.
    pub perp_surplus_e6: u64,
    /// Initial collateral weight in basis points (`<= maint_asset_weight_bps <= 10_000`).
    pub init_asset_weight_bps: u16,
    /// Maintenance collateral weight in basis points (`<= 10_000`).
    pub maint_asset_weight_bps: u16,
    /// Initial liability weight in basis points (`>= maint_liab_weight_bps >= 10_000`).
    pub init_liab_weight_bps: u16,
    /// Maintenance liability weight in basis points (`>= 10_000`).
    pub maint_liab_weight_bps: u16,
    /// Liquidation bonus in basis points (subject to the anti-bad-debt weight gap).
    pub liq_bonus_bps: u16,
    /// Canonical ATA bump for the registry-owned SPL Token vault (`0` for perp-only markets).
    pub vault_bump: u8,
    /// Bitfield: `FLAG_SPOT (1) | FLAG_PERP (2) | FLAG_PAUSED (4)`.
    pub flags: u8,
}

impl MarketConfig {
    #[inline(always)]
    pub const fn spot_enabled(&self) -> bool {
        (self.flags & FLAG_SPOT) != 0
    }

    #[inline(always)]
    pub const fn perp_enabled(&self) -> bool {
        (self.flags & FLAG_PERP) != 0
    }

    #[inline(always)]
    pub const fn is_paused(&self) -> bool {
        (self.flags & FLAG_PAUSED) != 0
    }
}

/// Protocol-wide market registry and SPL vault authority PDA (`seeds = [b"registry", admin]`).
#[blubber::account]
pub struct MarketRegistry {
    /// Registry administrator authorized to list markets and update oracle/funding/risk params.
    pub admin: Address,
    /// Quote SPL Token mint (USDC) pinned to `QUOTE_MARKET_ID`.
    pub quote_mint: Address,
    /// Canonical PDA bump for this `MarketRegistry`.
    pub bump: u8,
    /// Sparse sorted map of all listed spot and perp markets (`78 B` per market).
    pub markets: Map<MarketId, MarketConfig>,
}

/// Signed per-market spot position (`8 B` value, `10 B` per entry in `spots`).
///
/// Positive balances represent collateral deposits; negative balances represent
/// zero-interest spot borrows backed by cross-margin collateral.
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpotPos {
    pub balance: i64,
}

/// Signed per-market perpetual position (`24 B` value, `26 B` per entry in `perps`).
///
/// Exact mark-to-market PnL after funding is
/// `floor(base_size * price_e6 / 1_000_000) + quote_entry_e6`.
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PerpPos {
    /// Signed base units (`> 0` long, `< 0` short).
    pub base_size: i64,
    /// Signed quote entry credit/cost in quote base units.
    pub quote_entry_e6: i64,
    /// `MarketConfig.cum_funding_e6` snapshot when this position was last settled.
    pub last_cum_funding_e6: i64,
}

/// Legacy V1 margin account schema (`semantic_epoch = 1`, `MIN_ACCOUNT_LEN = 99 B`).
///
/// Upgradeable in place at the exact same PDA into [`MarginAccountV2`] via
/// `UpgradeV1ToV2` (`Handle::migrate` / `blubber::transform::migrate`).
#[blubber::account(namespace = "margin_account", semantic_epoch = 1)]
pub struct MarginAccountV1 {
    /// Owning `MarketRegistry` PDA.
    pub registry: Address,
    /// Account owner authorized to deposit, withdraw, trade, configure, and close.
    pub owner: Address,
    /// Per-owner subaccount index (`0..=u16::MAX`).
    pub subaccount_id: u16,
    /// Canonical PDA bump for this margin account.
    pub bump: u8,
    /// Active spot positions (`10 B` each; deleted when balance returns to `0`).
    pub spots: Map<MarketId, SpotPos>,
    /// Active perpetual positions (`26 B` each; deleted when `base_size == 0 && quote_entry_e6 == 0`).
    pub perps: Map<MarketId, PerpPos>,
    /// Human-readable subaccount label (up to 64 UTF-8 bytes).
    pub label: Str,
}

/// Current V2 cross/isolated margin account schema (`semantic_epoch = 2`, `MIN_ACCOUNT_LEN = 107 B`).
///
/// Appends `+8 B` of fixed risk configuration (`margin_mode`, `max_margin_ratio_bps`,
/// `reduce_only`, `liquidation_count`) ahead of the identical V1 variable tail.
#[blubber::account(namespace = "margin_account", semantic_epoch = 2)]
pub struct MarginAccountV2 {
    /// Owning `MarketRegistry` PDA.
    pub registry: Address,
    /// Account owner authorized to deposit, withdraw, trade, configure, and close.
    pub owner: Address,
    /// Per-owner subaccount index (`0..=u16::MAX`).
    pub subaccount_id: u16,
    /// Canonical PDA bump for this margin account.
    pub bump: u8,
    /// Cross-margin or single-market isolated mode (`3 B`).
    pub margin_mode: MarginMode,
    /// Optional user leverage cap: requires `equity * 10_000 >= notional * max_margin_ratio_bps` (`0` = disabled).
    pub max_margin_ratio_bps: u16,
    /// When `true`, blocks withdrawals and any perp trade that increases `|base_size|`.
    pub reduce_only: bool,
    /// Saturating count of liquidations executed against this account.
    pub liquidation_count: u16,
    /// Active spot positions (`10 B` each; deleted when balance returns to `0`).
    pub spots: Map<MarketId, SpotPos>,
    /// Active perpetual positions (`26 B` each; deleted when `base_size == 0 && quote_entry_e6 == 0`).
    pub perps: Map<MarketId, PerpPos>,
    /// Human-readable subaccount label (up to 64 UTF-8 bytes).
    pub label: Str,
}
