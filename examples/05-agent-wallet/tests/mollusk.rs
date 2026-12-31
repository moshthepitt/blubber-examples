//! Mollusk SBF integration, adversarial exploit suite, and SBF v3 CU benchmarks
//! for `05-agent-wallet`.

#![forbid(unsafe_code)]

use blubber::pinocchio_sdk::error::ProgramError;
use blubber::{Error, ErrorKind, FixedOption, Schema};
use blubber_example_agent_wallet::logic::MAX_ESCALATIONS;
use blubber_example_agent_wallet::{
    AgentError, AgentWallet, ProposalStatus, ProposeEscalationParamsInit,
    RegisterSessionParamsInit, SpendLimitEntry, WalletIx, WalletIxInit, WALLET_SEED,
};
use mollusk_svm::result::Check;
use mollusk_svm::Mollusk;
use solana_account::Account;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;
use solana_sdk_ids::system_program::ID as SYSTEM;
use test_support::spl::{
    add_token_programs, spl_token_account, spl_token_account_with_state, token_balance,
    token_program_id,
};
use test_support::{
    assert_rejected_atomically, find_non_canonical_pda, mollusk_for, system_account,
    to_blubber_addr,
};

const PROGRAM: Pubkey = Pubkey::new_from_array([0x51; 32]);
const OWNER: Pubkey = Pubkey::new_from_array([0x52; 32]);
const PAYER: Pubkey = Pubkey::new_from_array([0x53; 32]);
const GUARDIAN_1: Pubkey = Pubkey::new_from_array([0x54; 32]);
const GUARDIAN_2: Pubkey = Pubkey::new_from_array([0x55; 32]);
const GUARDIAN_3: Pubkey = Pubkey::new_from_array([0x56; 32]);
const GUARDIAN_4: Pubkey = Pubkey::new_from_array([0x57; 32]);
const AGENT_1: Pubkey = Pubkey::new_from_array([0x58; 32]);
const AGENT_2: Pubkey = Pubkey::new_from_array([0x59; 32]);
const ATTACKER: Pubkey = Pubkey::new_from_array([0x5A; 32]);
const MINT_USDC: Pubkey = Pubkey::new_from_array([0x5B; 32]);
const MINT_OTHER: Pubkey = Pubkey::new_from_array([0x5C; 32]);
const WALLET_TOKEN: Pubkey = Pubkey::new_from_array([0x5D; 32]);
const DEST_TOKEN: Pubkey = Pubkey::new_from_array([0x5E; 32]);
const OTHER_DEST_TOKEN: Pubkey = Pubkey::new_from_array([0x5F; 32]);
const FAKE_TOKEN_PROG: Pubkey = Pubkey::new_from_array([0x60; 32]);

const SALT: u64 = 7;

fn wallet_pda(owner: &Pubkey, salt: u64) -> (Pubkey, u8) {
    Pubkey::find_program_address(
        &[WALLET_SEED, owner.as_ref(), &salt.to_le_bytes()],
        &PROGRAM,
    )
}

fn setup_mollusk() -> Mollusk {
    let mut mollusk = mollusk_for(&PROGRAM, "blubber_example_agent_wallet");
    add_token_programs(&mut mollusk);
    mollusk.sysvars_mut().clock.unix_timestamp = 1_000;
    mollusk
}

fn ix_init(
    wallet: Pubkey,
    owner: Pubkey,
    salt: u64,
    threshold: u8,
    guardians: &[Pubkey],
) -> Instruction {
    let gs: Vec<_> = guardians.iter().copied().map(to_blubber_addr).collect();
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(wallet, false),
            AccountMeta::new_readonly(owner, true),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: WalletIx::encode_vec(&WalletIxInit::InitWallet {
            salt,
            threshold,
            guardians: &gs,
        })
        .unwrap(),
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_register_session(
    wallet: Pubkey,
    owner: Pubkey,
    agent: Pubkey,
    expires_at: Option<i64>,
    active: bool,
    label: &str,
    programs: &[Pubkey],
    limits: &[(Pubkey, u64, u64, i64)],
) -> Instruction {
    let progs: Vec<_> = programs.iter().copied().map(to_blubber_addr).collect();
    let lims: Vec<SpendLimitEntry> = limits
        .iter()
        .map(
            |&(mint, per_tx_cap, window_cap, window_secs)| SpendLimitEntry {
                mint: to_blubber_addr(mint),
                per_tx_cap,
                window_cap,
                window_secs,
            },
        )
        .collect();
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(wallet, false),
            AccountMeta::new_readonly(owner, true),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: WalletIx::encode_vec(&WalletIxInit::RegisterSession(RegisterSessionParamsInit {
            agent: to_blubber_addr(agent),
            expires_at: expires_at.map_or(FixedOption::none(), FixedOption::some),
            active,
            label,
            allowed_programs: &progs,
            mint_limits: &lims,
        }))
        .unwrap(),
    }
}

fn ix_revoke_session(
    wallet: Pubkey,
    authority: Pubkey,
    recipient: Pubkey,
    agent: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(wallet, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(recipient, false),
        ],
        data: WalletIx::encode_vec(&WalletIxInit::RevokeSession {
            agent: to_blubber_addr(agent),
        })
        .unwrap(),
    }
}

fn ix_agent_spend(
    wallet: Pubkey,
    agent: Pubkey,
    wallet_token: Pubkey,
    dest_token: Pubkey,
    token_prog: Pubkey,
    mint: Pubkey,
    amount: u64,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(wallet, false),
            AccountMeta::new_readonly(agent, true),
            AccountMeta::new(wallet_token, false),
            AccountMeta::new(dest_token, false),
            AccountMeta::new_readonly(token_prog, false),
        ],
        data: WalletIx::encode_vec(&WalletIxInit::AgentSpend {
            mint: to_blubber_addr(mint),
            amount,
        })
        .unwrap(),
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_propose_escalation(
    wallet: Pubkey,
    proposer: Pubkey,
    mint: Pubkey,
    destination: Pubkey,
    amount: u64,
    expires_at: i64,
    memo: &str,
    calldata: &[u8],
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(wallet, false),
            AccountMeta::new_readonly(proposer, true),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: WalletIx::encode_vec(&WalletIxInit::ProposeEscalation(
            ProposeEscalationParamsInit {
                mint: to_blubber_addr(mint),
                destination: to_blubber_addr(destination),
                amount,
                expires_at,
                memo,
                calldata,
            },
        ))
        .unwrap(),
    }
}

fn ix_approve_escalation(wallet: Pubkey, guardian: Pubkey, proposal_id: u64) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(wallet, false),
            AccountMeta::new_readonly(guardian, true),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: WalletIx::encode_vec(&WalletIxInit::ApproveEscalation { proposal_id }).unwrap(),
    }
}

fn ix_execute_escalation(
    wallet: Pubkey,
    executor: Pubkey,
    wallet_token: Pubkey,
    dest_token: Pubkey,
    token_prog: Pubkey,
    proposal_id: u64,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(wallet, false),
            AccountMeta::new_readonly(executor, true),
            AccountMeta::new(wallet_token, false),
            AccountMeta::new(dest_token, false),
            AccountMeta::new_readonly(token_prog, false),
        ],
        data: WalletIx::encode_vec(&WalletIxInit::ExecuteEscalation { proposal_id }).unwrap(),
    }
}

fn ix_update_guardians(
    wallet: Pubkey,
    owner: Pubkey,
    new_threshold: u8,
    guardians: &[Pubkey],
) -> Instruction {
    let gs: Vec<_> = guardians.iter().copied().map(to_blubber_addr).collect();
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(wallet, false),
            AccountMeta::new_readonly(owner, true),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: WalletIx::encode_vec(&WalletIxInit::UpdateGuardians {
            new_threshold,
            guardians: &gs,
        })
        .unwrap(),
    }
}

fn ix_prune_proposals(wallet: Pubkey, authority: Pubkey, recipient: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(wallet, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(recipient, false),
        ],
        data: WalletIx::encode_vec(&WalletIxInit::PruneProposals).unwrap(),
    }
}

fn ix_set_paused(wallet: Pubkey, authority: Pubkey, paused: bool) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(wallet, false),
            AccountMeta::new_readonly(authority, true),
        ],
        data: WalletIx::encode_vec(&WalletIxInit::SetPaused { paused }).unwrap(),
    }
}

fn ix_close_wallet(wallet: Pubkey, owner: Pubkey, destination: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(wallet, false),
            AccountMeta::new_readonly(owner, true),
            AccountMeta::new(destination, false),
        ],
        data: WalletIx::encode_vec(&WalletIxInit::CloseWallet).unwrap(),
    }
}

fn ix_reject_escalation(wallet: Pubkey, authority: Pubkey, proposal_id: u64) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(wallet, false),
            AccountMeta::new_readonly(authority, true),
        ],
        data: WalletIx::encode_vec(&WalletIxInit::RejectEscalation { proposal_id }).unwrap(),
    }
}

fn init_wallet_fixture(mollusk: &Mollusk) -> (Pubkey, Account) {
    let (wallet, _) = wallet_pda(&OWNER, SALT);
    let sys_entry = mollusk_svm::program::keyed_account_for_system_program();
    // Pre-fund with 1 lamport to prove pre-funded PDAs cannot DoS creation!
    let res = mollusk.process_and_validate_instruction(
        &ix_init(
            wallet,
            OWNER,
            SALT,
            2,
            &[GUARDIAN_1, GUARDIAN_2, GUARDIAN_3],
        ),
        &[
            (wallet, system_account(1)),
            (OWNER, system_account(10_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry,
        ],
        &[Check::success()],
    );
    (wallet, res.resulting_accounts[0].1.clone())
}

#[test]
fn full_agent_wallet_lifecycle_and_rent_reclaim() {
    let mut mollusk = setup_mollusk();
    let sys_entry = mollusk_svm::program::keyed_account_for_system_program();
    let tok_entry = mollusk_svm_programs_token::token::keyed_account();

    let (wallet, mut wallet_acc) = init_wallet_fixture(&mollusk);
    let mut owner_acc = system_account(10_000_000);
    let mut payer_acc = system_account(100_000_000);
    let mut wallet_tok = spl_token_account(&MINT_USDC, &wallet, 100_000);
    let mut dest_tok = spl_token_account(&MINT_USDC, &ATTACKER, 0);

    // 1. Register AI-agent session (3-level nested Map -> Record -> Map + List + Str).
    let res = mollusk.process_and_validate_instruction(
        &ix_register_session(
            wallet,
            OWNER,
            AGENT_1,
            Some(10_000),
            true,
            "dca-treasury-bot",
            &[token_program_id()],
            &[(MINT_USDC, 500, 1_000, 3_600)],
        ),
        &[
            (wallet, wallet_acc),
            (OWNER, owner_acc.clone()),
            (PAYER, payer_acc),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    payer_acc = res.resulting_accounts[2].1.clone();

    // 2. Agent spends 400 twice inside the rolling 3,600s window (800 spent).
    for expected_bal in [400u64, 800u64] {
        let res = mollusk.process_and_validate_instruction(
            &ix_agent_spend(
                wallet,
                AGENT_1,
                WALLET_TOKEN,
                DEST_TOKEN,
                token_program_id(),
                MINT_USDC,
                400,
            ),
            &[
                (wallet, wallet_acc),
                (AGENT_1, system_account(1_000_000)),
                (WALLET_TOKEN, wallet_tok),
                (DEST_TOKEN, dest_tok),
                tok_entry.clone(),
            ],
            &[Check::success(), Check::inner_instruction_count(1)],
        );
        wallet_acc = res.resulting_accounts[0].1.clone();
        wallet_tok = res.resulting_accounts[2].1.clone();
        dest_tok = res.resulting_accounts[3].1.clone();
        assert_eq!(token_balance(&dest_tok), expected_bal);
    }

    // 3. Advance clock past window_secs (1_000 + 3_600 = 4_600) -> rolling window resets!
    mollusk.sysvars_mut().clock.unix_timestamp = 4_600;
    let res = mollusk.process_and_validate_instruction(
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            500,
        ),
        &[
            (wallet, wallet_acc),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok),
            (DEST_TOKEN, dest_tok),
            tok_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    wallet_tok = res.resulting_accounts[2].1.clone();
    dest_tok = res.resulting_accounts[3].1.clone();
    assert_eq!(token_balance(&dest_tok), 1_300);

    // 4. Agent submits escalation proposal exceeding its cap (25,000 tokens + calldata bytes).
    let calldata = [0xca, 0xfe, 0xba, 0xbe, 0x42];
    let res = mollusk.process_and_validate_instruction(
        &ix_propose_escalation(
            wallet,
            AGENT_1,
            MINT_USDC,
            DEST_TOKEN,
            25_000,
            8_000,
            "rebalance LP position",
            &calldata,
        ),
        &[
            (wallet, wallet_acc),
            (AGENT_1, system_account(1_000_000)),
            (PAYER, payer_acc),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    payer_acc = res.resulting_accounts[2].1.clone();

    // 5. Two guardians approve (2-of-3 threshold satisfied).
    for g in [GUARDIAN_1, GUARDIAN_2] {
        let res = mollusk.process_and_validate_instruction(
            &ix_approve_escalation(wallet, g, 1),
            &[
                (wallet, wallet_acc),
                (g, system_account(1_000_000)),
                (PAYER, payer_acc),
                sys_entry.clone(),
            ],
            &[Check::success()],
        );
        wallet_acc = res.resulting_accounts[0].1.clone();
        payer_acc = res.resulting_accounts[2].1.clone();
    }

    // 6. Execute escalation -> transfers 25,000 tokens and marks proposal Executed.
    let res = mollusk.process_and_validate_instruction(
        &ix_execute_escalation(
            wallet,
            GUARDIAN_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            1,
        ),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok),
            (DEST_TOKEN, dest_tok),
            tok_entry.clone(),
        ],
        &[Check::success(), Check::inner_instruction_count(1)],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    dest_tok = res.resulting_accounts[3].1.clone();
    assert_eq!(token_balance(&dest_tok), 26_300);

    AgentWallet::verify(&wallet_acc.data).unwrap();
    let view = AgentWallet::open(&wallet_acc.data).unwrap();
    let executed_prop = view.escalations().unwrap().get(&1).unwrap().unwrap();
    assert_eq!(
        executed_prop.status().unwrap(),
        ProposalStatus::Executed { executed_at: 4_600 }
    );

    // 7. Submit proposal #2, then rotate guardians -> proposal #2 becomes stale epoch!
    let res = mollusk.process_and_validate_instruction(
        &ix_propose_escalation(
            wallet,
            OWNER,
            MINT_USDC,
            DEST_TOKEN,
            5_000,
            9_000,
            "stale test",
            &[1, 2],
        ),
        &[
            (wallet, wallet_acc),
            (OWNER, owner_acc.clone()),
            (PAYER, payer_acc),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    payer_acc = res.resulting_accounts[2].1.clone();

    let res = mollusk.process_and_validate_instruction(
        &ix_update_guardians(wallet, OWNER, 2, &[GUARDIAN_2, GUARDIAN_3, GUARDIAN_4]),
        &[
            (wallet, wallet_acc),
            (OWNER, owner_acc.clone()),
            (PAYER, payer_acc),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();

    // 8. Prune executed (#1) + stale-epoch (#2) proposals -> shrinks account & refunds rent to OWNER.
    let len_before_prune = wallet_acc.data.len();
    let owner_lamports_before = owner_acc.lamports;
    let res = mollusk.process_and_validate_instruction(
        &ix_prune_proposals(wallet, GUARDIAN_2, OWNER),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_2, system_account(1_000_000)),
            (OWNER, owner_acc),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    owner_acc = res.resulting_accounts[2].1.clone();
    assert!(
        wallet_acc.data.len() < len_before_prune,
        "prune must shrink account"
    );
    assert!(
        owner_acc.lamports > owner_lamports_before,
        "prune must refund rent to owner"
    );

    // 9. Guardian immediately revokes AGENT_1 session -> shrinks account & refunds rent to OWNER.
    let len_before_revoke = wallet_acc.data.len();
    let owner_lamports_before = owner_acc.lamports;
    let res = mollusk.process_and_validate_instruction(
        &ix_revoke_session(wallet, GUARDIAN_3, OWNER, AGENT_1),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_3, system_account(1_000_000)),
            (OWNER, owner_acc),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    owner_acc = res.resulting_accounts[2].1.clone();
    assert!(
        wallet_acc.data.len() < len_before_revoke,
        "revoke must shrink account"
    );
    assert!(
        owner_acc.lamports > owner_lamports_before,
        "revoke must refund rent to owner"
    );

    // 10. Close empty wallet -> lamports return to OWNER and account is zeroed/closed.
    let owner_lamports_before_close = owner_acc.lamports;
    let wallet_lamports = wallet_acc.lamports;
    let close_res = mollusk.process_and_validate_instruction(
        &ix_close_wallet(wallet, OWNER, OWNER),
        &[(wallet, wallet_acc), (OWNER, owner_acc)],
        &[Check::success()],
    );
    let closed_wallet = &close_res.resulting_accounts[0].1;
    let closed_owner = &close_res.resulting_accounts[1].1;
    assert_eq!(closed_wallet.lamports, 0);
    assert!(closed_wallet.data.is_empty());
    assert_eq!(
        closed_owner.lamports,
        owner_lamports_before_close + wallet_lamports
    );
}

#[test]
fn adversarial_exploit_suite_rejects_atomically() {
    let mut mollusk = setup_mollusk();
    let sys_entry = mollusk_svm::program::keyed_account_for_system_program();
    let tok_entry = mollusk_svm_programs_token::token::keyed_account();

    // 1. Non-canonical PDA bump rejected on InitWallet.
    let (bad_pda, _) = find_non_canonical_pda(
        &[WALLET_SEED, OWNER.as_ref(), &SALT.to_le_bytes()],
        &PROGRAM,
    );
    assert_rejected_atomically(
        &mollusk,
        &ix_init(bad_pda, OWNER, SALT, 1, &[GUARDIAN_1]),
        &[
            (bad_pda, system_account(0)),
            (OWNER, system_account(10_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        ProgramError::InvalidSeeds,
        0,
    );

    // 2. Invalid guardian configs (threshold=0, threshold>len, duplicate guardian).
    let (wallet, _) = wallet_pda(&OWNER, SALT);
    for (thresh, gs, err) in [
        (
            0u8,
            vec![GUARDIAN_1],
            ProgramError::from(AgentError::InvalidGuardianConfig),
        ),
        (
            2u8,
            vec![GUARDIAN_1],
            ProgramError::from(AgentError::InvalidGuardianConfig),
        ),
        (
            1u8,
            vec![],
            ProgramError::from(AgentError::InvalidGuardianConfig),
        ),
        (
            1u8,
            vec![GUARDIAN_1, GUARDIAN_1],
            ProgramError::from(AgentError::DuplicateEntry),
        ),
    ] {
        assert_rejected_atomically(
            &mollusk,
            &ix_init(wallet, OWNER, SALT, thresh, &gs),
            &[
                (wallet, system_account(0)),
                (OWNER, system_account(10_000_000)),
                (PAYER, system_account(100_000_000)),
                sys_entry.clone(),
            ],
            err,
            0,
        );
    }

    // Initialize valid 2-of-3 wallet.
    let (wallet, mut wallet_acc) = init_wallet_fixture(&mollusk);

    // 3. Re-initializing already initialized wallet rejected.
    assert_rejected_atomically(
        &mollusk,
        &ix_init(wallet, OWNER, SALT, 2, &[GUARDIAN_1, GUARDIAN_2]),
        &[
            (wallet, wallet_acc.clone()),
            (OWNER, system_account(10_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        ProgramError::AccountAlreadyInitialized,
        0,
    );

    // 4. Unauthorized signer cannot RegisterSession; invalid SpendWindow rejected.
    assert_rejected_atomically(
        &mollusk,
        &ix_register_session(
            wallet,
            GUARDIAN_1,
            AGENT_1,
            Some(2_000),
            true,
            "rogue",
            &[token_program_id()],
            &[(MINT_USDC, 100, 500, 60)],
        ),
        &[
            (wallet, wallet_acc.clone()),
            (GUARDIAN_1, system_account(10_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        ProgramError::from(Error::new(ErrorKind::Unauthorized, Error::NO_OFFSET)),
        0,
    );
    assert_rejected_atomically(
        &mollusk,
        &ix_register_session(
            wallet,
            OWNER,
            AGENT_1,
            None,
            true,
            "bad-win",
            &[token_program_id()],
            &[(MINT_USDC, 500, 100, 60)], // window_cap < per_tx_cap!
        ),
        &[
            (wallet, wallet_acc.clone()),
            (OWNER, system_account(10_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        ProgramError::from(AgentError::InvalidSpendWindow),
        0,
    );

    // Register AGENT_1 (active, expires at 2_000, per_tx=500, window=700/3600s) and AGENT_2 (no SPL Token allowed).
    let res = mollusk.process_and_validate_instruction(
        &ix_register_session(
            wallet,
            OWNER,
            AGENT_1,
            Some(2_000),
            true,
            "agent-1",
            &[token_program_id()],
            &[(MINT_USDC, 500, 700, 3_600)],
        ),
        &[
            (wallet, wallet_acc),
            (OWNER, system_account(10_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();

    let res = mollusk.process_and_validate_instruction(
        &ix_register_session(
            wallet,
            OWNER,
            AGENT_2,
            None,
            true,
            "no-spl-prog",
            &[SYSTEM], // SPL Token NOT allowlisted!
            &[(MINT_USDC, 500, 700, 3_600)],
        ),
        &[
            (wallet, wallet_acc),
            (OWNER, system_account(10_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();

    let mut wallet_tok = spl_token_account(&MINT_USDC, &wallet, 50_000);
    let mut dest_tok = spl_token_account(&MINT_USDC, &ATTACKER, 0);

    // 5. AgentSpend exploits:
    // 5a. Unauthorized agent (not registered).
    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            ATTACKER,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            100,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (ATTACKER, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(AgentError::SessionNotFound),
        0,
    );

    // 5b. Disallowed program (AGENT_2 only allows SYSTEM, not SPL Token).
    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            AGENT_2,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            100,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (AGENT_2, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(AgentError::ProgramNotAllowed),
        0,
    );

    // 5c. Unconfigured mint.
    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_OTHER,
            100,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(AgentError::MintNotAllowed),
        0,
    );

    // 5d. Exceeds per_tx_cap (501 > 500).
    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            501,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(AgentError::ExceedsPerTxCap),
        0,
    );

    // 5e. Spend 500 OK, then 201 exceeds window_cap (500 + 201 = 701 > 700).
    let res = mollusk.process_and_validate_instruction(
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            500,
        ),
        &[
            (wallet, wallet_acc),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok),
            (DEST_TOKEN, dest_tok),
            tok_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    wallet_tok = res.resulting_accounts[2].1.clone();
    dest_tok = res.resulting_accounts[3].1.clone();

    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            201,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(AgentError::ExceedsWindowCap),
        0,
    );

    // 5f. Fake SPL Token program & frozen destination account & duplicate token accounts.
    let mut fake_prog = system_account(1_000_000);
    fake_prog.executable = true;
    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            FAKE_TOKEN_PROG,
            MINT_USDC,
            100,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, dest_tok.clone()),
            (FAKE_TOKEN_PROG, fake_prog),
        ],
        ProgramError::IncorrectProgramId,
        0,
    );
    let frozen_dest = spl_token_account_with_state(&MINT_USDC, &ATTACKER, 0, true);
    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            100,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, frozen_dest),
            tok_entry.clone(),
        ],
        ProgramError::InvalidAccountData,
        0,
    );
    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            WALLET_TOKEN,
            token_program_id(),
            MINT_USDC,
            100,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(Error::new(ErrorKind::DuplicateAccount, Error::NO_OFFSET)),
        0,
    );

    // 6. Pause guard: guardian can pause, paused blocks AgentSpend, guardian CANNOT unpause.
    let res = mollusk.process_and_validate_instruction(
        &ix_set_paused(wallet, GUARDIAN_1, true),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_1, system_account(1_000_000)),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            100,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(AgentError::WalletPaused),
        0,
    );
    assert_rejected_atomically(
        &mollusk,
        &ix_set_paused(wallet, GUARDIAN_1, false),
        &[
            (wallet, wallet_acc.clone()),
            (GUARDIAN_1, system_account(1_000_000)),
        ],
        ProgramError::from(Error::new(ErrorKind::Unauthorized, Error::NO_OFFSET)),
        0,
    );
    let res = mollusk.process_and_validate_instruction(
        &ix_set_paused(wallet, OWNER, false),
        &[(wallet, wallet_acc), (OWNER, system_account(1_000_000))],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();

    // 7. Expired session rejected (AGENT_1 expires at 2_000).
    mollusk.sysvars_mut().clock.unix_timestamp = 2_001;
    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            100,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(AgentError::SessionExpired),
        0,
    );

    // 8. Escalation exploits: double-vote, below-threshold, destination mismatch, stale epoch.
    let res = mollusk.process_and_validate_instruction(
        &ix_propose_escalation(
            wallet,
            GUARDIAN_1,
            MINT_USDC,
            DEST_TOKEN,
            5_000,
            5_000,
            "ops",
            &[9, 9],
        ),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_1, system_account(1_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();

    let res = mollusk.process_and_validate_instruction(
        &ix_approve_escalation(wallet, GUARDIAN_1, 1),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_1, system_account(1_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();

    // Double vote rejected!
    assert_rejected_atomically(
        &mollusk,
        &ix_approve_escalation(wallet, GUARDIAN_1, 1),
        &[
            (wallet, wallet_acc.clone()),
            (GUARDIAN_1, system_account(1_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        ProgramError::from(AgentError::AlreadyApproved),
        0,
    );

    // Execute below threshold (1 < 2) rejected!
    assert_rejected_atomically(
        &mollusk,
        &ix_execute_escalation(
            wallet,
            GUARDIAN_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            1,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (GUARDIAN_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(AgentError::InsufficientApprovals),
        0,
    );

    // Second approval -> destination mismatch rejected!
    let res = mollusk.process_and_validate_instruction(
        &ix_approve_escalation(wallet, GUARDIAN_2, 1),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_2, system_account(1_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    let other_dest_tok = spl_token_account(&MINT_USDC, &ATTACKER, 0);
    assert_rejected_atomically(
        &mollusk,
        &ix_execute_escalation(
            wallet,
            GUARDIAN_1,
            WALLET_TOKEN,
            OTHER_DEST_TOKEN,
            token_program_id(),
            1,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (GUARDIAN_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (OTHER_DEST_TOKEN, other_dest_tok),
            tok_entry.clone(),
        ],
        ProgramError::from(AgentError::DestinationMismatch),
        0,
    );

    // Guardian rotation invalidates proposal #1 even though it already had 2 approvals!
    let res = mollusk.process_and_validate_instruction(
        &ix_update_guardians(wallet, OWNER, 2, &[GUARDIAN_1, GUARDIAN_2, GUARDIAN_4]),
        &[
            (wallet, wallet_acc),
            (OWNER, system_account(10_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    assert_rejected_atomically(
        &mollusk,
        &ix_execute_escalation(
            wallet,
            GUARDIAN_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            1,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (GUARDIAN_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(AgentError::StaleProposalEpoch),
        0,
    );

    // 9. Rent redirect to attacker on RevokeSession & CloseWallet rejected; CloseWallet while non-empty rejected.
    assert_rejected_atomically(
        &mollusk,
        &ix_revoke_session(wallet, GUARDIAN_1, ATTACKER, AGENT_1),
        &[
            (wallet, wallet_acc.clone()),
            (GUARDIAN_1, system_account(1_000_000)),
            (ATTACKER, system_account(1_000_000)),
        ],
        ProgramError::from(Error::new(ErrorKind::Unauthorized, Error::NO_OFFSET)),
        0,
    );
    assert_rejected_atomically(
        &mollusk,
        &ix_close_wallet(wallet, OWNER, OWNER),
        &[
            (wallet, wallet_acc.clone()),
            (OWNER, system_account(10_000_000)),
        ],
        ProgramError::from(AgentError::WalletNotEmpty),
        0,
    );
    assert_rejected_atomically(
        &mollusk,
        &ix_close_wallet(wallet, OWNER, ATTACKER),
        &[
            (wallet, wallet_acc.clone()),
            (OWNER, system_account(10_000_000)),
            (ATTACKER, system_account(1_000_000)),
        ],
        ProgramError::from(Error::new(ErrorKind::Unauthorized, Error::NO_OFFSET)),
        0,
    );

    // 10. Trailing garbage bytes rejected.
    let mut bad_pause = ix_set_paused(wallet, OWNER, true);
    bad_pause.data.push(0xFF);
    assert_rejected_atomically(
        &mollusk,
        &bad_pause,
        &[
            (wallet, wallet_acc.clone()),
            (OWNER, system_account(10_000_000)),
        ],
        ProgramError::InvalidInstructionData,
        0,
    );

    // 11. Missing signer (`is_signer = false`) rejected atomically.
    let mut unsigned_pause = ix_set_paused(wallet, OWNER, true);
    unsigned_pause.accounts[1].is_signer = false;
    assert_rejected_atomically(
        &mollusk,
        &unsigned_pause,
        &[
            (wallet, wallet_acc.clone()),
            (OWNER, system_account(10_000_000)),
        ],
        ProgramError::MissingRequiredSignature,
        0,
    );

    // 12. Defense-in-depth on growing instructions even when spare bytes cover headroom:
    // fake system_program and duplicate wallet == payer are always rejected.
    let mut fake_sys = system_account(1_000_000);
    fake_sys.executable = true;
    let mut bad_sys_ix =
        ix_propose_escalation(wallet, OWNER, MINT_USDC, DEST_TOKEN, 100, 5_000, "x", &[]);
    bad_sys_ix.accounts[3] = AccountMeta::new_readonly(FAKE_TOKEN_PROG, false);
    assert_rejected_atomically(
        &mollusk,
        &bad_sys_ix,
        &[
            (wallet, wallet_acc.clone()),
            (OWNER, system_account(10_000_000)),
            (PAYER, system_account(100_000_000)),
            (FAKE_TOKEN_PROG, fake_sys),
        ],
        ProgramError::IncorrectProgramId,
        0,
    );
    let mut dup_payer_ix =
        ix_propose_escalation(wallet, OWNER, MINT_USDC, DEST_TOKEN, 100, 5_000, "x", &[]);
    dup_payer_ix.accounts[2] = AccountMeta::new(wallet, true);
    assert_rejected_atomically(
        &mollusk,
        &dup_payer_ix,
        &[
            (wallet, wallet_acc.clone()),
            (OWNER, system_account(10_000_000)),
            sys_entry.clone(),
        ],
        ProgramError::from(Error::new(ErrorKind::DuplicateAccount, Error::NO_OFFSET)),
        0,
    );

    // 13. Unauthorized & expired-agent ProposeEscalation rejected (AGENT_1 expired at 2_000, clock is 2_001).
    for rogue in [ATTACKER, AGENT_1] {
        assert_rejected_atomically(
            &mollusk,
            &ix_propose_escalation(wallet, rogue, MINT_USDC, DEST_TOKEN, 500, 5_000, "bad", &[]),
            &[
                (wallet, wallet_acc.clone()),
                (rogue, system_account(1_000_000)),
                (PAYER, system_account(100_000_000)),
                sys_entry.clone(),
            ],
            ProgramError::from(Error::new(ErrorKind::Unauthorized, Error::NO_OFFSET)),
            0,
        );
    }

    // 14. Wrong-owner and wrong-mint wallet_token rejected on AgentSpend (re-register fresh AGENT_1 first).
    let res = mollusk.process_and_validate_instruction(
        &ix_register_session(
            wallet,
            OWNER,
            AGENT_1,
            None,
            true,
            "fresh-agent",
            &[token_program_id()],
            &[(MINT_USDC, 500, 700, 3_600)],
        ),
        &[
            (wallet, wallet_acc),
            (OWNER, system_account(10_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();

    let wrong_owner_tok = spl_token_account(&MINT_USDC, &ATTACKER, 50_000);
    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            100,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wrong_owner_tok),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(Error::new(ErrorKind::Unauthorized, Error::NO_OFFSET)),
        0,
    );
    let wrong_mint_tok = spl_token_account(&MINT_OTHER, &wallet, 50_000);
    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            100,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wrong_mint_tok),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::InvalidAccountData,
        0,
    );

    // 15. Non-guardian ApproveEscalation, RejectEscalation, Executed replay, expired approve/execute,
    //     and PruneProposals rent-redirect attack.
    // Propose #2 (will execute & test replay), #3 (will reject & prune), #4 (will expire).
    let mut payer_acc = system_account(100_000_000);
    for (memo, exp) in [
        ("exec-replay", 5_000i64),
        ("reject-me", 5_000i64),
        ("expire-me", 2_500i64),
    ] {
        let res = mollusk.process_and_validate_instruction(
            &ix_propose_escalation(wallet, OWNER, MINT_USDC, DEST_TOKEN, 100, exp, memo, &[7]),
            &[
                (wallet, wallet_acc),
                (OWNER, system_account(10_000_000)),
                (PAYER, payer_acc),
                sys_entry.clone(),
            ],
            &[Check::success()],
        );
        wallet_acc = res.resulting_accounts[0].1.clone();
        payer_acc = res.resulting_accounts[2].1.clone();
    }

    // Non-guardian ApproveEscalation rejected!
    assert_rejected_atomically(
        &mollusk,
        &ix_approve_escalation(wallet, ATTACKER, 2),
        &[
            (wallet, wallet_acc.clone()),
            (ATTACKER, system_account(1_000_000)),
            (PAYER, payer_acc.clone()),
            sys_entry.clone(),
        ],
        ProgramError::from(Error::new(ErrorKind::Unauthorized, Error::NO_OFFSET)),
        0,
    );

    // Approve #2 (2-of-3: GUARDIAN_1 + GUARDIAN_2), execute #2, then replay #2 -> ProposalNotPending!
    for g in [GUARDIAN_1, GUARDIAN_2] {
        let res = mollusk.process_and_validate_instruction(
            &ix_approve_escalation(wallet, g, 2),
            &[
                (wallet, wallet_acc),
                (g, system_account(1_000_000)),
                (PAYER, payer_acc),
                sys_entry.clone(),
            ],
            &[Check::success()],
        );
        wallet_acc = res.resulting_accounts[0].1.clone();
        payer_acc = res.resulting_accounts[2].1.clone();
    }
    let res = mollusk.process_and_validate_instruction(
        &ix_execute_escalation(
            wallet,
            GUARDIAN_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            2,
        ),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok),
            (DEST_TOKEN, dest_tok),
            tok_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    wallet_tok = res.resulting_accounts[2].1.clone();
    dest_tok = res.resulting_accounts[3].1.clone();

    assert_rejected_atomically(
        &mollusk,
        &ix_execute_escalation(
            wallet,
            GUARDIAN_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            2,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (GUARDIAN_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(AgentError::ProposalNotPending),
        0,
    );

    // RejectEscalation: unauthorized rejected, guardian succeeds, re-reject/approve rejected.
    assert_rejected_atomically(
        &mollusk,
        &ix_reject_escalation(wallet, ATTACKER, 3),
        &[
            (wallet, wallet_acc.clone()),
            (ATTACKER, system_account(1_000_000)),
        ],
        ProgramError::from(Error::new(ErrorKind::Unauthorized, Error::NO_OFFSET)),
        0,
    );
    let res = mollusk.process_and_validate_instruction(
        &ix_reject_escalation(wallet, GUARDIAN_4, 3),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_4, system_account(1_000_000)),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    AgentWallet::verify(&wallet_acc.data).unwrap();
    let v_rej = AgentWallet::open(&wallet_acc.data).unwrap();
    assert_eq!(
        v_rej
            .escalations()
            .unwrap()
            .get(&3)
            .unwrap()
            .unwrap()
            .status()
            .unwrap(),
        ProposalStatus::Rejected { rejected_at: 2_001 }
    );
    assert_rejected_atomically(
        &mollusk,
        &ix_approve_escalation(wallet, GUARDIAN_1, 3),
        &[
            (wallet, wallet_acc.clone()),
            (GUARDIAN_1, system_account(1_000_000)),
            (PAYER, payer_acc.clone()),
            sys_entry.clone(),
        ],
        ProgramError::from(AgentError::ProposalNotPending),
        0,
    );

    // Expired proposal #4 (expires at 2_500): advance clock to 2_501 -> approve & execute both fail!
    // Give #4 one approval before expiry, then test post-expiry rejection.
    let res = mollusk.process_and_validate_instruction(
        &ix_approve_escalation(wallet, GUARDIAN_1, 4),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_1, system_account(1_000_000)),
            (PAYER, payer_acc),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    payer_acc = res.resulting_accounts[2].1.clone();
    mollusk.sysvars_mut().clock.unix_timestamp = 2_501;
    assert_rejected_atomically(
        &mollusk,
        &ix_approve_escalation(wallet, GUARDIAN_2, 4),
        &[
            (wallet, wallet_acc.clone()),
            (GUARDIAN_2, system_account(1_000_000)),
            (PAYER, payer_acc.clone()),
            sys_entry.clone(),
        ],
        ProgramError::from(AgentError::ProposalExpired),
        0,
    );
    assert_rejected_atomically(
        &mollusk,
        &ix_execute_escalation(
            wallet,
            GUARDIAN_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            4,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (GUARDIAN_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok.clone()),
            (DEST_TOKEN, dest_tok.clone()),
            tok_entry.clone(),
        ],
        ProgramError::from(AgentError::ProposalExpired),
        0,
    );

    // PruneProposals rent-redirect to ATTACKER rejected; valid prune drains #1 (stale), #2 (executed), #3 (rejected), #4 (expired).
    assert_rejected_atomically(
        &mollusk,
        &ix_prune_proposals(wallet, GUARDIAN_1, ATTACKER),
        &[
            (wallet, wallet_acc.clone()),
            (GUARDIAN_1, system_account(1_000_000)),
            (ATTACKER, system_account(1_000_000)),
        ],
        ProgramError::from(Error::new(ErrorKind::Unauthorized, Error::NO_OFFSET)),
        0,
    );
    let res = mollusk.process_and_validate_instruction(
        &ix_prune_proposals(wallet, GUARDIAN_1, OWNER),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_1, system_account(1_000_000)),
            (OWNER, system_account(10_000_000)),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    AgentWallet::verify(&wallet_acc.data).unwrap();
    assert_eq!(
        AgentWallet::open(&wallet_acc.data)
            .unwrap()
            .active_escalations(),
        0
    );
}

#[test]
fn unix_timestamp_zero_enforces_rolling_window_and_escalation_cap_enforced() {
    let mut mollusk = setup_mollusk();
    let sys_entry = mollusk_svm::program::keyed_account_for_system_program();
    let tok_entry = mollusk_svm_programs_token::token::keyed_account();

    // Test 1: Clock::unix_timestamp == 0 must enforce rolling window_cap (no window_start == 0 sentinel collision).
    mollusk.sysvars_mut().clock.unix_timestamp = 0;
    let (wallet, mut wallet_acc) = init_wallet_fixture(&mollusk);
    let mut payer_acc = system_account(500_000_000);
    let res = mollusk.process_and_validate_instruction(
        &ix_register_session(
            wallet,
            OWNER,
            AGENT_1,
            None,
            true,
            "epoch-zero-bot",
            &[token_program_id()],
            &[(MINT_USDC, 500, 700, 3_600)],
        ),
        &[
            (wallet, wallet_acc),
            (OWNER, system_account(10_000_000)),
            (PAYER, payer_acc),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    payer_acc = res.resulting_accounts[2].1.clone();

    let mut wallet_tok = spl_token_account(&MINT_USDC, &wallet, 50_000);
    let mut dest_tok = spl_token_account(&MINT_USDC, &ATTACKER, 0);
    let res = mollusk.process_and_validate_instruction(
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            500,
        ),
        &[
            (wallet, wallet_acc),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok),
            (DEST_TOKEN, dest_tok),
            tok_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = res.resulting_accounts[0].1.clone();
    wallet_tok = res.resulting_accounts[2].1.clone();
    dest_tok = res.resulting_accounts[3].1.clone();

    // Second spend of 201 at unix_timestamp == 0 MUST fail with ExceedsWindowCap (500 + 201 > 700)!
    assert_rejected_atomically(
        &mollusk,
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            201,
        ),
        &[
            (wallet, wallet_acc.clone()),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok),
            (DEST_TOKEN, dest_tok),
            tok_entry,
        ],
        ProgramError::from(AgentError::ExceedsWindowCap),
        0,
    );

    // Test 2: MAX_ESCALATIONS (64) cap enforced before Grow::Spare.
    for _ in 0..MAX_ESCALATIONS {
        let res = mollusk.process_and_validate_instruction(
            &ix_propose_escalation(wallet, OWNER, MINT_USDC, DEST_TOKEN, 100, 5_000, "q", &[]),
            &[
                (wallet, wallet_acc),
                (OWNER, system_account(10_000_000)),
                (PAYER, payer_acc),
                sys_entry.clone(),
            ],
            &[Check::success()],
        );
        wallet_acc = res.resulting_accounts[0].1.clone();
        payer_acc = res.resulting_accounts[2].1.clone();
    }
    assert_rejected_atomically(
        &mollusk,
        &ix_propose_escalation(
            wallet,
            OWNER,
            MINT_USDC,
            DEST_TOKEN,
            100,
            5_000,
            "overflow",
            &[],
        ),
        &[
            (wallet, wallet_acc),
            (OWNER, system_account(10_000_000)),
            (PAYER, payer_acc),
            sys_entry,
        ],
        ProgramError::from(AgentError::TooManyEscalations),
        0,
    );
}

#[test]
fn sbf_v3_agent_wallet_cu_benchmarks() {
    let mollusk = setup_mollusk();
    let sys_entry = mollusk_svm::program::keyed_account_for_system_program();
    let tok_entry = mollusk_svm_programs_token::token::keyed_account();

    let (wallet, _) = wallet_pda(&OWNER, SALT);
    let init_res = mollusk.process_and_validate_instruction(
        &ix_init(
            wallet,
            OWNER,
            SALT,
            2,
            &[GUARDIAN_1, GUARDIAN_2, GUARDIAN_3],
        ),
        &[
            (wallet, system_account(0)),
            (OWNER, system_account(10_000_000)),
            (PAYER, system_account(100_000_000)),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    let mut wallet_acc = init_res.resulting_accounts[0].1.clone();
    let mut owner_acc = init_res.resulting_accounts[1].1.clone();
    let mut payer_acc = init_res.resulting_accounts[2].1.clone();

    let reg_res = mollusk.process_and_validate_instruction(
        &ix_register_session(
            wallet,
            OWNER,
            AGENT_1,
            Some(10_000),
            true,
            "trading-agent",
            &[token_program_id()],
            &[(MINT_USDC, 1_000, 10_000, 3_600)],
        ),
        &[
            (wallet, wallet_acc),
            (OWNER, owner_acc.clone()),
            (PAYER, payer_acc),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = reg_res.resulting_accounts[0].1.clone();
    payer_acc = reg_res.resulting_accounts[2].1.clone();

    let mut wallet_tok = spl_token_account(&MINT_USDC, &wallet, 1_000_000);
    let mut dest_tok = spl_token_account(&MINT_USDC, &ATTACKER, 0);
    let spend_res = mollusk.process_and_validate_instruction(
        &ix_agent_spend(
            wallet,
            AGENT_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            MINT_USDC,
            500,
        ),
        &[
            (wallet, wallet_acc),
            (AGENT_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok),
            (DEST_TOKEN, dest_tok),
            tok_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = spend_res.resulting_accounts[0].1.clone();
    wallet_tok = spend_res.resulting_accounts[2].1.clone();
    dest_tok = spend_res.resulting_accounts[3].1.clone();

    let prop_res = mollusk.process_and_validate_instruction(
        &ix_propose_escalation(
            wallet,
            AGENT_1,
            MINT_USDC,
            DEST_TOKEN,
            50_000,
            5_000,
            "rebalance",
            &[1, 2, 3, 4],
        ),
        &[
            (wallet, wallet_acc),
            (AGENT_1, system_account(1_000_000)),
            (PAYER, payer_acc),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = prop_res.resulting_accounts[0].1.clone();
    payer_acc = prop_res.resulting_accounts[2].1.clone();

    let first_approve_res = mollusk.process_and_validate_instruction(
        &ix_approve_escalation(wallet, GUARDIAN_1, 1),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_1, system_account(1_000_000)),
            (PAYER, payer_acc),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = first_approve_res.resulting_accounts[0].1.clone();
    payer_acc = first_approve_res.resulting_accounts[2].1.clone();

    let second_approve_res = mollusk.process_and_validate_instruction(
        &ix_approve_escalation(wallet, GUARDIAN_2, 1),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_2, system_account(1_000_000)),
            (PAYER, payer_acc),
            sys_entry.clone(),
        ],
        &[Check::success()],
    );
    wallet_acc = second_approve_res.resulting_accounts[0].1.clone();
    payer_acc = second_approve_res.resulting_accounts[2].1.clone();

    let exec_res = mollusk.process_and_validate_instruction(
        &ix_execute_escalation(
            wallet,
            GUARDIAN_1,
            WALLET_TOKEN,
            DEST_TOKEN,
            token_program_id(),
            1,
        ),
        &[
            (wallet, wallet_acc),
            (GUARDIAN_1, system_account(1_000_000)),
            (WALLET_TOKEN, wallet_tok),
            (DEST_TOKEN, dest_tok),
            tok_entry,
        ],
        &[Check::success()],
    );
    wallet_acc = exec_res.resulting_accounts[0].1.clone();

    let rot_res = mollusk.process_and_validate_instruction(
        &ix_update_guardians(wallet, OWNER, 2, &[GUARDIAN_1, GUARDIAN_2, GUARDIAN_4]),
        &[
            (wallet, wallet_acc),
            (OWNER, owner_acc.clone()),
            (PAYER, payer_acc),
            sys_entry,
        ],
        &[Check::success()],
    );
    wallet_acc = rot_res.resulting_accounts[0].1.clone();

    let prune_res = mollusk.process_and_validate_instruction(
        &ix_prune_proposals(wallet, OWNER, OWNER),
        &[(wallet, wallet_acc), (OWNER, owner_acc)],
        &[Check::success()],
    );
    wallet_acc = prune_res.resulting_accounts[0].1.clone();
    owner_acc = prune_res.resulting_accounts[1].1.clone();

    let revoke_res = mollusk.process_and_validate_instruction(
        &ix_revoke_session(wallet, OWNER, OWNER, AGENT_1),
        &[(wallet, wallet_acc), (OWNER, owner_acc)],
        &[Check::success()],
    );
    wallet_acc = revoke_res.resulting_accounts[0].1.clone();
    owner_acc = revoke_res.resulting_accounts[1].1.clone();

    let close_res = mollusk.process_and_validate_instruction(
        &ix_close_wallet(wallet, OWNER, OWNER),
        &[(wallet, wallet_acc), (OWNER, owner_acc)],
        &[Check::success()],
    );

    println!(
        "SBF v3 CU benchmarks (05-agent-wallet):\n  \
         InitWallet (3 guardians):          {} CU\n  \
         RegisterSession (1 prog, 1 mint):  {} CU\n  \
         AgentSpend (incl. SPL Token CPI):  {} CU\n  \
         ProposeEscalation (4B calldata):   {} CU\n  \
         ApproveEscalation:                 {} CU\n  \
         ExecuteEscalation (incl. SPL CPI): {} CU\n  \
         UpdateGuardians (3 guardians):     {} CU\n  \
         PruneProposals (+ trim refund):    {} CU\n  \
         RevokeSession (+ trim refund):     {} CU\n  \
         CloseWallet:                       {} CU",
        init_res.compute_units_consumed,
        reg_res.compute_units_consumed,
        spend_res.compute_units_consumed,
        prop_res.compute_units_consumed,
        first_approve_res.compute_units_consumed,
        exec_res.compute_units_consumed,
        rot_res.compute_units_consumed,
        prune_res.compute_units_consumed,
        revoke_res.compute_units_consumed,
        close_res.compute_units_consumed,
    );
}

/// Verified on `blubber 0.8.1` + `pinocchio-token`: `test_support::Harness::audit` passes
/// cleanly on `AgentSpend`, confirming delegated, close-authority, frozen, and Token-2022 TLV
/// token accounts are all rejected.
#[test]
fn harness_audit_rejects_malicious_token_accounts() {
    use test_support::{Harness, SchemaSpec};

    let mut h = Harness::new(
        PROGRAM,
        "blubber_example_agent_wallet",
        &[SchemaSpec::of::<AgentWallet>()],
    );
    let (wallet, _) = wallet_pda(&OWNER, SALT);
    h.fund(OWNER, 10_000_000);
    h.fund(PAYER, 100_000_000);
    h.fund(AGENT_1, 10_000_000);
    h.put(
        WALLET_TOKEN,
        spl_token_account(&MINT_USDC, &wallet, 1_000_000),
    );
    h.put(DEST_TOKEN, spl_token_account(&MINT_USDC, &ATTACKER, 0));

    h.exec(&ix_init(wallet, OWNER, SALT, 1, &[GUARDIAN_1]));
    h.exec(&ix_register_session(
        wallet,
        OWNER,
        AGENT_1,
        None,
        true,
        "ops",
        &[token_program_id()],
        &[(MINT_USDC, 500_000, 1_000_000, 3_600)],
    ));

    h.audit(&ix_agent_spend(
        wallet,
        AGENT_1,
        WALLET_TOKEN,
        DEST_TOKEN,
        token_program_id(),
        MINT_USDC,
        100_000,
    ));
}
