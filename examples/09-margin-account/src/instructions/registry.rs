use crate::*;

#[inline(never)]
pub(crate) fn ix_init_registry(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [registry, quote_vault_ata, quote_mint, admin, payer, system_program, token_program, ata_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let admin_addr = *require_signer(admin)?;
    let quote_mint_addr = *quote_mint.address();
    require_distinct(&[registry.address(), admin.address()])?;

    let reg_seeds: [&[u8]; 2] = [REGISTRY_SEED, admin_addr.as_ref()];
    let bump = require_canonical_pda(registry.address(), program_id, &reg_seeds)?;
    let quote_ata_bump = create_and_verify_vault_ata(
        registry,
        quote_vault_ata,
        quote_mint,
        payer,
        system_program,
        token_program,
        ata_program,
    )?;

    let quote_cfg = MarketConfig {
        mint: quote_mint_addr,
        price_e6: PRICE_SCALE,
        cum_funding_e6: 0,
        net_balance: 0,
        perp_surplus_e6: 0,
        init_asset_weight_bps: BPS_DENOM as u16,
        maint_asset_weight_bps: BPS_DENOM as u16,
        init_liab_weight_bps: BPS_DENOM as u16,
        maint_liab_weight_bps: BPS_DENOM as u16,
        liq_bonus_bps: 0,
        vault_bump: quote_ata_bump,
        flags: FLAG_SPOT,
    };
    let _reg_h = pinocchio::create::<MarketRegistry>(
        registry,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        INITIAL_REGISTRY_SPARE,
        Some(&reg_seeds),
        MarketRegistryInit {
            admin: admin_addr,
            quote_mint: quote_mint_addr,
            bump,
            markets: &[(QUOTE_MARKET_ID, quote_cfg)],
        },
    )?;
    Ok(())
}

#[inline(never)]
pub(crate) fn ix_upsert_market(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let market_id = MarketId(cur.take::<u16>()?);
    let mint_addr = cur.take::<Address>()?;
    let price_e6 = cur.take::<u64>()?;
    let cum_funding_e6 = cur.take::<i64>()?;
    let params = MarketParams {
        price_e6,
        init_asset_weight_bps: cur.take::<u16>()?,
        maint_asset_weight_bps: cur.take::<u16>()?,
        init_liab_weight_bps: cur.take::<u16>()?,
        maint_liab_weight_bps: cur.take::<u16>()?,
        liq_bonus_bps: cur.take::<u16>()?,
    };
    let flags = cur.take::<u8>()?;
    cur.finish()?;

    if (flags & !VALID_MARKET_FLAGS) != 0 || (flags & (FLAG_SPOT | FLAG_PERP)) == 0 {
        return Err(MarginError::InvalidMarketParams.into());
    }
    let want_spot = (flags & FLAG_SPOT) != 0;
    let want_perp = (flags & FLAG_PERP) != 0;
    if market_id == QUOTE_MARKET_ID {
        logic::validate_quote_market(params).map_err(map_logic_err)?;
        if !want_spot || want_perp || cum_funding_e6 != 0 {
            return Err(MarginError::InvalidQuoteMarket.into());
        }
    } else if want_perp {
        logic::validate_perp_market_params(params).map_err(map_logic_err)?;
    } else {
        logic::validate_market_params(params).map_err(map_logic_err)?;
    }
    logic::validate_cum_funding(cum_funding_e6).map_err(map_logic_err)?;

    let (registry, admin, payer, system_program, spot_extra) = match accounts {
        [registry, admin, payer, system_program] => (registry, admin, payer, system_program, None),
        [registry, admin, payer, system_program, vault_ata, mint_acc, token_program, ata_program] => {
            (
                registry,
                admin,
                payer,
                system_program,
                Some((vault_ata, mint_acc, token_program, ata_program)),
            )
        }
        _ => return Err(ProgramError::InvalidInstructionData),
    };
    let admin_addr = *require_signer(admin)?;
    let registry_addr = *registry.address();
    require_distinct(&[registry.address(), admin.address()])?;

    let mut reg_h = pinocchio::open::<MarketRegistry>(registry, program_id, |reg| {
        verify_registry_pda(&reg, &registry_addr, Some(&admin_addr), program_id)
    })?;

    let existing = reg_h.read(|reg| {
        let markets = reg.markets()?;
        let prev = markets.get(&market_id)?;
        if prev.is_none() && want_spot {
            for item in markets.iter()? {
                let (_, m) = item?;
                if m.spot_enabled() && m.mint == mint_addr {
                    return Err(MarginError::InvalidMarketParams.into());
                }
            }
        }
        Ok(prev)
    })?;

    let (net_balance, perp_surplus_e6, vault_bump, needs_grow) = match existing {
        Some(prev) => {
            if spot_extra.is_some() {
                return Err(ProgramError::InvalidInstructionData);
            }
            // Mint, spot capability, and once-enabled perp capability are immutable.
            if prev.mint != mint_addr
                || want_spot != prev.spot_enabled()
                || (prev.perp_enabled() && !want_perp)
            {
                return Err(MarginError::MarketImmutable.into());
            }
            // Bound single-tick funding jump by current oracle price.
            logic::validate_funding_step(prev.cum_funding_e6, cum_funding_e6, price_e6)
                .map_err(map_logic_err)?;
            (
                prev.net_balance,
                prev.perp_surplus_e6,
                prev.vault_bump,
                false,
            )
        }
        None => {
            let vb = if want_spot {
                let Some((vault_ata, mint_acc, token_program, ata_program)) = spot_extra else {
                    return Err(ProgramError::NotEnoughAccountKeys);
                };
                if *mint_acc.address() != mint_addr {
                    return Err(ProgramError::IllegalOwner);
                }
                pinocchio::cpi_locked(&mut reg_h, |[reg_view]| {
                    create_and_verify_vault_ata(
                        reg_view,
                        vault_ata,
                        mint_acc,
                        payer,
                        system_program,
                        token_program,
                        ata_program,
                    )
                })?
            } else {
                if spot_extra.is_some() {
                    return Err(ProgramError::InvalidInstructionData);
                }
                if mint_addr != Address::default() {
                    return Err(MarginError::InvalidMarketParams.into());
                }
                0
            };
            (0, 0, vb, true)
        }
    };

    let cfg = MarketConfig {
        mint: mint_addr,
        price_e6,
        cum_funding_e6,
        net_balance,
        perp_surplus_e6,
        init_asset_weight_bps: params.init_asset_weight_bps,
        maint_asset_weight_bps: params.maint_asset_weight_bps,
        init_liab_weight_bps: params.init_liab_weight_bps,
        maint_liab_weight_bps: params.maint_liab_weight_bps,
        liq_bonus_bps: params.liq_bonus_bps,
        vault_bump,
        flags,
    };

    if needs_grow {
        reg_h.edit_grow(
            Payer::Signer {
                payer,
                system_program,
            },
            |mut reg| {
                let _ = reg.markets().upsert(&market_id, cfg)?;
                Ok(())
            },
        )
    } else {
        reg_h.edit(|mut reg| {
            let _ = reg.markets().upsert(&market_id, cfg)?;
            Ok(())
        })
    }
}
