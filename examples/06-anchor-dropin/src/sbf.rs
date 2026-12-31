//! Minimal Anchor-ABI compiled SBF `.so` entrypoint for `06-anchor-dropin` Mollusk testing.
//!
//! Uses 8-byte instruction discriminators and operates directly on `try_borrow_mut()` `&mut [u8]`
//! slices (identical to Anchor's `account_info.try_borrow_mut_data()?`) without pulling
//! `anchor-lang` into the workspace.

extern crate alloc;
use alloc::vec::Vec;

use blubber::Address;
use pinocchio::address::address_eq;
use pinocchio::error::ProgramError;
use pinocchio::sysvars::rent::Rent;
use pinocchio::sysvars::Sysvar;
use pinocchio::{program_entrypoint, AccountView, ProgramResult, Resize};

use crate::{
    init_treasury, migrate_borsh_in_place, migrate_zero_copy_slab, transfer_with_fee, SIGHASH_INIT,
    SIGHASH_MIGRATE_BORSH, SIGHASH_MIGRATE_SLAB, SIGHASH_TRANSFER,
};

program_entrypoint!(process_instruction);

fn map_err(e: blubber::Error) -> ProgramError {
    match e {
        blubber::Error::Fault { kind, .. } => ProgramError::Custom(0xB100 + kind as u32),
        _ => ProgramError::InvalidAccountData,
    }
}

fn require_account_ready(acc: &AccountView, program_id: &Address) -> Result<(), ProgramError> {
    if !acc.owned_by(program_id) {
        return Err(ProgramError::IllegalOwner);
    }
    if acc.executable() {
        return Err(ProgramError::InvalidAccountData);
    }
    let min_rent = Rent::get()?.try_minimum_balance(acc.data_len())?;
    if acc.lamports() < min_rent {
        return Err(ProgramError::AccountNotRentExempt);
    }
    if !acc.is_writable() {
        return Err(ProgramError::InvalidAccountData);
    }
    Ok(())
}

fn take_bytes<'a>(rest: &mut &'a [u8], n: usize) -> Result<&'a [u8], ProgramError> {
    if rest.len() < n {
        return Err(ProgramError::InvalidInstructionData);
    }
    let (head, tail) = rest.split_at(n);
    *rest = tail;
    Ok(head)
}

fn take_u16(rest: &mut &[u8]) -> Result<u16, ProgramError> {
    let b = take_bytes(rest, 2)?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn take_u32(rest: &mut &[u8]) -> Result<u32, ProgramError> {
    let b = take_bytes(rest, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn take_u64(rest: &mut &[u8]) -> Result<u64, ProgramError> {
    let b = take_bytes(rest, 8)?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn take_addr(rest: &mut &[u8]) -> Result<Address, ProgramError> {
    let b = take_bytes(rest, 32)?;
    let arr: [u8; 32] = b
        .try_into()
        .map_err(|_| ProgramError::InvalidInstructionData)?;
    Ok(Address::new_from_array(arr))
}

fn take_str<'a>(rest: &mut &'a [u8]) -> Result<&'a str, ProgramError> {
    let len = usize::from(take_u16(rest)?);
    let b = take_bytes(rest, len)?;
    core::str::from_utf8(b).map_err(|_| ProgramError::InvalidInstructionData)
}

fn finish(rest: &[u8]) -> Result<(), ProgramError> {
    if !rest.is_empty() {
        return Err(ProgramError::InvalidInstructionData);
    }
    Ok(())
}

#[inline(never)]
fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let mut rest = data;
    let disc: [u8; 8] = take_bytes(&mut rest, 8)?
        .try_into()
        .map_err(|_| ProgramError::InvalidInstructionData)?;

    match disc {
        SIGHASH_INIT => {
            let [ledger, authority] = accounts else {
                return Err(ProgramError::NotEnoughAccountKeys);
            };
            require_account_ready(ledger, program_id)?;
            if !authority.is_signer() {
                return Err(ProgramError::MissingRequiredSignature);
            }
            if address_eq(ledger.address(), authority.address()) {
                return Err(ProgramError::InvalidArgument);
            }
            let fee_bps = take_u16(&mut rest)?;
            let count = usize::from(take_u16(&mut rest)?);
            let need = count
                .checked_mul(40)
                .ok_or(ProgramError::InvalidInstructionData)?;
            if rest.len() != need {
                return Err(ProgramError::InvalidInstructionData);
            }
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let k = take_addr(&mut rest)?;
                let v = take_u64(&mut rest)?;
                entries.push((k, v));
            }
            finish(rest)?;
            let mut bytes = ledger.try_borrow_mut()?;
            init_treasury(&mut bytes, *authority.address(), fee_bps, &entries).map_err(map_err)?;
            Ok(())
        }
        SIGHASH_TRANSFER => {
            let [ledger, authority] = accounts else {
                return Err(ProgramError::NotEnoughAccountKeys);
            };
            require_account_ready(ledger, program_id)?;
            if !authority.is_signer() {
                return Err(ProgramError::MissingRequiredSignature);
            }
            if address_eq(ledger.address(), authority.address()) {
                return Err(ProgramError::InvalidArgument);
            }
            let from = take_addr(&mut rest)?;
            let to = take_addr(&mut rest)?;
            let fee_vault = take_addr(&mut rest)?;
            let amount = take_u64(&mut rest)?;
            let memo = take_str(&mut rest)?;
            finish(rest)?;
            let mut bytes = ledger.try_borrow_mut()?;
            transfer_with_fee(
                &mut bytes,
                *authority.address(),
                from,
                to,
                fee_vault,
                amount,
                memo,
            )
            .map_err(map_err)?;
            Ok(())
        }
        SIGHASH_MIGRATE_BORSH => {
            let [ledger, authority] = accounts else {
                return Err(ProgramError::NotEnoughAccountKeys);
            };
            require_account_ready(ledger, program_id)?;
            if !authority.is_signer() {
                return Err(ProgramError::MissingRequiredSignature);
            }
            if address_eq(ledger.address(), authority.address()) {
                return Err(ProgramError::InvalidArgument);
            }
            let legacy_payload_len = take_u32(&mut rest)? as usize;
            finish(rest)?;
            let mut bytes = ledger.try_borrow_mut()?;
            migrate_borsh_in_place(&mut bytes, *authority.address(), legacy_payload_len)
                .map_err(map_err)?;
            Ok(())
        }
        SIGHASH_MIGRATE_SLAB => {
            let [ledger, authority, recipient] = accounts else {
                return Err(ProgramError::NotEnoughAccountKeys);
            };
            require_account_ready(ledger, program_id)?;
            if !authority.is_signer() {
                return Err(ProgramError::MissingRequiredSignature);
            }
            if !recipient.is_writable() || recipient.executable() {
                return Err(ProgramError::InvalidAccountData);
            }
            if address_eq(ledger.address(), authority.address())
                || address_eq(ledger.address(), recipient.address())
            {
                return Err(ProgramError::InvalidArgument);
            }
            let fee_bps = take_u16(&mut rest)?;
            let note = take_str(&mut rest)?;
            finish(rest)?;
            let old_len = ledger.data_len();
            let new_len = {
                let mut bytes = ledger.try_borrow_mut()?;
                migrate_zero_copy_slab(&mut bytes, *authority.address(), fee_bps, note)
                    .map_err(map_err)?
                    .new_len
            };
            if new_len < old_len {
                let rent = Rent::get()?;
                let old_min = rent.try_minimum_balance(old_len)?;
                let new_min = rent.try_minimum_balance(new_len)?;
                let shrunk_delta = old_min.saturating_sub(new_min);
                let surplus = ledger.lamports().saturating_sub(new_min);
                let refund = surplus.min(shrunk_delta);
                ledger.resize(new_len)?;
                if refund > 0 {
                    let next_r = recipient
                        .lamports()
                        .checked_add(refund)
                        .ok_or(ProgramError::ArithmeticOverflow)?;
                    if next_r >= rent.try_minimum_balance(recipient.data_len())? {
                        ledger.set_lamports(ledger.lamports() - refund);
                        recipient.set_lamports(next_r);
                    }
                }
            }
            Ok(())
        }
        _ => Err(ProgramError::InvalidInstructionData),
    }
}
