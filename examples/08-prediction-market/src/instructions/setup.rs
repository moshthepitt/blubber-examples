use crate::*;

// ---------------------------------------------------------------------------
// 0: CreateMarket | 1: AddOutcomes | 2: InitPortfolio
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_create_market(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, vault_ata, collateral_mint, authority, authority_ata, system_program, token_program, ata_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let market_id = cur.take_u64()?;
    let arbiter = cur.take_address()?;
    let close_ts = cur.take_i64()?;
    let liveness_secs = cur.take_u32()?;
    let fee_bps = cur.take_u16()?;
    let bond_amount = cur.take_u64()?;
    let initial_liquidity = cur.take_u64()?;
    let question = take_bounded_str(&mut cur, MAX_TEXT_BYTES)?;
    let (labels_count, raw_labels, spare) = parse_labels_batch(&mut cur, MAX_OUTCOMES)?;
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let mint_addr = *collateral_mint.address();
    let market_addr = *market.address();
    require_distinct(market, authority)?;
    require_distinct(vault_ata, authority_ata)?;
    require_system_program(system_program)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_program(ata_program, &pinocchio_associated_token_account::ID)?;
    if !collateral_mint.owned_by(&pinocchio_token::ID) || collateral_mint.data_len() != 82 {
        return Err(ProgramError::IllegalOwner);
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
    check_labels_unique(None, raw_labels, labels_count)?;

    let id_le = market_id.to_le_bytes();
    let seeds: [&[u8]; 3] = [MARKET_SEED, authority_addr.as_ref(), &id_le];
    let bump = require_canonical_pda(market, program_id, &seeds)?;

    pinocchio::create::<Market>(
        market,
        program_id,
        Payer::Signer {
            payer: authority,
            system_program,
        },
        spare,
        StateAuth::CanonicalPda { seeds: &seeds },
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

    pinocchio::account::<Market>(market, program_id)
        .skip_auth()
        .edit(|mut m| {
            append_labels_and_reserves(&mut m, labels_count, raw_labels, initial_liquidity)
        })?;

    CreateIdempotent {
        funding_account: authority,
        account: vault_ata,
        wallet: market,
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
    )?;
    pinocchio::account::<Market>(market, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(authority))?;
    Ok(())
}

#[inline(never)]
pub(crate) fn ix_add_outcomes(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, vault_ata, authority, authority_ata, system_program, token_program] = accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let initial_liquidity = cur.take_u64()?;
    let (add_count, raw_labels, spare) = parse_labels_batch(&mut cur, MAX_OUTCOMES)?;
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let market_addr = *market.address();
    require_distinct(market, authority)?;
    require_distinct(vault_ata, authority_ata)?;
    require_system_program(system_program)?;
    require_program(token_program, &pinocchio_token::ID)?;
    let now = Clock::get()?.unix_timestamp;

    let mut next_count = 0u8;
    let mint = pinocchio::account::<Market>(market, program_id)
        .authorize(|m| {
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
                check_labels_unique(Some(m.outcome_labels()?), raw_labels, add_count)?;
            }
            Ok(())
        })?
        .grow(grow_if_needed(spare, authority, system_program))?
        .edit(|mut m| {
            if add_count > 0 {
                append_labels_and_reserves(&mut m, add_count, raw_labels, 0)?;
                m.set_outcome_count(next_count);
            }
            if initial_liquidity > 0 {
                m.reserves().fill(initial_liquidity)?;
                m.set_total_sets(initial_liquidity);
            }
            Ok(m.collateral_mint())
        })?;

    if initial_liquidity > 0 {
        transfer_into_vault(
            authority_ata,
            vault_ata,
            authority,
            &mint,
            &market_addr,
            initial_liquidity,
        )?;
    }
    pinocchio::account::<Market>(market, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(authority))?;
    Ok(())
}

#[inline(never)]
pub(crate) fn ix_init_portfolio(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [portfolio, owner, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let owner_addr = *require_signer(owner)?;
    require_distinct(portfolio, owner)?;
    require_system_program(system_program)?;
    let seeds: [&[u8]; 2] = [PORTFOLIO_SEED, owner_addr.as_ref()];
    let bump = require_canonical_pda(portfolio, program_id, &seeds)?;

    pinocchio::create::<UserPortfolio>(
        portfolio,
        program_id,
        Payer::Signer {
            payer: owner,
            system_program,
        },
        0,
        StateAuth::CanonicalPda { seeds: &seeds },
        UserPortfolioInit {
            owner: owner_addr,
            bump,
            markets: &[],
        },
    )
}
