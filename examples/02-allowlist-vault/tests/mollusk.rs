//! Mollusk SBF integration & adversarial exploit tests (including SPL Token CPI
//! and pre-created ATA setup defence) for `02-allowlist-vault`.

#![forbid(unsafe_code)]

use blubber::pinocchio_sdk::error::ProgramError;
use blubber::{Error, ErrorKind, FixedOption, Schema};
use blubber_example_allowlist_vault::{
    VaultConfig, VaultError, VaultIx, VaultIxInit, RENT_PAYER_SEED, VAULT_SEED,
};
use mollusk_svm::result::Check;
use mollusk_svm::Mollusk;
use mollusk_svm_programs_token::associated_token as mollusk_ata;
use mollusk_svm_programs_token::token as mollusk_token;
use solana_account::Account;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;
use solana_sdk_ids::system_program::ID as SYSTEM;
use test_support::spl::{
    add_token_programs, ata_program_id, derive_ata as derive_ata_with_bump, spl_mint_account,
    spl_token_account_with_state as spl_token_account, token_balance, token_program_id,
};
use test_support::{
    assert_rejected_atomically, find_non_canonical_pda, mollusk_for, system_account,
    to_blubber_addr,
};

const PROGRAM: Pubkey = Pubkey::new_from_array([0x21; 32]);
const AUTHORITY: Pubkey = Pubkey::new_from_array([0x22; 32]);
const PAYER: Pubkey = Pubkey::new_from_array([0x23; 32]);
const ALICE: Pubkey = Pubkey::new_from_array([0x24; 32]);
const BOB: Pubkey = Pubkey::new_from_array([0x25; 32]);
const ATTACKER: Pubkey = Pubkey::new_from_array([0x26; 32]);
const MINT: Pubkey = Pubkey::new_from_array([0x27; 32]);
const OTHER_MINT: Pubkey = Pubkey::new_from_array([0x28; 32]);
const FAKE_TOKEN_PROG: Pubkey = Pubkey::new_from_array([0x29; 32]);

fn vault_pda(authority: &Pubkey, mint: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[VAULT_SEED, authority.as_ref(), mint.as_ref()], &PROGRAM)
}

fn rent_payer_pda(vault: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[RENT_PAYER_SEED, vault.as_ref()], &PROGRAM)
}

fn derive_ata(wallet: &Pubkey, mint: &Pubkey) -> Pubkey {
    derive_ata_with_bump(wallet, mint).0
}

fn setup_mollusk() -> Mollusk {
    let mut mollusk = mollusk_for(&PROGRAM, "blubber_example_allowlist_vault");
    add_token_programs(&mut mollusk);
    mollusk.sysvars_mut().clock.unix_timestamp = 1_000;
    mollusk
}

fn ix_init(vault: Pubkey, rent_payer: Pubkey, vault_ata: Pubkey, mint: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(vault, false),
            AccountMeta::new_readonly(rent_payer, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(AUTHORITY, true),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
            AccountMeta::new_readonly(ata_program_id(), false),
        ],
        data: VaultIx::encode_vec(&VaultIxInit::InitVault).unwrap(),
    }
}

fn ix_upsert(
    vault: Pubkey,
    authority: Pubkey,
    rent_payer: Pubkey,
    beneficiary: Pubkey,
    max_amount: u64,
    expires_at: Option<i64>,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(vault, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(rent_payer, false),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: VaultIx::encode_vec(&VaultIxInit::UpsertQuota {
            beneficiary: to_blubber_addr(beneficiary),
            max_amount,
            expires_at: FixedOption::from(expires_at),
        })
        .unwrap(),
    }
}

fn ix_claim(
    vault: Pubkey,
    beneficiary: Pubkey,
    vault_ata: Pubkey,
    beneficiary_ata: Pubkey,
    token_prog: Pubkey,
    amount: u64,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(vault, false),
            AccountMeta::new_readonly(beneficiary, true),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(beneficiary_ata, false),
            AccountMeta::new_readonly(token_prog, false),
        ],
        data: VaultIx::encode_vec(&VaultIxInit::Claim { amount }).unwrap(),
    }
}

fn ix_revoke(
    vault: Pubkey,
    authority: Pubkey,
    rent_payer: Pubkey,
    beneficiary: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(vault, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(rent_payer, false),
        ],
        data: VaultIx::encode_vec(&VaultIxInit::RevokeQuota {
            beneficiary: to_blubber_addr(beneficiary),
        })
        .unwrap(),
    }
}

fn ix_purge_expired(vault: Pubkey, authority: Pubkey, rent_payer: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(vault, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(rent_payer, false),
        ],
        data: VaultIx::encode_vec(&VaultIxInit::PurgeExpired).unwrap(),
    }
}

fn ix_set_paused(vault: Pubkey, authority: Pubkey, paused: bool) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(vault, false),
            AccountMeta::new_readonly(authority, true),
        ],
        data: VaultIx::encode_vec(&VaultIxInit::SetPaused { paused }).unwrap(),
    }
}

fn ix_close(
    vault: Pubkey,
    vault_ata: Pubkey,
    rent_payer: Pubkey,
    authority: Pubkey,
    dest: Pubkey,
    dest_ata: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(vault, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(rent_payer, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(dest, false),
            AccountMeta::new(dest_ata, false),
            AccountMeta::new_readonly(token_program_id(), false),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: VaultIx::encode_vec(&VaultIxInit::CloseVault).unwrap(),
    }
}

#[test]
fn full_vault_lifecycle_with_spl_token_cpi_pda_payer_and_purge() {
    let mut mollusk = setup_mollusk();
    let (vault_key, _) = vault_pda(&AUTHORITY, &MINT);
    let (rp_key, _) = rent_payer_pda(&vault_key);
    let vault_ata = derive_ata(&vault_key, &MINT);
    let alice_ata = derive_ata(&ALICE, &MINT);

    // 1. InitVault creates VaultConfig PDA with 256B reserve + vault ATA idempotently.
    let init_accounts = vec![
        (vault_key, Account::default()),
        (rp_key, system_account(5_000_000)),
        (vault_ata, Account::default()),
        (MINT, spl_mint_account(&AUTHORITY, 1_000_000, 6)),
        (AUTHORITY, system_account(1_000_000)),
        (PAYER, system_account(20_000_000)),
        mollusk_svm::program::keyed_account_for_system_program(),
        mollusk_token::keyed_account(),
        mollusk_ata::keyed_account(),
    ];
    let res = mollusk.process_and_validate_instruction(
        &ix_init(vault_key, rp_key, vault_ata, MINT),
        &init_accounts,
        &[
            Check::success(),
            Check::account(&vault_key).owner(&PROGRAM).build(),
            Check::account(&vault_ata)
                .owner(&token_program_id())
                .build(),
        ],
    );
    let mut vault_acct = res.get_account(&vault_key).unwrap().clone();
    let mut rp_acct = res.get_account(&rp_key).unwrap().clone();
    // Fund vault ATA with 1,000 tokens.
    let mut vault_ata_acct = spl_token_account(&MINT, &vault_key, 1_000, false);
    let mut alice_ata_acct = spl_token_account(&MINT, &ALICE, 0, false);

    // 2. Upsert 5 quotas so entries 1-4 fit inside the 256B reserve (0 inner CPIs)
    // and entry #5 crosses the reserve threshold, executing the signed `Payer::Pda` System CPI!
    let extra_users = [
        Pubkey::new_from_array([0x41; 32]),
        Pubkey::new_from_array([0x42; 32]),
        Pubkey::new_from_array([0x43; 32]),
    ];
    let inserts: &[(Pubkey, u64, Option<i64>, usize)] = &[
        (ALICE, 1_000, None, 0),
        (BOB, 500, Some(1_500), 0),
        (extra_users[0], 100, Some(1_500), 0),
        (extra_users[1], 100, Some(1_500), 0),
        // 5th insert: remaining spare drops below 64B -> triggers Payer::Pda top-up CPI.
        (extra_users[2], 100, Some(1_500), 1),
    ];
    for &(user, max_amt, exp, expected_cpis) in inserts {
        let rp_before = rp_acct.lamports;
        let upsert_accts = vec![
            (vault_key, vault_acct.clone()),
            (AUTHORITY, system_account(1_000_000)),
            (rp_key, rp_acct.clone()),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        let res = mollusk.process_and_validate_instruction(
            &ix_upsert(vault_key, AUTHORITY, rp_key, user, max_amt, exp),
            &upsert_accts,
            &[
                Check::success(),
                Check::inner_instruction_count(expected_cpis),
            ],
        );
        vault_acct = res.get_account(&vault_key).unwrap().clone();
        rp_acct = res.get_account(&rp_key).unwrap().clone();
        if expected_cpis > 0 {
            assert!(
                rp_acct.lamports < rp_before,
                "Payer::Pda top-up must draw rent lamports from rent_payer"
            );
        }
    }

    // 3. Alice claims 1,000 tokens via SPL Token CPI (1 inner instruction).
    let claim_accts = vec![
        (vault_key, vault_acct.clone()),
        (ALICE, system_account(1_000_000)),
        (vault_ata, vault_ata_acct.clone()),
        (alice_ata, alice_ata_acct.clone()),
        mollusk_token::keyed_account(),
    ];
    let res = mollusk.process_and_validate_instruction(
        &ix_claim(
            vault_key,
            ALICE,
            vault_ata,
            alice_ata,
            token_program_id(),
            1_000,
        ),
        &claim_accts,
        &[Check::success(), Check::inner_instruction_count(1)],
    );
    vault_acct = res.get_account(&vault_key).unwrap().clone();
    vault_ata_acct = res.get_account(&vault_ata).unwrap().clone();
    alice_ata_acct = res.get_account(&alice_ata).unwrap().clone();
    assert_eq!(token_balance(&vault_ata_acct), 0);
    assert_eq!(token_balance(&alice_ata_acct), 1_000);

    // 4. Advance clock past expiry (t=2_000) and purge all 4 expired entries + shrink + refund.
    let len_before_purge = vault_acct.data.len();
    let rp_before_purge = rp_acct.lamports;
    mollusk.sysvars_mut().clock.unix_timestamp = 2_000;
    let purge_accts = vec![
        (vault_key, vault_acct.clone()),
        (AUTHORITY, system_account(1_000_000)),
        (rp_key, rp_acct.clone()),
    ];
    let res = mollusk.process_and_validate_instruction(
        &ix_purge_expired(vault_key, AUTHORITY, rp_key),
        &purge_accts,
        &[Check::success()],
    );
    vault_acct = res.get_account(&vault_key).unwrap().clone();
    rp_acct = res.get_account(&rp_key).unwrap().clone();
    assert!(
        vault_acct.data.len() < len_before_purge,
        "PurgeExpired must shrink vault"
    );
    assert!(
        rp_acct.lamports > rp_before_purge,
        "PurgeExpired must refund rent to rent_payer"
    );

    VaultConfig::verify(&vault_acct.data).unwrap();
    let view = VaultConfig::open(&vault_acct.data).unwrap();
    assert_eq!(view.quotas().unwrap().len().unwrap(), 1);
    assert_eq!(view.total_allocated(), 1_000);
    assert_eq!(view.total_claimed(), 1_000);

    // 5. Revoke Alice's completed entry and verify RevokeQuota also works with a 0-lamport rent_payer.
    let revoke_zero_rp = vec![
        (vault_key, vault_acct.clone()),
        (AUTHORITY, system_account(1_000_000)),
        (rp_key, Account::default()),
    ];
    mollusk.process_and_validate_instruction(
        &ix_revoke(vault_key, AUTHORITY, rp_key, ALICE),
        &revoke_zero_rp,
        &[
            Check::success(),
            Check::account(&rp_key).lamports(0).build(),
        ],
    );

    let revoke_accts = vec![
        (vault_key, vault_acct.clone()),
        (AUTHORITY, system_account(1_000_000)),
        (rp_key, rp_acct.clone()),
    ];
    let res = mollusk.process_and_validate_instruction(
        &ix_revoke(vault_key, AUTHORITY, rp_key, ALICE),
        &revoke_accts,
        &[Check::success()],
    );
    vault_acct = res.get_account(&vault_key).unwrap().clone();
    rp_acct = res.get_account(&rp_key).unwrap().clone();

    let authority_ata = derive_ata(&AUTHORITY, &MINT);
    let authority_ata_acct = spl_token_account(&MINT, &AUTHORITY, 0, false);
    let expected_total_sol =
        1_000_000 + vault_acct.lamports + vault_ata_acct.lamports + rp_acct.lamports;
    let close_accts = vec![
        (vault_key, vault_acct.clone()),
        (vault_ata, vault_ata_acct.clone()),
        (rp_key, rp_acct.clone()),
        (AUTHORITY, system_account(1_000_000)),
        (authority_ata, authority_ata_acct),
        mollusk_token::keyed_account(),
        mollusk_svm::program::keyed_account_for_system_program(),
    ];
    mollusk.process_and_validate_instruction(
        &ix_close(
            vault_key,
            vault_ata,
            rp_key,
            AUTHORITY,
            AUTHORITY,
            authority_ata,
        ),
        &close_accts,
        &[
            Check::success(),
            Check::account(&vault_key)
                .owner(&SYSTEM)
                .lamports(0)
                .space(0)
                .build(),
            Check::account(&vault_ata).lamports(0).build(),
            Check::account(&rp_key).lamports(0).build(),
            Check::account(&AUTHORITY)
                .lamports(expected_total_sol)
                .build(),
        ],
    );
}

mod exploits {
    use super::*;

    #[test]
    fn defeats_precreated_ata_and_dust_pda_griefing() {
        let mollusk = setup_mollusk();
        let (vault_key, _) = vault_pda(&AUTHORITY, &MINT);
        let (rp_key, _) = rent_payer_pda(&vault_key);
        let vault_ata = derive_ata(&vault_key, &MINT);

        // Attacker pre-creates the vault's ATA and sends 1 lamport
        // dust to the vault PDA before InitVault ever runs.
        let accounts = vec![
            (vault_key, system_account(1)),
            (rp_key, system_account(5_000_000)),
            (vault_ata, spl_token_account(&MINT, &vault_key, 77, false)),
            (MINT, spl_mint_account(&AUTHORITY, 1_000_000, 6)),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, system_account(20_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
            mollusk_ata::keyed_account(),
        ];
        mollusk.process_and_validate_instruction(
            &ix_init(vault_key, rp_key, vault_ata, MINT),
            &accounts,
            &[
                Check::success(),
                Check::account(&vault_key).owner(&PROGRAM).build(),
            ],
        );
    }

    #[test]
    fn rejects_spoofed_token_program_wrong_mint_aliasing_paused_and_overclaim() {
        let mut mollusk = setup_mollusk();
        let (vault_key, _) = vault_pda(&AUTHORITY, &MINT);
        let (rp_key, _) = rent_payer_pda(&vault_key);
        let vault_ata = derive_ata(&vault_key, &MINT);
        let alice_ata = derive_ata(&ALICE, &MINT);
        let wrong_mint_ata = derive_ata(&ALICE, &OTHER_MINT);

        let init_accounts = vec![
            (vault_key, Account::default()),
            (rp_key, system_account(5_000_000)),
            (vault_ata, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 1_000_000, 6)),
            (AUTHORITY, system_account(1_000_000)),
            (PAYER, system_account(20_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
            mollusk_ata::keyed_account(),
        ];
        let res = mollusk.process_and_validate_instruction(
            &ix_init(vault_key, rp_key, vault_ata, MINT),
            &init_accounts,
            &[Check::success()],
        );
        let vault_acct = res.get_account(&vault_key).unwrap().clone();
        let rp_acct = res.get_account(&rp_key).unwrap().clone();

        let upsert_accts = vec![
            (vault_key, vault_acct),
            (AUTHORITY, system_account(1_000_000)),
            (rp_key, rp_acct),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        let res = mollusk.process_and_validate_instruction(
            &ix_upsert(vault_key, AUTHORITY, rp_key, ALICE, 100, Some(1_500)),
            &upsert_accts,
            &[Check::success()],
        );
        let vault_acct = res.get_account(&vault_key).unwrap().clone();
        let vault_ata_acct = spl_token_account(&MINT, &vault_key, 1_000, false);
        let alice_ata_acct = spl_token_account(&MINT, &ALICE, 0, false);

        // 1. Over-claim rejected atomically.
        let claim_accts = vec![
            (vault_key, vault_acct.clone()),
            (ALICE, system_account(1_000_000)),
            (vault_ata, vault_ata_acct.clone()),
            (alice_ata, alice_ata_acct.clone()),
            mollusk_token::keyed_account(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_claim(
                vault_key,
                ALICE,
                vault_ata,
                alice_ata,
                token_program_id(),
                101,
            ),
            &claim_accts,
            ProgramError::from(VaultError::ExceedsQuota),
            0,
        );

        // 2. Spoofed token program ID rejected before any state change.
        let fake_prog_accts = vec![
            (vault_key, vault_acct.clone()),
            (ALICE, system_account(1_000_000)),
            (vault_ata, vault_ata_acct.clone()),
            (alice_ata, alice_ata_acct.clone()),
            (FAKE_TOKEN_PROG, system_account(1)),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_claim(vault_key, ALICE, vault_ata, alice_ata, FAKE_TOKEN_PROG, 50),
            &fake_prog_accts,
            ProgramError::IncorrectProgramId,
            0,
        );

        // 3. Wrong mint on beneficiary ATA rejected atomically.
        let wrong_mint_accts = vec![
            (vault_key, vault_acct.clone()),
            (ALICE, system_account(1_000_000)),
            (vault_ata, vault_ata_acct.clone()),
            (
                wrong_mint_ata,
                spl_token_account(&OTHER_MINT, &ALICE, 0, false),
            ),
            mollusk_token::keyed_account(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_claim(
                vault_key,
                ALICE,
                vault_ata,
                wrong_mint_ata,
                token_program_id(),
                50,
            ),
            &wrong_mint_accts,
            ProgramError::InvalidAccountData,
            0,
        );

        // 4. Duplicate vault_ata == beneficiary_ata aliasing rejected.
        let aliased_accts = vec![
            (vault_key, vault_acct.clone()),
            (ALICE, system_account(1_000_000)),
            (vault_ata, vault_ata_acct.clone()),
            mollusk_token::keyed_account(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_claim(
                vault_key,
                ALICE,
                vault_ata,
                vault_ata,
                token_program_id(),
                50,
            ),
            &aliased_accts,
            Error::from(ErrorKind::DuplicateAccount).into(),
            0,
        );

        // 5. Frozen beneficiary token account rejected.
        let frozen_accts = vec![
            (vault_key, vault_acct.clone()),
            (ALICE, system_account(1_000_000)),
            (vault_ata, vault_ata_acct.clone()),
            (alice_ata, spl_token_account(&MINT, &ALICE, 0, true)),
            mollusk_token::keyed_account(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_claim(
                vault_key,
                ALICE,
                vault_ata,
                alice_ata,
                token_program_id(),
                50,
            ),
            &frozen_accts,
            ProgramError::InvalidAccountData,
            0,
        );

        // 6. Expired quota rejected.
        mollusk.sysvars_mut().clock.unix_timestamp = 1_501;
        assert_rejected_atomically(
            &mollusk,
            &ix_claim(
                vault_key,
                ALICE,
                vault_ata,
                alice_ata,
                token_program_id(),
                50,
            ),
            &claim_accts,
            ProgramError::from(VaultError::QuotaExpired),
            0,
        );
        mollusk.sysvars_mut().clock.unix_timestamp = 1_000;

        // 7. Paused vault rejects claim.
        let pause_accts = vec![
            (vault_key, vault_acct.clone()),
            (AUTHORITY, system_account(1_000_000)),
        ];
        let paused = mollusk.process_and_validate_instruction(
            &ix_set_paused(vault_key, AUTHORITY, true),
            &pause_accts,
            &[Check::success()],
        );
        let paused_vault = paused.get_account(&vault_key).unwrap().clone();
        let paused_claim = vec![
            (vault_key, paused_vault),
            (ALICE, system_account(1_000_000)),
            (vault_ata, vault_ata_acct.clone()),
            (alice_ata, alice_ata_acct),
            mollusk_token::keyed_account(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_claim(
                vault_key,
                ALICE,
                vault_ata,
                alice_ata,
                token_program_id(),
                50,
            ),
            &paused_claim,
            ProgramError::from(VaultError::VaultPaused),
            0,
        );

        // 8. Cannot close non-empty vault.
        let authority_ata = derive_ata(&AUTHORITY, &MINT);
        let authority_ata_acct = spl_token_account(&MINT, &AUTHORITY, 0, false);
        let close_accts = vec![
            (vault_key, vault_acct.clone()),
            (vault_ata, vault_ata_acct.clone()),
            (rp_key, system_account(5_000_000)),
            (AUTHORITY, system_account(1_000_000)),
            (authority_ata, authority_ata_acct.clone()),
            mollusk_token::keyed_account(),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_close(
                vault_key,
                vault_ata,
                rp_key,
                AUTHORITY,
                AUTHORITY,
                authority_ata,
            ),
            &close_accts,
            ProgramError::from(VaultError::VaultNotEmpty),
            0,
        );

        // 8b. Decoy 0-balance non-ATA token account owned by vault cannot bypass close check.
        let decoy_ata = Pubkey::new_from_array([0x55; 32]);
        let decoy_close_accts = vec![
            (vault_key, vault_acct.clone()),
            (decoy_ata, spl_token_account(&MINT, &vault_key, 0, false)),
            (rp_key, system_account(5_000_000)),
            (AUTHORITY, system_account(1_000_000)),
            (authority_ata, authority_ata_acct),
            mollusk_token::keyed_account(),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_close(
                vault_key,
                decoy_ata,
                rp_key,
                AUTHORITY,
                AUTHORITY,
                authority_ata,
            ),
            &decoy_close_accts,
            ProgramError::InvalidSeeds,
            0,
        );

        // 8c. Decoy non-ATA token account owned by vault rejected on Claim.
        let decoy_claim_accts = vec![
            (vault_key, vault_acct.clone()),
            (ALICE, system_account(1_000_000)),
            (
                decoy_ata,
                spl_token_account(&MINT, &vault_key, 1_000, false),
            ),
            (alice_ata, spl_token_account(&MINT, &ALICE, 0, false)),
            mollusk_token::keyed_account(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_claim(
                vault_key,
                ALICE,
                decoy_ata,
                alice_ata,
                token_program_id(),
                50,
            ),
            &decoy_claim_accts,
            ProgramError::InvalidSeeds,
            0,
        );

        // 8d. Unauthorised close destination rejected.
        let attacker_ata = derive_ata(&ATTACKER, &MINT);
        let hijack_close_accts = vec![
            (vault_key, vault_acct.clone()),
            (vault_ata, vault_ata_acct),
            (rp_key, system_account(5_000_000)),
            (AUTHORITY, system_account(1_000_000)),
            (ATTACKER, system_account(1_000_000)),
            (attacker_ata, spl_token_account(&MINT, &ATTACKER, 0, false)),
            mollusk_token::keyed_account(),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_close(
                vault_key,
                vault_ata,
                rp_key,
                AUTHORITY,
                ATTACKER,
                attacker_ata,
            ),
            &hijack_close_accts,
            Error::from(ErrorKind::Unauthorized).into(),
            0,
        );

        // 8e. Missing signer & wrong authority signer rejected on SetPaused.
        let mut unsigned_pause = ix_set_paused(vault_key, AUTHORITY, true);
        unsigned_pause.accounts[1].is_signer = false;
        assert_rejected_atomically(
            &mollusk,
            &unsigned_pause,
            &[
                (vault_key, vault_acct.clone()),
                (AUTHORITY, system_account(1_000_000)),
            ],
            ProgramError::MissingRequiredSignature,
            0,
        );
        assert_rejected_atomically(
            &mollusk,
            &ix_set_paused(vault_key, ATTACKER, true),
            &[
                (vault_key, vault_acct),
                (ATTACKER, system_account(1_000_000)),
            ],
            Error::from(ErrorKind::Unauthorized).into(),
            0,
        );

        // 9. Non-canonical PDA bump rejected on InitVault.
        let (bad_vault, _) =
            find_non_canonical_pda(&[VAULT_SEED, ATTACKER.as_ref(), MINT.as_ref()], &PROGRAM);
        let (bad_rp, _) = rent_payer_pda(&bad_vault);
        let bad_ata = derive_ata(&bad_vault, &MINT);
        let bad_init_accts = vec![
            (bad_vault, Account::default()),
            (bad_rp, system_account(5_000_000)),
            (bad_ata, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 1_000_000, 6)),
            (ATTACKER, system_account(1_000_000)),
            (PAYER, system_account(20_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
            mollusk_ata::keyed_account(),
        ];
        let mut bad_ix = ix_init(bad_vault, bad_rp, bad_ata, MINT);
        bad_ix.accounts[4].pubkey = ATTACKER;
        assert_rejected_atomically(
            &mollusk,
            &bad_ix,
            &bad_init_accts,
            ProgramError::InvalidSeeds,
            0,
        );
    }
}

/// Full 22-vector `Harness::audit` verification on `blubber 0.8.1`:
/// `CloseVault` sweeps any remaining dust to `destination_ata` before closing
/// `vault_ata`, passing `probe:close_1atom_dust` cleanly.
#[test]
fn harness_audit_close_sweeps_1atom_dust() {
    use test_support::{Harness, SchemaSpec};

    let mut h = Harness::new(
        PROGRAM,
        "blubber_example_allowlist_vault",
        &[SchemaSpec::of::<VaultConfig>()],
    );
    let (vault, _) = vault_pda(&AUTHORITY, &MINT);
    let (rp, _) = rent_payer_pda(&vault);
    let vault_ata = derive_ata(&vault, &MINT);
    let authority_ata = derive_ata(&AUTHORITY, &MINT);
    h.fund(AUTHORITY, 10_000_000);
    h.fund(PAYER, 100_000_000);
    h.fund(rp, 20_000_000);
    h.put(MINT, spl_mint_account(&AUTHORITY, 1_000_000, 6));
    h.put(
        authority_ata,
        spl_token_account(&MINT, &AUTHORITY, 0, false),
    );

    h.exec(&ix_init(vault, rp, vault_ata, MINT));
    h.exec(&ix_set_paused(vault, AUTHORITY, true));
    h.audit(&ix_close(
        vault,
        vault_ata,
        rp,
        AUTHORITY,
        AUTHORITY,
        authority_ata,
    ));
}
