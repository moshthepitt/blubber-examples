use crate::*;

// ---------------------------------------------------------------------------
// Ix 6: ClaimSol (`amount == 0` claims full `rewards_sol`)
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_claim_sol(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [protocol, sol_vault, miner, authority, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let amount = cur.take::<u64>()?;
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let protocol_addr = *protocol.address();
    let miner_addr = *miner.address();
    require_distinct(&[
        &protocol_addr,
        sol_vault.address(),
        &miner_addr,
        authority.address(),
    ])?;
    require_program(system_program, &pinocchio_system::ID)?;

    let mut miner_rewards_sol = 0u64;
    let mut miner_h = pinocchio::open::<MinerAccount>(miner, program_id, |m| {
        verify_miner_pda(&m, &miner_addr, program_id)?;
        require_authority(m.authority(), &authority_addr)?;
        miner_rewards_sol = m.rewards_sol();
        Ok(())
    })?;

    let mut protocol_h = pinocchio::open::<Protocol>(protocol, program_id, |p| {
        verify_protocol_pda(&p, &protocol_addr, program_id)?;
        verify_sol_vault_pda(p.sol_vault_bump(), sol_vault, program_id)
    })?;

    let (sol_vault_bump, payout, next_miner_sol) = protocol_h.edit(|mut p| {
        let ledger = read_ledger_mut(&mut p);
        let (next_ledger, payout, next_miner) =
            logic::apply_claim_sol_ledger(ledger, miner_rewards_sol, amount)
                .map_err(map_logic_err)?;
        write_ledger(&mut p, next_ledger);
        Ok((p.sol_vault_bump(), payout, next_miner))
    })?;

    miner_h.edit(|mut m| {
        m.set_rewards_sol(next_miner_sol);
        Ok(())
    })?;

    pinocchio::cpi_locked((&mut protocol_h, &mut miner_h), |_| {
        transfer_sol_from_vault(sol_vault, authority, payout, sol_vault_bump)
    })
}

// ---------------------------------------------------------------------------
// Ix 7: ClaimOre (10% refining tax, subtract-before-divide, `cpi_locked`)
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_claim_ore(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [protocol, ore_vault, miner, authority, miner_ore_ata, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (claim_unrefined, claim_refined) = match cur.take::<u8>()? {
        0 => (true, true),  // ClaimAll
        1 => (false, true), // ClaimRefinedOnly (0% tax)
        2 => (true, false), // ClaimUnrefinedOnly (10% tax)
        _ => return Err(ProgramError::InvalidInstructionData),
    };
    cur.finish()?;

    let (mut protocol_h, bump, vault_bal, global_factor, authority_addr) = open_miner_ore_context(
        program_id,
        protocol,
        ore_vault,
        miner,
        authority,
        miner_ore_ata,
        token_program,
        false,
    )?;

    let miner_addr = *miner.address();
    let mut miner_rewards_ore = 0u64;
    let mut settled_refined_ore = 0u64;
    let mut miner_h = pinocchio::open::<MinerAccount>(miner, program_id, |m| {
        verify_miner_pda(&m, &miner_addr, program_id)?;
        require_authority(m.authority(), &authority_addr)?;
        miner_rewards_ore = m.rewards_ore();
        settled_refined_ore = logic::settle_q48_accrual(
            miner_rewards_ore,
            m.refined_ore(),
            m.ore_rewards_factor(),
            global_factor,
        )
        .map_err(map_logic_err)?;
        Ok(())
    })?;

    let plan = protocol_h.edit(|mut p| {
        let plan = logic::plan_claim_ore(
            miner_rewards_ore,
            settled_refined_ore,
            p.total_unclaimed_ore(),
            p.total_refined_ore(),
            p.refined_ore_factor(),
            p.motherlode_ore(),
            claim_unrefined,
            claim_refined,
        )
        .map_err(map_logic_err)?;
        p.set_total_unclaimed_ore(plan.next_total_unclaimed_ore);
        p.set_total_refined_ore(plan.next_total_refined_ore);
        p.set_refined_ore_factor(plan.next_refined_ore_factor);
        p.set_motherlode_ore(plan.next_motherlode_ore);
        Ok(plan)
    })?;

    if vault_bal < plan.payout {
        return Err(ProgramError::InsufficientFunds);
    }

    miner_h.edit(|mut m| {
        m.set_rewards_ore(plan.next_miner_rewards_ore);
        m.set_refined_ore(plan.next_miner_refined_ore);
        m.set_ore_rewards_factor(plan.next_refined_ore_factor);
        Ok(())
    })?;

    transfer_ore_from_vault_locked(
        &mut protocol_h,
        &mut miner_h,
        bump,
        ore_vault,
        miner_ore_ata,
        plan.payout,
    )
}

// ---------------------------------------------------------------------------
// Ix 8: ManageStake (`0 = Deposit | 1 = Withdraw | 2 = ClaimYield`)
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_manage_stake(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [protocol, ore_vault, miner, authority, miner_ore_ata, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let action = cur.take::<u8>()?;
    let amount = cur.take::<u64>()?;
    cur.finish()?;
    if action > 2 {
        return Err(OreError::InvalidStakeAction.into());
    }

    let (mut protocol_h, bump, vault_bal, global_stake_factor, authority_addr) =
        open_miner_ore_context(
            program_id,
            protocol,
            ore_vault,
            miner,
            authority,
            miner_ore_ata,
            token_program,
            true,
        )?;

    let miner_addr = *miner.address();
    let mut miner_staked = 0u64;
    let mut settled_yield = 0u64;
    let mut miner_h = pinocchio::open::<MinerAccount>(miner, program_id, |m| {
        verify_miner_pda(&m, &miner_addr, program_id)?;
        require_authority(m.authority(), &authority_addr)?;
        miner_staked = m.staked_ore();
        settled_yield = logic::settle_q48_accrual(
            miner_staked,
            m.stake_yield_ore(),
            m.stake_yield_factor(),
            global_stake_factor,
        )
        .map_err(map_logic_err)?;
        Ok(())
    })?;

    let plan = protocol_h.edit(|mut p| {
        let plan = logic::plan_manage_stake(
            action,
            amount,
            miner_staked,
            settled_yield,
            p.total_staked_ore(),
            p.total_stake_yield_ore(),
        )
        .map_err(map_logic_err)?;
        p.set_total_staked_ore(plan.next_total_staked);
        p.set_total_stake_yield_ore(plan.next_total_yield);
        Ok(plan)
    })?;

    if action != 0 && vault_bal < plan.transfer_amount {
        return Err(ProgramError::InsufficientFunds);
    }

    miner_h.edit(|mut m| {
        m.set_staked_ore(plan.next_miner_staked);
        m.set_stake_yield_ore(plan.next_miner_yield);
        m.set_stake_yield_factor(global_stake_factor);
        Ok(())
    })?;

    if action == 0 {
        pinocchio::cpi_locked((&mut protocol_h, &mut miner_h), |_| {
            SplTransfer::new(miner_ore_ata, ore_vault, authority, plan.transfer_amount).invoke()
        })
    } else {
        transfer_ore_from_vault_locked(
            &mut protocol_h,
            &mut miner_h,
            bump,
            ore_vault,
            miner_ore_ata,
            plan.transfer_amount,
        )
    }
}

// ---------------------------------------------------------------------------
// Ix 9: Bury (Admin Buyback & Bury 90/10 + optional admin_fees_sol sweep)
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_bury(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [protocol, sol_vault, ore_vault, ore_mint, admin, admin_ore_ata, fee_recipient, system_program, token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let sol_spent = cur.take::<u64>()?;
    let ore_bought = cur.take::<u64>()?;
    let sweep_admin_fees = cur.take::<bool>()?;
    cur.finish()?;

    let admin_addr = *require_signer(admin)?;
    let protocol_addr = *protocol.address();
    require_distinct(&[
        &protocol_addr,
        sol_vault.address(),
        ore_vault.address(),
        ore_mint.address(),
        admin_ore_ata.address(),
    ])?;
    require_distinct(&[sol_vault.address(), admin.address()])?;
    require_distinct(&[sol_vault.address(), fee_recipient.address()])?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_program(token_program, &pinocchio_token::ID)?;

    let mut protocol_h = pinocchio::open::<Protocol>(protocol, program_id, |p| {
        verify_protocol_pda(&p, &protocol_addr, program_id)?;
        require_authority(p.admin(), &admin_addr)?;
        require_authority(p.fee_recipient(), fee_recipient.address())?;
        require_authority(p.ore_mint(), ore_mint.address())?;
        verify_sol_vault_pda(p.sol_vault_bump(), sol_vault, program_id)?;
        let _ = require_ore_vault(ore_vault, &p.ore_vault(), &p.ore_mint(), &protocol_addr)?;
        let _ = require_spl_token_account(admin_ore_ata, &p.ore_mint(), &admin_addr, false)?;
        Ok(())
    })?;

    let (bump, sol_vault_bump, plan) = protocol_h.edit(|mut p| {
        let ledger = read_ledger_mut(&mut p);
        let plan = logic::plan_bury(
            ledger,
            sol_spent,
            ore_bought,
            sweep_admin_fees,
            p.total_staked_ore(),
            p.total_burned_ore(),
            p.total_stake_yield_ore(),
            p.stake_yield_factor(),
        )
        .map_err(map_logic_err)?;
        write_ledger(&mut p, plan.next_ledger);
        p.set_total_burned_ore(plan.next_total_burned_ore);
        p.set_total_stake_yield_ore(plan.next_total_stake_yield_ore);
        p.set_stake_yield_factor(plan.next_stake_yield_factor);
        Ok((p.bump(), p.sol_vault_bump(), plan))
    })?;

    let bump_slice = [bump];
    let seeds = [Seed::from(PROTOCOL_SEED), Seed::from(&bump_slice)];
    let signers = [Signer::from(&seeds)];
    pinocchio::cpi_locked(&mut protocol_h, |[protocol_view]| {
        if ore_bought > 0 {
            SplTransfer::new(admin_ore_ata, ore_vault, admin, ore_bought).invoke()?;
        }
        if plan.burn_ore > 0 {
            SplBurn::new(ore_vault, ore_mint, protocol_view, plan.burn_ore)
                .invoke_signed(&signers)?;
        }
        if sol_spent > 0 {
            transfer_sol_from_vault(sol_vault, admin, sol_spent, sol_vault_bump)?;
        }
        if plan.fees_to_sweep > 0 {
            transfer_sol_from_vault(sol_vault, fee_recipient, plan.fees_to_sweep, sol_vault_bump)?;
        }
        Ok(())
    })
}
