# 01-todo-notes

Per-owner on-chain task board built with Pinocchio (`0.12`) and Blubber (`0.5.0`) on `@solana/kit`.

The program enforces `#![forbid(unsafe_code)]`, runs with no heap allocator (`no_allocator!()`), and keeps its peak SBF stack frame at `1,920 B` (`<= 3,840 B` gate on both `v0` and `v3`).

## When to pick this

Start with `01-todo-notes` when you want the smallest complete program showing:

- Growable UTF-8 strings (`Str`) and variable-width records (`List<Task>`) inside one account
- Fixed-width padded enums (`#[blubber(padded)]` on `TaskStatus`) edited in place without shifting bytes
- When to use `Option<Str>` (1 byte when `None`) vs `FixedOption<i64>` (fixed 9-byte slot)
- Shrinking an account and refunding freed rent lamports with `pinocchio::trim`
- Closing an account safely with `pinocchio::close` while pinning the refund destination
- Fixed-field RPC `memcmp` filters (`where: { owner, archived: false }`) and fixed-prefix fetches

## Account layout

Every owner gets one `Board` PDA (`seeds = [b"board", owner]`) holding a fixed 50-byte prefix followed by two variable-width fields (`title` and `tasks`).

```text
+-------------------------------------------------------------------+
| Board PDA                                                         |
| seeds: ["board", owner]                                           |
| discriminator: 359988b935b523f3   MIN_ACCOUNT_LEN: 58 B           |
+-------------------------------------------------------------------+
| Fixed prefix (50 B)                                               |
|   12 B  Blubber header (8 B discriminator + 4 B used_len)         |
|   32 B  owner: Address                                            |
|    1 B  bump: u8                                                  |
|    1 B  archived: bool          (filterable via RPC `where:`)     |
|    4 B  next_id: u32                                              |
+-------------------------------------------------------------------+
| Variable tail                                                     |
|   title: Str                    (UTF-8, max 128 B)                |
|   tasks: List<Task>                                               |
|     +-- Task (#[blubber::record])                                 |
|         48 B fixed prefix:                                        |
|           4 B  id: u32                                            |
|           9 B  due_at: FixedOption<i64>  (zeroed when None)       |
|          35 B  status: TaskStatus        (#[blubber(padded)])     |
|         variable fields:                                          |
|           body: Str                      (UTF-8, max 512 B)       |
|           tag: Option<Str>               (1 B when None, <= 64 B) |
+-------------------------------------------------------------------+
```

### `#[blubber(padded)]` vs variable fields

- `TaskStatus` has three variants (`Open = 0`, `Blocked { reason_code: u16, blocked_by: Address } = 1`, `Done { completed_at: i64 } = 2`). Marking it `#[blubber(padded)]` pads every slot to `35 B` (`1 B` tag + `34 B` widest variant), so `UpdateTask` can switch a task's status in place with `Grow::None` whenever `body` and `tag` do not grow.
- `due_at: FixedOption<i64>` takes a fixed `9 B` so deadlines stay in the fixed part of `Task`. `tag: Option<Str>` is variable-width, costing only `1 B` when `None`.

## Tasks and traps

| Task | Trap to avoid | Correct behaviour |
| --- | --- | --- |
| Initialise a board on a PDA someone pre-funded with 1 lamport | Using `CreateAccount` directly and getting bricked by dust | `CreateBoard` calls `pinocchio::create`, which handles pre-funded PDAs cleanly. |
| Append a task without guessing exact offset-table overhead | Under-allocating spare bytes or leaving excess rent locked in the account | `AddTask` requests `logic::add_task_headroom` (`4 + 48 + 4 + body_len + tag_bytes + 16`), pushes the task, and calls `pinocchio_guard::trim_with_safe_refund` to trim to `used_len` and refund surplus rent to `payer`. |
| Update only a task's status (or mark it `Done`) | Triggering a resize or System CPI on fixed-width edits | `UpdateTask` passes `Grow::None` whenever `new_body` is `None` and `tag_action` is not `Set`, editing `TaskStatus` in place with zero CPIs. |
| Refund rent to a 0-lamport or dust-funded recipient on shrink | Refunding a few lamports into a 0-lamport account and failing runtime rent exemption | `pinocchio_guard::trim_with_safe_refund` passes `Some(recipient)` to `pinocchio::trim` only when `recipient.lamports() >= Rent::minimum_balance(0)`. |
| Edit or prune an archived board | Assuming `archived` is only a UI flag | `AddTask`, `UpdateTask` and `PruneCompleted` check `archived` before any resize and return `TodoError::BoardArchived` (`0x1001`). |
| Close a board with active tasks or redirect rent | Closing a live board before archiving/pruning, or passing a third-party `destination` | `CloseBoard` pins `destination` to `board.owner` (`require_authority(b.owner(), &dest_addr)`) and rejects non-empty unarchived boards with `ErrorKind::Unauthorized`. |
| Filter active boards over RPC | Fetching every board's task list just to check `archived` | Use `fetchProgramBoards(client, programId, { where: { owner, archived: false } })` or `fetchProgramBoardFixedPrefixes` to stream only the 50-byte prefix. |

## Instructions

| Opcode | Name | Signers | Key accounts | Behaviour |
| --- | --- | --- | --- | --- |
| `0` | `CreateBoard` | `owner`, `payer` | `board`, `owner`, `payer`, System | Derives canonical `Board` PDA, creates account with `archived = false`, `next_id = 0`, `title`, and empty `tasks`. |
| `1` | `AddTask` | `owner`, `payer` | `board`, `owner`, `payer`, System | Authorises `owner` and checks `!archived` before resizing, grows by `add_task_headroom`, appends an `Open` `Task`, increments `next_id` with checked overflow, and trims surplus headroom back to `payer`. |
| `2` | `UpdateTask` | `owner`, `payer` | `board`, `owner`, `payer`, System | Authorises `owner`, checks `!archived` and `index < tasks.len()` before resizing, updates `status`, optional `body`, and `tag_action` (`0`=keep, `1`=clear, `2`=set); trims if text or tag changed. |
| `3` | `PruneCompleted` | `owner` | `board`, `owner` | Rejects archived boards, walks `tasks` in reverse removing every `TaskStatus::Done` entry with `Grow::None`, then trims and refunds freed rent lamports to `owner`. |
| `4` | `SetArchived` | `owner` | `board`, `owner` | Fixed-field toggle with `Grow::None` (zero resize, zero System CPI). |
| `5` | `CloseBoard` | `owner` | `board`, `owner`, `destination` | Requires `destination == board.owner` and either `tasks.is_empty()` or `archived == true`, then drains rent and closes the account via `pinocchio::close`. |

### Custom error codes (`TodoError`)

Disjoint from Blubber's `0xB101..=0xB122`:

- `0x1001` `BoardArchived`
- `0x1002` `TaskNotFound`

## Security and tests

Handler checks use [`pinocchio-guard`](../../crates/pinocchio-guard/src/lib.rs) on top of Blubber's account header, owner, writability and borrow checks (see [`SECURITY.md`](../../SECURITY.md)):

- **Property tests (`tests/contract.rs`)** - checks `ts/schema.ts` against `rustc` (`export_schema_json`), exercises host `Board::init`/`edit`/`read` lifecycle, and runs `proptest` verifying `logic::next_task_id` overflow safety and that `logic::add_task_headroom` covers every encoded task growth.
- **Mollusk SBF and exploit suite (`tests/mollusk.rs`)** - tests the full create -> add -> update -> prune/refund -> archive -> close lifecycle plus adversarial cases: pre-funded 1-lamport dust PDA, missing signer, wrong authority, cross-user PDA substitution, non-canonical bump, re-init, wrong owner, bad discriminator, zero-lamport closed account revival, unauthorised close destination, `board == owner` aliasing, fake System Program, trailing instruction bytes, rent shortfall, and mutating an archived board.

## TypeScript SDK

- `ts/schema.ts` - generated by `blubber-codegen --kit` with `.assertContract({ discriminatorHex: '359988b935b523f3', minAccountLen: 58 })`, `fetchBoard`, `decodeBoard`, `decodeBoardFixedPrefix`, `fetchProgramBoards` and `fetchProgramBoardFixedPrefixes`.
- `ts/client.ts` - exports `findBoardPda` and typed `@solana/kit` builders (`createBoardInstruction`, `addTaskInstruction`, `updateTaskInstruction`, `markTaskDoneInstruction`, `pruneCompletedInstruction`, `setArchivedInstruction`, `closeBoardInstruction`).
- `ts/e2e.test.ts` - off-chain codec round-trip test and live LiteSVM E2E covering all 6 instructions, `where:` filters, fixed-prefix decoding, shrink + rent refund on prune, and account close.

## Run the checks

```bash
# Schema contract check and host + proptest suite
cargo run -p xtask -- codegen --check
cargo test -p blubber-example-todo-notes --locked

# SBF v3 build, 3,840-byte stack check, and Mollusk SBF + exploit suite
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-todo-notes --features sbf-tests --locked

# TypeScript typecheck and live LiteSVM E2E
npm run typecheck --workspace=@blubber-examples/todo-notes
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/todo-notes
```
