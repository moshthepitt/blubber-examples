//! Per-owner task board built with Pinocchio and Blubber v0.5.
//!
//! Stores growable UTF-8 notes, padded fixed enums and a task list inside one
//! account, prunes completed tasks with rent refunds, and closes safely without
//! `unsafe` or a heap allocator.

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{Board, BoardEdit, BoardInit, BoardView, Task, TaskInit, TaskStatus};

use blubber::pinocchio::{self, Grow, Payer};
use blubber::pinocchio_sdk::{error::ProgramError, AccountView, Address, ProgramResult};
use blubber::{ErrorKind, FixedOption};
use pinocchio_guard::{
    require_authority, require_canonical_pda, require_distinct, require_eof,
    require_pda_address_with_bump, require_signer, take_address, take_bool, take_i64, take_str,
    take_u16, take_u32, take_u8,
};

/// PDA seed prefix for every `Board` account (`[BOARD_SEED, owner]`).
pub const BOARD_SEED: &[u8] = b"board";

#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::program_entrypoint!(process_instruction, 4);
#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::no_allocator!();
#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::nostd_panic_handler!();

/// Program custom error codes (disjoint from Blubber's `0xB101..=0xB121`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoError {
    BoardArchived = 0x1001,
    TaskNotFound = 0x1002,
}

impl From<TodoError> for ProgramError {
    fn from(err: TodoError) -> Self {
        ProgramError::Custom(err as u32)
    }
}

/// Entrypoint handling six instructions:
/// - `0`: `CreateBoard { title }`
/// - `1`: `AddTask { due_at, body, tag }`
/// - `2`: `UpdateTask { index, status, body, tag_action }` (`0`=keep, `1`=clear, `2`=set)
/// - `3`: `PruneCompleted` (drops `Done` tasks in place, shrinks and refunds rent to owner)
/// - `4`: `SetArchived { archived }`
/// - `5`: `CloseBoard` (returns rent to owner, zeroes header and closes account)
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let (&opcode, payload) = data
        .split_first()
        .ok_or(ProgramError::InvalidInstructionData)?;
    match opcode {
        0 => ix_create_board(program_id, accounts, payload),
        1 => ix_add_task(program_id, accounts, payload),
        2 => ix_update_task(program_id, accounts, payload),
        3 => ix_prune_completed(program_id, accounts, payload),
        4 => ix_set_archived(program_id, accounts, payload),
        5 => ix_close_board(program_id, accounts, payload),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn ix_create_board(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [board, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (title, rest) = take_str(payload, logic::MAX_TITLE_BYTES)?;
    require_eof(rest)?;

    let owner_addr = *require_signer(owner)?;
    require_distinct(board, owner)?;
    let bump = require_canonical_pda(board, &[BOARD_SEED, owner_addr.as_ref()], program_id)?;
    let bump_slice = [bump];
    let pda_seeds: [&[u8]; 3] = [BOARD_SEED, owner_addr.as_ref(), &bump_slice];

    // `pinocchio::create` handles pre-funded PDAs so sending 1 lamport up front
    // cannot block board creation.
    pinocchio::create::<Board>(
        board,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        0,
        Some(&pda_seeds),
        BoardInit {
            owner: owner_addr,
            bump,
            archived: false,
            next_id: 0,
            title,
            tasks: &[],
        },
    )?;
    Ok(())
}

#[inline(always)]
fn verify_board_access(
    stored_owner: Address,
    bump: u8,
    owner_addr: &Address,
    board_addr: &Address,
    program_id: &Address,
) -> Result<(), blubber::Error> {
    require_authority(stored_owner, owner_addr)?;
    let bump_slice = [bump];
    require_pda_address_with_bump(
        board_addr,
        &[BOARD_SEED, owner_addr.as_ref(), &bump_slice],
        program_id,
    )?;
    Ok(())
}

#[inline(never)]
fn ix_add_task(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [board, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (has_due, rest) = take_bool(payload)?;
    let (due_at, rest) = if has_due {
        let (ts, rest) = take_i64(rest)?;
        (FixedOption::some(ts), rest)
    } else {
        (FixedOption::none(), rest)
    };
    let (body, rest) = take_str(rest, logic::MAX_BODY_BYTES)?;
    let (has_tag, rest) = take_bool(rest)?;
    let (tag, rest) = if has_tag {
        let (t, rest) = take_str(rest, logic::MAX_TAG_BYTES)?;
        (Some(t), rest)
    } else {
        (None, rest)
    };
    require_eof(rest)?;

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    require_distinct(board, owner)?;
    let headroom = logic::add_task_headroom(body.len(), tag.map(str::len)) as u32;

    // 1. Authorize and check archive state BEFORE any resize or rent CPI.
    pinocchio::read_unchecked::<Board>(board, program_id, |b| {
        verify_board_access(b.owner(), b.bump(), &owner_addr, &board_addr, program_id)?;
        if b.archived()? {
            return Err(ProgramError::from(TodoError::BoardArchived).into());
        }
        Ok(())
    })?;

    // 2. Grow spare bytes and push task atomically.
    pinocchio::edit_unchecked::<Board>(
        board,
        program_id,
        Grow::Spare {
            bytes: headroom,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        },
        |b| {
            let id = b.next_id();
            let next_id = logic::next_task_id(id)?;
            b.set_next_id(next_id);
            b.tasks().push(TaskInit {
                id,
                due_at,
                status: TaskStatus::Open,
                body,
                tag,
            })?;
            Ok(())
        },
    )?;
    let refund = (payer.lamports() > 0).then_some(&mut *payer);
    pinocchio::trim::<Board>(board, program_id, refund)?;
    Ok(())
}

fn parse_status(input: &[u8]) -> Result<(TaskStatus, &[u8]), ProgramError> {
    let (tag, rest) = take_u8(input)?;
    match tag {
        0 => Ok((TaskStatus::Open, rest)),
        1 => {
            let (reason_code, rest) = take_u16(rest)?;
            let (blocked_by, rest) = take_address(rest)?;
            Ok((
                TaskStatus::Blocked {
                    reason_code,
                    blocked_by,
                },
                rest,
            ))
        }
        2 => {
            let (completed_at, rest) = take_i64(rest)?;
            Ok((TaskStatus::Done { completed_at }, rest))
        }
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn ix_update_task(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [board, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (index, rest) = take_u32(payload)?;
    let (new_status, rest) = parse_status(rest)?;
    let (has_body, rest) = take_bool(rest)?;
    let (new_body, rest) = if has_body {
        let (s, rest) = take_str(rest, logic::MAX_BODY_BYTES)?;
        (Some(s), rest)
    } else {
        (None, rest)
    };
    let (tag_action, rest) = take_u8(rest)?;
    let (new_tag_action, rest) = match tag_action {
        0 => (None, rest),
        1 => (Some(None), rest),
        2 => {
            let (t, rest) = take_str(rest, logic::MAX_TAG_BYTES)?;
            (Some(Some(t)), rest)
        }
        _ => return Err(ProgramError::InvalidInstructionData),
    };
    require_eof(rest)?;

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    require_distinct(board, owner)?;
    let idx = usize::try_from(index).map_err(|_| ProgramError::from(TodoError::TaskNotFound))?;

    // 1. Authorize and check task index BEFORE any resize or rent CPI.
    pinocchio::read_unchecked::<Board>(board, program_id, |b| {
        verify_board_access(b.owner(), b.bump(), &owner_addr, &board_addr, program_id)?;
        if b.archived()? {
            return Err(ProgramError::from(TodoError::BoardArchived).into());
        }
        if idx >= b.tasks()?.len() {
            return Err(ProgramError::from(TodoError::TaskNotFound).into());
        }
        Ok(())
    })?;

    let extra = (new_body.map_or(0, str::len)
        + match new_tag_action {
            Some(Some(t)) => 1 + t.len(),
            _ => 0,
        }) as u32;
    let grow = if extra == 0 {
        Grow::None
    } else {
        Grow::Spare {
            bytes: extra,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        }
    };

    pinocchio::edit_unchecked::<Board>(board, program_id, grow, |b| {
        let mut task = b.tasks().at_mut(idx)?;
        task.set_status(new_status)?;
        if let Some(body) = new_body {
            task.body()?.set(body)?;
        }
        if let Some(tag_opt) = new_tag_action {
            task.tag()?.set(tag_opt)?;
        }
        Ok(())
    })?;
    let refund = (payer.lamports() > 0).then_some(&mut *payer);
    pinocchio::trim::<Board>(board, program_id, refund)?;
    Ok(())
}

#[inline(never)]
fn ix_prune_completed(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [board, owner] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    require_eof(payload)?;

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    require_distinct(board, owner)?;

    pinocchio::edit_unchecked::<Board>(board, program_id, Grow::None, |b| {
        verify_board_access(b.owner(), b.bump(), &owner_addr, &board_addr, program_id)?;
        if b.archived()? {
            return Err(ProgramError::from(TodoError::BoardArchived).into());
        }
        let count = b.tasks().len()? as usize;
        for idx in (0..count).rev() {
            let keep = {
                let task = b.tasks().at_mut(idx)?;
                logic::keep_on_prune(task.status()?)
            };
            if !keep {
                b.tasks().remove(idx)?;
            }
        }
        Ok(())
    })?;
    let refund = (owner.lamports() > 0).then_some(&mut *owner);
    pinocchio::trim::<Board>(board, program_id, refund)?;
    Ok(())
}

#[inline(never)]
fn ix_set_archived(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [board, owner] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (archived, rest) = take_bool(payload)?;
    require_eof(rest)?;

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    require_distinct(board, owner)?;

    // Edits only a fixed field: `Grow::None` avoids any resize or System CPI.
    pinocchio::edit_unchecked::<Board>(board, program_id, Grow::None, |b| {
        verify_board_access(b.owner(), b.bump(), &owner_addr, &board_addr, program_id)?;
        b.set_archived(archived);
        Ok(())
    })?;
    Ok(())
}

#[inline(never)]
fn ix_close_board(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [board, owner, destination] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    require_eof(payload)?;

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    let dest_addr = *destination.address();
    require_distinct(board, owner)?;
    require_distinct(board, destination)?;

    // Check both the signer and the rent refund destination BEFORE closing.
    // Returning Err leaves the account data, owner and lamports untouched.
    pinocchio::read_unchecked::<Board>(board, program_id, |b| {
        verify_board_access(b.owner(), b.bump(), &owner_addr, &board_addr, program_id)?;
        // Rent must go back to the board owner so an attacker cannot redirect it.
        require_authority(b.owner(), &dest_addr)?;
        if !b.tasks()?.is_empty() && !b.archived()? {
            return Err(ErrorKind::Unauthorized.into());
        }
        Ok(())
    })?;
    pinocchio::close::<Board>(board, program_id, destination)?;
    Ok(())
}
