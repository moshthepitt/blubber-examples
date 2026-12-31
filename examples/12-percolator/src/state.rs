//! On-chain Blubber `0.8.0` stateless-Verus account and record schemas for
//! `12-percolator` (`#[blubber::account(verus)]`, **zero mirror structs**).
//!
//! Exact wire sizes (verified in `tests/contract.rs`):
//! - [`Clearinghouse`]: `136 B` empty (`16 B` header + `100 B` fixed prefix +
//!   `8 B` dir + `12 B` for 3 empty maps).
//! - [`TraderAccount`]: **`136 B` empty** (`86.1%` smaller than `percolator-lean`'s
//!   `976 B` fixed slab) with `ins_shares: u64` placed at exact **Bug C-1 byte
//!   offset `80..88`**.
//! - [`TraderAccountV1`]: `124 B` empty legacy schema without `ins_shares`,
//!   used to prove live same-PDA `V1 -> V2` `Handle::migrate` immunity to Bug C-1.

use blubber::{Map, WireAddress};

/// Collateral domain identifier (`2 B` `FixedKey`).
#[blubber::newtype(verus)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DomainId(pub u16);

/// Perpetual market identifier (`2 B` `FixedKey`).
#[blubber::newtype(verus)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MarketId(pub u16);

/// Composite key for 100%-wiped ADL epochs:
/// `((market_id as u64) << 33) | ((is_short as u64) << 32) | (epoch as u64)`.
#[blubber::newtype(verus)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WipedKey(pub u64);

/// Per-collateral-domain waterfall state (`168 B` fixed record).
///
/// Enforces source-domain isolation (`spec.md` v16): every market pins a single
/// `DomainId`, and its senior capital (`total_capital_e6`), LP insurance
/// (`insurance_e6`), first-loss residual (`residual_e6`), and aggregate positive
/// profit (`pnl_pos_tot_e6`) are isolated from every other collateral domain.
#[blubber::record(fixed, verus)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DomainState {
    pub collateral_mint: WireAddress,
    pub token_program: WireAddress,
    pub vault: WireAddress,
    pub vault_bump: u8,
    pub decimals: u8,
    pub insurance_e6: u64,
    pub insurance_shares: u64,
    pub insurance_epoch: u32,
    pub residual_e6: u64,
    pub pnl_pos_tot_e6: u128,
    pub total_capital_e6: u128,
    pub fee_bps: u16,
    pub warmup_slots: u32,
}

/// Per-side open interest and `O(1)` inventory-free ADL state (`36 B`).
#[blubber::record(fixed, verus)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdlSide {
    pub oi_e6: u64,
    pub adl_scale_e9: u64,
    pub adl_k_e6: i128,
    pub epoch: u32,
}

/// Per-market oracle, margin, funding, and `O(1)` opposing-side ADL state (`112 B`).
#[blubber::record(fixed, verus)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MarketState {
    pub domain_id: DomainId,
    pub oracle_price_e6: u64,
    pub last_oracle_slot: u64,
    pub oracle_price_cap_bps: u16,
    pub imr_bps: u16,
    pub mmr_bps: u16,
    pub cum_funding_e9: i128,
    pub long: AdlSide,
    pub short: AdlSide,
}

/// Lossless settlement record stored whenever an ADL event wipes 100% of one side (`16 B`).
#[blubber::record(fixed, verus)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WipedEpochState {
    pub final_k_e6: i128,
}

/// Per-trader perpetual leg (`60 B`, dynamic map with no `MAX_LEGS = 8` cap).
#[blubber::record(fixed, verus)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PositionLeg {
    pub size_e6: i64,
    pub entry_price_e6: u64,
    pub entry_funding_e9: i128,
    pub entry_adl_scale_e9: u64,
    pub entry_adl_k_e6: i128,
    pub side_epoch: u32,
}

/// Global Percolator clearinghouse PDA (`136 B` empty).
///
/// PDA seeds: `[b"clearinghouse", authority]`.
#[blubber::account(verus)]
pub struct Clearinghouse {
    pub authority: WireAddress,
    pub keeper: WireAddress,
    pub bump: u8,
    pub paused: bool,
    pub next_domain_id: u16,
    pub next_market_id: u16,
    pub max_price_cap_bps: u16,
    pub min_warmup_slots: u32,
    pub total_liquidations: u64,
    pub total_adl_events: u64,
    pub last_crank_slot: u64,
    /// Isolated collateral domains (`DomainId -> DomainState`).
    pub domains: Map<DomainId, DomainState>,
    /// Perpetual markets (`MarketId -> MarketState`).
    pub markets: Map<MarketId, MarketState>,
    /// Lossless settlement archive for 100%-wiped ADL epochs (`#276`, `#449`).
    pub wiped_epochs: Map<WipedKey, WipedEpochState>,
}

/// Legacy V1 trader account (`124 B` empty, pre-`ins_shares`) for live same-PDA
/// `V1 -> V2` `Handle::migrate` Bug C-1 regression testing.
#[blubber::account(verus)]
pub struct TraderAccountV1 {
    pub clearinghouse: WireAddress,
    pub owner: WireAddress,
    pub domain_id: DomainId,
    pub bump: u8,
    pub frozen: bool,
    pub capital_e6: u64,
    pub matured_pnl_e6: u64,
    pub warming_pnl_e6: u64,
    pub last_warmup_slot: u64,
    pub warmup_rem_slots: u32,
    pub legs: Map<MarketId, PositionLeg>,
}

/// Per-trader cross-margin account (`136 B` empty, `86.1%` smaller than `976 B`).
///
/// `ins_shares: u64` sits at exact byte offset `80..88` (`16 B` header + `32 B`
/// `clearinghouse` + `32 B` `owner`), reproducing the classic Bug C-1 offset
/// and proving zero-filled migration safety.
///
/// PDA seeds: `[b"trader", clearinghouse, owner, &domain_id.to_le_bytes()]`.
#[blubber::account(verus)]
pub struct TraderAccount {
    pub clearinghouse: WireAddress,
    pub owner: WireAddress,
    /// LP insurance shares at exact byte offset `80..88` (Bug C-1 target field).
    pub ins_shares: u64,
    pub domain_id: DomainId,
    pub bump: u8,
    pub frozen: bool,
    /// Epoch of `ins_shares`; invalidated automatically if LP pool is wiped by bad debt.
    pub ins_epoch: u32,
    /// Senior trader capital (`C_i`).
    pub capital_e6: u64,
    /// Matured junior profit eligible for haircutted withdrawal.
    pub matured_pnl_e6: u64,
    /// Warming junior profit accruing linearly over `warmup_rem_slots`.
    pub warming_pnl_e6: u64,
    pub last_warmup_slot: u64,
    pub warmup_rem_slots: u32,
    /// Dynamic sorted map of active perpetual legs (`62 B/leg`, no `MAX_LEGS` cap).
    pub legs: Map<MarketId, PositionLeg>,
}
