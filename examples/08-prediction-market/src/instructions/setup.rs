use crate::*;

// ---------------------------------------------------------------------------
// 0: CreateMarket | 1: AddOutcomes | 2: InitPortfolio
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_create_market(
    program_id: &Address,
    accounts: &mut [AccountView],
    params: CreateMarketParamsRef<'_>,
) -> ProgramResult {
    let [market, vault_ata, collateral_mint, authority, authority_ata, system_program, token_program, ata_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let market_id = params.market_id();
    let arbiter = params.arbiter();
    let close_ts = params.close_ts();
    let liveness_secs = params.liveness_secs();
    let fee_bps = params.fee_bps();
    let bond_amount = params.bond_amount();
    let initial_liquidity = params.initial_liquidity();
    let question = check_bounded_str(params.question()?, MAX_TEXT_BYTES)?;
    let labels = params.labels()?;
    let (labels_count, spare) = validate_labels_batch(labels, MAX_OUTCOMES)?;

    let authority_addr = *require_signer(authority)?;
    let mint_addr = *collateral_mint.address();
    let market_addr = *market.address();
    require_distinct(&[market.address(), authority.address()])?;
    require_distinct(&[vault_ata.address(), authority_ata.address()])?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_program(ata_program, &pinocchio_associated_token_account::ID)?;
    let mint_state = pinocchio_token::state::Mint::from_account_view(collateral_mint)?;
    if !mint_state.is_initialized() {
        return Err(ProgramError::InvalidAccountData);
    }

    let clock = Clock::get()?;
    logic::validate_market_params(
        fee_bps,
        liveness_secs,
        close_ts,
        clock.unix_timestamp,
        bond_amount,
        initial_liquidity,
        labels_count,
    )?;
    check_labels_unique(None, labels, labels_count)?;

    let id_le = market_id.to_le_bytes();
    let seeds: [&[u8]; 3] = [MARKET_SEED, authority_addr.as_ref(), &id_le];
    let bump = require_canonical_pda(market.address(), program_id, &seeds)?;

    let mut market_h = pinocchio::create::<Market>(
        market,
        program_id,
        Payer::Signer {
            payer: authority,
            system_program,
        },
        spare,
        Some(&seeds),
        MarketInit {
            authority: authority_addr,
            arbiter,
            collateral_mint: mint_addr,
            market_id,
            close_ts,
            liveness_secs,
            fee_bps,
            outcome_count: labels_count,
            bump,
            lp_withdrawn: false,
            bond_amount,
            total_sets: initial_liquidity,
            accrued_fees: 0,
            lp_claimable: 0,
            outstanding_claims: 0,
            created_slot: clock.slot,
            reserves: &[],
            question,
            outcome_labels: &[],
            resolution: ResolutionStateInit::Open,
        },
    )?;

    market_h.edit(|mut m| {
        append_labels_and_reserves(&mut m, labels_count, labels, initial_liquidity)
    })?;

    pinocchio::cpi_locked(&mut market_h, |[market_view]| {
        CreateIdempotent {
            funding_account: authority,
            account: vault_ata,
            wallet: market_view,
            mint: collateral_mint,
            system_program,
            token_program,
        }
        .invoke()?;
        transfer_into_vault(
            authority_ata,
            vault_ata,
            authority,
            &mint_addr,
            &market_addr,
            initial_liquidity,
        )
    })?;

    let _ = market_h.trim(Some(authority))?;
    Ok(())
}

#[inline(never)]
pub(crate) fn ix_add_outcomes(
    program_id: &Address,
    accounts: &mut [AccountView],
    initial_liquidity: u64,
    labels: ListRef<'_, Str>,
) -> ProgramResult {
    let [market, vault_ata, authority, authority_ata, system_program, token_program] = accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (add_count, _spare) = validate_labels_batch(labels, MAX_OUTCOMES)?;

    let authority_addr = *require_signer(authority)?;
    let market_addr = *market.address();
    require_distinct(&[market.address(), authority.address()])?;
    require_distinct(&[vault_ata.address(), authority_ata.address()])?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_program(token_program, &pinocchio_token::ID)?;
    let now = Clock::get()?.unix_timestamp;

    let mut next_count = 0u8;
    let mut mint = Address::new_from_array([0; 32]);
    let mut market_h = pinocchio::open::<Market>(market, program_id, |m| {
        verify_market_pda(&m, &market_addr, program_id)?;
        require_authority(m.authority(), &authority_addr)?;
        if !matches!(m.resolution()?, ResolutionStateRef::Open) {
            return Err(MarketError::MarketNotOpen.into());
        }
        next_count = logic::validate_add_outcomes(
            m.outcome_count(),
            add_count,
            m.total_sets(),
            initial_liquidity,
            m.close_ts(),
            now,
        )?;
        if add_count > 0 {
            check_labels_unique(Some(m.outcome_labels()?), labels, add_count)?;
        }
        mint = m.collateral_mint();
        Ok(())
    })?;

    market_h.edit_grow(
        Payer::Signer {
            payer: authority,
            system_program,
        },
        |mut m| {
            if add_count > 0 {
                append_labels_and_reserves(&mut m, add_count, labels, 0)?;
                m.set_outcome_count(next_count);
            }
            if initial_liquidity > 0 {
                m.reserves().fill(initial_liquidity)?;
                m.set_total_sets(initial_liquidity);
            }
            Ok(())
        },
    )?;

    if initial_liquidity > 0 {
        pinocchio::cpi_locked(&mut market_h, |_| {
            transfer_into_vault(
                authority_ata,
                vault_ata,
                authority,
                &mint,
                &market_addr,
                initial_liquidity,
            )
        })?;
    }
    Ok(())
}

#[inline(never)]
pub(crate) fn ix_init_portfolio(
    program_id: &Address,
    accounts: &mut [AccountView],
) -> ProgramResult {
    let [portfolio, owner, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    let owner_addr = *require_signer(owner)?;
    require_distinct(&[portfolio.address(), owner.address()])?;
    require_program(system_program, &pinocchio_system::ID)?;
    let seeds: [&[u8]; 2] = [PORTFOLIO_SEED, owner_addr.as_ref()];
    let bump = require_canonical_pda(portfolio.address(), program_id, &seeds)?;

    let _ = pinocchio::create::<UserPortfolio>(
        portfolio,
        program_id,
        Payer::Signer {
            payer: owner,
            system_program,
        },
        0,
        Some(&seeds),
        UserPortfolioInit {
            owner: owner_addr,
            bump,
            markets: &[],
        },
    )?;
    Ok(())
}
