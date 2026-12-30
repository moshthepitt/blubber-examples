//! Single-PDA cross-margin perpetual & multi-collateral borrow account built with
//! Pinocchio and Blubber (`0.7.0`).
//!
//! Shows:
//! - Pure `Pod` `MarketConfig` (`flags: u8`) enabling `O(1)` `MarketRegistry::cpi_locked`
//! - Dynamic sparse `Map<MarketId, SpotPos>` (`10 B/pos`) and `Map<MarketId, PerpPos>` (`26 B/pos`)
//! - Permissionless live same-PDA `V1 -> V2` upgrade via `blubber::transform::migrate_from_prefix`
//! - Bilateral zero-sum `TradePerp`, backing-capped mark-to-market `SettlePnl` (plus per-market
//!   segregated flat-perp settlement), and `Spot`/`Perp` `Liquidate` via `blubber::pinocchio::edit_pair`
//! - Verus `--no-cheating` proofs directly on compiled SBF `src/logic.rs`

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

mod instructions;
pub mod logic;
pub mod state;
use instructions::*;

pub use state::{
    MarginAccountV1, MarginAccountV1Init, MarginAccountV1Mut, MarginAccountV1Ref, MarginAccountV2,
    MarginAccountV2Init, MarginAccountV2Mut, MarginAccountV2Ref, MarginMode, MarketConfig,
    MarketId, MarketRegistry, MarketRegistryInit, MarketRegistryMut, MarketRegistryRef, PerpPos,
    SpotPos, FLAG_PAUSED, FLAG_PERP, FLAG_SPOT, QUOTE_MARKET_ID, VALID_MARKET_FLAGS,
};

pub(crate) use blubber::collections::MapRef;
pub(crate) use blubber::guard::{
    check_spl_token_account, require_authority, require_canonical_pda, require_distinct,
    require_pda_address_with_bump, require_pda_with_bump, require_program, require_signer,
    require_system_program, IxCursor,
};
pub(crate) use blubber::pinocchio::{self, Grow, Payer, RefundPolicy, StateAuth};
pub(crate) use blubber::pinocchio_sdk::{
    cpi::{Seed, Signer},
    error::ProgramError,
    AccountView, Address, ProgramResult,
};
pub(crate) use blubber::{ErrorKind, Fixed};
pub(crate) use pinocchio_associated_token_account::instructions::CreateIdempotent;
pub(crate) use pinocchio_token::instructions::Transfer;

pub(crate) use logic::{HealthTotals, LogicError, MarketParams, PerpState, BPS_DENOM, PRICE_SCALE};

/// PDA seed prefix for `MarketRegistry` (`[REGISTRY_SEED, admin]`).
pub const REGISTRY_SEED: &[u8] = b"registry";
/// PDA seed prefix for `MarginAccountV1` / `MarginAccountV2` (`[MARGIN_SEED, registry, owner, subaccount_id_le]`).
pub const MARGIN_SEED: &[u8] = b"margin";
/// Maximum UTF-8 byte length of a subaccount label.
pub const MAX_LABEL_LEN: usize = 64;
/// Initial spare capacity reserved on `MarketRegistry` creation.
pub const INITIAL_REGISTRY_SPARE: u32 = 256;
/// Byte width of one `Map<MarketId, MarketConfig>` entry (`2 + 76`).
pub const MARKET_ENTRY_BYTES: u32 = 78;
/// Byte width of one `Map<MarketId, SpotPos>` entry (`2 + 8`).
pub const SPOT_ENTRY_BYTES: u32 = 10;
/// Byte width of one `Map<MarketId, PerpPos>` entry (`2 + 24`).
pub const PERP_ENTRY_BYTES: u32 = 26;
/// Fixed-prefix byte delta between `MarginAccountV2` (`75 B`) and `MarginAccountV1` (`67 B`).
pub const V1_TO_V2_PREFIX_DELTA: u32 =
    (MarginAccountV2::FIXED_PREFIX_LEN - MarginAccountV1::FIXED_PREFIX_LEN) as u32;

blubber::entrypoint!(process_instruction, 10);

/// Program custom error codes (`0x9001..`, disjoint from Blubber's `0xB101..=0xB126`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarginError {
    InvalidMarketParams = 0x9001,
    InvalidQuoteMarket = 0x9002,
    MarketNotFound = 0x9003,
    MarketImmutable = 0x9004,
    MarketPaused = 0x9005,
    SpotDisabled = 0x9006,
    PerpDisabled = 0x9007,
    ZeroAmount = 0x9008,
    InsufficientVaultLiquidity = 0x9009,
    UnhealthyAccount = 0x900A,
    LeverageCapExceeded = 0x900B,
    ReduceOnlyViolation = 0x900C,
    IsolatedModeViolation = 0x900D,
    PriceOutOfBand = 0x900E,
    NotLiquidatable = 0x900F,
    NothingToSettle = 0x9010,
    CollateralRemaining = 0x9011,
    InvalidLiquidation = 0x9012,
    AccountNotEmpty = 0x9013,
    RegistryMismatch = 0x9014,
    LabelTooLong = 0x9015,
}

impl From<MarginError> for ProgramError {
    fn from(err: MarginError) -> Self {
        ProgramError::Custom(err as u32)
    }
}

pub(crate) enum LiqAction {
    Spot {
        debt: MarketId,
        coll: MarketId,
        max_repay: u64,
    },
    Perp {
        market: MarketId,
        max_base: u64,
    },
}

#[cold]
#[inline(never)]
pub(crate) fn map_logic_err(err: LogicError) -> ProgramError {
    match err {
        LogicError::InvalidMarketParams => MarginError::InvalidMarketParams.into(),
        LogicError::InvalidQuoteMarket => MarginError::InvalidQuoteMarket.into(),
        LogicError::ZeroAmount => MarginError::ZeroAmount.into(),
        LogicError::InsufficientVaultLiquidity => MarginError::InsufficientVaultLiquidity.into(),
        LogicError::ReduceOnlyViolation => MarginError::ReduceOnlyViolation.into(),
        LogicError::PriceOutOfBand => MarginError::PriceOutOfBand.into(),
        LogicError::NothingToSettle => MarginError::NothingToSettle.into(),
        LogicError::CollateralRemaining => MarginError::CollateralRemaining.into(),
        LogicError::InvalidLiquidation => MarginError::InvalidLiquidation.into(),
        LogicError::Overflow => blubber::Error::from(ErrorKind::ArithmeticOverflow).into(),
    }
}

#[inline(always)]
pub(crate) fn to_market_params(c: MarketConfig) -> MarketParams {
    MarketParams {
        price_e6: c.price_e6,
        init_asset_weight_bps: c.init_asset_weight_bps,
        maint_asset_weight_bps: c.maint_asset_weight_bps,
        init_liab_weight_bps: c.init_liab_weight_bps,
        maint_liab_weight_bps: c.maint_liab_weight_bps,
        liq_bonus_bps: c.liq_bonus_bps,
    }
}

#[inline(always)]
pub(crate) fn to_perp_state(p: PerpPos) -> PerpState {
    PerpState {
        base_size: p.base_size,
        quote_entry_e6: p.quote_entry_e6,
        last_cum_funding_e6: p.last_cum_funding_e6,
    }
}

#[inline(always)]
pub(crate) fn from_perp_state(p: PerpState) -> PerpPos {
    PerpPos {
        base_size: p.base_size,
        quote_entry_e6: p.quote_entry_e6,
        last_cum_funding_e6: p.last_cum_funding_e6,
    }
}

#[inline(always)]
pub(crate) fn check_mode_allows_market(mode: MarginMode, mid: MarketId) -> ProgramResult {
    match mode {
        MarginMode::Cross => Ok(()),
        MarginMode::Isolated { market } if mid == QUOTE_MARKET_ID || mid == market => Ok(()),
        MarginMode::Isolated { .. } => Err(MarginError::IsolatedModeViolation.into()),
    }
}

pub(crate) fn parse_margin_mode(cur: &mut IxCursor<'_>) -> Result<MarginMode, ProgramError> {
    match cur.take_u8()? {
        0 => Ok(MarginMode::Cross),
        1 => Ok(MarginMode::Isolated {
            market: MarketId(cur.take_u16()?),
        }),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(always)]
pub(crate) fn owner_refund(owner: &mut AccountView) -> RefundPolicy<'_> {
    if owner.is_writable() {
        RefundPolicy::IfRentExempt(owner)
    } else {
        RefundPolicy::Keep
    }
}

#[inline(never)]
pub(crate) fn require_vault_ata(
    account: &AccountView,
    expected_mint: &Address,
    registry_addr: &Address,
    vault_bump: u8,
) -> Result<u64, ProgramError> {
    require_pda_with_bump(
        account,
        &pinocchio_associated_token_account::ID,
        &[
            registry_addr.as_ref(),
            pinocchio_token::ID.as_ref(),
            expected_mint.as_ref(),
        ],
        vault_bump,
    )?;
    let amount = check_spl_token_account(
        account,
        &pinocchio_token::ID,
        expected_mint,
        Some(registry_addr),
    )?;
    let state = pinocchio_token::state::Account::from_account_view(account)?;
    if state.has_delegate() || state.has_close_authority() {
        return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
    }
    Ok(amount)
}

#[inline(never)]
pub(crate) fn create_and_verify_vault_ata(
    registry: &AccountView,
    vault_ata: &AccountView,
    mint: &AccountView,
    payer: &AccountView,
    system_program: &AccountView,
    token_program: &AccountView,
    ata_program: &AccountView,
) -> Result<u8, ProgramError> {
    if !mint.owned_by(&pinocchio_token::ID) {
        return Err(ProgramError::IllegalOwner);
    }
    require_program(token_program, &pinocchio_token::ID)?;
    require_program(ata_program, &pinocchio_associated_token_account::ID)?;
    require_distinct(registry, vault_ata)?;
    let (registry_addr, mint_addr) = (*registry.address(), *mint.address());
    let bump = require_canonical_pda(
        vault_ata,
        &pinocchio_associated_token_account::ID,
        &[
            registry_addr.as_ref(),
            pinocchio_token::ID.as_ref(),
            mint_addr.as_ref(),
        ],
    )?;
    CreateIdempotent {
        funding_account: payer,
        account: vault_ata,
        wallet: registry,
        mint,
        system_program,
        token_program,
    }
    .invoke()?;
    let _ = require_vault_ata(vault_ata, &mint_addr, &registry_addr, bump)?;
    Ok(bump)
}

#[inline(never)]
pub(crate) fn verify_spot_cpi_accounts(
    cfg: &MarketConfig,
    registry_addr: &Address,
    owner_addr: &Address,
    owner_ata: &AccountView,
    vault_ata: &AccountView,
    token_program: &AccountView,
) -> Result<(u64, u64), ProgramError> {
    if cfg.is_paused() {
        return Err(MarginError::MarketPaused.into());
    }
    if !cfg.spot_enabled() {
        return Err(MarginError::SpotDisabled.into());
    }
    require_program(token_program, &pinocchio_token::ID)?;
    require_distinct(owner_ata, vault_ata)?;
    let vault_bal = require_vault_ata(vault_ata, &cfg.mint, registry_addr, cfg.vault_bump)?;
    let owner_bal =
        check_spl_token_account(owner_ata, &pinocchio_token::ID, &cfg.mint, Some(owner_addr))?;
    Ok((vault_bal, owner_bal))
}

#[inline(never)]
pub(crate) fn verify_registry_pda(
    reg: &MarketRegistryRef<'_>,
    registry_addr: &Address,
    expected_admin: Option<&Address>,
    program_id: &Address,
) -> ProgramResult {
    let admin = reg.admin();
    if let Some(exp) = expected_admin {
        require_authority(admin, exp)?;
    }
    require_pda_address_with_bump(
        registry_addr,
        program_id,
        &[REGISTRY_SEED, admin.as_ref()],
        reg.bump(),
    )
}

#[inline(never)]
pub(crate) fn verify_registry_and_mode(
    registry: &AccountView,
    margin_mode: MarginMode,
    program_id: &Address,
) -> ProgramResult {
    let registry_addr = *registry.address();
    pinocchio::account_readonly::<MarketRegistry>(registry, program_id).read(|reg| {
        verify_registry_pda(&reg, &registry_addr, None, program_id)?;
        if let MarginMode::Isolated { market } = margin_mode {
            if market == QUOTE_MARKET_ID {
                return Err(MarginError::IsolatedModeViolation.into());
            }
            if reg.markets()?.get(&market)?.is_none() {
                return Err(MarginError::MarketNotFound.into());
            }
        }
        Ok(())
    })
}

#[inline(never)]
pub(crate) fn verify_margin_v2_pda(
    m: &MarginAccountV2Ref<'_>,
    margin_addr: &Address,
    expected_registry: Option<&Address>,
    expected_owner: Option<&Address>,
    program_id: &Address,
) -> ProgramResult {
    let (reg, owner) = (m.registry(), m.owner());
    if let Some(exp_reg) = expected_registry {
        if reg != *exp_reg {
            return Err(MarginError::RegistryMismatch.into());
        }
    }
    if let Some(exp_owner) = expected_owner {
        require_authority(owner, exp_owner)?;
    }
    let sub_le = m.subaccount_id().to_le_bytes();
    require_pda_address_with_bump(
        margin_addr,
        program_id,
        &[MARGIN_SEED, reg.as_ref(), owner.as_ref(), &sub_le],
        m.bump(),
    )
}

#[inline(never)]
pub(crate) fn read_market_cfg(
    registry: &AccountView,
    program_id: &Address,
    market_id: MarketId,
) -> Result<(Address, u8, MarketConfig), ProgramError> {
    let registry_addr = *registry.address();
    pinocchio::account_readonly::<MarketRegistry>(registry, program_id).read(|reg| {
        verify_registry_pda(&reg, &registry_addr, None, program_id)?;
        let cfg = reg
            .markets()?
            .get(&market_id)?
            .ok_or(MarginError::MarketNotFound)?;
        Ok((reg.admin(), reg.bump(), cfg))
    })
}

#[inline(never)]
pub(crate) fn set_market_net_balance(
    registry: &mut AccountView,
    program_id: &Address,
    market_id: MarketId,
    new_net: u64,
) -> ProgramResult {
    pinocchio::account::<MarketRegistry>(registry, program_id)
        .skip_auth()
        .edit(|mut reg| {
            let mut m_cfg = reg
                .markets()
                .get(&market_id)?
                .ok_or(MarginError::MarketNotFound)?;
            m_cfg.net_balance = new_net;
            let _ = reg.markets().upsert(&market_id, m_cfg)?;
            Ok(())
        })
}

#[inline(never)]
pub(crate) fn grow_v2_if_needed(
    margin: &mut AccountView,
    program_id: &Address,
    bytes: u32,
    payer: Payer<'_>,
) -> ProgramResult {
    if bytes > 0 {
        let _ = pinocchio::account::<MarginAccountV2>(margin, program_id)
            .skip_auth()
            .grow(Grow::Spare { bytes, payer })?;
    }
    Ok(())
}

#[inline(never)]
pub(crate) fn trim_v2_keep(margin: &mut AccountView, program_id: &Address) -> ProgramResult {
    let _ = pinocchio::account::<MarginAccountV2>(margin, program_id)
        .skip_auth()
        .trim(RefundPolicy::Keep)?;
    Ok(())
}

pub(crate) fn accum_spot(
    totals: HealthTotals,
    mid: MarketId,
    bal: i64,
    markets: &MapRef<'_, MarketId, MarketConfig>,
) -> Result<HealthTotals, ProgramError> {
    if bal == 0 {
        return Ok(totals);
    }
    let cfg = markets.get(&mid)?.ok_or(MarginError::MarketNotFound)?;
    let h = logic::spot_health_contribution(bal, to_market_params(cfg));
    logic::accumulate_health(totals, h, bal > 0).map_err(map_logic_err)
}

pub(crate) fn accum_perp(
    totals: HealthTotals,
    mid: MarketId,
    pos: PerpPos,
    markets: &MapRef<'_, MarketId, MarketConfig>,
) -> Result<HealthTotals, ProgramError> {
    if pos.base_size == 0 && pos.quote_entry_e6 == 0 {
        return Ok(totals);
    }
    let cfg = markets.get(&mid)?.ok_or(MarginError::MarketNotFound)?;
    let h = logic::perp_health_contribution(
        to_perp_state(pos),
        to_market_params(cfg),
        cfg.cum_funding_e6,
    );
    logic::accumulate_health(totals, h, pos.base_size != 0).map_err(map_logic_err)
}

/// Evaluate aggregate cross/isolated margin health across every active spot and perp position,
/// optionally substituting a planned spot or perp update before any resize CPI runs.
#[inline(never)]
pub(crate) fn eval_margin_health(
    spots: &MapRef<'_, MarketId, SpotPos>,
    perps: &MapRef<'_, MarketId, PerpPos>,
    markets: &MapRef<'_, MarketId, MarketConfig>,
    mut spot_override: Option<(MarketId, i64)>,
    mut perp_override: Option<(MarketId, PerpPos)>,
) -> Result<HealthTotals, ProgramError> {
    let mut totals = HealthTotals {
        init_health_e6: 0,
        maint_health_e6: 0,
        equity_e6: 0,
        notional_e6: 0,
        has_positive_collateral: false,
    };
    for item in spots.iter()? {
        let (mid, pos) = item?;
        let bal = match spot_override {
            Some((ov_mid, ov_bal)) if ov_mid == mid => {
                spot_override.take();
                ov_bal
            }
            _ => pos.balance,
        };
        totals = accum_spot(totals, mid, bal, markets)?;
    }
    if let Some((ov_mid, ov_bal)) = spot_override {
        totals = accum_spot(totals, ov_mid, ov_bal, markets)?;
    }

    for item in perps.iter()? {
        let (mid, pos) = item?;
        let p = match perp_override {
            Some((ov_mid, ov_pos)) if ov_mid == mid => {
                perp_override.take();
                ov_pos
            }
            _ => pos,
        };
        totals = accum_perp(totals, mid, p, markets)?;
    }
    if let Some((ov_mid, ov_pos)) = perp_override {
        totals = accum_perp(totals, ov_mid, ov_pos, markets)?;
    }
    Ok(totals)
}

/// Maintenance-weighted spot collateral backing across ALL spots (`0%`-weight collateral
/// contributes `0`, haircutted collateral uses maintenance weight, spot debt subtracts with
/// maintenance liability weight). Used directly as the backing cap for `SettlePnl` and
/// permissionless flat negative `SettleFlatPerp` so multi-perp losers never mutually deadlock.
#[inline(never)]
pub(crate) fn eval_spot_maint_e6(
    spots: &MapRef<'_, MarketId, SpotPos>,
    markets: &MapRef<'_, MarketId, MarketConfig>,
) -> Result<i128, ProgramError> {
    let mut maint = 0i128;
    for item in spots.iter()? {
        let (mid, pos) = item?;
        let cfg = markets.get(&mid)?.ok_or(MarginError::MarketNotFound)?;
        let m_e6 = logic::spot_health_contribution(pos.balance, to_market_params(cfg)).maint_e6;
        maint = maint
            .checked_add(m_e6)
            .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
    }
    Ok(maint)
}

/// Maintenance-weighted spot backing plus `min(perp_maint_e6, 0)` on every perp market other
/// than `exclude_perp`. Used exclusively for `Liquidate::Perp`'s `bonus_cap_e6`.
#[inline(never)]
pub(crate) fn eval_other_maint_e6(
    spots: &MapRef<'_, MarketId, SpotPos>,
    perps: &MapRef<'_, MarketId, PerpPos>,
    markets: &MapRef<'_, MarketId, MarketConfig>,
    exclude_perp: MarketId,
) -> Result<i128, ProgramError> {
    let mut maint = eval_spot_maint_e6(spots, markets)?;
    for item in perps.iter()? {
        let (mid, pos) = item?;
        if mid == exclude_perp {
            continue;
        }
        let cfg = markets.get(&mid)?.ok_or(MarginError::MarketNotFound)?;
        let m_e6 = logic::perp_health_contribution(
            to_perp_state(pos),
            to_market_params(cfg),
            cfg.cum_funding_e6,
        )
        .maint_e6;
        if m_e6 < 0 {
            maint = maint
                .checked_add(m_e6)
                .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
        }
    }
    Ok(maint)
}

#[inline(never)]
pub(crate) fn eval_margin_health_mut(
    m: &mut MarginAccountV2Mut<'_>,
    markets: &MapRef<'_, MarketId, MarketConfig>,
) -> Result<HealthTotals, ProgramError> {
    let spots = m.read_spots()?;
    let perps = m.read_perps()?;
    eval_margin_health(&spots, &perps, markets, None, None)
}

pub(crate) fn check_healthy_with_cap(h: HealthTotals, max_margin_ratio_bps: u16) -> ProgramResult {
    if h.init_health_e6 < 0 {
        return Err(MarginError::UnhealthyAccount.into());
    }
    if !logic::check_leverage_cap(h.equity_e6, h.notional_e6, max_margin_ratio_bps) {
        return Err(MarginError::LeverageCapExceeded.into());
    }
    Ok(())
}

pub(crate) fn set_spot_balance(
    m: &mut MarginAccountV2Mut<'_>,
    mid: MarketId,
    balance: i64,
) -> ProgramResult {
    if balance == 0 {
        let _ = m.spots().remove(&mid)?;
    } else {
        let _ = m.spots().upsert(&mid, SpotPos { balance })?;
    }
    Ok(())
}

pub(crate) fn set_perp_state(
    m: &mut MarginAccountV2Mut<'_>,
    mid: MarketId,
    pos: PerpState,
) -> ProgramResult {
    if pos.base_size == 0 && pos.quote_entry_e6 == 0 {
        let _ = m.perps().remove(&mid)?;
    } else {
        let _ = m.perps().upsert(&mid, from_perp_state(pos))?;
    }
    Ok(())
}

/// Entrypoint dispatching 12 instructions (`0..=11`).
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let mut cur = IxCursor::new(data);
    match cur.take_u8()? {
        0 => ix_init_registry(program_id, accounts, cur),
        1 => ix_upsert_market(program_id, accounts, cur),
        2 => ix_init_margin_v1(program_id, accounts, cur),
        3 => ix_upgrade_v1_to_v2(program_id, accounts, cur),
        4 => ix_init_margin(program_id, accounts, cur),
        5 => spot_transfer_ix(program_id, accounts, cur, false),
        6 => spot_transfer_ix(program_id, accounts, cur, true),
        7 => ix_trade_perp(program_id, accounts, cur),
        8 => ix_settle_pnl(program_id, accounts, cur),
        9 => ix_liquidate(program_id, accounts, cur),
        10 => ix_update_config(program_id, accounts, cur),
        11 => ix_close_margin(program_id, accounts, cur),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}
/// Migrate a `MarginAccountV1` buffer in place into `MarginAccountV2` with zero heap allocation.
///
/// Validates `MarginAccountV1::open_verified` BEFORE any mutation so non-V1 or CPI-locked
/// buffers are left byte-for-byte untouched on `Err`. The buffer must already hold at least
/// `old_used + V1_TO_V2_PREFIX_DELTA` bytes of capacity.
#[inline(never)]
pub fn migrate_v1_to_v2_bytes(data: &mut [u8]) -> blubber::Result<u32> {
    const V1_PREFIX: usize = MarginAccountV1::FIXED_PREFIX_LEN;
    let _ = MarginAccountV1::open_verified(data)?;
    let defaults = logic::v1_to_v2_defaults();
    debug_assert!(defaults.is_cross);
    let old_used = u32::from_le_bytes(
        data.get(8..12)
            .ok_or(ErrorKind::Truncated)?
            .try_into()
            .map_err(|_| ErrorKind::Truncated)?,
    );
    let new_used = blubber::transform::migrate_from_prefix::<MarginAccountV2, [u8; V1_PREFIX]>(
        data,
        16u32 + V1_PREFIX as u32,
        old_used,
        |prefix| {
            prefix[16..16 + V1_PREFIX]
                .try_into()
                .map_err(|_| ErrorKind::Truncated.into())
        },
        |v1_fixed, dst| {
            dst[..V1_PREFIX].copy_from_slice(&v1_fixed);
            let mut off = V1_PREFIX;
            let mode_len = MarginMode::SIZE as usize;
            MarginMode::Cross.encode_into(&mut dst[off..off + mode_len]);
            off += mode_len;
            defaults
                .max_margin_ratio_bps
                .encode_into(&mut dst[off..off + 2]);
            off += 2;
            defaults.reduce_only.encode_into(&mut dst[off..off + 1]);
            off += 1;
            defaults
                .liquidation_count
                .encode_into(&mut dst[off..off + 2]);
        },
    )?;
    if (new_used as usize) < data.len() {
        data[new_used as usize..].fill(0);
    }
    Ok(new_used)
}
