# 06-anchor-dropin

Stop paying `0.072 SOL` upfront for 256-slot `#[account(zero_copy)]` fixed-size arrays when most accounts only hold 5 or 20 entries. Because [`blubber`](https://crates.io/crates/blubber) (`0.6.0`) edits straight on `&[u8]` and `&mut [u8]` with zero `unsafe`, you can drop it into an existing Anchor handler via `try_borrow_mut_data()?`, cut account rent 80–90%, and migrate live accounts at the exact same PDA (program-owned address) — with no framework rewrite.

Unlike examples `01` through `05` (standalone Pinocchio `.so` programs), this crate is a plain Rust library you call from your own Anchor program so it stays decoupled from any specific `anchor-lang` version.

## Verified rent savings

Measured in [`tests/anchor_dropin.rs`](tests/anchor_dropin.rs) at `((bytes + 128) * 6,960) / 1e9` SOL, comparing a `10,280 B` fixed-size `#[account(zero_copy)]` array (`8 B` Anchor type tag + `32 B` authority + `256 * 40 B` `(Pubkey, u64)` slots) against `TreasuryLedger` (`FlatMap<Address, u64>` + empty `ChunkedList<Str>`):

| Active entries | Legacy fixed array | `TreasuryLedger` (Blubber) | Legacy rent | Blubber rent | Rent saved |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 10,280 B | 62 B | 0.07244 SOL | 0.00132 SOL | **98.2%** |
| 5 | 10,280 B | 262 B | 0.07244 SOL | 0.00271 SOL | **96.3%** |
| 20 | 10,280 B | 862 B | 0.07244 SOL | 0.00689 SOL | **90.5%** |
| 50 | 10,280 B | 2,062 B | 0.07244 SOL | 0.01524 SOL | **79.0%** |

Migrating a live 20-entry `10,280 B` account in place to `TreasuryLedger` (plus an 8-byte `"migrated"` note -> `876 B`) immediately refunds **65,451,840 lamports (`0.06545 SOL`, 90.4%)** to the authority at the same PDA address.

## Drop it into an Anchor handler

Keep your existing Anchor `#[program]`, PDA seeds, CPIs (cross-program calls) and Anchor accounts. For the Blubber-backed account, pass an `AccountInfo` checked for `owner = crate::ID` and borrow `&mut [u8]`:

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
        // Grow via Anchor `realloc` or `AccountInfo::resize` when `memo` needs extra space.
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

    pub fn migrate(ctx: Context<EditLedger>, fee_bps: u16, note: String) -> Result<()> {
        let receipt = {
            let mut data = ctx.accounts.ledger.try_borrow_mut_data()?;
            migrate_zero_copy_slab(
                &mut data,
                Address::new_from_array(ctx.accounts.authority.key().to_bytes()),
                fee_bps,
                &note,
            )
            .map_err(|_| error!(ErrorCode::BlubberError))?
        }; // Drop the data borrow before resizing the account.

        let ledger = &ctx.accounts.ledger;
        let authority = &ctx.accounts.authority;
        ledger.resize(receipt.new_len)?; // or `realloc(receipt.new_len, false)` on older Anchor

        let rent = Rent::get()?;
        let surplus = ledger.lamports().saturating_sub(rent.minimum_balance(receipt.new_len));
        if surplus > 0
            && authority.lamports().saturating_add(surplus)
                >= rent.minimum_balance(authority.data_len())
        {
            let mut ledger_lamports = ledger.try_borrow_mut_lamports()?;
            let mut auth_lamports = authority.try_borrow_mut_lamports()?;
            **ledger_lamports = ledger_lamports.checked_sub(surplus).ok_or(error!(ErrorCode::Overflow))?;
            **auth_lamports = auth_lamports.checked_add(surplus).ok_or(error!(ErrorCode::Overflow))?;
        }
        Ok(())
    }
}

#[derive(Accounts)]
pub struct EditLedger<'info> {
    /// CHECK: Owner, non-executable, non-closed, and distinctness checked by Anchor;
    /// account type tag, bounds, and stored authority checked by Blubber.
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

Both paths keep the exact same PDA address and seeds, validate legacy bytes before touching anything (failed migrations write zero bytes), zero trailing spare bytes, and write Blubber's 8-byte account type tag last:

1. **Already using Borsh with a trailing `Vec` or `BTreeMap`?** Use `blubber::transform::migrate_from_prefix` (`migrate_borsh_in_place`). Grow the account by `+8 B` (`AccountInfo::resize(old_len + 8)`) so the 8-byte Anchor type tag expands into Blubber's 16-byte header, then shift the validated map bytes right in place with no heap copies.
2. **Shrinking a fixed-size `#[account(zero_copy)]` array or adding new fields?** Use `blubber::transform::write_migrated_slice` (`migrate_zero_copy_slab`). Decode the legacy slots, write compact Blubber bytes in place (here adding `notes: ChunkedList<Str>`), drop the borrow, call `AccountInfo::resize(receipt.new_len)`, and refund the rent surplus to the authority.

## Generated TypeScript + Codama adapters

`xtask` generates both [`ts/schema.ts`](ts/schema.ts) (`@solana/kit` client) and [`ts/codama-accounts.ts`](ts/codama-accounts.ts) (Codama custom-account-data adapter) straight from `rustc` metadata, and [`ts/codec.test.ts`](ts/codec.test.ts) tests both round-trips. Outside this repo, generate the same files with:

```bash
blubber-codegen \
  --kit \
  --out-ts ts/schema.ts \
  --out-codama ts/codama-accounts.ts \
  --codama-schema-import ./schema.ts \
  blubber-schema.json
```

## Files & tests

- [`src/state.rs`](src/state.rs) — `TreasuryLedger` (`FlatMap<Address, u64>` + `ChunkedList<Str>`) and `BalanceLedger` (`FlatMap<Address, u64>`).
- [`src/lib.rs`](src/lib.rs) — `init_treasury`, `transfer_with_fee` (3-key `get_disjoint_mut` + `notes().push`), `migrate_borsh_in_place`, `migrate_zero_copy_slab`, rent helpers, and `export_anchor_schema_json`.
- [`tests/anchor_dropin.rs`](tests/anchor_dropin.rs) — 7 tests covering the rent table, `try_borrow_mut_data` + 3-key edits, both same-PDA migrations (including a pre-grown full 256-entry array), zero writes on capacity errors, and schema export.
- [`ts/`](ts/) — generated `schema.ts`, generated `codama-accounts.ts`, and `codec.test.ts`.

```bash
cargo test -p blubber-example-anchor-dropin
cargo run -p xtask -- codegen --check
npm test --workspace=@blubber-examples/anchor-dropin
```
