//! Mollusk SBF integration, adversarial exploit matrix, and SBF v3 CU benchmark
//! tests for `10-sparse-clmm`.

#![forbid(unsafe_code)]
#![allow(clippy::too_many_arguments)]

use blubber::pinocchio_sdk::error::ProgramError;
use blubber::{Error, ErrorKind, Schema};
use blubber_example_sparse_clmm::{
    AddBinEntry, BinId, ClmmError, ClmmIx, ClmmIxInit, Pool, Position, RemoveBinEntry, POOL_SEED,
    POSITION_SEED, VAULT_X_SEED, VAULT_Y_SEED,
};
use mollusk_svm::program::keyed_account_for_system_program;
use mollusk_svm::result::Check;
use mollusk_svm::Mollusk;
use mollusk_svm_programs_token::token as mollusk_token;
use solana_account::Account;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;
use solana_sdk_ids::system_program::ID as SYSTEM;
use test_support::bench::CuTable;
use test_support::spl::{
    derive_ata_address, mollusk_with_spl, spl_mint_account, spl_token_account, token_balance,
    token_program_id,
};
use test_support::{assert_rejected_atomically, assert_rejected_custom, system_account};

const PROGRAM: Pubkey = Pubkey::new_from_array([0xA1; 32]);
const AUTHORITY: Pubkey = Pubkey::new_from_array([0xA2; 32]);
const LP: Pubkey = Pubkey::new_from_array([0xA3; 32]);
const VICTIM: Pubkey = Pubkey::new_from_array([0xA4; 32]);
const TRADER: Pubkey = Pubkey::new_from_array([0xA5; 32]);
const ATTACKER: Pubkey = Pubkey::new_from_array([0xA6; 32]);
const MINT_X: Pubkey = Pubkey::new_from_array([0xA7; 32]);
const MINT_Y: Pubkey = Pubkey::new_from_array([0xA8; 32]);

fn pool_pda(authority: &Pubkey, mint_x: &Pubkey, mint_y: &Pubkey, step_bps: u16) -> (Pubkey, u8) {
    Pubkey::find_program_address(
        &[
            POOL_SEED,
            authority.as_ref(),
            mint_x.as_ref(),
            mint_y.as_ref(),
            &step_bps.to_le_bytes(),
        ],
        &PROGRAM,
    )
}

fn vault_x_pda(pool: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[VAULT_X_SEED, pool.as_ref()], &PROGRAM)
}

fn vault_y_pda(pool: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[VAULT_Y_SEED, pool.as_ref()], &PROGRAM)
}

fn position_pda(pool: &Pubkey, owner: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[POSITION_SEED, pool.as_ref(), owner.as_ref()], &PROGRAM)
}

fn open_pool_verified(data: &[u8]) -> blubber_example_sparse_clmm::PoolRef<'_> {
    Pool::verify(data).unwrap();
    Pool::open(data).unwrap()
}

fn open_pos_verified(data: &[u8]) -> blubber_example_sparse_clmm::PositionRef<'_> {
    Position::verify(data).unwrap();
    Position::open(data).unwrap()
}

fn setup_mollusk() -> Mollusk {
    mollusk_with_spl(&PROGRAM, "blubber_example_sparse_clmm", 1_700_000_000, 100)
}

fn ix_init_pool(
    pool: Pubkey,
    authority: Pubkey,
    mint_x: Pubkey,
    mint_y: Pubkey,
    vault_x: Pubkey,
    vault_y: Pubkey,
    bin_step_bps: u16,
    base_fee_bps: u16,
    protocol_share_bps: u16,
    active_id: i32,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(pool, false),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(mint_x, false),
            AccountMeta::new_readonly(mint_y, false),
            AccountMeta::new(vault_x, false),
            AccountMeta::new(vault_y, false),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: ClmmIx::encode_vec(&ClmmIxInit::InitializePool {
            bin_step_bps,
            base_fee_bps,
            protocol_share_bps,
            active_id: BinId(active_id),
        })
        .unwrap(),
    }
}

fn ix_open_position(pool: Pubkey, position: Pubkey, owner: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new_readonly(pool, false),
            AccountMeta::new(position, false),
            AccountMeta::new(owner, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: ClmmIx::encode_vec(&ClmmIxInit::OpenPosition).unwrap(),
    }
}

fn ix_add_liquidity(
    pool: Pubkey,
    position: Pubkey,
    owner: Pubkey,
    user_x: Pubkey,
    user_y: Pubkey,
    vault_x: Pubkey,
    vault_y: Pubkey,
    entries: &[(i32, u64, u64)],
) -> Instruction {
    let entries: Vec<AddBinEntry> = entries
        .iter()
        .map(|&(bin_id, amount_x, amount_y)| AddBinEntry {
            bin_id: BinId(bin_id),
            amount_x,
            amount_y,
        })
        .collect();
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(pool, false),
            AccountMeta::new(position, false),
            AccountMeta::new(owner, true),
            AccountMeta::new(user_x, false),
            AccountMeta::new(user_y, false),
            AccountMeta::new(vault_x, false),
            AccountMeta::new(vault_y, false),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: ClmmIx::encode_vec(&ClmmIxInit::AddLiquidity { entries: &entries }).unwrap(),
    }
}

fn ix_remove_liquidity(
    pool: Pubkey,
    position: Pubkey,
    owner: Pubkey,
    user_x: Pubkey,
    user_y: Pubkey,
    vault_x: Pubkey,
    vault_y: Pubkey,
    min_out_x: u64,
    min_out_y: u64,
    entries: &[(i32, u128)],
) -> Instruction {
    let entries: Vec<RemoveBinEntry> = entries
        .iter()
        .map(|&(bin_id, burn_shares)| RemoveBinEntry {
            bin_id: BinId(bin_id),
            burn_shares,
        })
        .collect();
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(pool, false),
            AccountMeta::new(position, false),
            AccountMeta::new(owner, true),
            AccountMeta::new(user_x, false),
            AccountMeta::new(user_y, false),
            AccountMeta::new(vault_x, false),
            AccountMeta::new(vault_y, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: ClmmIx::encode_vec(&ClmmIxInit::RemoveLiquidity {
            min_out_x,
            min_out_y,
            entries: &entries,
        })
        .unwrap(),
    }
}

fn ix_close_position(position: Pubkey, owner: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(position, false),
            AccountMeta::new(owner, true),
        ],
        data: ClmmIx::encode_vec(&ClmmIxInit::ClosePosition).unwrap(),
    }
}

fn ix_swap(
    pool: Pubkey,
    trader: Pubkey,
    user_x: Pubkey,
    user_y: Pubkey,
    vault_x: Pubkey,
    vault_y: Pubkey,
    x_for_y: bool,
    amount_in: u64,
    min_amount_out: u64,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(pool, false),
            AccountMeta::new_readonly(trader, true),
            AccountMeta::new(user_x, false),
            AccountMeta::new(user_y, false),
            AccountMeta::new(vault_x, false),
            AccountMeta::new(vault_y, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: ClmmIx::encode_vec(&ClmmIxInit::Swap {
            x_for_y,
            amount_in,
            min_amount_out,
        })
        .unwrap(),
    }
}

fn ix_set_paused(pool: Pubkey, authority: Pubkey, paused: bool) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(pool, false),
            AccountMeta::new_readonly(authority, true),
        ],
        data: ClmmIx::encode_vec(&ClmmIxInit::SetPaused { paused }).unwrap(),
    }
}

fn ix_collect_fees(
    pool: Pubkey,
    authority: Pubkey,
    recipient_x: Pubkey,
    recipient_y: Pubkey,
    vault_x: Pubkey,
    vault_y: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(pool, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(recipient_x, false),
            AccountMeta::new(recipient_y, false),
            AccountMeta::new(vault_x, false),
            AccountMeta::new(vault_y, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: ClmmIx::encode_vec(&ClmmIxInit::CollectProtocolFees).unwrap(),
    }
}

fn ix_close_pool(pool: Pubkey, authority: Pubkey, vault_x: Pubkey, vault_y: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(pool, false),
            AccountMeta::new(authority, true),
            AccountMeta::new(vault_x, false),
            AccountMeta::new(vault_y, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: ClmmIx::encode_vec(&ClmmIxInit::ClosePool).unwrap(),
    }
}

fn get_acc(accounts: &[(Pubkey, Account)], key: &Pubkey) -> Account {
    accounts
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, a)| a.clone())
        .expect("account present")
}

struct PoolFixture {
    mollusk: Mollusk,
    pool_key: Pubkey,
    vault_x_key: Pubkey,
    vault_y_key: Pubkey,
    pool_acc: Account,
    vault_x_acc: Account,
    vault_y_acc: Account,
    auth_acc: Account,
}

fn init_pool_fixture(step_bps: u16, fee_bps: u16, proto_bps: u16, active_id: i32) -> PoolFixture {
    let mollusk = setup_mollusk();
    let (pool_key, _) = pool_pda(&AUTHORITY, &MINT_X, &MINT_Y, step_bps);
    let (vault_x_key, _) = vault_x_pda(&pool_key);
    let (vault_y_key, _) = vault_y_pda(&pool_key);

    // Pre-fund vault_x with 1 lamport to exercise CreateAccountAllowPrefund griefing defense!
    let ix = ix_init_pool(
        pool_key,
        AUTHORITY,
        MINT_X,
        MINT_Y,
        vault_x_key,
        vault_y_key,
        step_bps,
        fee_bps,
        proto_bps,
        active_id,
    );
    let res = mollusk.process_and_validate_instruction(
        &ix,
        &[
            (pool_key, system_account(0)),
            (AUTHORITY, system_account(10_000_000_000)),
            (MINT_X, spl_mint_account(&AUTHORITY, 1_000_000_000_000, 6)),
            (MINT_Y, spl_mint_account(&AUTHORITY, 1_000_000_000_000, 6)),
            (vault_x_key, system_account(1)),
            (vault_y_key, system_account(0)),
            keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    let pool_acc = get_acc(&res.resulting_accounts, &pool_key);
    assert_eq!(pool_acc.data.len(), 226);
    PoolFixture {
        mollusk,
        pool_key,
        vault_x_key,
        vault_y_key,
        pool_acc,
        vault_x_acc: get_acc(&res.resulting_accounts, &vault_x_key),
        vault_y_acc: get_acc(&res.resulting_accounts, &vault_y_key),
        auth_acc: get_acc(&res.resulting_accounts, &AUTHORITY),
    }
}

#[test]
fn full_lifecycle_sparse_teleport_pause_refunds_and_close() {
    let mut fx = init_pool_fixture(10, 30, 2_000, 0);
    let (pos_key, _) = position_pda(&fx.pool_key, &LP);
    let lp_x_key = derive_ata_address(&LP, &MINT_X);
    let lp_y_key = derive_ata_address(&LP, &MINT_Y);
    let trader_x_key = derive_ata_address(&TRADER, &MINT_X);
    let trader_y_key = derive_ata_address(&TRADER, &MINT_Y);
    let fee_x_key = derive_ata_address(&AUTHORITY, &MINT_X);
    let fee_y_key = derive_ata_address(&AUTHORITY, &MINT_Y);

    // 1. OpenPosition
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_open_position(fx.pool_key, pos_key, LP),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (pos_key, system_account(0)),
            (LP, system_account(10_000_000_000)),
            keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let mut pos_acc = get_acc(&r.resulting_accounts, &pos_key);
    let mut lp_acc = get_acc(&r.resulting_accounts, &LP);
    assert_eq!(pos_acc.data.len(), 85);

    // 2. AddLiquidity across 3 sparse bins (-3000, 0, +4000)
    let mut lp_x = spl_token_account(&MINT_X, &LP, 5_000_000);
    let mut lp_y = spl_token_account(&MINT_Y, &LP, 5_000_000);
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_add_liquidity(
            fx.pool_key,
            pos_key,
            LP,
            lp_x_key,
            lp_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
            &[
                (-3000, 0, 1_000_000),
                (0, 500_000, 500_000),
                (4000, 1_000_000, 0),
            ],
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (pos_key, pos_acc.clone()),
            (LP, lp_acc.clone()),
            (lp_x_key, lp_x.clone()),
            (lp_y_key, lp_y.clone()),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
    pos_acc = get_acc(&r.resulting_accounts, &pos_key);
    lp_acc = get_acc(&r.resulting_accounts, &LP);
    lp_x = get_acc(&r.resulting_accounts, &lp_x_key);
    lp_y = get_acc(&r.resulting_accounts, &lp_y_key);
    fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
    fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);
    assert_eq!(fx.pool_acc.data.len(), 226 + 3 * 36);
    assert_eq!(pos_acc.data.len(), 85 + 3 * 20);
    assert_eq!(token_balance(&fx.vault_x_acc), 1_500_000);
    assert_eq!(token_balance(&fx.vault_y_acc), 1_500_000);

    // 3. Multi-bin sparse-teleport Swap (X -> Y across bin 0 -> bin -3000) in 7 accounts total!
    let trader_x = spl_token_account(&MINT_X, &TRADER, 2_000_000);
    let trader_y = spl_token_account(&MINT_Y, &TRADER, 0);
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_swap(
            fx.pool_key,
            TRADER,
            trader_x_key,
            trader_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
            true,
            1_000_000,
            520_000,
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (TRADER, system_account(1_000_000_000)),
            (trader_x_key, trader_x),
            (trader_y_key, trader_y),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
    fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
    fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);
    let trader_y_out = token_balance(&get_acc(&r.resulting_accounts, &trader_y_key));
    assert!(trader_y_out > 520_000);

    let p_view = open_pool_verified(&fx.pool_acc.data);
    assert_eq!(p_view.active_id(), BinId(-3000));
    assert!(p_view.protocol_fee_x() > 0);
    assert_eq!(
        token_balance(&fx.vault_x_acc),
        p_view.total_reserve_x() + p_view.protocol_fee_x()
    );
    assert_eq!(
        token_balance(&fx.vault_y_acc),
        p_view.total_reserve_y() + p_view.protocol_fee_y()
    );

    // 4. Pause pool -> AddLiquidity & Swap blocked, RemoveLiquidity & ClosePosition ALLOWED!
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_set_paused(fx.pool_key, AUTHORITY, true),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (AUTHORITY, fx.auth_acc.clone()),
        ],
        &[Check::success()],
    );
    fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);

    assert_rejected_custom(
        &fx.mollusk,
        &ix_swap(
            fx.pool_key,
            TRADER,
            trader_x_key,
            trader_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
            false,
            10_000,
            1,
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (TRADER, system_account(1_000_000_000)),
            (trader_x_key, spl_token_account(&MINT_X, &TRADER, 100_000)),
            (trader_y_key, spl_token_account(&MINT_Y, &TRADER, 100_000)),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            mollusk_token::keyed_account(),
        ],
        ClmmError::Paused as u32,
        0,
    );

    // 5. RemoveLiquidity while paused -> drains all 3 bins; Pool shrinks & keeps high-water-mark
    // lamports for recycling (zero MEV rent-sniping) while Position refunds rent live to owner!
    let pos_view = open_pos_verified(&pos_acc.data);
    let burns: Vec<(i32, u128)> = pos_view
        .shares()
        .unwrap()
        .iter()
        .unwrap()
        .map(|r| {
            let (id, s) = r.unwrap();
            (id.0, s)
        })
        .collect();
    assert_eq!(burns.len(), 3);
    let pool_lamports_before = fx.pool_acc.lamports;
    let pos_lamports_before = pos_acc.lamports;
    let lp_lamports_before = lp_acc.lamports;
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_remove_liquidity(
            fx.pool_key,
            pos_key,
            LP,
            lp_x_key,
            lp_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
            1,
            1,
            &burns,
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (pos_key, pos_acc.clone()),
            (LP, lp_acc.clone()),
            (lp_x_key, lp_x),
            (lp_y_key, lp_y),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
    pos_acc = get_acc(&r.resulting_accounts, &pos_key);
    lp_acc = get_acc(&r.resulting_accounts, &LP);
    fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
    fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);
    assert_eq!(fx.pool_acc.data.len(), 226);
    assert_eq!(
        fx.pool_acc.lamports, pool_lamports_before,
        "shared Pool must keep high-water-mark lamports for recycling (anti-MEV rent sniping)"
    );
    assert_eq!(pos_acc.data.len(), 85);
    assert!(
        pos_acc.lamports < pos_lamports_before && lp_acc.lamports > lp_lamports_before,
        "Position must refund freed rent lamports live to owner"
    );

    // 6. ClosePosition while paused -> writes [0xFF; 8] tombstone & drains 100% rent.
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_close_position(pos_key, LP),
        &[(pos_key, pos_acc.clone()), (LP, lp_acc.clone())],
        &[Check::success()],
    );
    let closed_pos = get_acc(&r.resulting_accounts, &pos_key);
    assert_eq!(closed_pos.lamports, 0);
    assert!(closed_pos.data.is_empty());
    assert_eq!(closed_pos.owner, SYSTEM);

    // Reclaimed closed account rejects reuse with InvalidAccountOwner.
    assert_rejected_atomically(
        &fx.mollusk,
        &ix_close_position(pos_key, LP),
        &[
            (pos_key, closed_pos),
            (LP, get_acc(&r.resulting_accounts, &LP)),
        ],
        ProgramError::InvalidAccountOwner,
        0,
    );
    // Same-tx revived [0xFF; 8] tombstone still owned by PROGRAM rejects with ErrorKind::Closed.
    let mut revived = Account::new_with_data(10_000_000, vec![0u8; 32], &PROGRAM);
    revived.data[..8].copy_from_slice(&[0xFF; 8]);
    revived.data[13] = 0x01; // FLAG_CLOSED
    assert_rejected_atomically(
        &fx.mollusk,
        &ix_close_position(pos_key, LP),
        &[
            (pos_key, revived),
            (LP, get_acc(&r.resulting_accounts, &LP)),
        ],
        Error::new(ErrorKind::Closed, Error::NO_OFFSET).into(),
        0,
    );

    // 7. ClosePool fails while protocol fees remain!
    assert_rejected_custom(
        &fx.mollusk,
        &ix_close_pool(fx.pool_key, AUTHORITY, fx.vault_x_key, fx.vault_y_key),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (AUTHORITY, fx.auth_acc.clone()),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            mollusk_token::keyed_account(),
        ],
        ClmmError::FeesRemaining as u32,
        0,
    );

    // 8. CollectProtocolFees
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_collect_fees(
            fx.pool_key,
            AUTHORITY,
            fee_x_key,
            fee_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (AUTHORITY, fx.auth_acc.clone()),
            (fee_x_key, spl_token_account(&MINT_X, &AUTHORITY, 0)),
            (fee_y_key, spl_token_account(&MINT_Y, &AUTHORITY, 0)),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
    fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
    fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);
    assert!(token_balance(&get_acc(&r.resulting_accounts, &fee_x_key)) > 0);
    assert_eq!(token_balance(&fx.vault_x_acc), 0);
    assert_eq!(token_balance(&fx.vault_y_acc), 0);

    // 9. ClosePool succeeds cleanly & tombstones Pool!
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_close_pool(fx.pool_key, AUTHORITY, fx.vault_x_key, fx.vault_y_key),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (AUTHORITY, fx.auth_acc.clone()),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    let closed_pool = get_acc(&r.resulting_accounts, &fx.pool_key);
    assert_eq!(closed_pool.lamports, 0);
    assert!(closed_pool.data.is_empty());
    assert_eq!(closed_pool.owner, SYSTEM);
}

#[test]
fn exploit_matrix_erc4626_inflation_and_all_guard_defenses() {
    let mut fx = init_pool_fixture(10, 500, 0, 0);
    let (atk_pos_key, _) = position_pda(&fx.pool_key, &ATTACKER);
    let (vic_pos_key, _) = position_pda(&fx.pool_key, &VICTIM);
    let atk_x_key = derive_ata_address(&ATTACKER, &MINT_X);
    let atk_y_key = derive_ata_address(&ATTACKER, &MINT_Y);
    let vic_x_key = derive_ata_address(&VICTIM, &MINT_X);
    let vic_y_key = derive_ata_address(&VICTIM, &MINT_Y);
    let trader_x_key = derive_ata_address(&TRADER, &MINT_X);
    let trader_y_key = derive_ata_address(&TRADER, &MINT_Y);

    // Open attacker & victim positions.
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_open_position(fx.pool_key, atk_pos_key, ATTACKER),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (atk_pos_key, system_account(0)),
            (ATTACKER, system_account(10_000_000_000)),
            keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let mut atk_pos = get_acc(&r.resulting_accounts, &atk_pos_key);
    let mut atk_acc = get_acc(&r.resulting_accounts, &ATTACKER);

    let r = fx.mollusk.process_and_validate_instruction(
        &ix_open_position(fx.pool_key, vic_pos_key, VICTIM),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (vic_pos_key, system_account(0)),
            (VICTIM, system_account(10_000_000_000)),
            keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let mut vic_pos = get_acc(&r.resulting_accounts, &vic_pos_key);
    let mut vic_acc = get_acc(&r.resulting_accounts, &VICTIM);

    // === EXPLOIT 1: ERC-4626 1-atom share-inflation attack yields ZERO profit ===
    // Step 1a: Attacker seeds bin +10 with 1 atom of X -> receives 1 share.
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_add_liquidity(
            fx.pool_key,
            atk_pos_key,
            ATTACKER,
            atk_x_key,
            atk_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
            &[(10, 1, 0)],
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (atk_pos_key, atk_pos.clone()),
            (ATTACKER, atk_acc.clone()),
            (atk_x_key, spl_token_account(&MINT_X, &ATTACKER, 10_000_000)),
            (atk_y_key, spl_token_account(&MINT_Y, &ATTACKER, 10_000_000)),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
    atk_pos = get_acc(&r.resulting_accounts, &atk_pos_key);
    atk_acc = get_acc(&r.resulting_accounts, &ATTACKER);
    let mut atk_x = get_acc(&r.resulting_accounts, &atk_x_key);
    let mut atk_y = get_acc(&r.resulting_accounts, &atk_y_key);
    fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
    fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);

    // Step 1b: Inflate bin +10 reserve_x per share via LP fees (swap Y->X into bin 10, then X->Y back!).
    // Even simpler: swap Y->X consuming 1 X -> bin 10 now holds Y + 5% LP fee; swap X->Y consuming Y -> bin 10 holds inflated X with STILL 1 share!
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_swap(
            fx.pool_key,
            TRADER,
            trader_x_key,
            trader_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
            false,
            1_000_000,
            1,
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (TRADER, system_account(1_000_000_000)),
            (
                trader_x_key,
                spl_token_account(&MINT_X, &TRADER, 10_000_000),
            ),
            (
                trader_y_key,
                spl_token_account(&MINT_Y, &TRADER, 10_000_000),
            ),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
    fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
    fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);

    let bin10_before = open_pool_verified(&fx.pool_acc.data)
        .bins()
        .unwrap()
        .get(&BinId(10))
        .unwrap()
        .unwrap();
    // Bin 10 now has reserve_y > 1 (inflated per share!) and total_shares == 1, active_id == 10.
    assert!(bin10_before.reserve_y >= 2 && bin10_before.total_shares == 1);

    // Step 1c: Victim attempts to deposit 1.5x of bin10.reserve_y -> exact-pull ONLY pulls 1.0x!
    let victim_offer = bin10_before.reserve_y + bin10_before.reserve_y / 2;
    let vic_y_initial = 10_000_000u64;
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_add_liquidity(
            fx.pool_key,
            vic_pos_key,
            VICTIM,
            vic_x_key,
            vic_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
            &[(10, 0, victim_offer)],
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (vic_pos_key, vic_pos.clone()),
            (VICTIM, vic_acc.clone()),
            (vic_x_key, spl_token_account(&MINT_X, &VICTIM, 10_000_000)),
            (
                vic_y_key,
                spl_token_account(&MINT_Y, &VICTIM, vic_y_initial),
            ),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
    vic_pos = get_acc(&r.resulting_accounts, &vic_pos_key);
    vic_acc = get_acc(&r.resulting_accounts, &VICTIM);
    let vic_y_after = token_balance(&get_acc(&r.resulting_accounts, &vic_y_key));
    let actual_pulled = vic_y_initial - vic_y_after;
    assert_eq!(
        actual_pulled, bin10_before.reserve_y,
        "exact-pull must pull ONLY 1.0x reserve_y, NOT 1.5x offer"
    );
    fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
    fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);

    // Step 1d: Attacker withdraws their 1 share -> receives EXACTLY bin10_before.reserve_y (0-atom profit!).
    let atk_y_before = token_balance(&atk_y);
    let r = fx.mollusk.process_and_validate_instruction(
        &ix_remove_liquidity(
            fx.pool_key,
            atk_pos_key,
            ATTACKER,
            atk_x_key,
            atk_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
            0,
            0,
            &[(10, 1)],
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (atk_pos_key, atk_pos.clone()),
            (ATTACKER, atk_acc.clone()),
            (atk_x_key, atk_x.clone()),
            (atk_y_key, atk_y.clone()),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
    atk_pos = get_acc(&r.resulting_accounts, &atk_pos_key);
    atk_acc = get_acc(&r.resulting_accounts, &ATTACKER);
    atk_x = get_acc(&r.resulting_accounts, &atk_x_key);
    atk_y = get_acc(&r.resulting_accounts, &atk_y_key);
    fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
    fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);
    assert_eq!(
        token_balance(&atk_y) - atk_y_before,
        bin10_before.reserve_y,
        "attacker must gain 0 atoms from ERC-4626 inflation attack"
    );

    // === EXPLOIT 2: Unauthorized caller cannot mutate Victim's position (0 inner ixs, no Pool growth!) ===
    assert_rejected_atomically(
        &fx.mollusk,
        &ix_add_liquidity(
            fx.pool_key,
            vic_pos_key,
            ATTACKER,
            atk_x_key,
            atk_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
            &[(50, 1_000, 0)],
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (vic_pos_key, vic_pos.clone()),
            (ATTACKER, atk_acc.clone()),
            (atk_x_key, atk_x.clone()),
            (atk_y_key, atk_y.clone()),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        Error::new(ErrorKind::Unauthorized, Error::NO_OFFSET).into(),
        0,
    );

    // === EXPLOIT 3: Wrong-side deposit off-active rejected atomically ===
    // active_id == 10, so depositing X into bin 5 (< 10) or Y into bin 15 (> 10) must fail!
    assert_rejected_custom(
        &fx.mollusk,
        &ix_add_liquidity(
            fx.pool_key,
            atk_pos_key,
            ATTACKER,
            atk_x_key,
            atk_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
            &[(5, 1_000, 0)],
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (atk_pos_key, atk_pos.clone()),
            (ATTACKER, atk_acc.clone()),
            (atk_x_key, atk_x.clone()),
            (atk_y_key, atk_y.clone()),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        ClmmError::WrongSideDeposit as u32,
        0,
    );

    // === EXPLOIT 4: Unsorted / duplicate bin IDs rejected ===
    assert_rejected_custom(
        &fx.mollusk,
        &ix_add_liquidity(
            fx.pool_key,
            atk_pos_key,
            ATTACKER,
            atk_x_key,
            atk_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
            &[(20, 1_000, 0), (20, 1_000, 0)],
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (atk_pos_key, atk_pos.clone()),
            (ATTACKER, atk_acc.clone()),
            (atk_x_key, atk_x.clone()),
            (atk_y_key, atk_y.clone()),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        ClmmError::UnsortedBins as u32,
        0,
    );

    // === EXPLOIT 5: Slippage breach rejected atomically ===
    assert_rejected_custom(
        &fx.mollusk,
        &ix_swap(
            fx.pool_key,
            TRADER,
            trader_x_key,
            trader_y_key,
            fx.vault_x_key,
            fx.vault_y_key,
            true,
            10,
            u64::MAX,
        ),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (TRADER, system_account(1_000_000_000)),
            (trader_x_key, spl_token_account(&MINT_X, &TRADER, 100_000)),
            (trader_y_key, spl_token_account(&MINT_Y, &TRADER, 100_000)),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            mollusk_token::keyed_account(),
        ],
        ClmmError::SlippageExceeded as u32,
        0,
    );

    // === EXPLOIT 6: Close non-empty Position & Close non-empty Pool rejected ===
    assert_rejected_custom(
        &fx.mollusk,
        &ix_close_position(vic_pos_key, VICTIM),
        &[(vic_pos_key, vic_pos.clone()), (VICTIM, vic_acc.clone())],
        ClmmError::PositionNotEmpty as u32,
        0,
    );
    assert_rejected_custom(
        &fx.mollusk,
        &ix_close_pool(fx.pool_key, AUTHORITY, fx.vault_x_key, fx.vault_y_key),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (AUTHORITY, fx.auth_acc.clone()),
            (fx.vault_x_key, fx.vault_x_acc.clone()),
            (fx.vault_y_key, fx.vault_y_acc.clone()),
            mollusk_token::keyed_account(),
        ],
        ClmmError::PoolNotEmpty as u32,
        0,
    );

    // === EXPLOIT 7: Unauthorized SetPaused & trailing instruction bytes rejected ===
    assert_rejected_atomically(
        &fx.mollusk,
        &ix_set_paused(fx.pool_key, ATTACKER, true),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (ATTACKER, atk_acc.clone()),
        ],
        Error::new(ErrorKind::Unauthorized, Error::NO_OFFSET).into(),
        0,
    );
    let mut bad_ix = ix_set_paused(fx.pool_key, AUTHORITY, true);
    bad_ix.data.push(0x42);
    assert_rejected_atomically(
        &fx.mollusk,
        &bad_ix,
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (AUTHORITY, fx.auth_acc.clone()),
        ],
        ProgramError::InvalidInstructionData,
        0,
    );
}

fn seed_pool_with_n_sparse_bins(n: usize) -> (PoolFixture, u64) {
    let mut fx = init_pool_fixture(10, 25, 2_000, 0);
    let (pos_key, _) = position_pda(&fx.pool_key, &LP);
    let lp_x_key = derive_ata_address(&LP, &MINT_X);
    let lp_y_key = derive_ata_address(&LP, &MINT_Y);

    let r = fx.mollusk.process_and_validate_instruction(
        &ix_open_position(fx.pool_key, pos_key, LP),
        &[
            (fx.pool_key, fx.pool_acc.clone()),
            (pos_key, system_account(0)),
            (LP, system_account(100_000_000_000)),
            keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let mut pos_acc = get_acc(&r.resulting_accounts, &pos_key);
    let mut lp_acc = get_acc(&r.resulting_accounts, &LP);
    let mut lp_x = spl_token_account(&MINT_X, &LP, 100_000_000_000);
    let mut lp_y = spl_token_account(&MINT_Y, &LP, 100_000_000_000);

    // Insert N sparse bins spaced 50 bin IDs apart below and including active_id = 0:
    // -(n-1)*50, ..., -50, 0 (each holding 100_000 Y so an X->Y swap teleports across 50-bin gaps!).
    let mut all_bins: Vec<(i32, u64, u64)> = (0..n)
        .map(|i| {
            let id = -(((n - 1 - i) as i32) * 50);
            if id == 0 {
                (id, 100_000, 100_000)
            } else {
                (id, 0, 100_000)
            }
        })
        .collect();
    all_bins.sort_by_key(|e| e.0);

    let mut last_add_cu = 0u64;
    for chunk in all_bins.chunks(16) {
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_add_liquidity(
                fx.pool_key,
                pos_key,
                LP,
                lp_x_key,
                lp_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                chunk,
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (pos_key, pos_acc.clone()),
                (LP, lp_acc.clone()),
                (lp_x_key, lp_x.clone()),
                (lp_y_key, lp_y.clone()),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        last_add_cu = r.compute_units_consumed;
        fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
        pos_acc = get_acc(&r.resulting_accounts, &pos_key);
        lp_acc = get_acc(&r.resulting_accounts, &LP);
        lp_x = get_acc(&r.resulting_accounts, &lp_x_key);
        lp_y = get_acc(&r.resulting_accounts, &lp_y_key);
        fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
        fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);
    }
    assert_eq!(fx.pool_acc.data.len(), 226 + n * 36);
    (fx, last_add_cu)
}

#[test]
fn sbf_v3_cu_benchmark_sparse_teleport_swaps_10_70_300_bins() {
    let mut table = CuTable::new(
        "10-sparse-clmm SBF v3 CU Benchmarks (Single Pool PDA, 7 Accounts)",
        &["N = 10 bins", "N = 70 bins", "N = 300 bins"],
    );
    let trader_x_key = derive_ata_address(&TRADER, &MINT_X);
    let trader_y_key = derive_ata_address(&TRADER, &MINT_Y);

    let mut swap_1bin = Vec::new();
    let mut swap_5bin = Vec::new();
    let mut add_batch = Vec::new();

    for n in [10usize, 70, 300] {
        let (fx, add_cu) = seed_pool_with_n_sparse_bins(n);
        add_batch.push(add_cu);

        // 1-bin swap (within active_id = 0)
        let res_single_bin = fx.mollusk.process_and_validate_instruction(
            &ix_swap(
                fx.pool_key,
                TRADER,
                trader_x_key,
                trader_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                true,
                50_000,
                1,
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (TRADER, system_account(1_000_000_000)),
                (
                    trader_x_key,
                    spl_token_account(&MINT_X, &TRADER, 10_000_000),
                ),
                (trader_y_key, spl_token_account(&MINT_Y, &TRADER, 0)),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        swap_1bin.push(res_single_bin.compute_units_consumed);

        // 5-bin sparse-teleport swap (teleports across 4 gaps of 50 empty bins = 200 bin IDs!)
        let res_five_bin = fx.mollusk.process_and_validate_instruction(
            &ix_swap(
                fx.pool_key,
                TRADER,
                trader_x_key,
                trader_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                true,
                520_000,
                400_000,
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (TRADER, system_account(1_000_000_000)),
                (
                    trader_x_key,
                    spl_token_account(&MINT_X, &TRADER, 10_000_000),
                ),
                (trader_y_key, spl_token_account(&MINT_Y, &TRADER, 0)),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        let p_after_acc = get_acc(&res_five_bin.resulting_accounts, &fx.pool_key);
        let p_after = open_pool_verified(&p_after_acc.data);
        assert_eq!(p_after.active_id(), BinId(-200));
        swap_5bin.push(res_five_bin.compute_units_consumed);
    }

    table.row("Swap (1 bin)", &swap_1bin);
    table.row("Swap (5-bin sparse teleport, 200-bin span)", &swap_5bin);
    table.row("AddLiquidity (last batch)", &add_batch);
    println!("{}", table.render_markdown());
}

fn quote_offchain(pool_data: &[u8], x_for_y: bool, amount_in: u64) -> (u64, u64, BinId) {
    let p = open_pool_verified(pool_data);
    let q = blubber_example_sparse_clmm::quote_pool(&p, x_for_y, amount_in)
        .unwrap()
        .unwrap();
    (q.used_in, q.amount_out, q.end_active_id)
}

#[test]
fn security_regressions_partial_remainder_donation_sweep_mixed_batches_and_parity() {
    let lp_x_key = derive_ata_address(&LP, &MINT_X);
    let lp_y_key = derive_ata_address(&LP, &MINT_Y);
    let trader_x_key = derive_ata_address(&TRADER, &MINT_X);
    let trader_y_key = derive_ata_address(&TRADER, &MINT_Y);
    let fee_x_key = derive_ata_address(&AUTHORITY, &MINT_X);
    let fee_y_key = derive_ata_address(&AUTHORITY, &MINT_Y);

    // === 1. Partial-bin unconvertible remainder & liquidity monotonicity ===
    // Bin -3000 at step=10 has price ~0.0499 Y/X (1 Y costs ~21 X).
    // Offering 35 X yields 1 Y whether reserve_y == 1 (exhausted) or reserve_y == 2 (partial),
    // and MUST pull the exact same `used_in < 35`, leaving the remainder in the trader's wallet!
    let mut used_in_by_reserve = [0u64; 2];
    for (idx, reserve_y) in [1u64, 2u64].into_iter().enumerate() {
        let mut fx = init_pool_fixture(10, 0, 0, -3000);
        let (pos_key, _) = position_pda(&fx.pool_key, &LP);
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_open_position(fx.pool_key, pos_key, LP),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (pos_key, system_account(0)),
                (LP, system_account(10_000_000_000)),
                keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        let pos_acc = get_acc(&r.resulting_accounts, &pos_key);
        let lp_acc = get_acc(&r.resulting_accounts, &LP);
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_add_liquidity(
                fx.pool_key,
                pos_key,
                LP,
                lp_x_key,
                lp_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                &[(-3000, 0, reserve_y)],
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (pos_key, pos_acc),
                (LP, lp_acc),
                (lp_x_key, spl_token_account(&MINT_X, &LP, 1_000)),
                (lp_y_key, spl_token_account(&MINT_Y, &LP, 1_000)),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
        fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
        fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);

        let (q_in, q_out, q_id) = quote_offchain(&fx.pool_acc.data, true, 35);
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_swap(
                fx.pool_key,
                TRADER,
                trader_x_key,
                trader_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                true,
                35,
                1,
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (TRADER, system_account(1_000_000_000)),
                (trader_x_key, spl_token_account(&MINT_X, &TRADER, 100)),
                (trader_y_key, spl_token_account(&MINT_Y, &TRADER, 0)),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        let spent = 100 - token_balance(&get_acc(&r.resulting_accounts, &trader_x_key));
        let got = token_balance(&get_acc(&r.resulting_accounts, &trader_y_key));
        let p_after_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
        let p_after = open_pool_verified(&p_after_acc.data);
        assert_eq!((spent, got, p_after.active_id()), (q_in, q_out, q_id));
        assert_eq!(got, 1);
        assert!(
            spent < 35,
            "unconvertible remainder must stay in trader wallet"
        );
        used_in_by_reserve[idx] = spent;
    }
    assert_eq!(
        used_in_by_reserve[0], used_in_by_reserve[1],
        "adding liquidity (reserve 1 -> 2) must never increase used_in for identical output"
    );

    // === 2. Direct token donation to vault_x -> ClosePool fails pre-CPI -> CollectProtocolFees -> ClosePool ===
    {
        let mut fx = init_pool_fixture(10, 25, 2_000, 0);
        // Simulate attacker directly transferring 1 atom of X into vault_x (zero swaps, zero protocol_fee_x).
        let donated_amt = token_balance(&fx.vault_x_acc) + 1;
        fx.vault_x_acc.data[64..72].copy_from_slice(&donated_amt.to_le_bytes());

        // ClosePool rejects non-zero vault balance with FeesRemaining BEFORE entering CPI (0 inner ixs)!
        assert_rejected_custom(
            &fx.mollusk,
            &ix_close_pool(fx.pool_key, AUTHORITY, fx.vault_x_key, fx.vault_y_key),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (AUTHORITY, fx.auth_acc.clone()),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                mollusk_token::keyed_account(),
            ],
            ClmmError::FeesRemaining as u32,
            0,
        );

        // CollectProtocolFees sweeps the 1 donated atom!
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_collect_fees(
                fx.pool_key,
                AUTHORITY,
                fee_x_key,
                fee_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (AUTHORITY, fx.auth_acc.clone()),
                (fee_x_key, spl_token_account(&MINT_X, &AUTHORITY, 0)),
                (fee_y_key, spl_token_account(&MINT_Y, &AUTHORITY, 0)),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
        fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
        fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);
        assert_eq!(
            token_balance(&get_acc(&r.resulting_accounts, &fee_x_key)),
            1
        );
        assert_eq!(token_balance(&fx.vault_x_acc), 0);

        // ClosePool succeeds cleanly (not bricked by 1-atom donation)!
        fx.mollusk.process_and_validate_instruction(
            &ix_close_pool(fx.pool_key, AUTHORITY, fx.vault_x_key, fx.vault_y_key),
            &[
                (fx.pool_key, fx.pool_acc),
                (AUTHORITY, fx.auth_acc),
                (fx.vault_x_key, fx.vault_x_acc),
                (fx.vault_y_key, fx.vault_y_acc),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
    }

    // === 3. Mixed-batch AddLiquidity (existing + new) & RemoveLiquidity (partial + full) ===
    {
        let mut fx = init_pool_fixture(10, 25, 2_000, 0);
        let (pos_key, _) = position_pda(&fx.pool_key, &LP);
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_open_position(fx.pool_key, pos_key, LP),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (pos_key, system_account(0)),
                (LP, system_account(10_000_000_000)),
                keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        let mut pos_acc = get_acc(&r.resulting_accounts, &pos_key);
        let mut lp_acc = get_acc(&r.resulting_accounts, &LP);
        let mut lp_x = spl_token_account(&MINT_X, &LP, 5_000_000);
        let mut lp_y = spl_token_account(&MINT_Y, &LP, 5_000_000);

        // Initial add: bin 0.
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_add_liquidity(
                fx.pool_key,
                pos_key,
                LP,
                lp_x_key,
                lp_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                &[(0, 100_000, 100_000)],
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (pos_key, pos_acc.clone()),
                (LP, lp_acc.clone()),
                (lp_x_key, lp_x.clone()),
                (lp_y_key, lp_y.clone()),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
        pos_acc = get_acc(&r.resulting_accounts, &pos_key);
        lp_acc = get_acc(&r.resulting_accounts, &LP);
        lp_x = get_acc(&r.resulting_accounts, &lp_x_key);
        lp_y = get_acc(&r.resulting_accounts, &lp_y_key);
        fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
        fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);

        // Mixed-batch AddLiquidity: existing bin 0 (upsert) + new bins -100 & +100 (extend_sorted)!
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_add_liquidity(
                fx.pool_key,
                pos_key,
                LP,
                lp_x_key,
                lp_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                &[(-100, 0, 50_000), (0, 100_000, 100_000), (100, 50_000, 0)],
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (pos_key, pos_acc.clone()),
                (LP, lp_acc.clone()),
                (lp_x_key, lp_x.clone()),
                (lp_y_key, lp_y.clone()),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
        pos_acc = get_acc(&r.resulting_accounts, &pos_key);
        lp_acc = get_acc(&r.resulting_accounts, &LP);
        lp_x = get_acc(&r.resulting_accounts, &lp_x_key);
        lp_y = get_acc(&r.resulting_accounts, &lp_y_key);
        fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
        fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);
        assert_eq!(fx.pool_acc.data.len(), 226 + 3 * 36);
        assert_eq!(pos_acc.data.len(), 85 + 3 * 20);

        // Mixed-batch RemoveLiquidity: 100% burn on bin -100 + 50% partial burn on bin 0!
        let pos_view = open_pos_verified(&pos_acc.data);
        let s_neg = pos_view
            .shares()
            .unwrap()
            .get(&BinId(-100))
            .unwrap()
            .unwrap();
        let s_zero = pos_view.shares().unwrap().get(&BinId(0)).unwrap().unwrap();
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_remove_liquidity(
                fx.pool_key,
                pos_key,
                LP,
                lp_x_key,
                lp_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                1,
                1,
                &[(-100, s_neg), (0, s_zero / 2)],
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (pos_key, pos_acc.clone()),
                (LP, lp_acc.clone()),
                (lp_x_key, lp_x),
                (lp_y_key, lp_y),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        let pool_after = get_acc(&r.resulting_accounts, &fx.pool_key);
        let pos_after = get_acc(&r.resulting_accounts, &pos_key);
        assert_eq!(pool_after.data.len(), 226 + 2 * 36);
        assert_eq!(pos_after.data.len(), 85 + 2 * 20);
    }

    // === 4. 34 active bins + single-sided empty active_id skip + partial book exhaustion parity ===
    {
        let mut fx = init_pool_fixture(1, 25, 2_000, 0);
        let (pos_key, _) = position_pda(&fx.pool_key, &LP);
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_open_position(fx.pool_key, pos_key, LP),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (pos_key, system_account(0)),
                (LP, system_account(100_000_000_000)),
                keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        let mut pos_acc = get_acc(&r.resulting_accounts, &pos_key);
        let mut lp_acc = get_acc(&r.resulting_accounts, &LP);
        let mut lp_x = spl_token_account(&MINT_X, &LP, 100_000_000);
        let mut lp_y = spl_token_account(&MINT_Y, &LP, 100_000_000);

        // Seed 34 Y-only bins (-340..-10) plus X-only active bin 0 (reserve_y == 0 -> empty active_id skip).
        let mut bins: Vec<(i32, u64, u64)> = (1..=34).map(|k| (-(k * 10), 0, 1_000)).collect();
        bins.push((0, 1_000, 0));
        bins.sort_by_key(|e| e.0);
        for chunk in bins.chunks(16) {
            let r = fx.mollusk.process_and_validate_instruction(
                &ix_add_liquidity(
                    fx.pool_key,
                    pos_key,
                    LP,
                    lp_x_key,
                    lp_y_key,
                    fx.vault_x_key,
                    fx.vault_y_key,
                    chunk,
                ),
                &[
                    (fx.pool_key, fx.pool_acc.clone()),
                    (pos_key, pos_acc.clone()),
                    (LP, lp_acc.clone()),
                    (lp_x_key, lp_x.clone()),
                    (lp_y_key, lp_y.clone()),
                    (fx.vault_x_key, fx.vault_x_acc.clone()),
                    (fx.vault_y_key, fx.vault_y_acc.clone()),
                    keyed_account_for_system_program(),
                    mollusk_token::keyed_account(),
                ],
                &[Check::success()],
            );
            fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
            pos_acc = get_acc(&r.resulting_accounts, &pos_key);
            lp_acc = get_acc(&r.resulting_accounts, &LP);
            lp_x = get_acc(&r.resulting_accounts, &lp_x_key);
            lp_y = get_acc(&r.resulting_accounts, &lp_y_key);
            fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
            fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);
        }

        // Swap X->Y across 32 full bins (skipping X-only bin 0) -> exact parity with off-chain quote!
        let (q_in, q_out, q_id) = quote_offchain(&fx.pool_acc.data, true, 500_000);
        assert_eq!(q_out, 32 * 1_000);
        assert_eq!(q_id, BinId(-320));
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_swap(
                fx.pool_key,
                TRADER,
                trader_x_key,
                trader_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                true,
                500_000,
                q_out,
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (TRADER, system_account(1_000_000_000)),
                (trader_x_key, spl_token_account(&MINT_X, &TRADER, 1_000_000)),
                (trader_y_key, spl_token_account(&MINT_Y, &TRADER, 0)),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        let spent = 1_000_000 - token_balance(&get_acc(&r.resulting_accounts, &trader_x_key));
        let got = token_balance(&get_acc(&r.resulting_accounts, &trader_y_key));
        let p_after_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
        let p_after = open_pool_verified(&p_after_acc.data);
        assert_eq!((spent, got, p_after.active_id()), (q_in, q_out, q_id));

        // Second swap consumes the final 2 remaining Y bins (-330, -340) -> partial book exhaustion parity!
        fx.pool_acc = p_after_acc;
        fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
        fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);
        let (rem_quote_in, rem_quote_out, rem_quote_id) =
            quote_offchain(&fx.pool_acc.data, true, 500_000);
        assert_eq!(rem_quote_out, 2 * 1_000);
        assert_eq!(rem_quote_id, BinId(-340));
        let rem_swap_res = fx.mollusk.process_and_validate_instruction(
            &ix_swap(
                fx.pool_key,
                TRADER,
                trader_x_key,
                trader_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                true,
                500_000,
                rem_quote_out,
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (TRADER, system_account(1_000_000_000)),
                (trader_x_key, spl_token_account(&MINT_X, &TRADER, 1_000_000)),
                (trader_y_key, spl_token_account(&MINT_Y, &TRADER, 0)),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        let rem_spent =
            1_000_000 - token_balance(&get_acc(&rem_swap_res.resulting_accounts, &trader_x_key));
        let rem_got = token_balance(&get_acc(&rem_swap_res.resulting_accounts, &trader_y_key));
        let pool_after_rem_acc = get_acc(&rem_swap_res.resulting_accounts, &fx.pool_key);
        let pool_after_rem = open_pool_verified(&pool_after_rem_acc.data);
        assert_eq!(
            (rem_spent, rem_got, pool_after_rem.active_id()),
            (rem_quote_in, rem_quote_out, rem_quote_id)
        );
    }

    // === 5. Atomic 1-atom MEV rent-sniping sandwich on shared Pool yields 0 SOL ===
    {
        let mut fx = init_pool_fixture(10, 0, 0, 0);
        let (vic_pos_key, _) = position_pda(&fx.pool_key, &VICTIM);
        let (atk_pos_key, _) = position_pda(&fx.pool_key, &ATTACKER);
        let vic_x_key = derive_ata_address(&VICTIM, &MINT_X);
        let vic_y_key = derive_ata_address(&VICTIM, &MINT_Y);
        let atk_x_key = derive_ata_address(&ATTACKER, &MINT_X);
        let atk_y_key = derive_ata_address(&ATTACKER, &MINT_Y);

        let r = fx.mollusk.process_and_validate_instruction(
            &ix_open_position(fx.pool_key, vic_pos_key, VICTIM),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (vic_pos_key, system_account(0)),
                (VICTIM, system_account(10_000_000_000)),
                keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        let mut vic_pos = get_acc(&r.resulting_accounts, &vic_pos_key);
        let mut vic_acc = get_acc(&r.resulting_accounts, &VICTIM);

        let r = fx.mollusk.process_and_validate_instruction(
            &ix_open_position(fx.pool_key, atk_pos_key, ATTACKER),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (atk_pos_key, system_account(0)),
                (ATTACKER, system_account(10_000_000_000)),
                keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        let mut atk_pos = get_acc(&r.resulting_accounts, &atk_pos_key);
        let mut atk_acc = get_acc(&r.resulting_accounts, &ATTACKER);

        // Victim creates bin +10 (pays Pool growth rent for +36 B).
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_add_liquidity(
                fx.pool_key,
                vic_pos_key,
                VICTIM,
                vic_x_key,
                vic_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                &[(10, 1_000, 0)],
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (vic_pos_key, vic_pos.clone()),
                (VICTIM, vic_acc.clone()),
                (vic_x_key, spl_token_account(&MINT_X, &VICTIM, 10_000)),
                (vic_y_key, spl_token_account(&MINT_Y, &VICTIM, 10_000)),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
        vic_pos = get_acc(&r.resulting_accounts, &vic_pos_key);
        vic_acc = get_acc(&r.resulting_accounts, &VICTIM);
        let vic_x = get_acc(&r.resulting_accounts, &vic_x_key);
        let vic_y = get_acc(&r.resulting_accounts, &vic_y_key);
        fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
        fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);
        let pool_hwm_lamports = fx.pool_acc.lamports;

        // Attacker front-runs Victim's withdrawal with 1 atom of X into existing bin +10 (pays Position +20 B only).
        let atk_lamports_before_sandwich = atk_acc.lamports;
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_add_liquidity(
                fx.pool_key,
                atk_pos_key,
                ATTACKER,
                atk_x_key,
                atk_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                &[(10, 1, 0)],
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (atk_pos_key, atk_pos.clone()),
                (ATTACKER, atk_acc.clone()),
                (atk_x_key, spl_token_account(&MINT_X, &ATTACKER, 10_000)),
                (atk_y_key, spl_token_account(&MINT_Y, &ATTACKER, 10_000)),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
        atk_pos = get_acc(&r.resulting_accounts, &atk_pos_key);
        atk_acc = get_acc(&r.resulting_accounts, &ATTACKER);
        let atk_x = get_acc(&r.resulting_accounts, &atk_x_key);
        let atk_y = get_acc(&r.resulting_accounts, &atk_y_key);
        fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
        fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);

        // Victim withdraws all their shares from bin +10 (bin stays non-empty because Attacker holds 1 share).
        let vic_shares = open_pos_verified(&vic_pos.data)
            .shares()
            .unwrap()
            .get(&BinId(10))
            .unwrap()
            .unwrap();
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_remove_liquidity(
                fx.pool_key,
                vic_pos_key,
                VICTIM,
                vic_x_key,
                vic_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                0,
                0,
                &[(10, vic_shares)],
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (vic_pos_key, vic_pos.clone()),
                (VICTIM, vic_acc.clone()),
                (vic_x_key, vic_x),
                (vic_y_key, vic_y),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
        fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
        fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);

        // Attacker back-runs by burning their 1 share -> empties & deletes bin +10 from Pool!
        let atk_shares = open_pos_verified(&atk_pos.data)
            .shares()
            .unwrap()
            .get(&BinId(10))
            .unwrap()
            .unwrap();
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_remove_liquidity(
                fx.pool_key,
                atk_pos_key,
                ATTACKER,
                atk_x_key,
                atk_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                0,
                0,
                &[(10, atk_shares)],
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (atk_pos_key, atk_pos.clone()),
                (ATTACKER, atk_acc.clone()),
                (atk_x_key, atk_x.clone()),
                (atk_y_key, atk_y.clone()),
                (fx.vault_x_key, fx.vault_x_acc.clone()),
                (fx.vault_y_key, fx.vault_y_acc.clone()),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        fx.pool_acc = get_acc(&r.resulting_accounts, &fx.pool_key);
        atk_pos = get_acc(&r.resulting_accounts, &atk_pos_key);
        atk_acc = get_acc(&r.resulting_accounts, &ATTACKER);
        fx.vault_x_acc = get_acc(&r.resulting_accounts, &fx.vault_x_key);
        fx.vault_y_acc = get_acc(&r.resulting_accounts, &fx.vault_y_key);

        // Pool shrank back to 226 B, kept its high-water-mark lamports, and Attacker profited 0 lamports!
        assert_eq!(fx.pool_acc.data.len(), 226);
        assert_eq!(fx.pool_acc.lamports, pool_hwm_lamports);
        assert_eq!(atk_pos.data.len(), 85);
        assert_eq!(
            atk_acc.lamports, atk_lamports_before_sandwich,
            "MEV rent-sniping sandwich must yield 0 lamports profit to attacker"
        );

        // Recycling check: inserting a fresh bin +20 into Pool costs 0 extra Pool lamports!
        let r = fx.mollusk.process_and_validate_instruction(
            &ix_add_liquidity(
                fx.pool_key,
                atk_pos_key,
                ATTACKER,
                atk_x_key,
                atk_y_key,
                fx.vault_x_key,
                fx.vault_y_key,
                &[(20, 100, 0)],
            ),
            &[
                (fx.pool_key, fx.pool_acc.clone()),
                (atk_pos_key, atk_pos),
                (ATTACKER, atk_acc),
                (atk_x_key, spl_token_account(&MINT_X, &ATTACKER, 10_000)),
                (atk_y_key, spl_token_account(&MINT_Y, &ATTACKER, 10_000)),
                (fx.vault_x_key, fx.vault_x_acc),
                (fx.vault_y_key, fx.vault_y_acc),
                keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        let pool_recycled = get_acc(&r.resulting_accounts, &fx.pool_key);
        assert_eq!(pool_recycled.data.len(), 226 + 36);
        assert_eq!(
            pool_recycled.lamports, pool_hwm_lamports,
            "Pool must recycle high-water-mark lamports for 0 SOL on future bin inserts"
        );
    }
}
