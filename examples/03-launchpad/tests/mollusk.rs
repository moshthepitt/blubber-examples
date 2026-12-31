//! Mollusk SBF integration & adversarial exploit tests for `03-launchpad`.

#![forbid(unsafe_code)]

use blubber::pinocchio_sdk::error::ProgramError;
use blubber::{Error, ErrorKind, Schema};
use blubber_example_launchpad::{
    Curve, FeeShare, GlobalConfig, GraduateChoiceInit, GraduationTargetRef, InitGlobalParamsInit,
    LaunchCurveParamsInit, LaunchpadError, LaunchpadIx, LaunchpadIxInit, CURVE_SEED, GLOBAL_SEED,
    SOL_VAULT_SEED,
};
use mollusk_svm::result::Check;
use solana_account::Account;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;
use solana_sdk_ids::system_program::ID as SYSTEM;
use test_support::{
    assert_rejected_atomically, find_non_canonical_pda, mollusk_for, system_account,
    to_blubber_addr,
};

const PROGRAM: Pubkey = Pubkey::new_from_array([0x31; 32]);
const ADMIN: Pubkey = Pubkey::new_from_array([0x32; 32]);
const FEE_VAULT: Pubkey = Pubkey::new_from_array([0x33; 32]);
const CREATOR: Pubkey = Pubkey::new_from_array([0x34; 32]);
const BUYER: Pubkey = Pubkey::new_from_array([0x35; 32]);
const ATTACKER: Pubkey = Pubkey::new_from_array([0x36; 32]);
const MINT: Pubkey = Pubkey::new_from_array([0x37; 32]);
const POOL: Pubkey = Pubkey::new_from_array([0x38; 32]);

fn global_pda() -> (Pubkey, u8) {
    Pubkey::find_program_address(&[GLOBAL_SEED], &PROGRAM)
}

fn curve_pda(mint: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[CURVE_SEED, mint.as_ref()], &PROGRAM)
}

fn sol_vault_pda(mint: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[SOL_VAULT_SEED, mint.as_ref()], &PROGRAM)
}

fn ix_init_global(global: Pubkey, admin: Pubkey, payer: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(global, false),
            AccountMeta::new_readonly(admin, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: LaunchpadIx::encode_vec(&LaunchpadIxInit::InitGlobal(InitGlobalParamsInit {
            fee_vault: to_blubber_addr(FEE_VAULT),
            default_fee_bps: 100,                      // 1% fee
            initial_virtual_sol: 30_000_000_000,       // 30 SOL virtual
            initial_virtual_tokens: 1_000_000_000_000, // 1T virtual tokens
            graduation_sol_threshold: 1_000_000_000,   // 1 SOL graduation threshold for tests
            protocol_name: "BlubberPump",
        }))
        .unwrap(),
    }
}

fn ix_launch_curve(
    global: Pubkey,
    curve: Pubkey,
    sol_vault: Pubkey,
    mint: Pubkey,
    creator: Pubkey,
    payer: Pubkey,
    splits: &[(Pubkey, u16)],
) -> Instruction {
    let fee_splits: Vec<FeeShare> = splits
        .iter()
        .map(|&(recipient, share_bps)| FeeShare {
            recipient: to_blubber_addr(recipient),
            share_bps,
        })
        .collect();
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new_readonly(global, false),
            AccountMeta::new(curve, false),
            AccountMeta::new(sol_vault, false),
            AccountMeta::new_readonly(mint, true),
            AccountMeta::new_readonly(creator, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: LaunchpadIx::encode_vec(&LaunchpadIxInit::LaunchCurve(LaunchCurveParamsInit {
            name: "Blubber Cat",
            symbol: "BCAT",
            uri: "https://example.com/bcat.json",
            fee_splits: &fee_splits,
        }))
        .unwrap(),
    }
}

fn ix_set_presale_cap(
    curve: Pubkey,
    creator: Pubkey,
    payer: Pubkey,
    buyer: Pubkey,
    max_sol: u64,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(curve, false),
            AccountMeta::new_readonly(creator, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: LaunchpadIx::encode_vec(&LaunchpadIxInit::SetPresaleCap {
            buyer: to_blubber_addr(buyer),
            max_sol,
        })
        .unwrap(),
    }
}

fn ix_buy(
    global: Pubkey,
    curve: Pubkey,
    sol_vault: Pubkey,
    buyer: Pubkey,
    fee_vault: Pubkey,
    sol_in: u64,
    min_tokens_out: u64,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new_readonly(global, false),
            AccountMeta::new(curve, false),
            AccountMeta::new(sol_vault, false),
            AccountMeta::new(buyer, true),
            AccountMeta::new(fee_vault, false),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: LaunchpadIx::encode_vec(&LaunchpadIxInit::Buy {
            sol_in,
            min_tokens_out,
        })
        .unwrap(),
    }
}

fn ix_update_metadata(
    curve: Pubkey,
    creator: Pubkey,
    payer: Pubkey,
    uri: &str,
    tag: Option<&str>,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(curve, false),
            AccountMeta::new_readonly(creator, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: LaunchpadIx::encode_vec(&LaunchpadIxInit::UpdateMetadata { uri, tag }).unwrap(),
    }
}

fn ix_graduate_raydium(curve: Pubkey, creator: Pubkey, payer: Pubkey, pool: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(curve, false),
            AccountMeta::new(creator, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: LaunchpadIx::encode_vec(&LaunchpadIxInit::Graduate(GraduateChoiceInit::Raydium {
            pool: to_blubber_addr(pool),
        }))
        .unwrap(),
    }
}

fn ix_graduate_custom(
    curve: Pubkey,
    creator: Pubkey,
    payer: Pubkey,
    label: &str,
    pool: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(curve, false),
            AccountMeta::new(creator, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: LaunchpadIx::encode_vec(&LaunchpadIxInit::Graduate(GraduateChoiceInit::CustomDex {
            label,
            pool: to_blubber_addr(pool),
        }))
        .unwrap(),
    }
}

#[test]
fn full_launchpad_lifecycle_presale_buy_metadata_and_graduation() {
    let mut mollusk = mollusk_for(&PROGRAM, "blubber_example_launchpad");
    mollusk.sysvars_mut().clock.unix_timestamp = 1_800_000_000;
    let (global_key, _) = global_pda();
    let (curve_key, _) = curve_pda(&MINT);
    let (sol_vault_key, _) = sol_vault_pda(&MINT);

    // 1. InitGlobal.
    let res = mollusk.process_and_validate_instruction(
        &ix_init_global(global_key, ADMIN, ADMIN),
        &[
            (global_key, Account::default()),
            (ADMIN, system_account(20_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let global_acct = res.get_account(&global_key).unwrap().clone();
    GlobalConfig::verify(&global_acct.data).unwrap();
    assert_eq!(
        GlobalConfig::open(&global_acct.data)
            .unwrap()
            .protocol_name()
            .unwrap(),
        "BlubberPump"
    );

    // 2. LaunchCurve with collaborator fee split (also prefunds `sol_vault` to rent-exempt floor).
    let res = mollusk.process_and_validate_instruction(
        &ix_launch_curve(
            global_key,
            curve_key,
            sol_vault_key,
            MINT,
            CREATOR,
            CREATOR,
            &[(CREATOR, 7_500), (FEE_VAULT, 2_500)],
        ),
        &[
            (global_key, global_acct.clone()),
            (curve_key, Account::default()),
            (sol_vault_key, Account::default()),
            (MINT, Account::default()),
            (CREATOR, system_account(20_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let mut curve_acct = res.get_account(&curve_key).unwrap().clone();
    let sol_vault_acct = res.get_account(&sol_vault_key).unwrap().clone();
    let sol_vault_rent_floor = sol_vault_acct.lamports;
    assert!(sol_vault_rent_floor > 0);
    let mut creator_acct = res.get_account(&CREATOR).unwrap().clone();

    // 3. Configure presale allowlist cap for BUYER (2 SOL), verify removal via max_sol=0
    // re-opens public trading, then re-add BUYER for the presale test.
    let res = mollusk.process_and_validate_instruction(
        &ix_set_presale_cap(curve_key, CREATOR, CREATOR, BUYER, 2_000_000_000),
        &[
            (curve_key, curve_acct.clone()),
            (CREATOR, creator_acct.clone()),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    curve_acct = res.get_account(&curve_key).unwrap().clone();
    creator_acct = res.get_account(&CREATOR).unwrap().clone();

    // Removing the only presale entry with `max_sol = 0` shrinks and refunds rent.
    let len_with_presale = curve_acct.data.len();
    let creator_before_remove = creator_acct.lamports;
    let res = mollusk.process_and_validate_instruction(
        &ix_set_presale_cap(curve_key, CREATOR, CREATOR, BUYER, 0),
        &[
            (curve_key, curve_acct.clone()),
            (CREATOR, creator_acct.clone()),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    curve_acct = res.get_account(&curve_key).unwrap().clone();
    creator_acct = res.get_account(&CREATOR).unwrap().clone();
    assert!(curve_acct.data.len() < len_with_presale);
    assert!(creator_acct.lamports > creator_before_remove);
    Curve::verify(&curve_acct.data).unwrap();
    assert_eq!(
        Curve::open(&curve_acct.data)
            .unwrap()
            .presale_allowlist()
            .unwrap()
            .len()
            .unwrap(),
        0
    );

    // Re-add BUYER to test presale gating.
    let res = mollusk.process_and_validate_instruction(
        &ix_set_presale_cap(curve_key, CREATOR, CREATOR, BUYER, 2_000_000_000),
        &[
            (curve_key, curve_acct.clone()),
            (CREATOR, creator_acct.clone()),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    curve_acct = res.get_account(&curve_key).unwrap().clone();
    creator_acct = res.get_account(&CREATOR).unwrap().clone();

    // 4. Non-allowlisted attacker is rejected during presale.
    let attacker_buy_accts = vec![
        (global_key, global_acct.clone()),
        (curve_key, curve_acct.clone()),
        (sol_vault_key, Account::default()),
        (ATTACKER, system_account(5_000_000_000)),
        (FEE_VAULT, system_account(1_000_000)),
        mollusk_svm::program::keyed_account_for_system_program(),
    ];
    assert_rejected_atomically(
        &mollusk,
        &ix_buy(
            global_key,
            curve_key,
            sol_vault_key,
            ATTACKER,
            FEE_VAULT,
            500_000_000,
            1,
        ),
        &attacker_buy_accts,
        ProgramError::from(LaunchpadError::PresaleCapExceeded),
        0,
    );

    // 5. First tiny buy (500,000 lamports < 890,880 rent floor) succeeds because `sol_vault` is prefunded,
    // followed by 1.05 SOL buy crossing graduation threshold.
    let fee_before = 1_000_000u64;
    let curve_lamports_before_buy = curve_acct.lamports;
    let tiny = mollusk.process_and_validate_instruction(
        &ix_buy(
            global_key,
            curve_key,
            sol_vault_key,
            BUYER,
            FEE_VAULT,
            500_000,
            1,
        ),
        &[
            (global_key, global_acct.clone()),
            (curve_key, curve_acct.clone()),
            (sol_vault_key, sol_vault_acct),
            (BUYER, system_account(5_000_000_000)),
            (FEE_VAULT, system_account(fee_before)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success(), Check::inner_instruction_count(2)],
    );
    curve_acct = tiny.get_account(&curve_key).unwrap().clone();
    let sol_vault_after_tiny = tiny.get_account(&sol_vault_key).unwrap().clone();
    let fee_after_tiny = tiny.get_account(&FEE_VAULT).unwrap().clone();

    let res = mollusk.process_and_validate_instruction(
        &ix_buy(
            global_key,
            curve_key,
            sol_vault_key,
            BUYER,
            FEE_VAULT,
            1_050_000_000,
            1,
        ),
        &[
            (global_key, global_acct.clone()),
            (curve_key, curve_acct.clone()),
            (sol_vault_key, sol_vault_after_tiny),
            (BUYER, system_account(5_000_000_000)),
            (FEE_VAULT, fee_after_tiny),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success(), Check::inner_instruction_count(2)],
    );
    curve_acct = res.get_account(&curve_key).unwrap().clone();
    let sol_vault_acct = res.get_account(&sol_vault_key).unwrap().clone();
    assert_eq!(curve_acct.lamports, curve_lamports_before_buy);
    assert_eq!(
        sol_vault_acct.lamports,
        sol_vault_rent_floor + 495_000 + 1_039_500_000
    );
    assert!(res.get_account(&FEE_VAULT).unwrap().lamports > fee_before);
    Curve::verify(&curve_acct.data).unwrap();
    assert!(Curve::open(&curve_acct.data).unwrap().complete().unwrap());

    // 6. Update metadata URI + push tag: `creator` pays for growth, not `sol_vault` reserves.
    let creator_before_meta = creator_acct.lamports;
    let res = mollusk.process_and_validate_instruction(
        &ix_update_metadata(
            curve_key,
            CREATOR,
            CREATOR,
            "https://arweave.net/bcat-v2.json",
            Some("graduated"),
        ),
        &[
            (curve_key, curve_acct.clone()),
            (CREATOR, creator_acct.clone()),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    curve_acct = res.get_account(&curve_key).unwrap().clone();
    creator_acct = res.get_account(&CREATOR).unwrap().clone();
    assert!(
        creator_acct.lamports < creator_before_meta,
        "post-buy curve growth must be paid by payer, not absorbed by buyer reserves"
    );

    // 7. Graduate to variable-width enum `CustomDex` and clear presale allowlist.
    let res = mollusk.process_and_validate_instruction(
        &ix_graduate_custom(curve_key, CREATOR, CREATOR, "meteora-dlmm", POOL),
        &[
            (curve_key, curve_acct),
            (CREATOR, creator_acct),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let final_curve = res.get_account(&curve_key).unwrap().clone();
    let final_creator = res.get_account(&CREATOR).unwrap().clone();
    Curve::verify(&final_curve.data).unwrap();
    let view = Curve::open(&final_curve.data).unwrap();
    assert_eq!(view.presale_allowlist().unwrap().len().unwrap(), 0);
    assert_eq!(view.graduation_ts().unwrap().0, Some(1_800_000_000));
    match view.graduation_target().unwrap() {
        GraduationTargetRef::CustomDex { label, pool } => {
            assert_eq!(label, "meteora-dlmm");
            assert_eq!(pool, blubber::Address::new_from_array(POOL.to_bytes()));
        }
        _ => panic!("expected CustomDex graduation target"),
    }

    // 8. Re-graduation and post-graduation metadata updates are rejected cleanly.
    assert_rejected_atomically(
        &mollusk,
        &ix_graduate_raydium(curve_key, CREATOR, CREATOR, POOL),
        &[
            (curve_key, final_curve.clone()),
            (CREATOR, final_creator.clone()),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ProgramError::from(LaunchpadError::AlreadyGraduated),
        0,
    );
    assert_rejected_atomically(
        &mollusk,
        &ix_update_metadata(curve_key, CREATOR, CREATOR, "https://evil.example", None),
        &[
            (curve_key, final_curve),
            (CREATOR, final_creator),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ProgramError::from(LaunchpadError::AlreadyGraduated),
        0,
    );
}

#[test]
fn graduates_to_raydium_target() {
    let mut mollusk = mollusk_for(&PROGRAM, "blubber_example_launchpad");
    mollusk.sysvars_mut().clock.unix_timestamp = 1_800_000_100;
    let (global_key, _) = global_pda();
    let raydium_mint = Pubkey::new_from_array([0x3a; 32]);
    let (curve_key, _) = curve_pda(&raydium_mint);
    let (sol_vault_key, _) = sol_vault_pda(&raydium_mint);

    let global_acct = mollusk
        .process_and_validate_instruction(
            &ix_init_global(global_key, ADMIN, ADMIN),
            &[
                (global_key, Account::default()),
                (ADMIN, system_account(20_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        )
        .get_account(&global_key)
        .unwrap()
        .clone();
    let launched = mollusk.process_and_validate_instruction(
        &ix_launch_curve(
            global_key,
            curve_key,
            sol_vault_key,
            raydium_mint,
            CREATOR,
            CREATOR,
            &[],
        ),
        &[
            (global_key, global_acct.clone()),
            (curve_key, Account::default()),
            (sol_vault_key, Account::default()),
            (raydium_mint, Account::default()),
            (CREATOR, system_account(20_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let curve_acct = launched.get_account(&curve_key).unwrap().clone();
    let sol_vault_acct = launched.get_account(&sol_vault_key).unwrap().clone();
    let creator_acct = launched.get_account(&CREATOR).unwrap().clone();

    let bought = mollusk.process_and_validate_instruction(
        &ix_buy(
            global_key,
            curve_key,
            sol_vault_key,
            BUYER,
            FEE_VAULT,
            1_050_000_000,
            1,
        ),
        &[
            (global_key, global_acct),
            (curve_key, curve_acct),
            (sol_vault_key, sol_vault_acct),
            (BUYER, system_account(5_000_000_000)),
            (FEE_VAULT, system_account(1_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let curve_acct = bought.get_account(&curve_key).unwrap().clone();
    let graduated = mollusk.process_and_validate_instruction(
        &ix_graduate_raydium(curve_key, CREATOR, CREATOR, POOL),
        &[
            (curve_key, curve_acct),
            (CREATOR, creator_acct),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let final_curve = graduated.get_account(&curve_key).unwrap();
    Curve::verify(&final_curve.data).unwrap();
    let view = Curve::open(&final_curve.data).unwrap();
    match view.graduation_target().unwrap() {
        GraduationTargetRef::Raydium { pool } => {
            assert_eq!(pool, blubber::Address::new_from_array(POOL.to_bytes()));
        }
        _ => panic!("expected Raydium graduation target"),
    }
}

mod exploits {
    use super::*;

    #[test]
    fn rejects_spoofed_fee_vault_slippage_wrong_pda_and_type_cosplay() {
        let mollusk = mollusk_for(&PROGRAM, "blubber_example_launchpad");
        let (global_key, _) = global_pda();
        let (curve_key, _) = curve_pda(&MINT);
        let (sol_vault_key, _) = sol_vault_pda(&MINT);

        let res = mollusk.process_and_validate_instruction(
            &ix_init_global(global_key, ADMIN, ADMIN),
            &[
                (global_key, Account::default()),
                (ADMIN, system_account(20_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        let global_acct = res.get_account(&global_key).unwrap().clone();

        // 0. Unsigned mint on LaunchCurve rejected (blocks PDA squatting).
        let mut unsigned_launch = ix_launch_curve(
            global_key,
            curve_key,
            sol_vault_key,
            MINT,
            CREATOR,
            CREATOR,
            &[],
        );
        unsigned_launch.accounts[3].is_signer = false;
        assert_rejected_atomically(
            &mollusk,
            &unsigned_launch,
            &[
                (global_key, global_acct.clone()),
                (curve_key, Account::default()),
                (sol_vault_key, Account::default()),
                (MINT, Account::default()),
                (CREATOR, system_account(20_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            ProgramError::MissingRequiredSignature,
            0,
        );

        let res = mollusk.process_and_validate_instruction(
            &ix_launch_curve(
                global_key,
                curve_key,
                sol_vault_key,
                MINT,
                CREATOR,
                CREATOR,
                &[],
            ),
            &[
                (global_key, global_acct.clone()),
                (curve_key, Account::default()),
                (sol_vault_key, Account::default()),
                (MINT, Account::default()),
                (CREATOR, system_account(20_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        let curve_acct = res.get_account(&curve_key).unwrap().clone();

        // 1. Spoofed fee_vault rejected atomically.
        let bad_fee_accts = vec![
            (global_key, global_acct.clone()),
            (curve_key, curve_acct.clone()),
            (sol_vault_key, Account::default()),
            (BUYER, system_account(5_000_000_000)),
            (ATTACKER, system_account(1_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_buy(
                global_key,
                curve_key,
                sol_vault_key,
                BUYER,
                ATTACKER,
                100_000_000,
                1,
            ),
            &bad_fee_accts,
            Error::from(ErrorKind::Unauthorized).into(),
            0,
        );

        // 1b. Wrong sol_vault PDA rejected atomically.
        let bad_sol_vault = Pubkey::new_from_array([0x59; 32]);
        assert_rejected_atomically(
            &mollusk,
            &ix_buy(
                global_key,
                curve_key,
                bad_sol_vault,
                BUYER,
                FEE_VAULT,
                100_000_000,
                1,
            ),
            &[
                (global_key, global_acct.clone()),
                (curve_key, curve_acct.clone()),
                (bad_sol_vault, Account::default()),
                (BUYER, system_account(5_000_000_000)),
                (FEE_VAULT, system_account(1_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            ProgramError::InvalidSeeds,
            0,
        );

        // 1c. Fake System Program rejected on Buy.
        let fake_sys = Pubkey::new_from_array([0x5a; 32]);
        let mut fake_sys_ix = ix_buy(
            global_key,
            curve_key,
            sol_vault_key,
            BUYER,
            FEE_VAULT,
            100_000_000,
            1,
        );
        fake_sys_ix.accounts[5].pubkey = fake_sys;
        assert_rejected_atomically(
            &mollusk,
            &fake_sys_ix,
            &[
                (global_key, global_acct.clone()),
                (curve_key, curve_acct.clone()),
                (sol_vault_key, Account::default()),
                (BUYER, system_account(5_000_000_000)),
                (FEE_VAULT, system_account(1_000_000)),
                (fake_sys, system_account(1_000_000)),
            ],
            ProgramError::IncorrectProgramId,
            0,
        );

        // 2. Slippage exceeded rejected atomically.
        let buy_accts = vec![
            (global_key, global_acct.clone()),
            (curve_key, curve_acct.clone()),
            (sol_vault_key, Account::default()),
            (BUYER, system_account(5_000_000_000)),
            (FEE_VAULT, system_account(1_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_buy(
                global_key,
                curve_key,
                sol_vault_key,
                BUYER,
                FEE_VAULT,
                100_000_000,
                u64::MAX,
            ),
            &buy_accts,
            ProgramError::from(LaunchpadError::SlippageExceeded),
            0,
        );

        // 3. Swapped account type: pass GlobalConfig where Curve is expected -> Discriminator.
        let cosplay_accts = vec![
            (global_key, global_acct.clone()),
            (CREATOR, system_account(20_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_update_metadata(global_key, CREATOR, CREATOR, "https://evil", None),
            &cosplay_accts,
            Error::from(ErrorKind::Discriminator).into(),
            0,
        );

        // 4. Premature graduation before threshold rejected.
        assert_rejected_atomically(
            &mollusk,
            &ix_graduate_custom(curve_key, CREATOR, CREATOR, "premature", POOL),
            &[
                (curve_key, curve_acct),
                (CREATOR, system_account(20_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            ProgramError::from(LaunchpadError::CurveNotReady),
            0,
        );

        // 5. Non-canonical PDA bump rejected on LaunchCurve.
        let other_mint = Pubkey::new_from_array([0x39; 32]);
        let (bad_curve, _) = find_non_canonical_pda(&[CURVE_SEED, other_mint.as_ref()], &PROGRAM);
        let (other_sol_vault, _) = sol_vault_pda(&other_mint);
        assert_rejected_atomically(
            &mollusk,
            &ix_launch_curve(
                global_key,
                bad_curve,
                other_sol_vault,
                other_mint,
                CREATOR,
                CREATOR,
                &[],
            ),
            &[
                (global_key, global_acct),
                (bad_curve, Account::default()),
                (other_sol_vault, Account::default()),
                (other_mint, Account::default()),
                (CREATOR, system_account(20_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            ProgramError::InvalidSeeds,
            0,
        );
    }
}
