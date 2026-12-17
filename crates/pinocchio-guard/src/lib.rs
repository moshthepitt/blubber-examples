//! Small, zero-macro `#![no_std]` security checks and instruction readers
//! for Pinocchio + Blubber programs.
//!
//! Blubber checks account ownership, non-executable state, non-zero lamports,
//! writability, borrow safety, discriminators, rent exemption and safe closing
//! on every open, edit and close. This crate covers the checks Pinocchio leaves
//! to your handler: signers, stored authorities, PDAs, duplicate accounts,
//! CPI program IDs, SPL Token accounts, and exact instruction parsing.
//!
//! To copy one example into its own repo, copy this file as `src/guard.rs`
//! (drop `#![no_std]`, and for SPL Token examples remove `#[cfg(feature = "spl-token")]`).

#![no_std]
#![forbid(unsafe_code)]

use blubber::pinocchio_sdk::{
    address::address_eq,
    error::ProgramError,
    sysvars::{rent::Rent, Sysvar},
    AccountView, Address,
};
use blubber::{pinocchio, Account, Error as BlubberError, ErrorKind};

#[inline(always)]
fn blubber_err(kind: ErrorKind) -> ProgramError {
    BlubberError::new(kind, BlubberError::NO_OFFSET).into()
}

/// Verify that `account` signed the transaction and return its address.
#[inline(always)]
pub fn require_signer(account: &AccountView) -> Result<&Address, ProgramError> {
    if !account.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    Ok(account.address())
}

/// Verify that `account` is writable.
#[inline(always)]
pub fn require_writable(account: &AccountView) -> Result<(), ProgramError> {
    if !account.is_writable() {
        return Err(blubber_err(ErrorKind::NotWritable));
    }
    Ok(())
}

/// Reject passing the same account in two distinct roles
/// (for example `from == to`, `vault == destination`, or `state == authority`).
#[inline(always)]
pub fn require_distinct(a: &AccountView, b: &AccountView) -> Result<(), ProgramError> {
    if address_eq(a.address(), b.address()) {
        return Err(blubber_err(ErrorKind::DuplicateAccount));
    }
    Ok(())
}

/// Check that `account` is the expected executable CPI target program.
#[inline(always)]
pub fn require_program(account: &AccountView, expected: &Address) -> Result<(), ProgramError> {
    if !address_eq(account.address(), expected) || !account.executable() {
        return Err(ProgramError::IncorrectProgramId);
    }
    Ok(())
}

/// Check that a stored authority matches a verified signer address.
#[inline(always)]
pub fn require_authority(stored: Address, signer: &Address) -> Result<(), ProgramError> {
    if !address_eq(&stored, signer) {
        return Err(blubber_err(ErrorKind::Unauthorized));
    }
    Ok(())
}

/// Derive the canonical PDA bump on account creation and check that `account`
/// matches it. Marked `#[inline(never)]` so `find_program_address` stays out
/// of the caller's SBF stack frame.
#[inline(never)]
pub fn require_canonical_pda(
    account: &AccountView,
    seeds: &[&[u8]],
    program_id: &Address,
) -> Result<u8, ProgramError> {
    let (expected, bump) = Address::find_program_address(seeds, program_id);
    if !address_eq(account.address(), &expected) {
        return Err(ProgramError::InvalidSeeds);
    }
    Ok(bump)
}

/// Check an already-copied address against `seeds_with_bump` using the stored
/// bump. Use this inside `pinocchio::edit*` or `pinocchio::close` closures
/// where Blubber holds the mutable borrow on `AccountView`.
#[inline(always)]
pub fn require_pda_address_with_bump(
    actual: &Address,
    seeds_with_bump: &[&[u8]],
    program_id: &Address,
) -> Result<(), ProgramError> {
    let expected = Address::create_program_address(seeds_with_bump, program_id)
        .map_err(|_| ProgramError::InvalidSeeds)?;
    if !address_eq(actual, &expected) {
        return Err(ProgramError::InvalidSeeds);
    }
    Ok(())
}

/// Check a PDA account on later instructions using its stored bump.
#[inline(always)]
pub fn require_pda_with_bump(
    account: &AccountView,
    seeds_with_bump: &[&[u8]],
    program_id: &Address,
) -> Result<(), ProgramError> {
    require_pda_address_with_bump(account.address(), seeds_with_bump, program_id)
}

/// Exact-length payload helper rejecting both truncated and trailing bytes.
#[inline(always)]
pub fn exact_payload<const N: usize>(input: &[u8]) -> Result<[u8; N], ProgramError> {
    input
        .try_into()
        .map_err(|_| ProgramError::InvalidInstructionData)
}

/// Reject any unconsumed trailing bytes after decoding an instruction payload.
#[inline(always)]
pub fn require_eof(rest: &[u8]) -> Result<(), ProgramError> {
    if !rest.is_empty() {
        return Err(ProgramError::InvalidInstructionData);
    }
    Ok(())
}

/// Read an exact `N`-byte array from the front of `input`, returning `(bytes, rest)`.
#[inline(always)]
pub fn take_array<const N: usize>(input: &[u8]) -> Result<([u8; N], &[u8]), ProgramError> {
    let (head, tail) = input
        .split_first_chunk::<N>()
        .ok_or(ProgramError::InvalidInstructionData)?;
    Ok((*head, tail))
}

#[inline(always)]
pub fn take_u8(input: &[u8]) -> Result<(u8, &[u8]), ProgramError> {
    let ([b], rest) = take_array::<1>(input)?;
    Ok((b, rest))
}

#[inline(always)]
pub fn take_bool(input: &[u8]) -> Result<(bool, &[u8]), ProgramError> {
    let (b, rest) = take_u8(input)?;
    match b {
        0 => Ok((false, rest)),
        1 => Ok((true, rest)),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(always)]
pub fn take_u16(input: &[u8]) -> Result<(u16, &[u8]), ProgramError> {
    let (bytes, rest) = take_array::<2>(input)?;
    Ok((u16::from_le_bytes(bytes), rest))
}

#[inline(always)]
pub fn take_u32(input: &[u8]) -> Result<(u32, &[u8]), ProgramError> {
    let (bytes, rest) = take_array::<4>(input)?;
    Ok((u32::from_le_bytes(bytes), rest))
}

#[inline(always)]
pub fn take_u64(input: &[u8]) -> Result<(u64, &[u8]), ProgramError> {
    let (bytes, rest) = take_array::<8>(input)?;
    Ok((u64::from_le_bytes(bytes), rest))
}

#[inline(always)]
pub fn take_u128(input: &[u8]) -> Result<(u128, &[u8]), ProgramError> {
    let (bytes, rest) = take_array::<16>(input)?;
    Ok((u128::from_le_bytes(bytes), rest))
}

#[inline(always)]
pub fn take_i64(input: &[u8]) -> Result<(i64, &[u8]), ProgramError> {
    let (bytes, rest) = take_array::<8>(input)?;
    Ok((i64::from_le_bytes(bytes), rest))
}

#[inline(always)]
pub fn take_address(input: &[u8]) -> Result<(Address, &[u8]), ProgramError> {
    let (bytes, rest) = take_array::<32>(input)?;
    Ok((Address::new_from_array(bytes), rest))
}

/// Read a little-endian `u16`-length-prefixed UTF-8 string capped at `max_bytes`.
#[inline(always)]
pub fn take_str(input: &[u8], max_bytes: usize) -> Result<(&str, &[u8]), ProgramError> {
    let (len, rest) = take_u16(input)?;
    let len = usize::from(len);
    if len > max_bytes || rest.len() < len {
        return Err(ProgramError::InvalidInstructionData);
    }
    let (raw, tail) = rest.split_at(len);
    let s = core::str::from_utf8(raw).map_err(|_| ProgramError::InvalidInstructionData)?;
    Ok((s, tail))
}

/// Check an SPL Token account's program owner, initialisation state, mint,
/// Trims a Blubber account to its active `used_len`, refunding freed rent to
/// `recipient` only when `recipient` already holds at least the 0-byte rent-exempt
/// minimum (so a 0-lamport or dust-funded recipient cannot trigger runtime
/// `InsufficientFundsForRent` on a small shrink).
#[inline(never)]
pub fn trim_with_safe_refund<A: Account>(
    state: &mut AccountView,
    owner: &Address,
    recipient: &mut AccountView,
) -> Result<u32, ProgramError> {
    let min_0 = Rent::get()?.try_minimum_balance(0)?;
    let refund = (recipient.lamports() >= min_0).then_some(recipient);
    pinocchio::trim::<A>(state, owner, refund).map_err(ProgramError::from)
}

#[cfg(feature = "spl-token")]
#[inline(always)]
fn check_spl_token_account_raw(
    account: &AccountView,
    expected_mint: &Address,
    expected_owner: &Address,
    forbid_delegates: bool,
) -> Result<u64, ProgramError> {
    if !account.owned_by(&pinocchio_token::ID) {
        return Err(ProgramError::IllegalOwner);
    }
    let state = pinocchio_token::state::Account::from_account_view(account)?;
    if !state.is_initialized() || state.is_frozen() {
        return Err(ProgramError::InvalidAccountData);
    }
    if !address_eq(state.mint(), expected_mint) {
        return Err(ProgramError::InvalidAccountData);
    }
    if !address_eq(state.owner(), expected_owner) {
        return Err(blubber_err(ErrorKind::Unauthorized));
    }
    if forbid_delegates && (state.has_delegate() || state.has_close_authority()) {
        return Err(blubber_err(ErrorKind::Unauthorized));
    }
    Ok(state.amount())
}

/// Check that an SPL Token account is owned by SPL Token, initialised, matches
/// owner and non-frozen status (enabled by the `spl-token` feature).
#[cfg(feature = "spl-token")]
#[inline(never)]
pub fn require_spl_token_account(
    account: &AccountView,
    expected_mint: &Address,
    expected_owner: &Address,
) -> Result<u64, ProgramError> {
    check_spl_token_account_raw(account, expected_mint, expected_owner, false)
}

/// Check a program-owned vault ATA: verifies the canonical ATA address from
/// `ata_bump`, checks SPL Token ownership, initialisation, non-frozen state,
/// mint and owner, and rejects any unexpected delegate or close authority.
#[cfg(feature = "spl-token")]
#[inline(never)]
pub fn require_spl_token_vault_ata(
    account: &AccountView,
    expected_mint: &Address,
    expected_owner: &Address,
    ata_bump: u8,
    ata_program_id: &Address,
) -> Result<u64, ProgramError> {
    let bump = [ata_bump];
    require_pda_address_with_bump(
        account.address(),
        &[
            expected_owner.as_ref(),
            pinocchio_token::ID.as_ref(),
            expected_mint.as_ref(),
            &bump,
        ],
        ata_program_id,
    )?;
    check_spl_token_account_raw(account, expected_mint, expected_owner, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_parses_and_rejects_trailing_and_bad_utf8() {
        let mut buf = [0u8; 16];
        buf[0..2].copy_from_slice(&4u16.to_le_bytes());
        buf[2..6].copy_from_slice(b"hola");
        buf[6..14].copy_from_slice(&42u64.to_le_bytes());
        buf[14] = 1;
        buf[15] = 0xff;

        let (s, rest) = take_str(&buf[..15], 32).unwrap();
        assert_eq!(s, "hola");
        let (n, rest) = take_u64(rest).unwrap();
        assert_eq!(n, 42);
        let (flag, rest) = take_bool(rest).unwrap();
        assert!(flag);
        assert!(require_eof(rest).is_ok());

        // Trailing garbage fails require_eof.
        assert!(require_eof(&buf[15..]).is_err());
        // Oversized string rejected.
        assert!(take_str(&buf[..15], 3).is_err());
        // Invalid bool rejected.
        assert!(take_bool(&[2]).is_err());
        // Invalid UTF-8 rejected.
        assert!(take_str(&[2, 0, 0xff, 0xfe], 10).is_err());
        // u128 round-trip and short-slice rejection.
        let wide = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210u128;
        let wide_bytes = wide.to_le_bytes();
        let (parsed, rest) = take_u128(&wide_bytes).unwrap();
        assert_eq!(parsed, wide);
        assert!(require_eof(rest).is_ok());
        assert!(take_u128(&[0u8; 15]).is_err());
    }
}
