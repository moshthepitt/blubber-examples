# Security

Pinocchio doesn't run Anchor's account checks for you. If a handler skips a signer check, a PDA check or a duplicate-account check, Solana will run the instruction anyway.

These examples split safety into two layers: checks Blubber runs on every account open, edit and close, and checks each handler runs through [`crates/pinocchio-guard`](crates/pinocchio-guard/src/lib.rs).

## Checks Blubber runs

Every call to `pinocchio::read*`, `pinocchio::edit*`, `pinocchio::create`, `pinocchio::trim` and `pinocchio::close` checks:

- **Account state** - the account is owned by this program, isn't executable, has non-zero lamports (which blocks same-transaction revival of closed accounts), is writable for edits and has no conflicting runtime borrow.
- **Account header** - the 8-byte discriminator and used byte length match the Rust schema before any resize happens.
- **Creation and growth** - the account meets rent exemption, stays within Solana's 10,240-byte single-transaction growth limit and 10 MiB max size, uses the real executable System Program, and verifies that the state account isn't the same account as the payer, refund recipient or System Program.
- **Pre-funded PDAs** - `pinocchio::create` handles accounts that already hold lamports, so sending 1 lamport to a PDA before creation can't block initialisation.
- **Closing** - `pinocchio::close` verifies owner, writability, discriminator, that `state` and `recipient` aren't the same account, and recipient rent exemption, moves all lamports with checked addition, and calls Pinocchio's `AccountView::close()` to clear owner, lamports and data length so the runtime zeroes and reclaims the account.
- **Memory safety** - `blubber`, `blubber-core`, `blubber-derive`, `pinocchio-guard` and every example program forbid `unsafe` (`#![forbid(unsafe_code)]`).

## Checks each handler runs

Each instruction handler uses `pinocchio-guard` for application rules Blubber can't infer on its own:

- **Signers and authorities** - `require_signer` checks that an account signed the transaction, and `require_authority` matches that signer against the stored authority. `01-todo-notes` and `02-allowlist-vault` close handlers pin the rent refund destination to the stored owner or authority; `04-clob`'s `CloseMarket` verifies `authority` signed and lets it send rent to any distinct `recipient`.
- **Closing a market without seizing active user funds** - `04-clob`'s authority can never cancel or seize non-empty user orders or balances, so active seats always stay withdrawable by their owners. Authority eviction in `CloseSeat` works only on empty seats (`base_free == 0 && base_locked == 0 && quote_free == 0 && quote_locked == 0 && open_orders == 0`) while paused, and permanently latches `closing = true` so the authority can't repeatedly pause, evict seats and harvest pooled growth rent. Operators should size `base_lot_size` and `quote_lot_size` to price out dust spam.
- **PDAs** - creation handlers derive canonical bumps with `require_canonical_pda` (`find_program_address`) and store them in the account. `01-todo-notes`, `02-allowlist-vault` and `03-launchpad` re-check addresses on later instructions with `require_pda_address_with_bump`.
- **CLOB creation-time PDA trust boundary** - `04-clob`'s `CreateMarket` scopes `MarketHeader` to `[b"market", authority, base_mint, quote_mint, params_seed]`, blocking mint-pair squatting and stopping a closed market from being recreated at the same address with altered parameters. It verifies canonical PDAs for `market`, `bids`, `asks`, `seats`, `base_vault` and `quote_vault`, creates both SPL Token vaults via `CreateIdempotent` and validates them with `require_spl_token_vault_ata`. Because those stored addresses are immutable after creation and Blubber checks program ownership, discriminator and non-closed state on every open, later `04-clob` instructions check `stored_market == market.address()` on child PDAs and match `vault.address()` against `MarketHeader` alongside `require_spl_token_account` - which avoids recomputing SHA-256 PDA hashes on every fill.
- **Duplicate accounts** - `require_distinct` rejects passing the same account in two roles, such as source and destination token accounts, curve and fee vault, or CLOB market, books, seats and vaults.
- **CPI targets** - `require_program` checks both the address and executable flag before calling SPL Token, the Associated Token Account program or the System Program.
- **SPL Token accounts** - `require_spl_token_account` checks that an account is owned by SPL Token, is initialised, isn't frozen, holds the expected mint and has the expected owner. Program vault ATAs are checked with `require_spl_token_vault_ata`, which also checks the canonical ATA address from the stored bump and rejects any delegate or close authority.
- **Separate SOL reserve vault** - `03-launchpad` holds buyers' SOL reserves in a dedicated System-owned PDA (`[b"sol_vault", mint]`) instead of mixing them with `Curve`'s rent balance, so post-buy account growth charges `payer` instead of absorbing buyer reserves.
- **Pre-created token accounts and vault closure** - `02-allowlist-vault` and `04-clob` create vault Associated Token Accounts with `CreateIdempotent`, so pre-creating a vault token account can't block setup. `04-clob`'s `CloseMarket` sweeps any unsolicited vault dust above 0 to any `authority`-owned SPL Token account for `base_mint` and `quote_mint` (validating each destination only when its vault holds dust, so a frozen or missing destination can't block closing a zero-dust market), then closes both vaults before closing the four Blubber PDAs.
- **Order, fee and pause guards** - `04-clob` rejects asks where `quote_atoms + taker_fee` overflows `u64`, rejects bids whose single-lot quote notional would be fully consumed by `taker_fee` (`q1 <= fee1`), and requires `min_out_atoms > 0` on `Swap`. While paused, cancel-only `BatchUpdate` (`post_len == 0`) stays open alongside `CancelOrder`, `Withdraw` and `CloseSeat`, and any net-zero or net-shrinking `BatchUpdate` (`post_len <= cancel_len`) uses `Grow::None`.
- **Exact instruction parsing** - cursor helpers (`take_*`, `take_str`, `require_eof`) reject short payloads, invalid booleans, invalid UTF-8 and trailing bytes.
- **No panicking getters and post-CPI checks** - Blubber v0.5 getters never panic: fixed-prefix fields where every byte pattern is valid return their value directly, while constrained fixed fields, variable fields and iterators return `Result`. SPL Token CPI handlers (`02-allowlist-vault`'s claim handler and `04-clob`'s `Deposit`, `Withdraw`, `Swap` and `WithdrawFees` handlers) call `pinocchio::read` (full checked scan) after their SPL Token CPIs.

## Attacks covered by the tests

Every example's `tests/mollusk.rs` includes an adversarial exploit suite that checks both the exact `ProgramError` and that failed instructions leave every account untouched:

- Missing signer and wrong authority signer
- Account owned by another program, wrong discriminator or swapped account type
- Re-creating an already initialised account and using a non-canonical PDA bump
- Sending 1 lamport to a PDA before creation and pre-creating the vault ATA before setup (both must succeed)
- Passing the same account twice in different roles
- Touching a zero-lamport closed account and redirecting close rent to an attacker
- Passing a fake System Program, fake SPL Token Program or fake Associated Token Account program
- Wrong token mint, same or uninitialised mints, decoy non-ATA vault token account, frozen token account, claiming above quota, claiming after expiry, acting while paused, breaking slippage limits, graduating early, re-graduating and launching a curve without the mint signing
- CLOB orderbook attacks (`04-clob`) - unauthorised maker cancel hijack, crossing `PostOnly` (maker-only) orders (`PlaceOrder` and `BatchUpdate`), unfilled `FillOrKill` orders, dust bids consumed by fees, asks with overflowing quote plus fee, self-trade abort (including wallet `Swap`), `Swap` zero-fill, `min_out_atoms == 0`, `max_in_atoms` and `min_out_atoms` slippage violations, `ReclaimRent` below the 4,096-byte minimum spare threshold, closing a seat with open orders or non-zero balances, unauthorised or unpaused seat eviction, and closing a market with remaining orders, seats or unwithdrawn fees
- Trailing bytes in instruction data, underfunded rent, and SBF stack frames over 3,840 bytes or any 4,096-byte LLVM stack diagnostic (`scripts/sbf-stack-check.sh`)

## What Verus checks (and does not check)

| Layer | Tool | What it checks |
| --- | --- | --- |
| Blubber storage core (`blubber-core`) | Verus (`--no-cheating`), Kani, Miri, fuzzing | Byte layout, bounds, UTF-8, sorted maps and no UB (see [`ASSURANCE.md`](https://github.com/moshthepitt/blubber/blob/v0.5.0/ASSURANCE.md)) |
| `02-allowlist-vault/src/logic.rs` | Verus (`--no-cheating`) | Single-step transition invariants under the vault and quota preconditions: `total_claimed <= total_allocated`, `claimed <= max_amount`, exact totals and expiry preservation across upsert, claim and revoke, close safety, and no `u64` overflow |
| `04-clob/src/logic.rs` | Verus (`--no-cheating`) | One-to-one price-time key round-trips and strict tail ordering (`encode_bid_key` and `encode_ask_key`), exact additive lot and ceiling taker-fee arithmetic, `MAX_OPEN_ORDERS_PER_SEAT` cap, ask overflow and dust-bid fee guards, base, quote and fee custody conservation across deposit, lock, cancel, distinct fill, self-trade, wallet swap and withdraw, seat-closeability and 4,096-byte rent-reclaim guards, and end-to-end lifecycle conservation |
| `01-todo-notes`, `02-allowlist-vault`, `03-launchpad` and `04-clob` properties | `proptest` | Next task ID overflow, spare-capacity sizing, allowlist map conservation (`sum(quota_remaining) == vault_outstanding`), that `virtual_sol * virtual_tokens` never drops on buys, and CLOB key ordering, split-fill quote additivity, taker-fee bounds, and stateful multi-trader vault conservation across arbitrary trading sequences |
| Rust and TypeScript schema match | `xtask codegen --check`, `.assertContract()` | Exact discriminator, minimum account length and generated schema match between `rustc` (`export_schema_json`) and `ts/schema.ts` |
| Entrypoints, PDAs, CPIs, rent and runtime | Mollusk and `@solana/kit-plugin-litesvm` | Outside Verus; tested against the compiled `.so` binaries |

Verus checks `02-allowlist-vault/src/logic.rs` and `04-clob/src/logic.rs` directly instead of separate proof files, so the code being proved is the exact Rust compiled into the SBF binaries.
