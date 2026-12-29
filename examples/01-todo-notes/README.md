# 01-todo-notes

A 5-minute starter program that packs a board title and an unbounded list of variable-length tasks into one PDA (program-owned address) per user instead of truncating to `[u8; 64]` or spawning one PDA per item. Task statuses edit in place with zero resizes or CPIs (cross-program calls), pruning completed tasks shrinks the account and refunds rent, and the workspace walks through the full Rust -> Solana bytecode -> `@solana/kit` loop.

## Account layout

Each owner gets one `Board` PDA (`seeds = ["board", owner]`) with a 54-byte fixed prefix (`16 B` Blubber header + `38 B` fixed fields) followed by two variable-length fields (`title` and `tasks`):

```text
+-----------------------------------------------------------------+
| Board PDA   seeds: ["board", owner]   min size: 62 B            |
+-----------------------------------------------------------------+
| Fixed prefix (54 B) - filterable via RPC `where:` & dataSlice   |
|   16 B  Blubber header                                          |
|   32 B  owner: Address                                          |
|    1 B  bump: u8                                                |
|    1 B  archived: bool                                          |
|    4 B  next_id: u32                                            |
+-----------------------------------------------------------------+
| Variable tail                                                   |
|   title: Str                        (UTF-8, max 128 B)          |
|   tasks: List<Task>                                             |
|     +-- 48 B fixed prefix per Task:                             |
|           4 B  id: u32                                          |
|           9 B  due_at: FixedOption<i64>   (fixed slot)          |
|          35 B  status: TaskStatus         (fixed, padded enum)  |
|     +-- variable fields per Task:                               |
|          body: Str                        (UTF-8, max 512 B)    |
|          tag:  Option<Str>                (1 B if None, <=64 B) |
+-----------------------------------------------------------------+
```

## What to steal

- **Zero-resize status edits:** Marking `TaskStatus` (`Open`, `Blocked { reason_code, blocked_by }`, `Done { completed_at }`) as `#[blubber::record(fixed, padded)]` pads every variant to `35 B`. `UpdateTask` passes `Grow::None` whenever `body` and `tag` don't grow, switching statuses in place with zero resizes and zero System CPIs.
- **Authorise before growing, then trim surplus:** `AddTask` checks `owner` and `!archived` inside `.authorize(...)` before any resize or rent transfer, requests conservative spare bytes (`logic::add_task_headroom`), pushes the task, and trims the account back to exact fit, refunding surplus rent safely via `RefundPolicy::IfRentExempt(payer)` even if `payer` holds 0 lamports.
- **Dust-proof creation & pinned close:** `CreateBoard` uses `pinocchio::create` so sending 1 lamport to a PDA beforehand can't brick setup. `CloseBoard` pins the refund destination to `board.owner`, blocks closing non-empty active boards, writes a permanent closed marker (`[0xFF; 8]`), and drains all rent back to the owner.
- **Fast RPC filtering on fixed fields:** Because `owner` and `archived` live in the 54-byte fixed prefix, the generated TypeScript client (`ts/schema.ts`) can query `boardKit.fetchProgram(client, { where: { owner, archived: false } })` or stream just the 54-byte headers with `fetchProgramFixedPrefixes`.

## Instructions

| Instruction | What it does |
| --- | --- |
| `0` `CreateBoard` | Creates the owner's `Board` PDA with `title` and an empty `tasks` list. |
| `1` `AddTask` | Authorises `owner` and `!archived`, grows, appends an `Open` task, increments `next_id`, and trims excess rent back to `payer`. |
| `2` `UpdateTask` | Updates `status`, optional `body`, and `tag` (keep / clear / set); skips resize when text doesn't grow. |
| `3` `PruneCompleted` | Removes all `Done` tasks in place, shrinks the account, and refunds freed rent to `owner`. |
| `4` `SetArchived` | Toggles `archived` in place (`Grow::None`, zero CPIs). |
| `5` `CloseBoard` | Requires `destination == owner` and an empty or archived board, then writes the closed marker and returns all rent. |

## Run the checks

Peak SBF stack frame: `1,728 B` (`<= 3,840 B` gate).

```bash
cargo test -p blubber-example-todo-notes
bash scripts/sbf-stack-check.sh v3
SBF_OUT_DIR="$PWD/target/sbf-out" cargo test -p blubber-example-todo-notes --features sbf-tests
SBF_OUT_DIR="$PWD/target/sbf-out" REQUIRE_SBF=1 npm test --workspace=@blubber-examples/todo-notes
```
