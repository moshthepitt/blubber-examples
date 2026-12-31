//! Mollusk SBF integration and exploit tests for `01-todo-notes`.

#![forbid(unsafe_code)]

use blubber::pinocchio_sdk::error::ProgramError;
use blubber::{Error, ErrorKind};
use blubber_example_todo_notes::{Board, TaskStatus, TodoError, BOARD_SEED};
use mollusk_svm::result::Check;
use solana_account::Account;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;
use solana_sdk_ids::system_program::ID as SYSTEM;
use test_support::{
    assert_rejected_atomically, find_non_canonical_pda, mollusk_for, push_u16_str, system_account,
};

const PROGRAM: Pubkey = Pubkey::new_from_array([0x11; 32]);
const OWNER: Pubkey = Pubkey::new_from_array([0x12; 32]);
const PAYER: Pubkey = Pubkey::new_from_array([0x13; 32]);
const ATTACKER: Pubkey = Pubkey::new_from_array([0x14; 32]);
const FAKE_SYSTEM: Pubkey = Pubkey::new_from_array([0x15; 32]);

fn board_pda(owner: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[BOARD_SEED, owner.as_ref()], &PROGRAM)
}

fn ix_create(board: Pubkey, owner: Pubkey, payer: Pubkey, sys: Pubkey, title: &str) -> Instruction {
    let mut data = vec![0];
    push_u16_str(&mut data, title);
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(board, false),
            AccountMeta::new_readonly(owner, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(sys, false),
        ],
        data,
    }
}

fn ix_add_task(
    board: Pubkey,
    owner: Pubkey,
    payer: Pubkey,
    due_at: Option<i64>,
    body: &str,
    tag: Option<&str>,
) -> Instruction {
    let mut data = vec![1];
    match due_at {
        Some(ts) => {
            data.push(1);
            data.extend_from_slice(&ts.to_le_bytes());
        }
        None => data.push(0),
    }
    push_u16_str(&mut data, body);
    match tag {
        Some(t) => {
            data.push(1);
            push_u16_str(&mut data, t);
        }
        None => data.push(0),
    }
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(board, false),
            AccountMeta::new_readonly(owner, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

fn ix_update_task(
    board: Pubkey,
    owner: Pubkey,
    payer: Pubkey,
    index: u32,
    status: TaskStatus,
    body: Option<&str>,
    tag_action: Option<Option<&str>>,
) -> Instruction {
    let mut data = vec![2];
    data.extend_from_slice(&index.to_le_bytes());
    match status {
        TaskStatus::Open => data.push(0),
        TaskStatus::Blocked {
            reason_code,
            blocked_by,
        } => {
            data.push(1);
            data.extend_from_slice(&reason_code.to_le_bytes());
            data.extend_from_slice(&blocked_by.to_bytes());
        }
        TaskStatus::Done { completed_at } => {
            data.push(2);
            data.extend_from_slice(&completed_at.to_le_bytes());
        }
    }
    match body {
        Some(b) => {
            data.push(1);
            push_u16_str(&mut data, b);
        }
        None => data.push(0),
    }
    match tag_action {
        None => data.push(0),
        Some(None) => data.push(1),
        Some(Some(t)) => {
            data.push(2);
            push_u16_str(&mut data, t);
        }
    }
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(board, false),
            AccountMeta::new_readonly(owner, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

fn ix_prune(board: Pubkey, owner: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(board, false),
            AccountMeta::new(owner, true),
        ],
        data: vec![3],
    }
}

fn ix_set_archived(board: Pubkey, owner: Pubkey, archived: bool) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(board, false),
            AccountMeta::new_readonly(owner, true),
        ],
        data: vec![4, u8::from(archived)],
    }
}

fn ix_close(board: Pubkey, owner: Pubkey, dest: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(board, false),
            AccountMeta::new_readonly(owner, true),
            AccountMeta::new(dest, false),
        ],
        data: vec![5],
    }
}

#[test]
fn full_lifecycle_grow_edit_prune_refund_and_close() {
    let mollusk = mollusk_for(&PROGRAM, "blubber_example_todo_notes");
    let (board_key, bump) = board_pda(&OWNER);
    let mut accounts = vec![
        (board_key, Account::default()),
        (OWNER, system_account(1_000_000)),
        (PAYER, system_account(10_000_000)),
        mollusk_svm::program::keyed_account_for_system_program(),
    ];

    // 1. Create board.
    let res = mollusk.process_and_validate_instruction(
        &ix_create(board_key, OWNER, PAYER, SYSTEM, "Q1 Roadmap"),
        &accounts,
        &[
            Check::success(),
            Check::account(&board_key).owner(&PROGRAM).build(),
        ],
    );
    accounts = res.resulting_accounts;

    // 2. Add two tasks (one with due_at + tag, one without).
    let res = mollusk.process_and_validate_instruction(
        &ix_add_task(
            board_key,
            OWNER,
            PAYER,
            Some(1_800_000_000),
            "Audit Pinocchio guards",
            Some("security"),
        ),
        &accounts,
        &[Check::success()],
    );
    accounts = res.resulting_accounts;

    let res = mollusk.process_and_validate_instruction(
        &ix_add_task(board_key, OWNER, PAYER, None, "Write README", None),
        &accounts,
        &[Check::success()],
    );
    accounts = res.resulting_accounts;

    // 3. Mark task 0 Done and grow task 1's body + set tag in place.
    let res = mollusk.process_and_validate_instruction(
        &ix_update_task(
            board_key,
            OWNER,
            PAYER,
            0,
            TaskStatus::Done {
                completed_at: 1_800_000_010,
            },
            None,
            Some(None),
        ),
        &accounts,
        &[Check::success()],
    );
    accounts = res.resulting_accounts;

    let res = mollusk.process_and_validate_instruction(
        &ix_update_task(
            board_key,
            OWNER,
            PAYER,
            1,
            TaskStatus::Blocked {
                reason_code: 404,
                blocked_by: blubber::Address::new_from_array(PAYER.to_bytes()),
            },
            Some("Write crisp unslopped README with CU tables and exploit matrix"),
            Some(Some("docs")),
        ),
        &accounts,
        &[Check::success()],
    );
    accounts = res.resulting_accounts;

    // 4. Prune completed tasks and verify rent refund returned to OWNER.
    let owner_before = accounts[1].1.lamports;
    let board_len_before = accounts[0].1.data.len();
    let res = mollusk.process_and_validate_instruction(
        &ix_prune(board_key, OWNER),
        &accounts[..2],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    let board_after = res.get_account(&board_key).unwrap();
    let owner_after = res.get_account(&OWNER).unwrap();
    assert!(board_after.data.len() < board_len_before);
    assert!(owner_after.lamports > owner_before, "expected rent refund");

    Board::verify(&board_after.data).unwrap();
    let view = Board::open(&board_after.data).unwrap();
    assert_eq!(view.bump(), bump);
    assert_eq!(view.next_id(), 2);
    assert_eq!(view.tasks().unwrap().len().unwrap(), 1);
    let remaining = view.tasks().unwrap().get(0).unwrap().unwrap();
    assert_eq!(remaining.id(), 1);
    assert_eq!(remaining.tag().unwrap(), Some("docs"));

    accounts[0].1 = board_after.clone();
    accounts[1].1 = owner_after.clone();

    // 5. Archive board (fixed-prefix-only, 0 CPIs), then close and verify full drain.
    let res = mollusk.process_and_validate_instruction(
        &ix_set_archived(board_key, OWNER, true),
        &accounts[..2],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    accounts[0].1 = res.get_account(&board_key).unwrap().clone();

    let board_lamports = accounts[0].1.lamports;
    let owner_lamports = accounts[1].1.lamports;
    let close_accounts = vec![accounts[0].clone(), accounts[1].clone()];
    let res = mollusk.process_and_validate_instruction(
        &ix_close(board_key, OWNER, OWNER),
        &close_accounts,
        &[
            Check::success(),
            Check::account(&board_key)
                .owner(&SYSTEM)
                .lamports(0)
                .space(0)
                .build(),
            Check::account(&OWNER)
                .lamports(owner_lamports + board_lamports)
                .build(),
        ],
    );
    assert!(res.get_account(&board_key).unwrap().data.is_empty());
}

mod exploits {
    use super::*;

    fn setup_initialized_board() -> (mollusk_svm::Mollusk, Pubkey, Vec<(Pubkey, Account)>) {
        let mollusk = mollusk_for(&PROGRAM, "blubber_example_todo_notes");
        let (board_key, _) = board_pda(&OWNER);
        let accounts = vec![
            (board_key, Account::default()),
            (OWNER, system_account(1_000_000)),
            (PAYER, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        let res = mollusk.process_and_validate_instruction(
            &ix_create(board_key, OWNER, PAYER, SYSTEM, "Secure"),
            &accounts,
            &[Check::success()],
        );
        (mollusk, board_key, res.resulting_accounts)
    }

    #[test]
    fn defeats_prefunded_dust_pda_griefing() {
        let mollusk = mollusk_for(&PROGRAM, "blubber_example_todo_notes");
        let (board_key, _) = board_pda(&OWNER);
        // Attacker transfers 1 lamport to the PDA before creation.
        let accounts = vec![
            (board_key, system_account(1)),
            (OWNER, system_account(1_000_000)),
            (PAYER, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        mollusk.process_and_validate_instruction(
            &ix_create(board_key, OWNER, PAYER, SYSTEM, "Unbrickable"),
            &accounts,
            &[
                Check::success(),
                Check::account(&board_key).owner(&PROGRAM).build(),
            ],
        );
    }

    #[test]
    fn rejects_missing_signer_wrong_authority_cross_user_and_non_canonical_pda() {
        let (mollusk, board_key, mut accounts) = setup_initialized_board();

        // 1. Missing signer on AddTask.
        let mut ix = ix_add_task(board_key, OWNER, PAYER, None, "spoof", None);
        ix.accounts[1].is_signer = false;
        assert_rejected_atomically(
            &mollusk,
            &ix,
            &accounts,
            ProgramError::MissingRequiredSignature,
            0,
        );

        // 2. Wrong authority signer (cross-user access attempt on OWNER's board).
        accounts.push((ATTACKER, system_account(1_000_000)));
        let ix = ix_add_task(board_key, ATTACKER, PAYER, None, "hijack", None);
        assert_rejected_atomically(
            &mollusk,
            &ix,
            &accounts,
            Error::from(ErrorKind::Unauthorized).into(),
            0,
        );

        // 3. Cross-user PDA substitution on CreateBoard (ATTACKER tries to create OWNER's PDA).
        let (other_board, _) = board_pda(&OWNER);
        let cross_pda_accts = vec![
            (other_board, Account::default()),
            (ATTACKER, system_account(1_000_000)),
            (PAYER, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_create(other_board, ATTACKER, PAYER, SYSTEM, "cross-pda"),
            &cross_pda_accts,
            ProgramError::InvalidSeeds,
            0,
        );

        // 4. Non-canonical PDA bump on CreateBoard.
        let (bad_pda, _) = find_non_canonical_pda(&[BOARD_SEED, ATTACKER.as_ref()], &PROGRAM);
        let bad_accounts = vec![
            (bad_pda, Account::default()),
            (ATTACKER, system_account(1_000_000)),
            (PAYER, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_create(bad_pda, ATTACKER, PAYER, SYSTEM, "non-canonical"),
            &bad_accounts,
            ProgramError::InvalidSeeds,
            0,
        );

        // 5. PruneCompleted rejected when board is archived.
        let archived = mollusk.process_and_validate_instruction(
            &ix_set_archived(board_key, OWNER, true),
            &accounts[..2],
            &[Check::success()],
        );
        let archived_accts = vec![
            (board_key, archived.get_account(&board_key).unwrap().clone()),
            (OWNER, system_account(1_000_000)),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_prune(board_key, OWNER),
            &archived_accts,
            ProgramError::from(TodoError::BoardArchived),
            0,
        );
    }

    #[test]
    fn rejects_wrong_owner_discriminator_reinit_and_zero_lamport_revival() {
        let (mollusk, board_key, accounts) = setup_initialized_board();

        // Re-creating an existing board.
        assert_rejected_atomically(
            &mollusk,
            &ix_create(board_key, OWNER, PAYER, SYSTEM, "reinit"),
            &accounts,
            Error::from(ErrorKind::AlreadyInitialized).into(),
            0,
        );

        // Wrong owner (valid bytes cloned into System-owned account).
        let mut wrong_owner = accounts.clone();
        wrong_owner[0].1.owner = SYSTEM;
        assert_rejected_atomically(
            &mollusk,
            &ix_set_archived(board_key, OWNER, true),
            &wrong_owner[..2],
            Error::from(ErrorKind::WrongOwner).into(),
            0,
        );

        // Corrupted discriminator (wrong account type).
        let mut bad_disc = accounts.clone();
        bad_disc[0].1.data[0] ^= 0xff;
        assert_rejected_atomically(
            &mollusk,
            &ix_set_archived(board_key, OWNER, true),
            &bad_disc[..2],
            Error::from(ErrorKind::Discriminator).into(),
            0,
        );

        // Zero-lamport closed account revival attempt.
        let mut closed = accounts.clone();
        closed[0].1.lamports = 0;
        assert_rejected_atomically(
            &mollusk,
            &ix_set_archived(board_key, OWNER, true),
            &closed[..2],
            Error::from(ErrorKind::Closed).into(),
            0,
        );
    }

    #[test]
    fn rejects_unauthorized_close_destination_aliasing_fake_system_and_garbage_data() {
        let (mollusk, board_key, accounts) = setup_initialized_board();

        // Unauthorized close destination (owner signed, attacker tries to steal rent).
        let close_accounts = vec![
            accounts[0].clone(),
            accounts[1].clone(),
            (ATTACKER, system_account(1_000_000)),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_close(board_key, OWNER, ATTACKER),
            &close_accounts,
            Error::from(ErrorKind::Unauthorized).into(),
            0,
        );

        // Duplicate mutable account aliasing (board == owner): runtime privilege
        // union marks the deduplicated account as signer, so `require_distinct`
        // catches the aliasing explicitly.
        assert_rejected_atomically(
            &mollusk,
            &ix_set_archived(board_key, board_key, true),
            &accounts[..1],
            Error::from(ErrorKind::DuplicateAccount).into(),
            0,
        );

        // Fake System Program CPI target on CreateBoard.
        let (other_board, _) = board_pda(&ATTACKER);
        let fake_sys_accounts = vec![
            (other_board, Account::default()),
            (ATTACKER, system_account(1_000_000)),
            (PAYER, system_account(10_000_000)),
            (FAKE_SYSTEM, system_account(1)),
        ];
        assert_rejected_atomically(
            &mollusk,
            &ix_create(other_board, ATTACKER, PAYER, FAKE_SYSTEM, "spoof-sys"),
            &fake_sys_accounts,
            Error::from(ErrorKind::InvalidPayer).into(),
            0,
        );

        // Trailing garbage byte rejected.
        let mut trailing = ix_set_archived(board_key, OWNER, true);
        trailing.data.push(0x99);
        assert_rejected_atomically(
            &mollusk,
            &trailing,
            &accounts[..2],
            ProgramError::InvalidInstructionData,
            0,
        );

        // Rent shortfall (underfunded payer).
        let mut broke_payer = accounts.clone();
        broke_payer[2].1.lamports = 1;
        assert_rejected_atomically(
            &mollusk,
            &ix_add_task(board_key, OWNER, PAYER, None, "needs rent top-up", None),
            &broke_payer,
            Error::from(ErrorKind::RentShortfall).into(),
            0,
        );

        // Archived board rejects new tasks cleanly with domain error.
        let archived = mollusk.process_and_validate_instruction(
            &ix_set_archived(board_key, OWNER, true),
            &accounts[..2],
            &[Check::success()],
        );
        let mut archived_accts = accounts.clone();
        archived_accts[0].1 = archived.get_account(&board_key).unwrap().clone();
        assert_rejected_atomically(
            &mollusk,
            &ix_add_task(board_key, OWNER, PAYER, None, "blocked", None),
            &archived_accts,
            ProgramError::from(TodoError::BoardArchived),
            0,
        );
    }
}

/// Full 22-vector `Harness::audit` verification on `blubber 0.8.0`:
/// `create_board` and `add_task` pass cleanly (surplus-SOL rent siphon
/// and spare-hit fake `system_program` bypass are eliminated).
#[test]
fn harness_audit_create_and_add_task_passes() {
    use test_support::{Harness, Hint, SchemaSpec};

    let mut h = Harness::new(
        PROGRAM,
        "blubber_example_todo_notes",
        &[SchemaSpec::of::<Board>()],
    );
    let (board_key, _) = board_pda(&OWNER);
    h.fund(OWNER, 10_000_000);
    h.fund(PAYER, 100_000_000);

    // 1. `create_board` passes the full 22-vector audit clean.
    h.audit_with(
        &ix_create(board_key, OWNER, PAYER, SYSTEM, "Q1"),
        &[
            Hint::Pda(0, &[BOARD_SEED, OWNER.as_ref()]),
            Hint::AnySigner(2),
            Hint::AllowAlias(1, 2),
        ],
    );

    // 2. `add_task` passes the full 22-vector audit clean (no surplus siphon, no spare-hit bypass).
    h.audit_with(
        &ix_add_task(board_key, OWNER, PAYER, None, "audit", Some("p0")),
        &[Hint::AnySigner(2), Hint::AllowAlias(1, 2)],
    );
}
