use crate::*;

#[inline(never)]
pub(crate) fn ix_init_margin_v1(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let subaccount_id = cur.take_u16()?;
    let initial_deposit = cur.take_u64()?;
    let label = cur.take_str_u16()?;
    cur.finish()?;
    if label.len() > MAX_LABEL_LEN {
        return Err(MarginError::LabelTooLong.into());
    }

    let (registry, margin, owner, payer, system_program, spl) = match (initial_deposit, accounts) {
        (0, [registry, margin, owner, payer, system_program]) => {
            (registry, margin, owner, payer, system_program, None)
        }
        (
            1..,
            [registry, margin, owner, payer, system_program, owner_quote_ata, quote_vault_ata, token_program],
        ) => (
            registry,
            margin,
            owner,
            payer,
            system_program,
            Some((owner_quote_ata, quote_vault_ata, token_program)),
        ),
        (0, _) => return Err(ProgramError::InvalidInstructionData),
        (1.., _) => return Err(ProgramError::NotEnoughAccountKeys),
    };

    let owner_addr = *require_signer(owner)?;
    let registry_addr = *registry.address();
    require_distinct(registry, margin)?;
    require_distinct(margin, owner)?;

    let (_, _, quote_cfg) = read_market_cfg(registry, program_id, QUOTE_MARKET_ID)?;
    let sub_le = subaccount_id.to_le_bytes();
    let bump = require_canonical_pda(
        margin,
        program_id,
        &[
            MARGIN_SEED,
            registry_addr.as_ref(),
            owner_addr.as_ref(),
            &sub_le,
        ],
    )?;

    let mut init_spots = [(QUOTE_MARKET_ID, SpotPos { balance: 0 })];
    let mut spot_len = 0usize;
    let mut new_net_opt = None;
    if let Some((ref owner_quote_ata, ref quote_vault_ata, ref token_program)) = spl {
        let (_, owner_bal) = verify_spot_cpi_accounts(
            &quote_cfg,
            &registry_addr,
            &owner_addr,
            owner_quote_ata,
            quote_vault_ata,
            token_program,
        )?;
        if owner_bal < initial_deposit {
            return Err(ProgramError::InsufficientFunds);
        }
        let (new_spot_bal, new_net) =
            logic::apply_deposit(0, quote_cfg.net_balance, initial_deposit)
                .map_err(map_logic_err)?;
        init_spots[0].1.balance = new_spot_bal;
        spot_len = 1;
        new_net_opt = Some(new_net);
    }

    let bump_slice = [bump];
    let margin_seeds: [&[u8]; 5] = [
        MARGIN_SEED,
        registry_addr.as_ref(),
        owner_addr.as_ref(),
        &sub_le,
        &bump_slice,
    ];
    pinocchio::create::<MarginAccountV1>(
        margin,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        0,
        StateAuth::PdaWithBump {
            seeds_with_bump: &margin_seeds,
        },
        MarginAccountV1Init {
            registry: registry_addr,
            owner: owner_addr,
            subaccount_id,
            bump,
            spots: &init_spots[..spot_len],
            perps: &[],
            label,
        },
    )?;

    if let (Some(new_net), Some((owner_quote_ata, quote_vault_ata, _))) = (new_net_opt, spl) {
        set_market_net_balance(registry, program_id, QUOTE_MARKET_ID, new_net)?;
        pinocchio::account::<MarketRegistry>(registry, program_id)
            .skip_auth()
            .cpi_locked(|_reg_view, _lock| {
                Transfer::new(owner_quote_ata, quote_vault_ata, owner, initial_deposit).invoke()
            })?;
    }
    Ok(())
}

/// Permissionless live same-PDA migration from `MarginAccountV1` to `MarginAccountV2`.
#[inline(never)]
pub(crate) fn ix_upgrade_v1_to_v2(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    cur.finish()?;
    let (margin, payer) = match accounts {
        [margin] => (margin, Payer::Prepaid),
        [margin, payer, system_program] => (
            margin,
            Payer::Signer {
                payer,
                system_program,
            },
        ),
        _ => return Err(ProgramError::NotEnoughAccountKeys),
    };

    let margin_addr = *margin.address();
    pinocchio::account_readonly::<MarginAccountV1>(margin, program_id).read(|v1| {
        let (reg, owner, sub_le) = (v1.registry(), v1.owner(), v1.subaccount_id().to_le_bytes());
        require_pda_address_with_bump(
            &margin_addr,
            program_id,
            &[MARGIN_SEED, reg.as_ref(), owner.as_ref(), &sub_le],
            v1.bump(),
        )
    })?;

    let _ = pinocchio::account::<MarginAccountV1>(margin, program_id)
        .skip_auth()
        .grow(Grow::Spare {
            bytes: V1_TO_V2_PREFIX_DELTA,
            payer,
        })?;

    let mut data = margin.try_borrow_mut()?;
    let _ = migrate_v1_to_v2_bytes(&mut data)?;
    Ok(())
}

#[inline(never)]
pub(crate) fn ix_init_margin(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let subaccount_id = cur.take_u16()?;
    let margin_mode = parse_margin_mode(&mut cur)?;
    let max_margin_ratio_bps = cur.take_u16()?;
    let label = cur.take_str_u16()?;
    cur.finish()?;

    if max_margin_ratio_bps > BPS_DENOM as u16 {
        return Err(MarginError::InvalidMarketParams.into());
    }
    if label.len() > MAX_LABEL_LEN {
        return Err(MarginError::LabelTooLong.into());
    }

    let (registry, margin, owner, payer) = match accounts {
        [registry, margin, owner, system_program] => {
            require_system_program(system_program)?;
            (registry, margin, owner, Payer::Prepaid)
        }
        [registry, margin, owner, payer, system_program] => (
            registry,
            margin,
            owner,
            Payer::Signer {
                payer,
                system_program,
            },
        ),
        _ => return Err(ProgramError::NotEnoughAccountKeys),
    };
    let owner_addr = *require_signer(owner)?;
    let registry_addr = *registry.address();
    require_distinct(registry, margin)?;
    require_distinct(margin, owner)?;
    verify_registry_and_mode(registry, margin_mode, program_id)?;

    let sub_le = subaccount_id.to_le_bytes();
    let bump = require_canonical_pda(
        margin,
        program_id,
        &[
            MARGIN_SEED,
            registry_addr.as_ref(),
            owner_addr.as_ref(),
            &sub_le,
        ],
    )?;
    let bump_slice = [bump];
    let margin_seeds: [&[u8]; 5] = [
        MARGIN_SEED,
        registry_addr.as_ref(),
        owner_addr.as_ref(),
        &sub_le,
        &bump_slice,
    ];
    pinocchio::create::<MarginAccountV2>(
        margin,
        program_id,
        payer,
        0,
        StateAuth::PdaWithBump {
            seeds_with_bump: &margin_seeds,
        },
        MarginAccountV2Init {
            registry: registry_addr,
            owner: owner_addr,
            subaccount_id,
            bump,
            margin_mode,
            max_margin_ratio_bps,
            reduce_only: false,
            liquidation_count: 0,
            spots: &[],
            perps: &[],
            label,
        },
    )
}

/// Unified SPL spot `Deposit` (`is_withdraw = false`) and `Withdraw` (`is_withdraw = true`).
///
/// Opens `MarketRegistry` once for preflight validation + health checks before any resize CPI,
/// commits state under CEI, executes the SPL transfer under `O(1)` `MarketRegistry::cpi_locked`,
/// and trims zeroed spot entries with `owner_refund` AFTER the CPI.
#[inline(never)]
pub(crate) fn spot_transfer_ix(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
    is_withdraw: bool,
) -> ProgramResult {
    let [registry, margin, owner, owner_ata, vault_ata, payer, system_program, token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let market_id = MarketId(cur.take_u16()?);
    let amount = cur.take_u64()?;
    cur.finish()?;
    if !is_withdraw && amount == 0 {
        return Err(MarginError::ZeroAmount.into());
    }

    let owner_addr = *require_signer(owner)?;
    let registry_addr = *registry.address();
    let margin_addr = *margin.address();
    require_distinct(registry, margin)?;

    let (admin_addr, reg_bump, new_bal, new_net, need_bytes) = pinocchio::account_readonly::<
        MarketRegistry,
    >(registry, program_id)
    .read(|reg| {
        verify_registry_pda(&reg, &registry_addr, None, program_id)?;
        let markets = reg.markets()?;
        let cfg = markets
            .get(&market_id)?
            .ok_or(MarginError::MarketNotFound)?;
        let (vault_bal, owner_bal) = verify_spot_cpi_accounts(
            &cfg,
            &registry_addr,
            &owner_addr,
            owner_ata,
            vault_ata,
            token_program,
        )?;
        if is_withdraw {
            if vault_bal < amount {
                return Err(MarginError::InsufficientVaultLiquidity.into());
            }
        } else if owner_bal < amount {
            return Err(ProgramError::InsufficientFunds);
        }

        let (nb, nn, bytes) = pinocchio::account_readonly::<MarginAccountV2>(margin, program_id)
            .read(|m| {
                verify_margin_v2_pda(
                    &m,
                    &margin_addr,
                    Some(&registry_addr),
                    Some(&owner_addr),
                    program_id,
                )?;
                check_mode_allows_market(m.margin_mode()?, market_id)?;
                let (old_spot, bytes) = match m.spots()?.get(&market_id)? {
                    Some(s) => (s.balance, 0u32),
                    None => (0, SPOT_ENTRY_BYTES),
                };
                let (nb, nn) = if is_withdraw {
                    logic::apply_withdraw(old_spot, cfg.net_balance, amount, m.reduce_only()?)
                        .map_err(map_logic_err)?
                } else {
                    logic::apply_deposit(old_spot, cfg.net_balance, amount)
                        .map_err(map_logic_err)?
                };
                if is_withdraw {
                    let (spots, perps) = (m.spots()?, m.perps()?);
                    let health =
                        eval_margin_health(&spots, &perps, &markets, Some((market_id, nb)), None)?;
                    check_healthy_with_cap(health, m.max_margin_ratio_bps())?;
                }
                Ok((nb, nn, if nb == 0 { 0 } else { bytes }))
            })?;
        Ok((reg.admin(), reg.bump(), nb, nn, bytes))
    })?;

    grow_v2_if_needed(
        margin,
        program_id,
        need_bytes,
        Payer::Signer {
            payer,
            system_program,
        },
    )?;

    pinocchio::account::<MarginAccountV2>(margin, program_id)
        .skip_auth()
        .edit(|mut m| set_spot_balance(&mut m, market_id, new_bal))?;
    set_market_net_balance(registry, program_id, market_id, new_net)?;

    if is_withdraw {
        let bump_slice = [reg_bump];
        let seeds = [
            Seed::from(REGISTRY_SEED),
            Seed::from(admin_addr.as_ref()),
            Seed::from(&bump_slice),
        ];
        let signer = Signer::from(&seeds);
        pinocchio::account::<MarketRegistry>(registry, program_id)
            .skip_auth()
            .cpi_locked(|reg_view, _lock| {
                Transfer::new(vault_ata, owner_ata, reg_view, amount).invoke_signed(&[signer])
            })?;
    } else {
        pinocchio::account::<MarketRegistry>(registry, program_id)
            .skip_auth()
            .cpi_locked(|_reg_view, _lock| {
                Transfer::new(owner_ata, vault_ata, owner, amount).invoke()
            })?;
    }
    let _ = pinocchio::account::<MarginAccountV2>(margin, program_id)
        .skip_auth()
        .trim(owner_refund(owner))?;
    Ok(())
}
#[inline(never)]
pub(crate) fn ix_update_config(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [registry, margin, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let margin_mode = parse_margin_mode(&mut cur)?;
    let max_margin_ratio_bps = cur.take_u16()?;
    let reduce_only = cur.take_bool()?;
    let label = cur.take_str_u16()?;
    cur.finish()?;
    if max_margin_ratio_bps > BPS_DENOM as u16 {
        return Err(MarginError::InvalidMarketParams.into());
    }
    if label.len() > MAX_LABEL_LEN {
        return Err(MarginError::LabelTooLong.into());
    }

    let owner_addr = *require_signer(owner)?;
    let registry_addr = *registry.address();
    let margin_addr = *margin.address();
    require_distinct(registry, margin)?;
    require_distinct(margin, owner)?;
    verify_registry_and_mode(registry, margin_mode, program_id)?;

    let extra_label_bytes = pinocchio::account_readonly::<MarginAccountV2>(margin, program_id)
        .read(|m| {
            verify_margin_v2_pda(
                &m,
                &margin_addr,
                Some(&registry_addr),
                Some(&owner_addr),
                program_id,
            )?;
            if let MarginMode::Isolated { market } = margin_mode {
                for item in m.spots()?.iter()? {
                    let (mid, _) = item?;
                    if mid != QUOTE_MARKET_ID && mid != market {
                        return Err(MarginError::IsolatedModeViolation.into());
                    }
                }
                for item in m.perps()?.iter()? {
                    let (mid, _) = item?;
                    if mid != market {
                        return Err(MarginError::IsolatedModeViolation.into());
                    }
                }
            }
            Ok(label.len().saturating_sub(m.label()?.len()) as u32)
        })?;

    grow_v2_if_needed(
        margin,
        program_id,
        extra_label_bytes,
        Payer::Signer {
            payer,
            system_program,
        },
    )?;
    pinocchio::account::<MarginAccountV2>(margin, program_id)
        .skip_auth()
        .edit_and_trim(owner_refund(owner), |mut m| {
            m.set_margin_mode(margin_mode);
            m.set_max_margin_ratio_bps(max_margin_ratio_bps);
            m.set_reduce_only(reduce_only);
            m.label().set(label)?;
            Ok(())
        })
}

#[inline(never)]
pub(crate) fn ix_close_margin(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [margin, owner, destination] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let owner_addr = *require_signer(owner)?;
    let margin_addr = *margin.address();
    require_distinct(margin, owner)?;
    require_distinct(margin, destination)?;

    pinocchio::account::<MarginAccountV2>(margin, program_id)
        .authorize(|m| {
            verify_margin_v2_pda(&m, &margin_addr, None, Some(&owner_addr), program_id)?;
            if !m.spots()?.is_empty()? || !m.perps()?.is_empty()? {
                return Err(MarginError::AccountNotEmpty.into());
            }
            Ok(())
        })?
        .close(destination)
}
