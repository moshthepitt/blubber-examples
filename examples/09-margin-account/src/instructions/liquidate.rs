use crate::*;

#[inline(never)]
fn plan_spot_liquidation(
    borrower_spots: &MapRef<'_, MarketId, SpotPos>,
    liquidator_spots: &MapRef<'_, MarketId, SpotPos>,
    markets: &MapRef<'_, MarketId, MarketConfig>,
    debt_mid: MarketId,
    coll_mid: MarketId,
    max_repay: u64,
    borrower_has_positive_collateral: bool,
) -> Result<(i64, i64, i64, i64, u32), ProgramError> {
    let b_debt_opt = borrower_spots.get(&debt_mid)?;
    let b_debt = b_debt_opt.map_or(0, |s| s.balance);
    let l_debt = liquidator_spots.get(&debt_mid)?.map_or(0, |s| s.balance);

    if debt_mid == coll_mid {
        let (next_bd, next_ld, _repay) = logic::apply_bankrupt_spot_pair(
            b_debt,
            l_debt,
            max_repay,
            borrower_has_positive_collateral,
        )
        .map_err(map_logic_err)?;
        return Ok((next_bd, 0, next_ld, 0, 0));
    }

    let debt_cfg = markets.get(&debt_mid)?.ok_or(MarginError::MarketNotFound)?;
    let coll_cfg = markets.get(&coll_mid)?.ok_or(MarginError::MarketNotFound)?;
    let b_coll = borrower_spots.get(&coll_mid)?.map_or(0, |s| s.balance);
    let l_coll = liquidator_spots.get(&coll_mid)?.map_or(0, |s| s.balance);

    let (next_bd, next_bc, next_ld, next_lc, _repay, _seize) = logic::apply_liquidate_spot_pair(
        b_debt,
        b_coll,
        l_debt,
        l_coll,
        to_market_params(debt_cfg),
        to_market_params(coll_cfg),
        max_repay,
        debt_mid == QUOTE_MARKET_ID,
    )
    .map_err(map_logic_err)?;

    // Deleting coll_mid before inserting debt_mid reuses its 10 B slot when next_bc == 0;
    // only pre-grow borrower when debt_mid is newly inserted AND coll_mid stays non-zero.
    let borrower_need = if b_debt_opt.is_none() && next_bd != 0 && next_bc != 0 {
        SPOT_ENTRY_BYTES
    } else {
        0
    };
    Ok((next_bd, next_bc, next_ld, next_lc, borrower_need))
}

#[inline(never)]
fn liquidate_perp(
    borrower: &mut MarginAccountV2Mut<'_>,
    liquidator: &mut MarginAccountV2Mut<'_>,
    markets: &MapRef<'_, MarketId, MarketConfig>,
    perp_mid: MarketId,
    max_base_qty: u64,
    bonus_cap_e6: i128,
) -> ProgramResult {
    let cfg = markets.get(&perp_mid)?.ok_or(MarginError::MarketNotFound)?;
    let b_raw = borrower
        .read_perps()?
        .get(&perp_mid)?
        .map(to_perp_state)
        .ok_or(MarginError::InvalidLiquidation)?;
    let l_raw = liquidator
        .read_perps()?
        .get(&perp_mid)?
        .map(to_perp_state)
        .unwrap_or(PerpState {
            base_size: 0,
            quote_entry_e6: 0,
            last_cum_funding_e6: cfg.cum_funding_e6,
        });

    let b_f = logic::settle_perp_funding(b_raw, cfg.cum_funding_e6).map_err(map_logic_err)?;
    let l_f = logic::settle_perp_funding(l_raw, cfg.cum_funding_e6).map_err(map_logic_err)?;
    let (next_b, next_l, _taken) = logic::apply_liquidate_perp_pair(
        b_f,
        l_f,
        max_base_qty,
        to_market_params(cfg),
        bonus_cap_e6,
    )
    .map_err(map_logic_err)?;

    set_perp_state(borrower, perp_mid, next_b)?;
    set_perp_state(liquidator, perp_mid, next_l)
}

#[inline(never)]
pub(crate) fn ix_liquidate(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [registry, borrower_margin, liquidator_margin, liquidator_owner, payer, system_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let action = match cur.take_u8()? {
        0 => LiqAction::Spot {
            debt: MarketId(cur.take_u16()?),
            coll: MarketId(cur.take_u16()?),
            max_repay: cur.take_u64()?,
        },
        1 => LiqAction::Perp {
            market: MarketId(cur.take_u16()?),
            max_base: cur.take_u64()?,
        },
        _ => return Err(ProgramError::InvalidInstructionData),
    };
    cur.finish()?;

    let liq_owner_addr = *require_signer(liquidator_owner)?;
    let registry_addr = *registry.address();
    let borrower_addr = *borrower_margin.address();
    let liq_addr = *liquidator_margin.address();
    require_distinct(borrower_margin, liquidator_margin)?;
    require_distinct(registry, borrower_margin)?;
    require_distinct(registry, liquidator_margin)?;

    // Validate borrower health, market flags, spot/perp math, and exact grow sizes BEFORE grow!
    let (liq_cap, borrower_need, liq_need, spot_plan, bonus_cap_e6) =
        pinocchio::account_readonly::<MarketRegistry>(registry, program_id).read(|reg| {
            verify_registry_pda(&reg, &registry_addr, None, program_id)?;
            let markets = reg.markets()?;
            pinocchio::account_readonly::<MarginAccountV2>(borrower_margin, program_id).read(|b| {
                verify_margin_v2_pda(&b, &borrower_addr, Some(&registry_addr), None, program_id)?;
                let (b_spots, b_perps) = (b.spots()?, b.perps()?);
                let b_health = eval_margin_health(&b_spots, &b_perps, &markets, None, None)?;
                if b_health.maint_health_e6 >= 0 {
                    return Err(MarginError::NotLiquidatable.into());
                }

                pinocchio::account_readonly::<MarginAccountV2>(liquidator_margin, program_id).read(
                    |l| {
                        verify_margin_v2_pda(
                            &l,
                            &liq_addr,
                            Some(&registry_addr),
                            Some(&liq_owner_addr),
                            program_id,
                        )?;
                        let mode = l.margin_mode()?;
                        let (b_need, l_need, s_plan, bonus_cap) = match action {
                            LiqAction::Spot {
                                debt,
                                coll,
                                max_repay,
                            } => {
                                let d_cfg =
                                    markets.get(&debt)?.ok_or(MarginError::MarketNotFound)?;
                                let c_cfg =
                                    markets.get(&coll)?.ok_or(MarginError::MarketNotFound)?;
                                if d_cfg.is_paused() || c_cfg.is_paused() {
                                    return Err(MarginError::MarketPaused.into());
                                }
                                if !d_cfg.spot_enabled() || !c_cfg.spot_enabled() {
                                    return Err(MarginError::SpotDisabled.into());
                                }
                                check_mode_allows_market(mode, debt)?;
                                check_mode_allows_market(mode, coll)?;
                                let l_spots = l.spots()?;
                                let (nbd, nbc, nld, nlc, b_need) = plan_spot_liquidation(
                                    &b_spots,
                                    &l_spots,
                                    &markets,
                                    debt,
                                    coll,
                                    max_repay,
                                    b_health.has_positive_collateral,
                                )?;
                                let mut l_need = if nld != 0 && l_spots.get(&debt)?.is_none() {
                                    SPOT_ENTRY_BYTES
                                } else {
                                    0
                                };
                                if coll != debt && nlc != 0 && l_spots.get(&coll)?.is_none() {
                                    l_need += SPOT_ENTRY_BYTES;
                                }
                                (b_need, l_need, Some((nbd, nbc, nld, nlc)), 0i128)
                            }
                            LiqAction::Perp { market, max_base } => {
                                if max_base == 0 {
                                    return Err(MarginError::ZeroAmount.into());
                                }
                                let cfg =
                                    markets.get(&market)?.ok_or(MarginError::MarketNotFound)?;
                                if cfg.is_paused() {
                                    return Err(MarginError::MarketPaused.into());
                                }
                                if !cfg.perp_enabled() {
                                    return Err(MarginError::PerpDisabled.into());
                                }
                                check_mode_allows_market(mode, market)?;
                                let b_raw = b_perps
                                    .get(&market)?
                                    .map(to_perp_state)
                                    .ok_or(MarginError::InvalidLiquidation)?;
                                let other_maint =
                                    eval_other_maint_e6(&b_spots, &b_perps, &markets, market)?;
                                let b_excl_h = logic::perp_health_contribution(
                                    b_raw,
                                    to_market_params(cfg),
                                    cfg.cum_funding_e6,
                                );
                                let bonus_cap =
                                    other_maint.saturating_add(if b_excl_h.equity_e6 < 0 {
                                        b_excl_h.equity_e6
                                    } else {
                                        0
                                    });
                                let l_need = if l.perps()?.get(&market)?.is_none() {
                                    PERP_ENTRY_BYTES
                                } else {
                                    0
                                };
                                (0, l_need, None, bonus_cap)
                            }
                        };
                        Ok((l.max_margin_ratio_bps(), b_need, l_need, s_plan, bonus_cap))
                    },
                )
            })
        })?;

    let signer_payer = Payer::Signer {
        payer,
        system_program,
    };
    grow_v2_if_needed(borrower_margin, program_id, borrower_need, signer_payer)?;
    grow_v2_if_needed(liquidator_margin, program_id, liq_need, signer_payer)?;

    pinocchio::edit_pair::<MarginAccountV2, MarginAccountV2, _>(
        borrower_margin,
        liquidator_margin,
        program_id,
        |mut borrower, mut liquidator| {
            pinocchio::account_readonly::<MarketRegistry>(registry, program_id).read(|reg| {
                let markets = reg.markets()?;
                match (action, spot_plan) {
                    (LiqAction::Spot { debt, coll, .. }, Some((nbd, nbc, nld, nlc))) => {
                        if debt != coll {
                            // Remove/update coll_mid before debt_mid to reuse freed 10 B slot.
                            set_spot_balance(&mut borrower, coll, nbc)?;
                            set_spot_balance(&mut liquidator, coll, nlc)?;
                        }
                        set_spot_balance(&mut borrower, debt, nbd)?;
                        set_spot_balance(&mut liquidator, debt, nld)?;
                    }
                    (LiqAction::Perp { market, max_base }, None) => liquidate_perp(
                        &mut borrower,
                        &mut liquidator,
                        &markets,
                        market,
                        max_base,
                        bonus_cap_e6,
                    )?,
                    _ => return Err(ProgramError::InvalidInstructionData),
                }
                let next_count = borrower.liquidation_count().saturating_add(1);
                borrower.set_liquidation_count(next_count);
                let l_health = eval_margin_health_mut(&mut liquidator, &markets)?;
                check_healthy_with_cap(l_health, liq_cap)
            })
        },
    )?;
    trim_v2_keep(borrower_margin, program_id)?;
    trim_v2_keep(liquidator_margin, program_id)
}
