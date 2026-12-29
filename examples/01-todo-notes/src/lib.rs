//! Per-owner task board built with Pinocchio and Blubber.
//!
//! Stores growable UTF-8 notes, padded fixed enums, and a task list inside one
//! account, prunes completed tasks with rent refunds, and closes safely without
//! `unsafe` or a heap allocator.

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{
    Board, BoardInit, BoardMut, BoardRef, Task, TaskInit, TaskMut, TaskRef, TaskStatus,
};

use blubber::guard::{
    require_authority, require_canonical_pda, require_distinct, require_pda_address_with_bump,
    require_signer, IxCursor,
};
use blubber::pinocchio::{self, Grow, Payer, RefundPolicy, StateAuth};
use blubber::pinocchio_sdk::{error::ProgramError, AccountView, Address, ProgramResult};
use blubber::{ErrorKind, FixedOption};

/// PDA seed prefix for every `Board` account (`[BOARD_SEED, owner]`).
pub const BOARD_SEED: &[u8] = b"board";

blubber::entrypoint!(process_instruction, 4);

/// Program custom error codes (disjoint from Blubber's `0xB101..=0xB126`).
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

#[inline(always)]
fn take_str_max<'a>(cursor: &mut IxCursor<'a>, max_bytes: usize) -> Result<&'a str, ProgramError> {
    let s = cursor.take_str_u16()?;
    if s.len() > max_bytes {
        return Err(ProgramError::InvalidInstructionData);
    }
    Ok(s)
}

/// Entrypoint handling six instructions:
/// - `0`: `CreateBoard { title }`
/// - `1`: `AddTask { due_at, body, tag }`
/// - `2`: `UpdateTask { index, status, body, tag_action }` (`0`=keep, `1`=clear, `2`=set)
/// - `3`: `PruneCompleted` (drops `Done` tasks in place, shrinks and refunds rent to owner)
/// - `4`: `SetArchived { archived }`
/// - `5`: `CloseBoard` (returns rent to owner, writes close marker and closes account)
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let mut cursor = IxCursor::new(data);
    match cursor.take_u8()? {
        0 => create_board(program_id, accounts, cursor),
        1 => add_task(program_id, accounts, cursor),
        2 => update_task(program_id, accounts, cursor),
        3 => prune_completed(program_id, accounts, cursor),
        4 => set_archived(program_id, accounts, cursor),
        5 => close_board(program_id, accounts, cursor),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn create_board(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let [board, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let title = take_str_max(&mut cursor, logic::MAX_TITLE_BYTES)?;
    cursor.finish()?;

    let owner_addr = *require_signer(owner)?;
    require_distinct(board, owner)?;
    let bump = require_canonical_pda(board, program_id, &[BOARD_SEED, owner_addr.as_ref()])?;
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
        StateAuth::PdaWithBump {
            seeds_with_bump: &pda_seeds,
        },
        BoardInit {
            owner: owner_addr,
            bump,
            archived: false,
            next_id: 0,
            title,
            tasks: &[],
        },
    )
}

#[inline(always)]
fn verify_board_access(
    stored_owner: Address,
    bump: u8,
    owner_addr: &Address,
    board_addr: &Address,
    program_id: &Address,
) -> ProgramResult {
    require_authority(stored_owner, owner_addr)?;
    require_pda_address_with_bump(
        board_addr,
        program_id,
        &[BOARD_SEED, owner_addr.as_ref()],
        bump,
    )
}

#[inline(never)]
fn add_task(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let [board, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let due_at = if cursor.take_bool()? {
        FixedOption::some(cursor.take_i64()?)
    } else {
        FixedOption::none()
    };
    let body = take_str_max(&mut cursor, logic::MAX_BODY_BYTES)?;
    let tag = if cursor.take_bool()? {
        Some(take_str_max(&mut cursor, logic::MAX_TAG_BYTES)?)
    } else {
        None
    };
    cursor.finish()?;

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    require_distinct(board, owner)?;
    let headroom = logic::add_task_headroom(body.len(), tag.map(str::len)) as u32;

    // Authorise owner and check archive state before growing or writing.
    pinocchio::account::<Board>(board, program_id)
        .authorize(|board| -> ProgramResult {
            verify_board_access(
                board.owner(),
                board.bump(),
                &owner_addr,
                &board_addr,
                program_id,
            )?;
            if board.archived()? {
                return Err(TodoError::BoardArchived.into());
            }
            Ok(())
        })?
        .grow(Grow::Spare {
            bytes: headroom,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        })?
        .edit(|mut board| -> ProgramResult {
            let id = board.next_id();
            let next_id = logic::next_task_id(id).map_err(blubber::Error::from)?;
            board.set_next_id(next_id);
            board.tasks().push(TaskInit {
                id,
                due_at,
                status: TaskStatus::Open,
                body,
                tag,
            })?;
            Ok(())
        })?;
    pinocchio::account::<Board>(board, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(payer))?;
    Ok(())
}

fn parse_status(cursor: &mut IxCursor<'_>) -> Result<TaskStatus, ProgramError> {
    match cursor.take_u8()? {
        0 => Ok(TaskStatus::Open),
        1 => Ok(TaskStatus::Blocked {
            reason_code: cursor.take_u16()?,
            blocked_by: cursor.take_address()?,
        }),
        2 => Ok(TaskStatus::Done {
            completed_at: cursor.take_i64()?,
        }),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn update_task(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let [board, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let index = cursor.take_u32()?;
    let new_status = parse_status(&mut cursor)?;
    let new_body = if cursor.take_bool()? {
        Some(take_str_max(&mut cursor, logic::MAX_BODY_BYTES)?)
    } else {
        None
    };
    let new_tag_action = match cursor.take_u8()? {
        0 => None,
        1 => Some(None),
        2 => Some(Some(take_str_max(&mut cursor, logic::MAX_TAG_BYTES)?)),
        _ => return Err(ProgramError::InvalidInstructionData),
    };
    cursor.finish()?;

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    require_distinct(board, owner)?;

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

    // Authorise owner and check task bounds before growing or writing.
    pinocchio::account::<Board>(board, program_id)
        .authorize(|board| -> ProgramResult {
            verify_board_access(
                board.owner(),
                board.bump(),
                &owner_addr,
                &board_addr,
                program_id,
            )?;
            if board.archived()? {
                return Err(TodoError::BoardArchived.into());
            }
            if index >= board.tasks()?.len()? {
                return Err(TodoError::TaskNotFound.into());
            }
            Ok(())
        })?
        .grow(grow)?
        .edit(|mut board| -> ProgramResult {
            let mut task = board.tasks().at_mut(index)?;
            task.set_status(new_status);
            if let Some(body) = new_body {
                task.rb().body()?.set(body)?;
            }
            if let Some(tag_opt) = new_tag_action {
                task.rb().tag()?.set(&tag_opt)?;
            }
            Ok(())
        })?;
    if extra > 0 || new_body.is_some() || new_tag_action.is_some() {
        pinocchio::account::<Board>(board, program_id)
            .skip_auth()
            .trim(RefundPolicy::IfRentExempt(payer))?;
    }
    Ok(())
}

#[inline(never)]
fn prune_completed(
    program_id: &Address,
    accounts: &mut [AccountView],
    cursor: IxCursor<'_>,
) -> ProgramResult {
    let [board, owner] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cursor.finish()?;

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    require_distinct(board, owner)?;

    pinocchio::account::<Board>(board, program_id)
        .authorize(|board| -> ProgramResult {
            verify_board_access(
                board.owner(),
                board.bump(),
                &owner_addr,
                &board_addr,
                program_id,
            )?;
            if board.archived()? {
                return Err(TodoError::BoardArchived.into());
            }
            Ok(())
        })?
        .edit(|mut board| -> ProgramResult {
            let count = board.tasks().len()?;
            for idx in (0..count).rev() {
                let keep = {
                    let tasks = board.tasks();
                    let tasks = tasks.as_ref()?;
                    let Some(task) = tasks.get(idx)? else {
                        continue;
                    };
                    logic::keep_on_prune(task.status()?)
                };
                if !keep {
                    board.tasks().remove(idx)?;
                }
            }
            Ok(())
        })?;
    pinocchio::account::<Board>(board, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(owner))?;
    Ok(())
}

#[inline(never)]
fn set_archived(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let [board, owner] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let archived = cursor.take_bool()?;
    cursor.finish()?;

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    require_distinct(board, owner)?;

    // Edits only a fixed field: no resize or System CPI.
    pinocchio::account::<Board>(board, program_id)
        .authorize(|board| {
            verify_board_access(
                board.owner(),
                board.bump(),
                &owner_addr,
                &board_addr,
                program_id,
            )
        })?
        .edit(|mut board| -> ProgramResult {
            board.set_archived(archived);
            Ok(())
        })
}

#[inline(never)]
fn close_board(
    program_id: &Address,
    accounts: &mut [AccountView],
    cursor: IxCursor<'_>,
) -> ProgramResult {
    let [board, owner, destination] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cursor.finish()?;

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    let destination_address = *destination.address();
    require_distinct(board, owner)?;
    require_distinct(board, destination)?;

    // Check both the signer and the rent refund destination before closing.
    // Returning Err leaves the account data, owner, and lamports untouched.
    pinocchio::account::<Board>(board, program_id)
        .authorize(|board| -> ProgramResult {
            verify_board_access(
                board.owner(),
                board.bump(),
                &owner_addr,
                &board_addr,
                program_id,
            )?;
            // Rent must go back to the board owner so an attacker cannot redirect it.
            require_authority(board.owner(), &destination_address)?;
            if !board.tasks()?.is_empty()? && !board.archived()? {
                return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
            }
            Ok(())
        })?
        .close(destination)
}
