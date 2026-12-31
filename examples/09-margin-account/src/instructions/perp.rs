use crate::*;

#[inline(never)]
fn read_trade_party(
    margin: &AccountView,
    registry_addr: &Address,
    owner_addr: &Address,
    market_id: MarketId,
    cum_funding_e6: i64,
    program_id: &Address,
) -> Result<(PerpState, bool, bool, u16), ProgramError> {
    let margin_addr = *margin.address();
    pinocchio::read::<MarginAccountV2, _>(margin, program_id, |m| {
        verify_margin_v2_pda(
            &m,
            &margin_addr,
            Some(registry_addr),
            Some(owner_addr),
            program_id,
        )?;
        check_mode_allows_market(m.margin_mode()?, market_id)?;
        let (raw, is_new) = match m.perps()?.get(&market_id)? {
            Some(p) => (to_perp_state(p), false),
            None => (
                PerpState {
                    base_size: 0,
                    quote_entry_e6: 0,
                    last_cum_funding_e6: cum_funding_e6,
                },
                true,
            ),
        };
        Ok((raw, is_new, m.reduce_only()?, m.max_margin_ratio_bps()))
    })
}

#[inline(never)]
fn preflight_trade_party_health(
    markets: &MapRef<'_, MarketId, MarketConfig>,
    margin: &AccountView,
    market_id: MarketId,
    old_base: i64,
    next_pos: PerpState,
    cap: u16,
    program_id: &Address,
) -> ProgramResult {
    pinocchio::read::<MarginAccountV2, _>(margin, program_id, |m| {
        let (spots, perps) = (m.spots()?, m.perps()?);
        let old_h = eval_margin_health(&spots, &perps, markets, None, None)?;
        let new_h = eval_margin_health(
            &spots,
            &perps,
            markets,
            None,
            Some((market_id, from_perp_state(next_pos))),
        )?;
        if logic::is_risk_reducing_trade_allowed(old_h, new_h, old_base, next_pos.base_size, cap) {
            return Ok(());
        }
        check_healthy_with_cap(new_h, cap)
    })
}

#[inline(never)]
pub(crate) fn ix_trade_perp(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [registry, long_margin, short_margin, long_owner, short_owner, payer, system_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let market_id = MarketId(cur.take::<u16>()?);
    let base_qty = cur.take::<u64>()?;
    let trade_price_e6 = cur.take::<u64>()?;
    cur.finish()?;
    if market_id == QUOTE_MARKET_ID {
        return Err(MarginError::PerpDisabled.into());
    }

    let long_owner_addr = *require_signer(long_owner)?;
    let short_owner_addr = *require_signer(short_owner)?;
    let registry_addr = *registry.address();
    let long_addr = *long_margin.address();
    let short_addr = *short_margin.address();
    require_distinct(&[registry.address(), &long_addr, &short_addr])?;

    // Single MarketRegistry read: validate config, funding, trade math, reduce_only,
    // oracle band, and health for both parties BEFORE any resize CPI.
    let (next_long, next_short, long_is_new, short_is_new) =
        pinocchio::read::<MarketRegistry, _>(registry, program_id, |reg| {
            verify_registry_pda(&reg, &registry_addr, None, program_id)?;
            let markets = reg.markets()?;
            let cfg = markets
                .get(&market_id)?
                .ok_or(MarginError::MarketNotFound)?;
            if cfg.is_paused() {
                return Err(MarginError::MarketPaused.into());
            }
            if !cfg.perp_enabled() {
                return Err(MarginError::PerpDisabled.into());
            }

            let (long_raw, long_is_new, long_ro, long_cap) = read_trade_party(
                long_margin,
                &registry_addr,
                &long_owner_addr,
                market_id,
                cfg.cum_funding_e6,
                program_id,
            )?;
            let (short_raw, short_is_new, short_ro, short_cap) = read_trade_party(
                short_margin,
                &registry_addr,
                &short_owner_addr,
                market_id,
                cfg.cum_funding_e6,
                program_id,
            )?;
            let long_f =
                logic::settle_perp_funding(long_raw, cfg.cum_funding_e6).map_err(map_logic_err)?;
            let short_f =
                logic::settle_perp_funding(short_raw, cfg.cum_funding_e6).map_err(map_logic_err)?;
            let (next_long, next_short) = logic::apply_trade_perp_pair(
                long_f,
                short_f,
                base_qty,
                trade_price_e6,
                cfg.price_e6,
                long_ro,
                short_ro,
            )
            .map_err(map_logic_err)?;

            preflight_trade_party_health(
                &markets,
                long_margin,
                market_id,
                long_raw.base_size,
                next_long,
                long_cap,
                program_id,
            )?;
            preflight_trade_party_health(
                &markets,
                short_margin,
                market_id,
                short_raw.base_size,
                next_short,
                short_cap,
                program_id,
            )?;
            Ok((next_long, next_short, long_is_new, short_is_new))
        })?;

    require_writable(long_margin)?;
    require_writable(short_margin)?;
    let signer_payer = Payer::Signer {
        payer,
        system_program,
    };
    let long_grow = long_is_new && !(next_long.base_size == 0 && next_long.quote_entry_e6 == 0);
    let short_grow = short_is_new && !(next_short.base_size == 0 && next_short.quote_entry_e6 == 0);

    {
        let mut long_h = pinocchio::open::<MarginAccountV2>(long_margin, program_id, |m| {
            verify_margin_v2_pda(
                &m,
                &long_addr,
                Some(&registry_addr),
                Some(&long_owner_addr),
                program_id,
            )
        })?;
        if long_grow {
            long_h.edit_grow(signer_payer, |mut long| {
                set_perp_state(&mut long, market_id, next_long)
            })?;
        } else {
            long_h.edit(|mut long| set_perp_state(&mut long, market_id, next_long))?;
        }
        let _ = long_h.trim(None)?;
    }

    let mut short_h = pinocchio::open::<MarginAccountV2>(short_margin, program_id, |m| {
        verify_margin_v2_pda(
            &m,
            &short_addr,
            Some(&registry_addr),
            Some(&short_owner_addr),
            program_id,
        )
    })?;
    if short_grow {
        short_h.edit_grow(signer_payer, |mut short| {
            set_perp_state(&mut short, market_id, next_short)
        })?;
    } else {
        short_h.edit(|mut short| set_perp_state(&mut short, market_id, next_short))?;
    }
    let _ = short_h.trim(None)?;
    Ok(())
}

#[inline(never)]
fn read_settle_party(
    margin: &AccountView,
    registry_addr: &Address,
    market_id: MarketId,
    markets: Option<&MapRef<'_, MarketId, MarketConfig>>,
    program_id: &Address,
) -> Result<(PerpState, i64, bool, i128), ProgramError> {
    let margin_addr = *margin.address();
    pinocchio::read::<MarginAccountV2, _>(margin, program_id, |m| {
        verify_margin_v2_pda(&m, &margin_addr, Some(registry_addr), None, program_id)?;
        let (spots, perps) = (m.spots()?, m.perps()?);
        let perp = perps
            .get(&market_id)?
            .map(to_perp_state)
            .ok_or(MarginError::NothingToSettle)?;
        let (q_bal, q_is_new) = match spots.get(&QUOTE_MARKET_ID)? {
            Some(s) => (s.balance, false),
            None => (0, true),
        };
        let spot_maint = match markets {
            Some(mkts) => eval_spot_maint_e6(&spots, mkts)?,
            None => 0,
        };
        Ok((perp, q_bal, q_is_new, spot_maint))
    })
}

/// Flat-perp settlement (`base_size == 0 && quote_entry_e6 != 0`) against the protocol quote
/// surplus (`quote_vault_ata.amount - quote_cfg.net_balance`).
///
/// - **Flat negative perps (`quote_entry_e6 < 0`, permissionless):** any signer may realize
///   up to `min(loss, spot_maint, quote_net_balance)` into `spots[QUOTE]` and real protocol
///   surplus regardless of `maint_health_e6` (leaves `init`/`maint`/`equity` invariant, matches
///   permissionless bilateral `SettlePnl`, avoids maintenance-buffer deadlocks, rejects bankrupt
///   `spot_maint <= 0` with `NothingToSettle`, and trims without refund when `caller != owner`).
/// - **Flat positive perps (`quote_entry_e6 > 0`, owner-only):** claims up to `surplus`
///   enforcing `paid >= min_payout`, runs `check_healthy_with_cap` on any write-off (`paid < claim`),
///   and refunds shrink rent to `owner`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn ix_settle_flat_perp(
    program_id: &Address,
    registry: &mut AccountView,
    margin: &mut AccountView,
    caller: &mut AccountView,
    quote_vault_ata: &AccountView,
    market_id: MarketId,
    amount_arg: u64,
    payer: Payer<'_>,
) -> ProgramResult {
    let caller_addr = *require_signer(caller)?;
    let registry_addr = *registry.address();
    let margin_addr = *margin.address();
    require_distinct(&[registry.address(), margin.address(), caller.address()])?;
    require_distinct(&[registry.address(), quote_vault_ata.address()])?;

    let (is_owner, next_perp, next_q, old_net, next_net, old_surplus, next_surplus, needs_grow) =
        pinocchio::read::<MarketRegistry, _>(registry, program_id, |reg| {
            verify_registry_pda(&reg, &registry_addr, None, program_id)?;
            let markets = reg.markets()?;
            let cfg = markets
                .get(&market_id)?
                .ok_or(MarginError::MarketNotFound)?;
            let quote_cfg = markets
                .get(&QUOTE_MARKET_ID)?
                .ok_or(MarginError::MarketNotFound)?;
            if cfg.is_paused() || quote_cfg.is_paused() {
                return Err(MarginError::MarketPaused.into());
            }
            if !cfg.perp_enabled() {
                return Err(MarginError::PerpDisabled.into());
            }
            let vault_bal = require_vault_ata(
                quote_vault_ata,
                &quote_cfg.mint,
                &registry_addr,
                quote_cfg.vault_bump,
            )?;
            if vault_bal < quote_cfg.net_balance {
                return Err(MarginError::InsufficientVaultLiquidity.into());
            }

            pinocchio::read::<MarginAccountV2, _>(margin, program_id, |m| {
                verify_margin_v2_pda(&m, &margin_addr, Some(&registry_addr), None, program_id)?;
                let is_owner = m.owner() == caller_addr;
                let (spots, perps) = (m.spots()?, m.perps()?);
                let perp = perps
                    .get(&market_id)?
                    .map(to_perp_state)
                    .ok_or(MarginError::NothingToSettle)?;
                if perp.base_size != 0 || perp.quote_entry_e6 == 0 {
                    return Err(MarginError::NothingToSettle.into());
                }

                let old_q_opt = spots.get(&QUOTE_MARKET_ID)?;
                let old_q = old_q_opt.map_or(0, |s| s.balance);

                let backing_opt = if perp.quote_entry_e6 < 0 {
                    Some(eval_spot_maint_e6(&spots, &markets)?)
                } else {
                    if !is_owner {
                        return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
                    }
                    None
                };

                let (next_perp, next_q, next_net, next_surplus, paid) =
                    logic::apply_flat_perp_self_settle(
                        perp,
                        old_q,
                        quote_cfg.net_balance,
                        vault_bal,
                        cfg.perp_surplus_e6,
                        amount_arg,
                        backing_opt,
                    )
                    .map_err(map_logic_err)?;

                if perp.quote_entry_e6 > 0 && paid < (perp.quote_entry_e6 as u64) {
                    let health = eval_margin_health(
                        &spots,
                        &perps,
                        &markets,
                        Some((QUOTE_MARKET_ID, next_q)),
                        Some((market_id, from_perp_state(next_perp))),
                    )?;
                    check_healthy_with_cap(health, m.max_margin_ratio_bps())?;
                }

                // Removing a cleared 26 B flat perp frees >= 10 B before inserting `spots[QUOTE]`;
                // only partial realization keeping `perps[market_id]` needs 10 B when `QUOTE` is absent.
                let needs_grow =
                    next_perp.quote_entry_e6 != 0 && old_q_opt.is_none() && next_q != 0;
                Ok((
                    is_owner,
                    next_perp,
                    next_q,
                    quote_cfg.net_balance,
                    next_net,
                    cfg.perp_surplus_e6,
                    next_surplus,
                    needs_grow,
                ))
            })
        })?;

    let update_reg = next_net != old_net || next_surplus != old_surplus;
    if update_reg {
        require_writable(registry)?;
    }

    {
        let mut margin_h = pinocchio::open::<MarginAccountV2>(margin, program_id, |m| {
            verify_margin_v2_pda(&m, &margin_addr, Some(&registry_addr), None, program_id)
        })?;
        let apply = |mut m: MarginAccountV2Mut<'_>| -> ProgramResult {
            // Update/remove the 26 B flat perp first so inserting a 10 B quote slot reuses freed bytes.
            set_perp_state(&mut m, market_id, next_perp)?;
            set_spot_balance(&mut m, QUOTE_MARKET_ID, next_q)
        };
        if needs_grow {
            margin_h.edit_grow(payer, apply)?;
        } else {
            margin_h.edit(apply)?;
        }
        let refund = if is_owner && caller.is_writable() {
            Some(caller)
        } else {
            None
        };
        let _ = margin_h.trim(refund)?;
    }

    if update_reg {
        let mut reg_h = pinocchio::open::<MarketRegistry>(registry, program_id, |reg| {
            verify_registry_pda(&reg, &registry_addr, None, program_id)
        })?;
        reg_h.edit(|mut reg| {
            let mut q_cfg = reg
                .markets()
                .get(&QUOTE_MARKET_ID)?
                .ok_or(MarginError::MarketNotFound)?;
            q_cfg.net_balance = next_net;
            let _ = reg.markets().upsert(&QUOTE_MARKET_ID, q_cfg)?;
            let mut m_cfg = reg
                .markets()
                .get(&market_id)?
                .ok_or(MarginError::MarketNotFound)?;
            m_cfg.perp_surplus_e6 = next_surplus;
            let _ = reg.markets().upsert(&market_id, m_cfg)?;
            Ok(())
        })?;
    }
    Ok(())
}

/// Permissionless Drift-style perp PnL settlement bounded by `loser`'s maintenance-weighted
/// spot collateral backing (3/5 accounts), OR flat-perp settlement against protocol quote
/// surplus (4/6 accounts: permissionless for flat negative perps bounded by `spot_maint`,
/// owner-only for flat positive perps with `min_payout` guard).
#[inline(never)]
pub(crate) fn ix_settle_pnl(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let market_id = MarketId(cur.take::<u16>()?);
    let amount_arg = cur.take::<u64>()?;
    cur.finish()?;

    let (registry, loser_margin, winner_margin, payer) = match accounts {
        [registry, loser, winner] => (registry, loser, winner, Payer::Prepaid),
        [registry, margin, caller, quote_vault_ata] => {
            return ix_settle_flat_perp(
                program_id,
                registry,
                margin,
                caller,
                quote_vault_ata,
                market_id,
                amount_arg,
                Payer::Prepaid,
            );
        }
        [registry, loser, winner, payer, system_program] => (
            registry,
            loser,
            winner,
            Payer::Signer {
                payer,
                system_program,
            },
        ),
        [registry, margin, caller, quote_vault_ata, payer, system_program] => {
            require_program(system_program, &pinocchio_system::ID)?;
            return ix_settle_flat_perp(
                program_id,
                registry,
                margin,
                caller,
                quote_vault_ata,
                market_id,
                amount_arg,
                Payer::Signer {
                    payer,
                    system_program,
                },
            );
        }
        _ => return Err(ProgramError::NotEnoughAccountKeys),
    };
    let max_amount = amount_arg;
    let registry_addr = *registry.address();
    let loser_addr = *loser_margin.address();
    let winner_addr = *winner_margin.address();
    require_distinct(&[registry.address(), &loser_addr, &winner_addr])?;

    // Single MarketRegistry read: validate exact mark-to-market settlement & backing BEFORE grow.
    let (next_l, next_w, next_lq, next_wq, loser_q_new, winner_q_new) =
        pinocchio::read::<MarketRegistry, _>(registry, program_id, |reg| {
            verify_registry_pda(&reg, &registry_addr, None, program_id)?;
            let markets = reg.markets()?;
            let cfg = markets
                .get(&market_id)?
                .ok_or(MarginError::MarketNotFound)?;
            let quote_cfg = markets
                .get(&QUOTE_MARKET_ID)?
                .ok_or(MarginError::MarketNotFound)?;
            if cfg.is_paused() || quote_cfg.is_paused() {
                return Err(MarginError::MarketPaused.into());
            }
            if !cfg.perp_enabled() {
                return Err(MarginError::PerpDisabled.into());
            }

            let (loser_perp, loser_q, loser_q_new, loser_backing_e6) = read_settle_party(
                loser_margin,
                &registry_addr,
                market_id,
                Some(&markets),
                program_id,
            )?;
            let (winner_perp, winner_q, winner_q_new, _) =
                read_settle_party(winner_margin, &registry_addr, market_id, None, program_id)?;

            let (next_l, next_w, next_lq, next_wq, _settled) = logic::apply_settle_pnl_pair(
                loser_perp,
                winner_perp,
                loser_q,
                winner_q,
                loser_backing_e6,
                cfg.price_e6,
                cfg.cum_funding_e6,
                max_amount,
            )
            .map_err(map_logic_err)?;
            Ok((next_l, next_w, next_lq, next_wq, loser_q_new, winner_q_new))
        })?;

    require_writable(loser_margin)?;
    require_writable(winner_margin)?;
    // Removing a flattened perp frees 26 B (> 10 B quote slot) before inserting `spots[QUOTE]`.
    let loser_flat = next_l.base_size == 0 && next_l.quote_entry_e6 == 0;
    let winner_flat = next_w.base_size == 0 && next_w.quote_entry_e6 == 0;
    let loser_grow = loser_q_new && next_lq != 0 && !loser_flat;
    let winner_grow = winner_q_new && next_wq != 0 && !winner_flat;

    {
        let mut loser_h = pinocchio::open::<MarginAccountV2>(loser_margin, program_id, |m| {
            verify_margin_v2_pda(&m, &loser_addr, Some(&registry_addr), None, program_id)
        })?;
        let apply_loser = |mut loser: MarginAccountV2Mut<'_>| -> ProgramResult {
            set_perp_state(&mut loser, market_id, next_l)?;
            set_spot_balance(&mut loser, QUOTE_MARKET_ID, next_lq)
        };
        if loser_grow {
            loser_h.edit_grow(payer, apply_loser)?;
        } else {
            loser_h.edit(apply_loser)?;
        }
        let _ = loser_h.trim(None)?;
    }

    let mut winner_h = pinocchio::open::<MarginAccountV2>(winner_margin, program_id, |m| {
        verify_margin_v2_pda(&m, &winner_addr, Some(&registry_addr), None, program_id)
    })?;
    let apply_winner = |mut winner: MarginAccountV2Mut<'_>| -> ProgramResult {
        set_perp_state(&mut winner, market_id, next_w)?;
        set_spot_balance(&mut winner, QUOTE_MARKET_ID, next_wq)
    };
    if winner_grow {
        winner_h.edit_grow(payer, apply_winner)?;
    } else {
        winner_h.edit(apply_winner)?;
    }
    let _ = winner_h.trim(None)?;
    Ok(())
}
