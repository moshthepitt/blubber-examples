//! Shared Mollusk-SVM test helpers for Blubber example suites.
//!
//! Host-only crate — never linked into SBF program binaries.

#![forbid(unsafe_code)]

use blubber::pinocchio_sdk::error::ProgramError;
use mollusk_svm::{result::Check, Mollusk};
use solana_account::Account;
use solana_instruction::Instruction;
use solana_pubkey::Pubkey;
use solana_sdk_ids::system_program::ID as SYSTEM;

/// Construct a Mollusk harness with standard rent (`lamports_per_byte = 19`).
pub fn mollusk_for(program_id: &Pubkey, program_name: &str) -> Mollusk {
    let mut mollusk = Mollusk::new(program_id, program_name);
    mollusk.sysvars_mut().rent.lamports_per_byte = 19;
    mollusk
}

/// Create a funded System-owned account with empty data.
pub fn system_account(lamports: u64) -> Account {
    Account::new_with_data(lamports, vec![], &SYSTEM)
}

/// Assert that `ix` fails with `expected_err`, triggers `expected_inner_ixs`
/// CPIs, AND leaves every account byte-for-byte identical (atomic rollback).
pub fn assert_rejected_atomically(
    mollusk: &Mollusk,
    ix: &Instruction,
    accounts: &[(Pubkey, Account)],
    expected_err: ProgramError,
    expected_inner_ixs: usize,
) {
    let result = mollusk.process_and_validate_instruction(
        ix,
        accounts,
        &[
            Check::err(expected_err),
            Check::inner_instruction_count(expected_inner_ixs),
        ],
    );
    assert_eq!(
        result.resulting_accounts, accounts,
        "rejected instruction mutated account state"
    );
}

/// Find a valid off-curve PDA address at a **non-canonical** bump (`< canonical_bump`)
/// for negative exploit testing of canonical bump enforcement.
pub fn find_non_canonical_pda(seeds: &[&[u8]], program_id: &Pubkey) -> (Pubkey, u8) {
    let (_, canonical) = Pubkey::find_program_address(seeds, program_id);
    for bump in (0..canonical).rev() {
        let mut with_bump: Vec<&[u8]> = seeds.to_vec();
        let b = [bump];
        with_bump.push(&b);
        if let Ok(addr) = Pubkey::create_program_address(&with_bump, program_id) {
            return (addr, bump);
        }
    }
    panic!("expected at least one non-canonical bump below {canonical}");
}

/// Convert a `solana_pubkey::Pubkey` to `blubber::Address`.
pub fn to_blubber_addr(pubkey: Pubkey) -> blubber::Address {
    blubber::Address::new_from_array(pubkey.to_bytes())
}

/// Append a little-endian `u16`-length-prefixed string to an instruction payload buffer.
pub fn push_u16_str(buf: &mut Vec<u8>, s: &str) {
    let len = u16::try_from(s.len()).expect("string length fits in u16");
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}
