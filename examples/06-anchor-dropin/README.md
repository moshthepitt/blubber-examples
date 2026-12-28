# 06-anchor-dropin

Cut Anchor account rent 80–90% in 20 lines — without leaving Anchor or changing Program Derived Address (PDA) addresses.

Anchor programs commonly pre-allocate fixed `#[account(zero_copy)]` slabs (`[Entry; 256]`) to avoid Borsh `Vec` deserialization blowups. Every PDA pays rent for all 256 slots on day one, even when it holds 5 or 20 entries.

Because [`blubber`](https://crates.io/crates/blubber) (`0.6.0`) operates directly on `&[u8]` and `&mut [u8]` with `#![forbid(unsafe_code)]`, you can drop it straight into an existing Anchor `#[program]` handler via `try_borrow_mut_data()?` — no storage wrapper traits, no framework rewrite, and no PDA migration.

Unlike examples `01` through `05` (which compile to standalone Pinocchio `.so` programs), this crate is a drop-in library you call from your own Anchor program so it stays independent of any specific `anchor-lang` version.

## Verified rent savings

Computed in [`tests/anchor_dropin.rs`](tests/anchor_dropin.rs) using Solana's standard rent formula `((bytes + 128) * 6,960) / 1e9` SOL, comparing a `10,280 B` fixed `#[account(zero_copy)]` slab (`8 B` Anchor discriminator + `32 B` authority + `256 * 40 B` `(Pubkey, u64)` slots) against `TreasuryLedger` (16 B account header + `FlatMap<Address, u64>` + empty `ChunkedList<Str>`):

| Active entries | Legacy fixed slab | `TreasuryLedger` (Blubber) | Legacy rent | Blubber rent | Rent saved |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 10,280 B | 62 B | 0.07244 SOL | 0.00132 SOL | **98.2%** |
| 5 | 10,280 B | 262 B | 0.07244 SOL | 0.00271 SOL | **96.3%** |
| 20 | 10,280 B | 862 B | 0.07244 SOL | 0.00689 SOL | **90.5%** |
| 50 | 10,280 B | 2,062 B | 0.07244 SOL | 0.01524 SOL | **79.0%** |

Migrating an existing 20-entry `10,280 B` slab in place to `TreasuryLedger` (plus an 8-byte `"migrated"` note in `ChunkedList<Str>` -> `876 B`) immediately refunds **65,451,840 lamports (`0.06545 SOL`, 90.4%)** to the authority at the same PDA address.

## 20-line Anchor handler wiring

Keep your existing Anchor `#[program]`, PDA seeds, Cross-Program Invocations (CPIs) and Anchor accounts. For the account backed by Blubber, pass an `AccountInfo` with `owner = crate::ID` and borrow `&mut [u8]`:

```rust
use anchor_lang::prelude::*;
use blubber::Address;
use blubber_example_anchor_dropin::{migrate_zero_copy_slab, transfer_with_fee};

#[program]
pub mod treasury {
    use super::*;

    pub fn transfer(
        ctx: Context<EditLedger>,
        from: Pubkey,
        to: Pubkey,
        fee_vault: Pubkey,
        amount: u64,
        memo: String,
    ) -> Result<()> {
        // Grow with Anchor's `realloc` constraint or `AccountInfo::resize` when `memo` needs space.
        let mut data = ctx.accounts.ledger.try_borrow_mut_data()?;
        transfer_with_fee(
            &mut data,
            Address::new_from_array(ctx.accounts.authority.key().to_bytes()),
            Address::new_from_array(from.to_bytes()),
            Address::new_from_array(to.to_bytes()),
            Address::new_from_array(fee_vault.to_bytes()),
            amount,
            &memo,
        )
        .map_err(|_| error!(ErrorCode::BlubberError))?;
        Ok(())
    }

    pub fn migrate_slab(ctx: Context<EditLedger>, fee_bps: u16, note: String) -> Result<()> {
        let receipt = {
            let mut data = ctx.accounts.ledger.try_borrow_mut_data()?;
            migrate_zero_copy_slab(
                &mut data,
                Address::new_from_array(ctx.accounts.authority.key().to_bytes()),
                fee_bps,
                &note,
            )
            .map_err(|_| error!(ErrorCode::BlubberError))?
        }; // Drop data borrow before resizing the account.

        let ledger = &ctx.accounts.ledger;
        let authority = &ctx.accounts.authority;
        ledger.resize(receipt.new_len)?; // or `realloc(receipt.new_len, false)` on older Anchor

        // Compute actual surplus from the live Rent sysvar and verify checked math + recipient floor.
        let rent = Rent::get()?;
        let min_balance = rent.minimum_balance(receipt.new_len);
        let surplus = ledger.lamports().saturating_sub(min_balance);
        if surplus > 0
            && authority.lamports().saturating_add(surplus)
                >= rent.minimum_balance(authority.data_len())
        {
            let mut ledger_lamports = ledger.try_borrow_mut_lamports()?;
            let mut auth_lamports = authority.try_borrow_mut_lamports()?;
            **ledger_lamports = ledger_lamports
                .checked_sub(surplus)
                .ok_or(error!(ErrorCode::Overflow))?;
            **auth_lamports = auth_lamports
                .checked_add(surplus)
                .ok_or(error!(ErrorCode::Overflow))?;
        }
        Ok(())
    }
}

#[derive(Accounts)]
pub struct EditLedger<'info> {
    /// CHECK: Owner, non-executable, non-closed, and distinctness checked by Anchor;
    /// discriminator, header flags, bounds, and stored authority checked by Blubber.
    #[account(
        mut,
        owner = crate::ID,
        constraint = !ledger.executable && ledger.lamports() > 0 && ledger.key() != authority.key()
    )]
    pub ledger: AccountInfo<'info>,
    #[account(mut)]
    pub authority: Signer<'info>,
}
```

## Two same-PDA migration paths

Both paths keep the exact same PDA address and seeds, validate legacy data before modifying bytes (failed migrations write zero bytes), zero trailing spare bytes, and write Blubber's 8-byte account discriminator last:

1. **Matching Borsh layout -> `blubber::transform::migrate_from_prefix` (`migrate_borsh_in_place`)**
   - Use this when your legacy Anchor Borsh account ends with a single fixed-width `Vec<T>` or sorted `BTreeMap<Pubkey, T>` (here `BalanceLedger` with `FlatMap<Address, u64>`).
   - Grow the account by `+8 B` (`AccountInfo::resize(old_len + 8)`) so the 8-byte Anchor discriminator expands into Blubber's 16-byte account header, then call `migrate_borsh_in_place`. The handler validates the trailing map bytes before shifting the payload right by 8 bytes in place with no heap copies.
2. **Fixed-capacity `#[account(zero_copy)]` slab or new fields -> `blubber::transform::write_migrated_slice` (`migrate_zero_copy_slab`)**
   - Use this when shrinking a bloated fixed array (`[Entry; 256]`) or changing layout (here adding `notes: ChunkedList<Str>` in `TreasuryLedger`).
   - Decode the legacy slots, write compact Blubber bytes in place, drop the borrow, call `AccountInfo::resize(receipt.new_len)`, compute the rent surplus against `Rent::get()?.minimum_balance(receipt.new_len)`, and refund that surplus to the authority.

## Generated TypeScript + Codama adapters

`xtask` generates both [`ts/schema.ts`](ts/schema.ts) (`@solana/kit` helpers) and [`ts/codama-accounts.ts`](ts/codama-accounts.ts) (Codama custom-account-data adapter) straight from `rustc` metadata (`blubber::export_schema_json`), and [`ts/codec.test.ts`](ts/codec.test.ts) tests both round-trips.

Outside this workspace, you can generate the exact same files with the CLI:

```bash
blubber-codegen \
  --kit \
  --out-ts ts/schema.ts \
  --out-codama ts/codama-accounts.ts \
  --codama-schema-import ./schema.ts \
  blubber-schema.json
```

## What's in this example

- [`src/state.rs`](src/state.rs) — `TreasuryLedger` (`FlatMap<Address, u64>` + `ChunkedList<Str>`) and `BalanceLedger` (`FlatMap<Address, u64>`).
- [`src/lib.rs`](src/lib.rs) — `init_treasury`, `transfer_with_fee` (`get_disjoint_mut` across 3 keys + `notes().push`), `migrate_borsh_in_place`, `migrate_zero_copy_slab`, exact Solana rent helpers, and `export_anchor_schema_json`.
- [`tests/anchor_dropin.rs`](tests/anchor_dropin.rs) — 7 runnable tests verifying the rent table above, `try_borrow_mut_data` + `get_disjoint_mut` edits, the 16-byte header (`ver == 2` and `edit_gen`), both same-PDA migrations (including a pre-grown full 256-entry slab), zero writes on `Capacity` errors, and `schema.json` export.
- [`ts/`](ts/) — generated `schema.ts`, generated `codama-accounts.ts`, and `codec.test.ts`.

## Run tests and lints

```bash
# From the blubber-examples root:
cargo test -p blubber-example-anchor-dropin
cargo run -p xtask -- codegen --check
npm test --workspace=@blubber-examples/anchor-dropin
```
