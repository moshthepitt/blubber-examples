use crate::*;

// ---------------------------------------------------------------------------
// 3: Trade | 4: ReleaseCollateral
// ---------------------------------------------------------------------------

struct TradeSettlement {
    created_slot: u64,
    close_ts: i64,
    outcome_count: u8,
    shares_delta: u64,
    collateral_amount: u64,
}

#[inline(never)]
fn apply_market_trade(
    m: &mut MarketMut<'_>,
    side: TradeSide,
    outcome: u8,
    amount: u64,
    limit: u64,
) -> Result<TradeSettlement, ProgramError> {
    if amount == 0 {
        return Err(MarketError::ZeroAmount.into());
    }
    if amount > MAX_RESERVE {
        return Err(match side {
            TradeSide::BuyYes => MarketError::ReserveOverflow.into(),
            TradeSide::SellYes | TradeSide::BuyNo => MarketError::ReserveBelowMin.into(),
        });
    }
    let (outcome_count, fee_bps, total_sets, accrued_fees) = (
        m.outcome_count(),
        m.fee_bps(),
        m.total_sets(),
        m.accrued_fees(),
    );

    let (r_i_new, delta_other, is_add_other, next_sets, next_fees, shares_delta, collateral_amount) =
        match side {
            TradeSide::BuyYes => {
                let fee = logic::calc_fee_up(amount, fee_bps);
                let net_in = amount - fee;
                if net_in == 0 {
                    return Err(MarketError::ZeroAmount.into());
                }
                let next_sets = total_sets
                    .checked_add(net_in)
                    .ok_or(MarketError::ReserveOverflow)?;
                if next_sets > MAX_TOTAL_SETS {
                    return Err(MarketError::ReserveOverflow.into());
                }
                let (r_i, ending) = stream_fpmm_quote(m, outcome, net_in, true)?;
                let (r_i_new, shares_out) = logic::plan_buy_yes_finish(r_i, net_in, ending, limit)?;
                let next_fees = accrued_fees.checked_add(fee).ok_or_else(overflow)?;
                (
                    r_i_new, net_in, true, next_sets, next_fees, shares_out, amount,
                )
            }
            TradeSide::SellYes => {
                let (r_i, ending) = stream_fpmm_quote(m, outcome, amount, false)?;
                let (r_i_new, shares_in, fee, net_payout) =
                    logic::plan_sell_yes_finish(r_i, amount, ending, fee_bps, limit)?;
                let next_sets = total_sets.checked_sub(amount).ok_or_else(overflow)?;
                let next_fees = accrued_fees.checked_add(fee).ok_or_else(overflow)?;
                (
                    r_i_new, amount, false, next_sets, next_fees, shares_in, net_payout,
                )
            }
            TradeSide::BuyNo => {
                let (r_i, ending) = stream_fpmm_quote(m, outcome, amount, false)?;
                let (r_i_new, net_col, fee, gross_col, no_shares) =
                    logic::plan_buy_no_finish(r_i, amount, ending, fee_bps, limit)?;
                let next_sets = total_sets
                    .checked_add(net_col)
                    .ok_or(MarketError::ReserveOverflow)?;
                if next_sets > MAX_TOTAL_SETS {
                    return Err(MarketError::ReserveOverflow.into());
                }
                let next_fees = accrued_fees.checked_add(fee).ok_or_else(overflow)?;
                (
                    r_i_new, amount, false, next_sets, next_fees, no_shares, gross_col,
                )
            }
        };

    let mut res = m.reserves();
    for idx in 0..u32::from(outcome_count) {
        if idx == u32::from(outcome) {
            res.set(idx, r_i_new)?;
        } else {
            let cur = res.get(idx)?.ok_or(MarketError::InvalidOutcome)?;
            res.set(
                idx,
                if is_add_other {
                    cur + delta_other
                } else {
                    cur - delta_other
                },
            )?;
        }
    }
    m.set_total_sets(next_sets);
    m.set_accrued_fees(next_fees);
    Ok(TradeSettlement {
        created_slot: m.created_slot(),
        close_ts: m.close_ts(),
        outcome_count,
        shares_delta,
        collateral_amount,
    })
}

#[inline(never)]
fn apply_portfolio_trade(
    portfolio: &mut UserPortfolioMut<'_>,
    market_addr: &Address,
    side: TradeSide,
    outcome: u8,
    s: &TradeSettlement,
) -> ProgramResult {
    let delta_i64 = i64::try_from(s.shares_delta).map_err(|_| overflow())?;
    let existing_matches = {
        let markets = portfolio.markets();
        match markets.get(market_addr)? {
            Some(pos) => pos.created_slot() == s.created_slot && pos.close_ts() == s.close_ts,
            None => false,
        }
    };
    if !existing_matches {
        let (base_shares, d) = match side {
            TradeSide::BuyYes => (0, delta_i64),
            TradeSide::BuyNo => (
                s.shares_delta,
                delta_i64.checked_neg().ok_or_else(overflow)?,
            ),
            TradeSide::SellYes => return Err(MarketError::InsufficientShares.into()),
        };
        let _ = portfolio.markets().upsert(
            market_addr,
            MarketPositionInit {
                created_slot: s.created_slot,
                close_ts: s.close_ts,
                base_shares,
                deltas: &[(outcome, d)],
            },
        )?;
        return Ok(());
    }

    let is_empty = {
        let mut pos = portfolio.markets().at_mut(market_addr)?;
        let cur_d = pos.rb().deltas()?.get(&outcome)?.unwrap_or(0);
        match side {
            TradeSide::BuyYes => {
                set_or_remove_delta(
                    &mut pos,
                    outcome,
                    cur_d.checked_add(delta_i64).ok_or_else(overflow)?,
                )?;
            }
            TradeSide::SellYes => {
                let bal = logic::checked_outcome_balance(pos.rb().base_shares(), cur_d)?;
                if bal < s.shares_delta {
                    return Err(MarketError::InsufficientShares.into());
                }
                set_or_remove_delta(
                    &mut pos,
                    outcome,
                    cur_d.checked_sub(delta_i64).ok_or_else(overflow)?,
                )?;
            }
            TradeSide::BuyNo => {
                let next_base = pos
                    .rb()
                    .base_shares()
                    .checked_add(s.shares_delta)
                    .ok_or_else(overflow)?;
                let next_d = cur_d.checked_sub(delta_i64).ok_or_else(overflow)?;
                pos.set_base_shares(next_base);
                set_or_remove_delta(&mut pos, outcome, next_d)?;
            }
        }
        normalize_position(&mut pos, s.outcome_count)?;
        pos.rb().base_shares() == 0 && pos.rb().deltas()?.len()? == 0
    };
    if is_empty {
        let _ = portfolio.markets().remove(market_addr)?;
    }
    Ok(())
}

#[inline(never)]
pub(crate) fn ix_trade(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, portfolio, vault_ata, trader_ata, trader, system_program, token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let side = TradeSide::from_u8(cur.take::<u8>()?)?;
    let outcome = cur.take::<u8>()?;
    let amount = cur.take::<u64>()?;
    let limit = cur.take::<u64>()?;
    cur.finish()?;

    let trader_addr = *require_signer(trader)?;
    let (market_addr, portfolio_addr) = (*market.address(), *portfolio.address());
    require_distinct(&[market.address(), portfolio.address(), trader.address()])?;
    require_distinct(&[vault_ata.address(), trader_ata.address()])?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_program(token_program, &pinocchio_token::ID)?;
    let now = Clock::get()?.unix_timestamp;

    let mut meta = None;
    let mut market_h = pinocchio::open::<Market>(market, program_id, |m| {
        meta = Some(VaultMeta::verify(&m, &market_addr, program_id)?);
        if m.total_sets() == 0 {
            return Err(MarketError::MarketNotSeeded.into());
        }
        if !matches!(m.resolution()?, ResolutionStateRef::Open) {
            return Err(MarketError::MarketNotOpen.into());
        }
        if now >= m.close_ts() {
            return Err(MarketError::MarketClosed.into());
        }
        if outcome >= m.outcome_count() {
            return Err(MarketError::InvalidOutcome.into());
        }
        Ok(())
    })?;
    let meta = meta.ok_or_else(overflow)?;

    let mut portfolio_h = pinocchio::open::<UserPortfolio>(portfolio, program_id, |p| {
        verify_portfolio_pda(&p, &portfolio_addr, &trader_addr, program_id)
    })?;

    let s = market_h.edit(|mut m| apply_market_trade(&mut m, side, outcome, amount, limit))?;

    let portfolio_shrank = pinocchio::cpi_locked(&mut market_h, |_| {
        portfolio_h.edit_grow(
            Payer::Signer {
                payer: trader,
                system_program,
            },
            |mut p| {
                let before = p.used_len();
                apply_portfolio_trade(&mut p, &market_addr, side, outcome, &s)?;
                Ok(p.used_len() < before)
            },
        )
    })?;

    pinocchio::cpi_locked(
        (&mut market_h, &mut portfolio_h),
        |[market_view, _]| match side {
            TradeSide::BuyYes | TradeSide::BuyNo => transfer_into_vault(
                trader_ata,
                vault_ata,
                trader,
                &meta.mint,
                &market_addr,
                s.collateral_amount,
            ),
            TradeSide::SellYes => transfer_out_of_vault(
                vault_ata,
                trader_ata,
                &trader_addr,
                market_view,
                &meta,
                s.collateral_amount,
            ),
        },
    )?;

    if portfolio_shrank {
        let _ = portfolio_h.trim(Some(trader))?;
    }
    Ok(())
}

#[inline(never)]
pub(crate) fn ix_release_collateral(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, portfolio, vault_ata, owner_ata, owner, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let requested = cur.take::<u64>()?;
    cur.finish()?;

    let owner_addr = *require_signer(owner)?;
    let (market_addr, portfolio_addr) = (*market.address(), *portfolio.address());
    require_distinct(&[market.address(), portfolio.address(), owner.address()])?;
    require_distinct(&[vault_ata.address(), owner_ata.address()])?;
    require_program(token_program, &pinocchio_token::ID)?;

    let mut meta = None;
    let mut m_slot = 0u64;
    let mut m_close_ts = 0i64;
    let mut market_h = pinocchio::open::<Market>(market, program_id, |m| {
        meta = Some(VaultMeta::verify(&m, &market_addr, program_id)?);
        if m.total_sets() == 0 {
            return Err(MarketError::MarketNotSeeded.into());
        }
        match m.resolution()? {
            ResolutionStateRef::Open
            | ResolutionStateRef::Proposed { .. }
            | ResolutionStateRef::Disputed { .. } => {
                m_slot = m.created_slot();
                m_close_ts = m.close_ts();
                Ok(())
            }
            ResolutionStateRef::Resolved { .. } | ResolutionStateRef::Invalid => {
                Err(MarketError::InvalidResolutionState.into())
            }
        }
    })?;
    let meta = meta.ok_or_else(overflow)?;

    let mut portfolio_h = pinocchio::open::<UserPortfolio>(portfolio, program_id, |p| {
        verify_portfolio_pda(&p, &portfolio_addr, &owner_addr, program_id)
    })?;

    let (released, portfolio_shrank) = portfolio_h.edit(|mut p| {
        let before = p.used_len();
        let (released, is_empty) = {
            let mut pos = p.markets().at_mut(&market_addr).map_err(|e| match e {
                blubber::Error::Fault {
                    kind: ErrorKind::MissingKey,
                    ..
                } => ProgramError::from(MarketError::PositionNotFound),
                _ => e.into(),
            })?;
            if pos.rb().created_slot() != m_slot || pos.rb().close_ts() != m_close_ts {
                return Err(MarketError::PositionNotFound.into());
            }
            let mut min_delta: i64 = 0;
            {
                let dm = pos.rb().deltas()?;
                for item in dm.as_ref()?.iter()? {
                    let (_, d) = item?;
                    if d < min_delta {
                        min_delta = d;
                    }
                }
            }
            let (new_base, released) =
                logic::plan_release_collateral(pos.rb().base_shares(), min_delta, requested)?;
            pos.set_base_shares(new_base);
            (released, new_base == 0 && pos.rb().deltas()?.len()? == 0)
        };
        if is_empty {
            let _ = p.markets().remove(&market_addr)?;
        }
        Ok((released, p.used_len() < before))
    })?;

    market_h.edit(|mut m| {
        let next = m.total_sets().checked_sub(released).ok_or_else(overflow)?;
        m.set_total_sets(next);
        Ok(())
    })?;

    pinocchio::cpi_locked((&mut market_h, &mut portfolio_h), |[market_view, _]| {
        transfer_out_of_vault(
            vault_ata,
            owner_ata,
            &owner_addr,
            market_view,
            &meta,
            released,
        )
    })?;

    if portfolio_shrank {
        let _ = portfolio_h.trim(Some(owner))?;
    }
    Ok(())
}
