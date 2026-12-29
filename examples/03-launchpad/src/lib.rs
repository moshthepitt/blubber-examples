//! Bonding-curve token launchpad built with Pinocchio and Blubber.
//!
//! Stores curve reserves, metadata (`Str`), tags (`ChunkedList<Str>`), fee splits
//! (`FlatList<FeeShare>`), presale caps (`FlatMap<Address, u64>`), and graduation state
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
    require_all_distinct, require_authority, require_canonical_pda, require_distinct,
    require_pda_address_with_bump, require_signer, require_system_program, IxCursor,
};
use blubber::pinocchio::{self, Grow, Payer, RefundPolicy, StateAuth};
use blubber::pinocchio_sdk::{
    error::ProgramError,
    sysvars::{clock::Clock, rent::Rent, Sysvar},
    AccountView, Address, ProgramResult,
};
use blubber::{ChunkedList, ErrorKind, FixedOption, Str};
use pinocchio_system::instructions::Transfer;

use logic::CurveMathError;

pub const GLOBAL_SEED: &[u8] = b"global";
pub const CURVE_SEED: &[u8] = b"curve";
pub const SOL_VAULT_SEED: &[u8] = b"sol_vault";

blubber::entrypoint!(process_instruction, 8);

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
    match cur.take_u8()? {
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
    let fee_vault = cur.take_address()?;
    let default_fee_bps = cur.take_u16()?;
    let initial_virtual_sol = cur.take_u64()?;
    let initial_virtual_tokens = cur.take_u64()?;
    let graduation_sol_threshold = cur.take_u64()?;
    let protocol_name = take_str_max(&mut cur, logic::MAX_NAME_BYTES)?;
    cur.finish()?;

    if default_fee_bps > logic::MAX_FEE_BPS {
        return Err(LaunchpadError::InvalidFeeBps.into());
    }
    if initial_virtual_sol == 0 || initial_virtual_tokens == 0 || graduation_sol_threshold == 0 {
        return Err(LaunchpadError::ZeroAmount.into());
    }

    let admin_addr = *require_signer(admin)?;
    require_distinct(global, admin)?;
    let bump = require_canonical_pda(global, program_id, &[GLOBAL_SEED])?;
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
        StateAuth::PdaWithBump {
            seeds_with_bump: &seeds,
        },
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
    )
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
    let split_count = cur.take_u8()?;
    if split_count > 4 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let mut fee_splits = [FeeShare {
        recipient: Address::new_from_array([0; 32]),
        share_bps: 0,
    }; 4];
    let mut bps_buf = [0u16; 4];
    for i in 0..usize::from(split_count) {
        let recipient = cur.take_address()?;
        let share_bps = cur.take_u16()?;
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
    require_all_distinct(&[curve, global, sol_vault, mint])?;
    require_distinct(curve, creator)?;
    require_distinct(sol_vault, payer)?;
    require_system_program(system_program)?;

    // Read launch defaults from GlobalConfig (verified canonical PDA).
    let (v_sol, v_tok, fee_bps) = pinocchio::account_readonly::<GlobalConfig>(global, program_id)
        .read(|g| -> Result<(u64, u64, u16), ProgramError> {
        require_pda_address_with_bump(&global_addr, program_id, &[GLOBAL_SEED], g.bump())?;
        if g.paused()? {
            return Err(LaunchpadError::Paused.into());
        }
        Ok((
            g.initial_virtual_sol(),
            g.initial_virtual_tokens(),
            g.default_fee_bps(),
        ))
    })?;

    let bump = require_canonical_pda(curve, program_id, &[CURVE_SEED, mint_addr.as_ref()])?;
    let sol_vault_bump =
        require_canonical_pda(sol_vault, program_id, &[SOL_VAULT_SEED, mint_addr.as_ref()])?;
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
        StateAuth::PdaWithBump {
            seeds_with_bump: &curve_seeds,
        },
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

#[inline(always)]
fn verify_curve_creator(
    c: &CurveRef<'_>,
    creator_addr: &Address,
    curve_addr: &Address,
    program_id: &Address,
) -> ProgramResult {
    require_authority(c.creator(), creator_addr)?;
    let mint = c.mint();
    require_pda_address_with_bump(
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
    let buyer = cur.take_address()?;
    let max_sol = cur.take_u64()?;
    cur.finish()?;

    let creator_addr = *require_signer(creator)?;
    let _ = require_signer(payer)?;
    let curve_addr = *curve.address();
    require_distinct(curve, creator)?;
    require_system_program(system_program)?;

    // Authorise creator and curve state before any resize or rent CPI.
    let op = pinocchio::account::<Curve>(curve, program_id).authorize(|c| -> ProgramResult {
        verify_curve_creator(&c, &creator_addr, &curve_addr, program_id)?;
        if c.complete()? {
            return Err(LaunchpadError::CurveComplete.into());
        }
        Ok(())
    })?;

    // Setting `max_sol == 0` removes the buyer (and shrinks with a rent refund)
    // so the creator can revoke entries or re-open public trading.
    if max_sol == 0 {
        let removed = op.edit(|mut c| c.presale_allowlist().remove(&buyer))?;
        if removed {
            pinocchio::account::<Curve>(curve, program_id)
                .skip_auth()
                .trim(RefundPolicy::IfRentExempt(payer))?;
        }
        return Ok(());
    }

    op.grow(Grow::Spare {
        bytes: 40,
        payer: Payer::Signer {
            payer,
            system_program,
        },
    })?
    .edit(|mut c| -> ProgramResult {
        let _ = c.presale_allowlist().upsert(buyer, max_sol)?;
        Ok(())
    })?;
    pinocchio::account::<Curve>(curve, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(payer))?;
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
    let sol_in = cur.take_u64()?;
    let min_tokens_out = cur.take_u64()?;
    cur.finish()?;

    let buyer_addr = *require_signer(buyer)?;
    let global_addr = *global.address();
    let curve_addr = *curve.address();
    let sol_vault_addr = *sol_vault.address();
    require_all_distinct(&[curve, sol_vault, buyer, fee_vault])?;
    require_system_program(system_program)?;

    let (expected_fee_vault, grad_threshold) = pinocchio::account_readonly::<GlobalConfig>(
        global, program_id,
    )
    .read(|g| -> Result<(Address, u64), ProgramError> {
        require_pda_address_with_bump(&global_addr, program_id, &[GLOBAL_SEED], g.bump())?;
        if g.paused()? {
            return Err(LaunchpadError::Paused.into());
        }
        Ok((g.fee_vault(), g.graduation_sol_threshold()))
    })?;
    require_authority(expected_fee_vault, fee_vault.address())?;

    // Buy edits only fixed fields, so no resize or heap allocation happens.
    let (net_sol_in, fee_lamports) = pinocchio::account::<Curve>(curve, program_id)
        .authorize(|c| -> ProgramResult {
            let mint = c.mint();
            require_pda_address_with_bump(
                &curve_addr,
                program_id,
                &[CURVE_SEED, mint.as_ref()],
                c.bump(),
            )?;
            require_pda_address_with_bump(
                &sol_vault_addr,
                program_id,
                &[SOL_VAULT_SEED, mint.as_ref()],
                c.sol_vault_bump(),
            )?;
            if c.complete()? {
                return Err(LaunchpadError::CurveComplete.into());
            }
            Ok(())
        })?
        .edit(|mut c| -> Result<(u64, u64), ProgramError> {
            // If presale allowlist is active (non-empty), enforce and update buyer's
            // remaining cap in place with a single binary search.
            if !c.presale_allowlist().is_empty()? {
                let mut cap_mut =
                    c.presale_allowlist()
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
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [curve, creator, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let new_uri = take_str_max(&mut cur, logic::MAX_URI_BYTES)?;
    let new_tag = if cur.take_bool()? {
        Some(take_str_max(&mut cur, logic::MAX_TAG_BYTES)?)
    } else {
        None
    };
    cur.finish()?;

    let creator_addr = *require_signer(creator)?;
    let curve_addr = *curve.address();
    require_distinct(curve, creator)?;

    let tag_bytes = match new_tag {
        Some(t) => ChunkedList::<Str>::push_bytes(t.len() as u32)?,
        None => 0,
    };
    let extra = (new_uri.len() as u32)
        .saturating_add(tag_bytes)
        .saturating_add(16);

    // Authorise creator and graduation state before any resize or rent CPI.
    pinocchio::account::<Curve>(curve, program_id)
        .authorize(|c| -> ProgramResult {
            verify_curve_creator(&c, &creator_addr, &curve_addr, program_id)?;
            if c.graduation_ts()?.0.is_some()
                || !matches!(c.graduation_target()?, GraduationTargetRef::Pending)
            {
                return Err(LaunchpadError::AlreadyGraduated.into());
            }
            Ok(())
        })?
        .grow(Grow::Spare {
            bytes: extra,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        })?
        .edit(|mut c| -> ProgramResult {
            c.uri().set(new_uri)?;
            if let Some(tag) = new_tag {
                c.tags().push(tag)?;
            }
            Ok(())
        })?;
    pinocchio::account::<Curve>(curve, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(payer))?;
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
    let (target_init, extra_bytes) = match cur.take_u8()? {
        1 => {
            let pool = cur.take_address()?;
            cur.finish()?;
            (GraduationTargetInit::Raydium { pool }, 40u32)
        }
        2 => {
            let label = take_str_max(&mut cur, logic::MAX_LABEL_BYTES)?;
            let pool = cur.take_address()?;
            cur.finish()?;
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

    // Authorise creator and graduation readiness before any resize or rent CPI.
    pinocchio::account::<Curve>(curve, program_id)
        .authorize(|c| -> ProgramResult {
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
        })?
        .grow(Grow::Spare {
            bytes: extra_bytes,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        })?
        .edit(|mut c| -> ProgramResult {
            c.set_graduation_ts(FixedOption::some(now));
            // Clear presale allowlist upon graduation and set graduation target.
            c.presale_allowlist().clear()?;
            c.set_graduation_target(target_init)?;
            Ok(())
        })?;
    // Refund freed allowlist rent back to `creator` when rent-exempt, falling back to `payer`
    // if `creator` is a 0-lamport / dust-funded signer so freed rent is never trapped in `Curve`.
    let min_0 = Rent::get()?.try_minimum_balance(0)?;
    let refund_recipient = if creator.is_writable() && creator.lamports() >= min_0 {
        creator
    } else {
        payer
    };
    pinocchio::account::<Curve>(curve, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(refund_recipient))?;
    Ok(())
}
