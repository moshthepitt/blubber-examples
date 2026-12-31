use crate::*;

// ---------------------------------------------------------------------------
// Ix 0: Initialize
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_initialize(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [protocol, archive, sol_vault, ore_vault, ore_mint, admin, payer, system_program, token_program, ata_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    let fee_recipient = cur.take::<Address>()?;
    let entropy_authority = cur.take::<Address>()?;
    let round_duration_slots = cur.take::<u64>()?;
    let entropy_grace_slots = cur.take::<u64>()?;
    let archive_retention = cur.take::<u32>()?;
    let solo_mask = cur.take::<u32>()?;
    let entropy_commit = cur.take::<[u8; 32]>()?;
    cur.finish()?;

    if round_duration_slots == 0
        || entropy_grace_slots == 0
        || !(1..=MAX_ARCHIVE_RETENTION).contains(&archive_retention)
        || (solo_mask & !ALL_SQUARES_MASK) != 0
        || entropy_commit == [0u8; 32]
    {
        return Err(OreError::InvalidConfig.into());
    }

    let admin_addr = *require_signer(admin)?;
    let _ = require_signer(payer)?;
    require_distinct(&[
        protocol.address(),
        archive.address(),
        sol_vault.address(),
        ore_vault.address(),
        ore_mint.address(),
    ])?;
    require_distinct(&[protocol.address(), admin.address()])?;
    require_distinct(&[sol_vault.address(), payer.address()])?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_program(ata_program, &pinocchio_associated_token_account::ID)?;

    let protocol_addr = *protocol.address();
    let ore_mint_addr = *ore_mint.address();
    let ore_vault_addr = *ore_vault.address();
    if address_eq(&fee_recipient, sol_vault.address())
        || address_eq(&fee_recipient, &protocol_addr)
        || address_eq(&fee_recipient, archive.address())
        || address_eq(&fee_recipient, &ore_vault_addr)
        || address_eq(&fee_recipient, &ore_mint_addr)
    {
        return Err(OreError::InvalidConfig.into());
    }

    let bump = require_canonical_pda(protocol.address(), program_id, &[PROTOCOL_SEED])?;
    let archive_bump = require_canonical_pda(archive.address(), program_id, &[ARCHIVE_SEED])?;
    let sol_vault_bump = require_canonical_pda(sol_vault.address(), program_id, &[SOL_VAULT_SEED])?;
    let _ore_vault_bump = require_canonical_pda(
        ore_vault.address(),
        &pinocchio_associated_token_account::ID,
        &[
            protocol_addr.as_ref(),
            pinocchio_token::ID.as_ref(),
            ore_mint_addr.as_ref(),
        ],
    )?;
    require_ore_mint(ore_mint, &protocol_addr)?;

    let slot = Clock::get()?.slot;
    let round_end_slot = slot
        .checked_add(round_duration_slots)
        .ok_or(OreError::InvalidConfig)?;
    let _ = round_end_slot
        .checked_add(entropy_grace_slots)
        .ok_or(OreError::InvalidConfig)?;

    let zero_squares = [SquareSlot::ZERO; NUM_SQUARES as usize];
    let mut protocol_h = pinocchio::create::<Protocol>(
        protocol,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        0,
        Some(&[PROTOCOL_SEED]),
        ProtocolInit {
            admin: admin_addr,
            fee_recipient,
            entropy_authority,
            ore_mint: ore_mint_addr,
            ore_vault: ore_vault_addr,
            bump,
            sol_vault_bump,
            round_id: RoundId(1),
            round_start_slot: slot,
            round_end_slot,
            round_duration_slots,
            entropy_grace_slots,
            archive_retention,
            solo_mask,
            entropy_commit,
            round_total_sol: 0,
            motherlode_ore: 0,
            total_minted_ore: 0,
            total_burned_ore: 0,
            total_unclaimed_ore: 0,
            total_refined_ore: 0,
            refined_ore_factor: 0,
            total_staked_ore: 0,
            total_stake_yield_ore: 0,
            stake_yield_factor: 0,
            vaulted_sol: 0,
            total_claimable_sol: 0,
            total_automation_sol: 0,
            admin_fees_sol: 0,
            squares: &zero_squares,
        },
    )?;

    let mut archive_h = pinocchio::cpi_locked(&mut protocol_h, |_| {
        pinocchio::create::<RoundArchive>(
            archive,
            program_id,
            Payer::Signer {
                payer,
                system_program,
            },
            0,
            Some(&[ARCHIVE_SEED]),
            RoundArchiveInit {
                protocol: protocol_addr,
                bump: archive_bump,
                rounds: &[],
            },
        )
    })?;

    pinocchio::cpi_locked(
        (&mut protocol_h, &mut archive_h),
        |[protocol_view, _archive_view]| {
            CreateIdempotent {
                funding_account: payer,
                account: ore_vault,
                wallet: protocol_view,
                mint: ore_mint,
                system_program,
                token_program,
            }
            .invoke()?;
            let vault_bal =
                require_ore_vault(ore_vault, &ore_vault_addr, &ore_mint_addr, &protocol_addr)?;
            if vault_bal != 0 {
                return Err(OreError::InvalidMint.into());
            }

            // Fund `SolVault` up to the 0-byte rent-exempt floor so tiny first deploys stay rent-exempt.
            let min_rent = Rent::get()?.try_minimum_balance(0)?;
            if sol_vault.lamports() < min_rent {
                SystemTransfer {
                    from: payer,
                    to: sol_vault,
                    lamports: min_rent - sol_vault.lamports(),
                }
                .invoke()?;
            }
            Ok(())
        },
    )
}

// ---------------------------------------------------------------------------
// Ix 1: CreateMiner
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_create_miner(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [miner, authority, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let _ = require_signer(payer)?;
    require_distinct(&[miner.address(), authority.address()])?;
    require_distinct(&[miner.address(), payer.address()])?;
    require_program(system_program, &pinocchio_system::ID)?;

    let seeds: [&[u8]; 2] = [MINER_SEED, authority_addr.as_ref()];
    let bump = require_canonical_pda(miner.address(), program_id, &seeds)?;

    let _miner_h = pinocchio::create::<MinerAccount>(
        miner,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        0,
        Some(&seeds),
        MinerAccountInit {
            authority: authority_addr,
            bump,
            last_deployed_round: RoundId(0),
            last_deployed_mask: 0,
            rewards_sol: 0,
            rewards_ore: 0,
            refined_ore: 0,
            ore_rewards_factor: 0,
            staked_ore: 0,
            stake_yield_ore: 0,
            stake_yield_factor: 0,
            automation: None,
            pending_bets: &[],
        },
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Ix 10: CloseMiner
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_close_miner(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [miner, authority, destination] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    require_distinct(&[miner.address(), authority.address()])?;
    require_distinct(&[miner.address(), destination.address()])?;

    let miner_addr = *miner.address();
    pinocchio::open::<MinerAccount>(miner, program_id, |m| {
        verify_miner_pda(&m, &miner_addr, program_id)?;
        require_authority(m.authority(), &authority_addr)?;
        let closable = logic::can_close_miner(
            m.pending_bets()?.len()?,
            m.automation()?.is_some(),
            m.rewards_sol(),
            m.rewards_ore(),
            m.refined_ore(),
            m.staked_ore(),
            m.stake_yield_ore(),
        );
        if !closable {
            return Err(OreError::MinerNotEmpty.into());
        }
        Ok(())
    })?
    .close(destination)
}
