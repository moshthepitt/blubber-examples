use crate::*;

// ---------------------------------------------------------------------------
// Ix 2: Deploy (3 `#[inline(never)]` phases for < 2,000 B SBF v0/v3 stack)
// ---------------------------------------------------------------------------

struct DeployPlan {
    automated: bool,
    round_id: u64,
    sol_vault_bump: u8,
    square_mask: u32,
    num_squares: u32,
    net_per_square: u64,
    mass_per_square: u64,
    total_gross: u64,
    total_net: u64,
    total_admin_fee: u64,
    executor_fee: u64,
    reload_amt: u64,
    rent_deficit: u64,
    next_auto: Option<AutomationConfig>,
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn deploy_phase_prepare(
    program_id: &Address,
    protocol: &AccountView,
    sol_vault: &AccountView,
    miner: &AccountView,
    caller_addr: &Address,
    automated: bool,
    manual_amount: u64,
    manual_mask: u32,
) -> Result<DeployPlan, ProgramError> {
    let slot = Clock::get()?.slot;

    let (round_id, slots_rem, duration, sol_vault_bump, entropy_commit) =
        pinocchio::account_readonly::<Protocol>(protocol, program_id).read(|p| {
            verify_protocol_pda(&p, protocol.address(), program_id)?;
            verify_sol_vault_pda(p.sol_vault_bump(), sol_vault, program_id)?;
            if slot >= p.round_end_slot() {
                return Err(OreError::RoundEnded.into());
            }
            let duration = p.round_duration_slots();
            let rem = p.round_end_slot().saturating_sub(slot).min(duration);
            Ok((
                p.round_id().0,
                rem,
                duration,
                p.sol_vault_bump(),
                p.entropy_commit(),
            ))
        })?;

    // Only pre-read `used_len` for Automated mode so Manual deploys avoid an extra borrow
    // and let Blubber emit canonical `WrongOwner` / `Closed` errors first.
    let (miner_cur_len, miner_lamports, miner_used_len) = if automated {
        let data = miner
            .try_borrow()
            .map_err(|_| ProgramError::AccountBorrowFailed)?;
        let header = data.get(8..12).ok_or(ProgramError::InvalidAccountData)?;
        (
            miner.data_len(),
            miner.lamports(),
            u32::from_le_bytes([header[0], header[1], header[2], header[3]]),
        )
    } else {
        (0, 0, 0)
    };

    let (square_mask, amount_per_square, executor_fee, reload_amt, rent_deficit, next_auto) =
        pinocchio::account_readonly::<MinerAccount>(miner, program_id).read(|m| {
            verify_miner_pda(&m, miner.address(), program_id)?;
            let (mask, amt, fee, reload, auto_opt) = if !automated {
                require_authority(m.authority(), caller_addr)?;
                if manual_mask == 0 || (manual_mask & !ALL_SQUARES_MASK) != 0 {
                    return Err(OreError::InvalidSquareMask.into());
                }
                (manual_mask, manual_amount, 0u64, 0u64, None)
            } else {
                let auto = m.automation()?.ok_or(OreError::AutomationNotConfigured)?;
                require_authority(auto.executor, caller_addr)?;
                let resolved_mask = match auto.strategy {
                    AutomationStrategy::Preferred => auto.mask,
                    AutomationStrategy::AllSquares => ALL_SQUARES_MASK,
                    AutomationStrategy::Random => entropy::derive_random_mask(
                        &entropy_commit,
                        &m.authority(),
                        round_id,
                        auto.mask,
                    ),
                };
                if resolved_mask == 0 || (resolved_mask & !ALL_SQUARES_MASK) != 0 {
                    return Err(OreError::InvalidSquareMask.into());
                }
                let reload = if auto.reload { m.rewards_sol() } else { 0 };
                (
                    resolved_mask,
                    auto.amount_per_square,
                    auto.fee_per_deploy,
                    reload,
                    Some(auto),
                )
            };

            // O(1) duplicate-square guard for the active round.
            if m.last_deployed_round().0 == round_id && (m.last_deployed_mask() & mask) != 0 {
                return Err(OreError::DuplicateSquare.into());
            }

            let num_sq = mask.count_ones();
            let pending_len = m.pending_bets()?.len()?;
            if pending_len.saturating_add(num_sq) > MAX_PENDING_BETS {
                return Err(OreError::MaxPendingBetsExceeded.into());
            }

            let (rent_deficit, next_auto) = match auto_opt {
                Some(mut auto) => {
                    let extra_bytes = num_sq
                        .checked_mul(BET_ENTRY_BYTES)
                        .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                    let deficit = match pinocchio::check_spare_growth(
                        miner_cur_len,
                        miner_used_len,
                        extra_bytes,
                        false,
                    )? {
                        Some(target) => Rent::get()?
                            .try_minimum_balance(target)?
                            .saturating_sub(miner_lamports),
                        None => 0,
                    };
                    let total_gross = amt
                        .checked_mul(u64::from(num_sq))
                        .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                    let total_need = total_gross
                        .checked_add(fee)
                        .and_then(|v| v.checked_add(deficit))
                        .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                    let avail = auto
                        .balance
                        .checked_add(reload)
                        .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                    auto.balance = avail
                        .checked_sub(total_need)
                        .ok_or(OreError::InsufficientAutomationBalance)?;
                    (deficit, Some(auto))
                }
                None => (0, None),
            };
            Ok((mask, amt, fee, reload, rent_deficit, next_auto))
        })?;

    let num_squares = square_mask.count_ones();
    let totals = logic::plan_deploy(amount_per_square, num_squares, slots_rem, duration)
        .map_err(map_logic_err)?;

    Ok(DeployPlan {
        automated,
        round_id,
        sol_vault_bump,
        square_mask,
        num_squares,
        net_per_square: totals.net_per_square,
        mass_per_square: totals.mass_per_square,
        total_gross: totals.total_gross,
        total_net: totals.total_net,
        total_admin_fee: totals.total_admin_fee,
        executor_fee,
        reload_amt,
        rent_deficit,
        next_auto,
    })
}

#[inline(never)]
fn deploy_phase_update_protocol(
    program_id: &Address,
    protocol: &mut AccountView,
    plan: &DeployPlan,
    cum_masses: &mut [u64; NUM_SQUARES as usize],
) -> ProgramResult {
    pinocchio::account::<Protocol>(protocol, program_id)
        .skip_auth()
        .edit(|mut p| {
            let ledger = read_ledger_mut(&mut p);
            let next_ledger = if !plan.automated {
                logic::apply_manual_deploy_ledger(ledger, plan.total_net, plan.total_admin_fee)
                    .map_err(map_logic_err)?
            } else {
                logic::apply_automated_deploy_ledger(
                    ledger,
                    plan.reload_amt,
                    plan.total_net,
                    plan.total_admin_fee,
                    plan.executor_fee,
                    plan.rent_deficit,
                )
                .map_err(map_logic_err)?
            };
            write_ledger(&mut p, next_ledger);

            let mut sq = 0u32;
            while sq < u32::from(NUM_SQUARES) {
                if (plan.square_mask & (1u32 << sq)) != 0 {
                    let mut slot_mut = p.squares().at_mut(sq)?;
                    let cur = slot_mut.get();
                    cum_masses[sq as usize] = cur.mass;
                    let next_sol = cur
                        .sol
                        .checked_add(plan.net_per_square)
                        .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                    let next_mass = cur
                        .mass
                        .checked_add(plan.mass_per_square)
                        .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                    let next_miners = cur
                        .miners
                        .checked_add(1)
                        .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;
                    slot_mut.set(SquareSlot {
                        sol: next_sol,
                        mass: next_mass,
                        miners: next_miners,
                    });
                }
                sq += 1;
            }
            Ok(())
        })
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn deploy_phase_update_miner_and_sol(
    program_id: &Address,
    sol_vault: &AccountView,
    miner: &mut AccountView,
    caller: &AccountView,
    payer: &AccountView,
    system_program: &AccountView,
    plan: &DeployPlan,
    cum_masses: &[u64; NUM_SQUARES as usize],
) -> ProgramResult {
    let mut entries = [(
        BetKey(0),
        SquareBet {
            deployed_sol: 0,
            mass: 0,
            cumulative_mass: 0,
        },
    ); NUM_SQUARES as usize];
    let mut count = 0usize;
    let mut sq = 0u8;
    while sq < NUM_SQUARES {
        if (plan.square_mask & (1u32 << sq)) != 0 {
            entries[count] = (
                BetKey::new(plan.round_id, sq),
                SquareBet {
                    deployed_sol: plan.net_per_square,
                    mass: plan.mass_per_square,
                    cumulative_mass: cum_masses[sq as usize],
                },
            );
            count += 1;
        }
        sq += 1;
    }

    let extra_bytes = plan
        .num_squares
        .checked_mul(BET_ENTRY_BYTES)
        .ok_or(blubber::Error::from(ErrorKind::ArithmeticOverflow))?;

    // Manual deploys fund MinerAccount growth from `payer`; Automated deploys fund growth
    // from the miner's own escrowed `automation.balance` in `SolVault` via `Payer::Pda`
    // so the executor pays zero rent out of pocket.
    let vault_bump_slice = [plan.sol_vault_bump];
    let vault_seeds: [&[u8]; 2] = [SOL_VAULT_SEED, &vault_bump_slice];
    let growth_payer = if !plan.automated {
        Payer::Signer {
            payer,
            system_program,
        }
    } else {
        Payer::Pda {
            payer: sol_vault,
            system_program,
            seeds: &vault_seeds,
        }
    };

    pinocchio::account::<MinerAccount>(miner, program_id)
        .skip_auth()
        .grow(Grow::Spare {
            bytes: extra_bytes,
            payer: growth_payer,
        })?
        .edit(|mut m| {
            let prev_round = m.last_deployed_round().0;
            let next_mask = if prev_round == plan.round_id {
                m.last_deployed_mask() | plan.square_mask
            } else {
                plan.square_mask
            };
            m.set_last_deployed_round(RoundId(plan.round_id));
            m.set_last_deployed_mask(next_mask);

            if let Some(next_auto) = plan.next_auto {
                if plan.reload_amt > 0 {
                    let rem_rewards = m
                        .rewards_sol()
                        .checked_sub(plan.reload_amt)
                        .ok_or(OreError::InsufficientBalance)?;
                    m.set_rewards_sol(rem_rewards);
                }
                m.automation().set_some(next_auto)?;
            }

            let inserted = m.pending_bets().extend_sorted(&entries[..count])?;
            if inserted as usize != count {
                return Err(OreError::DuplicateSquare.into());
            }
            Ok(())
        })?;

    if !plan.automated {
        SystemTransfer {
            from: caller,
            to: sol_vault,
            lamports: plan.total_gross,
        }
        .invoke()
    } else {
        transfer_sol_from_vault(sol_vault, caller, plan.executor_fee, plan.sol_vault_bump)
    }
}

#[inline(never)]
pub(crate) fn ix_deploy(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [protocol, sol_vault, miner, caller, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let mode = cur.take_u8()?;
    let (automated, manual_amount, manual_mask) = match mode {
        0 => (false, cur.take_u64()?, cur.take_u32()?),
        1 => (true, 0, 0),
        _ => return Err(ProgramError::InvalidInstructionData),
    };
    cur.finish()?;

    let caller_addr = *require_signer(caller)?;
    let _ = require_signer(payer)?;
    require_all_distinct(&[protocol, sol_vault, miner, caller])?;
    require_distinct(miner, payer)?;
    require_distinct(sol_vault, payer)?;
    require_system_program(system_program)?;

    let plan = deploy_phase_prepare(
        program_id,
        protocol,
        sol_vault,
        miner,
        &caller_addr,
        automated,
        manual_amount,
        manual_mask,
    )?;

    let mut cum_masses = [0u64; NUM_SQUARES as usize];
    deploy_phase_update_protocol(program_id, protocol, &plan, &mut cum_masses)?;
    deploy_phase_update_miner_and_sol(
        program_id,
        sol_vault,
        miner,
        caller,
        payer,
        system_program,
        &plan,
        &cum_masses,
    )
}

// ---------------------------------------------------------------------------
// Ix 3: ConfigureAutomation
// ---------------------------------------------------------------------------

#[inline(never)]
pub(crate) fn ix_configure_automation(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [protocol, sol_vault, miner, authority, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let enabled = cur.take_bool()?;
    let params = if enabled {
        let executor = cur.take_address()?;
        let amount_per_square = cur.take_u64()?;
        let fee_per_deploy = cur.take_u64()?;
        let mask = cur.take_u32()?;
        let strategy = match cur.take_u8()? {
            0 => AutomationStrategy::Preferred,
            1 => AutomationStrategy::AllSquares,
            2 => AutomationStrategy::Random,
            _ => return Err(ProgramError::InvalidInstructionData),
        };
        let reload = cur.take_bool()?;
        let deposit_sol = cur.take_u64()?;
        let withdraw_sol = cur.take_u64()?;
        cur.finish()?;
        if amount_per_square < MIN_DEPLOY_SOL || (deposit_sol > 0 && withdraw_sol > 0) {
            return Err(OreError::InvalidConfig.into());
        }
        let (norm_mask, max_sq) = match strategy {
            AutomationStrategy::Preferred => {
                if mask == 0 || (mask & !ALL_SQUARES_MASK) != 0 {
                    return Err(OreError::InvalidSquareMask.into());
                }
                (mask, mask.count_ones())
            }
            AutomationStrategy::AllSquares => (ALL_SQUARES_MASK, u32::from(NUM_SQUARES)),
            AutomationStrategy::Random => {
                if !(1..=u32::from(NUM_SQUARES)).contains(&mask) {
                    return Err(OreError::InvalidSquareMask.into());
                }
                (mask, mask)
            }
        };
        // Reject configs whose per-round deploy math would overflow on execution.
        let _ = logic::plan_deploy_square(amount_per_square, 1, 1).map_err(map_logic_err)?;
        amount_per_square
            .checked_mul(u64::from(max_sq))
            .and_then(|v| v.checked_add(fee_per_deploy))
            .ok_or(OreError::InvalidConfig)?;
        Some((
            executor,
            amount_per_square,
            fee_per_deploy,
            norm_mask,
            strategy,
            reload,
            deposit_sol,
            withdraw_sol,
        ))
    } else {
        cur.finish()?;
        None
    };

    let authority_addr = *require_signer(authority)?;
    let _ = require_signer(payer)?;
    require_all_distinct(&[protocol, sol_vault, miner, authority])?;
    require_distinct(miner, payer)?;
    require_distinct(sol_vault, payer)?;
    require_system_program(system_program)?;

    let sol_vault_bump =
        pinocchio::account_readonly::<Protocol>(protocol, program_id).read(|p| {
            verify_protocol_pda(&p, protocol.address(), program_id)?;
            verify_sol_vault_pda(p.sol_vault_bump(), sol_vault, program_id)?;
            Ok(p.sol_vault_bump())
        })?;

    let miner_addr = *miner.address();
    let mut existing = None;
    let miner_op = pinocchio::account::<MinerAccount>(miner, program_id).authorize(|m| {
        verify_miner_pda(&m, &miner_addr, program_id)?;
        require_authority(m.authority(), &authority_addr)?;
        existing = m.automation()?;
        Ok(())
    })?;

    let (cur_balance, deposit_sol, withdraw_sol, next_cfg_template) = match params {
        Some((executor, amount_per_square, fee_per_deploy, mask, strategy, reload, dep, wdr)) => {
            let cur_bal = existing.map_or(0, |a| a.balance);
            (
                cur_bal,
                dep,
                wdr,
                Some(AutomationConfig {
                    executor,
                    balance: 0,
                    amount_per_square,
                    fee_per_deploy,
                    mask,
                    strategy,
                    reload,
                }),
            )
        }
        None => {
            let cur = existing.ok_or(OreError::AutomationNotConfigured)?;
            (cur.balance, 0, cur.balance, None)
        }
    };

    let next_balance = pinocchio::account::<Protocol>(protocol, program_id)
        .skip_auth()
        .edit(|mut p| {
            let ledger = read_ledger_mut(&mut p);
            let (next_ledger, next_bal) = logic::apply_automation_balance_delta(
                ledger,
                cur_balance,
                deposit_sol,
                withdraw_sol,
            )
            .map_err(map_logic_err)?;
            write_ledger(&mut p, next_ledger);
            Ok(next_bal)
        })?;

    let disabling = next_cfg_template.is_none();
    if let Some(mut cfg) = next_cfg_template {
        cfg.balance = next_balance;
        let grow_bytes = if existing.is_none() {
            AUTOMATION_GROW_BYTES
        } else {
            0
        };
        miner_op
            .grow(Grow::Spare {
                bytes: grow_bytes,
                payer: Payer::Signer {
                    payer,
                    system_program,
                },
            })?
            .edit(|mut m| {
                m.automation().set_some(cfg)?;
                Ok(())
            })?;
    } else {
        miner_op.edit(|mut m| {
            m.automation().set_none()?;
            Ok(())
        })?;
    }

    if deposit_sol > 0 {
        SystemTransfer {
            from: authority,
            to: sol_vault,
            lamports: deposit_sol,
        }
        .invoke()?;
    } else if withdraw_sol > 0 {
        transfer_sol_from_vault(sol_vault, authority, withdraw_sol, sol_vault_bump)?;
    }

    // Trim freed automation bytes AFTER any System CPI so direct lamport refund
    // on `miner -> authority` never precedes an inner CPI involving `authority`.
    if disabling {
        pinocchio::account::<MinerAccount>(miner, program_id)
            .skip_auth()
            .trim(RefundPolicy::IfRentExempt(authority))?;
    }
    Ok(())
}
