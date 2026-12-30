use crate::*;

// ---------------------------------------------------------------------------
// Ix 4: Reset
// ---------------------------------------------------------------------------

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reset_update_archive(
    program_id: &Address,
    archive: &mut AccountView,
    protocol: &AccountView,
    payer: &AccountView,
    system_program: &AccountView,
    settled_round_id: u64,
    archive_retention: u32,
    result: Option<RoundResult>,
) -> ProgramResult {
    let archive_addr = *archive.address();
    let Some(round_result) = result else {
        // 0-bet round: verify archive PDA, skip insert AND skip eviction so empty rounds
        // can never grief-evict active rounds from RoundArchive.
        return pinocchio::account_readonly::<RoundArchive>(archive, program_id)
            .read(|a| verify_archive_pda(&a, &archive_addr, protocol.address(), program_id));
    };

    // Step 1: verify archive PDA and evict the oldest head round in O(1) when full.
    pinocchio::account::<RoundArchive>(archive, program_id)
        .authorize(|a| verify_archive_pda(&a, &archive_addr, protocol.address(), program_id))?
        .edit(|mut a| {
            let oldest = {
                let r = a.rounds();
                let r_ref = r.as_ref()?;
                if r_ref.len()? >= archive_retention {
                    r_ref.first_key_value()?.map(|(k, _)| k)
                } else {
                    None
                }
            };
            if let Some(k) = oldest {
                a.rounds().remove(&k)?;
            }
            Ok(())
        })?;

    // Step 2: insert settled RoundResult (steady state reuses freed bytes with 0 resize).
    pinocchio::account::<RoundArchive>(archive, program_id)
        .skip_auth()
        .grow(Grow::Spare {
            bytes: ROUND_ARCHIVE_ENTRY_BYTES,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        })?
        .edit(|mut a| {
            a.rounds()
                .insert(&RoundId(settled_round_id), round_result)?;
            Ok(())
        })
}

#[inline(never)]
pub(crate) fn ix_reset(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [protocol, archive, ore_vault, ore_mint, caller, payer, system_program, token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let use_fallback = cur.take_bool()?;
    let reveal_seed = cur.take_array::<32>()?;
    let next_commit = cur.take_array::<32>()?;
    cur.finish()?;

    if use_fallback && reveal_seed != [0u8; 32] {
        return Err(ProgramError::InvalidInstructionData);
    }
    if !use_fallback && next_commit == [0u8; 32] {
        return Err(OreError::InvalidConfig.into());
    }

    let caller_addr = *require_signer(caller)?;
    let _ = require_signer(payer)?;
    require_all_distinct(&[protocol, archive, ore_vault, ore_mint])?;
    require_distinct(archive, payer)?;
    require_system_program(system_program)?;
    require_program(token_program, &pinocchio_token::ID)?;

    let slot = Clock::get()?.slot;
    let protocol_addr = *protocol.address();

    let (bump, settled_round_id, archive_retention, mint_amount, round_result) =
        pinocchio::account::<Protocol>(protocol, program_id)
            .authorize(|p| {
                verify_protocol_pda(&p, &protocol_addr, program_id)?;
                require_authority(p.ore_mint(), ore_mint.address())?;
                let _ =
                    require_ore_vault(ore_vault, &p.ore_vault(), &p.ore_mint(), &protocol_addr)?;
                if slot < p.round_end_slot() {
                    return Err(OreError::RoundNotEnded.into());
                }
                if !use_fallback {
                    require_authority(p.entropy_authority(), &caller_addr)?;
                    if entropy::sha256_hash(&reveal_seed) != p.entropy_commit() {
                        return Err(OreError::InvalidEntropyReveal.into());
                    }
                } else {
                    let grace_slot = p
                        .round_end_slot()
                        .checked_add(p.entropy_grace_slots())
                        .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                    if slot < grace_slot {
                        return Err(OreError::GracePeriodNotElapsed.into());
                    }
                    // Optional preimage recovery: only `entropy_authority` may rotate `next_commit` on fallback.
                    if next_commit != [0u8; 32] {
                        require_authority(p.entropy_authority(), &caller_addr)?;
                    }
                }
                Ok(())
            })?
            .edit(|mut p| {
                let bump = p.bump();
                let settled_id = p.round_id().0;
                let end_slot = p.round_end_slot();
                let new_id = settled_id
                    .checked_add(1)
                    .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                let ledger = read_ledger_mut(&mut p);
                let (winning_square, win_sol, win_mass, motherlode_hit, top_miner_sample) =
                    if use_fallback {
                        (0u8, 0u64, 0u64, false, 0u64)
                    } else {
                        // Hash immutable `end_slot` (never live execution `slot`) to prevent grinding.
                        let digest = entropy::derive_round_entropy(
                            &reveal_seed,
                            settled_id,
                            end_slot,
                            ledger.round_total_sol,
                        );
                        let winning_square = entropy::sample_winning_square(&digest);
                        let win_slot = p
                            .squares()
                            .as_ref()?
                            .get(u32::from(winning_square))?
                            .ok_or(OreError::InvalidConfig)?;
                        let (ml_hit, top_sample) = entropy::sample_motherlode_and_top_miner(
                            &digest,
                            win_slot.mass,
                            MOTHERLODE_ODDS,
                        );
                        (
                            winning_square,
                            win_slot.sol,
                            win_slot.mass,
                            ml_hit,
                            top_sample,
                        )
                    };

                let rp = logic::plan_reset(
                    ledger,
                    win_sol,
                    win_mass,
                    p.motherlode_ore(),
                    p.total_minted_ore(),
                    motherlode_hit,
                    use_fallback,
                )
                .map_err(map_logic_err)?;

                let next_end_slot = slot
                    .checked_add(p.round_duration_slots())
                    .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                let solo_mask = p.solo_mask();
                let retention = p.archive_retention();

                write_ledger(&mut p, rp.next_ledger);
                p.set_round_id(RoundId(new_id));
                p.set_round_start_slot(slot);
                p.set_round_end_slot(next_end_slot);
                if next_commit != [0u8; 32] {
                    p.set_entropy_commit(next_commit);
                }
                p.set_motherlode_ore(rp.next_motherlode_ore);
                p.set_total_minted_ore(rp.next_total_minted_ore);
                p.squares().fill(SquareSlot::ZERO)?;

                let maybe_result = if ledger.round_total_sol > 0 {
                    let mut flags = 0u8;
                    if use_fallback {
                        flags |= FLAG_FALLBACK_ENTROPY;
                    } else {
                        if (solo_mask & (1u32 << winning_square)) != 0 {
                            flags |= FLAG_SOLO;
                        }
                        if rp.motherlode_reward > 0 {
                            flags |= FLAG_MOTHERLODE;
                        }
                    }
                    Some(RoundResult {
                        winning_square,
                        flags,
                        winning_mass: win_mass,
                        ore_reward: rp.ore_reward,
                        motherlode_reward: rp.motherlode_reward,
                        top_miner_sample,
                    })
                } else {
                    None
                };

                Ok((bump, settled_id, retention, rp.mint_amount, maybe_result))
            })?;

    reset_update_archive(
        program_id,
        archive,
        protocol,
        payer,
        system_program,
        settled_round_id,
        archive_retention,
        round_result,
    )?;

    if mint_amount > 0 {
        protocol_cpi_locked(protocol, program_id, bump, |protocol_view, signers| {
            SplMintTo::new(ore_mint, ore_vault, protocol_view, mint_amount).invoke_signed(signers)
        })?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Ix 5: Checkpoint (permissionless, up to 32 settled bets)
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_checkpoint(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [protocol, archive, miner, authority] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let max_bets = cur.take_u8()?;
    cur.finish()?;
    if max_bets == 0 || max_bets > MAX_CHECKPOINT_BATCH {
        return Err(ProgramError::InvalidInstructionData);
    }

    require_all_distinct(&[protocol, archive, miner, authority])?;

    let (current_round_id, refined_ore_factor) =
        pinocchio::account_readonly::<Protocol>(protocol, program_id).read(|p| {
            verify_protocol_pda(&p, protocol.address(), program_id)?;
            Ok((p.round_id().0, p.refined_ore_factor()))
        })?;

    // Scan up to `max_bets` settled bets from the front of `miner.pending_bets` against read-only `RoundArchive`.
    let mut keys = [BetKey(0); MAX_CHECKPOINT_BATCH as usize];
    let mut count = 0usize;
    let mut total_sol_return = 0u64;
    let mut total_ore_return = 0u64;
    let mut has_automation = false;

    pinocchio::account_readonly::<RoundArchive>(archive, program_id).read(|a| {
        verify_archive_pda(&a, archive.address(), protocol.address(), program_id)?;
        let rounds = a.rounds()?;
        pinocchio::account_readonly::<MinerAccount>(miner, program_id).read(|m| {
            verify_miner_pda(&m, miner.address(), program_id)?;
            require_authority(m.authority(), authority.address())?;
            has_automation = m.automation()?.is_some();
            for item in m.pending_bets()?.iter()? {
                let (key, bet) = item?;
                let bet_round = key.round_id();
                if bet_round >= current_round_id {
                    break;
                }
                if let Some(res) = rounds.get(&RoundId(bet_round))? {
                    let is_fallback = (res.flags & FLAG_FALLBACK_ENTROPY) != 0;
                    if !is_fallback
                        && key.square() == res.winning_square
                        && bet.mass > res.winning_mass
                    {
                        return Err(OreError::InvalidConfig.into());
                    }
                    let payout = logic::settle_bet(
                        key.square(),
                        bet.deployed_sol,
                        bet.mass,
                        bet.cumulative_mass,
                        res.winning_square,
                        (res.flags & FLAG_SOLO) != 0,
                        is_fallback,
                        res.winning_mass,
                        res.ore_reward,
                        res.motherlode_reward,
                        res.top_miner_sample,
                    )
                    .map_err(map_logic_err)?;
                    total_sol_return = total_sol_return
                        .checked_add(payout.sol_return)
                        .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                    total_ore_return = total_ore_return
                        .checked_add(payout.ore_return)
                        .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                }
                // Missing rounds are expired & pruned from RoundArchive: cleanly forfeit (0/0)
                // so the bet is removed and MinerAccount never bricks.
                keys[count] = key;
                count += 1;
                if count == usize::from(max_bets) {
                    break;
                }
            }
            Ok(())
        })
    })?;

    if count == 0 {
        return Err(OreError::NoSettledBets.into());
    }

    let update_miner = |mut m: MinerAccountMut<'_>| {
        let next_sol = m
            .rewards_sol()
            .checked_add(total_sol_return)
            .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
        m.set_rewards_sol(next_sol);
        if total_ore_return > 0 {
            let next_refined = logic::settle_q48_accrual(
                m.rewards_ore(),
                m.refined_ore(),
                m.ore_rewards_factor(),
                refined_ore_factor,
            )
            .map_err(map_logic_err)?;
            let next_ore = m
                .rewards_ore()
                .checked_add(total_ore_return)
                .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
            m.set_refined_ore(next_refined);
            m.set_ore_rewards_factor(refined_ore_factor);
            m.set_rewards_ore(next_ore);
        }
        m.pending_bets().remove_sorted(&keys[..count])?;
        Ok(())
    };

    // Active automated miners retain their high-water byte capacity and rent so permissionless
    // cranks cannot bleed `automation.balance` via repeated trim-then-regrow cycles.
    // `ConfigureAutomation(enabled = false)` trims and refunds 100% of spare rent on disable.
    let miner_op = pinocchio::account::<MinerAccount>(miner, program_id).skip_auth();
    if has_automation {
        miner_op.edit(update_miner)?;
    } else {
        miner_op.edit_and_trim(RefundPolicy::IfRentExempt(authority), update_miner)?;
    }

    if total_ore_return > 0 {
        pinocchio::account::<Protocol>(protocol, program_id)
            .skip_auth()
            .edit(|mut p| {
                let next_unclaimed = p
                    .total_unclaimed_ore()
                    .checked_add(total_ore_return)
                    .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                p.set_total_unclaimed_ore(next_unclaimed);
                Ok(())
            })?;
    }
    Ok(())
}
