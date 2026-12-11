//! Pure `#![no_std]` helpers shared by the SBF program and host property tests.

use blubber::ErrorKind;

use crate::state::TaskStatus;

/// Maximum UTF-8 byte lengths accepted per field, keeping growth well inside
/// Solana's single-transaction resize limit.
pub const MAX_TITLE_BYTES: usize = 128;
pub const MAX_BODY_BYTES: usize = 512;
pub const MAX_TAG_BYTES: usize = 64;

/// Return the next task ID, or an overflow error at `u32::MAX`.
#[inline(always)]
pub const fn next_task_id(current: u32) -> Result<u32, ErrorKind> {
    match current.checked_add(1) {
        Some(next) => Ok(next),
        None => Err(ErrorKind::ArithmeticOverflow),
    }
}

/// Whether a task should be kept during `PruneCompleted`.
#[inline(always)]
pub const fn keep_on_prune(status: TaskStatus) -> bool {
    !matches!(status, TaskStatus::Done { .. })
}

/// Upper-bound byte headroom needed to append one `Task` to `Board.tasks`.
///
/// Covers:
/// - 4 bytes for the list's offset table entry
/// - 48 bytes for fixed fields (`id: 4` + `due_at: 9` + `status: 35`)
/// - 4 bytes for `Task`'s two variable-field offsets (`body`, `tag`)
/// - `body.len()` + 1 byte `Option` tag + optional `tag.len()`
/// - 16 bytes of extra margin.
#[inline(always)]
pub const fn add_task_headroom(body_len: usize, tag_len: Option<usize>) -> usize {
    let tag_bytes = match tag_len {
        Some(n) => 1 + n,
        None => 1,
    };
    4 + 48 + 4 + body_len + tag_bytes + 16
}
