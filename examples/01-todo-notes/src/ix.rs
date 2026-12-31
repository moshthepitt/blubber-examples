//! Typed Wire Format v2 instruction payloads for `01-todo-notes`.

use blubber::{FixedOption, Str};

use crate::state::TaskStatus;

/// Tag update operation for [`TodoIx::UpdateTask`].
#[blubber::record]
#[repr(u8)]
pub enum TagAction {
    Keep = 0,
    Clear = 1,
    Set { value: Str } = 2,
}

/// Parameters for [`TodoIx::UpdateTask`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct UpdateTaskParams {
    pub index: u32,
    pub status: TaskStatus,
    pub body: Option<Str>,
    pub tag: TagAction,
}

/// Typed instruction enum for `01-todo-notes` (`0..=5`).
#[blubber::record]
#[repr(u8)]
pub enum TodoIx {
    CreateBoard {
        title: Str,
    } = 0,
    AddTask {
        due_at: FixedOption<i64>,
        body: Str,
        tag: Option<Str>,
    } = 1,
    UpdateTask(UpdateTaskParams) = 2,
    PruneCompleted = 3,
    SetArchived {
        archived: bool,
    } = 4,
    CloseBoard = 5,
}
