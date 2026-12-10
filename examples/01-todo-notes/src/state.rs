//! Blubber account and nested type schemas for the on-chain task board.
//!
//! `blubber-codegen` parses this file directly to generate `ts/schema.ts`.

use blubber::{Address, FixedOption, List, Str};

/// Fixed-width padded status enum (every variant occupies the same byte slot
/// on-chain, with inactive trailing bytes guaranteed zeroed).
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

/// One variable-width task stored inside `Board.tasks`.
#[blubber::schema]
pub struct Task {
    /// Monotonic per-board task identifier.
    pub id: u32,
    /// Fixed-width optional Unix deadline (always 9 bytes, zeroed when `None`).
    pub due_at: FixedOption<i64>,
    /// Current lifecycle state.
    pub status: TaskStatus,
    /// Variable-width UTF-8 task body edited in place without `#[max_len]`.
    pub body: Str,
    /// Variable-width optional tag (1 byte when `None`).
    pub tag: Option<Str>,
}

/// Per-owner on-chain task board PDA (`seeds = [b"board", owner]`).
#[blubber::schema(account)]
pub struct Board {
    /// Signer authorised to mutate and close this board.
    pub owner: Address,
    /// Canonical PDA bump stored on creation for cheap verification on edits.
    pub bump: u8,
    /// Fixed-prefix filter flag for RPC `memcmp` queries (`where: { archived: false }`).
    pub archived: bool,
    /// Next task ID to allocate.
    pub next_id: u32,
    /// Board title stored in the growable tail.
    pub title: Str,
    /// Growable list of variable-width tasks.
    pub tasks: List<Task>,
}
