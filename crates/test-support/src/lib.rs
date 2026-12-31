//! Shared Mollusk, contract, and benchmark test helpers for the Blubber examples.
//!
//! Host-only crate; never linked into SBF program binaries.

#![forbid(unsafe_code)]

pub mod audit;
pub mod chaos;
pub mod oracle;

pub use audit::{Harness, Hint};
pub use chaos::Chaos;
pub use oracle::SchemaSpec;

use blubber::identity::WireDescriptor;
use blubber::pinocchio_sdk::error::ProgramError;
use blubber::{export_schema_json, export_schema_json_with_types, AccountExport};
use blubber_codegen::{emit_codama_adapter, emit_typescript, load_schema_json, TsEmitOptions};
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

/// Set both `unix_timestamp` and `slot` on Mollusk's Clock sysvar.
pub fn set_clock(mollusk: &mut Mollusk, unix_timestamp: i64, slot: u64) {
    let clock = &mut mollusk.sysvars_mut().clock;
    clock.unix_timestamp = unix_timestamp;
    clock.slot = slot;
}

/// Advance Mollusk's Clock sysvar by `delta_secs` and `delta_slots`.
pub fn advance_clock(mollusk: &mut Mollusk, delta_secs: i64, delta_slots: u64) {
    let clock = &mut mollusk.sysvars_mut().clock;
    clock.unix_timestamp = clock
        .unix_timestamp
        .checked_add(delta_secs)
        .expect("clock unix_timestamp overflow");
    clock.slot = clock
        .slot
        .checked_add(delta_slots)
        .expect("clock slot overflow");
}

/// Compute the exact rent-exempt minimum balance using Mollusk's Rent sysvar.
pub fn rent_exempt_minimum(mollusk: &Mollusk, data_len: usize) -> u64 {
    mollusk.sysvars().rent.minimum_balance(data_len)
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

/// Shorthand for `assert_rejected_atomically` with `ProgramError::Custom(custom_code)`.
pub fn assert_rejected_custom(
    mollusk: &Mollusk,
    ix: &Instruction,
    accounts: &[(Pubkey, Account)],
    custom_code: u32,
    expected_inner_ixs: usize,
) {
    assert_rejected_atomically(
        mollusk,
        ix,
        accounts,
        ProgramError::Custom(custom_code),
        expected_inner_ixs,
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
    push_u16_bytes(buf, s.as_bytes());
}

/// Append a little-endian `u16`-length-prefixed byte slice to an instruction payload buffer.
pub fn push_u16_bytes(buf: &mut Vec<u8>, bytes: &[u8]) {
    let len = u16::try_from(bytes.len()).expect("byte slice length fits in u16");
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(bytes);
}

/// Verify that a checked-in `ts/schema.ts` matches `blubber-codegen` output for `accounts`.
pub fn assert_ts_contract_matches(actual_ts: &str, accounts: &[AccountExport]) {
    assert_ts_contract_matches_with_types(actual_ts, accounts, &[]);
}

/// Verify that a checked-in `ts/schema.ts` matches `blubber-codegen` output for `accounts` and standalone `types`.
pub fn assert_ts_contract_matches_with_types(
    actual_ts: &str,
    accounts: &[AccountExport],
    types: &[&'static WireDescriptor],
) {
    let json = if types.is_empty() {
        export_schema_json(accounts)
    } else {
        export_schema_json_with_types(accounts, types)
    }
    .expect("schema JSON export");
    let doc = load_schema_json(&json).expect("codegen load schema JSON");
    let expected = emit_typescript(
        &doc,
        &TsEmitOptions {
            emit_kit_helpers: true,
            program_id: None,
        },
    );
    assert_eq!(
        actual_ts, expected,
        "ts/schema.ts drifted from rustc schema; run `cargo run -p xtask -- codegen`"
    );
}

/// Verify that a checked-in `ts/codama-accounts.ts` matches `blubber-codegen` output.
pub fn assert_codama_contract_matches(
    actual_codama: &str,
    accounts: &[AccountExport],
    schema_import: &str,
) {
    assert_codama_contract_matches_with_types(actual_codama, accounts, &[], schema_import);
}

/// Verify that a checked-in `ts/codama-accounts.ts` matches `blubber-codegen` output for `accounts` and standalone `types`.
pub fn assert_codama_contract_matches_with_types(
    actual_codama: &str,
    accounts: &[AccountExport],
    types: &[&'static WireDescriptor],
    schema_import: &str,
) {
    let json = if types.is_empty() {
        export_schema_json(accounts)
    } else {
        export_schema_json_with_types(accounts, types)
    }
    .expect("schema JSON export");
    let doc = load_schema_json(&json).expect("codegen load schema JSON");
    let expected = emit_codama_adapter(&doc, schema_import);
    assert_eq!(
        actual_codama, expected,
        "ts/codama-accounts.ts drifted from rustc schema; run `cargo run -p xtask -- codegen`"
    );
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

    pub fn token2022_program_id() -> Pubkey {
        mollusk_svm_programs_token::token2022::ID
    }

    pub fn ata_program_id() -> Pubkey {
        mollusk_svm_programs_token::associated_token::ID
    }

    /// Add SPL Token, Token-2022, and Associated Token Account programs to a Mollusk instance.
    pub fn add_token_programs(mollusk: &mut Mollusk) {
        mollusk_svm_programs_token::token::add_program(mollusk);
        mollusk_svm_programs_token::token2022::add_program(mollusk);
        mollusk_svm_programs_token::associated_token::add_program(mollusk);
    }

    /// Construct a Mollusk harness with SPL Token + ATA loaded and Clock set.
    pub fn mollusk_with_spl(
        program_id: &Pubkey,
        program_name: &str,
        unix_timestamp: i64,
        slot: u64,
    ) -> Mollusk {
        let mut mollusk = crate::mollusk_for(program_id, program_name);
        add_token_programs(&mut mollusk);
        crate::set_clock(&mut mollusk, unix_timestamp, slot);
        mollusk
    }

    /// Derive the canonical Associated Token Account PDA and bump.
    pub fn derive_ata(owner: &Pubkey, mint: &Pubkey) -> (Pubkey, u8) {
        Pubkey::find_program_address(
            &[owner.as_ref(), token_program_id().as_ref(), mint.as_ref()],
            &ata_program_id(),
        )
    }

    /// Derive just the canonical Associated Token Account PDA address.
    pub fn derive_ata_address(owner: &Pubkey, mint: &Pubkey) -> Pubkey {
        derive_ata(owner, mint).0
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

    /// Build a rent-exempt SPL Token account with optional delegate and/or close authority.
    pub fn spl_token_account_with_delegate(
        mint: &Pubkey,
        owner: &Pubkey,
        amount: u64,
        delegate: Option<&Pubkey>,
        close_authority: Option<&Pubkey>,
    ) -> Account {
        let mut acc = spl_token_account(mint, owner, amount);
        if let Some(del) = delegate {
            acc.data[72..76].copy_from_slice(&1u32.to_le_bytes());
            acc.data[76..108].copy_from_slice(del.as_ref());
            acc.data[121..129].copy_from_slice(&amount.to_le_bytes());
        }
        if let Some(close) = close_authority {
            acc.data[129..133].copy_from_slice(&1u32.to_le_bytes());
            acc.data[133..165].copy_from_slice(close.as_ref());
        }
        acc
    }

    /// Read the `amount` field (bytes 64..72) of an SPL Token account.
    pub fn token_balance(account: &Account) -> u64 {
        u64::from_le_bytes(account.data[64..72].try_into().expect("165-byte SPL token"))
    }
}

/// Standardized CU and rent comparison Markdown formatters for benchmark tests.
pub mod bench {
    use std::fmt::Write;

    /// Mainnet Solana rent-exempt balance: `(data_len + 128) * 6,960` lamports.
    pub const MAINNET_LAMPORTS_PER_BYTE: u64 = 6_960;
    pub const ACCOUNT_STORAGE_OVERHEAD: usize = 128;

    pub fn mainnet_rent_lamports(data_len: usize) -> u64 {
        ((data_len + ACCOUNT_STORAGE_OVERHEAD) as u64) * MAINNET_LAMPORTS_PER_BYTE
    }

    pub fn mainnet_rent_sol(data_len: usize) -> f64 {
        (mainnet_rent_lamports(data_len) as f64) / 1_000_000_000.0
    }

    pub fn rent_savings_pct(baseline_lamports: u64, blubber_lamports: u64) -> f64 {
        if baseline_lamports == 0 {
            return 0.0;
        }
        let saved = (baseline_lamports as f64) - (blubber_lamports as f64);
        (saved / (baseline_lamports as f64)) * 100.0
    }

    pub struct CuTable {
        title: String,
        headers: Vec<String>,
        rows: Vec<(String, Vec<u64>)>,
    }

    impl CuTable {
        pub fn new(title: impl Into<String>, headers: &[&str]) -> Self {
            Self {
                title: title.into(),
                headers: headers.iter().map(|h| (*h).to_string()).collect(),
                rows: Vec::new(),
            }
        }

        pub fn row(&mut self, label: impl Into<String>, cus: &[u64]) {
            assert_eq!(cus.len(), self.headers.len(), "CU row width mismatch");
            self.rows.push((label.into(), cus.to_vec()));
        }

        pub fn render_markdown(&self) -> String {
            let mut out = String::new();
            let _ = writeln!(out, "\n### {}", self.title);
            let _ = write!(out, "| Operation |");
            for h in &self.headers {
                let _ = write!(out, " {h} |");
            }
            out.push('\n');
            let _ = write!(out, "| --- |");
            for _ in &self.headers {
                let _ = write!(out, " ---: |");
            }
            out.push('\n');
            for (label, cus) in &self.rows {
                let _ = write!(out, "| {label} |");
                for cu in cus {
                    let _ = write!(out, " {cu} CU |");
                }
                out.push('\n');
            }
            out
        }
    }

    pub struct RentTable {
        title: String,
        rows: Vec<(String, usize, u64, usize, u64)>,
    }

    impl RentTable {
        pub fn new(title: impl Into<String>) -> Self {
            Self {
                title: title.into(),
                rows: Vec::new(),
            }
        }

        pub fn row(
            &mut self,
            scenario: impl Into<String>,
            blubber_bytes: usize,
            blubber_lamports: u64,
            baseline_bytes: usize,
            baseline_lamports: u64,
        ) {
            self.rows.push((
                scenario.into(),
                blubber_bytes,
                blubber_lamports,
                baseline_bytes,
                baseline_lamports,
            ));
        }

        pub fn render_markdown(&self) -> String {
            let mut out = String::new();
            let _ = writeln!(out, "\n### {}", self.title);
            let _ = writeln!(
                out,
                "| Scenario | Blubber | Baseline | Savings |\n| --- | ---: | ---: | ---: |"
            );
            for (label, b_bytes, b_lam, base_bytes, base_lam) in &self.rows {
                let pct = rent_savings_pct(*base_lam, *b_lam);
                let b_sol = (*b_lam as f64) / 1e9;
                let base_sol = (*base_lam as f64) / 1e9;
                let _ = writeln!(
                    out,
                    "| {label} | {b_bytes} B ({b_sol:.5} SOL) | {base_bytes} B ({base_sol:.5} SOL) | {pct:.1}% |"
                );
            }
            out
        }
    }
}
