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
    require_distinct(market, proposer)?;
    require_distinct(vault_ata, proposer_ata)?;
    require_system_program(system_program)?;
    require_program(token_program, &pinocchio_token::ID)?;
    let now = Clock::get()?.unix_timestamp;
    let (has_out, out_val) = unpack_opt_u8(outcome);
    // Exact delta from Open (1 B) to Proposed (43 + evidence_uri.len() B).
    let needed = (42 + evidence_uri.len()) as u32;

    let (bond, mint) = pinocchio::account::<Market>(market, program_id)
        .authorize(|m| {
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
        })?
        .grow(grow_if_needed(needed, proposer, system_program))?
        .edit(|mut m| {
            m.resolution().set(ResolutionStateInit::Proposed {
                outcome,
                proposer: proposer_addr,
                proposed_ts: now,
                evidence_uri,
            })?;
            Ok((m.bond_amount(), m.collateral_mint()))
        })?;

    transfer_into_vault(proposer_ata, vault_ata, proposer, &mint, &market_addr, bond)?;
    pinocchio::account::<Market>(market, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(proposer))?;
    Ok(())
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
    require_distinct(market, proposer)?;
    require_system_program(system_program)?;
    let now = Clock::get()?.unix_timestamp;

    let mut old_len = 0usize;
    let op = pinocchio::account::<Market>(market, program_id).authorize(|m| {
        verify_market_pda(&m, &market_addr, program_id)?;
        match m.resolution()? {
            ResolutionStateRef::Proposed {
                proposer,
                proposed_ts,
                evidence_uri: old_uri,
                ..
            } => {
                require_authority(proposer, &proposer_addr)?;
                logic::check_can_update_evidence(now, proposed_ts, m.liveness_secs())?;
                old_len = old_uri.len();
                Ok(())
            }
            _ => Err(MarketError::InvalidResolutionState.into()),
        }
    })?;
    let needed = evidence_uri.len().saturating_sub(old_len) as u32;

    op.grow(grow_if_needed(needed, proposer, system_program))?
        .edit_and_trim(RefundPolicy::IfRentExempt(proposer), |mut m| {
            let mut prop = m
                .resolution()
                .as_proposed_mut()?
                .ok_or(MarketError::InvalidResolutionState)?;
            prop.rb().evidence_uri()?.set(evidence_uri)?;
            Ok(())
        })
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
    require_distinct(market, disputer)?;
    require_distinct(vault_ata, disputer_ata)?;
    require_system_program(system_program)?;
    require_program(token_program, &pinocchio_token::ID)?;
    let now = Clock::get()?.unix_timestamp;

    let mut old_evidence_len = 0usize;
    let op = pinocchio::account::<Market>(market, program_id).authorize(|m| {
        verify_market_pda(&m, &market_addr, program_id)?;
        match m.resolution()? {
            ResolutionStateRef::Proposed {
                proposer,
                proposed_ts,
                evidence_uri,
                ..
            } => {
                logic::check_can_dispute(
                    true,
                    address_eq(&proposer, &disputer_addr),
                    now,
                    proposed_ts,
                    m.liveness_secs(),
                )?;
                old_evidence_len = evidence_uri.len();
                Ok(())
            }
            _ => Err(MarketError::InvalidResolutionState.into()),
        }
    })?;
    // Exact delta from Proposed (43 + old_len) to Disputed (75 + reason.len()).
    let needed = (32 + dispute_reason.len()).saturating_sub(old_evidence_len) as u32;

    let (bond, mint) = op
        .grow(grow_if_needed(needed, disputer, system_program))?
        .edit(|mut m| {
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
            Ok((m.bond_amount(), m.collateral_mint()))
        })?;

    transfer_into_vault(disputer_ata, vault_ata, disputer, &mint, &market_addr, bond)?;
    // Never siphon proposer's rent to disputer if dispute_reason is shorter than evidence_uri.
    pinocchio::account::<Market>(market, program_id)
        .skip_auth()
        .trim(RefundPolicy::Keep)?;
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
    require_distinct(market, caller)?;
    require_distinct(market, bond_recipient)?;
    require_distinct(vault_ata, bond_recipient_ata)?;
    require_program(token_program, &pinocchio_token::ID)?;
    if !bond_recipient.executable() && !bond_recipient.is_writable() {
        return Err(blubber::Error::from(ErrorKind::NotWritable).into());
    }
    let now = Clock::get()?.unix_timestamp;
    let (arg_has, arg_val) = unpack_opt_u8(arg_outcome);

    let mut meta = None;
    let (bond_winner, bond_payout) = pinocchio::account::<Market>(market, program_id)
        .authorize(|m| {
            meta = Some(VaultMeta::verify(&m, &market_addr, program_id)?);
            Ok(())
        })?
        .edit(|mut m| {
            let (n, bond, liveness, arbiter, total_sets) = (
                m.outcome_count(),
                m.bond_amount(),
                m.liveness_secs(),
                m.arbiter(),
                m.total_sets(),
            );
            let (bond_winner, bond_payout) = match m.resolution().get()? {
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
            require_authority(bond_winner, bond_recipient.address())?;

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
            Ok((bond_winner, bond_payout))
        })?;
    let meta = meta.ok_or_else(overflow)?;

    transfer_out_of_vault(
        vault_ata,
        bond_recipient_ata,
        &bond_winner,
        market,
        &meta,
        bond_payout,
    )?;
    let refund = if bond_recipient.executable() {
        RefundPolicy::Keep
    } else {
        RefundPolicy::IfRentExempt(bond_recipient)
    };
    pinocchio::account::<Market>(market, program_id)
        .skip_auth()
        .trim(refund)?;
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
    require_all_distinct(&[market, portfolio, owner])?;
    require_distinct(vault_ata, owner_ata)?;
    require_program(token_program, &pinocchio_token::ID)?;

    // Closed/reclaimed Market PDA (even if dust SOL was griefed onto it): purge stale 0-value entry.
    if market.owned_by(&pinocchio_system::ID) && market.is_data_empty() {
        return pinocchio::account::<UserPortfolio>(portfolio, program_id)
            .authorize(|p| verify_portfolio_pda(&p, &portfolio_addr, &owner_addr, program_id))?
            .edit_and_trim(RefundPolicy::IfRentExempt(owner), |mut p| {
                if !p.markets().remove(&market_addr)? {
                    return Err(MarketError::PositionNotFound.into());
                }
                Ok(())
            });
    }

    // Read live Market incarnation metadata + settlement status.
    let (meta, m_slot, m_close_ts, settled, outcome_count) =
        pinocchio::account_readonly::<Market>(market, program_id).read(|m| {
            let meta = VaultMeta::verify(&m, &market_addr, program_id)?;
            let settled = match m.resolution()? {
                ResolutionStateRef::Resolved { winner } => Some(Some(winner)),
                ResolutionStateRef::Invalid => Some(None),
                _ => None,
            };
            Ok((
                meta,
                m.created_slot(),
                m.close_ts(),
                settled,
                m.outcome_count(),
            ))
        })?;

    // Returns `None` if this entry belonged to a prior closed incarnation (purged with 0 payout).
    let claim_opt = pinocchio::account::<UserPortfolio>(portfolio, program_id)
        .authorize(|p| verify_portfolio_pda(&p, &portfolio_addr, &owner_addr, program_id))?
        .edit(|mut p| {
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
            let payout = pinocchio::account::<Market>(market, program_id)
                .skip_auth()
                .edit(|mut m| {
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
                transfer_out_of_vault(vault_ata, owner_ata, &owner_addr, market, &meta, payout)?;
            }
        }
    }
    pinocchio::account::<UserPortfolio>(portfolio, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(owner))?;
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
    require_distinct(market, authority)?;
    require_distinct(vault_ata, authority_ata)?;
    require_program(token_program, &pinocchio_token::ID)?;

    let mut meta = None;
    let payout = pinocchio::account::<Market>(market, program_id)
        .authorize(|m| {
            let vm = VaultMeta::verify(&m, &market_addr, program_id)?;
            require_authority(vm.authority, &authority_addr)?;
            match m.resolution()? {
                ResolutionStateRef::Resolved { .. } | ResolutionStateRef::Invalid => {
                    meta = Some(vm);
                    Ok(())
                }
                _ => Err(MarketError::InvalidResolutionState.into()),
            }
        })?
        .edit(|mut m| {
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
    let meta = meta.ok_or_else(overflow)?;

    transfer_out_of_vault(
        vault_ata,
        authority_ata,
        &authority_addr,
        market,
        &meta,
        payout,
    )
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
    require_distinct(market, authority)?;
    require_distinct(vault_ata, authority_ata)?;
    require_program(token_program, &pinocchio_token::ID)?;

    let meta = pinocchio::account_readonly::<Market>(market, program_id).read(|m| {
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
        Ok(vm)
    })?;

    let dust = require_vault_ata(vault_ata, &meta.mint, &market_addr)?;
    let _ = check_spl_token_account(
        authority_ata,
        &pinocchio_token::ID,
        &meta.mint,
        Some(&authority_addr),
    )?;
    let seeds = meta.seeds();
    if dust > 0 {
        Transfer::new(vault_ata, authority_ata, market, dust)
            .invoke_signed(&[Signer::from(&seeds)])?;
    }
    CloseAccount::new(vault_ata, authority, market).invoke_signed(&[Signer::from(&seeds)])?;

    pinocchio::account::<Market>(market, program_id)
        .skip_auth()
        .close(authority)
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
    require_distinct(portfolio, owner)?;

    pinocchio::account::<UserPortfolio>(portfolio, program_id)
        .authorize(|p| {
            verify_portfolio_pda(&p, &portfolio_addr, &owner_addr, program_id)?;
            if p.markets()?.len()? != 0 {
                return Err(MarketError::PortfolioNotEmpty.into());
            }
            Ok(())
        })?
        .close(owner)
}
