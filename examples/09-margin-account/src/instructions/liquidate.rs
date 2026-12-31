use crate::*;

enum LiqPlan {
    Spot {
        debt: MarketId,
        coll: MarketId,
        next_bd: i64,
        next_bc: i64,
        next_ld: i64,
        next_lc: i64,
    },
    Perp {
        market: MarketId,
        next_b: PerpState,
        next_l: PerpState,
    },
}

#[inline(never)]
fn plan_spot_liquidation(
    borrower_spots: &MapRef<'_, MarketId, SpotPos>,
    liquidator_spots: &MapRef<'_, MarketId, SpotPos>,
    markets: &MapRef<'_, MarketId, MarketConfig>,
    debt_mid: MarketId,
    coll_mid: MarketId,
    max_repay: u64,
    borrower_has_positive_collateral: bool,
) -> Result<(i64, i64, i64, i64, bool), ProgramError> {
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
        return Ok((next_bd, 0, next_ld, 0, false));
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
    let borrower_grow = b_debt_opt.is_none() && next_bd != 0 && next_bc != 0;
    Ok((next_bd, next_bc, next_ld, next_lc, borrower_grow))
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
    let action = match cur.take::<u8>()? {
        0 => LiqAction::Spot {
            debt: MarketId(cur.take::<u16>()?),
            coll: MarketId(cur.take::<u16>()?),
            max_repay: cur.take::<u64>()?,
        },
        1 => LiqAction::Perp {
            market: MarketId(cur.take::<u16>()?),
            max_base: cur.take::<u64>()?,
        },
        _ => return Err(ProgramError::InvalidInstructionData),
    };
    cur.finish()?;

    let liq_owner_addr = *require_signer(liquidator_owner)?;
    let registry_addr = *registry.address();
    let borrower_addr = *borrower_margin.address();
    let liq_addr = *liquidator_margin.address();
    require_distinct(&[registry.address(), &borrower_addr, &liq_addr])?;

    // Validate borrower health, market flags, spot/perp math, and exact grow flags BEFORE grow!
    let (liq_cap, borrower_grow, liq_grow, plan) =
        pinocchio::read::<MarketRegistry, _>(registry, program_id, |reg| {
            verify_registry_pda(&reg, &registry_addr, None, program_id)?;
            let markets = reg.markets()?;
            pinocchio::read::<MarginAccountV2, _>(borrower_margin, program_id, |b| {
                verify_margin_v2_pda(&b, &borrower_addr, Some(&registry_addr), None, program_id)?;
                let (b_spots, b_perps) = (b.spots()?, b.perps()?);
                let b_health = eval_margin_health(&b_spots, &b_perps, &markets, None, None)?;
                if b_health.maint_health_e6 >= 0 {
                    return Err(MarginError::NotLiquidatable.into());
                }

                pinocchio::read::<MarginAccountV2, _>(liquidator_margin, program_id, |l| {
                    verify_margin_v2_pda(
                        &l,
                        &liq_addr,
                        Some(&registry_addr),
                        Some(&liq_owner_addr),
                        program_id,
                    )?;
                    let mode = l.margin_mode()?;
                    let (b_grow, l_grow, plan) = match action {
                        LiqAction::Spot {
                            debt,
                            coll,
                            max_repay,
                        } => {
                            let d_cfg = markets.get(&debt)?.ok_or(MarginError::MarketNotFound)?;
                            let c_cfg = markets.get(&coll)?.ok_or(MarginError::MarketNotFound)?;
                            if d_cfg.is_paused() || c_cfg.is_paused() {
                                return Err(MarginError::MarketPaused.into());
                            }
                            if !d_cfg.spot_enabled() || !c_cfg.spot_enabled() {
                                return Err(MarginError::SpotDisabled.into());
                            }
                            check_mode_allows_market(mode, debt)?;
                            check_mode_allows_market(mode, coll)?;
                            let l_spots = l.spots()?;
                            let (nbd, nbc, nld, nlc, b_grow) = plan_spot_liquidation(
                                &b_spots,
                                &l_spots,
                                &markets,
                                debt,
                                coll,
                                max_repay,
                                b_health.has_positive_collateral,
                            )?;
                            let l_grow = (nld != 0 && l_spots.get(&debt)?.is_none())
                                || (coll != debt && nlc != 0 && l_spots.get(&coll)?.is_none());
                            (
                                b_grow,
                                l_grow,
                                LiqPlan::Spot {
                                    debt,
                                    coll,
                                    next_bd: nbd,
                                    next_bc: nbc,
                                    next_ld: nld,
                                    next_lc: nlc,
                                },
                            )
                        }
                        LiqAction::Perp { market, max_base } => {
                            if max_base == 0 {
                                return Err(MarginError::ZeroAmount.into());
                            }
                            let cfg = markets.get(&market)?.ok_or(MarginError::MarketNotFound)?;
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
                            let bonus_cap = other_maint.saturating_add(if b_excl_h.equity_e6 < 0 {
                                b_excl_h.equity_e6
                            } else {
                                0
                            });
                            let l_perps = l.perps()?;
                            let l_opt = l_perps.get(&market)?;
                            let l_raw = l_opt.map(to_perp_state).unwrap_or(PerpState {
                                base_size: 0,
                                quote_entry_e6: 0,
                                last_cum_funding_e6: cfg.cum_funding_e6,
                            });
                            let b_f = logic::settle_perp_funding(b_raw, cfg.cum_funding_e6)
                                .map_err(map_logic_err)?;
                            let l_f = logic::settle_perp_funding(l_raw, cfg.cum_funding_e6)
                                .map_err(map_logic_err)?;
                            let (next_b, next_l, _taken) = logic::apply_liquidate_perp_pair(
                                b_f,
                                l_f,
                                max_base,
                                to_market_params(cfg),
                                bonus_cap,
                            )
                            .map_err(map_logic_err)?;
                            let l_grow = l_opt.is_none()
                                && !(next_l.base_size == 0 && next_l.quote_entry_e6 == 0);
                            (
                                false,
                                l_grow,
                                LiqPlan::Perp {
                                    market,
                                    next_b,
                                    next_l,
                                },
                            )
                        }
                    };
                    Ok((l.max_margin_ratio_bps(), b_grow, l_grow, plan))
                })
            })
        })?;

    require_writable(borrower_margin)?;
    require_writable(liquidator_margin)?;
    let signer_payer = Payer::Signer {
        payer,
        system_program,
    };

    {
        let mut borrower_h =
            pinocchio::open::<MarginAccountV2>(borrower_margin, program_id, |b| {
                verify_margin_v2_pda(&b, &borrower_addr, Some(&registry_addr), None, program_id)
            })?;
        let apply_borrower = |mut borrower: MarginAccountV2Mut<'_>| -> ProgramResult {
            match plan {
                LiqPlan::Spot {
                    debt,
                    coll,
                    next_bd,
                    next_bc,
                    ..
                } => {
                    if debt != coll {
                        // Remove/update coll before debt to reuse freed 10 B slot.
                        set_spot_balance(&mut borrower, coll, next_bc)?;
                    }
                    set_spot_balance(&mut borrower, debt, next_bd)?;
                }
                LiqPlan::Perp { market, next_b, .. } => {
                    set_perp_state(&mut borrower, market, next_b)?;
                }
            }
            let next_count = borrower.liquidation_count().saturating_add(1);
            borrower.set_liquidation_count(next_count);
            Ok(())
        };
        if borrower_grow {
            borrower_h.edit_grow(signer_payer, apply_borrower)?;
        } else {
            borrower_h.edit(apply_borrower)?;
        }
        let _ = borrower_h.trim(None)?;
    }

    let mut liq_h = pinocchio::open::<MarginAccountV2>(liquidator_margin, program_id, |l| {
        verify_margin_v2_pda(
            &l,
            &liq_addr,
            Some(&registry_addr),
            Some(&liq_owner_addr),
            program_id,
        )
    })?;
    let apply_liq = |mut liquidator: MarginAccountV2Mut<'_>| -> ProgramResult {
        match plan {
            LiqPlan::Spot {
                debt,
                coll,
                next_ld,
                next_lc,
                ..
            } => {
                if debt != coll {
                    set_spot_balance(&mut liquidator, coll, next_lc)?;
                }
                set_spot_balance(&mut liquidator, debt, next_ld)
            }
            LiqPlan::Perp { market, next_l, .. } => set_perp_state(&mut liquidator, market, next_l),
        }
    };
    if liq_grow {
        liq_h.edit_grow(signer_payer, apply_liq)?;
    } else {
        liq_h.edit(apply_liq)?;
    }
    let _ = liq_h.trim(None)?;

    pinocchio::read::<MarketRegistry, _>(registry, program_id, |reg| {
        let markets = reg.markets()?;
        liq_h.read(|l| {
            let (spots, perps) = (l.spots()?, l.perps()?);
            let l_health = eval_margin_health(&spots, &perps, &markets, None, None)?;
            check_healthy_with_cap(l_health, liq_cap)
        })
    })
}
