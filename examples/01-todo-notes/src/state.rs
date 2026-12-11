//! Account and nested schemas for the on-chain task board.
//!
//! `blubber-codegen` reads this file directly to generate `ts/schema.ts`.

use blubber::{Address, FixedOption, List, Str};

/// Fixed-size status enum. Every variant uses the same byte width, with unused
/// padding bytes kept zeroed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, blubber::Fixed)]
#[repr(u8)]
#[blubber(padded)]
pub enum TaskStatus {
    /// Active task awaiting completion.
    Open = 0,
    /// Blocked on an external condition or collaborator.
    Blocked {
        reason_code: u16,
        blocked_by: Address,
    } = 1,
    /// Finished at the recorded Unix timestamp.
    Done { completed_at: i64 } = 2,
}

/// One task stored inside `Board.tasks`.
#[blubber::schema]
pub struct Task {
    /// Task number assigned sequentially per board.
    pub id: u32,
    /// Optional Unix deadline stored in a fixed 9-byte slot (zeroed when `None`).
    pub due_at: FixedOption<i64>,
    /// Current status.
    pub status: TaskStatus,
    /// UTF-8 task text edited in place with no fixed max length.
    pub body: Str,
    /// Optional UTF-8 tag (takes 1 byte when `None`).
    pub tag: Option<Str>,
}

/// Per-owner task board PDA (`seeds = [b"board", owner]`).
#[blubber::schema(account)]
pub struct Board {
    /// Signer allowed to edit and close this board.
    pub owner: Address,
    /// Canonical PDA bump saved on creation for cheap checks on later edits.
    pub bump: u8,
    /// Fixed field usable in RPC `memcmp` filters (`where: { archived: false }`).
    pub archived: bool,
    /// Next task ID to assign.
    pub next_id: u32,
    /// Board title.
    pub title: Str,
    /// Growable list of tasks.
    pub tasks: List<Task>,
}
