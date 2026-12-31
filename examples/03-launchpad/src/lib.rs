//! Bonding-curve token launchpad built with Pinocchio and Blubber.
//!
//! Stores curve reserves, metadata (`Str`), tags (`List<Str>`), fee splits
//! (`List<FeeShare>`), presale caps (`Map<Address, u64>`), and graduation state
//! (`GraduationTarget`) in one account. Reserves sit in the fixed part of the
//! account so swaps touch no heap and RPC clients can stream prices with `dataSlice`.

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{
    Curve, CurveInit, CurveMut, CurveRef, FeeShare, GlobalConfig, GlobalConfigInit,
    GlobalConfigMut, GlobalConfigRef, GraduationTarget, GraduationTargetInit, GraduationTargetMut,
    GraduationTargetRef,
};

use blubber::guard::{
    require_authority, require_canonical_pda, require_distinct, require_pda, require_program,
    require_signer, IxCursor,
};
use blubber::pinocchio::{self, Payer};
use blubber::pinocchio_sdk::{
    error::ProgramError,
    sysvars::{clock::Clock, rent::Rent, Sysvar},
    AccountView, Address, ProgramResult,
};
use blubber::{ErrorKind, FixedOption};
use pinocchio_system::instructions::Transfer;

use logic::CurveMathError;

pub const GLOBAL_SEED: &[u8] = b"global";
pub const CURVE_SEED: &[u8] = b"curve";
pub const SOL_VAULT_SEED: &[u8] = b"sol_vault";

blubber::pinocchio::entrypoint!(process_instruction, 8);

/// Program custom error codes (disjoint from Blubber's `0xB101..=0xB126`).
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

fn map_math_err(err: CurveMathError) -> ProgramError {
    match err {
        CurveMathError::ZeroAmount => LaunchpadError::ZeroAmount.into(),
        CurveMathError::InvalidFeeBps => LaunchpadError::InvalidFeeBps.into(),
        CurveMathError::InsufficientLiquidity => LaunchpadError::InsufficientLiquidity.into(),
        CurveMathError::SlippageExceeded => LaunchpadError::SlippageExceeded.into(),
        CurveMathError::Overflow => blubber::Error::from(ErrorKind::ArithmeticOverflow).into(),
    }
}

#[inline(always)]
fn take_str_max<'a>(cur: &mut IxCursor<'a>, max_bytes: usize) -> Result<&'a str, ProgramError> {
    let s = cur.take_str_u16()?;
    if s.len() > max_bytes {
        return Err(ProgramError::InvalidInstructionData);
    }
    Ok(s)
}

/// Entrypoint handling six instructions:
/// - `0`: `InitGlobal`
/// - `1`: `LaunchCurve`
/// - `2`: `SetPresaleCap`
/// - `3`: `Buy` (in-place reserve update, SOL transfer, and protocol fee)
/// - `4`: `UpdateMetadata` (updates `uri` in place and optionally pushes a tag)
/// - `5`: `Graduate` (sets `GraduationTarget`, clears presale allowlist, and shrinks the account)
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let mut cur = IxCursor::new(data);
    match cur.take::<u8>()? {
        0 => ix_init_global(program_id, accounts, cur),
        1 => ix_launch_curve(program_id, accounts, cur),
        2 => ix_set_presale_cap(program_id, accounts, cur),
        3 => ix_buy(program_id, accounts, cur),
        4 => ix_update_metadata(program_id, accounts, cur),
        5 => ix_graduate(program_id, accounts, cur),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn ix_init_global(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [global, admin, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let fee_vault = cur.take::<Address>()?;
    let default_fee_bps = cur.take::<u16>()?;
    let initial_virtual_sol = cur.take::<u64>()?;
    let initial_virtual_tokens = cur.take::<u64>()?;
    let graduation_sol_threshold = cur.take::<u64>()?;
    let protocol_name = take_str_max(&mut cur, logic::MAX_NAME_BYTES)?;
    cur.finish()?;

    if default_fee_bps > logic::MAX_FEE_BPS {
        return Err(LaunchpadError::InvalidFeeBps.into());
    }
    if initial_virtual_sol == 0 || initial_virtual_tokens == 0 || graduation_sol_threshold == 0 {
        return Err(LaunchpadError::ZeroAmount.into());
    }

    let admin_addr = *require_signer(admin)?;
    require_distinct(&[global.address(), &admin_addr])?;
    let pda_seeds: [&[u8]; 1] = [GLOBAL_SEED];
    let bump = require_canonical_pda(global.address(), program_id, &pda_seeds)?;

    let _h = pinocchio::create::<GlobalConfig>(
        global,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        0,
        Some(&pda_seeds),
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
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [global, curve, sol_vault, mint, creator, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let name = take_str_max(&mut cur, logic::MAX_NAME_BYTES)?;
    let symbol = take_str_max(&mut cur, logic::MAX_SYMBOL_BYTES)?;
    let uri = take_str_max(&mut cur, logic::MAX_URI_BYTES)?;
    let split_count = cur.take::<u8>()?;
    if split_count > 4 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let mut fee_splits = [FeeShare {
        recipient: Address::new_from_array([0; 32]),
        share_bps: 0,
    }; 4];
    let mut bps_buf = [0u16; 4];
    for i in 0..usize::from(split_count) {
        let recipient = cur.take::<Address>()?;
        let share_bps = cur.take::<u16>()?;
        fee_splits[i] = FeeShare {
            recipient,
            share_bps,
        };
        bps_buf[i] = share_bps;
    }
    cur.finish()?;
    logic::validate_fee_split_sum(&bps_buf[..usize::from(split_count)]).map_err(map_math_err)?;

    let creator_addr = *require_signer(creator)?;
    // Mint keypair must sign curve creation so nobody can squat another mint's curve PDA.
    let mint_addr = *require_signer(mint)?;
    let global_addr = *global.address();
    require_distinct(&[
        curve.address(),
        &global_addr,
        sol_vault.address(),
        &mint_addr,
    ])?;
    require_distinct(&[curve.address(), &creator_addr])?;
    require_distinct(&[sol_vault.address(), payer.address()])?;
    require_program(system_program, &pinocchio_system::ID)?;

    // Read launch defaults from GlobalConfig (verified canonical PDA).
    let (v_sol, v_tok, fee_bps) = pinocchio::read::<GlobalConfig, _>(global, program_id, |g| {
        require_pda(&global_addr, program_id, &[GLOBAL_SEED], g.bump())?;
        if g.paused()? {
            return Err(LaunchpadError::Paused.into());
        }
        Ok((
            g.initial_virtual_sol(),
            g.initial_virtual_tokens(),
            g.default_fee_bps(),
        ))
    })?;

    let curve_pda_seeds: [&[u8]; 2] = [CURVE_SEED, mint_addr.as_ref()];
    let bump = require_canonical_pda(curve.address(), program_id, &curve_pda_seeds)?;
    let sol_vault_bump = require_canonical_pda(
        sol_vault.address(),
        program_id,
        &[SOL_VAULT_SEED, mint_addr.as_ref()],
    )?;

    let mut curve_h = pinocchio::create::<Curve>(
        curve,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        0,
        Some(&curve_pda_seeds),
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

    // Fund `sol_vault` up to the 0-byte rent-exempt floor inside `cpi_locked` so even tiny first buys succeed.
    let min_rent = Rent::get()?.try_minimum_balance(0)?;
    if sol_vault.lamports() < min_rent {
        let lamports = min_rent - sol_vault.lamports();
        pinocchio::cpi_locked(&mut curve_h, |[_]| {
            Transfer {
                from: payer,
                to: sol_vault,
                lamports,
            }
            .invoke()
        })?;
    }
    Ok(())
}

#[inline(always)]
fn verify_curve_creator(
    c: &CurveRef<'_>,
    creator_addr: &Address,
    curve_addr: &Address,
    program_id: &Address,
) -> ProgramResult {
    require_authority(c.creator(), creator_addr)?;
    let mint = c.mint();
    require_pda(
        curve_addr,
        program_id,
        &[CURVE_SEED, mint.as_ref()],
        c.bump(),
    )
}

#[inline(never)]
fn ix_set_presale_cap(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [curve, creator, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let buyer = cur.take::<Address>()?;
    let max_sol = cur.take::<u64>()?;
    cur.finish()?;

    let creator_addr = *require_signer(creator)?;
    let _ = require_signer(payer)?;
    let curve_addr = *curve.address();
    require_distinct(&[&curve_addr, &creator_addr])?;
    require_program(system_program, &pinocchio_system::ID)?;

    // Authorise creator and curve state on open before any resize or rent CPI.
    let mut h = pinocchio::open::<Curve>(curve, program_id, |c| {
        verify_curve_creator(&c, &creator_addr, &curve_addr, program_id)?;
        if c.complete()? {
            return Err(LaunchpadError::CurveComplete.into());
        }
        Ok(())
    })?;

    let funding = Payer::Signer {
        payer,
        system_program,
    };

    // Setting `max_sol == 0` removes the buyer (and shrinks with a rent refund)
    // so the creator can revoke entries or re-open public trading.
    if max_sol == 0 {
        h.reserve(0, funding)?;
        let removed = h.edit(|mut c| Ok(c.presale_allowlist().remove(&buyer)?))?;
        if removed {
            let _ = h.trim(Some(payer))?;
        }
        return Ok(());
    }

    h.edit_grow(funding, |mut c| {
        let _ = c.presale_allowlist().upsert(&buyer, max_sol)?;
        Ok(())
    })?;
    let _ = h.trim(Some(payer))?;
    Ok(())
}

#[inline(never)]
fn ix_buy(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [global, curve, sol_vault, buyer, fee_vault, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let sol_in = cur.take::<u64>()?;
    let min_tokens_out = cur.take::<u64>()?;
    cur.finish()?;

    let buyer_addr = *require_signer(buyer)?;
    let global_addr = *global.address();
    let curve_addr = *curve.address();
    let sol_vault_addr = *sol_vault.address();
    require_distinct(&[
        &curve_addr,
        &sol_vault_addr,
        &buyer_addr,
        fee_vault.address(),
    ])?;
    require_program(system_program, &pinocchio_system::ID)?;

    let (expected_fee_vault, grad_threshold) =
        pinocchio::read::<GlobalConfig, _>(global, program_id, |g| {
            require_pda(&global_addr, program_id, &[GLOBAL_SEED], g.bump())?;
            if g.paused()? {
                return Err(LaunchpadError::Paused.into());
            }
            Ok((g.fee_vault(), g.graduation_sol_threshold()))
        })?;
    require_authority(expected_fee_vault, fee_vault.address())?;

    // Buy edits only fixed fields, so no resize or heap allocation happens.
    let mut curve_h = pinocchio::open::<Curve>(curve, program_id, |c| {
        let mint = c.mint();
        require_pda(
            &curve_addr,
            program_id,
            &[CURVE_SEED, mint.as_ref()],
            c.bump(),
        )?;
        require_pda(
            &sol_vault_addr,
            program_id,
            &[SOL_VAULT_SEED, mint.as_ref()],
            c.sol_vault_bump(),
        )?;
        if c.complete()? {
            return Err(LaunchpadError::CurveComplete.into());
        }
        Ok(())
    })?;
    let (net_sol_in, fee_lamports) = curve_h.edit(|mut c| {
        // If presale allowlist is active (non-empty), enforce and update buyer's
        // remaining cap in place with a single binary search.
        if !c.presale_allowlist().is_empty()? {
            let mut cap_mut = c
                .presale_allowlist()
                .at_mut(&buyer_addr)
                .map_err(|e| match e {
                    blubber::Error::Fault {
                        kind: ErrorKind::MissingKey,
                        ..
                    } => ProgramError::from(LaunchpadError::PresaleCapExceeded),
                    _ => e.into(),
                })?;
            let remaining_cap = cap_mut.get();
            let next_cap = remaining_cap
                .checked_sub(sol_in)
                .ok_or(LaunchpadError::PresaleCapExceeded)?;
            cap_mut.set(next_cap);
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

    // Keep buyers' SOL reserves in a dedicated PDA vault, never co-mingled with `curve`'s rent,
    // and lock `curve` across all System CPIs.
    pinocchio::cpi_locked(&mut curve_h, |[_]| {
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
    })
}

#[inline(never)]
fn ix_update_metadata(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [curve, creator, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let new_uri = take_str_max(&mut cur, logic::MAX_URI_BYTES)?;
    let new_tag = if cur.take::<bool>()? {
        Some(take_str_max(&mut cur, logic::MAX_TAG_BYTES)?)
    } else {
        None
    };
    cur.finish()?;

    let creator_addr = *require_signer(creator)?;
    let curve_addr = *curve.address();
    require_distinct(&[&curve_addr, &creator_addr])?;

    // Authorise creator and graduation state on open before any resize or rent CPI.
    let mut h = pinocchio::open::<Curve>(curve, program_id, |c| {
        verify_curve_creator(&c, &creator_addr, &curve_addr, program_id)?;
        if c.graduation_ts()?.0.is_some()
            || !matches!(c.graduation_target()?, GraduationTargetRef::Pending)
        {
            return Err(LaunchpadError::AlreadyGraduated.into());
        }
        Ok(())
    })?;
    h.edit_grow(
        Payer::Signer {
            payer,
            system_program,
        },
        |mut c| {
            c.uri().set(new_uri)?;
            if let Some(tag) = new_tag {
                c.tags().push(tag)?;
            }
            Ok(())
        },
    )?;
    let _ = h.trim(Some(payer))?;
    Ok(())
}

#[inline(never)]
fn ix_graduate(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [curve, creator, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let target_init = match cur.take::<u8>()? {
        1 => {
            let pool = cur.take::<Address>()?;
            cur.finish()?;
            GraduationTargetInit::Raydium { pool }
        }
        2 => {
            let label = take_str_max(&mut cur, logic::MAX_LABEL_BYTES)?;
            let pool = cur.take::<Address>()?;
            cur.finish()?;
            GraduationTargetInit::CustomDex { label, pool }
        }
        _ => return Err(ProgramError::InvalidInstructionData),
    };

    let creator_addr = *require_signer(creator)?;
    let curve_addr = *curve.address();
    require_distinct(&[&curve_addr, &creator_addr])?;
    let now = Clock::get()?.unix_timestamp;

    // Authorise creator and graduation readiness on open before any resize or rent CPI.
    let mut h = pinocchio::open::<Curve>(curve, program_id, |c| {
        verify_curve_creator(&c, &creator_addr, &curve_addr, program_id)?;
        if !c.complete()? {
            return Err(LaunchpadError::CurveNotReady.into());
        }
        if c.graduation_ts()?.0.is_some()
            || !matches!(c.graduation_target()?, GraduationTargetRef::Pending)
        {
            return Err(LaunchpadError::AlreadyGraduated.into());
        }
        Ok(())
    })?;
    h.edit_grow(
        Payer::Signer {
            payer,
            system_program,
        },
        |mut c| {
            c.set_graduation_ts(FixedOption::some(now));
            // Clear presale allowlist upon graduation and set graduation target.
            c.presale_allowlist().clear()?;
            c.set_graduation_target(target_init)?;
            Ok(())
        },
    )?;
    // Refund freed allowlist rent back to `creator` when rent-exempt, falling back to `payer`
    // if `creator` is a 0-lamport / dust-funded signer so freed rent is never trapped in `Curve`.
    let min_rent_empty = Rent::get()?.try_minimum_balance(0)?;
    let refund_recipient = if creator.is_writable() && creator.lamports() >= min_rent_empty {
        creator
    } else {
        payer
    };
    let _ = h.trim(Some(refund_recipient))?;
    Ok(())
}
