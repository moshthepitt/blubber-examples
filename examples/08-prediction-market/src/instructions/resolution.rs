use crate::*;

// ---------------------------------------------------------------------------
// 5: ProposeOutcome | 6: UpdateEvidence | 7: DisputeOutcome | 8: ResolveMarket
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_propose_outcome(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, vault_ata, proposer_ata, proposer, system_program, token_program] = accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let outcome = take_opt_u8(&mut cur)?;
    let evidence_uri = take_bounded_str(&mut cur, MAX_TEXT_BYTES)?;
    cur.finish()?;

    let proposer_addr = *require_signer(proposer)?;
    let market_addr = *market.address();
    require_distinct(&[market.address(), proposer.address()])?;
    require_distinct(&[vault_ata.address(), proposer_ata.address()])?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_program(token_program, &pinocchio_token::ID)?;
    let now = Clock::get()?.unix_timestamp;
    let (has_out, out_val) = unpack_opt_u8(outcome);

    let mut market_h = pinocchio::open::<Market>(market, program_id, |m| {
        verify_market_pda(&m, &market_addr, program_id)?;
        logic::check_can_propose(
            m.total_sets(),
            matches!(m.resolution()?, ResolutionStateRef::Open),
            now,
            m.close_ts(),
            has_out,
            out_val,
            m.outcome_count(),
        )?;
        Ok(())
    })?;

    let (bond, mint) = market_h.edit_grow(
        Payer::Signer {
            payer: proposer,
            system_program,
        },
        |mut m| {
            m.resolution().set(ResolutionStateInit::Proposed {
                outcome,
                proposer: proposer_addr,
                proposed_ts: now,
                evidence_uri,
            })?;
            Ok((m.bond_amount(), m.collateral_mint()))
        },
    )?;

    pinocchio::cpi_locked(&mut market_h, |_| {
        transfer_into_vault(proposer_ata, vault_ata, proposer, &mint, &market_addr, bond)
    })
}

#[inline(never)]
pub(crate) fn ix_update_evidence(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, proposer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let evidence_uri = take_bounded_str(&mut cur, MAX_TEXT_BYTES)?;
    cur.finish()?;

    let proposer_addr = *require_signer(proposer)?;
    let market_addr = *market.address();
    require_distinct(&[market.address(), proposer.address()])?;
    require_program(system_program, &pinocchio_system::ID)?;
    let now = Clock::get()?.unix_timestamp;

    let mut market_h = pinocchio::open::<Market>(market, program_id, |m| {
        verify_market_pda(&m, &market_addr, program_id)?;
        match m.resolution()? {
            ResolutionStateRef::Proposed {
                proposer,
                proposed_ts,
                ..
            } => {
                require_authority(proposer, &proposer_addr)?;
                logic::check_can_update_evidence(now, proposed_ts, m.liveness_secs())?;
                Ok(())
            }
            _ => Err(MarketError::InvalidResolutionState.into()),
        }
    })?;

    let shrank = market_h.edit_grow(
        Payer::Signer {
            payer: proposer,
            system_program,
        },
        |mut m| {
            let before = m.used_len();
            let mut prop = m
                .resolution()
                .as_proposed_mut()?
                .ok_or(MarketError::InvalidResolutionState)?;
            prop.rb().evidence_uri()?.set(evidence_uri)?;
            Ok(m.used_len() < before)
        },
    )?;

    if shrank {
        let _ = market_h.trim(Some(proposer))?;
    }
    Ok(())
}

#[inline(never)]
pub(crate) fn ix_dispute_outcome(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, vault_ata, disputer_ata, disputer, system_program, token_program] = accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let dispute_reason = take_bounded_str(&mut cur, MAX_TEXT_BYTES)?;
    cur.finish()?;

    let disputer_addr = *require_signer(disputer)?;
    let market_addr = *market.address();
    require_distinct(&[market.address(), disputer.address()])?;
    require_distinct(&[vault_ata.address(), disputer_ata.address()])?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_program(token_program, &pinocchio_token::ID)?;
    let now = Clock::get()?.unix_timestamp;

    let mut market_h = pinocchio::open::<Market>(market, program_id, |m| {
        verify_market_pda(&m, &market_addr, program_id)?;
        match m.resolution()? {
            ResolutionStateRef::Proposed {
                proposer,
                proposed_ts,
                ..
            } => {
                logic::check_can_dispute(
                    true,
                    address_eq(&proposer, &disputer_addr),
                    now,
                    proposed_ts,
                    m.liveness_secs(),
                )?;
                Ok(())
            }
            _ => Err(MarketError::InvalidResolutionState.into()),
        }
    })?;

    let (bond, mint, shrank) = market_h.edit_grow(
        Payer::Signer {
            payer: disputer,
            system_program,
        },
        |mut m| {
            let before = m.used_len();
            let (proposed_outcome, proposer, proposed_ts) = match m.resolution().get()? {
                ResolutionStateRef::Proposed {
                    outcome,
                    proposer,
                    proposed_ts,
                    ..
                } => (outcome, proposer, proposed_ts),
                _ => return Err(MarketError::InvalidResolutionState.into()),
            };
            m.resolution().set(ResolutionStateInit::Disputed {
                proposed_outcome,
                proposer,
                disputer: disputer_addr,
                proposed_ts,
                dispute_reason,
            })?;
            Ok((m.bond_amount(), m.collateral_mint(), m.used_len() < before))
        },
    )?;

    pinocchio::cpi_locked(&mut market_h, |_| {
        transfer_into_vault(disputer_ata, vault_ata, disputer, &mint, &market_addr, bond)
    })?;

    // Never siphon proposer's rent to disputer if dispute_reason is shorter than evidence_uri.
    if shrank {
        let _ = market_h.trim(None)?;
    }
    Ok(())
}

#[inline(never)]
pub(crate) fn ix_resolve_market(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, vault_ata, bond_recipient_ata, bond_recipient, caller, token_program] = accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let arg_outcome = take_opt_u8(&mut cur)?;
    cur.finish()?;

    let caller_addr = *require_signer(caller)?;
    let market_addr = *market.address();
    require_distinct(&[market.address(), caller.address()])?;
    require_distinct(&[market.address(), bond_recipient.address()])?;
    require_distinct(&[vault_ata.address(), bond_recipient_ata.address()])?;
    require_program(token_program, &pinocchio_token::ID)?;
    if !bond_recipient.executable() && !bond_recipient.is_writable() {
        return Err(blubber::Error::from(ErrorKind::NotWritable).into());
    }
    let now = Clock::get()?.unix_timestamp;
    let (arg_has, arg_val) = unpack_opt_u8(arg_outcome);

    let mut meta = None;
    let mut bond_winner = Address::new_from_array([0; 32]);
    let mut bond_payout = 0u64;
    let mut market_h = pinocchio::open::<Market>(market, program_id, |m| {
        meta = Some(VaultMeta::verify(&m, &market_addr, program_id)?);
        let (n, bond, liveness, arbiter) = (
            m.outcome_count(),
            m.bond_amount(),
            m.liveness_secs(),
            m.arbiter(),
        );
        let (winner, payout) = match m.resolution()? {
            ResolutionStateRef::Proposed {
                outcome,
                proposer,
                proposed_ts,
                ..
            } => {
                let (ph, pv) = unpack_opt_u8(outcome);
                let payout = logic::plan_optimistic_finalize(
                    now,
                    proposed_ts,
                    liveness,
                    ph,
                    pv,
                    arg_has,
                    arg_val,
                    bond,
                )?;
                (proposer, payout)
            }
            ResolutionStateRef::Disputed {
                proposed_outcome,
                proposer,
                disputer,
                ..
            } => {
                let (ph, pv) = unpack_opt_u8(proposed_outcome);
                let (proposer_wins, total) = logic::plan_arbiter_resolve(
                    address_eq(&arbiter, &caller_addr),
                    ph,
                    pv,
                    arg_has,
                    arg_val,
                    n,
                    bond,
                )?;
                (if proposer_wins { proposer } else { disputer }, total)
            }
            _ => return Err(MarketError::InvalidResolutionState.into()),
        };
        require_authority(winner, bond_recipient.address())?;
        bond_winner = winner;
        bond_payout = payout;
        Ok(())
    })?;
    let meta = meta.ok_or_else(overflow)?;

    market_h.edit(|mut m| {
        let (n, total_sets) = (m.outcome_count(), m.total_sets());
        let (lp_claimable, outstanding) = match arg_outcome.into_inner() {
            Some(winner) => {
                let r_w = m
                    .reserves()
                    .get(u32::from(winner))?
                    .ok_or(MarketError::InvalidOutcome)?;
                m.resolution()
                    .set(ResolutionStateInit::Resolved { winner })?;
                logic::plan_resolved_snapshot(total_sets, r_w)?
            }
            None => {
                let mut sum_reserves: u64 = 0;
                {
                    let res = m.reserves();
                    for item in res.as_ref()?.iter()? {
                        sum_reserves = sum_reserves.checked_add(item?).ok_or_else(overflow)?;
                    }
                }
                m.resolution().set(ResolutionStateInit::Invalid)?;
                logic::plan_invalid_snapshot(total_sets, n, sum_reserves)?
            }
        };
        m.set_lp_claimable(lp_claimable);
        m.set_outstanding_claims(outstanding);
        Ok(())
    })?;

    pinocchio::cpi_locked(&mut market_h, |[market_view]| {
        transfer_out_of_vault(
            vault_ata,
            bond_recipient_ata,
            &bond_winner,
            market_view,
            &meta,
            bond_payout,
        )
    })?;

    let refund = if bond_recipient.executable() {
        None
    } else {
        Some(bond_recipient)
    };
    let _ = market_h.trim(refund)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 9: Redeem | 10: WithdrawLpAndFees | 11: CloseMarket | 12: ClosePortfolio
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_redeem(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, portfolio, vault_ata, owner_ata, owner, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let owner_addr = *require_signer(owner)?;
    let (market_addr, portfolio_addr) = (*market.address(), *portfolio.address());
    require_distinct(&[market.address(), portfolio.address(), owner.address()])?;
    require_distinct(&[vault_ata.address(), owner_ata.address()])?;
    require_program(token_program, &pinocchio_token::ID)?;

    // Closed/reclaimed Market PDA (even if dust SOL was griefed onto it): purge stale 0-value entry.
    if market.owned_by(&pinocchio_system::ID) && market.is_data_empty() {
        let mut portfolio_h = pinocchio::open::<UserPortfolio>(portfolio, program_id, |p| {
            verify_portfolio_pda(&p, &portfolio_addr, &owner_addr, program_id)
        })?;
        portfolio_h.edit(|mut p| {
            if !p.markets().remove(&market_addr)? {
                return Err(MarketError::PositionNotFound.into());
            }
            Ok(())
        })?;
        let _ = portfolio_h.trim(Some(owner))?;
        return Ok(());
    }

    // Open live Market incarnation metadata + settlement status.
    let mut meta = None;
    let mut m_slot = 0u64;
    let mut m_close_ts = 0i64;
    let mut settled = None;
    let mut outcome_count = 0u8;
    let mut market_h = pinocchio::open::<Market>(market, program_id, |m| {
        meta = Some(VaultMeta::verify(&m, &market_addr, program_id)?);
        settled = match m.resolution()? {
            ResolutionStateRef::Resolved { winner } => Some(Some(winner)),
            ResolutionStateRef::Invalid => Some(None),
            _ => None,
        };
        m_slot = m.created_slot();
        m_close_ts = m.close_ts();
        outcome_count = m.outcome_count();
        Ok(())
    })?;
    let meta = meta.ok_or_else(overflow)?;

    let mut portfolio_h = pinocchio::open::<UserPortfolio>(portfolio, program_id, |p| {
        verify_portfolio_pda(&p, &portfolio_addr, &owner_addr, program_id)
    })?;

    // Returns `None` if this entry belonged to a prior closed incarnation (purged with 0 payout).
    let claim_opt = portfolio_h.edit(|mut p| {
        let units_opt = {
            let markets = p.markets();
            let pos = markets
                .get(&market_addr)?
                .ok_or(MarketError::PositionNotFound)?;
            if pos.created_slot() != m_slot || pos.close_ts() != m_close_ts {
                None
            } else {
                let winner_opt = settled.ok_or(MarketError::InvalidResolutionState)?;
                let base = pos.base_shares();
                let units = match winner_opt {
                    Some(winner) => {
                        let d = pos.deltas()?.get(&winner)?.unwrap_or(0);
                        logic::checked_outcome_balance(base, d)?
                    }
                    None => {
                        let mut delta_sum: i128 = 0;
                        for item in pos.deltas()?.iter()? {
                            delta_sum += i128::from(item?.1);
                        }
                        logic::compute_invalid_user_shares(base, outcome_count, delta_sum)?
                    }
                };
                Some((winner_opt, units))
            }
        };
        let _ = p.markets().remove(&market_addr)?;
        Ok(units_opt)
    })?;

    if let Some((winner_opt, claim_units)) = claim_opt {
        if claim_units > 0 {
            let payout = market_h.edit(|mut m| {
                let (payout, next_out) = match winner_opt {
                    Some(_) => (
                        claim_units,
                        m.outstanding_claims()
                            .checked_sub(claim_units)
                            .ok_or_else(overflow)?,
                    ),
                    None => logic::plan_invalid_redeem(
                        claim_units,
                        outcome_count,
                        m.outstanding_claims(),
                    )?,
                };
                m.set_outstanding_claims(next_out);
                Ok(payout)
            })?;
            if payout > 0 {
                pinocchio::cpi_locked((&mut market_h, &mut portfolio_h), |[market_view, _]| {
                    transfer_out_of_vault(
                        vault_ata,
                        owner_ata,
                        &owner_addr,
                        market_view,
                        &meta,
                        payout,
                    )
                })?;
            }
        }
    }
    let _ = portfolio_h.trim(Some(owner))?;
    Ok(())
}

#[inline(never)]
pub(crate) fn ix_withdraw_lp_and_fees(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, vault_ata, authority_ata, authority, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let market_addr = *market.address();
    require_distinct(&[market.address(), authority.address()])?;
    require_distinct(&[vault_ata.address(), authority_ata.address()])?;
    require_program(token_program, &pinocchio_token::ID)?;

    let mut meta = None;
    let mut market_h = pinocchio::open::<Market>(market, program_id, |m| {
        let vm = VaultMeta::verify(&m, &market_addr, program_id)?;
        require_authority(vm.authority, &authority_addr)?;
        match m.resolution()? {
            ResolutionStateRef::Resolved { .. } | ResolutionStateRef::Invalid => {
                meta = Some(vm);
                Ok(())
            }
            _ => Err(MarketError::InvalidResolutionState.into()),
        }
    })?;
    let meta = meta.ok_or_else(overflow)?;

    let payout = market_h.edit(|mut m| {
        if m.lp_withdrawn()? {
            return Err(MarketError::LpAlreadyWithdrawn.into());
        }
        let payout = m
            .lp_claimable()
            .checked_add(m.accrued_fees())
            .ok_or_else(overflow)?;
        m.set_lp_withdrawn(true);
        m.set_lp_claimable(0);
        m.set_accrued_fees(0);
        Ok(payout)
    })?;

    pinocchio::cpi_locked(&mut market_h, |[market_view]| {
        transfer_out_of_vault(
            vault_ata,
            authority_ata,
            &authority_addr,
            market_view,
            &meta,
            payout,
        )
    })
}

#[inline(never)]
pub(crate) fn ix_close_market(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, vault_ata, authority_ata, authority, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let market_addr = *market.address();
    require_distinct(&[market.address(), authority.address()])?;
    require_distinct(&[vault_ata.address(), authority_ata.address()])?;
    require_program(token_program, &pinocchio_token::ID)?;

    let mut meta = None;
    let mut market_h = pinocchio::open::<Market>(market, program_id, |m| {
        let vm = VaultMeta::verify(&m, &market_addr, program_id)?;
        require_authority(vm.authority, &authority_addr)?;
        let res = m.resolution()?;
        let is_open = matches!(res, ResolutionStateRef::Open);
        let is_invalid = matches!(res, ResolutionStateRef::Invalid);
        let is_settled = is_invalid || matches!(res, ResolutionStateRef::Resolved { .. });
        let min_claimable_units = if is_invalid {
            u64::from(m.outcome_count())
        } else {
            1
        };
        if !logic::can_close_market(
            m.total_sets(),
            is_open,
            is_settled,
            m.lp_withdrawn()?,
            m.outstanding_claims(),
            min_claimable_units,
        ) {
            return Err(MarketError::MarketNotClosable.into());
        }
        meta = Some(vm);
        Ok(())
    })?;
    let meta = meta.ok_or_else(overflow)?;

    pinocchio::cpi_locked(&mut market_h, |[market_view]| {
        let dust = require_vault_ata(vault_ata, &meta.mint, &market_addr)?;
        let _ = validate_spl_token_account(authority_ata, &meta.mint, &authority_addr, false)?;
        let seeds = meta.seeds();
        if dust > 0 {
            Transfer::new(vault_ata, authority_ata, market_view, dust)
                .invoke_signed(&[Signer::from(&seeds)])?;
        }
        CloseAccount::new(vault_ata, authority, market_view).invoke_signed(&[Signer::from(&seeds)])
    })?;

    market_h.close(authority)
}

#[inline(never)]
pub(crate) fn ix_close_portfolio(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [portfolio, owner] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let owner_addr = *require_signer(owner)?;
    let portfolio_addr = *portfolio.address();
    require_distinct(&[portfolio.address(), owner.address()])?;

    let portfolio_h = pinocchio::open::<UserPortfolio>(portfolio, program_id, |p| {
        verify_portfolio_pda(&p, &portfolio_addr, &owner_addr, program_id)?;
        if p.markets()?.len()? != 0 {
            return Err(MarketError::PortfolioNotEmpty.into());
        }
        Ok(())
    })?;
    portfolio_h.close(owner)
}
