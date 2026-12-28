# 01-todo-notes

Per-owner on-chain task board built with Pinocchio (`0.12`) and Blubber (`0.6.0`) on `@solana/kit`.

The program enforces `#![forbid(unsafe_code)]`, runs with no heap allocator (`blubber::entrypoint!`), and stays well within the `3,840 B` SBF stack-frame gate on both `v0` and `v3`.

## When to pick this

Start with `01-todo-notes` when you want the smallest complete program showing:

- Growable UTF-8 strings (`Str`) and variable-width records (`FlatList<Task>`) inside one account
- Fixed-width padded enums (`#[blubber::record(fixed, padded)]` on `TaskStatus`) edited in place without shifting bytes
- When to use `Option<Str>` (1 byte when `None`) vs `FixedOption<i64>` (fixed 9-byte slot)
- Authorising before growing with `pinocchio::account::<Board>(state, id).authorize(...).grow(...).edit(...)`
- Shrinking an account and refunding freed rent lamports safely with `trim(RefundPolicy::IfRentExempt(recipient))`
- Closing an account safely with tombstone `close` while pinning the refund destination
- Fixed-field RPC `memcmp` filters (`where: { owner, archived: false }`) and fixed-prefix fetches

## Account layout

Every owner gets one `Board` PDA (`seeds = [b"board", owner]`) holding a 54-byte fixed prefix (`16 B` header + `38 B` fixed fields) followed by two variable-width fields (`title` and `tasks`).

```text
+-------------------------------------------------------------------+
| Board PDA                                                         |
| seeds: ["board", owner]                                           |
| discriminator: e389c9ab6c33c0b0   MIN_ACCOUNT_LEN: 62 B           |
+-------------------------------------------------------------------+
| Fixed prefix (54 B)                                               |
|   16 B  Blubber header (disc, used_len, version, flags, edit_gen) |
|   32 B  owner: Address                                            |
|    1 B  bump: u8                                                  |
|    1 B  archived: bool          (filterable via RPC `where:`)     |
|    4 B  next_id: u32                                              |
+-------------------------------------------------------------------+
| Variable tail                                                     |
|   title: Str                    (UTF-8, max 128 B)                |
|   tasks: FlatList<Task>                                           |
|     +-- Task (#[blubber::record])                                 |
|         48 B fixed prefix:                                        |
|           4 B  id: u32                                            |
|           9 B  due_at: FixedOption<i64>  (zeroed when None)       |
|          35 B  status: TaskStatus        (fixed, padded)          |
|         variable fields:                                          |
|           body: Str                      (UTF-8, max 512 B)       |
|           tag: Option<Str>               (1 B when None, <= 64 B) |
+-------------------------------------------------------------------+
```

### Padded fixed enums vs variable fields

- `TaskStatus` has three variants (`Open = 0`, `Blocked { reason_code: u16, blocked_by: Address } = 1`, `Done { completed_at: i64 } = 2`). Marking it `#[blubber::record(fixed, padded)]` pads every slot to `35 B` (`1 B` tag + `34 B` widest variant), so `UpdateTask` can switch a task's status in place with `Grow::None` whenever `body` and `tag` do not grow.
- `due_at: FixedOption<i64>` takes a fixed `9 B` so deadlines stay in the fixed part of `Task`. `tag: Option<Str>` is variable-width, costing only `1 B` when `None`.

## Tasks and traps

| Task | Trap to avoid | Correct behaviour |
| --- | --- | --- |
| Initialise a board on a PDA someone pre-funded with 1 lamport | Using `CreateAccount` directly and getting bricked by dust | `CreateBoard` calls `pinocchio::create`, which handles pre-funded PDAs cleanly. |
| Append a task without guessing exact offset-table overhead | Under-allocating spare bytes or leaving excess rent locked in the account | `AddTask` authorises `owner` before growing, requests `logic::add_task_headroom` (`4 + 48 + 4 + body_len + tag_bytes + 16`), pushes the task, and calls `trim(RefundPolicy::IfRentExempt(payer))` to shrink to `used_len` and refund surplus rent. |
| Update only a task's status (or mark it `Done`) | Triggering a resize or System CPI on fixed-width edits | `UpdateTask` passes `Grow::None` whenever `new_body` is `None` and `tag_action` is not `Set`, editing `TaskStatus` in place with zero CPIs. |
| Refund rent to a 0-lamport or dust-funded recipient on shrink | Refunding a few lamports into a 0-lamport account and failing runtime rent exemption | `RefundPolicy::IfRentExempt(recipient)` checks Solana's rent-exempt floor automatically and skips the lamport transfer if the recipient would remain below rent-exempt. |
| Edit or prune an archived board | Assuming `archived` is only a UI flag | `AddTask`, `UpdateTask` and `PruneCompleted` check `archived` in `.authorize(...)` before any resize and return `TodoError::BoardArchived` (`0x1001`). |
| Close a board with active tasks or redirect rent | Closing a live board before archiving/pruning, or passing a third-party `destination` | `CloseBoard` pins `destination` to `board.owner` (`require_authority(b.owner(), &dest_addr)`) and rejects non-empty unarchived boards with `ErrorKind::Unauthorized`. |
| Filter active boards over RPC | Fetching every board's task list just to check `archived` | Use `boardKit.fetchProgram(client, { where: { owner, archived: false } })` or `boardKit.fetchProgramFixedPrefixes` to stream only the 54-byte prefix. |

## Instructions

| Opcode | Name | Signers | Key accounts | Behaviour |
| --- | --- | --- | --- | --- |
| `0` | `CreateBoard` | `owner`, `payer` | `board`, `owner`, `payer`, System | Derives canonical `Board` PDA, creates account with `archived = false`, `next_id = 0`, `title`, and empty `tasks`. |
| `1` | `AddTask` | `owner`, `payer` | `board`, `owner`, `payer`, System | Authorises `owner` and checks `!archived` before resizing, grows by `add_task_headroom`, appends an `Open` `Task`, increments `next_id` with checked overflow, and trims surplus headroom back to `payer`. |
| `2` | `UpdateTask` | `owner`, `payer` | `board`, `owner`, `payer`, System | Authorises `owner`, checks `!archived` and `index < tasks.len()` before resizing, updates `status`, optional `body`, and `tag_action` (`0`=keep, `1`=clear, `2`=set); trims if text or tag changed. |
| `3` | `PruneCompleted` | `owner` | `board`, `owner` | Rejects archived boards, walks `tasks` in reverse removing every `TaskStatus::Done` entry with `Grow::None`, then trims and refunds freed rent lamports to `owner`. |
| `4` | `SetArchived` | `owner` | `board`, `owner` | Fixed-field toggle with `Grow::None` (zero resize, zero System CPI). |
| `5` | `CloseBoard` | `owner` | `board`, `owner`, `destination` | Requires `destination == board.owner` and either `tasks.is_empty()` or `archived == true`, then writes tombstone, drains rent and closes the account. |

### Custom error codes (`TodoError`)

Disjoint from Blubber's `0xB100+` error codes:

- `0x1001` `BoardArchived`
- `0x1002` `TaskNotFound`

## Security and tests

Handler checks use `blubber::guard::*` on top of Blubber's account header, owner, writability and borrow checks (see [`SECURITY.md`](../../SECURITY.md)):

- **Property tests (`tests/contract.rs`)** - checks `ts/schema.ts` against `rustc` (`export_schema_json`), exercises host `Board::init`/`edit`/`open_verified` lifecycle, and runs `proptest` verifying `logic::next_task_id` overflow safety and that `logic::add_task_headroom` covers every encoded task growth.
- **Mollusk SBF and exploit suite (`tests/mollusk.rs`)** - tests the full create -> add -> update -> prune/refund -> archive -> close lifecycle plus adversarial cases: pre-funded 1-lamport dust PDA, missing signer, wrong authority, cross-user PDA substitution, non-canonical bump, re-init, wrong owner, bad discriminator, zero-lamport closed account revival, unauthorised close destination, `board == owner` aliasing, fake System Program, trailing instruction bytes, rent shortfall, and mutating an archived board.

## TypeScript SDK

- `ts/schema.ts` - generated by `blubber-codegen` with `.assertContract({ discriminatorHex: 'e389c9ab6c33c0b0', minAccountLen: 62, fixedPrefixLen: 38 })` and `createBoardKit(programId)` (`fetch`, `decode`, `decodeFixedPrefix`, `fetchProgram`, `fetchProgramFixedPrefixes`, `view`).
- `ts/client.ts` - exports `findBoardPda` and typed `@solana/kit` builders (`createBoardInstruction`, `addTaskInstruction`, `updateTaskInstruction`, `markTaskDoneInstruction`, `pruneCompletedInstruction`, `setArchivedInstruction`, `closeBoardInstruction`).
- `ts/e2e.test.ts` - off-chain codec round-trip test and live LiteSVM E2E covering all 6 instructions, `where:` filters, fixed-prefix decoding, shrink + rent refund on prune, and account close.

## Run the checks

```bash
# Schema contract check and host + proptest suite
cargo run -p xtask -- codegen --check
cargo test -p blubber-example-todo-notes

# SBF v3 build, 3,840-byte stack check, and Mollusk SBF + exploit suite
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-todo-notes --features sbf-tests

# TypeScript typecheck and live LiteSVM E2E
npm run typecheck --workspace=@blubber-examples/todo-notes
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/todo-notes
```
