//! Anchor drop-in pattern for Blubber 0.8.0.
//!
//! Blubber operates directly on `&[u8]` and `&mut [u8]`, so any Anchor handler can
//! borrow `account_info.try_borrow_mut_data()?` and call these functions with zero
//! framework lock-in, zero `unsafe`, and no PDA address changes.

#![forbid(unsafe_code)]

pub mod state;
pub use state::*;

#[cfg(target_os = "solana")]
mod sbf;

/// Anchor-style 8-byte instruction discriminators for the compiled SBF test entrypoint.
pub const SIGHASH_INIT: [u8; 8] = *b"ANCHINIT";
pub const SIGHASH_TRANSFER: [u8; 8] = *b"ANCHXFER";
pub const SIGHASH_MIGRATE_BORSH: [u8; 8] = *b"ANCHMBOR";
pub const SIGHASH_MIGRATE_SLAB: [u8; 8] = *b"ANCHMSLB";

use blubber::prelude::*;

/// Solana standard rent rate: `3,480` lamports/byte-year * `2` years.
pub const LAMPORTS_PER_BYTE: u64 = 6_960;
/// Solana per-account metadata storage overhead included in rent calculation.
pub const ACCOUNT_STORAGE_OVERHEAD: u64 = 128;

/// Legacy Anchor `#[account(zero_copy)]` fixed-capacity slab parameters:
/// `8 B` Anchor discriminator + `32 B` `authority` + `256 * 40 B` `(Pubkey, u64)` slots = `10,280 B`.
pub const LEGACY_SLAB_DISC: [u8; 8] = *b"ZCSLAB01";
pub const LEGACY_SLAB_CAPACITY: usize = 256;
pub const LEGACY_ENTRY_LEN: usize = 32 + 8;
pub const LEGACY_SLAB_LEN: usize = 8 + 32 + LEGACY_SLAB_CAPACITY * LEGACY_ENTRY_LEN;

/// Legacy Anchor Borsh `#[account]` discriminator for the `(authority, fee_bps, BTreeMap)` layout.
pub const LEGACY_BORSH_DISC: [u8; 8] = *b"BORSHL01";
/// Byte length of the legacy Borsh prefix (`8 B` disc + `32 B` authority + `2 B` fee_bps).
pub const LEGACY_BORSH_PREFIX_LEN: usize = 8 + 32 + 2;

/// Exact rent-exempt minimum in lamports using Solana's standard formula:
/// `(data_len + 128) * 6,960`.
pub const fn rent_exempt_minimum(data_len: usize) -> u64 {
    (data_len as u64 + ACCOUNT_STORAGE_OVERHEAD) * LAMPORTS_PER_BYTE
}

/// Lamports freed when shrinking an account from `old_len` to `new_len` bytes.
pub const fn rent_refund_lamports(old_len: usize, new_len: usize) -> u64 {
    rent_exempt_minimum(old_len).saturating_sub(rent_exempt_minimum(new_len))
}

/// Summary returned after migrating a legacy fixed slab in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MigrationReceipt {
    pub old_len: usize,
    pub new_len: usize,
    pub migrated_entries: usize,
    pub rent_refund_lamports: u64,
}

/// Initialise a `TreasuryLedger` directly into an Anchor `try_borrow_mut_data()?` slice.
pub fn init_treasury(
    data: &mut [u8],
    authority: Address,
    fee_bps: u16,
    initial_balances: &[(Address, u64)],
) -> blubber::Result<u32> {
    if fee_bps > 10_000 {
        return Err(ErrorKind::InvalidBoundary.into());
    }
    TreasuryLedger::init(
        data,
        TreasuryLedgerInit {
            authority,
            fee_bps,
            balances: initial_balances,
            notes: &[],
        },
    )
}

/// Transfer `amount` between three distinct keys (`from`, `to`, `fee_vault`) using
/// `MapMut::get_disjoint_mut` and append an audit `memo` to `List<Str>`,
/// directly on `&mut [u8]`.
///
/// Validates authority, keys, balances and arithmetic before mutating, and executes
/// the growing `notes().push(memo)` before writing fixed slots so a `Capacity` error
/// leaves every byte in `data` unchanged.
pub fn transfer_with_fee(
    data: &mut [u8],
    signer: Address,
    from: Address,
    to: Address,
    fee_vault: Address,
    amount: u64,
    memo: &str,
) -> blubber::Result<u32> {
    TreasuryLedger::edit(data, |mut ledger| {
        if ledger.read_authority() != signer {
            return Err(ErrorKind::Unauthorized.into());
        }
        let fee_bps = u128::from(ledger.read_fee_bps());
        let amount_128 = u128::from(amount);
        let fee_128 = amount_128
            .checked_mul(fee_bps)
            .and_then(|v| v.checked_add(9_999))
            .map(|v| v / 10_000)
            .ok_or(ErrorKind::ArithmeticOverflow)?;
        let fee = u64::try_from(fee_128).map_err(|_| ErrorKind::ArithmeticOverflow)?;
        let net = amount
            .checked_sub(fee)
            .ok_or(ErrorKind::ArithmeticOverflow)?;

        // Read-only preflight: verify distinct keys, presence, and overflow safety.
        {
            let balances = ledger.read_balances()?;
            if from == to || from == fee_vault || to == fee_vault {
                return Err(ErrorKind::DuplicateKey.into());
            }
            let src_val = balances.get(&from)?.ok_or(ErrorKind::MissingKey)?;
            let dst_val = balances.get(&to)?.ok_or(ErrorKind::MissingKey)?;
            let fee_val = balances.get(&fee_vault)?.ok_or(ErrorKind::MissingKey)?;
            if src_val < amount {
                return Err(ErrorKind::InvalidBoundary.into());
            }
            dst_val
                .checked_add(net)
                .ok_or(ErrorKind::ArithmeticOverflow)?;
            fee_val
                .checked_add(fee)
                .ok_or(ErrorKind::ArithmeticOverflow)?;
        }

        // Perform the resizing write first: if spare bytes are insufficient, Blubber
        // returns `ErrorKind::Capacity` before changing any bytes.
        ledger.notes().push(memo)?;

        // In-place 3-slot update with no `unsafe` and no heap allocation.
        {
            let mut balances = ledger.balances();
            let [mut from_slot, mut to_slot, mut fee_slot] =
                balances.get_disjoint_mut([&from, &to, &fee_vault])?;
            from_slot.set(from_slot.get() - amount);
            to_slot.set(to_slot.get() + net);
            fee_slot.set(fee_slot.get() + fee);
        }

        Ok(ledger.used_len())
    })
}

/// Migrate an existing Anchor Borsh `#[account]` at the **same PDA** in place via
/// [`blubber::transform::migrate_legacy`].
///
/// The Anchor handler first grows the account by 8 bytes (`AccountInfo::resize(old_len + 8)`)
/// so the 8-byte Anchor discriminator expands to Blubber's 16-byte account header, then
/// calls this function. The legacy prefix and trailing `BTreeMap<Pubkey, u64>` bytes are
/// validated before moving any byte, shifted right by 8 bytes via Verus-verified
/// `move_bytes`, and published with `BalanceLedger::DISCRIMINATOR` written **last**.
pub fn migrate_borsh_in_place(
    data: &mut [u8],
    expected_authority: Address,
    legacy_payload_len: usize,
) -> blubber::Result<u32> {
    if data.get(..8) != Some(&LEGACY_BORSH_DISC) {
        return Err(ErrorKind::Discriminator.into());
    }
    let old_used_len = legacy_payload_len
        .checked_add(8)
        .ok_or(ErrorKind::ArithmeticOverflow)?;
    if old_used_len < LEGACY_BORSH_PREFIX_LEN {
        return Err(ErrorKind::Truncated.into());
    }
    let legacy_tail = data
        .get(LEGACY_BORSH_PREFIX_LEN..old_used_len)
        .ok_or(ErrorKind::Truncated)?;
    let stored_auth: [u8; 32] = data
        .get(8..40)
        .ok_or(ErrorKind::Truncated)?
        .try_into()
        .map_err(|_| ErrorKind::Truncated)?;
    if Address::new_from_array(stored_auth) != expected_authority {
        return Err(ErrorKind::Unauthorized.into());
    }
    let fee_bps = u16::from_le_bytes(
        data.get(40..42)
            .ok_or(ErrorKind::Truncated)?
            .try_into()
            .map_err(|_| ErrorKind::Truncated)?,
    );
    if fee_bps > 10_000 {
        return Err(ErrorKind::InvalidBoundary.into());
    }
    // Validate preserved `BTreeMap<Pubkey, u64>` bytes against `Map<Address, u64>`
    // before moving any byte so failed migrations leave all bytes unchanged.
    <Map<Address, u64> as Schema>::validate(legacy_tail)?;

    let old_prefix_u32 =
        u32::try_from(LEGACY_BORSH_PREFIX_LEN).map_err(|_| ErrorKind::ArithmeticOverflow)?;
    let old_used_u32 = u32::try_from(old_used_len).map_err(|_| ErrorKind::ArithmeticOverflow)?;

    blubber::transform::migrate_legacy::<BalanceLedger>(
        data,
        &LEGACY_BORSH_DISC,
        old_prefix_u32,
        old_used_u32,
        |prefix| {
            let authority_bytes: [u8; 32] =
                prefix[8..40].try_into().map_err(|_| ErrorKind::Truncated)?;
            let fee_bps = u16::from_le_bytes(
                prefix[40..42]
                    .try_into()
                    .map_err(|_| ErrorKind::Truncated)?,
            );
            Ok(BalanceLedgerPrefix {
                authority: Address::new_from_array(authority_bytes),
                fee_bps,
                balances: Var,
            })
        },
    )
}

/// Migrate a `10,280 B` fixed-capacity `#[account(zero_copy)]` slab at the **same PDA**
/// into a compact [`TreasuryLedger`] in place.
///
/// Accepts `data.len() >= LEGACY_SLAB_LEN` so even a full 256-entry slab (`10,302 B`+ in
/// Blubber) can be pre-grown (for example to `10,368 B`) and migrated in place.
///
/// After this returns `Ok(receipt)`, the Anchor handler drops the data borrow, calls
/// `account_info.resize(receipt.new_len)?`, and computes the actual surplus against
/// `Rent::get()?.minimum_balance(receipt.new_len)` before refunding lamports.
pub fn migrate_zero_copy_slab(
    data: &mut [u8],
    expected_authority: Address,
    fee_bps: u16,
    migration_note: &str,
) -> blubber::Result<MigrationReceipt> {
    if data.len() < LEGACY_SLAB_LEN {
        return Err(ErrorKind::InvalidBoundary.into());
    }
    let legacy = &data[..LEGACY_SLAB_LEN];
    if legacy[..8] != LEGACY_SLAB_DISC {
        return Err(ErrorKind::Discriminator.into());
    }
    if fee_bps > 10_000 {
        return Err(ErrorKind::InvalidBoundary.into());
    }

    let auth_bytes: [u8; 32] = legacy[8..40].try_into().map_err(|_| ErrorKind::Truncated)?;
    let authority = Address::new_from_array(auth_bytes);
    if authority != expected_authority {
        return Err(ErrorKind::Unauthorized.into());
    }

    // Parse active (non-zero address) slots from the fixed 256-slot slab.
    // Pre-count so Solana's forward-only bump allocator allocates once instead of growing repeatedly.
    let zero_addr = Address::default();
    let slots = legacy[40..LEGACY_SLAB_LEN]
        .as_chunks::<LEGACY_ENTRY_LEN>()
        .0;
    let active_count = slots
        .iter()
        .filter(|slot| slot[..32] != *zero_addr.as_array())
        .count();
    let mut entries = Vec::with_capacity(active_count);
    for slot in slots {
        let owner =
            Address::new_from_array(slot[..32].try_into().map_err(|_| ErrorKind::Truncated)?);
        if owner == zero_addr {
            continue;
        }
        let amount = u64::from_le_bytes(slot[32..40].try_into().map_err(|_| ErrorKind::Truncated)?);
        entries.push((owner, amount));
    }

    // Canonical ascending key order for `Map<Address, u64>`; reject duplicates before writing.
    entries.sort_unstable_by_key(|(addr, _)| addr.to_bytes());
    if entries.windows(2).any(|w| w[0].0 == w[1].0) {
        return Err(ErrorKind::DuplicateKey.into());
    }

    let old_len = data.len();
    let notes = if migration_note.is_empty() {
        &[][..]
    } else {
        core::slice::from_ref(&migration_note)
    };
    let init = TreasuryLedgerInit {
        authority,
        fee_bps,
        balances: &entries,
        notes,
    };
    let needed = TreasuryLedger::encoded_len_of(&init)? as usize;
    if needed > data.len() {
        return Err(ErrorKind::Capacity.into());
    }
    // Clear legacy 8-byte discriminator so `TreasuryLedger::init` encodes the payload
    // before publishing `TreasuryLedger::DISCRIMINATOR` last.
    data[..8].fill(0);
    let new_len = TreasuryLedger::init(data, init)? as usize;
    if new_len < data.len() {
        data[new_len..].fill(0);
    }

    Ok(MigrationReceipt {
        old_len,
        new_len,
        migrated_entries: entries.len(),
        rent_refund_lamports: rent_refund_lamports(old_len, new_len),
    })
}

/// Export canonical `blubber-schema.json` directly from compiled Rust metadata for
/// `blubber-codegen --kit --out-codama`.
#[cfg(not(target_os = "solana"))]
pub fn export_anchor_schema_json() -> blubber::Result<String> {
    blubber::export_schema_json(&[TreasuryLedger::EXPORT, BalanceLedger::EXPORT])
}
