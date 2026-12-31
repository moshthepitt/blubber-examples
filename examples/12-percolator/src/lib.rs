//! Percolator-class perpetual clearinghouse (`12-percolator`) built on
//! Blubber `0.8.1` (`#![forbid(unsafe_code)]`, `#![no_std]`, zero heap).
//!
//! Independent of `09-margin-account` (which stays a Drift-mirror):
//! - Stateless Verus schemas (`#[blubber::account(verus)]`, **0 mirror structs**):
//!   [`Clearinghouse`] (`136 B` empty) and [`TraderAccount`] (`136 B` empty,
//!   `ins_shares` at exact Bug C-1 byte offset `80..88`, `86.1%` smaller than
//!   `percolator-lean`'s `976 B`).
//! - Dual SPL Token (`pinocchio-token`) & Token-2022 (`pinocchio-token-2022`)
//!   vaults with exact post-CPI `received` balance delta (`#183`).
//! - Every capital, warmup, haircut, LP insurance, and waterfall kernel in
//!   [`engine`] is proved straight on `&mut [u8]` under Verus `--no-cheating`.

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod engine;
#[cfg(not(verus_only))]
pub mod ix;
pub mod state;
#[cfg(not(verus_only))]
pub mod token;

pub use state::{
    AdlSide, Clearinghouse, DomainId, DomainState, MarketId, MarketState, PositionLeg,
    TraderAccount, TraderAccountV1, WipedEpochState, WipedKey,
};

#[cfg(not(verus_only))]
pub use ix::{PercolatorIx, PercolatorIxInit, PercolatorIxRef};
#[cfg(not(verus_only))]
pub use state::{
    ClearinghouseInit, ClearinghouseMut, ClearinghouseRef, TraderAccountInit, TraderAccountMut,
    TraderAccountPrefix, TraderAccountRef, TraderAccountV1Init, TraderAccountV1Mut,
    TraderAccountV1Prefix, TraderAccountV1Ref,
};

#[cfg(not(verus_only))]
mod runtime {
    use blubber::collections::MapRef;
    use blubber::guard::{
        decode_ix, require_authority, require_canonical_pda, require_distinct, require_pda,
        require_program, require_signer, require_writable,
    };
    use blubber::pinocchio::{self, Handle, Payer};
    use blubber::pinocchio_sdk::{
        cpi::{Seed, Signer},
        error::ProgramError,
        sysvars::{clock::Clock, rent::Rent, Sysvar},
        AccountView, Address, ProgramResult,
    };
    use blubber::{Var, WireAddress};
    use pinocchio_system::instructions::{CreateAccountAllowPrefund, Funding as SysFunding};

    use crate::engine::{
        self, EngineError, ADL_SCALE, BPS_DENOM, DEAD_INSURANCE_SHARES, FUNDING_SCALE,
        LIQ_BONUS_BPS, MAX_FEE_BPS, MAX_IMR_BPS, MAX_ORACLE_PRICE_CAP_BPS, MAX_ORACLE_PRICE_E6,
        MAX_ORACLE_STALENESS_SLOTS, MIN_LEG_SIZE_E6, PRICE_SCALE,
    };
    use crate::ix::{PercolatorIx, PercolatorIxRef};
    use crate::state::{
        AdlSide, Clearinghouse, ClearinghouseInit, DomainId, DomainState, MarketId, MarketState,
        PositionLeg, TraderAccount, TraderAccountInit, TraderAccountPrefix, TraderAccountV1,
        TraderAccountV1Init, TraderAccountV1Prefix, WipedEpochState, WipedKey,
    };
    use crate::token;

    pub const CLEARINGHOUSE_SEED: &[u8] = b"clearinghouse";
    pub const VAULT_SEED: &[u8] = b"vault";
    pub const TRADER_SEED: &[u8] = b"trader";

    blubber::entrypoint!(process_instruction, 10);

    /// Custom error codes for `12-percolator` (`0xC001..`).
    #[repr(u32)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum PercolatorError {
        InvalidParams = 0xC001,
        Overflow = 0xC002,
        InsufficientCapital = 0xC003,
        InsufficientShares = 0xC004,
        StaleOracleSlot = 0xC005,
        PriceCapExceeded = 0xC006,
        MarginViolation = 0xC007,
        NotLiquidatable = 0xC008,
        DomainMismatch = 0xC009,
        Paused = 0xC00A,
        PositionNotEmpty = 0xC00B,
        ZeroAmount = 0xC00C,
        AccountFrozen = 0xC00D,
        DomainNotFound = 0xC00E,
        MarketNotFound = 0xC00F,
        NotEmpty = 0xC010,
    }

    impl From<PercolatorError> for ProgramError {
        fn from(err: PercolatorError) -> Self {
            ProgramError::Custom(err as u32)
        }
    }

    impl From<EngineError> for ProgramError {
        fn from(err: EngineError) -> Self {
            let code = match err {
                EngineError::InvalidParams => PercolatorError::InvalidParams,
                EngineError::Overflow => PercolatorError::Overflow,
                EngineError::InsufficientCapital => PercolatorError::InsufficientCapital,
                EngineError::InsufficientShares => PercolatorError::InsufficientShares,
                EngineError::StaleOracleSlot => PercolatorError::StaleOracleSlot,
                EngineError::PriceCapExceeded => PercolatorError::PriceCapExceeded,
                EngineError::MarginViolation => PercolatorError::MarginViolation,
                EngineError::NotLiquidatable => PercolatorError::NotLiquidatable,
                EngineError::DomainMismatch => PercolatorError::DomainMismatch,
                EngineError::Paused => PercolatorError::Paused,
                EngineError::PositionNotEmpty => PercolatorError::PositionNotEmpty,
                EngineError::ZeroAmount => PercolatorError::ZeroAmount,
                EngineError::AccountFrozen => PercolatorError::AccountFrozen,
            };
            code.into()
        }
    }

    #[inline(always)]
    fn to_wire(addr: &Address) -> WireAddress {
        WireAddress::new(addr.to_bytes())
    }

    #[inline(always)]
    fn wire_to_addr(w: WireAddress) -> Address {
        Address::new_from_array(w.to_bytes())
    }

    #[inline(always)]
    fn wire_eq_addr(w: WireAddress, a: &Address) -> bool {
        w.to_bytes() == a.to_bytes()
    }

    /// Map a `TraderAccountV1Prefix` into `TraderAccountPrefix`, zero-initializing
    /// `ins_shares: 0` at exact byte offset `80..88` (Bug C-1 closure!).
    pub fn map_v1_to_v2_prefix(v1: TraderAccountV1Prefix) -> blubber::Result<TraderAccountPrefix> {
        Ok(TraderAccountPrefix {
            clearinghouse: v1.clearinghouse,
            owner: v1.owner,
            ins_shares: 0,
            domain_id: v1.domain_id,
            bump: v1.bump,
            frozen: v1.frozen,
            ins_epoch: 0,
            capital_e6: v1.capital_e6,
            matured_pnl_e6: v1.matured_pnl_e6,
            warming_pnl_e6: v1.warming_pnl_e6,
            last_warmup_slot: v1.last_warmup_slot,
            warmup_rem_slots: v1.warmup_rem_slots,
            legs: Var,
        })
    }

    /// Enforce domain total accounting cap `<= u64::MAX` (matches SPL Token `u64` vault supply).
    #[inline(always)]
    fn check_domain_supply_cap(dom: &DomainState, added_e6: u64) -> ProgramResult {
        let tot = dom
            .total_capital_e6
            .checked_add(u128::from(dom.insurance_e6))
            .and_then(|v| v.checked_add(u128::from(dom.residual_e6)))
            .and_then(|v| v.checked_add(u128::from(added_e6)))
            .ok_or(PercolatorError::Overflow)?;
        if tot > u128::from(u64::MAX) {
            return Err(PercolatorError::Overflow.into());
        }
        Ok(())
    }

    /// Maximum dust balance (`$1.00` in e6) eligible for ratio-based LP epoch reset.
    /// Guarantees non-dust LP pools (`> $1.00`) can NEVER be swept by a bad-debt ratio cliff.
    const MAX_LP_RATIO_SWEEP_E6: u64 = 1_000_000;
    /// Maximum allowed `insurance_shares / insurance_e6` ratio on sub-`$1.00` wiped LP pools.
    const MAX_INSURANCE_SHARE_RATIO: u128 = 1_000;

    /// Reset LP insurance epoch ONLY on true dust (`insurance_e6 <= DEAD_INSURANCE_SHARES`),
    /// zero live LPs (`insurance_shares <= DEAD_INSURANCE_SHARES`), or sub-`$1.00` wiped pools
    /// with `> 1_000x` share dilution, sweeping dust into `residual_e6` (`delta(I + R) == 0`).
    #[inline(always)]
    fn maybe_reset_wiped_insurance_epoch(dom: &mut DomainState) -> ProgramResult {
        let dust_ratio_wiped = dom.insurance_e6 <= MAX_LP_RATIO_SWEEP_E6
            && u128::from(dom.insurance_shares)
                > u128::from(dom.insurance_e6).saturating_mul(MAX_INSURANCE_SHARE_RATIO);
        let only_dead_left = dom.insurance_shares <= DEAD_INSURANCE_SHARES;
        if dom.insurance_shares > 0
            && (dom.insurance_e6 <= DEAD_INSURANCE_SHARES || dust_ratio_wiped || only_dead_left)
        {
            let dust = dom.insurance_e6;
            dom.insurance_e6 = 0;
            dom.residual_e6 = dom
                .residual_e6
                .checked_add(dust)
                .ok_or(PercolatorError::Overflow)?;
            dom.insurance_epoch = dom
                .insurance_epoch
                .checked_add(1)
                .ok_or(PercolatorError::Overflow)?;
            dom.insurance_shares = 0;
        }
        Ok(())
    }

    /// Compact vault session metadata returned by [`open_vault_session`] (keeps SBF frames
    /// lean by avoiding returning `168 B` [`DomainState`] by value).
    #[derive(Clone, Copy)]
    struct VaultMeta {
        tok_prog_addr: Address,
        decimals: u8,
        ch_auth: WireAddress,
        ch_bump: u8,
        ch_paused: bool,
        pre_vault: u64,
    }

    /// Materialized leg size + decomposed PnL components for a single market leg.
    #[derive(Clone, Copy)]
    struct LegValuation {
        eff_size: i64,
        adl_pnl: i128,
        mark_pnl: i128,
        fund_pnl: i128,
    }

    impl LegValuation {
        #[inline(always)]
        fn total_pnl(self) -> Result<i128, ProgramError> {
            self.adl_pnl
                .checked_add(self.mark_pnl)
                .and_then(|v| v.checked_add(self.fund_pnl))
                .ok_or_else(|| PercolatorError::Overflow.into())
        }

        #[inline(always)]
        fn live_pnl(self) -> i128 {
            self.mark_pnl.saturating_add(self.fund_pnl)
        }
    }

    /// Single-pass trader margin evaluation across all open/dead legs.
    #[derive(Clone, Copy)]
    struct MarginEval {
        unrealized: i128,
        total_imr: u64,
        total_mmr: u64,
        target_leg: Option<(bool, LegValuation)>,
        has_other_winning_leg: bool,
    }

    /// Load, mutate, and upsert a single domain in `Clearinghouse`.
    #[inline(never)]
    fn edit_domain<R>(
        ch_h: &mut Handle<'_, Clearinghouse>,
        domain_id: DomainId,
        f: impl FnOnce(&mut DomainState) -> Result<R, ProgramError>,
    ) -> Result<R, ProgramError> {
        ch_h.edit(|mut c| {
            let mut d = c
                .domains()
                .get(&domain_id)?
                .ok_or(PercolatorError::DomainNotFound)?;
            let out = f(&mut d)?;
            c.domains().upsert(&domain_id, d)?;
            Ok(out)
        })
    }

    /// Open an authenticated, non-frozen `TraderAccount` bound to `ch_addr` (and optionally
    /// pinned to `expected_domain`), returning `(handle, domain_id)`.
    #[inline(never)]
    fn open_active_trader<'a>(
        trader: &'a mut AccountView,
        program_id: &'a Address,
        ch_addr: &Address,
        owner_addr: &Address,
        expected_domain: Option<DomainId>,
    ) -> Result<(Handle<'a, TraderAccount>, DomainId), ProgramError> {
        let mut domain_id = DomainId(0);
        let trader_h = pinocchio::open::<TraderAccount>(trader, program_id, |t| {
            require_authority(t.owner().as_bytes(), owner_addr)?;
            if !wire_eq_addr(t.clearinghouse(), ch_addr) {
                return Err(PercolatorError::DomainMismatch.into());
            }
            if let Some(exp) = expected_domain {
                if t.domain_id() != exp {
                    return Err(PercolatorError::DomainMismatch.into());
                }
            }
            if t.frozen()? {
                return Err(PercolatorError::AccountFrozen.into());
            }
            domain_id = t.domain_id();
            Ok(())
        })?;
        Ok((trader_h, domain_id))
    }

    /// Authenticate and open a `(Clearinghouse, TraderAccount)` vault session, validating
    /// signer, account distinctness, domain token program, mint, user token account, and vault.
    #[inline(never)]
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn open_vault_session<'a>(
        program_id: &'a Address,
        ch: &'a mut AccountView,
        trader: &'a mut AccountView,
        owner: &AccountView,
        mint: &AccountView,
        user_token: &AccountView,
        vault: &AccountView,
        token_program: &AccountView,
        reject_if_paused: bool,
    ) -> Result<
        (
            Handle<'a, Clearinghouse>,
            Handle<'a, TraderAccount>,
            DomainId,
            VaultMeta,
        ),
        ProgramError,
    > {
        require_signer(owner)?;
        require_distinct(&[
            ch.address(),
            trader.address(),
            owner.address(),
            mint.address(),
            user_token.address(),
            vault.address(),
        ])?;

        let ch_addr = *ch.address();
        let (trader_h, domain_id) =
            open_active_trader(trader, program_id, &ch_addr, owner.address(), None)?;

        let mut tok_prog_addr = Address::new_from_array([0; 32]);
        let mut collateral_mint = WireAddress::ZERO;
        let mut vault_wire = WireAddress::ZERO;
        let mut decimals = 0u8;
        let mut ch_auth = WireAddress::ZERO;
        let mut ch_bump = 0u8;
        let mut ch_paused = false;
        let ch_h = pinocchio::open::<Clearinghouse>(ch, program_id, |c| {
            ch_paused = c.paused()?;
            if reject_if_paused && ch_paused {
                return Err(PercolatorError::Paused.into());
            }
            let d = c
                .domains()?
                .get(&domain_id)?
                .ok_or(PercolatorError::DomainNotFound)?;
            tok_prog_addr = wire_to_addr(d.token_program);
            collateral_mint = d.collateral_mint;
            vault_wire = d.vault;
            decimals = d.decimals;
            ch_auth = c.authority();
            ch_bump = c.bump();
            Ok(())
        })?;

        require_program(token_program, &tok_prog_addr)?;
        if !wire_eq_addr(collateral_mint, mint.address())
            || !wire_eq_addr(vault_wire, vault.address())
        {
            return Err(ProgramError::InvalidAccountData);
        }
        token::validate_token_account(
            user_token,
            &tok_prog_addr,
            collateral_mint.as_bytes(),
            Some(owner.address()),
            false,
        )?;
        let pre_vault = token::validate_token_account(
            vault,
            &tok_prog_addr,
            collateral_mint.as_bytes(),
            Some(&ch_addr),
            true,
        )?;

        Ok((
            ch_h,
            trader_h,
            domain_id,
            VaultMeta {
                tok_prog_addr,
                decimals,
                ch_auth,
                ch_bump,
                ch_paused,
                pre_vault,
            },
        ))
    }

    /// Transfer `amount` from `user_token` into `vault` under `cpi_locked` and return the
    /// exact post-CPI `vault_after - pre_vault` balance delta (`#183` fee-on-transfer safe).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn transfer_into_vault_measured(
        ch_h: &mut Handle<'_, Clearinghouse>,
        trader_h: &mut Handle<'_, TraderAccount>,
        meta: &VaultMeta,
        mint: &AccountView,
        user_token: &AccountView,
        vault: &AccountView,
        owner: &AccountView,
        amount: u64,
    ) -> Result<u64, ProgramError> {
        pinocchio::cpi_locked((&mut *ch_h, &mut *trader_h), |_| {
            token::invoke_transfer_checked(
                &meta.tok_prog_addr,
                user_token,
                mint,
                vault,
                owner,
                amount,
                meta.decimals,
                &[],
            )
        })?;
        let ch_addr = *ch_h.address();
        let post_vault = token::validate_token_account(
            vault,
            &meta.tok_prog_addr,
            mint.address().as_array(),
            Some(&ch_addr),
            true,
        )?;
        let received = post_vault
            .checked_sub(meta.pre_vault)
            .ok_or(PercolatorError::Overflow)?;
        if received == 0 {
            return Err(PercolatorError::ZeroAmount.into());
        }
        Ok(received)
    }

    /// Transfer `amount` from `vault` to `user_token` signed by the `Clearinghouse` PDA
    /// under `cpi_locked`.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn transfer_out_of_vault_signed(
        ch_h: &mut Handle<'_, Clearinghouse>,
        trader_h: &mut Handle<'_, TraderAccount>,
        meta: &VaultMeta,
        mint: &AccountView,
        user_token: &AccountView,
        vault: &AccountView,
        amount: u64,
    ) -> ProgramResult {
        let bump_arr = [meta.ch_bump];
        let ch_seeds = [
            Seed::from(CLEARINGHOUSE_SEED),
            Seed::from(meta.ch_auth.as_bytes().as_slice()),
            Seed::from(&bump_arr),
        ];
        pinocchio::cpi_locked((ch_h, trader_h), |[ch_view, _]| {
            token::invoke_transfer_checked(
                &meta.tok_prog_addr,
                vault,
                mint,
                user_token,
                ch_view,
                amount,
                meta.decimals,
                &[Signer::from(&ch_seeds)],
            )
        })
    }

    /// Materialize a leg's post-ADL effective size and ADL PnL against `m` and `wiped`.
    fn materialize_leg_from_market(
        mid: MarketId,
        leg: PositionLeg,
        m: &MarketState,
        wiped: &MapRef<'_, WipedKey, WipedEpochState>,
    ) -> Result<(i64, i128), ProgramError> {
        let is_short = leg.size_e6 < 0;
        let side = if is_short { m.short } else { m.long };
        let wiped_k = if leg.side_epoch < side.epoch {
            let wk = engine::make_wiped_key(mid, is_short, leg.side_epoch);
            wiped.get(&wk)?.map(|w| w.final_k_e6)
        } else {
            None
        };
        engine::materialize_leg_adl(leg, side.adl_scale_e9, side.adl_k_e6, side.epoch, wiped_k)
            .map_err(ProgramError::from)
    }

    /// Fully value a leg (ADL materialization + mark-to-market + funding PnL).
    #[inline(never)]
    fn value_leg(
        mid: MarketId,
        leg: PositionLeg,
        m: &MarketState,
        wiped: &MapRef<'_, WipedKey, WipedEpochState>,
    ) -> Result<LegValuation, ProgramError> {
        let (eff_size, adl_pnl) = materialize_leg_from_market(mid, leg, m, wiped)?;
        let (mark_pnl, fund_pnl) = if eff_size == 0 {
            (0, 0)
        } else {
            // Mark price PnL: floor(eff_size * (oracle_price - entry_price) / 1e6)
            // Floor toward -infinity so profits round down and losses round up in magnitude.
            let price_diff = i128::from(m.oracle_price_e6) - i128::from(leg.entry_price_e6);
            let mark_pnl = i128::from(eff_size)
                .checked_mul(price_diff)
                .ok_or(PercolatorError::Overflow)?
                .div_euclid(PRICE_SCALE as i128);
            // Funding PnL: floor(-eff_size * (cum_funding - entry_funding) / 1e9)
            let fund_diff = m
                .cum_funding_e9
                .checked_sub(leg.entry_funding_e9)
                .ok_or(PercolatorError::Overflow)?;
            let fund_pnl = (-i128::from(eff_size))
                .checked_mul(fund_diff)
                .ok_or(PercolatorError::Overflow)?
                .div_euclid(FUNDING_SCALE);
            (mark_pnl, fund_pnl)
        };
        Ok(LegValuation {
            eff_size,
            adl_pnl,
            mark_pnl,
            fund_pnl,
        })
    }

    /// Conservative margin check: only negative unrealized PnL reduces senior capital;
    /// unsettled positive unrealized PnL cannot satisfy margin requirements.
    #[inline(always)]
    fn require_conservative_margin(cap: u64, unrealized: i128, req: u64) -> ProgramResult {
        let neg_unreal = if unrealized < 0 { unrealized } else { 0 };
        let eff_equity = i128::from(cap)
            .checked_add(neg_unreal)
            .ok_or(PercolatorError::Overflow)?;
        if eff_equity < i128::from(req) {
            return Err(PercolatorError::MarginViolation.into());
        }
        Ok(())
    }

    /// Returns `true` iff `delta` strictly reduces `pre_size` toward zero without flipping sign.
    #[inline(always)]
    fn is_risk_reducing(pre_size: i64, delta: i64) -> bool {
        ((pre_size > 0 && delta < 0) || (pre_size < 0 && delta > 0))
            && delta.unsigned_abs() <= pre_size.unsigned_abs()
    }

    /// Apply seized capital, forfeited/added junior PnL, and bad-debt waterfall to `dom`,
    /// returning `uncovered` bad debt for opposing-side ADL.
    ///
    /// Security-critical ordering: snapshots FREE unbacked `free_res` AFTER subtracting
    /// `forfeited_pnl` and BEFORE crediting `cap_seized` into `residual_e6` so seized capital
    /// (which backs opposing non-bad-debt gains) is never double-counted as free residual.
    fn apply_domain_bad_debt_waterfall(
        dom: &mut DomainState,
        cap_seized: u64,
        forfeited_pnl: u128,
        added_pnl: u128,
        bad_debt: u64,
    ) -> Result<u64, ProgramError> {
        if forfeited_pnl > 0 {
            dom.pnl_pos_tot_e6 = dom.pnl_pos_tot_e6.saturating_sub(forfeited_pnl);
        }
        let free_res = dom
            .residual_e6
            .saturating_sub(u64::try_from(dom.pnl_pos_tot_e6).unwrap_or(u64::MAX));
        if cap_seized > 0 {
            dom.total_capital_e6 = dom
                .total_capital_e6
                .checked_sub(u128::from(cap_seized))
                .ok_or(PercolatorError::Overflow)?;
            dom.residual_e6 = dom
                .residual_e6
                .checked_add(cap_seized)
                .ok_or(PercolatorError::Overflow)?;
        }
        if added_pnl > 0 {
            dom.pnl_pos_tot_e6 = dom
                .pnl_pos_tot_e6
                .checked_add(added_pnl)
                .ok_or(PercolatorError::Overflow)?;
        }
        if bad_debt == 0 {
            return Ok(0);
        }
        let (_, next_ins, uncovered) =
            engine::absorb_bad_debt_waterfall(bad_debt, free_res, dom.insurance_e6);
        let from_ins = dom.insurance_e6 - next_ins;
        dom.insurance_e6 = next_ins;
        dom.residual_e6 = dom
            .residual_e6
            .checked_add(from_ins)
            .ok_or(PercolatorError::Overflow)?;
        maybe_reset_wiped_insurance_epoch(dom)?;
        Ok(uncovered)
    }

    /// Prune any ADL-wiped dead legs (`eff_size == 0`) and zero stale wiped-epoch `ins_shares`
    /// so dead state NEVER blocks paused flat-exit liveness or `CloseTrader`.
    /// Any bad debt (`loss > trader.capital_e6`) on a wiped leg is routed through the full
    /// bad-debt waterfall (`forfeit victim PnL -> free_res -> insurance_e6`) rather than dropped!
    #[inline(never)]
    fn prune_dead_legs_and_stale_shares(
        ch_h: &mut Handle<'_, Clearinghouse>,
        trader_h: &mut Handle<'_, TraderAccount>,
        domain_id: DomainId,
        slot: u64,
    ) -> Result<u32, ProgramError> {
        let (dom_ins_epoch, warmup_slots) = ch_h.read(|c| {
            let d = c
                .domains()?
                .get(&domain_id)?
                .ok_or(PercolatorError::DomainNotFound)?;
            Ok((d.insurance_epoch, d.warmup_slots))
        })?;
        // Zero stale wiped-epoch LP shares if the LP pool was wiped by bad debt.
        let stale_shares =
            trader_h.read(|t| Ok(t.ins_epoch() != dom_ins_epoch && t.ins_shares() > 0))?;
        if stale_shares {
            trader_h.edit(|mut t| {
                t.set_ins_shares(0);
                t.set_ins_epoch(dom_ins_epoch);
                Ok(())
            })?;
        }
        // Scan and remove any dead legs (`eff_size == 0`), settling WINNING dead legs FIRST
        // so positive `adl_pnl` enters `warming_pnl_e6` before any losing dead leg can tap
        // `free_res` / `insurance_e6` (two-pass ordering prevents cross-leg drain!).
        // Also track whether any open leg (`eff_size != 0`) has positive PnL so a trader
        // cannot bypass cross-margin bad-debt protection via `ix_warmup_and_withdraw_pnl(0)`.
        loop {
            let mut dead_winning: Option<(MarketId, i128)> = None;
            let mut dead_losing: Option<(MarketId, i128)> = None;
            let mut active_count: u32 = 0;
            let mut has_active_winning = false;
            trader_h.read(|t| {
                let legs = t.legs()?;
                let len = legs.len()?;
                ch_h.read(|ch| {
                    let markets = ch.markets()?;
                    let wiped = ch.wiped_epochs()?;
                    for idx in 0..len {
                        let (mid, leg) = legs
                            .get_by_index(idx)?
                            .ok_or(ProgramError::InvalidAccountData)?;
                        let m = markets.get(&mid)?.ok_or(PercolatorError::MarketNotFound)?;
                        let val = value_leg(mid, leg, &m, &wiped)?;
                        if val.eff_size == 0 {
                            if val.adl_pnl >= 0 && dead_winning.is_none() {
                                dead_winning = Some((mid, val.adl_pnl));
                            } else if val.adl_pnl < 0 && dead_losing.is_none() {
                                dead_losing = Some((mid, val.adl_pnl));
                            }
                        } else {
                            active_count += 1;
                            if val.total_pnl()? > 0 {
                                has_active_winning = true;
                            }
                        }
                    }
                    Ok(())
                })
            })?;
            let Some((mid, adl_pnl)) = dead_winning.or(dead_losing) else {
                return Ok(active_count);
            };
            if adl_pnl < 0 {
                let loss = u64::try_from(-adl_pnl).map_err(|_| PercolatorError::Overflow)?;
                let (cap, mat, warm) = trader_h
                    .read(|t| Ok((t.capital_e6(), t.matured_pnl_e6(), t.warming_pnl_e6())))?;
                if loss > cap && has_active_winning {
                    return Err(PercolatorError::PositionNotEmpty.into());
                }
                trader_h.edit(|mut t| {
                    t.legs().remove(&mid)?;
                    Ok(())
                })?;
                let seized = loss.min(cap);
                let bad_debt = loss.saturating_sub(cap);
                if seized > 0 {
                    trader_h.edit_bytes(|buf, _| {
                        engine::withdraw_capital_in_place(buf, seized)
                            .map(|_| ())
                            .map_err(ProgramError::from)
                    })?;
                }
                let mut forfeited_pnl: u128 = 0;
                if bad_debt > 0 && (mat > 0 || warm > 0) {
                    forfeited_pnl = u128::from(mat) + u128::from(warm);
                    trader_h.edit(|mut t| {
                        t.set_matured_pnl_e6(0);
                        t.set_warming_pnl_e6(0);
                        t.set_warmup_rem_slots(0);
                        Ok(())
                    })?;
                }
                edit_domain(ch_h, domain_id, |d| {
                    let _ = apply_domain_bad_debt_waterfall(d, seized, forfeited_pnl, 0, bad_debt)?;
                    Ok(())
                })?;
            } else {
                trader_h.edit(|mut t| {
                    t.legs().remove(&mid)?;
                    Ok(())
                })?;
                if adl_pnl > 0 {
                    let gain = u64::try_from(adl_pnl).map_err(|_| PercolatorError::Overflow)?;
                    trader_h.edit_bytes(|buf, _| {
                        engine::credit_warming_pnl_in_place(buf, gain, slot, warmup_slots)
                            .map(|_| ())
                            .map_err(ProgramError::from)
                    })?;
                    edit_domain(ch_h, domain_id, |d| {
                        d.pnl_pos_tot_e6 = d
                            .pnl_pos_tot_e6
                            .checked_add(u128::from(gain))
                            .ok_or(PercolatorError::Overflow)?;
                        Ok(())
                    })?;
                }
            }
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn init_domain_vault(
        vault: &AccountView,
        mint: &AccountView,
        token_program_addr: &Address,
        ch_addr: &Address,
        payer: &AccountView,
        domain_id: DomainId,
        vault_bump: u8,
        space: usize,
    ) -> ProgramResult {
        if !vault.owned_by(&pinocchio_system::ID) || !vault.is_data_empty() {
            return Err(ProgramError::AccountAlreadyInitialized);
        }
        let rent_min = Rent::get()?.try_minimum_balance(space)?;
        let deficit = rent_min.saturating_sub(vault.lamports());
        let did_le = domain_id.0.to_le_bytes();
        let bump_arr = [vault_bump];
        let seeds = [
            Seed::from(VAULT_SEED),
            Seed::from(ch_addr.as_ref()),
            Seed::from(&did_le),
            Seed::from(&bump_arr),
        ];
        let funding = (deficit > 0).then_some(SysFunding {
            from: payer,
            lamports: deficit,
        });
        CreateAccountAllowPrefund {
            to: vault,
            owner: token_program_addr,
            space: space as u64,
            funding,
        }
        .invoke_signed(&[Signer::from(&seeds)])?;
        token::invoke_initialize_account3(token_program_addr, vault, mint, ch_addr)
    }

    /// Evaluate a trader's mark-to-market unrealized PnL, total IMR, and total MMR across
    /// all active legs in `trader_h` against `ch_h`'s markets & wiped_epochs.
    /// When `fresh_slot` is `Some(slot)`, rejects any open leg whose market oracle is stale or ahead of `slot`.
    /// When `target_market` is `Some(target)`, also captures `(is_short, valuation)` for `target`
    /// and whether any other leg has strictly positive PnL.
    #[inline(never)]
    fn evaluate_trader_margin(
        ch_h: &Handle<'_, Clearinghouse>,
        trader_h: &Handle<'_, TraderAccount>,
        fresh_slot: Option<u64>,
        target_market: Option<MarketId>,
    ) -> Result<MarginEval, ProgramError> {
        let mut unrealized: i128 = 0;
        let mut total_imr: u64 = 0;
        let mut total_mmr: u64 = 0;
        let mut target_leg: Option<(bool, LegValuation)> = None;
        let mut has_other_winning_leg = false;
        trader_h.read(|t| {
            let legs = t.legs()?;
            let len = legs.len()?;
            ch_h.read(|ch| {
                let markets = ch.markets()?;
                let wiped = ch.wiped_epochs()?;
                for idx in 0..len {
                    let (mid, leg) = legs
                        .get_by_index(idx)?
                        .ok_or(ProgramError::InvalidAccountData)?;
                    let m = markets.get(&mid)?.ok_or(PercolatorError::MarketNotFound)?;
                    if let Some(slot) = fresh_slot {
                        if slot < m.last_oracle_slot
                            || slot - m.last_oracle_slot > MAX_ORACLE_STALENESS_SLOTS
                        {
                            return Err(PercolatorError::StaleOracleSlot.into());
                        }
                    }
                    let val = value_leg(mid, leg, &m, &wiped)?;
                    let leg_pnl = val.total_pnl()?;
                    unrealized = unrealized
                        .checked_add(leg_pnl)
                        .ok_or(PercolatorError::Overflow)?;
                    if let Some(target) = target_market {
                        if mid == target {
                            target_leg = Some((leg.size_e6 < 0, val));
                        } else if leg_pnl > 0 {
                            has_other_winning_leg = true;
                        }
                    }
                    let abs_eff = val.eff_size.unsigned_abs();
                    if abs_eff > 0 {
                        let imr =
                            engine::margin_requirement_e6(abs_eff, m.oracle_price_e6, m.imr_bps)?;
                        let mmr =
                            engine::margin_requirement_e6(abs_eff, m.oracle_price_e6, m.mmr_bps)?;
                        total_imr = total_imr
                            .checked_add(imr)
                            .ok_or(PercolatorError::Overflow)?;
                        total_mmr = total_mmr
                            .checked_add(mmr)
                            .ok_or(PercolatorError::Overflow)?;
                    }
                }
                Ok(())
            })
        })?;
        Ok(MarginEval {
            unrealized,
            total_imr,
            total_mmr,
            target_leg,
            has_other_winning_leg,
        })
    }

    /// Settle a trader's leg against a trade delta `delta_size_e6` at `oracle_price_e6`,
    /// realizing PnL & fee against `TraderAccount` and updating `MarketState` OI.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn apply_leg_fill(
        ch_h: &mut Handle<'_, Clearinghouse>,
        trader_h: &mut Handle<'_, TraderAccount>,
        payer: Payer<'_>,
        market_id: MarketId,
        delta_size_e6: i64,
        fee_e6: u64,
        current_slot: u64,
        warmup_slots: u32,
        domain_id: DomainId,
    ) -> ProgramResult {
        let existing_leg = trader_h.read(|t| Ok(t.legs()?.get(&market_id)?))?;
        let (m, mat_opt) = ch_h.read(|ch| {
            let m = ch
                .markets()?
                .get(&market_id)?
                .ok_or(PercolatorError::MarketNotFound)?;
            let mat = match existing_leg {
                Some(leg) => {
                    let wiped = ch.wiped_epochs()?;
                    Some(materialize_leg_from_market(market_id, leg, &m, &wiped)?)
                }
                None => None,
            };
            Ok((m, mat))
        })?;

        let mut realized_pnl: i128 = 0;
        let mut old_eff: i64 = 0;
        if let (Some(leg), Some((eff, adl_pnl))) = (existing_leg, mat_opt) {
            old_eff = eff;
            let fund_diff = m
                .cum_funding_e9
                .checked_sub(leg.entry_funding_e9)
                .ok_or(PercolatorError::Overflow)?;
            let fund_pnl = (-i128::from(eff))
                .checked_mul(fund_diff)
                .ok_or(PercolatorError::Overflow)?
                .div_euclid(FUNDING_SCALE);
            // Realize mark PnL on any closed/reduced portion (Euclidean floor: profits down, losses up).
            let closing_same_dir = (eff > 0 && delta_size_e6 < 0) || (eff < 0 && delta_size_e6 > 0);
            let close_pnl = if closing_same_dir {
                let closed_abs = eff.unsigned_abs().min(delta_size_e6.unsigned_abs());
                let signed_closed = if eff > 0 {
                    closed_abs as i128
                } else {
                    -(closed_abs as i128)
                };
                let pdiff = i128::from(m.oracle_price_e6) - i128::from(leg.entry_price_e6);
                signed_closed
                    .checked_mul(pdiff)
                    .ok_or(PercolatorError::Overflow)?
                    .div_euclid(PRICE_SCALE as i128)
            } else {
                0
            };
            realized_pnl = adl_pnl
                .checked_add(fund_pnl)
                .and_then(|v| v.checked_add(close_pnl))
                .ok_or(PercolatorError::Overflow)?;
        }

        let new_size = old_eff
            .checked_add(delta_size_e6)
            .ok_or(PercolatorError::Overflow)?;
        // Enforce `MIN_LEG_SIZE_E6` on every non-zero leg so live partial ADL (`>= MIN_ADL_SCALE`)
        // can NEVER dust-truncate a leg to `eff_size == 0`!
        if new_size != 0 && new_size.unsigned_abs() < MIN_LEG_SIZE_E6 {
            return Err(PercolatorError::InvalidParams.into());
        }

        // Compute new weighted average entry price if increasing, keep old entry if reducing,
        // or set oracle price if flipping / opening fresh.
        let new_entry_price = if new_size == 0 {
            0
        } else if old_eff == 0 || (old_eff > 0) != (new_size > 0) {
            m.oracle_price_e6
        } else if (old_eff > 0 && delta_size_e6 > 0) || (old_eff < 0 && delta_size_e6 < 0) {
            let old_entry = existing_leg.map_or(m.oracle_price_e6, |l| l.entry_price_e6);
            let num = u128::from(old_eff.unsigned_abs())
                .checked_mul(u128::from(old_entry))
                .and_then(|a| {
                    u128::from(delta_size_e6.unsigned_abs())
                        .checked_mul(u128::from(m.oracle_price_e6))
                        .and_then(|b| a.checked_add(b))
                })
                .ok_or(PercolatorError::Overflow)?;
            let denom = u128::from(new_size.unsigned_abs());
            // Round conservatively against the trader: ceiling for longs (higher entry),
            // floor for shorts (lower entry), preventing dust-add PnL minting or loss erasure.
            let avg = if new_size > 0 {
                num.checked_add(denom - 1)
                    .ok_or(PercolatorError::Overflow)?
                    / denom
            } else {
                num / denom
            };
            u64::try_from(avg).map_err(|_| PercolatorError::Overflow)?
        } else {
            existing_leg.map_or(m.oracle_price_e6, |l| l.entry_price_e6)
        };

        // Lock clearinghouse while elastically growing trader account (`edit_grow` may CPI System).
        pinocchio::cpi_locked(&mut *ch_h, |_| {
            trader_h.edit_grow(payer, |mut t| {
                let mut legs = t.legs();
                if new_size == 0 {
                    legs.remove(&market_id)?;
                } else {
                    let side = if new_size < 0 { m.short } else { m.long };
                    legs.upsert(
                        &market_id,
                        PositionLeg {
                            size_e6: new_size,
                            entry_price_e6: new_entry_price,
                            entry_funding_e9: m.cum_funding_e9,
                            entry_adl_scale_e9: side.adl_scale_e9,
                            entry_adl_k_e6: side.adl_k_e6,
                            side_epoch: side.epoch,
                        },
                    )?;
                }
                Ok(())
            })
        })?;

        // Exact, order-symmetric, zero-double-charge cashflow settlement (`delta(C + I + R) == 0`
        // AND `delta(capital_e6 + warming_pnl_e6) == realized_pnl - fee_e6` identically!):
        // 1. Pay trading fee in cash from senior `capital_e6` up to `cur_cap` (`fee_from_cap`);
        //    any remaining unpaid fee (`unpaid_fee`) reduces `realized_pnl` so winning traders with
        //    `capital_e6 == 0` can never be trapped from closing.
        // 2. If `net_after_unpaid_fee > 0`, credit it into `warming_pnl_e6` & `dom.pnl_pos_tot_e6`.
        // 3. If `net_after_unpaid_fee < 0`, debit it from remaining `capital_e6` into `dom.residual_e6`.
        let cur_cap = trader_h.read(|t| Ok(t.capital_e6()))?;
        let fee_from_cap = fee_e6.min(cur_cap);
        let unpaid_fee = fee_e6 - fee_from_cap;
        let net_after_unpaid_fee = realized_pnl
            .checked_sub(i128::from(unpaid_fee))
            .ok_or(PercolatorError::Overflow)?;
        let loss_to_res: u64 = if net_after_unpaid_fee < 0 {
            u64::try_from(-net_after_unpaid_fee).map_err(|_| PercolatorError::Overflow)?
        } else {
            0u64
        };
        let total_cap_debit = fee_from_cap
            .checked_add(loss_to_res)
            .ok_or(PercolatorError::Overflow)?;
        if total_cap_debit > 0 {
            trader_h.edit_bytes(|buf, _| {
                engine::withdraw_capital_in_place(buf, total_cap_debit)
                    .map(|_| ())
                    .map_err(ProgramError::from)
            })?;
        }
        let pos_pnl_added: u64 = if net_after_unpaid_fee > 0 {
            let gain =
                u64::try_from(net_after_unpaid_fee).map_err(|_| PercolatorError::Overflow)?;
            trader_h.edit_bytes(|buf, _| {
                engine::credit_warming_pnl_in_place(buf, gain, current_slot, warmup_slots)
                    .map(|_| ())
                    .map_err(ProgramError::from)
            })?;
            gain
        } else {
            0u64
        };

        // Update market OI & domain totals in Clearinghouse (`delta(C + I + R) == 0`!).
        ch_h.edit(|mut ch| {
            let mut dom = ch
                .domains()
                .get(&domain_id)?
                .ok_or(PercolatorError::DomainNotFound)?;
            let res_with_loss = dom
                .residual_e6
                .checked_add(loss_to_res)
                .ok_or(PercolatorError::Overflow)?;
            let (next_ins, next_res) = engine::credit_fee_waterfall(
                fee_from_cap,
                dom.insurance_e6,
                dom.insurance_shares,
                res_with_loss,
            )?;
            dom.insurance_e6 = next_ins;
            dom.residual_e6 = next_res;
            dom.pnl_pos_tot_e6 = dom
                .pnl_pos_tot_e6
                .checked_add(u128::from(pos_pnl_added))
                .ok_or(PercolatorError::Overflow)?;
            if total_cap_debit > 0 {
                dom.total_capital_e6 = dom
                    .total_capital_e6
                    .checked_sub(u128::from(total_cap_debit))
                    .ok_or(PercolatorError::Overflow)?;
            }
            ch.domains().upsert(&domain_id, dom)?;

            let mut m_now = ch
                .markets()
                .get(&market_id)?
                .ok_or(PercolatorError::MarketNotFound)?;
            if old_eff > 0 {
                m_now.long.oi_e6 = m_now.long.oi_e6.saturating_sub(old_eff as u64);
            } else if old_eff < 0 {
                m_now.short.oi_e6 = m_now.short.oi_e6.saturating_sub(old_eff.unsigned_abs());
            }
            if new_size > 0 {
                m_now.long.oi_e6 = m_now
                    .long
                    .oi_e6
                    .checked_add(new_size as u64)
                    .ok_or(PercolatorError::Overflow)?;
            } else if new_size < 0 {
                m_now.short.oi_e6 = m_now
                    .short
                    .oi_e6
                    .checked_add(new_size.unsigned_abs())
                    .ok_or(PercolatorError::Overflow)?;
            }
            ch.markets().upsert(&market_id, m_now)?;
            Ok(())
        })
    }

    pub fn process_instruction(
        program_id: &Address,
        accounts: &mut [AccountView],
        data: &[u8],
    ) -> ProgramResult {
        match decode_ix::<PercolatorIx>(data)? {
            PercolatorIxRef::InitializeClearinghouse {
                max_price_cap_bps,
                min_warmup_slots,
            } => ix_initialize_clearinghouse(
                program_id,
                accounts,
                max_price_cap_bps,
                min_warmup_slots,
            ),
            PercolatorIxRef::AddDomain {
                fee_bps,
                warmup_slots,
            } => ix_add_domain(program_id, accounts, fee_bps, warmup_slots),
            PercolatorIxRef::AddMarket {
                domain_id,
                oracle_price_e6,
                oracle_price_cap_bps,
                imr_bps,
                mmr_bps,
            } => ix_add_market(
                program_id,
                accounts,
                domain_id,
                oracle_price_e6,
                oracle_price_cap_bps,
                imr_bps,
                mmr_bps,
            ),
            PercolatorIxRef::OpenTrader { domain_id } => {
                open_trader_common(program_id, accounts, domain_id, false)
            }
            PercolatorIxRef::DepositCapital { amount } => {
                ix_deposit_capital(program_id, accounts, amount)
            }
            PercolatorIxRef::WithdrawCapital { amount } => {
                ix_withdraw_capital(program_id, accounts, amount)
            }
            PercolatorIxRef::UpdateOracle {
                market_id,
                new_price_e6,
                funding_delta_e9,
            } => ix_update_oracle(
                program_id,
                accounts,
                market_id,
                new_price_e6,
                funding_delta_e9,
            ),
            PercolatorIxRef::TradePerp {
                market_id,
                delta_size_e6,
            } => ix_trade_perp(program_id, accounts, market_id, delta_size_e6),
            PercolatorIxRef::WarmupAndWithdrawPnl { claim_e6 } => {
                ix_warmup_and_withdraw_pnl(program_id, accounts, claim_e6)
            }
            PercolatorIxRef::Liquidate { market_id } => {
                ix_liquidate(program_id, accounts, market_id)
            }
            PercolatorIxRef::LpInsurance {
                is_deposit,
                amount_or_shares,
            } => ix_lp_insurance(program_id, accounts, is_deposit, amount_or_shares),
            PercolatorIxRef::MigrateTraderV1ToV2 => {
                ix_migrate_trader_v1_to_v2(program_id, accounts)
            }
            PercolatorIxRef::CloseTrader => ix_close_trader(program_id, accounts),
            PercolatorIxRef::SetPaused { paused } => ix_set_paused(program_id, accounts, paused),
            PercolatorIxRef::OpenTraderV1 { domain_id } => {
                open_trader_common(program_id, accounts, domain_id, true)
            }
        }
    }

    /// Ix 0: InitializeClearinghouse { max_price_cap_bps, min_warmup_slots }
    /// Accounts: [clearinghouse(w), authority(s,w), keeper, system_program]
    #[inline(never)]
    fn ix_initialize_clearinghouse(
        program_id: &Address,
        accounts: &mut [AccountView],
        max_price_cap_bps: u16,
        min_warmup_slots: u32,
    ) -> ProgramResult {
        if max_price_cap_bps == 0
            || max_price_cap_bps > MAX_ORACLE_PRICE_CAP_BPS
            || min_warmup_slots == 0
        {
            return Err(PercolatorError::InvalidParams.into());
        }
        let [ch, authority, keeper, system_program] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(authority)?;
        require_writable(authority)?;
        require_program(system_program, &pinocchio_system::ID)?;
        require_distinct(&[ch.address(), authority.address()])?;
        require_distinct(&[ch.address(), keeper.address()])?;

        let seeds = [CLEARINGHOUSE_SEED, authority.address().as_ref()];
        let bump = require_canonical_pda(ch.address(), program_id, &seeds)?;
        let slot = Clock::get()?.slot;
        pinocchio::create::<Clearinghouse>(
            ch,
            program_id,
            Payer::Signer {
                payer: authority,
                system_program,
            },
            0,
            Some(&seeds),
            ClearinghouseInit {
                authority: to_wire(authority.address()),
                keeper: to_wire(keeper.address()),
                bump,
                paused: false,
                next_domain_id: 0,
                next_market_id: 0,
                max_price_cap_bps,
                min_warmup_slots,
                total_liquidations: 0,
                total_adl_events: 0,
                last_crank_slot: slot,
                domains: &[],
                markets: &[],
                wiped_epochs: &[],
            },
        )?;
        Ok(())
    }

    /// Ix 1: AddDomain { fee_bps, warmup_slots }
    /// Accounts: [clearinghouse(w), authority(s,w), mint, vault(w), token_program, system_program]
    #[inline(never)]
    fn ix_add_domain(
        program_id: &Address,
        accounts: &mut [AccountView],
        fee_bps: u16,
        warmup_slots: u32,
    ) -> ProgramResult {
        if fee_bps > MAX_FEE_BPS || warmup_slots == 0 {
            return Err(PercolatorError::InvalidParams.into());
        }
        let [ch, authority, mint, vault, token_program, system_program] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(authority)?;
        require_writable(authority)?;
        require_program(system_program, &pinocchio_system::ID)?;
        token::validate_token_program(token_program)?;
        let (decimals, vault_space) = token::validate_mint(mint, token_program.address())?;
        // Enforce 6-decimal collateral unit parity with all `_e6` margin/PnL accounting.
        if decimals != 6 {
            return Err(PercolatorError::InvalidParams.into());
        }
        require_distinct(&[
            ch.address(),
            authority.address(),
            mint.address(),
            vault.address(),
        ])?;

        let mut domain_id = DomainId(0);
        let mut ch_h = pinocchio::open::<Clearinghouse>(ch, program_id, |c| {
            require_authority(c.authority().as_bytes(), authority.address())?;
            if warmup_slots < c.min_warmup_slots() {
                return Err(PercolatorError::InvalidParams.into());
            }
            domain_id = DomainId(c.next_domain_id());
            Ok(())
        })?;
        let ch_addr = *ch_h.address();
        let did_le = domain_id.0.to_le_bytes();
        let vault_bump = require_canonical_pda(
            vault.address(),
            program_id,
            &[VAULT_SEED, ch_addr.as_ref(), &did_le],
        )?;

        pinocchio::cpi_locked(&mut ch_h, |_| {
            init_domain_vault(
                vault,
                mint,
                token_program.address(),
                &ch_addr,
                authority,
                domain_id,
                vault_bump,
                vault_space,
            )
        })?;

        let payer = Payer::Signer {
            payer: authority,
            system_program,
        };
        let next_id = domain_id
            .0
            .checked_add(1)
            .ok_or(PercolatorError::Overflow)?;
        ch_h.edit_grow(payer, |mut c| {
            c.set_next_domain_id(next_id);
            c.domains().insert(
                &domain_id,
                DomainState {
                    collateral_mint: to_wire(mint.address()),
                    token_program: to_wire(token_program.address()),
                    vault: to_wire(vault.address()),
                    vault_bump,
                    decimals,
                    insurance_e6: 0,
                    insurance_shares: 0,
                    insurance_epoch: 0,
                    residual_e6: 0,
                    pnl_pos_tot_e6: 0,
                    total_capital_e6: 0,
                    fee_bps,
                    warmup_slots,
                },
            )?;
            Ok(())
        })
    }

    /// Ix 2: AddMarket { domain_id, oracle_price_e6, oracle_price_cap_bps, imr_bps, mmr_bps }
    /// Accounts: [clearinghouse(w), authority(s,w), system_program]
    #[inline(never)]
    fn ix_add_market(
        program_id: &Address,
        accounts: &mut [AccountView],
        domain_id: DomainId,
        oracle_price_e6: u64,
        oracle_price_cap_bps: u16,
        imr_bps: u16,
        mmr_bps: u16,
    ) -> ProgramResult {
        if oracle_price_e6 == 0
            || oracle_price_e6 > MAX_ORACLE_PRICE_E6
            || oracle_price_cap_bps == 0
            || oracle_price_cap_bps > MAX_ORACLE_PRICE_CAP_BPS
            || mmr_bps == 0
            || imr_bps <= mmr_bps
            || imr_bps > MAX_IMR_BPS
        {
            return Err(PercolatorError::InvalidParams.into());
        }
        let [ch, authority, system_program] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(authority)?;
        require_writable(authority)?;
        require_program(system_program, &pinocchio_system::ID)?;
        require_distinct(&[ch.address(), authority.address()])?;

        let mut market_id = MarketId(0);
        let mut ch_h = pinocchio::open::<Clearinghouse>(ch, program_id, |c| {
            require_authority(c.authority().as_bytes(), authority.address())?;
            if oracle_price_cap_bps > c.max_price_cap_bps() {
                return Err(PercolatorError::InvalidParams.into());
            }
            if !c.domains()?.contains_key(&domain_id)? {
                return Err(PercolatorError::DomainNotFound.into());
            }
            market_id = MarketId(c.next_market_id());
            Ok(())
        })?;
        let next_mid = market_id
            .0
            .checked_add(1)
            .ok_or(PercolatorError::Overflow)?;
        let slot = Clock::get()?.slot;
        ch_h.edit_grow(
            Payer::Signer {
                payer: authority,
                system_program,
            },
            |mut c| {
                c.set_next_market_id(next_mid);
                c.markets().insert(
                    &market_id,
                    MarketState {
                        domain_id,
                        oracle_price_e6,
                        last_oracle_slot: slot,
                        oracle_price_cap_bps,
                        imr_bps,
                        mmr_bps,
                        cum_funding_e9: 0,
                        long: AdlSide {
                            oi_e6: 0,
                            adl_scale_e9: ADL_SCALE,
                            adl_k_e6: 0,
                            epoch: 0,
                        },
                        short: AdlSide {
                            oi_e6: 0,
                            adl_scale_e9: ADL_SCALE,
                            adl_k_e6: 0,
                            epoch: 0,
                        },
                    },
                )?;
                Ok(())
            },
        )
    }

    /// Ix 3 (`is_v1 = false`): OpenTrader { domain_id }
    /// Ix 14 (`is_v1 = true`): OpenTraderV1 { domain_id } creates a legacy V1 trader account
    /// (`124 B`) so tests can exercise live same-PDA `V1 -> V2` `Handle::migrate` (Bug C-1 regression).
    /// Accounts: [clearinghouse, trader(w), owner(s,w), system_program]
    #[inline(never)]
    fn open_trader_common(
        program_id: &Address,
        accounts: &mut [AccountView],
        domain_id: DomainId,
        is_v1: bool,
    ) -> ProgramResult {
        let [ch, trader, owner, system_program] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(owner)?;
        require_writable(owner)?;
        require_program(system_program, &pinocchio_system::ID)?;
        require_distinct(&[ch.address(), trader.address(), owner.address()])?;

        pinocchio::read::<Clearinghouse, _>(ch, program_id, |c| {
            if !c.domains()?.contains_key(&domain_id)? {
                return Err(PercolatorError::DomainNotFound.into());
            }
            Ok(())
        })?;

        let did_le = domain_id.0.to_le_bytes();
        let seeds = [
            TRADER_SEED,
            ch.address().as_ref(),
            owner.address().as_ref(),
            &did_le,
        ];
        let bump = require_canonical_pda(trader.address(), program_id, &seeds)?;
        let slot = Clock::get()?.slot;
        let payer = Payer::Signer {
            payer: owner,
            system_program,
        };
        if is_v1 {
            pinocchio::create::<TraderAccountV1>(
                trader,
                program_id,
                payer,
                0,
                Some(&seeds),
                TraderAccountV1Init {
                    clearinghouse: to_wire(ch.address()),
                    owner: to_wire(owner.address()),
                    domain_id,
                    bump,
                    frozen: false,
                    capital_e6: 0,
                    matured_pnl_e6: 0,
                    warming_pnl_e6: 0,
                    last_warmup_slot: slot,
                    warmup_rem_slots: 0,
                    legs: &[],
                },
            )?;
        } else {
            pinocchio::create::<TraderAccount>(
                trader,
                program_id,
                payer,
                0,
                Some(&seeds),
                TraderAccountInit {
                    clearinghouse: to_wire(ch.address()),
                    owner: to_wire(owner.address()),
                    ins_shares: 0,
                    domain_id,
                    bump,
                    frozen: false,
                    ins_epoch: 0,
                    capital_e6: 0,
                    matured_pnl_e6: 0,
                    warming_pnl_e6: 0,
                    last_warmup_slot: slot,
                    warmup_rem_slots: 0,
                    legs: &[],
                },
            )?;
        }
        Ok(())
    }

    /// Ix 4: DepositCapital { amount }
    /// Measures exact post-CPI `vault_after - vault_before` (`received`, `#183` safe!)
    /// and executes Verus-verified `engine::deposit_capital_in_place` via `Handle::edit_bytes`.
    /// Accounts: [clearinghouse(w), trader(w), owner(s), mint, user_token(w), vault(w), token_program]
    #[inline(never)]
    fn ix_deposit_capital(
        program_id: &Address,
        accounts: &mut [AccountView],
        amount: u64,
    ) -> ProgramResult {
        if amount == 0 {
            return Err(PercolatorError::ZeroAmount.into());
        }
        let [ch, trader, owner, mint, user_token, vault, token_program] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        let (mut ch_h, mut trader_h, domain_id, meta) = open_vault_session(
            program_id,
            ch,
            trader,
            owner,
            mint,
            user_token,
            vault,
            token_program,
            true,
        )?;
        let received = transfer_into_vault_measured(
            &mut ch_h,
            &mut trader_h,
            &meta,
            mint,
            user_token,
            vault,
            owner,
            amount,
        )?;

        // Execute Verus-verified `&mut [u8]` deposit kernel directly on `TraderAccount` bytes!
        trader_h.edit_bytes(|buf, _| {
            engine::deposit_capital_in_place(buf, received)
                .map(|_| ())
                .map_err(ProgramError::from)
        })?;
        edit_domain(&mut ch_h, domain_id, |d| {
            check_domain_supply_cap(d, received)?;
            d.total_capital_e6 = d
                .total_capital_e6
                .checked_add(u128::from(received))
                .ok_or(PercolatorError::Overflow)?;
            Ok(())
        })
    }

    /// Ix 5: WithdrawCapital { amount }
    /// Guarantees flat-exit liveness (`#81`, `#250`): flat traders can ALWAYS withdraw
    /// 100% of senior `capital_e6` even when `Clearinghouse::paused == true`.
    /// Accounts: [clearinghouse(w), trader(w), owner(s), mint, user_token(w), vault(w), token_program]
    #[inline(never)]
    fn ix_withdraw_capital(
        program_id: &Address,
        accounts: &mut [AccountView],
        amount: u64,
    ) -> ProgramResult {
        if amount == 0 {
            return Err(PercolatorError::ZeroAmount.into());
        }
        let [ch, trader, owner, mint, user_token, vault, token_program] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        let (mut ch_h, mut trader_h, domain_id, meta) = open_vault_session(
            program_id,
            ch,
            trader,
            owner,
            mint,
            user_token,
            vault,
            token_program,
            false,
        )?;

        // Prune any ADL-wiped/dust-rounded dead legs (`eff_size == 0`) & stale wiped LP shares
        // BEFORE checking `paused` so wiped legs NEVER trap paused flat-exit liveness (#81/#250)!
        let slot = Clock::get()?.slot;
        let active_legs =
            prune_dead_legs_and_stale_shares(&mut ch_h, &mut trader_h, domain_id, slot)?;
        if meta.ch_paused && active_legs > 0 {
            return Err(PercolatorError::Paused.into());
        }
        let cur_cap = trader_h.read(|t| Ok(t.capital_e6()))?;

        if active_legs == 0 {
            engine::check_flat_exit_allowed(0, amount, cur_cap)?;
        } else {
            let eval = evaluate_trader_margin(&ch_h, &trader_h, Some(slot), None)?;
            let rem_cap = cur_cap
                .checked_sub(amount)
                .ok_or(PercolatorError::InsufficientCapital)?;
            require_conservative_margin(rem_cap, eval.unrealized, eval.total_imr)?;
        }

        // Execute Verus-verified `&mut [u8]` withdrawal kernel directly on `TraderAccount` bytes!
        trader_h.edit_bytes(|buf, _| {
            engine::withdraw_capital_in_place(buf, amount)
                .map(|_| ())
                .map_err(ProgramError::from)
        })?;
        edit_domain(&mut ch_h, domain_id, |d| {
            d.total_capital_e6 = d
                .total_capital_e6
                .checked_sub(u128::from(amount))
                .ok_or(PercolatorError::Overflow)?;
            Ok(())
        })?;

        transfer_out_of_vault_signed(
            &mut ch_h,
            &mut trader_h,
            &meta,
            mint,
            user_token,
            vault,
            amount,
        )
    }

    /// Ix 6: UpdateOracle { market_id, new_price_e6, funding_delta_e9 }
    /// Enforces mandatory `oracle_price_cap_bps` (`#36`/`#82`) and monotonic slot (`#78`).
    /// Accounts: [clearinghouse(w), keeper_or_authority(s)]
    #[inline(never)]
    fn ix_update_oracle(
        program_id: &Address,
        accounts: &mut [AccountView],
        market_id: MarketId,
        new_price_e6: u64,
        funding_delta_e9: i64,
    ) -> ProgramResult {
        let [ch, signer] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(signer)?;
        require_distinct(&[ch.address(), signer.address()])?;

        let mut ch_h = pinocchio::open::<Clearinghouse>(ch, program_id, |c| {
            let ok = wire_eq_addr(c.authority(), signer.address())
                || wire_eq_addr(c.keeper(), signer.address());
            if !ok {
                return Err(blubber::Error::new(blubber::ErrorKind::Unauthorized, 0).into());
            }
            Ok(())
        })?;
        let slot = Clock::get()?.slot;
        ch_h.edit(|mut c| {
            let mut m = c
                .markets()
                .get(&market_id)?
                .ok_or(PercolatorError::MarketNotFound)?;
            let validated = engine::validate_oracle_update(
                m.oracle_price_e6,
                m.last_oracle_slot,
                m.oracle_price_cap_bps,
                new_price_e6,
                funding_delta_e9,
                slot,
            )?;
            m.oracle_price_e6 = validated;
            m.last_oracle_slot = slot;
            m.cum_funding_e9 = m
                .cum_funding_e9
                .checked_add(i128::from(funding_delta_e9))
                .ok_or(PercolatorError::Overflow)?;
            c.markets().upsert(&market_id, m)?;
            c.set_last_crank_slot(slot);
            Ok(())
        })
    }

    /// Ix 7: TradePerp { market_id, delta_size_e6 }
    /// Bilateral perp trade between `taker` and `maker` strictly in `market.domain_id`.
    /// Accounts: [clearinghouse(w), taker_trader(w), maker_trader(w), taker(s,w), maker(s), system_program]
    #[inline(never)]
    fn ix_trade_perp(
        program_id: &Address,
        accounts: &mut [AccountView],
        market_id: MarketId,
        delta_size_e6: i64,
    ) -> ProgramResult {
        if delta_size_e6 == 0 || delta_size_e6 == i64::MIN {
            return Err(PercolatorError::ZeroAmount.into());
        }
        let [ch, taker_acc, maker_acc, taker, maker, system_program] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(taker)?;
        require_writable(taker)?;
        require_signer(maker)?;
        require_program(system_program, &pinocchio_system::ID)?;
        require_distinct(&[
            ch.address(),
            taker_acc.address(),
            maker_acc.address(),
            taker.address(),
            maker.address(),
        ])?;

        let ch_addr = *ch.address();
        let slot = Clock::get()?.slot;
        let mut domain_id = DomainId(0);
        let mut fee_bps = 0u16;
        let mut warmup_slots = 0u32;
        let mut oracle_price_e6 = 0u64;
        let mut ch_h = pinocchio::open::<Clearinghouse>(ch, program_id, |c| {
            if c.paused()? {
                return Err(PercolatorError::Paused.into());
            }
            let m = c
                .markets()?
                .get(&market_id)?
                .ok_or(PercolatorError::MarketNotFound)?;
            if slot < m.last_oracle_slot || slot - m.last_oracle_slot > MAX_ORACLE_STALENESS_SLOTS {
                return Err(PercolatorError::StaleOracleSlot.into());
            }
            let d = c
                .domains()?
                .get(&m.domain_id)?
                .ok_or(PercolatorError::DomainNotFound)?;
            domain_id = m.domain_id;
            fee_bps = d.fee_bps;
            warmup_slots = d.warmup_slots;
            oracle_price_e6 = m.oracle_price_e6;
            Ok(())
        })?;

        let (mut taker_h, _) = open_active_trader(
            taker_acc,
            program_id,
            &ch_addr,
            taker.address(),
            Some(domain_id),
        )?;
        let (mut maker_h, _) = open_active_trader(
            maker_acc,
            program_id,
            &ch_addr,
            maker.address(),
            Some(domain_id),
        )?;

        let fee_e6 =
            engine::compute_trade_fee_e6(delta_size_e6.unsigned_abs(), oracle_price_e6, fee_bps)?;
        // Materialize ADL on pre-trade legs BEFORE checking risk-reducing status (prevents IMR bypass after ADL!).
        let taker_leg = taker_h.read(|t| Ok(t.legs()?.get(&market_id)?))?;
        let maker_leg = maker_h.read(|t| Ok(t.legs()?.get(&market_id)?))?;
        let (taker_pre_size, maker_pre_size) = if taker_leg.is_some() || maker_leg.is_some() {
            ch_h.read(|c| {
                let m = c
                    .markets()?
                    .get(&market_id)?
                    .ok_or(PercolatorError::MarketNotFound)?;
                let wiped = c.wiped_epochs()?;
                let taker_eff = match taker_leg {
                    Some(leg) => materialize_leg_from_market(market_id, leg, &m, &wiped)?.0,
                    None => 0,
                };
                let maker_eff = match maker_leg {
                    Some(leg) => materialize_leg_from_market(market_id, leg, &m, &wiped)?.0,
                    None => 0,
                };
                Ok((taker_eff, maker_eff))
            })?
        } else {
            (0, 0)
        };
        let taker_reducing = is_risk_reducing(taker_pre_size, delta_size_e6);
        let maker_delta = -delta_size_e6;
        let maker_reducing = is_risk_reducing(maker_pre_size, maker_delta);
        let payer = Payer::Signer {
            payer: taker,
            system_program,
        };

        // Lock maker while filling taker (may edit_grow), then lock taker while filling maker.
        pinocchio::cpi_locked(&mut maker_h, |_| {
            apply_leg_fill(
                &mut ch_h,
                &mut taker_h,
                payer,
                market_id,
                delta_size_e6,
                fee_e6,
                slot,
                warmup_slots,
                domain_id,
            )
        })?;
        pinocchio::cpi_locked(&mut taker_h, |_| {
            apply_leg_fill(
                &mut ch_h,
                &mut maker_h,
                payer,
                market_id,
                maker_delta,
                fee_e6,
                slot,
                warmup_slots,
                domain_id,
            )
        })?;

        // Enforce IMR on risk-increasing trades, or MMR on strictly risk-reducing closes.
        for (h, is_reducing) in [(&taker_h, taker_reducing), (&maker_h, maker_reducing)] {
            let eval = evaluate_trader_margin(&ch_h, h, Some(slot), None)?;
            let cap = h.read(|t| Ok(t.capital_e6()))?;
            require_conservative_margin(
                cap,
                eval.unrealized,
                if is_reducing {
                    eval.total_mmr
                } else {
                    eval.total_imr
                },
            )?;
        }
        Ok(())
    }

    /// Ix 8: WarmupAndWithdrawPnl { claim_e6 }
    /// Executes Verus-verified linear warmup + monotonic uniform haircut (`h_d' >= h_d`)
    /// directly on `TraderAccount` bytes!
    /// Accounts: [clearinghouse(w), trader(w), owner(s), mint, user_token(w), vault(w), token_program]
    #[inline(never)]
    fn ix_warmup_and_withdraw_pnl(
        program_id: &Address,
        accounts: &mut [AccountView],
        claim_e6: u64,
    ) -> ProgramResult {
        let [ch, trader, owner, mint, user_token, vault, token_program] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        let (mut ch_h, mut trader_h, domain_id, meta) = open_vault_session(
            program_id,
            ch,
            trader,
            owner,
            mint,
            user_token,
            vault,
            token_program,
            false,
        )?;

        let slot = Clock::get()?.slot;
        // Prune any ADL-wiped dead legs (`eff_size == 0`) & stale wiped LP shares first!
        let active_legs =
            prune_dead_legs_and_stale_shares(&mut ch_h, &mut trader_h, domain_id, slot)?;
        let matured_now = trader_h.edit_bytes(|buf, _| {
            engine::advance_warmup_in_place(buf, slot)
                .map(|(m, _)| m)
                .map_err(ProgramError::from)
        })?;
        if claim_e6 == 0 {
            return Ok(());
        }
        // Reject open-position profit withdrawals while paused, and enforce fresh-oracle IMR!
        if active_legs > 0 {
            if meta.ch_paused {
                return Err(PercolatorError::Paused.into());
            }
            let eval = evaluate_trader_margin(&ch_h, &trader_h, Some(slot), None)?;
            let cur_cap = trader_h.read(|t| Ok(t.capital_e6()))?;
            require_conservative_margin(cur_cap, eval.unrealized, eval.total_imr)?;
        }
        if claim_e6 > matured_now {
            return Err(PercolatorError::InsufficientCapital.into());
        }
        // Apply uniform haircut directly against fresh post-prune domain state before debiting trader.
        let payout = edit_domain(&mut ch_h, domain_id, |d| {
            let (payout, next_res, next_tot) =
                engine::haircut_payout(claim_e6, d.residual_e6, d.pnl_pos_tot_e6)?;
            d.residual_e6 = next_res;
            d.pnl_pos_tot_e6 = next_tot;
            Ok(payout)
        })?;
        trader_h.edit(|mut t| {
            t.set_matured_pnl_e6(matured_now - claim_e6);
            Ok(())
        })?;

        if payout > 0 {
            transfer_out_of_vault_signed(
                &mut ch_h,
                &mut trader_h,
                &meta,
                mint,
                user_token,
                vault,
                payout,
            )?;
        }
        Ok(())
    }

    /// Ix 9: Liquidate { market_id }
    /// Liquidates an underwater trader leg, absorbing bad debt through
    /// `capital -> Residual_d -> Insurance_d -> O(1) opposing ADL` (with lossless
    /// `wiped_epochs` on 100% wipe) and routing liquidator bonus strictly into
    /// `liquidator.warming_pnl_e6` (`#22`)!
    /// Accounts: [clearinghouse(w), victim_trader(w), liq_trader(w), liquidator(s,w), system_program]
    #[inline(never)]
    fn ix_liquidate(
        program_id: &Address,
        accounts: &mut [AccountView],
        market_id: MarketId,
    ) -> ProgramResult {
        let [ch, victim_acc, liq_acc, liquidator, system_program] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(liquidator)?;
        require_writable(liquidator)?;
        require_program(system_program, &pinocchio_system::ID)?;
        require_distinct(&[
            ch.address(),
            victim_acc.address(),
            liq_acc.address(),
            liquidator.address(),
        ])?;

        let ch_addr = *ch.address();
        let mut domain_id = DomainId(0);
        let mut oracle_price_e6 = 0u64;
        let mut warmup_slots = 0u32;
        let mut ch_h = pinocchio::open::<Clearinghouse>(ch, program_id, |c| {
            let m = c
                .markets()?
                .get(&market_id)?
                .ok_or(PercolatorError::MarketNotFound)?;
            let d = c
                .domains()?
                .get(&m.domain_id)?
                .ok_or(PercolatorError::DomainNotFound)?;
            domain_id = m.domain_id;
            oracle_price_e6 = m.oracle_price_e6;
            warmup_slots = d.warmup_slots;
            Ok(())
        })?;

        let mut victim_h = pinocchio::open::<TraderAccount>(victim_acc, program_id, |t| {
            if !wire_eq_addr(t.clearinghouse(), &ch_addr) || t.domain_id() != domain_id {
                return Err(PercolatorError::DomainMismatch.into());
            }
            Ok(())
        })?;

        let (mut liq_h, _) = open_active_trader(
            liq_acc,
            program_id,
            &ch_addr,
            liquidator.address(),
            Some(domain_id),
        )?;

        let eval = evaluate_trader_margin(&ch_h, &victim_h, None, Some(market_id))?;
        let victim_cap = victim_h.read(|t| Ok(t.capital_e6()))?;
        let equity = i128::from(victim_cap)
            .checked_add(eval.unrealized)
            .ok_or(PercolatorError::Overflow)?;
        if equity >= i128::from(eval.total_mmr) {
            return Err(PercolatorError::NotLiquidatable.into());
        }

        let (is_short, val) = eval.target_leg.ok_or(PercolatorError::InvalidParams)?;
        let eff_size = val.eff_size;
        let abs_eff = eff_size.unsigned_abs();
        let leg_pnl = val.total_pnl()?;

        // Cross-margin bad-debt protection: if liquidating this losing leg would
        // trigger `bad_debt > 0`, require ANY profitable open/dead legs on `victim` to be
        // liquidated FIRST (into `victim.warming_pnl_e6`, where `victim_forfeited_pnl` cancels
        // them before tapping `free_res` / `insurance_e6` / opposing ADL)!
        if leg_pnl < 0 {
            let loss = u64::try_from(-leg_pnl).map_err(|_| PercolatorError::Overflow)?;
            if loss > victim_cap && eval.has_other_winning_leg {
                return Err(PercolatorError::PositionNotEmpty.into());
            }
        }

        // Remove victim's liquidated leg and settle against victim's capital (never deleting positive PnL!).
        // Cap `liq_bonus` strictly by positive cross-margin `equity.max(0)` so liquidating a winning
        // leg on an already-insolvent multi-leg account can NEVER extract `victim_cap` and inflate bad debt!
        let equity_bonus_cap = if equity > 0 {
            u64::try_from(equity).unwrap_or(u64::MAX)
        } else {
            0u64
        };
        let mut cap_seized: u64;
        let mut bad_debt: u64 = 0;
        let mut liq_bonus: u64 = 0;
        let mut victim_pos_pnl: u64 = 0;
        let notional_bonus = u64::try_from(
            (u128::from(abs_eff) * u128::from(oracle_price_e6) / PRICE_SCALE)
                * u128::from(LIQ_BONUS_BPS)
                / BPS_DENOM,
        )
        .unwrap_or(u64::MAX)
        .min(equity_bonus_cap);
        if leg_pnl < 0 {
            let loss = u64::try_from(-leg_pnl).map_err(|_| PercolatorError::Overflow)?;
            if loss >= victim_cap {
                cap_seized = victim_cap;
                bad_debt = loss - victim_cap;
            } else {
                cap_seized = loss;
                // Liquidator bonus from remaining victim capital, routed to warming_pnl_e6 (#22)!
                let rem_after_loss = victim_cap - loss;
                liq_bonus = notional_bonus.min(rem_after_loss);
                cap_seized = cap_seized.saturating_add(liq_bonus);
            }
        } else {
            // Victim is underwater purely from `capital + pnl < mmr`: preserve positive `leg_pnl`
            // in `victim.warming_pnl_e6` and cap liquidator bonus strictly by `(equity - leg_pnl).max(0)`
            // (`= victim_cap + other_legs_pnl`) so paying bonus NEVER leaves remaining losing legs under-backed!
            victim_pos_pnl = u64::try_from(leg_pnl).map_err(|_| PercolatorError::Overflow)?;
            let other_equity = equity.saturating_sub(leg_pnl);
            let win_bonus_cap = if other_equity > 0 {
                u64::try_from(other_equity).unwrap_or(u64::MAX)
            } else {
                0u64
            };
            liq_bonus = notional_bonus.min(victim_cap).min(win_bonus_cap);
            cap_seized = liq_bonus;
        }

        // If victim triggers bad debt, forfeit victim's own junior PnL (`matured + warming`)
        // to shrink `pnl_pos_tot_e6` before tapping `free_res` / `insurance_e6` / ADL!
        let mut victim_forfeited_pnl: u128 = 0;
        if bad_debt > 0 {
            let (vm, vw) = victim_h.read(|t| Ok((t.matured_pnl_e6(), t.warming_pnl_e6())))?;
            victim_forfeited_pnl = u128::from(vm) + u128::from(vw);
        }
        victim_h.edit(|mut t| {
            t.legs().remove(&market_id)?;
            t.set_capital_e6(victim_cap - cap_seized);
            if victim_forfeited_pnl > 0 {
                t.set_matured_pnl_e6(0);
                t.set_warming_pnl_e6(0);
                t.set_warmup_rem_slots(0);
            }
            Ok(())
        })?;
        let slot = Clock::get()?.slot;
        if victim_pos_pnl > 0 {
            victim_h.edit_bytes(|buf, _| {
                engine::credit_warming_pnl_in_place(buf, victim_pos_pnl, slot, warmup_slots)
                    .map(|_| ())
                    .map_err(ProgramError::from)
            })?;
        }
        victim_h.trim(None)?;

        if liq_bonus > 0 {
            // Route liquidator incentive strictly into warming_pnl_e6 (#22)!
            liq_h.edit_bytes(|buf, _| {
                engine::credit_warming_pnl_in_place(buf, liq_bonus, slot, warmup_slots)
                    .map(|_| ())
                    .map_err(ProgramError::from)
            })?;
        }

        // Update domain waterfall + opposing-side O(1) ADL if bad_debt exceeds Free Residual + Insurance!
        let payer = Payer::Signer {
            payer: liquidator,
            system_program,
        };
        pinocchio::cpi_locked((&mut victim_h, &mut liq_h), |_| {
            ch_h.edit_grow(payer, |mut c| {
                let mut dom = c
                    .domains()
                    .get(&domain_id)?
                    .ok_or(PercolatorError::DomainNotFound)?;
                let added_pnl = u128::from(liq_bonus) + u128::from(victim_pos_pnl);
                let uncovered = apply_domain_bad_debt_waterfall(
                    &mut dom,
                    cap_seized,
                    victim_forfeited_pnl,
                    added_pnl,
                    bad_debt,
                )?;
                c.domains().upsert(&domain_id, dom)?;

                let mut m = c
                    .markets()
                    .get(&market_id)?
                    .ok_or(PercolatorError::MarketNotFound)?;
                if eff_size > 0 {
                    m.long.oi_e6 = m.long.oi_e6.saturating_sub(abs_eff);
                } else if eff_size < 0 {
                    m.short.oi_e6 = m.short.oi_e6.saturating_sub(abs_eff);
                }

                // Trigger O(1) opposing-side ADL whenever uncovered bad debt remains and opposing OI > 0!
                // Charge opposing OI strictly for the live slice's loss (`mark_pnl + fund_pnl`) divided
                // by `abs_eff`, preventing already-ADL-closed slice losses from amplifying 1,000x onto
                // tiny opposing legs or overflowing `u64` (already-closed slice losses route to uniform haircut).
                let live_pnl = val.live_pnl();
                let live_loss = if live_pnl < 0 {
                    u64::try_from(-live_pnl).unwrap_or(u64::MAX)
                } else {
                    0u64
                };
                let adl_uncovered = uncovered.min(live_loss);
                if adl_uncovered > 0 && abs_eff > 0 {
                    let opp_is_short = !is_short;
                    let opp = if opp_is_short {
                        &mut m.short
                    } else {
                        &mut m.long
                    };
                    if opp.oi_e6 > 0 {
                        let denom_oi = u128::from(abs_eff);
                        let loss_num = u128::from(adl_uncovered)
                            .checked_mul(PRICE_SCALE)
                            .ok_or(PercolatorError::Overflow)?;
                        let loss_per_unit_e6 = u64::try_from(
                            loss_num
                                .checked_add(denom_oi - 1)
                                .ok_or(PercolatorError::Overflow)?
                                / denom_oi,
                        )
                        .map_err(|_| PercolatorError::Overflow)?;
                        let outcome = engine::plan_adl_opposing(
                            opp.oi_e6,
                            opp.adl_scale_e9,
                            opp.adl_k_e6,
                            opp.epoch,
                            abs_eff,
                            m.oracle_price_e6,
                            m.cum_funding_e9,
                            loss_per_unit_e6,
                            opp_is_short,
                        )?;
                        if let Some(final_k) = outcome.wiped_final_k {
                            let wk = engine::make_wiped_key(market_id, opp_is_short, opp.epoch);
                            c.wiped_epochs().upsert(
                                &wk,
                                WipedEpochState {
                                    final_k_e6: final_k,
                                },
                            )?;
                        }
                        opp.oi_e6 = outcome.next_oi;
                        opp.adl_scale_e9 = outcome.next_scale;
                        opp.adl_k_e6 = outcome.next_k;
                        opp.epoch = outcome.next_epoch;
                        let adl_n = c.total_adl_events().saturating_add(1);
                        c.set_total_adl_events(adl_n);
                    }
                }
                c.markets().upsert(&market_id, m)?;
                let liq_n = c.total_liquidations().saturating_add(1);
                c.set_total_liquidations(liq_n);
                Ok(())
            })
        })
    }

    /// Ix 10: LpInsurance { is_deposit, amount_or_shares }
    /// Executes Verus-verified `engine::lp_insurance_{deposit,withdraw}_in_place` directly on
    /// `TraderAccount::ins_shares` (at exact Bug C-1 byte offset `80..88`)!
    /// Accounts: [clearinghouse(w), trader(w), owner(s), mint, user_token(w), vault(w), token_program]
    #[inline(never)]
    fn ix_lp_insurance(
        program_id: &Address,
        accounts: &mut [AccountView],
        is_deposit: bool,
        amount_or_shares: u64,
    ) -> ProgramResult {
        if amount_or_shares == 0 {
            return Err(PercolatorError::ZeroAmount.into());
        }
        let [ch, trader, owner, mint, user_token, vault, token_program] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        let (mut ch_h, mut trader_h, domain_id, meta) = open_vault_session(
            program_id,
            ch,
            trader,
            owner,
            mint,
            user_token,
            vault,
            token_program,
            is_deposit,
        )?;
        let dom = ch_h.read(|c| {
            c.domains()?
                .get(&domain_id)?
                .ok_or_else(|| ProgramError::from(PercolatorError::DomainNotFound))
        })?;

        if is_deposit {
            let received = transfer_into_vault_measured(
                &mut ch_h,
                &mut trader_h,
                &meta,
                mint,
                user_token,
                vault,
                owner,
                amount_or_shares,
            )?;
            check_domain_supply_cap(&dom, received)?;
            let next_dom = trader_h.edit_bytes(|buf, _| {
                engine::lp_insurance_deposit_in_place(dom, buf, received)
                    .map(|(nd, _)| nd)
                    .map_err(ProgramError::from)
            })?;
            ch_h.edit(|mut c| {
                c.domains().upsert(&domain_id, next_dom)?;
                Ok(())
            })
        } else {
            let (mut next_dom, payout) = trader_h.edit_bytes(|buf, _| {
                engine::lp_insurance_withdraw_in_place(dom, buf, amount_or_shares)
                    .map_err(ProgramError::from)
            })?;
            maybe_reset_wiped_insurance_epoch(&mut next_dom)?;
            ch_h.edit(|mut c| {
                c.domains().upsert(&domain_id, next_dom)?;
                Ok(())
            })?;
            transfer_out_of_vault_signed(
                &mut ch_h,
                &mut trader_h,
                &meta,
                mint,
                user_token,
                vault,
                payout,
            )
        }
    }

    /// Ix 11: MigrateTraderV1ToV2
    /// Upgrades a live `TraderAccountV1` (`124 B`) into `TraderAccount` (`136 B`) in place
    /// via Verus-verified `Handle::migrate::<TraderAccount>`, zero-filling `ins_shares` at
    /// exact byte offset `80..88` and trailing spare bytes (Bug C-1 closure).
    /// Accounts: [trader(w), owner(s,w), system_program]
    #[inline(never)]
    fn ix_migrate_trader_v1_to_v2(
        program_id: &Address,
        accounts: &mut [AccountView],
    ) -> ProgramResult {
        let [trader, owner, system_program] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(owner)?;
        require_writable(owner)?;
        require_program(system_program, &pinocchio_system::ID)?;
        require_distinct(&[trader.address(), owner.address()])?;

        let trader_addr = *trader.address();
        let v1_h = pinocchio::open::<TraderAccountV1>(trader, program_id, |v1| {
            require_authority(v1.owner().as_bytes(), owner.address())?;
            let did_le = v1.domain_id().0.to_le_bytes();
            require_pda(
                &trader_addr,
                program_id,
                &[
                    TRADER_SEED,
                    v1.clearinghouse().as_bytes().as_slice(),
                    owner.address().as_ref(),
                    &did_le,
                ],
                v1.bump(),
            )
        })?;
        let _v2_h = v1_h.migrate::<TraderAccount>(
            Payer::Signer {
                payer: owner,
                system_program,
            },
            map_v1_to_v2_prefix,
        )?;
        Ok(())
    }

    /// Ix 12: CloseTrader
    /// Accounts: [trader(w), owner(s,w)]
    #[inline(never)]
    fn ix_close_trader(program_id: &Address, accounts: &mut [AccountView]) -> ProgramResult {
        let [trader, owner] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(owner)?;
        require_writable(owner)?;
        require_distinct(&[trader.address(), owner.address()])?;

        let trader_h = pinocchio::open::<TraderAccount>(trader, program_id, |t| {
            require_authority(t.owner().as_bytes(), owner.address())?;
            if t.legs()?.len()? != 0
                || t.capital_e6() != 0
                || t.matured_pnl_e6() != 0
                || t.warming_pnl_e6() != 0
                || t.ins_shares() != 0
            {
                return Err(PercolatorError::NotEmpty.into());
            }
            Ok(())
        })?;
        trader_h.close(owner)
    }

    /// Ix 13: SetPaused { paused }
    /// Accounts: [clearinghouse(w), authority(s)]
    #[inline(never)]
    fn ix_set_paused(
        program_id: &Address,
        accounts: &mut [AccountView],
        paused: bool,
    ) -> ProgramResult {
        let [ch, authority] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(authority)?;
        require_distinct(&[ch.address(), authority.address()])?;

        let mut ch_h = pinocchio::open::<Clearinghouse>(ch, program_id, |c| {
            require_authority(c.authority().as_bytes(), authority.address())
        })?;
        ch_h.edit(|mut c| {
            c.set_paused(paused);
            Ok(())
        })
    }
}

#[cfg(not(verus_only))]
pub use runtime::{
    map_v1_to_v2_prefix, process_instruction, PercolatorError, CLEARINGHOUSE_SEED, TRADER_SEED,
    VAULT_SEED,
};
