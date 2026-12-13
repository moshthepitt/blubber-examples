//! Shared Mollusk test helpers for the Blubber examples.
//!
//! Host-only crate; never linked into SBF program binaries.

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

/// Check that `ix` fails with `expected_err`, runs `expected_inner_ixs`
/// inner instructions, and leaves every account byte-for-byte unchanged.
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

/// Find a valid PDA at a non-canonical bump (`< canonical_bump`) so tests can
/// check that creation rejects non-canonical bumps.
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

/// Shared SPL Token / ATA Mollusk fixture builders (enabled via `spl-token` feature).
#[cfg(feature = "spl-token")]
pub mod spl {
    use mollusk_svm::Mollusk;
    use solana_account::Account;
    use solana_pubkey::Pubkey;

    pub fn token_program_id() -> Pubkey {
        mollusk_svm_programs_token::token::ID
    }

    pub fn ata_program_id() -> Pubkey {
        mollusk_svm_programs_token::associated_token::ID
    }

    /// Add both SPL Token and Associated Token Account programs to a Mollusk instance.
    pub fn add_token_programs(mollusk: &mut Mollusk) {
        mollusk_svm_programs_token::token::add_program(mollusk);
        mollusk_svm_programs_token::associated_token::add_program(mollusk);
    }

    /// Derive the canonical Associated Token Account PDA and bump.
    pub fn derive_ata(owner: &Pubkey, mint: &Pubkey) -> (Pubkey, u8) {
        Pubkey::find_program_address(
            &[owner.as_ref(), token_program_id().as_ref(), mint.as_ref()],
            &ata_program_id(),
        )
    }

    /// Build a rent-exempt initialized SPL Token mint account (82 bytes).
    pub fn spl_mint_account(authority: &Pubkey, supply: u64, decimals: u8) -> Account {
        let mut data = vec![0u8; 82];
        data[0..4].copy_from_slice(&1u32.to_le_bytes());
        data[4..36].copy_from_slice(authority.as_ref());
        data[36..44].copy_from_slice(&supply.to_le_bytes());
        data[44] = decimals;
        data[45] = 1; // is_initialized
        Account::new_with_data(10_000_000, data, &token_program_id())
    }

    /// Build a rent-exempt initialized SPL Token account (165 bytes).
    pub fn spl_token_account(mint: &Pubkey, owner: &Pubkey, amount: u64) -> Account {
        spl_token_account_with_state(mint, owner, amount, false)
    }

    /// Build a rent-exempt SPL Token account (165 bytes) with explicit frozen flag.
    pub fn spl_token_account_with_state(
        mint: &Pubkey,
        owner: &Pubkey,
        amount: u64,
        frozen: bool,
    ) -> Account {
        let mut data = vec![0u8; 165];
        data[0..32].copy_from_slice(mint.as_ref());
        data[32..64].copy_from_slice(owner.as_ref());
        data[64..72].copy_from_slice(&amount.to_le_bytes());
        data[108] = if frozen { 2 } else { 1 }; // AccountState::Initialized / Frozen
        Account::new_with_data(10_000_000, data, &token_program_id())
    }

    /// Read the `amount` field (bytes 64..72) of an SPL Token account.
    pub fn token_balance(account: &Account) -> u64 {
        u64::from_le_bytes(account.data[64..72].try_into().expect("165-byte SPL token"))
    }
}
