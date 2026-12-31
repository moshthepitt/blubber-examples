//! Per-owner task board built with Pinocchio and Blubber.
//!
//! Stores growable UTF-8 notes, padded fixed enums, and a task list inside one
//! account, prunes completed tasks with rent refunds, and closes safely without
//! `unsafe` or a heap allocator.

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod ix;
pub mod logic;
pub mod state;

pub use ix::{
    TagAction, TagActionInit, TagActionRef, TodoIx, TodoIxInit, TodoIxRef, UpdateTaskParams,
    UpdateTaskParamsInit, UpdateTaskParamsRef,
};
pub use state::{
    Board, BoardInit, BoardMut, BoardRef, Task, TaskInit, TaskMut, TaskRef, TaskStatus,
};

use blubber::guard::{
    decode_ix, require_authority, require_canonical_pda, require_distinct, require_pda,
    require_signer,
};
use blubber::pinocchio::{self, Payer};
use blubber::pinocchio_sdk::{error::ProgramError, AccountView, Address, ProgramResult};
use blubber::{ErrorKind, FixedOption};

/// PDA seed prefix for every `Board` account (`[BOARD_SEED, owner]`).
pub const BOARD_SEED: &[u8] = b"board";

blubber::pinocchio::entrypoint!(process_instruction, 4);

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
fn check_str_max(s: &str, max_bytes: usize) -> ProgramResult {
    if s.len() > max_bytes {
        return Err(ProgramError::InvalidInstructionData);
    }
    Ok(())
}

/// Entrypoint handling six instructions:
/// - `0`: `CreateBoard { title }`
/// - `1`: `AddTask { due_at, body, tag }`
/// - `2`: `UpdateTask(UpdateTaskParams)`
/// - `3`: `PruneCompleted` (drops `Done` tasks in place, shrinks and refunds rent to owner)
/// - `4`: `SetArchived { archived }`
/// - `5`: `CloseBoard` (returns rent to owner, writes close marker and closes account)
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    match decode_ix::<TodoIx>(data)? {
        TodoIxRef::CreateBoard { title } => create_board(program_id, accounts, title),
        TodoIxRef::AddTask { due_at, body, tag } => {
            add_task(program_id, accounts, due_at, body, tag)
        }
        TodoIxRef::UpdateTask(params) => update_task(program_id, accounts, params),
        TodoIxRef::PruneCompleted => prune_completed(program_id, accounts),
        TodoIxRef::SetArchived { archived } => set_archived(program_id, accounts, archived),
        TodoIxRef::CloseBoard => close_board(program_id, accounts),
    }
}

#[inline(never)]
fn create_board(program_id: &Address, accounts: &mut [AccountView], title: &str) -> ProgramResult {
    let [board, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    check_str_max(title, logic::MAX_TITLE_BYTES)?;

    let owner_addr = *require_signer(owner)?;
    require_distinct(&[board.address(), &owner_addr])?;
    let pda_seeds: [&[u8]; 2] = [BOARD_SEED, owner_addr.as_ref()];
    let bump = require_canonical_pda(board.address(), program_id, &pda_seeds)?;

    // `pinocchio::create` handles pre-funded PDAs so sending 1 lamport up front
    // cannot block board creation.
    let _h = pinocchio::create::<Board>(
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
) -> ProgramResult {
    require_authority(stored_owner, owner_addr)?;
    require_pda(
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
    due_at: FixedOption<i64>,
    body: &str,
    tag: Option<&str>,
) -> ProgramResult {
    let [board, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    check_str_max(body, logic::MAX_BODY_BYTES)?;
    if let Some(t) = tag {
        check_str_max(t, logic::MAX_TAG_BYTES)?;
    }

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    require_distinct(&[&board_addr, &owner_addr])?;

    // Authorise owner and check archive state on open before growing or writing.
    let mut h = pinocchio::open::<Board>(board, program_id, |board| {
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
    })?;
    h.edit_grow(
        Payer::Signer {
            payer,
            system_program,
        },
        |mut board| {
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
        },
    )?;
    let _ = h.trim(Some(payer))?;
    Ok(())
}

#[inline(never)]
fn update_task(
    program_id: &Address,
    accounts: &mut [AccountView],
    params: UpdateTaskParamsRef<'_>,
) -> ProgramResult {
    let [board, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let index = params.index();
    let new_status = params.status()?;
    let new_body = params.body()?;
    if let Some(body) = new_body {
        check_str_max(body, logic::MAX_BODY_BYTES)?;
    }
    let new_tag_action = match params.tag()? {
        TagActionRef::Keep => None,
        TagActionRef::Clear => Some(None),
        TagActionRef::Set { value } => {
            check_str_max(value, logic::MAX_TAG_BYTES)?;
            Some(Some(value))
        }
    };

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    require_distinct(&[&board_addr, &owner_addr])?;

    let needs_grow = new_body.is_some() || matches!(new_tag_action, Some(Some(_)));

    // Authorise owner and check task bounds on open before growing or writing.
    let mut h = pinocchio::open::<Board>(board, program_id, |board| {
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
    })?;
    let apply_update = |mut board: BoardMut<'_>| {
        let mut task = board.tasks().at_mut(index)?;
        task.set_status(new_status);
        if let Some(body) = new_body {
            task.rb().body()?.set(body)?;
        }
        if let Some(tag_opt) = new_tag_action {
            task.rb().tag()?.set(tag_opt)?;
        }
        Ok(())
    };
    let funding = Payer::Signer {
        payer,
        system_program,
    };
    if needs_grow {
        h.edit_grow(funding, apply_update)?;
    } else {
        h.reserve(0, funding)?;
        h.edit(apply_update)?;
    }
    if new_body.is_some() || new_tag_action.is_some() {
        let _ = h.trim(Some(payer))?;
    }
    Ok(())
}

#[inline(never)]
fn prune_completed(program_id: &Address, accounts: &mut [AccountView]) -> ProgramResult {
    let [board, owner] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    require_distinct(&[&board_addr, &owner_addr])?;

    let mut h = pinocchio::open::<Board>(board, program_id, |board| {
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
    })?;
    h.edit(|mut board| {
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
    let _ = h.trim(Some(owner))?;
    Ok(())
}

#[inline(never)]
fn set_archived(
    program_id: &Address,
    accounts: &mut [AccountView],
    archived: bool,
) -> ProgramResult {
    let [board, owner] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    require_distinct(&[&board_addr, &owner_addr])?;

    // Edits only a fixed field: no resize or System CPI.
    let mut h = pinocchio::open::<Board>(board, program_id, |board| {
        verify_board_access(
            board.owner(),
            board.bump(),
            &owner_addr,
            &board_addr,
            program_id,
        )
    })?;
    h.edit(|mut board| {
        board.set_archived(archived);
        Ok(())
    })
}

#[inline(never)]
fn close_board(program_id: &Address, accounts: &mut [AccountView]) -> ProgramResult {
    let [board, owner, destination] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    let owner_addr = *require_signer(owner)?;
    let board_addr = *board.address();
    let destination_address = *destination.address();
    require_distinct(&[&board_addr, &owner_addr])?;
    require_distinct(&[&board_addr, &destination_address])?;

    // Check both the signer and the rent refund destination before closing.
    // Returning Err leaves the account data, owner, and lamports untouched.
    let h = pinocchio::open::<Board>(board, program_id, |board| {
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
    })?;
    h.close(destination)
}
