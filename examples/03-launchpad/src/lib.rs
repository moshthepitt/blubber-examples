//! Bonding-curve token launchpad built with Pinocchio and Blubber v0.5.
//!
//! Stores curve reserves, metadata (`Str`), tags (`List<Str>`), fee splits
//! (`List<FeeShare>`), presale caps (`Map<Address, u64>`) and graduation state
//! (`GraduationTarget`) in one account. Reserves sit in the fixed part of the
//! account so swaps touch no heap and RPC clients can stream prices with
//! `dataSlice`.

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{
    Curve, CurveEdit, CurveInit, CurveRef, CurveView, FeeShare, GlobalConfig, GlobalConfigEdit,
    GlobalConfigInit, GlobalConfigView, GraduationTarget, GraduationTargetInit,
    GraduationTargetRef,
};

use blubber::pinocchio::{self, Grow, Payer};
use blubber::pinocchio_sdk::{
    error::ProgramError,
    sysvars::{clock::Clock, rent::Rent, Sysvar},
    AccountView, Address, ProgramResult,
};
use blubber::{ErrorKind, FixedOption};
use pinocchio_guard::{
    require_authority, require_canonical_pda, require_distinct, require_eof,
    require_pda_address_with_bump, require_program, require_signer, take_address, take_bool,
    take_str, take_u16, take_u64, take_u8,
};
use pinocchio_system::instructions::Transfer;

use logic::CurveMathError;

pub const GLOBAL_SEED: &[u8] = b"global";
pub const CURVE_SEED: &[u8] = b"curve";
pub const SOL_VAULT_SEED: &[u8] = b"sol_vault";

#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::program_entrypoint!(process_instruction, 8);
#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::no_allocator!();
#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::nostd_panic_handler!();

/// Program custom error codes (disjoint from Blubber's `0xB101..=0xB122`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchpadError {
    Paused = 0x3001,
    CurveComplete = 0x3002,
    CurveNotReady = 0x3003,
    ZeroAmount = 0x3004,
    InvalidFeeBps = 0x3005,
    InsufficientLiquidity = 0x3006,
    SlippageExceeded = 0x3007,
    PresaleCapExceeded = 0x3008,
    AlreadyGraduated = 0x3009,
}

impl From<LaunchpadError> for ProgramError {
    fn from(err: LaunchpadError) -> Self {
        ProgramError::Custom(err as u32)
    }
}

fn map_math_err(err: CurveMathError) -> blubber::Error {
    match err {
        CurveMathError::ZeroAmount => ProgramError::from(LaunchpadError::ZeroAmount).into(),
        CurveMathError::InvalidFeeBps => ProgramError::from(LaunchpadError::InvalidFeeBps).into(),
        CurveMathError::InsufficientLiquidity => {
            ProgramError::from(LaunchpadError::InsufficientLiquidity).into()
        }
        CurveMathError::SlippageExceeded => {
            ProgramError::from(LaunchpadError::SlippageExceeded).into()
        }
        CurveMathError::Overflow => ErrorKind::ArithmeticOverflow.into(),
    }
}

/// Entrypoint handling six instructions:
/// - `0`: `InitGlobal`
/// - `1`: `LaunchCurve`
/// - `2`: `SetPresaleCap`
/// - `3`: `Buy` (in-place reserve update, SOL transfer and protocol fee)
/// - `4`: `UpdateMetadata` (updates `uri` in place and optionally pushes a tag)
/// - `5`: `Graduate` (sets `GraduationTarget`, clears presale allowlist and shrinks the account)
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let (&opcode, payload) = data
        .split_first()
        .ok_or(ProgramError::InvalidInstructionData)?;
    match opcode {
        0 => ix_init_global(program_id, accounts, payload),
        1 => ix_launch_curve(program_id, accounts, payload),
        2 => ix_set_presale_cap(program_id, accounts, payload),
        3 => ix_buy(program_id, accounts, payload),
        4 => ix_update_metadata(program_id, accounts, payload),
        5 => ix_graduate(program_id, accounts, payload),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn ix_init_global(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [global, admin, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (fee_vault, rest) = take_address(payload)?;
    let (default_fee_bps, rest) = take_u16(rest)?;
    let (initial_virtual_sol, rest) = take_u64(rest)?;
    let (initial_virtual_tokens, rest) = take_u64(rest)?;
    let (graduation_sol_threshold, rest) = take_u64(rest)?;
    let (protocol_name, rest) = take_str(rest, logic::MAX_NAME_BYTES)?;
    require_eof(rest)?;

    if default_fee_bps > logic::MAX_FEE_BPS {
        return Err(LaunchpadError::InvalidFeeBps.into());
    }
    if initial_virtual_sol == 0 || initial_virtual_tokens == 0 || graduation_sol_threshold == 0 {
        return Err(LaunchpadError::ZeroAmount.into());
    }

    let admin_addr = *require_signer(admin)?;
    require_distinct(global, admin)?;
    let bump = require_canonical_pda(global, &[GLOBAL_SEED], program_id)?;
    let bump_slice = [bump];
    let seeds: [&[u8]; 2] = [GLOBAL_SEED, &bump_slice];

    pinocchio::create::<GlobalConfig>(
        global,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        0,
        Some(&seeds),
        GlobalConfigInit {
            admin: admin_addr,
            fee_vault,
            bump,
            default_fee_bps,
            paused: false,
            initial_virtual_sol,
            initial_virtual_tokens,
            graduation_sol_threshold,
            protocol_name,
        },
    )?;
    Ok(())
}

#[inline(never)]
fn ix_launch_curve(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [global, curve, sol_vault, mint, creator, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (name, rest) = take_str(payload, logic::MAX_NAME_BYTES)?;
    let (symbol, rest) = take_str(rest, logic::MAX_SYMBOL_BYTES)?;
    let (uri, rest) = take_str(rest, logic::MAX_URI_BYTES)?;
    let (split_count, mut rest) = take_u8(rest)?;
    if split_count > 4 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let mut fee_splits = [FeeShare {
        recipient: Address::new_from_array([0; 32]),
        share_bps: 0,
    }; 4];
    let mut bps_buf = [0u16; 4];
    for i in 0..usize::from(split_count) {
        let (recipient, r1) = take_address(rest)?;
        let (share_bps, r2) = take_u16(r1)?;
        fee_splits[i] = FeeShare {
            recipient,
            share_bps,
        };
        bps_buf[i] = share_bps;
        rest = r2;
    }
    require_eof(rest)?;
    logic::validate_fee_split_sum(&bps_buf[..usize::from(split_count)])
        .map_err(|e| ProgramError::from(map_math_err(e)))?;

    let creator_addr = *require_signer(creator)?;
    // Mint keypair must sign curve creation so nobody can squat another mint's curve PDA.
    let mint_addr = *require_signer(mint)?;
    let global_addr = *global.address();
    require_distinct(curve, global)?;
    require_distinct(curve, sol_vault)?;
    require_distinct(curve, creator)?;
    require_distinct(curve, mint)?;
    require_distinct(global, mint)?;
    require_distinct(global, sol_vault)?;
    require_distinct(sol_vault, payer)?;
    require_program(system_program, &pinocchio_system::ID)?;

    // Read launch defaults from GlobalConfig (verified canonical PDA).
    let (v_sol, v_tok, fee_bps) =
        pinocchio::read_unchecked_with::<GlobalConfig, _>(global, program_id, |g| {
            let g_bump = [g.bump()];
            require_pda_address_with_bump(&global_addr, &[GLOBAL_SEED, &g_bump], program_id)?;
            if g.paused()? {
                return Err(ProgramError::from(LaunchpadError::Paused).into());
            }
            Ok((
                g.initial_virtual_sol(),
                g.initial_virtual_tokens(),
                g.default_fee_bps(),
            ))
        })?;

    let bump = require_canonical_pda(curve, &[CURVE_SEED, mint_addr.as_ref()], program_id)?;
    let sol_vault_bump =
        require_canonical_pda(sol_vault, &[SOL_VAULT_SEED, mint_addr.as_ref()], program_id)?;
    let bump_slice = [bump];
    let curve_seeds: [&[u8]; 3] = [CURVE_SEED, mint_addr.as_ref(), &bump_slice];

    pinocchio::create::<Curve>(
        curve,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        0,
        Some(&curve_seeds),
        CurveInit {
            mint: mint_addr,
            creator: creator_addr,
            bump,
            sol_vault_bump,
            complete: false,
            virtual_sol_reserves: v_sol,
            virtual_token_reserves: v_tok,
            real_sol_reserves: 0,
            real_token_reserves: v_tok,
            total_fee_bps: fee_bps,
            graduation_ts: FixedOption::none(),
            name,
            symbol,
            uri,
            tags: &[],
            fee_splits: &fee_splits[..usize::from(split_count)],
            presale_allowlist: &[],
            graduation_target: GraduationTargetInit::Pending,
        },
    )?;

    // Fund `sol_vault` up to the 0-byte rent-exempt floor so even tiny first buys succeed.
    let min_rent = Rent::get()?.try_minimum_balance(0)?;
    if sol_vault.lamports() < min_rent {
        Transfer {
            from: payer,
            to: sol_vault,
            lamports: min_rent - sol_vault.lamports(),
        }
        .invoke()?;
    }
    Ok(())
}

#[inline(never)]
fn ix_set_presale_cap(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [curve, creator, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (buyer, rest) = take_address(payload)?;
    let (max_sol, rest) = take_u64(rest)?;
    require_eof(rest)?;

    let creator_addr = *require_signer(creator)?;
    let _ = require_signer(payer)?;
    let curve_addr = *curve.address();
    require_distinct(curve, creator)?;
    require_program(system_program, &pinocchio_system::ID)?;

    // Authorize creator & curve state BEFORE any resize or rent CPI.
    pinocchio::read_unchecked::<Curve>(curve, program_id, |c| {
        require_authority(c.creator(), &creator_addr)?;
        let mint = c.mint();
        let bump = [c.bump()];
        require_pda_address_with_bump(
            &curve_addr,
            &[CURVE_SEED, mint.as_ref(), &bump],
            program_id,
        )?;
        if c.complete()? {
            return Err(ProgramError::from(LaunchpadError::CurveComplete).into());
        }
        Ok(())
    })?;

    // Setting `max_sol == 0` removes the buyer (and shrinks with a rent refund)
    // so the creator can revoke entries or re-open public trading.
    if max_sol == 0 {
        let removed =
            pinocchio::edit_unchecked_with::<Curve, _>(curve, program_id, Grow::None, |c| {
                Ok(c.presale_allowlist().remove(&buyer)?.is_some())
            })?;
        if removed {
            pinocchio_guard::trim_with_safe_refund::<Curve>(curve, program_id, payer)?;
        }
        return Ok(());
    }

    pinocchio::edit_unchecked::<Curve>(
        curve,
        program_id,
        Grow::Spare {
            bytes: 40,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        },
        |c| {
            let _ = c.presale_allowlist().insert(buyer, max_sol)?;
            Ok(())
        },
    )?;
    pinocchio_guard::trim_with_safe_refund::<Curve>(curve, program_id, payer)?;
    Ok(())
}

#[inline(never)]
fn ix_buy(program_id: &Address, accounts: &mut [AccountView], payload: &[u8]) -> ProgramResult {
    let [global, curve, sol_vault, buyer, fee_vault, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (sol_in, rest) = take_u64(payload)?;
    let (min_tokens_out, rest) = take_u64(rest)?;
    require_eof(rest)?;

    let buyer_addr = *require_signer(buyer)?;
    let global_addr = *global.address();
    let curve_addr = *curve.address();
    let sol_vault_addr = *sol_vault.address();
    require_distinct(curve, sol_vault)?;
    require_distinct(curve, buyer)?;
    require_distinct(curve, fee_vault)?;
    require_distinct(sol_vault, buyer)?;
    require_distinct(sol_vault, fee_vault)?;
    require_distinct(buyer, fee_vault)?;
    require_program(system_program, &pinocchio_system::ID)?;

    let (expected_fee_vault, grad_threshold) =
        pinocchio::read_unchecked_with::<GlobalConfig, _>(global, program_id, |g| {
            let g_bump = [g.bump()];
            require_pda_address_with_bump(&global_addr, &[GLOBAL_SEED, &g_bump], program_id)?;
            if g.paused()? {
                return Err(ProgramError::from(LaunchpadError::Paused).into());
            }
            Ok((g.fee_vault(), g.graduation_sol_threshold()))
        })?;
    require_authority(expected_fee_vault, fee_vault.address())?;

    // Buy edits only fixed fields, so `Grow::None` avoids any resize or heap allocation.
    let (net_sol_in, fee_lamports) =
        pinocchio::edit_unchecked_with::<Curve, _>(curve, program_id, Grow::None, |c| {
            let mint = c.mint();
            let bump = [c.bump()];
            require_pda_address_with_bump(
                &curve_addr,
                &[CURVE_SEED, mint.as_ref(), &bump],
                program_id,
            )?;
            let sv_bump = [c.sol_vault_bump()];
            require_pda_address_with_bump(
                &sol_vault_addr,
                &[SOL_VAULT_SEED, mint.as_ref(), &sv_bump],
                program_id,
            )?;
            if c.complete()? {
                return Err(ProgramError::from(LaunchpadError::CurveComplete).into());
            }

            // If presale allowlist is active (non-empty), enforce and update buyer's
            // remaining cap in place via SliceFixedMapMut (single binary search, zero copy).
            {
                let mut allowlist = c.presale_allowlist().fixed_mut()?;
                if !allowlist.is_empty() {
                    let mut cap_mut = allowlist
                        .get_mut(&buyer_addr)?
                        .ok_or(ProgramError::from(LaunchpadError::PresaleCapExceeded))?;
                    let remaining_cap = cap_mut.get()?;
                    let next_cap = remaining_cap
                        .checked_sub(sol_in)
                        .ok_or(ProgramError::from(LaunchpadError::PresaleCapExceeded))?;
                    cap_mut.set(next_cap);
                }
            }

            let quote = logic::quote_buy(
                c.virtual_sol_reserves(),
                c.virtual_token_reserves(),
                c.real_sol_reserves(),
                c.real_token_reserves(),
                sol_in,
                c.total_fee_bps(),
                min_tokens_out,
            )
            .map_err(map_math_err)?;

            c.set_virtual_sol_reserves(quote.next_virtual_sol);
            c.set_virtual_token_reserves(quote.next_virtual_tokens);
            c.set_real_sol_reserves(quote.next_real_sol);
            c.set_real_token_reserves(quote.next_real_tokens);
            if quote.next_real_sol >= grad_threshold {
                c.set_complete(true);
            }
            Ok((quote.net_sol_in, quote.fee_lamports))
        })?;

    // Keep buyers' SOL reserves in a dedicated PDA vault, never co-mingled with `curve`'s rent.
    Transfer {
        from: buyer,
        to: sol_vault,
        lamports: net_sol_in,
    }
    .invoke()?;
    if fee_lamports > 0 {
        Transfer {
            from: buyer,
            to: fee_vault,
            lamports: fee_lamports,
        }
        .invoke()?;
    }
    Ok(())
}

#[inline(never)]
fn ix_update_metadata(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [curve, creator, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (new_uri, rest) = take_str(payload, logic::MAX_URI_BYTES)?;
    let (has_tag, rest) = take_bool(rest)?;
    let (new_tag, rest) = if has_tag {
        let (t, rest) = take_str(rest, logic::MAX_TAG_BYTES)?;
        (Some(t), rest)
    } else {
        (None, rest)
    };
    require_eof(rest)?;

    let creator_addr = *require_signer(creator)?;
    let curve_addr = *curve.address();
    require_distinct(curve, creator)?;

    // Authorize creator & graduation state BEFORE any resize or rent CPI.
    pinocchio::read_unchecked::<Curve>(curve, program_id, |c| {
        require_authority(c.creator(), &creator_addr)?;
        let mint = c.mint();
        let bump = [c.bump()];
        require_pda_address_with_bump(
            &curve_addr,
            &[CURVE_SEED, mint.as_ref(), &bump],
            program_id,
        )?;
        if c.graduation_ts()?.is_some()
            || !matches!(c.graduation_target()?, GraduationTargetRef::Pending)
        {
            return Err(ProgramError::from(LaunchpadError::AlreadyGraduated).into());
        }
        Ok(())
    })?;

    let extra = (new_uri.len() + new_tag.map_or(0, |t| 4 + t.len()) + 16) as u32;
    pinocchio::edit_unchecked::<Curve>(
        curve,
        program_id,
        Grow::Spare {
            bytes: extra,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        },
        |c| {
            c.uri().set(new_uri)?;
            if let Some(tag) = new_tag {
                c.tags().push(tag)?;
            }
            Ok(())
        },
    )?;
    pinocchio_guard::trim_with_safe_refund::<Curve>(curve, program_id, payer)?;
    Ok(())
}

#[inline(never)]
fn ix_graduate(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [curve, creator, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (kind, rest) = take_u8(payload)?;
    let (target_init, extra_bytes) = match kind {
        1 => {
            let (pool, rest) = take_address(rest)?;
            require_eof(rest)?;
            (GraduationTargetInit::Raydium { pool }, 40u32)
        }
        2 => {
            let (label, rest) = take_str(rest, logic::MAX_LABEL_BYTES)?;
            let (pool, rest) = take_address(rest)?;
            require_eof(rest)?;
            (
                GraduationTargetInit::CustomDex { label, pool },
                (48 + label.len()) as u32,
            )
        }
        _ => return Err(ProgramError::InvalidInstructionData),
    };

    let creator_addr = *require_signer(creator)?;
    let curve_addr = *curve.address();
    require_distinct(curve, creator)?;
    let now = Clock::get()?.unix_timestamp;

    // Authorize creator & graduation readiness BEFORE any resize or rent CPI.
    pinocchio::read_unchecked::<Curve>(curve, program_id, |c| {
        require_authority(c.creator(), &creator_addr)?;
        let mint = c.mint();
        let bump = [c.bump()];
        require_pda_address_with_bump(
            &curve_addr,
            &[CURVE_SEED, mint.as_ref(), &bump],
            program_id,
        )?;
        if !c.complete()? {
            return Err(ProgramError::from(LaunchpadError::CurveNotReady).into());
        }
        if c.graduation_ts()?.is_some()
            || !matches!(c.graduation_target()?, GraduationTargetRef::Pending)
        {
            return Err(ProgramError::from(LaunchpadError::AlreadyGraduated).into());
        }
        Ok(())
    })?;

    pinocchio::edit_unchecked::<Curve>(
        curve,
        program_id,
        Grow::Spare {
            bytes: extra_bytes,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        },
        |c| {
            c.set_graduation_ts(FixedOption::some(now));
            // Clear presale allowlist upon graduation and set graduation target.
            c.presale_allowlist().clear()?;
            c.set_graduation_target(target_init)?;
            Ok(())
        },
    )?;
    // Refund freed allowlist rent back to `creator` when rent-exempt, falling back to `payer`
    // if `creator` is a 0-lamport / dust-funded signer so freed rent is never trapped in `Curve`.
    let min_0 = Rent::get()?.try_minimum_balance(0)?;
    let refund_recipient = if creator.lamports() >= min_0 {
        creator
    } else {
        payer
    };
    pinocchio_guard::trim_with_safe_refund::<Curve>(curve, program_id, refund_recipient)?;
    Ok(())
}
