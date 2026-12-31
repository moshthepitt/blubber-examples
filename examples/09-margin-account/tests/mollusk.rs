//! Mollusk SBF integration, adversarial exploit matrix, 30-position stress test,
//! and SBF v3 CU benchmark table for `09-margin-account`.

#![forbid(unsafe_code)]

use blubber::pinocchio_sdk::error::ProgramError;
use blubber::{Account as BlubberAccount, Error, ErrorKind};

fn open_verified<A: BlubberAccount>(bytes: &[u8]) -> blubber::Result<A::Ref<'_>> {
    A::verify(bytes)?;
    A::open(bytes)
}
use blubber_example_margin_account::{
    MarginAccountV1, MarginAccountV2, MarginError, MarginMode, MarketId, MarketRegistry,
    FLAG_PAUSED, FLAG_PERP, FLAG_SPOT, MARGIN_SEED, QUOTE_MARKET_ID, REGISTRY_SEED,
};
use mollusk_svm::result::Check;
use mollusk_svm::Mollusk;
use mollusk_svm_programs_token::associated_token as mollusk_ata;
use mollusk_svm_programs_token::token as mollusk_token;
use solana_account::Account;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;
use solana_sdk_ids::system_program::ID as SYSTEM;
use test_support::bench::CuTable;
use test_support::spl::{
    ata_program_id, derive_ata_address, mollusk_with_spl, spl_mint_account, spl_token_account,
    token_balance, token_program_id,
};
use test_support::{
    assert_rejected_atomically, assert_rejected_custom, find_non_canonical_pda, push_u16_str,
    system_account,
};

const PROGRAM: Pubkey = Pubkey::new_from_array([0x90; 32]);
const ADMIN: Pubkey = Pubkey::new_from_array([0x91; 32]);
const PAYER: Pubkey = Pubkey::new_from_array([0x92; 32]);
const ALICE: Pubkey = Pubkey::new_from_array([0x93; 32]);
const BOB: Pubkey = Pubkey::new_from_array([0x94; 32]);
const CHARLIE: Pubkey = Pubkey::new_from_array([0x95; 32]);
const KEEPER: Pubkey = Pubkey::new_from_array([0x96; 32]);
const ATTACKER: Pubkey = Pubkey::new_from_array([0x97; 32]);
const USDC_MINT: Pubkey = Pubkey::new_from_array([0xA0; 32]);
const SOL_MINT: Pubkey = Pubkey::new_from_array([0xA1; 32]);
const ETH_MINT: Pubkey = Pubkey::new_from_array([0xA2; 32]);

const SOL_MARKET: u16 = 1;
const ETH_MARKET: u16 = 2;
const ONE_USD: u64 = 1_000_000;
const ONE_BASE: u64 = 1_000_000;

fn registry_pda(admin: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[REGISTRY_SEED, admin.as_ref()], &PROGRAM)
}

fn margin_pda(registry: &Pubkey, owner: &Pubkey, subaccount_id: u16) -> (Pubkey, u8) {
    let sub = subaccount_id.to_le_bytes();
    Pubkey::find_program_address(
        &[MARGIN_SEED, registry.as_ref(), owner.as_ref(), &sub],
        &PROGRAM,
    )
}

fn setup_mollusk() -> Mollusk {
    mollusk_with_spl(
        &PROGRAM,
        "blubber_example_margin_account",
        1_700_000_000,
        100,
    )
}

fn find_acc<'a>(accounts: &'a [(Pubkey, Account)], key: &Pubkey) -> &'a Account {
    &accounts
        .iter()
        .find(|(k, _)| k == key)
        .expect("account present")
        .1
}

fn ix_init_registry(registry: Pubkey, quote_vault_ata: Pubkey, quote_mint: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(registry, false),
            AccountMeta::new(quote_vault_ata, false),
            AccountMeta::new_readonly(quote_mint, false),
            AccountMeta::new_readonly(ADMIN, true),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
            AccountMeta::new_readonly(ata_program_id(), false),
        ],
        data: vec![0],
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_upsert_market(
    registry: Pubkey,
    admin: Pubkey,
    market_id: u16,
    mint: Pubkey,
    price_e6: u64,
    cum_funding_e6: i64,
    init_asset_w: u16,
    maint_asset_w: u16,
    init_liab_w: u16,
    maint_liab_w: u16,
    liq_bonus_bps: u16,
    flags: u8,
    vault_ata: Option<Pubkey>,
) -> Instruction {
    let mut data = vec![1];
    data.extend_from_slice(&market_id.to_le_bytes());
    data.extend_from_slice(mint.as_ref());
    data.extend_from_slice(&price_e6.to_le_bytes());
    data.extend_from_slice(&cum_funding_e6.to_le_bytes());
    data.extend_from_slice(&init_asset_w.to_le_bytes());
    data.extend_from_slice(&maint_asset_w.to_le_bytes());
    data.extend_from_slice(&init_liab_w.to_le_bytes());
    data.extend_from_slice(&maint_liab_w.to_le_bytes());
    data.extend_from_slice(&liq_bonus_bps.to_le_bytes());
    data.push(flags);

    let mut accounts = vec![
        AccountMeta::new(registry, false),
        AccountMeta::new_readonly(admin, true),
        AccountMeta::new(PAYER, true),
        AccountMeta::new_readonly(SYSTEM, false),
    ];
    if let Some(ata) = vault_ata {
        accounts.extend([
            AccountMeta::new(ata, false),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(token_program_id(), false),
            AccountMeta::new_readonly(ata_program_id(), false),
        ]);
    }
    Instruction {
        program_id: PROGRAM,
        accounts,
        data,
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_init_margin_v1(
    registry: Pubkey,
    margin: Pubkey,
    owner: Pubkey,
    subaccount_id: u16,
    initial_deposit: u64,
    label: &str,
    spl_pair: Option<(Pubkey, Pubkey)>,
) -> Instruction {
    let mut data = vec![2];
    data.extend_from_slice(&subaccount_id.to_le_bytes());
    data.extend_from_slice(&initial_deposit.to_le_bytes());
    push_u16_str(&mut data, label);
    let reg_meta = if initial_deposit > 0 {
        AccountMeta::new(registry, false)
    } else {
        AccountMeta::new_readonly(registry, false)
    };
    let mut accounts = vec![
        reg_meta,
        AccountMeta::new(margin, false),
        AccountMeta::new_readonly(owner, true),
        AccountMeta::new(PAYER, true),
        AccountMeta::new_readonly(SYSTEM, false),
    ];
    if let Some((owner_ata, vault_ata)) = spl_pair {
        accounts.extend([
            AccountMeta::new(owner_ata, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ]);
    }
    Instruction {
        program_id: PROGRAM,
        accounts,
        data,
    }
}

fn ix_upgrade_v1_to_v2(margin: Pubkey, payer: Option<Pubkey>) -> Instruction {
    let mut accounts = vec![AccountMeta::new(margin, false)];
    if let Some(p) = payer {
        accounts.extend([
            AccountMeta::new(p, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ]);
    }
    Instruction {
        program_id: PROGRAM,
        accounts,
        data: vec![3],
    }
}

fn encode_mode(data: &mut Vec<u8>, mode: MarginMode) {
    match mode {
        MarginMode::Cross => data.push(0),
        MarginMode::Isolated { market } => {
            data.push(1);
            data.extend_from_slice(&market.0.to_le_bytes());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_init_margin(
    registry: Pubkey,
    margin: Pubkey,
    owner: Pubkey,
    payer: Option<Pubkey>,
    subaccount_id: u16,
    mode: MarginMode,
    max_margin_ratio_bps: u16,
    label: &str,
) -> Instruction {
    let mut data = vec![4];
    data.extend_from_slice(&subaccount_id.to_le_bytes());
    encode_mode(&mut data, mode);
    data.extend_from_slice(&max_margin_ratio_bps.to_le_bytes());
    push_u16_str(&mut data, label);
    let mut accounts = vec![
        AccountMeta::new_readonly(registry, false),
        AccountMeta::new(margin, false),
        AccountMeta::new_readonly(owner, true),
    ];
    if let Some(p) = payer {
        accounts.push(AccountMeta::new(p, true));
    }
    accounts.push(AccountMeta::new_readonly(SYSTEM, false));
    Instruction {
        program_id: PROGRAM,
        accounts,
        data,
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_deposit(
    registry: Pubkey,
    margin: Pubkey,
    owner: Pubkey,
    owner_ata: Pubkey,
    vault_ata: Pubkey,
    market_id: u16,
    amount: u64,
) -> Instruction {
    let mut data = vec![5];
    data.extend_from_slice(&market_id.to_le_bytes());
    data.extend_from_slice(&amount.to_le_bytes());
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(registry, false),
            AccountMeta::new(margin, false),
            AccountMeta::new(owner, true),
            AccountMeta::new(owner_ata, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data,
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_withdraw(
    registry: Pubkey,
    margin: Pubkey,
    owner: Pubkey,
    owner_ata: Pubkey,
    vault_ata: Pubkey,
    market_id: u16,
    amount: u64,
) -> Instruction {
    let mut data = vec![6];
    data.extend_from_slice(&market_id.to_le_bytes());
    data.extend_from_slice(&amount.to_le_bytes());
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(registry, false),
            AccountMeta::new(margin, false),
            AccountMeta::new(owner, true),
            AccountMeta::new(owner_ata, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data,
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_trade_perp(
    registry: Pubkey,
    long_margin: Pubkey,
    short_margin: Pubkey,
    long_owner: Pubkey,
    short_owner: Pubkey,
    market_id: u16,
    base_qty: u64,
    trade_price_e6: u64,
) -> Instruction {
    let mut data = vec![7];
    data.extend_from_slice(&market_id.to_le_bytes());
    data.extend_from_slice(&base_qty.to_le_bytes());
    data.extend_from_slice(&trade_price_e6.to_le_bytes());
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new_readonly(registry, false),
            AccountMeta::new(long_margin, false),
            AccountMeta::new(short_margin, false),
            AccountMeta::new_readonly(long_owner, true),
            AccountMeta::new_readonly(short_owner, true),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

fn ix_settle_pnl(
    registry: Pubkey,
    loser: Pubkey,
    winner: Pubkey,
    payer: Option<Pubkey>,
    market_id: u16,
    max_amount: u64,
) -> Instruction {
    let mut data = vec![8];
    data.extend_from_slice(&market_id.to_le_bytes());
    data.extend_from_slice(&max_amount.to_le_bytes());
    let mut accounts = vec![
        AccountMeta::new_readonly(registry, false),
        AccountMeta::new(loser, false),
        AccountMeta::new(winner, false),
    ];
    if let Some(p) = payer {
        accounts.extend([
            AccountMeta::new(p, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ]);
    }
    Instruction {
        program_id: PROGRAM,
        accounts,
        data,
    }
}

fn ix_settle_flat_perp(
    registry: Pubkey,
    margin: Pubkey,
    caller: Pubkey,
    quote_vault_ata: Pubkey,
    market_id: u16,
    amount_arg: u64,
    payer: Option<Pubkey>,
) -> Instruction {
    let mut data = vec![8];
    data.extend_from_slice(&market_id.to_le_bytes());
    data.extend_from_slice(&amount_arg.to_le_bytes());
    let mut accounts = vec![
        AccountMeta::new(registry, false),
        AccountMeta::new(margin, false),
        AccountMeta::new(caller, true),
        AccountMeta::new_readonly(quote_vault_ata, false),
    ];
    if let Some(p) = payer {
        accounts.extend([
            AccountMeta::new(p, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ]);
    }
    Instruction {
        program_id: PROGRAM,
        accounts,
        data,
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_liquidate_spot(
    registry: Pubkey,
    borrower: Pubkey,
    liquidator: Pubkey,
    liq_owner: Pubkey,
    debt_market: u16,
    coll_market: u16,
    max_repay: u64,
) -> Instruction {
    let mut data = vec![9, 0];
    data.extend_from_slice(&debt_market.to_le_bytes());
    data.extend_from_slice(&coll_market.to_le_bytes());
    data.extend_from_slice(&max_repay.to_le_bytes());
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new_readonly(registry, false),
            AccountMeta::new(borrower, false),
            AccountMeta::new(liquidator, false),
            AccountMeta::new_readonly(liq_owner, true),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

fn ix_liquidate_perp(
    registry: Pubkey,
    borrower: Pubkey,
    liquidator: Pubkey,
    liq_owner: Pubkey,
    perp_market: u16,
    max_base_qty: u64,
) -> Instruction {
    let mut data = vec![9, 1];
    data.extend_from_slice(&perp_market.to_le_bytes());
    data.extend_from_slice(&max_base_qty.to_le_bytes());
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new_readonly(registry, false),
            AccountMeta::new(borrower, false),
            AccountMeta::new(liquidator, false),
            AccountMeta::new_readonly(liq_owner, true),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_update_config(
    registry: Pubkey,
    margin: Pubkey,
    owner: Pubkey,
    mode: MarginMode,
    max_margin_ratio_bps: u16,
    reduce_only: bool,
    label: &str,
) -> Instruction {
    let mut data = vec![10];
    encode_mode(&mut data, mode);
    data.extend_from_slice(&max_margin_ratio_bps.to_le_bytes());
    data.push(u8::from(reduce_only));
    push_u16_str(&mut data, label);
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new_readonly(registry, false),
            AccountMeta::new(margin, false),
            AccountMeta::new(owner, true),
            AccountMeta::new(PAYER, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data,
    }
}

fn ix_close_margin(margin: Pubkey, owner: Pubkey, destination: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(margin, false),
            AccountMeta::new_readonly(owner, true),
            AccountMeta::new(destination, false),
        ],
        data: vec![11],
    }
}

fn keyed_system_programs() -> Vec<(Pubkey, Account)> {
    vec![
        mollusk_svm::program::keyed_account_for_system_program(),
        mollusk_token::keyed_account(),
        mollusk_ata::keyed_account(),
    ]
}

fn setup_registry_and_sol(
    mollusk: &Mollusk,
) -> (Pubkey, Account, Pubkey, Account, Pubkey, Account) {
    let (reg, _) = registry_pda(&ADMIN);
    let usdc_vault = derive_ata_address(&reg, &USDC_MINT);
    let sol_vault = derive_ata_address(&reg, &SOL_MINT);

    let mut accounts = vec![
        (reg, Account::default()),
        (usdc_vault, Account::default()),
        (
            USDC_MINT,
            spl_mint_account(&ADMIN, 100_000_000 * ONE_USD, 6),
        ),
        (ADMIN, system_account(1_000_000_000)),
        (PAYER, system_account(10_000_000_000)),
    ];
    accounts.extend(keyed_system_programs());
    let res = mollusk.process_and_validate_instruction(
        &ix_init_registry(reg, usdc_vault, USDC_MINT),
        &accounts,
        &[Check::success()],
    );
    let reg_acc = find_acc(&res.resulting_accounts, &reg).clone();
    let usdc_vault_acc = find_acc(&res.resulting_accounts, &usdc_vault).clone();

    let mut up_accounts = vec![
        (reg, reg_acc),
        (ADMIN, system_account(1_000_000_000)),
        (PAYER, system_account(10_000_000_000)),
        (sol_vault, Account::default()),
        (SOL_MINT, spl_mint_account(&ADMIN, 1_000_000 * ONE_BASE, 6)),
    ];
    up_accounts.extend(keyed_system_programs());
    let sol_market_res = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            100 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            Some(sol_vault),
        ),
        &up_accounts,
        &[Check::success()],
    );
    (
        reg,
        find_acc(&sol_market_res.resulting_accounts, &reg).clone(),
        usdc_vault,
        usdc_vault_acc,
        sol_vault,
        find_acc(&sol_market_res.resulting_accounts, &sol_vault).clone(),
    )
}

#[test]
fn full_lifecycle_v1_upgrade_settle_liquidate_and_cu_benchmarks() {
    let mollusk = setup_mollusk();
    let mut cu = CuTable::new("09-margin-account SBF v3 CU Benchmarks", &["Compute Units"]);

    let (reg, mut reg_acc, usdc_vault, mut usdc_vault_acc, sol_vault, mut sol_vault_acc) =
        setup_registry_and_sol(&mollusk);

    let (alice_m, _) = margin_pda(&reg, &ALICE, 0);
    let (bob_m, _) = margin_pda(&reg, &BOB, 0);
    let (charlie_m, _) = margin_pda(&reg, &CHARLIE, 0);

    let alice_usdc = derive_ata_address(&ALICE, &USDC_MINT);
    let alice_sol = derive_ata_address(&ALICE, &SOL_MINT);
    let bob_usdc = derive_ata_address(&BOB, &USDC_MINT);
    let charlie_usdc = derive_ata_address(&CHARLIE, &USDC_MINT);

    // 1. InitMarginV1 with real 100 USDC SPL deposit + label.
    let mut alice_usdc_acc = spl_token_account(&USDC_MINT, &ALICE, 500 * ONE_USD);
    let mut alice_sol_acc = spl_token_account(&SOL_MINT, &ALICE, 10 * ONE_BASE);
    let mut bob_usdc_acc = spl_token_account(&USDC_MINT, &BOB, 1_000 * ONE_USD);
    let mut charlie_usdc_acc = spl_token_account(&USDC_MINT, &CHARLIE, 2_000 * ONE_USD);

    let r_v1 = mollusk.process_and_validate_instruction(
        &ix_init_margin_v1(
            reg,
            alice_m,
            ALICE,
            0,
            100 * ONE_USD,
            "v1-alice-subaccount",
            Some((alice_usdc, usdc_vault)),
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, Account::default()),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            (alice_usdc, alice_usdc_acc.clone()),
            (usdc_vault, usdc_vault_acc.clone()),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    cu.row(
        "InitMarginV1 (with SPL USDC deposit)",
        &[r_v1.compute_units_consumed],
    );
    reg_acc = find_acc(&r_v1.resulting_accounts, &reg).clone();
    let alice_v1_acc = find_acc(&r_v1.resulting_accounts, &alice_m).clone();
    alice_usdc_acc = find_acc(&r_v1.resulting_accounts, &alice_usdc).clone();
    usdc_vault_acc = find_acc(&r_v1.resulting_accounts, &usdc_vault).clone();
    assert_eq!(token_balance(&usdc_vault_acc), 100 * ONE_USD);
    let v1_view = open_verified::<MarginAccountV1>(&alice_v1_acc.data).unwrap();
    assert_eq!(v1_view.label().unwrap(), "v1-alice-subaccount");

    // 2. Permissionless UpgradeV1ToV2 (keeper pays, no Alice signature!).
    let r_upg = mollusk.process_and_validate_instruction(
        &ix_upgrade_v1_to_v2(alice_m, Some(KEEPER)),
        &[
            (alice_m, alice_v1_acc.clone()),
            (KEEPER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    cu.row(
        "UpgradeV1ToV2 (live in-place same-PDA)",
        &[r_upg.compute_units_consumed],
    );
    let mut alice_acc = find_acc(&r_upg.resulting_accounts, &alice_m).clone();
    assert_eq!(alice_acc.data.len(), alice_v1_acc.data.len() + 8);
    let v2_view = open_verified::<MarginAccountV2>(&alice_acc.data).unwrap();
    assert_eq!(v2_view.label().unwrap(), "v1-alice-subaccount");
    assert_eq!(v2_view.margin_mode().unwrap(), MarginMode::Cross);
    assert_eq!(
        v2_view
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (100 * ONE_USD) as i64
    );

    // 3. InitMargin V2 for Bob (Signer) and Charlie (Prepaid!).
    let r_bob = mollusk.process_and_validate_instruction(
        &ix_init_margin(reg, bob_m, BOB, Some(PAYER), 0, MarginMode::Cross, 0, "bob"),
        &[
            (reg, reg_acc.clone()),
            (bob_m, Account::default()),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    cu.row(
        "InitMargin V2 (Payer::Signer)",
        &[r_bob.compute_units_consumed],
    );
    let mut bob_acc = find_acc(&r_bob.resulting_accounts, &bob_m).clone();

    let r_ch = mollusk.process_and_validate_instruction(
        &ix_init_margin(
            reg,
            charlie_m,
            CHARLIE,
            None,
            0,
            MarginMode::Cross,
            0,
            "liq",
        ),
        &[
            (reg, reg_acc.clone()),
            (charlie_m, system_account(5_000_000)),
            (CHARLIE, system_account(1_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    cu.row(
        "InitMargin V2 (Payer::Prepaid)",
        &[r_ch.compute_units_consumed],
    );
    let mut charlie_acc = find_acc(&r_ch.resulting_accounts, &charlie_m).clone();

    // 4. Deposits: Alice +1 SOL, Bob +500 USDC, Charlie +1000 USDC.
    let r_dep = mollusk.process_and_validate_instruction(
        &ix_deposit(
            reg, alice_m, ALICE, alice_sol, sol_vault, SOL_MARKET, ONE_BASE,
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (alice_sol, alice_sol_acc.clone()),
            (sol_vault, sol_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    cu.row(
        "Deposit (new spot market + SPL CPI)",
        &[r_dep.compute_units_consumed],
    );
    reg_acc = find_acc(&r_dep.resulting_accounts, &reg).clone();
    alice_acc = find_acc(&r_dep.resulting_accounts, &alice_m).clone();
    alice_sol_acc = find_acc(&r_dep.resulting_accounts, &alice_sol).clone();
    sol_vault_acc = find_acc(&r_dep.resulting_accounts, &sol_vault).clone();
    let _ = (&alice_sol_acc, &sol_vault_acc);

    let r_dep_b = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, bob_m, BOB, bob_usdc, usdc_vault, 0, 500 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (bob_m, bob_acc.clone()),
            (BOB, system_account(1_000_000_000)),
            (bob_usdc, bob_usdc_acc.clone()),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_dep_b.resulting_accounts, &reg).clone();
    bob_acc = find_acc(&r_dep_b.resulting_accounts, &bob_m).clone();
    bob_usdc_acc = find_acc(&r_dep_b.resulting_accounts, &bob_usdc).clone();
    usdc_vault_acc = find_acc(&r_dep_b.resulting_accounts, &usdc_vault).clone();
    let _ = &bob_usdc_acc;

    let r_dep_c = mollusk.process_and_validate_instruction(
        &ix_deposit(
            reg,
            charlie_m,
            CHARLIE,
            charlie_usdc,
            usdc_vault,
            0,
            1_000 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (charlie_m, charlie_acc.clone()),
            (CHARLIE, system_account(1_000_000_000)),
            (charlie_usdc, charlie_usdc_acc.clone()),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_dep_c.resulting_accounts, &reg).clone();
    charlie_acc = find_acc(&r_dep_c.resulting_accounts, &charlie_m).clone();
    charlie_usdc_acc = find_acc(&r_dep_c.resulting_accounts, &charlie_usdc).clone();
    usdc_vault_acc = find_acc(&r_dep_c.resulting_accounts, &usdc_vault).clone();
    let _ = &charlie_usdc_acc;

    // 5. Withdraw: Alice withdraws 80 USDC (leaving +20 USDC and +1 SOL).
    let r_wd = mollusk.process_and_validate_instruction(
        &ix_withdraw(reg, alice_m, ALICE, alice_usdc, usdc_vault, 0, 80 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (alice_usdc, alice_usdc_acc.clone()),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    cu.row(
        "Withdraw (cross-margin health + SPL CPI)",
        &[r_wd.compute_units_consumed],
    );
    reg_acc = find_acc(&r_wd.resulting_accounts, &reg).clone();
    alice_acc = find_acc(&r_wd.resulting_accounts, &alice_m).clone();
    alice_usdc_acc = find_acc(&r_wd.resulting_accounts, &alice_usdc).clone();
    usdc_vault_acc = find_acc(&r_wd.resulting_accounts, &usdc_vault).clone();

    // 6. Bilateral TradePerp: Alice long +2 SOL-PERP @ $100, Bob short -2 SOL-PERP @ $100.
    let r_tr = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            alice_m,
            bob_m,
            ALICE,
            BOB,
            SOL_MARKET,
            2 * ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc.clone()),
            (bob_m, bob_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    cu.row(
        "TradePerp (bilateral edit_pair + pre-grow)",
        &[r_tr.compute_units_consumed],
    );
    alice_acc = find_acc(&r_tr.resulting_accounts, &alice_m).clone();
    bob_acc = find_acc(&r_tr.resulting_accounts, &bob_m).clone();

    // 7. Oracle moves to $110 + funding +1 USDC/SOL -> Alice PnL = +18, Bob PnL = -18.
    let r_px = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            110 * ONE_USD,
            ONE_USD as i64,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_px.resulting_accounts, &reg).clone();

    // EXPLOIT CHECK: Healthy long (Alice) CANNOT be falsely drained as loser in SettlePnl!
    assert_rejected_custom(
        &mollusk,
        &ix_settle_pnl(reg, alice_m, bob_m, Some(KEEPER), SOL_MARKET, 10 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc.clone()),
            (bob_m, bob_acc.clone()),
            (KEEPER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::NothingToSettle as u32,
        0,
    );

    // Permissionless SettlePnl: Bob (loser, -18) -> Alice (winner, +18).
    let r_set = mollusk.process_and_validate_instruction(
        &ix_settle_pnl(reg, bob_m, alice_m, None, SOL_MARKET, 100 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (bob_m, bob_acc.clone()),
            (alice_m, alice_acc.clone()),
        ],
        &[Check::success()],
    );
    cu.row(
        "SettlePnl (permissionless mark-to-market)",
        &[r_set.compute_units_consumed],
    );
    bob_acc = find_acc(&r_set.resulting_accounts, &bob_m).clone();
    alice_acc = find_acc(&r_set.resulting_accounts, &alice_m).clone();
    let bob_v2 = open_verified::<MarginAccountV2>(&bob_acc.data).unwrap();
    assert_eq!(
        bob_v2
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (482 * ONE_USD) as i64
    );
    let alice_v2 = open_verified::<MarginAccountV2>(&alice_acc.data).unwrap();
    assert_eq!(
        alice_v2
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (38 * ONE_USD) as i64
    );

    // EXPLOIT CHECK: Healthy Alice CANNOT be liquidated!
    assert_rejected_custom(
        &mollusk,
        &ix_liquidate_perp(reg, alice_m, charlie_m, CHARLIE, SOL_MARKET, ONE_BASE),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc.clone()),
            (charlie_m, charlie_acc.clone()),
            (CHARLIE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::NotLiquidatable as u32,
        0,
    );

    // Alice borrows 58 USDC (net USDC = -20) and SOL crashes to $70 -> Alice underwater!
    let r_bor = mollusk.process_and_validate_instruction(
        &ix_withdraw(reg, alice_m, ALICE, alice_usdc, usdc_vault, 0, 58 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (alice_usdc, alice_usdc_acc.clone()),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_bor.resulting_accounts, &reg).clone();
    alice_acc = find_acc(&r_bor.resulting_accounts, &alice_m).clone();

    let r_crash = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            70 * ONE_USD,
            ONE_USD as i64,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_crash.resulting_accounts, &reg).clone();

    // EXPLOIT CHECK: Bankruptcy absorption (seize == 0) MUST fail while Alice has collateral/perps!
    assert_rejected_custom(
        &mollusk,
        &ix_liquidate_spot(reg, alice_m, charlie_m, CHARLIE, 0, 0, 20 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc.clone()),
            (charlie_m, charlie_acc.clone()),
            (CHARLIE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::CollateralRemaining as u32,
        0,
    );

    // 8. Liquidate::Perp: Charlie takes over Alice's 2 SOL-PERP!
    let alice_lamports_before_liq = alice_acc.lamports;
    let r_lp = mollusk.process_and_validate_instruction(
        &ix_liquidate_perp(reg, alice_m, charlie_m, CHARLIE, SOL_MARKET, 2 * ONE_BASE),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc.clone()),
            (charlie_m, charlie_acc.clone()),
            (CHARLIE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    cu.row(
        "Liquidate::Perp (takeover + edit_pair)",
        &[r_lp.compute_units_consumed],
    );
    alice_acc = find_acc(&r_lp.resulting_accounts, &alice_m).clone();
    charlie_acc = find_acc(&r_lp.resulting_accounts, &charlie_m).clone();
    // Third-party rent-siphoning check: Alice keeps 100% of her PDA lamports!
    assert_eq!(alice_acc.lamports, alice_lamports_before_liq);

    // 9. Liquidate::Spot: Charlie repays Alice's 20 USDC borrow & seizes SOL with 5% bonus!
    let r_ls = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(
            reg,
            alice_m,
            charlie_m,
            CHARLIE,
            0,
            SOL_MARKET,
            20 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc.clone()),
            (charlie_m, charlie_acc.clone()),
            (CHARLIE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    cu.row(
        "Liquidate::Spot (repay + seize w/ bonus)",
        &[r_ls.compute_units_consumed],
    );
    alice_acc = find_acc(&r_ls.resulting_accounts, &alice_m).clone();
    assert_eq!(alice_acc.lamports, alice_lamports_before_liq);
    let alice_after_ls = open_verified::<MarginAccountV2>(&alice_acc.data).unwrap();
    assert_eq!(alice_after_ls.liquidation_count(), 2);
    assert!(alice_after_ls
        .spots()
        .unwrap()
        .get(&QUOTE_MARKET_ID)
        .unwrap()
        .is_none());

    // 10. UpdateConfig: shorten label -> shrinks PDA and refunds rent to Alice!
    let alice_len_before_cfg = alice_acc.data.len();
    let r_cfg = mollusk.process_and_validate_instruction(
        &ix_update_config(reg, alice_m, ALICE, MarginMode::Cross, 2_000, true, "ok"),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    cu.row(
        "UpdateConfig (shrink label + rent refund)",
        &[r_cfg.compute_units_consumed],
    );
    let alice_after_cfg = find_acc(&r_cfg.resulting_accounts, &alice_m);
    assert!(alice_after_cfg.data.len() < alice_len_before_cfg);
    assert!(find_acc(&r_cfg.resulting_accounts, &ALICE).lamports > 1_000_000_000);

    // 11. Non-empty CloseMargin MUST fail (0x9013); fresh empty subaccount closes cleanly!
    assert_rejected_custom(
        &mollusk,
        &ix_close_margin(alice_m, ALICE, ALICE),
        &[
            (alice_m, alice_after_cfg.clone()),
            (ALICE, system_account(1_000_000_000)),
        ],
        MarginError::AccountNotEmpty as u32,
        0,
    );

    let (alice_sub1, _) = margin_pda(&reg, &ALICE, 1);
    let r_sub1 = mollusk.process_and_validate_instruction(
        &ix_init_margin(
            reg,
            alice_sub1,
            ALICE,
            Some(PAYER),
            1,
            MarginMode::Cross,
            0,
            "",
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_sub1, Account::default()),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let sub1_acc = find_acc(&r_sub1.resulting_accounts, &alice_sub1).clone();
    let r_close = mollusk.process_and_validate_instruction(
        &ix_close_margin(alice_sub1, ALICE, PAYER),
        &[
            (alice_sub1, sub1_acc),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
        ],
        &[Check::success()],
    );
    cu.row(
        "CloseMargin (tombstone + 100% rent drain)",
        &[r_close.compute_units_consumed],
    );
    let closed_sub1 = find_acc(&r_close.resulting_accounts, &alice_sub1);
    assert_eq!(closed_sub1.lamports, 0);

    println!("{}", cu.render_markdown());
}

#[test]
fn exploit_matrix_isolated_reduce_only_paused_bankruptcy_and_perp_only_liq() {
    let mollusk = setup_mollusk();
    let (reg, mut reg_acc, usdc_vault, mut usdc_vault_acc, sol_vault, _sol_vault_acc) =
        setup_registry_and_sol(&mollusk);

    // Add ETH market (market 2) @ $2,000 for cross-market isolation tests.
    let eth_vault = derive_ata_address(&reg, &ETH_MINT);
    let mut eth_up = vec![
        (reg, reg_acc.clone()),
        (ADMIN, system_account(1_000_000_000)),
        (PAYER, system_account(10_000_000_000)),
        (eth_vault, Account::default()),
        (ETH_MINT, spl_mint_account(&ADMIN, 100_000 * ONE_BASE, 6)),
    ];
    eth_up.extend(keyed_system_programs());
    let r_eth = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            ETH_MARKET,
            ETH_MINT,
            2_000 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            Some(eth_vault),
        ),
        &eth_up,
        &[Check::success()],
    );
    reg_acc = find_acc(&r_eth.resulting_accounts, &reg).clone();
    let eth_vault_acc = find_acc(&r_eth.resulting_accounts, &eth_vault).clone();

    // 1. Unauthorized admin UpsertMarket rejected.
    assert_rejected_atomically(
        &mollusk,
        &ix_upsert_market(
            reg,
            ATTACKER,
            SOL_MARKET,
            SOL_MINT,
            50 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ATTACKER, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );

    // 2. Anti-bad-debt weight gap violation rejected (0x9001): 9500 * 11000 = 104.5M > 10200 * 10000 = 102M.
    assert_rejected_custom(
        &mollusk,
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            100 * ONE_USD,
            0,
            9_000,
            9_500,
            10_500,
            10_200,
            1_000,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::InvalidMarketParams as u32,
        0,
    );

    // 3. Non-canonical PDA rejected on InitMargin.
    let sub0 = 0u16.to_le_bytes();
    let (bad_pda, _) = find_non_canonical_pda(
        &[MARGIN_SEED, reg.as_ref(), ALICE.as_ref(), &sub0],
        &PROGRAM,
    );
    assert_rejected_atomically(
        &mollusk,
        &ix_init_margin(
            reg,
            bad_pda,
            ALICE,
            Some(PAYER),
            0,
            MarginMode::Cross,
            0,
            "bad",
        ),
        &[
            (reg, reg_acc.clone()),
            (bad_pda, Account::default()),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ProgramError::InvalidSeeds,
        0,
    );

    // 4. Isolated mode (SOL only) blocks ETH deposit (0x900D) and ETH perp trade (0x900D).
    let (iso_m, _) = margin_pda(&reg, &ALICE, 10);
    let r_iso = mollusk.process_and_validate_instruction(
        &ix_init_margin(
            reg,
            iso_m,
            ALICE,
            Some(PAYER),
            10,
            MarginMode::Isolated {
                market: MarketId(SOL_MARKET),
            },
            2_500, // max 4x leverage
            "iso-sol",
        ),
        &[
            (reg, reg_acc.clone()),
            (iso_m, Account::default()),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let mut iso_acc = find_acc(&r_iso.resulting_accounts, &iso_m).clone();

    let alice_eth = derive_ata_address(&ALICE, &ETH_MINT);
    let alice_eth_acc = spl_token_account(&ETH_MINT, &ALICE, 5 * ONE_BASE);
    assert_rejected_custom(
        &mollusk,
        &ix_deposit(
            reg, iso_m, ALICE, alice_eth, eth_vault, ETH_MARKET, ONE_BASE,
        ),
        &[
            (reg, reg_acc.clone()),
            (iso_m, iso_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (alice_eth, alice_eth_acc),
            (eth_vault, eth_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        MarginError::IsolatedModeViolation as u32,
        0,
    );

    // Deposit $25 USDC into Alice's isolated SOL account and $500 USDC into Bob's Cross account.
    let alice_usdc = derive_ata_address(&ALICE, &USDC_MINT);
    let bob_usdc = derive_ata_address(&BOB, &USDC_MINT);
    let alice_usdc_acc = spl_token_account(&USDC_MINT, &ALICE, 100 * ONE_USD);
    let bob_usdc_acc = spl_token_account(&USDC_MINT, &BOB, 1_000 * ONE_USD);

    let alice_deposit_res = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, iso_m, ALICE, alice_usdc, usdc_vault, 0, 25 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (iso_m, iso_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (alice_usdc, alice_usdc_acc.clone()),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&alice_deposit_res.resulting_accounts, &reg).clone();
    iso_acc = find_acc(&alice_deposit_res.resulting_accounts, &iso_m).clone();
    usdc_vault_acc = find_acc(&alice_deposit_res.resulting_accounts, &usdc_vault).clone();

    let (bob_m, _) = margin_pda(&reg, &BOB, 0);
    let r_bm = mollusk.process_and_validate_instruction(
        &ix_init_margin(reg, bob_m, BOB, Some(PAYER), 0, MarginMode::Cross, 0, "bob"),
        &[
            (reg, reg_acc.clone()),
            (bob_m, Account::default()),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let mut bob_acc = find_acc(&r_bm.resulting_accounts, &bob_m).clone();
    let bob_deposit_res = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, bob_m, BOB, bob_usdc, usdc_vault, 0, 500 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (bob_m, bob_acc.clone()),
            (BOB, system_account(1_000_000_000)),
            (bob_usdc, bob_usdc_acc),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&bob_deposit_res.resulting_accounts, &reg).clone();
    bob_acc = find_acc(&bob_deposit_res.resulting_accounts, &bob_m).clone();
    usdc_vault_acc = find_acc(&bob_deposit_res.resulting_accounts, &usdc_vault).clone();

    // 5. Self-trade duplicate account rejected!
    assert_rejected_atomically(
        &mollusk,
        &ix_trade_perp(
            reg,
            bob_m,
            bob_m,
            BOB,
            BOB,
            SOL_MARKET,
            ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (bob_m, bob_acc.clone()),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        Error::from(ErrorKind::DuplicateAccount).into(),
        0,
    );

    // 6. Out-of-band perp price ($120 vs $100 oracle) rejected (0x900E)!
    assert_rejected_custom(
        &mollusk,
        &ix_trade_perp(
            reg,
            iso_m,
            bob_m,
            ALICE,
            BOB,
            SOL_MARKET,
            ONE_BASE,
            120 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (iso_m, iso_acc.clone()),
            (bob_m, bob_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::PriceOutOfBand as u32,
        0,
    );

    // 7. Leverage cap check (iso_m has $25 equity & 2,500 bps = 4x max -> 1.1 SOL @ $100 = $110 exceeds 4x -> 0x900B!).
    assert_rejected_custom(
        &mollusk,
        &ix_trade_perp(
            reg,
            iso_m,
            bob_m,
            ALICE,
            BOB,
            SOL_MARKET,
            1_100_000,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (iso_m, iso_acc.clone()),
            (bob_m, bob_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::LeverageCapExceeded as u32,
        0,
    );

    // Open valid 1.0 SOL-PERP @ $100 on iso_m ($25 equity / $100 notional = 25% == 2,500 bps!).
    let r_open = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            iso_m,
            bob_m,
            ALICE,
            BOB,
            SOL_MARKET,
            ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (iso_m, iso_acc.clone()),
            (bob_m, bob_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    iso_acc = find_acc(&r_open.resulting_accounts, &iso_m).clone();
    bob_acc = find_acc(&r_open.resulting_accounts, &bob_m).clone();

    // 8. Enable reduce_only -> Withdraw and increasing TradePerp both rejected (0x900C)!
    let r_ro = mollusk.process_and_validate_instruction(
        &ix_update_config(
            reg,
            iso_m,
            ALICE,
            MarginMode::Isolated {
                market: MarketId(SOL_MARKET),
            },
            2_500,
            true,
            "iso-ro",
        ),
        &[
            (reg, reg_acc.clone()),
            (iso_m, iso_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    iso_acc = find_acc(&r_ro.resulting_accounts, &iso_m).clone();

    assert_rejected_custom(
        &mollusk,
        &ix_withdraw(reg, iso_m, ALICE, alice_usdc, usdc_vault, 0, ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (iso_m, iso_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (alice_usdc, alice_usdc_acc),
            (usdc_vault, usdc_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        MarginError::ReduceOnlyViolation as u32,
        0,
    );
    assert_rejected_custom(
        &mollusk,
        &ix_trade_perp(
            reg,
            iso_m,
            bob_m,
            ALICE,
            BOB,
            SOL_MARKET,
            100_000,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (iso_m, iso_acc.clone()),
            (bob_m, bob_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::ReduceOnlyViolation as u32,
        0,
    );

    // 9. Paused market blocks TradePerp (0x9005)!
    let r_pause = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            100 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP | FLAG_PAUSED,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let paused_reg = find_acc(&r_pause.resulting_accounts, &reg).clone();
    assert_rejected_custom(
        &mollusk,
        &ix_trade_perp(
            reg,
            bob_m,
            iso_m,
            BOB,
            ALICE,
            SOL_MARKET,
            100_000,
            100 * ONE_USD,
        ),
        &[
            (reg, paused_reg),
            (bob_m, bob_acc.clone()),
            (iso_m, iso_acc.clone()),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::MarketPaused as u32,
        0,
    );

    // 10. Perp-only underwater liquidation: SOL drops to $80 -> iso_m has +$25 spot, -$20 PnL, $8 maint -> maint_health = -$3 < 0!
    let r_drop = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            80 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_drop.resulting_accounts, &reg).clone();

    // Self-liquidation duplicate account rejected!
    assert_rejected_atomically(
        &mollusk,
        &ix_liquidate_perp(reg, iso_m, iso_m, ALICE, SOL_MARKET, ONE_BASE),
        &[
            (reg, reg_acc.clone()),
            (iso_m, iso_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        Error::from(ErrorKind::DuplicateAccount).into(),
        0,
    );

    // Bob liquidates Alice's 1.0 SOL-PERP at $80 - 5% = $76 -> Alice's maint_health recovers to +$1!
    let r_pliq = mollusk.process_and_validate_instruction(
        &ix_liquidate_perp(reg, iso_m, bob_m, BOB, SOL_MARKET, ONE_BASE),
        &[
            (reg, reg_acc.clone()),
            (iso_m, iso_acc.clone()),
            (bob_m, bob_acc.clone()),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    iso_acc = find_acc(&r_pliq.resulting_accounts, &iso_m).clone();
    bob_acc = find_acc(&r_pliq.resulting_accounts, &bob_m).clone();
    let iso_v2 = open_verified::<MarginAccountV2>(&iso_acc.data).unwrap();
    let iso_perp = iso_v2
        .perps()
        .unwrap()
        .get(&MarketId(SOL_MARKET))
        .unwrap()
        .unwrap();
    assert_eq!(iso_perp.base_size, 0);
    assert_eq!(iso_perp.quote_entry_e6, -(24 * ONE_USD as i64));

    // 11. Bankruptcy absorption (seize == 0) via real collateral crash:
    // bk_m deposits 1 SOL ($100), borrows $60 USDC -> SOL crashes to $20 -> Bob seizes all 1 SOL
    // via Liquidate::Spot(USDC, SOL), leaving bk_m with 0 positive collateral and negative USDC debt
    // -> Bob absorbs remaining bad debt via Liquidate::Spot(USDC, USDC)!
    let r_sol100 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            100 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_sol100.resulting_accounts, &reg).clone();

    let (bk_m, _) = margin_pda(&reg, &ALICE, 20);
    let r_bk_init = mollusk.process_and_validate_instruction(
        &ix_init_margin(
            reg,
            bk_m,
            ALICE,
            Some(PAYER),
            20,
            MarginMode::Cross,
            0,
            "bk",
        ),
        &[
            (reg, reg_acc.clone()),
            (bk_m, Account::default()),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let mut bk_acc = find_acc(&r_bk_init.resulting_accounts, &bk_m).clone();

    let alice_sol = derive_ata_address(&ALICE, &SOL_MINT);
    let r_bk_dep = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, bk_m, ALICE, alice_sol, sol_vault, SOL_MARKET, ONE_BASE),
        &[
            (reg, reg_acc.clone()),
            (bk_m, bk_acc),
            (ALICE, system_account(1_000_000_000)),
            (
                alice_sol,
                spl_token_account(&SOL_MINT, &ALICE, 5 * ONE_BASE),
            ),
            (sol_vault, spl_token_account(&SOL_MINT, &reg, 0)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_bk_dep.resulting_accounts, &reg).clone();
    bk_acc = find_acc(&r_bk_dep.resulting_accounts, &bk_m).clone();

    // Borrow $60 USDC against 1 SOL ($100, init_val = $80 -> init_health = +$20 >= 0).
    let r_bk_bor = mollusk.process_and_validate_instruction(
        &ix_withdraw(reg, bk_m, ALICE, alice_usdc, usdc_vault, 0, 60 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (bk_m, bk_acc),
            (ALICE, system_account(1_000_000_000)),
            (alice_usdc, spl_token_account(&USDC_MINT, &ALICE, 0)),
            (
                usdc_vault,
                spl_token_account(&USDC_MINT, &reg, 600 * ONE_USD),
            ),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_bk_bor.resulting_accounts, &reg).clone();
    bk_acc = find_acc(&r_bk_bor.resulting_accounts, &bk_m).clone();

    // Crash SOL to $20 -> bk_m has 1 SOL ($20) vs -$60 USDC debt (bankrupt by -$40).
    let r_sol20 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            20 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_sol20.resulting_accounts, &reg).clone();

    // Seize all 1 SOL collateral first via Liquidate::Spot(USDC, SOL).
    let r_bk_seize = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(reg, bk_m, bob_m, BOB, 0, SOL_MARKET, 60 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (bk_m, bk_acc),
            (bob_m, bob_acc),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    bk_acc = find_acc(&r_bk_seize.resulting_accounts, &bk_m).clone();
    bob_acc = find_acc(&r_bk_seize.resulting_accounts, &bob_m).clone();

    // Now bk_m has ONLY negative USDC spot (~-40.95 USDC), 0 other collateral, 0 perps -> bankruptcy absorption SUCCEEDS!
    let r_bk_abs = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(reg, bk_m, bob_m, BOB, 0, 0, 100 * ONE_USD),
        &[
            (reg, reg_acc),
            (bk_m, bk_acc),
            (bob_m, bob_acc),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let bk_final =
        open_verified::<MarginAccountV2>(&find_acc(&r_bk_abs.resulting_accounts, &bk_m).data)
            .unwrap();
    assert!(bk_final.spots().unwrap().is_empty().unwrap());
    assert!(bk_final.perps().unwrap().is_empty().unwrap());
}

#[test]
fn security_regressions_phantom_pnl_perp_params_off_oracle_immutability_repay_and_prepaid_upgrade()
{
    let mollusk = setup_mollusk();
    let (reg, mut reg_acc, usdc_vault, mut usdc_vault_acc, _sol_vault, _sol_vault_acc) =
        setup_registry_and_sol(&mollusk);

    // 1. UpsertMarket rejects 0%-margin infinite-leverage perp (maint_asset == 10_000) and perp gap violation.
    assert_rejected_custom(
        &mollusk,
        &ix_upsert_market(
            reg,
            ADMIN,
            9,
            Pubkey::default(),
            100 * ONE_USD,
            0,
            10_000,
            10_000,
            10_000,
            10_000,
            0,
            FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::InvalidMarketParams as u32,
        0,
    );
    assert_rejected_custom(
        &mollusk,
        &ix_upsert_market(
            reg,
            ADMIN,
            9,
            Pubkey::default(),
            100 * ONE_USD,
            0,
            9_000,
            9_500,
            11_000,
            10_500,
            600, // 9500 + 600 = 10_100 > 10_000!
            FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::InvalidMarketParams as u32,
        0,
    );

    // 2. UpsertMarket rejects FLAG_SPOT removal at net_balance == 0 AND rejects FLAG_PERP removal!
    assert_rejected_custom(
        &mollusk,
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            100 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_PERP, // attempting to strip FLAG_SPOT while net_balance == 0!
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::MarketImmutable as u32,
        0,
    );
    assert_rejected_custom(
        &mollusk,
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            100 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT, // attempting to strip FLAG_PERP!
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::MarketImmutable as u32,
        0,
    );

    // 3. Dual-subaccount Mango-v3 phantom perp PnL vault drain attack (BOTH Withdraw & SettlePnl blocked!):
    let (bob_m, _) = margin_pda(&reg, &BOB, 0);
    let (sub_a, _) = margin_pda(&reg, &ATTACKER, 0);
    let (sub_b, _) = margin_pda(&reg, &ATTACKER, 1);

    let init_v2 = |m: Pubkey, owner: Pubkey, sub: u16, reg_a: &Account| -> Account {
        let r = mollusk.process_and_validate_instruction(
            &ix_init_margin(reg, m, owner, Some(PAYER), sub, MarginMode::Cross, 0, ""),
            &[
                (reg, reg_a.clone()),
                (m, Account::default()),
                (owner, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        find_acc(&r.resulting_accounts, &m).clone()
    };
    let mut bob_acc = init_v2(bob_m, BOB, 0, &reg_acc);
    let mut sub_a_acc = init_v2(sub_a, ATTACKER, 0, &reg_acc);
    let mut sub_b_acc = init_v2(sub_b, ATTACKER, 1, &reg_acc);

    let bob_usdc = derive_ata_address(&BOB, &USDC_MINT);
    let atk_usdc = derive_ata_address(&ATTACKER, &USDC_MINT);
    let mut atk_usdc_acc = spl_token_account(&USDC_MINT, &ATTACKER, 200 * ONE_USD);

    for (m_key, m_acc, owner, ata, ata_acc, amt) in [
        (
            bob_m,
            &mut bob_acc,
            BOB,
            bob_usdc,
            spl_token_account(&USDC_MINT, &BOB, 1_000 * ONE_USD),
            500 * ONE_USD,
        ),
        (
            sub_a,
            &mut sub_a_acc,
            ATTACKER,
            atk_usdc,
            atk_usdc_acc.clone(),
            25 * ONE_USD,
        ),
        (
            sub_b,
            &mut sub_b_acc,
            ATTACKER,
            atk_usdc,
            spl_token_account(&USDC_MINT, &ATTACKER, 175 * ONE_USD),
            25 * ONE_USD,
        ),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(reg, m_key, owner, ata, usdc_vault, 0, amt),
            &[
                (reg, reg_acc.clone()),
                (m_key, m_acc.clone()),
                (owner, system_account(1_000_000_000)),
                (ata, ata_acc),
                (usdc_vault, usdc_vault_acc.clone()),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        *m_acc = find_acc(&r.resulting_accounts, &m_key).clone();
        usdc_vault_acc = find_acc(&r.resulting_accounts, &usdc_vault).clone();
        if owner == ATTACKER {
            atk_usdc_acc = find_acc(&r.resulting_accounts, &atk_usdc).clone();
        }
    }

    // Attacker trades +1 SOL-PERP on Sub A vs -1 SOL-PERP on Sub B @ $100, then SOL pumps to $200!
    let r_wash = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            sub_a,
            sub_b,
            ATTACKER,
            ATTACKER,
            SOL_MARKET,
            ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (sub_a, sub_a_acc),
            (sub_b, sub_b_acc),
            (ATTACKER, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    sub_a_acc = find_acc(&r_wash.resulting_accounts, &sub_a).clone();
    sub_b_acc = find_acc(&r_wash.resulting_accounts, &sub_b).clone();

    let r_pump = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            200 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_pump.resulting_accounts, &reg).clone();

    // Attack A: Sub A has +$100 unsettled perp PnL & $25 USDC, init_req = $40 -> init_health = 25 + 0 - 40 = -15 < 0!
    // Trying to withdraw even $1 USDC from the vault MUST FAIL (0x900A, 0 inner ix)!
    assert_rejected_custom(
        &mollusk,
        &ix_withdraw(reg, sub_a, ATTACKER, atk_usdc, usdc_vault, 0, ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (sub_a, sub_a_acc.clone()),
            (ATTACKER, system_account(1_000_000_000)),
            (atk_usdc, atk_usdc_acc.clone()),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        MarginError::UnhealthyAccount as u32,
        0,
    );

    // Attack B: SettlePnl(Sub B -> Sub A, max = $100) is CAPPED at Sub B's maintenance-weighted
    // spot backing (`eval_spot_maint_e6` = $25 USDC; 0 unbacked USDC borrows minted!).
    let r_cap_settle = mollusk.process_and_validate_instruction(
        &ix_settle_pnl(reg, sub_b, sub_a, None, SOL_MARKET, 100 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (sub_b, sub_b_acc),
            (sub_a, sub_a_acc),
        ],
        &[Check::success()],
    );
    sub_b_acc = find_acc(&r_cap_settle.resulting_accounts, &sub_b).clone();
    sub_a_acc = find_acc(&r_cap_settle.resulting_accounts, &sub_a).clone();
    let sub_a_view = open_verified::<MarginAccountV2>(&sub_a_acc.data).unwrap();
    let sub_b_view = open_verified::<MarginAccountV2>(&sub_b_acc.data).unwrap();
    assert_eq!(
        sub_a_view
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (50 * ONE_USD) as i64
    );
    assert!(sub_b_view
        .spots()
        .unwrap()
        .get(&QUOTE_MARKET_ID)
        .unwrap()
        .is_none());

    // Subsequent SettlePnl on bankrupt Sub B (`spot_maint == 0`) MUST FAIL (0x9010)!
    assert_rejected_custom(
        &mollusk,
        &ix_settle_pnl(reg, sub_b, sub_a, Some(KEEPER), SOL_MARKET, 100 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (sub_b, sub_b_acc),
            (sub_a, sub_a_acc),
            (KEEPER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::NothingToSettle as u32,
        0,
    );

    // 4. Risk-reducing TradePerp at -5% off-oracle blocked when it pushes equity < 0!
    let r_100 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            100 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_100.resulting_accounts, &reg).clone();

    let (alice_m, _) = margin_pda(&reg, &ALICE, 42);
    let mut alice_acc = init_v2(alice_m, ALICE, 42, &reg_acc);
    let alice_usdc = derive_ata_address(&ALICE, &USDC_MINT);
    let r_ad = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, alice_m, ALICE, alice_usdc, usdc_vault, 0, 21 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (ALICE, system_account(1_000_000_000)),
            (
                alice_usdc,
                spl_token_account(&USDC_MINT, &ALICE, 100 * ONE_USD),
            ),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_ad.resulting_accounts, &reg).clone();
    alice_acc = find_acc(&r_ad.resulting_accounts, &alice_m).clone();
    usdc_vault_acc = find_acc(&r_ad.resulting_accounts, &usdc_vault).clone();

    let r_at = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            alice_m,
            bob_m,
            ALICE,
            BOB,
            SOL_MARKET,
            ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (bob_m, bob_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    alice_acc = find_acc(&r_at.resulting_accounts, &alice_m).clone();
    bob_acc = find_acc(&r_at.resulting_accounts, &bob_m).clone();

    let r_81 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            81 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_81.resulting_accounts, &reg).clone();

    // Closing Alice's +1 SOL-PERP at -5% off-oracle ($77) would push equity from +$2 to -$2 (< 0): REJECTED (0x900A, 0 inner ix)!
    assert_rejected_custom(
        &mollusk,
        &ix_trade_perp(
            reg,
            bob_m,
            alice_m,
            BOB,
            ALICE,
            SOL_MARKET,
            ONE_BASE,
            77 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (bob_m, bob_acc.clone()),
            (alice_m, alice_acc.clone()),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::UnhealthyAccount as u32,
        0,
    );

    // Closing at oracle ($81) keeps equity == +$2 >= 0 and improves init & maint health: SUCCEEDS!
    let _ = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            bob_m,
            alice_m,
            BOB,
            ALICE,
            SOL_MARKET,
            ONE_BASE,
            81 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (bob_m, bob_acc),
            (alice_m, alice_acc),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );

    // 5. Deposit repaying an exact spot borrow back to 0 deletes SpotPos and refunds 10 B rent post-CPI!
    let (repay_m, _) = margin_pda(&reg, &CHARLIE, 55);
    let mut repay_acc = init_v2(repay_m, CHARLIE, 55, &reg_acc);
    let ch_sol = derive_ata_address(&CHARLIE, &SOL_MINT);
    let ch_usdc = derive_ata_address(&CHARLIE, &USDC_MINT);
    let sol_vault = derive_ata_address(&reg, &SOL_MINT);
    let r_cs = mollusk.process_and_validate_instruction(
        &ix_deposit(
            reg,
            repay_m,
            CHARLIE,
            ch_sol,
            sol_vault,
            SOL_MARKET,
            2 * ONE_BASE,
        ),
        &[
            (reg, reg_acc.clone()),
            (repay_m, repay_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_sol, spl_token_account(&SOL_MINT, &CHARLIE, 5 * ONE_BASE)),
            (sol_vault, spl_token_account(&SOL_MINT, &reg, 0)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_cs.resulting_accounts, &reg).clone();
    repay_acc = find_acc(&r_cs.resulting_accounts, &repay_m).clone();

    let r_cb = mollusk.process_and_validate_instruction(
        &ix_withdraw(reg, repay_m, CHARLIE, ch_usdc, usdc_vault, 0, 10 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (repay_m, repay_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_usdc, spl_token_account(&USDC_MINT, &CHARLIE, 0)),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_cb.resulting_accounts, &reg).clone();
    repay_acc = find_acc(&r_cb.resulting_accounts, &repay_m).clone();
    let ch_usdc_acc = find_acc(&r_cb.resulting_accounts, &ch_usdc).clone();
    usdc_vault_acc = find_acc(&r_cb.resulting_accounts, &usdc_vault).clone();
    let len_with_borrow = repay_acc.data.len();

    let r_cr = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, repay_m, CHARLIE, ch_usdc, usdc_vault, 0, 10 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (repay_m, repay_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_usdc, ch_usdc_acc),
            (usdc_vault, usdc_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    let repaid_acc = find_acc(&r_cr.resulting_accounts, &repay_m);
    assert_eq!(repaid_acc.data.len(), len_with_borrow - 10);
    assert!(find_acc(&r_cr.resulting_accounts, &CHARLIE).lamports > 1_000_000_000);
    let repaid_v2 = open_verified::<MarginAccountV2>(&repaid_acc.data).unwrap();
    assert!(repaid_v2
        .spots()
        .unwrap()
        .get(&QUOTE_MARKET_ID)
        .unwrap()
        .is_none());

    // 6. UpgradeV1ToV2: 1-account Payer::Prepaid upgrade succeeds (0 System CPIs) and re-upgrade is rejected!
    let (v1_pda, _) = margin_pda(&reg, &CHARLIE, 99);
    let r_v1 = mollusk.process_and_validate_instruction(
        &ix_init_margin_v1(reg, v1_pda, CHARLIE, 99, 0, "prepaid-v1", None),
        &[
            (reg, reg_acc),
            (v1_pda, Account::default()),
            (CHARLIE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let mut v1_prepaid = find_acc(&r_v1.resulting_accounts, &v1_pda).clone();
    v1_prepaid.lamports += 200_000; // Pre-fund rent delta for +8 B
    let r_prepaid_upg = mollusk.process_and_validate_instruction(
        &ix_upgrade_v1_to_v2(v1_pda, None),
        &[(v1_pda, v1_prepaid)],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    let v2_after_upg = find_acc(&r_prepaid_upg.resulting_accounts, &v1_pda).clone();
    assert_eq!(
        open_verified::<MarginAccountV2>(&v2_after_upg.data)
            .unwrap()
            .label()
            .unwrap(),
        "prepaid-v1"
    );
    // Re-upgrading an already-V2 account MUST be rejected with ErrorKind::Discriminator!
    assert_rejected_atomically(
        &mollusk,
        &ix_upgrade_v1_to_v2(v1_pda, None),
        &[(v1_pda, v2_after_upg)],
        Error::from(ErrorKind::Discriminator).into(),
        0,
    );

    // 7. Duplicate spot mint across two MarketIds rejected (0x9001).
    let (
        fresh_reg,
        mut fresh_reg_acc,
        fresh_usdc_vault,
        mut fresh_usdc_vault_acc,
        fresh_sol_vault,
        fresh_sol_vault_acc,
    ) = setup_registry_and_sol(&mollusk);
    let mut dup_accs = vec![
        (fresh_reg, fresh_reg_acc.clone()),
        (ADMIN, system_account(1_000_000_000)),
        (PAYER, system_account(10_000_000_000)),
        (fresh_sol_vault, fresh_sol_vault_acc),
        (SOL_MINT, spl_mint_account(&ADMIN, 1_000_000 * ONE_BASE, 6)),
    ];
    dup_accs.extend(keyed_system_programs());
    assert_rejected_custom(
        &mollusk,
        &ix_upsert_market(
            fresh_reg,
            ADMIN,
            7, // new MarketId attempting to reuse SOL_MINT!
            SOL_MINT,
            100 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            Some(fresh_sol_vault),
        ),
        &dup_accs,
        MarginError::InvalidMarketParams as u32,
        0,
    );

    // 8. Zero-quote perp fill (base = 1, price = 500_000) rejected (0x9008).
    let r_half = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            fresh_reg,
            ADMIN,
            8,
            Pubkey::default(),
            500_000,
            0,
            5_000,
            5_000,
            15_000,
            15_000,
            0,
            FLAG_PERP,
            None,
        ),
        &[
            (fresh_reg, fresh_reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    fresh_reg_acc = find_acc(&r_half.resulting_accounts, &fresh_reg).clone();

    let (cx_a, _) = margin_pda(&fresh_reg, &ALICE, 88);
    let (cx_b, _) = margin_pda(&fresh_reg, &BOB, 88);
    let mut cx_a_acc = find_acc(
        &mollusk
            .process_and_validate_instruction(
                &ix_init_margin(
                    fresh_reg,
                    cx_a,
                    ALICE,
                    Some(PAYER),
                    88,
                    MarginMode::Cross,
                    6_000,
                    "",
                ),
                &[
                    (fresh_reg, fresh_reg_acc.clone()),
                    (cx_a, Account::default()),
                    (ALICE, system_account(1_000_000_000)),
                    (PAYER, system_account(10_000_000_000)),
                    mollusk_svm::program::keyed_account_for_system_program(),
                ],
                &[Check::success()],
            )
            .resulting_accounts,
        &cx_a,
    )
    .clone();
    let mut cx_b_acc = find_acc(
        &mollusk
            .process_and_validate_instruction(
                &ix_init_margin(
                    fresh_reg,
                    cx_b,
                    BOB,
                    Some(PAYER),
                    88,
                    MarginMode::Cross,
                    0,
                    "",
                ),
                &[
                    (fresh_reg, fresh_reg_acc.clone()),
                    (cx_b, Account::default()),
                    (BOB, system_account(1_000_000_000)),
                    (PAYER, system_account(10_000_000_000)),
                    mollusk_svm::program::keyed_account_for_system_program(),
                ],
                &[Check::success()],
            )
            .resulting_accounts,
        &cx_b,
    )
    .clone();

    for (m_key, m_acc, owner, amt) in [
        (cx_a, &mut cx_a_acc, ALICE, 2u64),
        (cx_b, &mut cx_b_acc, BOB, 1_000u64),
    ] {
        let ata = derive_ata_address(&owner, &USDC_MINT);
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(fresh_reg, m_key, owner, ata, fresh_usdc_vault, 0, amt),
            &[
                (fresh_reg, fresh_reg_acc.clone()),
                (m_key, m_acc.clone()),
                (owner, system_account(1_000_000_000)),
                (ata, spl_token_account(&USDC_MINT, &owner, 10_000)),
                (fresh_usdc_vault, fresh_usdc_vault_acc.clone()),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        fresh_reg_acc = find_acc(&r.resulting_accounts, &fresh_reg).clone();
        *m_acc = find_acc(&r.resulting_accounts, &m_key).clone();
        fresh_usdc_vault_acc = find_acc(&r.resulting_accounts, &fresh_usdc_vault).clone();
    }

    assert_rejected_custom(
        &mollusk,
        &ix_trade_perp(fresh_reg, cx_a, cx_b, ALICE, BOB, 8, 1, 500_000),
        &[
            (fresh_reg, fresh_reg_acc.clone()),
            (cx_a, cx_a_acc.clone()),
            (cx_b, cx_b_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::ZeroAmount as u32,
        0,
    );

    // 9. Healthy leverage-cap-compliant account (price = 1_500_000, weights = 5_000,
    // cap = 6_000, quote = 2, long base = 2, entry = -3) CANNOT use risk-reducing exemption to breach cap!
    let r_m9 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            fresh_reg,
            ADMIN,
            9,
            Pubkey::default(),
            1_500_000,
            0,
            5_000,
            5_000,
            15_000,
            15_000,
            0,
            FLAG_PERP,
            None,
        ),
        &[
            (fresh_reg, fresh_reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    fresh_reg_acc = find_acc(&r_m9.resulting_accounts, &fresh_reg).clone();

    let r_open_cap = mollusk.process_and_validate_instruction(
        &ix_trade_perp(fresh_reg, cx_a, cx_b, ALICE, BOB, 9, 2, 1_500_000),
        &[
            (fresh_reg, fresh_reg_acc.clone()),
            (cx_a, cx_a_acc),
            (cx_b, cx_b_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    cx_a_acc = find_acc(&r_open_cap.resulting_accounts, &cx_a).clone();
    cx_b_acc = find_acc(&r_open_cap.resulting_accounts, &cx_b).clone();

    // Selling 1 unit at mark (1_500_000) floors quote credit to 1 -> equity = 1, notional = 2 (50% < 60% cap):
    // MUST BE REJECTED with LeverageCapExceeded (0x900B, 0 inner ix)!
    assert_rejected_custom(
        &mollusk,
        &ix_trade_perp(fresh_reg, cx_b, cx_a, BOB, ALICE, 9, 1, 1_500_000),
        &[
            (fresh_reg, fresh_reg_acc),
            (cx_b, cx_b_acc),
            (cx_a, cx_a_acc),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::LeverageCapExceeded as u32,
        0,
    );
}

#[test]
fn thirty_concurrent_positions_in_one_pda() {
    let mollusk = setup_mollusk();
    let (reg, mut reg_acc, usdc_vault, mut usdc_vault_acc, _sol_vault, _sol_vault_acc) =
        setup_registry_and_sol(&mollusk);

    // List 15 spot markets (0..=14) and 15 perp-enabled markets (1..=15) in MarketRegistry.
    let mut spot_mints: Vec<(u16, Pubkey, Pubkey, Account)> = Vec::new();
    for m_id in 2u16..=15u16 {
        let flags = if m_id <= 14 {
            FLAG_SPOT | FLAG_PERP
        } else {
            FLAG_PERP
        };
        let mint = if (flags & FLAG_SPOT) != 0 {
            let mut bytes = [0xB0u8; 32];
            bytes[31] = m_id as u8;
            Pubkey::new_from_array(bytes)
        } else {
            Pubkey::default()
        };
        let vault_ata = derive_ata_address(&reg, &mint);
        let mut accs = vec![
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
        ];
        if (flags & FLAG_SPOT) != 0 {
            accs.extend([
                (vault_ata, Account::default()),
                (mint, spl_mint_account(&ADMIN, 1_000_000 * ONE_BASE, 6)),
            ]);
            accs.extend(keyed_system_programs());
        } else {
            accs.push(mollusk_svm::program::keyed_account_for_system_program());
        }
        let r = mollusk.process_and_validate_instruction(
            &ix_upsert_market(
                reg,
                ADMIN,
                m_id,
                mint,
                10 * ONE_USD,
                0,
                8_000,
                9_000,
                12_000,
                11_000,
                500,
                flags,
                if (flags & FLAG_SPOT) != 0 {
                    Some(vault_ata)
                } else {
                    None
                },
            ),
            &accs,
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        if (flags & FLAG_SPOT) != 0 {
            spot_mints.push((
                m_id,
                mint,
                vault_ata,
                find_acc(&r.resulting_accounts, &vault_ata).clone(),
            ));
        }
    }
    let reg_view = open_verified::<MarketRegistry>(&reg_acc.data).unwrap();
    assert_eq!(reg_view.markets().unwrap().len().unwrap(), 16);

    // Initialize Alice & Bob V2 accounts.
    let (alice_m, _) = margin_pda(&reg, &ALICE, 30);
    let (bob_m, _) = margin_pda(&reg, &BOB, 30);
    let mut alice_acc = find_acc(
        &mollusk
            .process_and_validate_instruction(
                &ix_init_margin(
                    reg,
                    alice_m,
                    ALICE,
                    Some(PAYER),
                    30,
                    MarginMode::Cross,
                    0,
                    "",
                ),
                &[
                    (reg, reg_acc.clone()),
                    (alice_m, Account::default()),
                    (ALICE, system_account(1_000_000_000)),
                    (PAYER, system_account(10_000_000_000)),
                    mollusk_svm::program::keyed_account_for_system_program(),
                ],
                &[Check::success()],
            )
            .resulting_accounts,
        &alice_m,
    )
    .clone();
    let mut bob_acc = find_acc(
        &mollusk
            .process_and_validate_instruction(
                &ix_init_margin(reg, bob_m, BOB, Some(PAYER), 30, MarginMode::Cross, 0, ""),
                &[
                    (reg, reg_acc.clone()),
                    (bob_m, Account::default()),
                    (BOB, system_account(1_000_000_000)),
                    (PAYER, system_account(10_000_000_000)),
                    mollusk_svm::program::keyed_account_for_system_program(),
                ],
                &[Check::success()],
            )
            .resulting_accounts,
        &bob_m,
    )
    .clone();

    // Deposit USDC (market 0) to both Alice & Bob, SOL (market 1) + markets 2..=14 (15 spot positions total on Alice!).
    let alice_usdc = derive_ata_address(&ALICE, &USDC_MINT);
    let bob_usdc = derive_ata_address(&BOB, &USDC_MINT);
    for (m_acc, owner, owner_ata, target) in [
        (&mut alice_acc, ALICE, alice_usdc, alice_m),
        (&mut bob_acc, BOB, bob_usdc, bob_m),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(
                reg,
                target,
                owner,
                owner_ata,
                usdc_vault,
                0,
                5_000 * ONE_USD,
            ),
            &[
                (reg, reg_acc.clone()),
                (target, m_acc.clone()),
                (owner, system_account(1_000_000_000)),
                (
                    owner_ata,
                    spl_token_account(&USDC_MINT, &owner, 10_000 * ONE_USD),
                ),
                (usdc_vault, usdc_vault_acc.clone()),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        *m_acc = find_acc(&r.resulting_accounts, &target).clone();
        usdc_vault_acc = find_acc(&r.resulting_accounts, &usdc_vault).clone();
    }

    // Deposit SOL (market 1) on Alice.
    let alice_sol = derive_ata_address(&ALICE, &SOL_MINT);
    let sol_vault = derive_ata_address(&reg, &SOL_MINT);
    let sol_deposit_res = mollusk.process_and_validate_instruction(
        &ix_deposit(
            reg, alice_m, ALICE, alice_sol, sol_vault, SOL_MARKET, ONE_BASE,
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (
                alice_sol,
                spl_token_account(&SOL_MINT, &ALICE, 10 * ONE_BASE),
            ),
            (sol_vault, spl_token_account(&SOL_MINT, &reg, 0)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&sol_deposit_res.resulting_accounts, &reg).clone();
    alice_acc = find_acc(&sol_deposit_res.resulting_accounts, &alice_m).clone();

    for (m_id, mint, vault_ata, vault_acc) in spot_mints {
        let alice_ata = derive_ata_address(&ALICE, &mint);
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(reg, alice_m, ALICE, alice_ata, vault_ata, m_id, ONE_BASE),
            &[
                (reg, reg_acc.clone()),
                (alice_m, alice_acc.clone()),
                (ALICE, system_account(1_000_000_000)),
                (alice_ata, spl_token_account(&mint, &ALICE, 10 * ONE_BASE)),
                (vault_ata, vault_acc),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        alice_acc = find_acc(&r.resulting_accounts, &alice_m).clone();
    }

    // Open 15 concurrent perp positions (markets 1..=15) on Alice vs Bob!
    let mut last_cu = 0u64;
    for m_id in 1u16..=15u16 {
        let px = if m_id == 1 {
            100 * ONE_USD
        } else {
            10 * ONE_USD
        };
        let r = mollusk.process_and_validate_instruction(
            &ix_trade_perp(reg, alice_m, bob_m, ALICE, BOB, m_id, ONE_BASE, px),
            &[
                (reg, reg_acc.clone()),
                (alice_m, alice_acc.clone()),
                (bob_m, bob_acc.clone()),
                (ALICE, system_account(1_000_000_000)),
                (BOB, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        alice_acc = find_acc(&r.resulting_accounts, &alice_m).clone();
        bob_acc = find_acc(&r.resulting_accounts, &bob_m).clone();
        last_cu = r.compute_units_consumed;
    }

    let final_v2 = open_verified::<MarginAccountV2>(&alice_acc.data).unwrap();
    assert_eq!(final_v2.spots().unwrap().len().unwrap(), 15);
    assert_eq!(final_v2.perps().unwrap().len().unwrap(), 15);
    assert_eq!(alice_acc.data.len(), 647);
    println!(
        "30 concurrent positions (15 spot + 15 perp) in 1 PDA: {} B, 30th-position TradePerp CU = {}",
        alice_acc.data.len(),
        last_cu
    );
}

#[test]
fn exploits_and_flat_perp_self_settle() {
    let mollusk = setup_mollusk();
    let (reg, mut reg_acc, usdc_vault, mut usdc_vault_acc, _sol_vault, _sol_vault_acc) =
        setup_registry_and_sol(&mollusk);

    let init_v2 = |m: Pubkey, owner: Pubkey, sub: u16, reg_a: &Account| -> Account {
        let r = mollusk.process_and_validate_instruction(
            &ix_init_margin(reg, m, owner, Some(PAYER), sub, MarginMode::Cross, 0, ""),
            &[
                (reg, reg_a.clone()),
                (m, Account::default()),
                (owner, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        find_acc(&r.resulting_accounts, &m).clone()
    };

    // 1. Delta-neutral straddle (Sub A / Sub B / Sub C) cannot print
    // unbacked Liquidate::Perp bonus when Sub A is bankrupt (equity <= 0 -> bonus == 0)!
    let (sub_a, _) = margin_pda(&reg, &ATTACKER, 0);
    let (sub_b, _) = margin_pda(&reg, &ATTACKER, 1);
    let (sub_c, _) = margin_pda(&reg, &ATTACKER, 2);
    let mut sub_a_acc = init_v2(sub_a, ATTACKER, 0, &reg_acc);
    let mut sub_b_acc = init_v2(sub_b, ATTACKER, 1, &reg_acc);
    let mut sub_c_acc = init_v2(sub_c, ATTACKER, 2, &reg_acc);

    let atk_usdc = derive_ata_address(&ATTACKER, &USDC_MINT);
    for (m_key, m_acc, amt) in [
        (sub_a, &mut sub_a_acc, 25 * ONE_USD),
        (sub_b, &mut sub_b_acc, 25 * ONE_USD),
        (sub_c, &mut sub_c_acc, 200 * ONE_USD),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(reg, m_key, ATTACKER, atk_usdc, usdc_vault, 0, amt),
            &[
                (reg, reg_acc.clone()),
                (m_key, m_acc.clone()),
                (ATTACKER, system_account(1_000_000_000)),
                (
                    atk_usdc,
                    spl_token_account(&USDC_MINT, &ATTACKER, 1_000 * ONE_USD),
                ),
                (usdc_vault, usdc_vault_acc.clone()),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        *m_acc = find_acc(&r.resulting_accounts, &m_key).clone();
        usdc_vault_acc = find_acc(&r.resulting_accounts, &usdc_vault).clone();
    }

    // Sub A long +1 SOL vs Sub B short -1 SOL @ $100, then SOL crashes to $60 (Sub A equity = 25 - 40 = -15 <= 0!).
    let r_straddle = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            sub_a,
            sub_b,
            ATTACKER,
            ATTACKER,
            SOL_MARKET,
            ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (sub_a, sub_a_acc),
            (sub_b, sub_b_acc),
            (ATTACKER, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    sub_a_acc = find_acc(&r_straddle.resulting_accounts, &sub_a).clone();

    let r_sol60 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            60 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_sol60.resulting_accounts, &reg).clone();

    // Sub C liquidates bankrupt Sub A's 1 SOL-PERP -> bonus MUST be capped at $0 (Sub C entry == -$60, NOT -$57)!
    let r_liq_bk = mollusk.process_and_validate_instruction(
        &ix_liquidate_perp(reg, sub_a, sub_c, ATTACKER, SOL_MARKET, ONE_BASE),
        &[
            (reg, reg_acc.clone()),
            (sub_a, sub_a_acc),
            (sub_c, sub_c_acc),
            (ATTACKER, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let sub_a_after =
        open_verified::<MarginAccountV2>(&find_acc(&r_liq_bk.resulting_accounts, &sub_a).data)
            .unwrap();
    let sub_c_after =
        open_verified::<MarginAccountV2>(&find_acc(&r_liq_bk.resulting_accounts, &sub_c).data)
            .unwrap();
    assert_eq!(
        sub_a_after
            .perps()
            .unwrap()
            .get(&MarketId(SOL_MARKET))
            .unwrap()
            .unwrap()
            .quote_entry_e6,
        -(40 * ONE_USD as i64)
    );
    assert_eq!(
        sub_c_after
            .perps()
            .unwrap()
            .get(&MarketId(SOL_MARKET))
            .unwrap()
            .unwrap()
            .quote_entry_e6,
        -(60 * ONE_USD as i64)
    );

    // 2. 0%-weight spot token ($100 nominal, 0 maint weight)
    // CANNOT back SettlePnl (0x9010) AND CANNOT mask off-oracle risk-reducing TradePerp bleed (0x900A)!
    let junk_mint = Pubkey::new_from_array([0xA9; 32]);
    let junk_vault = derive_ata_address(&reg, &junk_mint);
    let mut junk_up = vec![
        (reg, reg_acc.clone()),
        (ADMIN, system_account(1_000_000_000)),
        (PAYER, system_account(10_000_000_000)),
        (junk_vault, Account::default()),
        (junk_mint, spl_mint_account(&ADMIN, 1_000_000 * ONE_BASE, 6)),
    ];
    junk_up.extend(keyed_system_programs());
    let r_junk = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            3,
            junk_mint,
            100 * ONE_USD,
            0,
            0, // 0% init weight
            0, // 0% maint weight
            12_000,
            11_000,
            0,
            FLAG_SPOT,
            Some(junk_vault),
        ),
        &junk_up,
        &[Check::success()],
    );
    reg_acc = find_acc(&r_junk.resulting_accounts, &reg).clone();
    let junk_vault_acc = find_acc(&r_junk.resulting_accounts, &junk_vault).clone();

    let r_sol100 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            100 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_sol100.resulting_accounts, &reg).clone();

    let (z_loser, _) = margin_pda(&reg, &ALICE, 70);
    let (z_win, _) = margin_pda(&reg, &BOB, 70);
    let mut z_loser_acc = init_v2(z_loser, ALICE, 70, &reg_acc);
    let mut z_win_acc = init_v2(z_win, BOB, 70, &reg_acc);
    let alice_usdc = derive_ata_address(&ALICE, &USDC_MINT);
    let alice_junk = derive_ata_address(&ALICE, &junk_mint);
    let bob_usdc = derive_ata_address(&BOB, &USDC_MINT);

    // Alice deposits $20 USDC + 1 JUNK ($100 nominal, 0% weight); Bob deposits $200 USDC.
    let loser_usdc_deposit_res = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, z_loser, ALICE, alice_usdc, usdc_vault, 0, 20 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (z_loser, z_loser_acc),
            (ALICE, system_account(1_000_000_000)),
            (
                alice_usdc,
                spl_token_account(&USDC_MINT, &ALICE, 100 * ONE_USD),
            ),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&loser_usdc_deposit_res.resulting_accounts, &reg).clone();
    z_loser_acc = find_acc(&loser_usdc_deposit_res.resulting_accounts, &z_loser).clone();
    usdc_vault_acc = find_acc(&loser_usdc_deposit_res.resulting_accounts, &usdc_vault).clone();

    let r_dj = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, z_loser, ALICE, alice_junk, junk_vault, 3, ONE_BASE),
        &[
            (reg, reg_acc.clone()),
            (z_loser, z_loser_acc),
            (ALICE, system_account(1_000_000_000)),
            (alice_junk, spl_token_account(&junk_mint, &ALICE, ONE_BASE)),
            (junk_vault, junk_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_dj.resulting_accounts, &reg).clone();
    z_loser_acc = find_acc(&r_dj.resulting_accounts, &z_loser).clone();

    let winner_usdc_deposit_res = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, z_win, BOB, bob_usdc, usdc_vault, 0, 200 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (z_win, z_win_acc),
            (BOB, system_account(1_000_000_000)),
            (bob_usdc, spl_token_account(&USDC_MINT, &BOB, 500 * ONE_USD)),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&winner_usdc_deposit_res.resulting_accounts, &reg).clone();
    z_win_acc = find_acc(&winner_usdc_deposit_res.resulting_accounts, &z_win).clone();
    usdc_vault_acc = find_acc(&winner_usdc_deposit_res.resulting_accounts, &usdc_vault).clone();

    // Open +1 SOL-PERP on Alice vs -1 on Bob @ $100, then crash SOL to $78 ->
    // Alice has +$20 USDC, 1 JUNK ($100 nominal, $0 maint), perp PnL = -$22, maint_req = $7.80 ->
    // maint_health = 20 - 22 - 7.80 = -9.80 < 0, while nominal equity = +$98 > 0!
    let r_zt = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            z_loser,
            z_win,
            ALICE,
            BOB,
            SOL_MARKET,
            ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (z_loser, z_loser_acc),
            (z_win, z_win_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    z_loser_acc = find_acc(&r_zt.resulting_accounts, &z_loser).clone();
    z_win_acc = find_acc(&r_zt.resulting_accounts, &z_win).clone();

    let r_sol78 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            78 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_sol78.resulting_accounts, &reg).clone();

    // Closing at -5% off-oracle ($75) bleeds $3 -> new_maint = 20 - 25 = -5 < 0 & equity drops 98 -> 95!
    // MUST BE REJECTED (0x900A, 0 inner ix) even though JUNK keeps nominal equity = +$95 > 0!
    assert_rejected_custom(
        &mollusk,
        &ix_trade_perp(
            reg,
            z_win,
            z_loser,
            BOB,
            ALICE,
            SOL_MARKET,
            ONE_BASE,
            75 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (z_win, z_win_acc.clone()),
            (z_loser, z_loser_acc.clone()),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::UnhealthyAccount as u32,
        0,
    );

    // SettlePnl settles ONLY $20 USDC (`eval_spot_maint_e6`), NOT $22!
    // 0%-weight JUNK contributes $0 backing!
    let r_zset = mollusk.process_and_validate_instruction(
        &ix_settle_pnl(reg, z_loser, z_win, None, SOL_MARKET, 100 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (z_loser, z_loser_acc),
            (z_win, z_win_acc),
        ],
        &[Check::success()],
    );
    z_loser_acc = find_acc(&r_zset.resulting_accounts, &z_loser).clone();
    z_win_acc = find_acc(&r_zset.resulting_accounts, &z_win).clone();
    let zl_after = open_verified::<MarginAccountV2>(&z_loser_acc.data).unwrap();
    assert!(zl_after
        .spots()
        .unwrap()
        .get(&QUOTE_MARKET_ID)
        .unwrap()
        .is_none()); // 0 USDC borrowed against 0%-weight JUNK!
                     // Second SettlePnl fails with NothingToSettle (0x9010) despite $100 nominal JUNK!
    assert_rejected_custom(
        &mollusk,
        &ix_settle_pnl(reg, z_loser, z_win, None, SOL_MARKET, 100 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (z_loser, z_loser_acc),
            (z_win, z_win_acc),
        ],
        MarginError::NothingToSettle as u32,
        0,
    );

    // 3. UpsertMarket rejects excessive single-tick funding jump (|diff| > price_e6)!
    assert_rejected_custom(
        &mollusk,
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            78 * ONE_USD,
            (78 * ONE_USD + 1) as i64,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::InvalidMarketParams as u32,
        0,
    );

    // 4. 1.5 SOL funding tick (+1 micro-USDC/SOL) -> long gets -2, short gets +1 ->
    // round-trip flatten -> pairwise SettlePnl settles 1 -> long still has flat perp (-1 dust) ->
    // owner-signed SettlePnl flat-perp self-settle clears it -> Withdraw -> CloseMargin SUCCEEDS!
    let (f_long, _) = margin_pda(&reg, &ALICE, 71);
    let (f_short, _) = margin_pda(&reg, &BOB, 71);
    let mut f_long_acc = init_v2(f_long, ALICE, 71, &reg_acc);
    let mut f_short_acc = init_v2(f_short, BOB, 71, &reg_acc);
    for (m_key, m_acc, owner, ata) in [
        (f_long, &mut f_long_acc, ALICE, alice_usdc),
        (f_short, &mut f_short_acc, BOB, bob_usdc),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(reg, m_key, owner, ata, usdc_vault, 0, 100 * ONE_USD),
            &[
                (reg, reg_acc.clone()),
                (m_key, m_acc.clone()),
                (owner, system_account(1_000_000_000)),
                (ata, spl_token_account(&USDC_MINT, &owner, 500 * ONE_USD)),
                (usdc_vault, usdc_vault_acc.clone()),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        *m_acc = find_acc(&r.resulting_accounts, &m_key).clone();
        usdc_vault_acc = find_acc(&r.resulting_accounts, &usdc_vault).clone();
    }
    // Open 1.5 SOL @ $78
    let funding_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            f_long,
            f_short,
            ALICE,
            BOB,
            SOL_MARKET,
            1_500_000,
            78 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (f_long, f_long_acc),
            (f_short, f_short_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    f_long_acc = find_acc(&funding_open_res.resulting_accounts, &f_long).clone();
    f_short_acc = find_acc(&funding_open_res.resulting_accounts, &f_short).clone();

    // Tick cum_funding by +1 micro-USDC/SOL: long delta = floor(-1.5) = -2, short delta = floor(+1.5) = +1!
    let r_tick = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            78 * ONE_USD,
            1,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_tick.resulting_accounts, &reg).clone();

    // Round-trip flatten 1.5 SOL @ $78 -> long has (0, -2), short has (0, +1).
    let funding_close_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            f_short,
            f_long,
            BOB,
            ALICE,
            SOL_MARKET,
            1_500_000,
            78 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (f_short, f_short_acc),
            (f_long, f_long_acc),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    f_long_acc = find_acc(&funding_close_res.resulting_accounts, &f_long).clone();
    f_short_acc = find_acc(&funding_close_res.resulting_accounts, &f_short).clone();

    // Pairwise SettlePnl settles 1 micro-USDC -> short is now clean, long still has unmatchable (0, -1)!
    let r_fp = mollusk.process_and_validate_instruction(
        &ix_settle_pnl(reg, f_long, f_short, None, SOL_MARKET, 100),
        &[
            (reg, reg_acc.clone()),
            (f_long, f_long_acc),
            (f_short, f_short_acc),
        ],
        &[Check::success()],
    );
    f_long_acc = find_acc(&r_fp.resulting_accounts, &f_long).clone();
    f_short_acc = find_acc(&r_fp.resulting_accounts, &f_short).clone();

    // Owner-signed flat-perp self-settle clears the unmatchable -1 micro-USDC dust!
    let r_self = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(reg, f_long, ALICE, usdc_vault, SOL_MARKET, 0, None),
        &[
            (reg, reg_acc.clone()),
            (f_long, f_long_acc),
            (ALICE, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    reg_acc = find_acc(&r_self.resulting_accounts, &reg).clone();
    f_long_acc = find_acc(&r_self.resulting_accounts, &f_long).clone();
    let fl_v2 = open_verified::<MarginAccountV2>(&f_long_acc.data).unwrap();
    assert!(fl_v2.perps().unwrap().is_empty().unwrap());
    let rem_usdc = fl_v2
        .spots()
        .unwrap()
        .get(&QUOTE_MARKET_ID)
        .unwrap()
        .unwrap()
        .balance as u64;
    assert_eq!(rem_usdc, 100 * ONE_USD - 2);

    // Withdraw remaining USDC and close f_long cleanly via CloseMargin!
    let r_fwd = mollusk.process_and_validate_instruction(
        &ix_withdraw(reg, f_long, ALICE, alice_usdc, usdc_vault, 0, rem_usdc),
        &[
            (reg, reg_acc.clone()),
            (f_long, f_long_acc),
            (ALICE, system_account(1_000_000_000)),
            (alice_usdc, spl_token_account(&USDC_MINT, &ALICE, 0)),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_fwd.resulting_accounts, &reg).clone();
    f_long_acc = find_acc(&r_fwd.resulting_accounts, &f_long).clone();
    usdc_vault_acc = find_acc(&r_fwd.resulting_accounts, &usdc_vault).clone();

    let r_fcl = mollusk.process_and_validate_instruction(
        &ix_close_margin(f_long, ALICE, PAYER),
        &[
            (f_long, f_long_acc),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
        ],
        &[Check::success()],
    );
    assert_eq!(find_acc(&r_fcl.resulting_accounts, &f_long).lamports, 0);

    // 5. Organic ETH ($1,670, maint_asset_w = 9_000, liq_bonus = 500) / USDC dust liquidation:
    // Borrower deposits 1 micro-ETH @ $2,000, borrows 1,580 micro-USDC -> ETH drops to $1,670 ->
    // maint = 1,503 - 1,580 = -77 < 0; raw_seize = 0, yet 100% debt repay clears BOTH to 0!
    let eth_vault = derive_ata_address(&reg, &ETH_MINT);
    let mut eth_up = vec![
        (reg, reg_acc.clone()),
        (ADMIN, system_account(1_000_000_000)),
        (PAYER, system_account(10_000_000_000)),
        (eth_vault, Account::default()),
        (ETH_MINT, spl_mint_account(&ADMIN, 100_000 * ONE_BASE, 6)),
    ];
    eth_up.extend(keyed_system_programs());
    let r_eth = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            ETH_MARKET,
            ETH_MINT,
            2_000 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            Some(eth_vault),
        ),
        &eth_up,
        &[Check::success()],
    );
    reg_acc = find_acc(&r_eth.resulting_accounts, &reg).clone();
    let eth_vault_acc = find_acc(&r_eth.resulting_accounts, &eth_vault).clone();

    let (dust_m, _) = margin_pda(&reg, &CHARLIE, 72);
    let mut dust_acc = init_v2(dust_m, CHARLIE, 72, &reg_acc);
    let ch_eth = derive_ata_address(&CHARLIE, &ETH_MINT);
    let ch_usdc = derive_ata_address(&CHARLIE, &USDC_MINT);
    let r_de = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, dust_m, CHARLIE, ch_eth, eth_vault, ETH_MARKET, 1),
        &[
            (reg, reg_acc.clone()),
            (dust_m, dust_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_eth, spl_token_account(&ETH_MINT, &CHARLIE, 10)),
            (eth_vault, eth_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_de.resulting_accounts, &reg).clone();
    dust_acc = find_acc(&r_de.resulting_accounts, &dust_m).clone();

    let r_db = mollusk.process_and_validate_instruction(
        &ix_withdraw(reg, dust_m, CHARLIE, ch_usdc, usdc_vault, 0, 1_580),
        &[
            (reg, reg_acc.clone()),
            (dust_m, dust_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_usdc, spl_token_account(&USDC_MINT, &CHARLIE, 0)),
            (usdc_vault, usdc_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_db.resulting_accounts, &reg).clone();
    dust_acc = find_acc(&r_db.resulting_accounts, &dust_m).clone();

    // ETH drops to $1,670 -> dust_m is underwater and Liquidate::Spot(USDC, ETH) clears both to 0!
    let r_eth1670 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            ETH_MARKET,
            ETH_MINT,
            1_670 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_eth1670.resulting_accounts, &reg).clone();

    let r_dliq = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(reg, dust_m, f_short, BOB, 0, ETH_MARKET, 10_000),
        &[
            (reg, reg_acc),
            (dust_m, dust_acc),
            (f_short, f_short_acc),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let dust_final =
        open_verified::<MarginAccountV2>(&find_acc(&r_dliq.resulting_accounts, &dust_m).data)
            .unwrap();
    assert!(dust_final
        .spots()
        .unwrap()
        .get(&MarketId(ETH_MARKET))
        .unwrap()
        .is_none());
    assert_eq!(
        dust_final
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        11 // fair repay_for_one = 1,591 micro-USDC -> -1,580 + 1,591 = +11 micro-USDC!
    );
    assert!(dust_final.perps().unwrap().is_empty().unwrap());

    // 6. Regressions on `ix_settle_flat_perp`:
    //    (a) `min_payout` slippage guard blocks front-run surplus drain (`InsufficientVaultLiquidity`)
    //        and leaves `perps[SOL_MARKET]` intact!
    //    (b) Positive flat-perp write-off (`paid < claim`) enforces `check_healthy_with_cap`,
    //        blocking BOTH `LeverageCapExceeded` (0x900B) AND `UnhealthyAccount` (0x900A)!
    let (reg_b, mut reg_b_acc, usdc_vb, mut usdc_vb_acc, sol_vb, mut sol_vb_acc) =
        setup_registry_and_sol(&mollusk);
    let init_b = |m: Pubkey, owner: Pubkey, sub: u16, cap: u16, reg_a: &Account| -> Account {
        let r = mollusk.process_and_validate_instruction(
            &ix_init_margin(
                reg_b,
                m,
                owner,
                Some(PAYER),
                sub,
                MarginMode::Cross,
                cap,
                "",
            ),
            &[
                (reg_b, reg_a.clone()),
                (m, Account::default()),
                (owner, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        find_acc(&r.resulting_accounts, &m).clone()
    };
    let (win_m, _) = margin_pda(&reg_b, &ALICE, 80);
    let (lose_m, _) = margin_pda(&reg_b, &BOB, 80);
    // Alice has 60% leverage cap (6_000 bps):
    let mut win_acc = init_b(win_m, ALICE, 80, 6_000, &reg_b_acc);
    let mut lose_acc = init_b(lose_m, BOB, 80, 0, &reg_b_acc);

    // Alice deposits 1 SOL ($100, init = $80); Bob deposits $200 USDC.
    let alice_sol = derive_ata_address(&ALICE, &SOL_MINT);
    let r_w_sol = mollusk.process_and_validate_instruction(
        &ix_deposit(reg_b, win_m, ALICE, alice_sol, sol_vb, SOL_MARKET, ONE_BASE),
        &[
            (reg_b, reg_b_acc.clone()),
            (win_m, win_acc),
            (ALICE, system_account(1_000_000_000)),
            (
                alice_sol,
                spl_token_account(&SOL_MINT, &ALICE, 5 * ONE_BASE),
            ),
            (sol_vb, sol_vb_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_b_acc = find_acc(&r_w_sol.resulting_accounts, &reg_b).clone();
    win_acc = find_acc(&r_w_sol.resulting_accounts, &win_m).clone();
    sol_vb_acc = find_acc(&r_w_sol.resulting_accounts, &sol_vb).clone();
    let _ = &sol_vb_acc;

    let r_l_usdc = mollusk.process_and_validate_instruction(
        &ix_deposit(reg_b, lose_m, BOB, bob_usdc, usdc_vb, 0, 200 * ONE_USD),
        &[
            (reg_b, reg_b_acc.clone()),
            (lose_m, lose_acc),
            (BOB, system_account(1_000_000_000)),
            (bob_usdc, spl_token_account(&USDC_MINT, &BOB, 500 * ONE_USD)),
            (usdc_vb, usdc_vb_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_b_acc = find_acc(&r_l_usdc.resulting_accounts, &reg_b).clone();
    lose_acc = find_acc(&r_l_usdc.resulting_accounts, &lose_m).clone();
    usdc_vb_acc = find_acc(&r_l_usdc.resulting_accounts, &usdc_vb).clone();

    // Alice opens +1 SOL-PERP vs Bob @ $100, SOL rallies to $110, Alice closes @ $110 ->
    // Alice now holds flat positive perp `base = 0, quote_entry = +$10`!
    let flat_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg_b,
            win_m,
            lose_m,
            ALICE,
            BOB,
            SOL_MARKET,
            ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg_b, reg_b_acc.clone()),
            (win_m, win_acc),
            (lose_m, lose_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    win_acc = find_acc(&flat_open_res.resulting_accounts, &win_m).clone();
    lose_acc = find_acc(&flat_open_res.resulting_accounts, &lose_m).clone();

    let r_s110 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg_b,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            110 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg_b, reg_b_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_b_acc = find_acc(&r_s110.resulting_accounts, &reg_b).clone();

    let flat_close_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg_b,
            lose_m,
            win_m,
            BOB,
            ALICE,
            SOL_MARKET,
            ONE_BASE,
            110 * ONE_USD,
        ),
        &[
            (reg_b, reg_b_acc.clone()),
            (lose_m, lose_acc),
            (win_m, win_acc),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    win_acc = find_acc(&flat_close_res.resulting_accounts, &win_m).clone();

    // (a) Vault surplus == 0 < claim ($10): calling flat-perp self-settle with `min_payout = $10`
    // MUST FAIL with `InsufficientVaultLiquidity` (0x9009, 0 inner ix), keeping +$10 perp intact!
    assert_rejected_custom(
        &mollusk,
        &ix_settle_flat_perp(reg_b, win_m, ALICE, usdc_vb, SOL_MARKET, 10 * ONE_USD, None),
        &[
            (reg_b, reg_b_acc.clone()),
            (win_m, win_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (usdc_vb, usdc_vb_acc.clone()),
        ],
        MarginError::InsufficientVaultLiquidity as u32,
        0,
    );

    // Alice borrows $70 USDC against her 1 SOL @ $110 (init = 88 - 70 = +18 >= 0,
    // equity = 110 - 70 + 10 = 50, notional = 70 -> 50/70 = 71.4% >= 60% cap!).
    let r_wbor = mollusk.process_and_validate_instruction(
        &ix_withdraw(reg_b, win_m, ALICE, alice_usdc, usdc_vb, 0, 70 * ONE_USD),
        &[
            (reg_b, reg_b_acc.clone()),
            (win_m, win_acc),
            (ALICE, system_account(1_000_000_000)),
            (alice_usdc, spl_token_account(&USDC_MINT, &ALICE, 0)),
            (usdc_vb, usdc_vb_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_b_acc = find_acc(&r_wbor.resulting_accounts, &reg_b).clone();
    win_acc = find_acc(&r_wbor.resulting_accounts, &win_m).clone();
    usdc_vb_acc = find_acc(&r_wbor.resulting_accounts, &usdc_vb).clone();

    // (b1) Writing off +$10 flat perp (`surplus == 0, min_payout = 0`) drops equity 50 -> 40
    // (40/70 = 57.1% < 60% cap!) -> REJECTED with `LeverageCapExceeded` (0x900B, 0 inner ix)!
    assert_rejected_custom(
        &mollusk,
        &ix_settle_flat_perp(reg_b, win_m, ALICE, usdc_vb, SOL_MARKET, 0, None),
        &[
            (reg_b, reg_b_acc.clone()),
            (win_m, win_acc.clone()),
            (ALICE, system_account(1_000_000_000)),
            (usdc_vb, usdc_vb_acc.clone()),
        ],
        MarginError::LeverageCapExceeded as u32,
        0,
    );

    // (b2) SOL drops to $80 -> Alice has 1 SOL ($80, init = $64, maint = $72), -$70 USDC debt,
    // +$10 flat perp (maint = +$12 solvent, init = -6 < 0): writing off +$10 MUST BE REJECTED
    // with `UnhealthyAccount` (0x900A, 0 inner ix) so Alice cannot drop maint toward bad debt!
    let r_s80 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg_b,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            80 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg_b, reg_b_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_b_acc = find_acc(&r_s80.resulting_accounts, &reg_b).clone();

    assert_rejected_custom(
        &mollusk,
        &ix_settle_flat_perp(reg_b, win_m, ALICE, usdc_vb, SOL_MARKET, 0, None),
        &[
            (reg_b, reg_b_acc),
            (win_m, win_acc),
            (ALICE, system_account(1_000_000_000)),
            (usdc_vb, usdc_vb_acc),
        ],
        MarginError::UnhealthyAccount as u32,
        0,
    );
}

#[test]
fn flat_perp_shield_and_fair_spot_conversion_regressions() {
    let mollusk = setup_mollusk();
    let (reg, mut reg_acc, usdc_vault, mut usdc_vault_acc, sol_vault, mut sol_vault_acc) =
        setup_registry_and_sol(&mollusk);

    // List ETH (market 2 @ $2,000) and ZERO_W (market 3 @ $1.00/atom = 1e12, 0% weight, 20% bonus).
    let eth_vault = derive_ata_address(&reg, &ETH_MINT);
    let zero_w_mint = Pubkey::new_from_array([0xAA; 32]);
    let zero_w_vault = derive_ata_address(&reg, &zero_w_mint);
    for (mid, mint, vault, px, iw, mw, bonus, flags) in [
        (
            ETH_MARKET,
            ETH_MINT,
            eth_vault,
            2_000 * ONE_USD,
            8_000u16,
            9_000u16,
            500u16,
            FLAG_SPOT | FLAG_PERP,
        ),
        (
            3u16,
            zero_w_mint,
            zero_w_vault,
            1_000_000_000_000u64, // $1.00 per single atom
            0u16,
            0u16,
            2_000u16,
            FLAG_SPOT,
        ),
    ] {
        let mut up = vec![
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            (vault, Account::default()),
            (mint, spl_mint_account(&ADMIN, 1_000_000 * ONE_BASE, 6)),
        ];
        up.extend(keyed_system_programs());
        let r = mollusk.process_and_validate_instruction(
            &ix_upsert_market(
                reg,
                ADMIN,
                mid,
                mint,
                px,
                0,
                iw,
                mw,
                12_000,
                11_000,
                bonus,
                flags,
                Some(vault),
            ),
            &up,
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
    }
    let mut eth_vault_acc = spl_token_account(&ETH_MINT, &reg, 0);
    let mut zero_w_vault_acc = spl_token_account(&zero_w_mint, &reg, 0);

    let init_v2 = |m: Pubkey, owner: Pubkey, sub: u16, reg_a: &Account| -> Account {
        let r = mollusk.process_and_validate_instruction(
            &ix_init_margin(reg, m, owner, Some(PAYER), sub, MarginMode::Cross, 0, ""),
            &[
                (reg, reg_a.clone()),
                (m, Account::default()),
                (owner, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        find_acc(&r.resulting_accounts, &m).clone()
    };

    // 1. Unbacked flat positive perp (+$3,200 SOL-PERP) does NOT shield
    // underwater spot borrow (6 ETH @ $850 vs -$6,400 USDC) from Liquidate::Spot AND does NOT
    // poison-pill Liquidate::Spot bankruptcy absorption after all 6 ETH is seized!
    let (sh_m, _) = margin_pda(&reg, &ALICE, 90);
    let (liq_m, _) = margin_pda(&reg, &BOB, 90);
    let mut sh_acc = init_v2(sh_m, ALICE, 90, &reg_acc);
    let mut liq_acc = init_v2(liq_m, BOB, 90, &reg_acc);

    let alice_eth = derive_ata_address(&ALICE, &ETH_MINT);
    let alice_usdc = derive_ata_address(&ALICE, &USDC_MINT);
    let bob_usdc = derive_ata_address(&BOB, &USDC_MINT);
    let bob_sol = derive_ata_address(&BOB, &SOL_MINT);

    // Alice deposits 6 ETH ($12,000), Bob deposits $10,000 USDC + 100 SOL.
    let r_ae = mollusk.process_and_validate_instruction(
        &ix_deposit(
            reg,
            sh_m,
            ALICE,
            alice_eth,
            eth_vault,
            ETH_MARKET,
            6 * ONE_BASE,
        ),
        &[
            (reg, reg_acc.clone()),
            (sh_m, sh_acc),
            (ALICE, system_account(1_000_000_000)),
            (
                alice_eth,
                spl_token_account(&ETH_MINT, &ALICE, 20 * ONE_BASE),
            ),
            (eth_vault, eth_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_ae.resulting_accounts, &reg).clone();
    sh_acc = find_acc(&r_ae.resulting_accounts, &sh_m).clone();
    eth_vault_acc = find_acc(&r_ae.resulting_accounts, &eth_vault).clone();

    let r_bu = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, liq_m, BOB, bob_usdc, usdc_vault, 0, 10_000 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (liq_m, liq_acc),
            (BOB, system_account(1_000_000_000)),
            (
                bob_usdc,
                spl_token_account(&USDC_MINT, &BOB, 50_000 * ONE_USD),
            ),
            (usdc_vault, usdc_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_bu.resulting_accounts, &reg).clone();
    liq_acc = find_acc(&r_bu.resulting_accounts, &liq_m).clone();
    usdc_vault_acc = find_acc(&r_bu.resulting_accounts, &usdc_vault).clone();

    let r_bs = mollusk.process_and_validate_instruction(
        &ix_deposit(
            reg,
            liq_m,
            BOB,
            bob_sol,
            sol_vault,
            SOL_MARKET,
            100 * ONE_BASE,
        ),
        &[
            (reg, reg_acc.clone()),
            (liq_m, liq_acc),
            (BOB, system_account(1_000_000_000)),
            (bob_sol, spl_token_account(&SOL_MINT, &BOB, 200 * ONE_BASE)),
            (sol_vault, sol_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_bs.resulting_accounts, &reg).clone();
    liq_acc = find_acc(&r_bs.resulting_accounts, &liq_m).clone();
    sol_vault_acc = find_acc(&r_bs.resulting_accounts, &sol_vault).clone();

    // Alice borrows $6,400 USDC against 6 ETH ($12,000, init = $9,600).
    let r_ab = mollusk.process_and_validate_instruction(
        &ix_withdraw(reg, sh_m, ALICE, alice_usdc, usdc_vault, 0, 6_400 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (sh_m, sh_acc),
            (ALICE, system_account(1_000_000_000)),
            (alice_usdc, spl_token_account(&USDC_MINT, &ALICE, 0)),
            (usdc_vault, usdc_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_ab.resulting_accounts, &reg).clone();
    sh_acc = find_acc(&r_ab.resulting_accounts, &sh_m).clone();
    usdc_vault_acc = find_acc(&r_ab.resulting_accounts, &usdc_vault).clone();

    // Alice opens +32 SOL-PERP vs Bob @ $100, SOL rallies to $200, Alice closes @ $200 ->
    // Alice holds unsettled flat positive perp `+$3,200`!
    let shield_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            sh_m,
            liq_m,
            ALICE,
            BOB,
            SOL_MARKET,
            32 * ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (sh_m, sh_acc),
            (liq_m, liq_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    sh_acc = find_acc(&shield_open_res.resulting_accounts, &sh_m).clone();
    liq_acc = find_acc(&shield_open_res.resulting_accounts, &liq_m).clone();

    let r_s200 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            200 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_s200.resulting_accounts, &reg).clone();

    let shield_close_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            liq_m,
            sh_m,
            BOB,
            ALICE,
            SOL_MARKET,
            32 * ONE_BASE,
            200 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (liq_m, liq_acc),
            (sh_m, sh_acc),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    sh_acc = find_acc(&shield_close_res.resulting_accounts, &sh_m).clone();
    liq_acc = find_acc(&shield_close_res.resulting_accounts, &liq_m).clone();

    // ETH crashes to $850 -> 6 ETH spot maint = $4,590 vs -$6,400 USDC -> maint = -$1,810 < 0!
    // Unsettled +$3,200 flat perp contributes 0 maint and CANNOT shield Alice!
    let r_e850 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            ETH_MARKET,
            ETH_MINT,
            850 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_e850.resulting_accounts, &reg).clone();

    let r_sh_seize = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(reg, sh_m, liq_m, BOB, 0, ETH_MARKET, 6_400 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (sh_m, sh_acc),
            (liq_m, liq_acc),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    sh_acc = find_acc(&r_sh_seize.resulting_accounts, &sh_m).clone();
    liq_acc = find_acc(&r_sh_seize.resulting_accounts, &liq_m).clone();

    // All 6 ETH seized; flat +$3,200 perp does NOT poison-pill bankruptcy absorption!
    let r_sh_bk = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(reg, sh_m, liq_m, BOB, 0, 0, 6_400 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (sh_m, sh_acc),
            (liq_m, liq_acc),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    liq_acc = find_acc(&r_sh_bk.resulting_accounts, &liq_m).clone();
    let sh_final =
        open_verified::<MarginAccountV2>(&find_acc(&r_sh_bk.resulting_accounts, &sh_m).data)
            .unwrap();
    assert!(sh_final.spots().unwrap().is_empty().unwrap());

    // Reset SOL @ $100, ETH @ $2,000 for spot conversion tests below.
    for (mid, mint, px) in [
        (SOL_MARKET, SOL_MINT, 100 * ONE_USD),
        (ETH_MARKET, ETH_MINT, 2_000 * ONE_USD),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_upsert_market(
                reg,
                ADMIN,
                mid,
                mint,
                px,
                0,
                8_000,
                9_000,
                12_000,
                11_000,
                500,
                FLAG_SPOT | FLAG_PERP,
                None,
            ),
            &[
                (reg, reg_acc.clone()),
                (ADMIN, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
    }

    // 2. Flooring boundary (1 micro-ETH @ $1,671.111 vs -1,503 micro-USDC
    // + underwater perp) succeeds at fair `repay = 1,592` micro-USDC!
    let (fb_m, _) = margin_pda(&reg, &CHARLIE, 91);
    let mut fb_acc = init_v2(fb_m, CHARLIE, 91, &reg_acc);
    let ch_eth = derive_ata_address(&CHARLIE, &ETH_MINT);
    let ch_usdc = derive_ata_address(&CHARLIE, &USDC_MINT);
    let ch_sol = derive_ata_address(&CHARLIE, &SOL_MINT);
    let r_fbe = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, fb_m, CHARLIE, ch_eth, eth_vault, ETH_MARKET, 1),
        &[
            (reg, reg_acc.clone()),
            (fb_m, fb_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_eth, spl_token_account(&ETH_MINT, &CHARLIE, 100)),
            (eth_vault, eth_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_fbe.resulting_accounts, &reg).clone();
    fb_acc = find_acc(&r_fbe.resulting_accounts, &fb_m).clone();
    eth_vault_acc = find_acc(&r_fbe.resulting_accounts, &eth_vault).clone();

    let r_fbu = mollusk.process_and_validate_instruction(
        &ix_withdraw(reg, fb_m, CHARLIE, ch_usdc, usdc_vault, 0, 1_503),
        &[
            (reg, reg_acc.clone()),
            (fb_m, fb_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_usdc, spl_token_account(&USDC_MINT, &CHARLIE, 0)),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_fbu.resulting_accounts, &reg).clone();
    fb_acc = find_acc(&r_fbu.resulting_accounts, &fb_m).clone();
    usdc_vault_acc = find_acc(&r_fbu.resulting_accounts, &usdc_vault).clone();

    // Open small 100-atom SOL perp (notional $0.01 = 10,000 micro-USD, no init breach? Need 20% = 2,000 > 97;
    // instead open 1-atom SOL perp @ $100 = 100 micro-USD notional, init_req = 20 <= 97) and drop SOL to $1!
    // Even simpler: borrow 1 micro-SOL (maint liab = 110 -> maint_health = 1503 - 1503 - 110 = -110 < 0)!
    // First test multi-debt variant (1 micro-ETH @ $1,671.111, -1,503 USDC, -1 micro-SOL -> maint < 0):
    // Note at ETH = $2,000, init = 1600 - 1503 = +97; wait 1 micro-SOL init liab = 120 > 97!
    // So open 1 micro-SOL perp @ $100 (init_req = 20 <= 97) then crash SOL to $1 -> perp loss = -99 -> maint = -99 < 0!
    let r_fbp = mollusk.process_and_validate_instruction(
        &ix_trade_perp(reg, fb_m, liq_m, CHARLIE, BOB, SOL_MARKET, 1, 100 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (fb_m, fb_acc),
            (liq_m, liq_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    fb_acc = find_acc(&r_fbp.resulting_accounts, &fb_m).clone();
    liq_acc = find_acc(&r_fbp.resulting_accounts, &liq_m).clone();

    let r_sol1 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_sol1.resulting_accounts, &reg).clone();

    let r_eth_b = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            ETH_MARKET,
            ETH_MINT,
            1_671_111_000,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_eth_b.resulting_accounts, &reg).clone();

    // Flooring boundary liquidation SUCCEEDS at fair repay = 1,596 (5% on -1,503 debt, 0% on surplus) -> USDC = +93!
    let r_fbl = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(reg, fb_m, liq_m, BOB, 0, ETH_MARKET, 10_000),
        &[
            (reg, reg_acc.clone()),
            (fb_m, fb_acc),
            (liq_m, liq_acc),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    liq_acc = find_acc(&r_fbl.resulting_accounts, &liq_m).clone();
    let fb_v2 =
        open_verified::<MarginAccountV2>(&find_acc(&r_fbl.resulting_accounts, &fb_m).data).unwrap();
    assert_eq!(
        fb_v2
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        93
    );

    // 3. Multi-debt pure-spot deadlock (zero-USDC variant: 2 micro-ETH
    // @ $1,670 vs -32 micro-SOL @ $100 -> NO USDC slot! Exercises borrower 10 B pre-grow!)
    for (mid, mint, px) in [
        (SOL_MARKET, SOL_MINT, 100 * ONE_USD),
        (ETH_MARKET, ETH_MINT, 2_000 * ONE_USD),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_upsert_market(
                reg,
                ADMIN,
                mid,
                mint,
                px,
                0,
                8_000,
                9_000,
                12_000,
                11_000,
                500,
                FLAG_SPOT | FLAG_PERP,
                None,
            ),
            &[
                (reg, reg_acc.clone()),
                (ADMIN, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
    }

    let (md_m, _) = margin_pda(&reg, &CHARLIE, 92);
    let mut md_acc = init_v2(md_m, CHARLIE, 92, &reg_acc);
    let r_mde = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, md_m, CHARLIE, ch_eth, eth_vault, ETH_MARKET, 2),
        &[
            (reg, reg_acc.clone()),
            (md_m, md_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_eth, spl_token_account(&ETH_MINT, &CHARLIE, 100)),
            (eth_vault, eth_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_mde.resulting_accounts, &reg).clone();
    md_acc = find_acc(&r_mde.resulting_accounts, &md_m).clone();
    eth_vault_acc = find_acc(&r_mde.resulting_accounts, &eth_vault).clone();

    // Borrow 26 micro-SOL @ $100 (init liab = 26 * 120 = 3,120 <= 2 * 1,600 = 3,200 init coll), NO USDC!
    let r_mds = mollusk.process_and_validate_instruction(
        &ix_withdraw(reg, md_m, CHARLIE, ch_sol, sol_vault, SOL_MARKET, 26),
        &[
            (reg, reg_acc.clone()),
            (md_m, md_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_sol, spl_token_account(&SOL_MINT, &CHARLIE, 0)),
            (sol_vault, sol_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_mds.resulting_accounts, &reg).clone();
    md_acc = find_acc(&r_mds.resulting_accounts, &md_m).clone();
    sol_vault_acc = find_acc(&r_mds.resulting_accounts, &sol_vault).clone();
    let _ = (&eth_vault_acc, &sol_vault_acc);

    // ETH drops to $1,500 -> 2 micro-ETH maint = 2,700 < 26 * 110 = 2,860 SOL maint -> underwater!
    // Converting 1 micro-ETH via Liquidate(Spot { debt: USDC, coll: ETH }) pre-grows borrower by 10 B
    // (since 1 micro-ETH remains) and creates +1,429 micro-USDC!
    let r_e1500 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            ETH_MARKET,
            ETH_MINT,
            1_500 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_e1500.resulting_accounts, &reg).clone();

    let r_conv = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(reg, md_m, liq_m, BOB, 0, ETH_MARKET, 1_500),
        &[
            (reg, reg_acc.clone()),
            (md_m, md_acc),
            (liq_m, liq_acc),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    md_acc = find_acc(&r_conv.resulting_accounts, &md_m).clone();
    liq_acc = find_acc(&r_conv.resulting_accounts, &liq_m).clone();
    let md_mid = open_verified::<MarginAccountV2>(&md_acc.data).unwrap();
    assert_eq!(
        md_mid
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        1_500 // 0% bonus on zero-USDC quote conversion: exact oracle 1,500 micro-USDC ($0 equity loss)!
    );
    assert_eq!(
        md_mid
            .spots()
            .unwrap()
            .get(&MarketId(ETH_MARKET))
            .unwrap()
            .unwrap()
            .balance,
        1
    );

    // Now Bob clears SOL debt against the newly created divisible USDC!
    let r_sol_clr = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(reg, md_m, liq_m, BOB, SOL_MARKET, 0, 26),
        &[
            (reg, reg_acc.clone()),
            (md_m, md_acc),
            (liq_m, liq_acc),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    liq_acc = find_acc(&r_sol_clr.resulting_accounts, &liq_m).clone();
    let md_after =
        open_verified::<MarginAccountV2>(&find_acc(&r_sol_clr.resulting_accounts, &md_m).data)
            .unwrap();
    assert!(
        md_after
            .spots()
            .unwrap()
            .get(&MarketId(SOL_MARKET))
            .unwrap()
            .unwrap()
            .balance
            > -26
    );

    // 4. 0%-weight collateral (1 atom @ $1.00/atom, 20% bonus, -1 micro-USDC):
    // Liquidate with max_repay = 1 REJECTED (0x9012, 0 inner ix — NO 1,000,000x over-seizure!),
    // succeeds ONLY at fair repay = 833,334 micro-USDC!
    let (zw_m, _) = margin_pda(&reg, &CHARLIE, 93);
    let mut zw_acc = init_v2(zw_m, CHARLIE, 93, &reg_acc);
    let ch_zw = derive_ata_address(&CHARLIE, &zero_w_mint);
    // Deposit 1 atom of ZERO_W ($1.00 nominal, 0% weight) + 1 micro-ETH, borrow 1,200 micro-USDC,
    // crash ETH so zw_m is underwater with 1 ZERO_W & -1,200 USDC (after ETH seized or small borrow).
    let r_zwd = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, zw_m, CHARLIE, ch_zw, zero_w_vault, 3, 1),
        &[
            (reg, reg_acc.clone()),
            (zw_m, zw_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_zw, spl_token_account(&zero_w_mint, &CHARLIE, 10)),
            (zero_w_vault, zero_w_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_zwd.resulting_accounts, &reg).clone();
    zw_acc = find_acc(&r_zwd.resulting_accounts, &zw_m).clone();
    zero_w_vault_acc = find_acc(&r_zwd.resulting_accounts, &zero_w_vault).clone();
    let _ = &zero_w_vault_acc;

    // Deposit 10 micro-USDC, open 1 micro-SOL perp @ $100, drop SOL to $1 -> -99 perp loss -> underwater!
    // Wait: simpler — borrow 1 micro-USDC against 1 micro-SOL, then drop SOL to $1 -> maint = 0 - 1 = -1 < 0!
    // Even simpler: deposit 1 micro-SOL ($100, init = 80), borrow 1 micro-USDC, drop SOL to $1 (maint = 0 - 1 = -1 < 0)!
    let r_zws = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, zw_m, CHARLIE, ch_sol, sol_vault, SOL_MARKET, 1),
        &[
            (reg, reg_acc.clone()),
            (zw_m, zw_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_sol, spl_token_account(&SOL_MINT, &CHARLIE, 10)),
            (
                sol_vault,
                spl_token_account(&SOL_MINT, &reg, 100 * ONE_BASE),
            ),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_zws.resulting_accounts, &reg).clone();
    zw_acc = find_acc(&r_zws.resulting_accounts, &zw_m).clone();

    let r_zwu = mollusk.process_and_validate_instruction(
        &ix_withdraw(reg, zw_m, CHARLIE, ch_usdc, usdc_vault, 0, 1),
        &[
            (reg, reg_acc.clone()),
            (zw_m, zw_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_usdc, spl_token_account(&USDC_MINT, &CHARLIE, 0)),
            (usdc_vault, usdc_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_zwu.resulting_accounts, &reg).clone();
    zw_acc = find_acc(&r_zwu.resulting_accounts, &zw_m).clone();

    let r_sol_1 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_sol_1.resulting_accounts, &reg).clone();

    // Attempt to seize $1.00 ZERO_W atom for max_repay = 1 micro-USDC: REJECTED (0x9012, 0 inner ix)!
    assert_rejected_custom(
        &mollusk,
        &ix_liquidate_spot(reg, zw_m, liq_m, BOB, 0, 3, 1),
        &[
            (reg, reg_acc.clone()),
            (zw_m, zw_acc.clone()),
            (liq_m, liq_acc.clone()),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        MarginError::InvalidLiquidation as u32,
        0,
    );

    // Succeeds ONLY at exact repay = 1,000,000 micro-USDC (20% bonus only on -1 debt, 0% on +999,999 surplus)!
    let r_zw_ok = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(reg, zw_m, liq_m, BOB, 0, 3, 1_000_000),
        &[
            (reg, reg_acc.clone()),
            (zw_m, zw_acc),
            (liq_m, liq_acc.clone()),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    liq_acc = find_acc(&r_zw_ok.resulting_accounts, &liq_m).clone();
    let zw_final =
        open_verified::<MarginAccountV2>(&find_acc(&r_zw_ok.resulting_accounts, &zw_m).data)
            .unwrap();
    assert_eq!(
        zw_final
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        999_999
    );
    assert!(zw_final
        .spots()
        .unwrap()
        .get(&MarketId(3))
        .unwrap()
        .is_none());

    // 5. Compound double-bonus ping-pong (100 COLL @ $0.90/atom 20%-bonus vs
    // -$55 DEBT @ $1.00/atom 20%-bonus, 0 USDC): Leg 1 Liquidate(QUOTE, COLL) charges exact
    // $0.90 (0% bonus, $0 equity loss), blocking 44% stacked bonus drain!
    let coll20_mint = Pubkey::new_from_array([0xAB; 32]);
    let debt20_mint = Pubkey::new_from_array([0xAC; 32]);
    let coll20_vault = derive_ata_address(&reg, &coll20_mint);
    let debt20_vault = derive_ata_address(&reg, &debt20_mint);
    for (mid, mint, vault) in [
        (4u16, coll20_mint, coll20_vault),
        (5u16, debt20_mint, debt20_vault),
    ] {
        let mut up = vec![
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            (vault, Account::default()),
            (mint, spl_mint_account(&ADMIN, 1_000_000 * ONE_BASE, 6)),
        ];
        up.extend(keyed_system_programs());
        let r = mollusk.process_and_validate_instruction(
            &ix_upsert_market(
                reg,
                ADMIN,
                mid,
                mint,
                1_000_000_000_000, // $1.00 per atom
                0,
                7_000,
                7_000,
                12_000,
                12_000,
                2_000, // 20% bonus: 7000 * 12000 = 84M <= 12000 * 10000 = 120M
                FLAG_SPOT,
                Some(vault),
            ),
            &up,
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
    }
    let coll20_vault_acc = spl_token_account(&coll20_mint, &reg, 0);
    let mut debt20_vault_acc = spl_token_account(&debt20_mint, &reg, 0);

    let bob_debt20 = derive_ata_address(&BOB, &debt20_mint);
    let r_bd20 = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, liq_m, BOB, bob_debt20, debt20_vault, 5, 200),
        &[
            (reg, reg_acc.clone()),
            (liq_m, liq_acc),
            (BOB, system_account(1_000_000_000)),
            (bob_debt20, spl_token_account(&debt20_mint, &BOB, 500)),
            (debt20_vault, debt20_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_bd20.resulting_accounts, &reg).clone();
    liq_acc = find_acc(&r_bd20.resulting_accounts, &liq_m).clone();
    debt20_vault_acc = find_acc(&r_bd20.resulting_accounts, &debt20_vault).clone();

    let (pp_m, _) = margin_pda(&reg, &CHARLIE, 94);
    let mut pp_acc = init_v2(pp_m, CHARLIE, 94, &reg_acc);
    let ch_c20 = derive_ata_address(&CHARLIE, &coll20_mint);
    let ch_d20 = derive_ata_address(&CHARLIE, &debt20_mint);

    let r_ppc = mollusk.process_and_validate_instruction(
        &ix_deposit(reg, pp_m, CHARLIE, ch_c20, coll20_vault, 4, 100),
        &[
            (reg, reg_acc.clone()),
            (pp_m, pp_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_c20, spl_token_account(&coll20_mint, &CHARLIE, 200)),
            (coll20_vault, coll20_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_ppc.resulting_accounts, &reg).clone();
    pp_acc = find_acc(&r_ppc.resulting_accounts, &pp_m).clone();

    let r_ppd = mollusk.process_and_validate_instruction(
        &ix_withdraw(reg, pp_m, CHARLIE, ch_d20, debt20_vault, 5, 55),
        &[
            (reg, reg_acc.clone()),
            (pp_m, pp_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (ch_d20, spl_token_account(&debt20_mint, &CHARLIE, 0)),
            (debt20_vault, debt20_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_ppd.resulting_accounts, &reg).clone();
    pp_acc = find_acc(&r_ppd.resulting_accounts, &pp_m).clone();

    // Lower COLL20 to $0.90/atom ($90 coll, maint = $63 < 55 * 1.2 = $66 -> underwater, equity = +$35, 0 USDC):
    let r_c90 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            4,
            coll20_mint,
            900_000_000_000, // $0.90 per atom
            0,
            7_000,
            7_000,
            12_000,
            12_000,
            2_000,
            FLAG_SPOT,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_c90.resulting_accounts, &reg).clone();

    // Leg 1 Liquidate(QUOTE, COLL20, max_repay = $2.00) converts 2 atoms at exact $0.90/atom
    // (1,800,000 micro-USDC = 0% bonus, $0 equity loss — ZERO double-bonus ping-pong!)
    let r_pp_leg1 = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(reg, pp_m, liq_m, BOB, 0, 4, 2_000_000),
        &[
            (reg, reg_acc),
            (pp_m, pp_acc),
            (liq_m, liq_acc),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    let pp_after =
        open_verified::<MarginAccountV2>(&find_acc(&r_pp_leg1.resulting_accounts, &pp_m).data)
            .unwrap();
    assert_eq!(
        pp_after
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        1_800_000 // exact 2 * $0.90 oracle price (0% bonus — ZERO double-bonus ping-pong!)
    );
    assert_eq!(
        pp_after
            .spots()
            .unwrap()
            .get(&MarketId(4))
            .unwrap()
            .unwrap()
            .balance,
        98
    );
}

#[test]
fn cross_market_surplus_recovery_and_zero_w_multi_atom_conversion() {
    let mollusk = setup_mollusk();
    let (reg, mut reg_acc, usdc_vault, mut usdc_vault_acc, _sol_vault, _sol_vault_acc) =
        setup_registry_and_sol(&mollusk);

    let dave = Pubkey::new_from_array([0xD1; 32]);
    let eve = Pubkey::new_from_array([0xE1; 32]);
    let meme1_mint = Pubkey::new_from_array([0xAE; 32]);
    let meme10c_mint = Pubkey::new_from_array([0xAF; 32]);
    let eth_vault = derive_ata_address(&reg, &ETH_MINT);
    let meme1_vault = derive_ata_address(&reg, &meme1_mint);
    let meme10c_vault = derive_ata_address(&reg, &meme10c_mint);

    for (mid, mint, vault, px, iw, mw, bonus, flags) in [
        (
            ETH_MARKET,
            ETH_MINT,
            eth_vault,
            2_000 * ONE_USD,
            8_000u16,
            9_000u16,
            500u16,
            FLAG_SPOT | FLAG_PERP,
        ),
        (
            6u16,
            meme1_mint,
            meme1_vault,
            ONE_USD, // $1.00
            0u16,
            0u16,
            500u16,
            FLAG_SPOT,
        ),
        (
            7u16,
            meme10c_mint,
            meme10c_vault,
            100_000u64, // $0.10 sub-$1 token
            0u16,
            0u16,
            500u16,
            FLAG_SPOT,
        ),
    ] {
        let mut up = vec![
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            (vault, Account::default()),
            (mint, spl_mint_account(&ADMIN, 100_000_000 * ONE_BASE, 6)),
        ];
        up.extend(keyed_system_programs());
        let r = mollusk.process_and_validate_instruction(
            &ix_upsert_market(
                reg,
                ADMIN,
                mid,
                mint,
                px,
                0,
                iw,
                mw,
                12_000,
                11_000,
                bonus,
                flags,
                Some(vault),
            ),
            &up,
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
    }
    let mut eth_vault_acc = spl_token_account(&ETH_MINT, &reg, 0);
    let meme1_vault_acc = spl_token_account(&meme1_mint, &reg, 0);
    let meme10c_vault_acc = spl_token_account(&meme10c_mint, &reg, 0);

    let init_v2 = |m: Pubkey, owner: Pubkey, sub: u16, reg_a: &Account| -> Account {
        let r = mollusk.process_and_validate_instruction(
            &ix_init_margin(reg, m, owner, Some(PAYER), sub, MarginMode::Cross, 0, ""),
            &[
                (reg, reg_a.clone()),
                (m, Account::default()),
                (owner, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        find_acc(&r.resulting_accounts, &m).clone()
    };

    // =========================================================================
    // 1. Cross-Market Surplus Drain Recovery
    // =========================================================================
    let (alice_m, _) = margin_pda(&reg, &ALICE, 100);
    let (bob_m, _) = margin_pda(&reg, &BOB, 100);
    let (charlie_m, _) = margin_pda(&reg, &CHARLIE, 100);
    let (dave_m, _) = margin_pda(&reg, &dave, 100);
    let (eve_m, _) = margin_pda(&reg, &eve, 100);
    let mut alice_acc = init_v2(alice_m, ALICE, 100, &reg_acc);
    let mut bob_acc = init_v2(bob_m, BOB, 100, &reg_acc);
    let mut charlie_acc = init_v2(charlie_m, CHARLIE, 100, &reg_acc);
    let mut dave_acc = init_v2(dave_m, dave, 100, &reg_acc);
    let mut eve_acc = init_v2(eve_m, eve, 100, &reg_acc);

    let alice_eth = derive_ata_address(&ALICE, &ETH_MINT);
    let r_a_eth = mollusk.process_and_validate_instruction(
        &ix_deposit(
            reg, alice_m, ALICE, alice_eth, eth_vault, ETH_MARKET, ONE_BASE,
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (ALICE, system_account(1_000_000_000)),
            (
                alice_eth,
                spl_token_account(&ETH_MINT, &ALICE, 5 * ONE_BASE),
            ),
            (eth_vault, eth_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_a_eth.resulting_accounts, &reg).clone();
    alice_acc = find_acc(&r_a_eth.resulting_accounts, &alice_m).clone();
    eth_vault_acc = find_acc(&r_a_eth.resulting_accounts, &eth_vault).clone();
    let _ = &eth_vault_acc;

    for (m_key, m_acc, owner, amt) in [
        (bob_m, &mut bob_acc, BOB, 5_000 * ONE_USD),
        (charlie_m, &mut charlie_acc, CHARLIE, 10_000 * ONE_USD),
        (dave_m, &mut dave_acc, dave, 5_000 * ONE_USD),
        (eve_m, &mut eve_acc, eve, 5_000 * ONE_USD),
    ] {
        let ata = derive_ata_address(&owner, &USDC_MINT);
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(reg, m_key, owner, ata, usdc_vault, 0, amt),
            &[
                (reg, reg_acc.clone()),
                (m_key, m_acc.clone()),
                (owner, system_account(1_000_000_000)),
                (ata, spl_token_account(&USDC_MINT, &owner, 50_000 * ONE_USD)),
                (usdc_vault, usdc_vault_acc),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        *m_acc = find_acc(&r.resulting_accounts, &m_key).clone();
        usdc_vault_acc = find_acc(&r.resulting_accounts, &usdc_vault).clone();
    }

    let eth_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            dave_m,
            eve_m,
            dave,
            eve,
            ETH_MARKET,
            10 * ONE_BASE,
            2_000 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (dave_m, dave_acc),
            (eve_m, eve_acc),
            (dave, system_account(1_000_000_000)),
            (eve, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    dave_acc = find_acc(&eth_open_res.resulting_accounts, &dave_m).clone();
    eve_acc = find_acc(&eth_open_res.resulting_accounts, &eve_m).clone();

    let sol_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            bob_m,
            alice_m,
            BOB,
            ALICE,
            SOL_MARKET,
            17 * ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (bob_m, bob_acc),
            (alice_m, alice_acc),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    bob_acc = find_acc(&sol_open_res.resulting_accounts, &bob_m).clone();
    alice_acc = find_acc(&sol_open_res.resulting_accounts, &alice_m).clone();

    for (mid, mint, px) in [
        (ETH_MARKET, ETH_MINT, 1_830 * ONE_USD),
        (SOL_MARKET, SOL_MINT, 200 * ONE_USD),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_upsert_market(
                reg,
                ADMIN,
                mid,
                mint,
                px,
                0,
                8_000,
                9_000,
                12_000,
                11_000,
                500,
                FLAG_SPOT | FLAG_PERP,
                None,
            ),
            &[
                (reg, reg_acc.clone()),
                (ADMIN, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
    }

    let eth_close_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            eve_m,
            dave_m,
            eve,
            dave,
            ETH_MARKET,
            10 * ONE_BASE,
            1_830 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (eve_m, eve_acc),
            (dave_m, dave_acc),
            (eve, system_account(1_000_000_000)),
            (dave, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    dave_acc = find_acc(&eth_close_res.resulting_accounts, &dave_m).clone();
    eve_acc = find_acc(&eth_close_res.resulting_accounts, &eve_m).clone();

    let sol_close_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            alice_m,
            bob_m,
            ALICE,
            BOB,
            SOL_MARKET,
            17 * ONE_BASE,
            200 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (bob_m, bob_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    bob_acc = find_acc(&sol_close_res.resulting_accounts, &bob_m).clone();
    alice_acc = find_acc(&sol_close_res.resulting_accounts, &alice_m).clone();

    // Keeper CANNOT touch positive Bob (Unauthorized), while flat negative perps (Dave) are
    // permissionlessly realizable up to `spot_maint` just like bilateral `SettlePnl`!
    assert_rejected_atomically(
        &mollusk,
        &ix_settle_flat_perp(reg, bob_m, KEEPER, usdc_vault, SOL_MARKET, 0, None),
        &[
            (reg, reg_acc.clone()),
            (bob_m, bob_acc.clone()),
            (KEEPER, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );

    // Keeper realizes Dave's -$1,700 flat loss -> funds ETH.perp_surplus_e6 = $1,700!
    let r_dave_s = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(reg, dave_m, KEEPER, usdc_vault, ETH_MARKET, 0, None),
        &[
            (reg, reg_acc.clone()),
            (dave_m, dave_acc),
            (KEEPER, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_dave_s.resulting_accounts, &reg).clone();

    // Bob on SOL-PERP CANNOT steal Dave's ETH-PERP surplus (SOL.perp_surplus_e6 == 0)!
    assert_rejected_custom(
        &mollusk,
        &ix_settle_flat_perp(
            reg,
            bob_m,
            BOB,
            usdc_vault,
            SOL_MARKET,
            1_700 * ONE_USD,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (bob_m, bob_acc.clone()),
            (BOB, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        MarginError::InsufficientVaultLiquidity as u32,
        0,
    );

    // Eve on ETH-PERP claims 100% ($1,700) directly from ETH.perp_surplus_e6!
    let r_eve_claim = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(
            reg,
            eve_m,
            eve,
            usdc_vault,
            ETH_MARKET,
            1_700 * ONE_USD,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (eve_m, eve_acc),
            (eve, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_eve_claim.resulting_accounts, &reg).clone();
    let eve_final =
        open_verified::<MarginAccountV2>(&find_acc(&r_eve_claim.resulting_accounts, &eve_m).data)
            .unwrap();
    assert_eq!(
        eve_final
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (6_700 * ONE_USD) as i64
    );

    // Permissionless Keeper realizes $1,647 from underwater Alice (6-account pre-grow, RefundPolicy::Keep)
    // funding SOL.perp_surplus_e6 = $1,647 exclusively for SOL-PERP winners!
    let alice_lamps_before = alice_acc.lamports;
    let r_keep_realize = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(reg, alice_m, KEEPER, usdc_vault, SOL_MARKET, 0, Some(PAYER)),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (KEEPER, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_keep_realize.resulting_accounts, &reg).clone();
    alice_acc = find_acc(&r_keep_realize.resulting_accounts, &alice_m).clone();
    assert!(alice_acc.lamports >= alice_lamps_before);
    let a_mid = open_verified::<MarginAccountV2>(&alice_acc.data).unwrap();
    assert_eq!(
        a_mid
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        -(1_647 * ONE_USD as i64)
    );
    assert_eq!(
        a_mid
            .perps()
            .unwrap()
            .get(&MarketId(SOL_MARKET))
            .unwrap()
            .unwrap()
            .quote_entry_e6,
        -(53 * ONE_USD as i64)
    );

    // Bankrupt check: Alice currently has spot_maint == 0 -> second keeper realize REJECTED (0x9010)!
    assert_rejected_custom(
        &mollusk,
        &ix_settle_flat_perp(reg, alice_m, KEEPER, usdc_vault, SOL_MARKET, 0, None),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc.clone()),
            (KEEPER, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        MarginError::NothingToSettle as u32,
        0,
    );

    // Charlie liquidates Alice's -$1,647 USDC spot debt against 1 ETH @ $1,830!
    let r_a_liq = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(
            reg,
            alice_m,
            charlie_m,
            CHARLIE,
            0,
            ETH_MARKET,
            1_647 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (charlie_m, charlie_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    alice_acc = find_acc(&r_a_liq.resulting_accounts, &alice_m).clone();
    charlie_acc = find_acc(&r_a_liq.resulting_accounts, &charlie_m).clone();

    // Keeper permissionlessly settles Alice's final -$53 directly (even though Alice is now
    // healthy with maint >= 0!) -> SOL.perp_surplus_e6 = $1,700 -> Bob claims 100%!
    let r_a_fin = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(reg, alice_m, KEEPER, usdc_vault, SOL_MARKET, 0, None),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (KEEPER, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_a_fin.resulting_accounts, &reg).clone();

    let r_bob_claim = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(
            reg,
            bob_m,
            BOB,
            usdc_vault,
            SOL_MARKET,
            1_700 * ONE_USD,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (bob_m, bob_acc),
            (BOB, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_bob_claim.resulting_accounts, &reg).clone();
    let bob_final =
        open_verified::<MarginAccountV2>(&find_acc(&r_bob_claim.resulting_accounts, &bob_m).data)
            .unwrap();
    assert_eq!(
        bob_final
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (6_700 * ONE_USD) as i64
    );

    // =========================================================================
    // 2. 0%-Weight Multi-Atom Oracle Conversion ($1.00 & $0.10)
    // =========================================================================
    let (m_alice, _) = margin_pda(&reg, &ALICE, 101);
    let (m_bob, _) = margin_pda(&reg, &BOB, 101);
    let mut m_alice_acc = init_v2(m_alice, ALICE, 101, &reg_acc);
    let mut m_bob_acc = init_v2(m_bob, BOB, 101, &reg_acc);

    let alice_m1 = derive_ata_address(&ALICE, &meme1_mint);
    let alice_mc = derive_ata_address(&ALICE, &meme10c_mint);
    let alice_usdc = derive_ata_address(&ALICE, &USDC_MINT);
    let bob_usdc = derive_ata_address(&BOB, &USDC_MINT);

    for (mid, mint, ata, vault, v_acc, amt) in [
        (
            6u16,
            meme1_mint,
            alice_m1,
            meme1_vault,
            meme1_vault_acc,
            1_000 * ONE_BASE,
        ),
        (
            7u16,
            meme10c_mint,
            alice_mc,
            meme10c_vault,
            meme10c_vault_acc,
            10_000 * ONE_BASE,
        ),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(reg, m_alice, ALICE, ata, vault, mid, amt),
            &[
                (reg, reg_acc.clone()),
                (m_alice, m_alice_acc),
                (ALICE, system_account(1_000_000_000)),
                (ata, spl_token_account(&mint, &ALICE, amt)),
                (vault, v_acc),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        m_alice_acc = find_acc(&r.resulting_accounts, &m_alice).clone();
    }

    for (m_key, m_acc, owner, ata, amt) in [
        (m_alice, &mut m_alice_acc, ALICE, alice_usdc, 200 * ONE_USD),
        (m_bob, &mut m_bob_acc, BOB, bob_usdc, 2_000 * ONE_USD),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(reg, m_key, owner, ata, usdc_vault, 0, amt),
            &[
                (reg, reg_acc.clone()),
                (m_key, m_acc.clone()),
                (owner, system_account(1_000_000_000)),
                (ata, spl_token_account(&USDC_MINT, &owner, 10_000 * ONE_USD)),
                (usdc_vault, usdc_vault_acc),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        *m_acc = find_acc(&r.resulting_accounts, &m_key).clone();
        usdc_vault_acc = find_acc(&r.resulting_accounts, &usdc_vault).clone();
    }

    let meme_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            m_alice,
            m_bob,
            ALICE,
            BOB,
            SOL_MARKET,
            4 * ONE_BASE,
            200 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (m_alice, m_alice_acc),
            (m_bob, m_bob_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    m_alice_acc = find_acc(&meme_open_res.resulting_accounts, &m_alice).clone();
    m_bob_acc = find_acc(&meme_open_res.resulting_accounts, &m_bob).clone();

    let r_sol50 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            50 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_sol50.resulting_accounts, &reg).clone();

    let meme_close_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            m_bob,
            m_alice,
            BOB,
            ALICE,
            SOL_MARKET,
            4 * ONE_BASE,
            50 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (m_bob, m_bob_acc),
            (m_alice, m_alice_acc),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    m_alice_acc = find_acc(&meme_close_res.resulting_accounts, &m_alice).clone();
    m_bob_acc = find_acc(&meme_close_res.resulting_accounts, &m_bob).clone();

    let meme_settle_initial_res = mollusk.process_and_validate_instruction(
        &ix_settle_pnl(reg, m_alice, m_bob, None, SOL_MARKET, 600 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (m_alice, m_alice_acc),
            (m_bob, m_bob_acc),
        ],
        &[Check::success()],
    );
    m_alice_acc = find_acc(&meme_settle_initial_res.resulting_accounts, &m_alice).clone();
    m_bob_acc = find_acc(&meme_settle_initial_res.resulting_accounts, &m_bob).clone();

    // 1 SINGLE TX converts 200 MEME1 ($1.00) -> +$200 USDC at exact 0% bonus!
    let r_conv_m1 = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(reg, m_alice, charlie_m, CHARLIE, 0, 6, 200 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (m_alice, m_alice_acc),
            (charlie_m, charlie_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    m_alice_acc = find_acc(&r_conv_m1.resulting_accounts, &m_alice).clone();
    charlie_acc = find_acc(&r_conv_m1.resulting_accounts, &charlie_m).clone();
    let alice_after_first_conv = open_verified::<MarginAccountV2>(&m_alice_acc.data).unwrap();
    assert_eq!(
        alice_after_first_conv
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (200 * ONE_USD) as i64
    );
    assert_eq!(
        alice_after_first_conv
            .spots()
            .unwrap()
            .get(&MarketId(6))
            .unwrap()
            .unwrap()
            .balance,
        (800 * ONE_BASE) as i64
    );

    let meme_settle_after_m1_res = mollusk.process_and_validate_instruction(
        &ix_settle_pnl(reg, m_alice, m_bob, None, SOL_MARKET, 200 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (m_alice, m_alice_acc),
            (m_bob, m_bob_acc),
        ],
        &[Check::success()],
    );
    m_alice_acc = find_acc(&meme_settle_after_m1_res.resulting_accounts, &m_alice).clone();
    m_bob_acc = find_acc(&meme_settle_after_m1_res.resulting_accounts, &m_bob).clone();

    // 1 SINGLE TX converts 2,000 sub-$1 MEME10C ($0.10) -> +$200 USDC at exact 0% bonus (0 overpayment)!
    let r_conv_mc = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(reg, m_alice, charlie_m, CHARLIE, 0, 7, 200 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (m_alice, m_alice_acc),
            (charlie_m, charlie_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    m_alice_acc = find_acc(&r_conv_mc.resulting_accounts, &m_alice).clone();
    let alice_after_second_conv = open_verified::<MarginAccountV2>(&m_alice_acc.data).unwrap();
    assert_eq!(
        alice_after_second_conv
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (200 * ONE_USD) as i64
    );
    assert_eq!(
        alice_after_second_conv
            .spots()
            .unwrap()
            .get(&MarketId(7))
            .unwrap()
            .unwrap()
            .balance,
        (8_000 * ONE_BASE) as i64
    );

    let meme_settle_final_res = mollusk.process_and_validate_instruction(
        &ix_settle_pnl(reg, m_alice, m_bob, None, SOL_MARKET, 200 * ONE_USD),
        &[(reg, reg_acc), (m_alice, m_alice_acc), (m_bob, m_bob_acc)],
        &[Check::success()],
    );
    let mb_final = open_verified::<MarginAccountV2>(
        &find_acc(&meme_settle_final_res.resulting_accounts, &m_bob).data,
    )
    .unwrap();
    assert_eq!(
        mb_final
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (2_600 * ONE_USD) as i64
    );
}

#[test]
fn multi_perp_deadlock_recovery() {
    let mollusk = setup_mollusk();
    let (reg, mut reg_acc, usdc_vault, mut usdc_vault_acc, _sol_vault, _sol_vault_acc) =
        setup_registry_and_sol(&mollusk);

    // List ETH perp+spot (market 2 @ $1,000).
    let eth_vault = derive_ata_address(&reg, &ETH_MINT);
    let mut eth_up = vec![
        (reg, reg_acc.clone()),
        (ADMIN, system_account(1_000_000_000)),
        (PAYER, system_account(10_000_000_000)),
        (eth_vault, Account::default()),
        (ETH_MINT, spl_mint_account(&ADMIN, 1_000_000 * ONE_BASE, 6)),
    ];
    eth_up.extend(keyed_system_programs());
    let r_eth = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            ETH_MARKET,
            ETH_MINT,
            1_000 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            Some(eth_vault),
        ),
        &eth_up,
        &[Check::success()],
    );
    reg_acc = find_acc(&r_eth.resulting_accounts, &reg).clone();

    let init_v2 = |m: Pubkey, owner: Pubkey, sub: u16, reg_a: &Account| -> Account {
        let r = mollusk.process_and_validate_instruction(
            &ix_init_margin(reg, m, owner, Some(PAYER), sub, MarginMode::Cross, 0, ""),
            &[
                (reg, reg_a.clone()),
                (m, Account::default()),
                (owner, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        find_acc(&r.resulting_accounts, &m).clone()
    };

    // =========================================================================
    // Counterexample A: Multi-perp open losses (-$600 SOL-PERP & -$600 ETH-PERP)
    // against +$500 USDC spot -> SettlePnl settles ALL $500 across both markets!
    // =========================================================================
    let (a_m, _) = margin_pda(&reg, &ALICE, 110);
    let (b_m, _) = margin_pda(&reg, &BOB, 110);
    let (c_m, _) = margin_pda(&reg, &CHARLIE, 110);
    let mut a_acc = init_v2(a_m, ALICE, 110, &reg_acc);
    let mut b_acc = init_v2(b_m, BOB, 110, &reg_acc);
    let mut c_acc = init_v2(c_m, CHARLIE, 110, &reg_acc);

    for (m_key, m_acc, owner, amt) in [
        (a_m, &mut a_acc, ALICE, 500 * ONE_USD),
        (b_m, &mut b_acc, BOB, 2_000 * ONE_USD),
        (c_m, &mut c_acc, CHARLIE, 2_000 * ONE_USD),
    ] {
        let ata = derive_ata_address(&owner, &USDC_MINT);
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(reg, m_key, owner, ata, usdc_vault, 0, amt),
            &[
                (reg, reg_acc.clone()),
                (m_key, m_acc.clone()),
                (owner, system_account(1_000_000_000)),
                (ata, spl_token_account(&USDC_MINT, &owner, 10_000 * ONE_USD)),
                (usdc_vault, usdc_vault_acc),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        *m_acc = find_acc(&r.resulting_accounts, &m_key).clone();
        usdc_vault_acc = find_acc(&r.resulting_accounts, &usdc_vault).clone();
    }

    // Alice opens +10 SOL-PERP @ $100 vs Bob AND +1 ETH-PERP @ $1,000 vs Charlie (init_req = $400 <= $500).
    let sol_perp_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            a_m,
            b_m,
            ALICE,
            BOB,
            SOL_MARKET,
            10 * ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (a_m, a_acc),
            (b_m, b_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    a_acc = find_acc(&sol_perp_open_res.resulting_accounts, &a_m).clone();
    b_acc = find_acc(&sol_perp_open_res.resulting_accounts, &b_m).clone();

    let eth_perp_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            a_m,
            c_m,
            ALICE,
            CHARLIE,
            ETH_MARKET,
            ONE_BASE,
            1_000 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (a_m, a_acc),
            (c_m, c_acc),
            (ALICE, system_account(1_000_000_000)),
            (CHARLIE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    a_acc = find_acc(&eth_perp_open_res.resulting_accounts, &a_m).clone();
    c_acc = find_acc(&eth_perp_open_res.resulting_accounts, &c_m).clone();

    // Crash SOL to $40 (-$600) AND ETH to $400 (-$600) -> BOTH perps deeply underwater!
    for (mid, mint, px) in [
        (SOL_MARKET, SOL_MINT, 40 * ONE_USD),
        (ETH_MARKET, ETH_MINT, 400 * ONE_USD),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_upsert_market(
                reg,
                ADMIN,
                mid,
                mint,
                px,
                0,
                8_000,
                9_000,
                12_000,
                11_000,
                500,
                FLAG_SPOT | FLAG_PERP,
                None,
            ),
            &[
                (reg, reg_acc.clone()),
                (ADMIN, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
    }

    // Bob settles $300 on SOL-PERP, then Charlie settles $200 on ETH-PERP -> ALL $500 settled!
    let r_sb = mollusk.process_and_validate_instruction(
        &ix_settle_pnl(reg, a_m, b_m, None, SOL_MARKET, 300 * ONE_USD),
        &[(reg, reg_acc.clone()), (a_m, a_acc), (b_m, b_acc)],
        &[Check::success()],
    );
    a_acc = find_acc(&r_sb.resulting_accounts, &a_m).clone();
    b_acc = find_acc(&r_sb.resulting_accounts, &b_m).clone();

    let r_sc = mollusk.process_and_validate_instruction(
        &ix_settle_pnl(reg, a_m, c_m, None, ETH_MARKET, 600 * ONE_USD),
        &[(reg, reg_acc.clone()), (a_m, a_acc), (c_m, c_acc)],
        &[Check::success()],
    );
    a_acc = find_acc(&r_sc.resulting_accounts, &a_m).clone();
    c_acc = find_acc(&r_sc.resulting_accounts, &c_m).clone();

    let a_post = open_verified::<MarginAccountV2>(&a_acc.data).unwrap();
    assert!(a_post
        .spots()
        .unwrap()
        .get(&QUOTE_MARKET_ID)
        .unwrap()
        .is_none());
    assert_eq!(
        open_verified::<MarginAccountV2>(&b_acc.data)
            .unwrap()
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (2_300 * ONE_USD) as i64
    );
    assert_eq!(
        open_verified::<MarginAccountV2>(&c_acc.data)
            .unwrap()
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (2_200 * ONE_USD) as i64
    );

    // Once spot_maint == 0, further SettlePnl on EITHER market MUST fail (0x9010, 0 fake surplus)!
    assert_rejected_custom(
        &mollusk,
        &ix_settle_pnl(reg, a_m, b_m, None, SOL_MARKET, 100 * ONE_USD),
        &[(reg, reg_acc.clone()), (a_m, a_acc), (b_m, b_acc)],
        MarginError::NothingToSettle as u32,
        0,
    );

    // =========================================================================
    // Counterexample B: Multi-perp flat losses (-$400 SOL-PERP & -$400 ETH-PERP)
    // against +$500 USDC spot -> permissionless Keeper realizes ALL $500 via SettleFlatPerp!
    // =========================================================================
    for (mid, mint, px) in [
        (SOL_MARKET, SOL_MINT, 100 * ONE_USD),
        (ETH_MARKET, ETH_MINT, 1_000 * ONE_USD),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_upsert_market(
                reg,
                ADMIN,
                mid,
                mint,
                px,
                0,
                8_000,
                9_000,
                12_000,
                11_000,
                500,
                FLAG_SPOT | FLAG_PERP,
                None,
            ),
            &[
                (reg, reg_acc.clone()),
                (ADMIN, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
    }

    let (af_m, _) = margin_pda(&reg, &ALICE, 111);
    let (bf_m, _) = margin_pda(&reg, &BOB, 111);
    let mut af_acc = init_v2(af_m, ALICE, 111, &reg_acc);
    let mut bf_acc = init_v2(bf_m, BOB, 111, &reg_acc);
    for (m_key, m_acc, owner, amt) in [
        (af_m, &mut af_acc, ALICE, 500 * ONE_USD),
        (bf_m, &mut bf_acc, BOB, 2_000 * ONE_USD),
    ] {
        let ata = derive_ata_address(&owner, &USDC_MINT);
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(reg, m_key, owner, ata, usdc_vault, 0, amt),
            &[
                (reg, reg_acc.clone()),
                (m_key, m_acc.clone()),
                (owner, system_account(1_000_000_000)),
                (ata, spl_token_account(&USDC_MINT, &owner, 10_000 * ONE_USD)),
                (usdc_vault, usdc_vault_acc),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        *m_acc = find_acc(&r.resulting_accounts, &m_key).clone();
        usdc_vault_acc = find_acc(&r.resulting_accounts, &usdc_vault).clone();
    }

    // Open +10 SOL @ $100 and +1 ETH @ $1,000, crash to $60 and $600 (-$400 each), flatten both!
    let flat_sol_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            af_m,
            bf_m,
            ALICE,
            BOB,
            SOL_MARKET,
            10 * ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (af_m, af_acc),
            (bf_m, bf_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    af_acc = find_acc(&flat_sol_open_res.resulting_accounts, &af_m).clone();
    bf_acc = find_acc(&flat_sol_open_res.resulting_accounts, &bf_m).clone();

    let flat_eth_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            af_m,
            bf_m,
            ALICE,
            BOB,
            ETH_MARKET,
            ONE_BASE,
            1_000 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (af_m, af_acc),
            (bf_m, bf_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    af_acc = find_acc(&flat_eth_open_res.resulting_accounts, &af_m).clone();
    bf_acc = find_acc(&flat_eth_open_res.resulting_accounts, &bf_m).clone();

    for (mid, mint, px) in [
        (SOL_MARKET, SOL_MINT, 60 * ONE_USD),
        (ETH_MARKET, ETH_MINT, 600 * ONE_USD),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_upsert_market(
                reg,
                ADMIN,
                mid,
                mint,
                px,
                0,
                8_000,
                9_000,
                12_000,
                11_000,
                500,
                FLAG_SPOT | FLAG_PERP,
                None,
            ),
            &[
                (reg, reg_acc.clone()),
                (ADMIN, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
    }

    let flat_sol_close_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            bf_m,
            af_m,
            BOB,
            ALICE,
            SOL_MARKET,
            10 * ONE_BASE,
            60 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (bf_m, bf_acc),
            (af_m, af_acc),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    af_acc = find_acc(&flat_sol_close_res.resulting_accounts, &af_m).clone();
    bf_acc = find_acc(&flat_sol_close_res.resulting_accounts, &bf_m).clone();

    let flat_eth_close_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            bf_m,
            af_m,
            BOB,
            ALICE,
            ETH_MARKET,
            ONE_BASE,
            600 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (bf_m, bf_acc),
            (af_m, af_acc),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    af_acc = find_acc(&flat_eth_close_res.resulting_accounts, &af_m).clone();

    // Keeper realizes $400 on SOL-PERP, then $100 on ETH-PERP -> ALL $500 freed into surplus!
    let keeper_sol_settle_res = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(reg, af_m, KEEPER, usdc_vault, SOL_MARKET, 0, None),
        &[
            (reg, reg_acc.clone()),
            (af_m, af_acc),
            (KEEPER, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&keeper_sol_settle_res.resulting_accounts, &reg).clone();
    af_acc = find_acc(&keeper_sol_settle_res.resulting_accounts, &af_m).clone();

    let keeper_eth_settle_res = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(reg, af_m, KEEPER, usdc_vault, ETH_MARKET, 0, None),
        &[
            (reg, reg_acc.clone()),
            (af_m, af_acc),
            (KEEPER, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&keeper_eth_settle_res.resulting_accounts, &reg).clone();
    af_acc = find_acc(&keeper_eth_settle_res.resulting_accounts, &af_m).clone();
    let af_post = open_verified::<MarginAccountV2>(&af_acc.data).unwrap();
    assert!(af_post
        .spots()
        .unwrap()
        .get(&QUOTE_MARKET_ID)
        .unwrap()
        .is_none());
    assert_eq!(
        af_post
            .perps()
            .unwrap()
            .get(&MarketId(ETH_MARKET))
            .unwrap()
            .unwrap()
            .quote_entry_e6,
        -(300 * ONE_USD as i64)
    );

    // Further Keeper realization on bankrupt af_m (`spot_maint == 0`) MUST fail (0x9010, 0 fake surplus)!
    assert_rejected_custom(
        &mollusk,
        &ix_settle_flat_perp(reg, af_m, KEEPER, usdc_vault, ETH_MARKET, 0, None),
        &[
            (reg, reg_acc),
            (af_m, af_acc),
            (KEEPER, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc),
        ],
        MarginError::NothingToSettle as u32,
        0,
    );
}

#[test]
fn maintenance_buffer_zone_flat_perp_recovery() {
    // Maintenance buffer-zone recovery scenario:
    // Alice holds 1.0 ETH @ $1,830 (maint = $1,647) and -$1,735 flat SOL-PERP (0 USDC);
    // Dave/Eve hold -$1,735 / +$1,735 flat ETH-PERP ($2,003.50 -> $1,830 on 10 ETH-PERP).
    // Dave funds $1,735 -> Bob drains $1,735 -> Keeper realizes $1,647 from Alice -> Charlie
    // seizes 0.945 ETH leaving Alice with 0.055 ETH ($100.65: init = $80.52, maint = $90.585)
    // and -$88 flat SOL-PERP -> EXACT buffer zone: `init_health = -$7.48 < 0 <= maint = +$2.585`!
    // Keeper settles the remaining -$88 cleanly (no deadlock!) -> Eve recovers 100% ($1,735)!
    let mollusk = setup_mollusk();
    let (reg, mut reg_acc, usdc_vault, mut usdc_vault_acc, _sol_vault, _sol_vault_acc) =
        setup_registry_and_sol(&mollusk);

    let dave = Pubkey::new_from_array([0xD2; 32]);
    let eve = Pubkey::new_from_array([0xE2; 32]);
    let eth_vault = derive_ata_address(&reg, &ETH_MINT);
    let mut eth_up = vec![
        (reg, reg_acc.clone()),
        (ADMIN, system_account(1_000_000_000)),
        (PAYER, system_account(10_000_000_000)),
        (eth_vault, Account::default()),
        (ETH_MINT, spl_mint_account(&ADMIN, 1_000_000 * ONE_BASE, 6)),
    ];
    eth_up.extend(keyed_system_programs());
    let r_eth = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            ETH_MARKET,
            ETH_MINT,
            2_003_500_000, // $2,003.50 -> drop to $1,830.00 = exact $173.50/ETH * 10 = $1,735!
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            Some(eth_vault),
        ),
        &eth_up,
        &[Check::success()],
    );
    reg_acc = find_acc(&r_eth.resulting_accounts, &reg).clone();
    let eth_vault_acc = spl_token_account(&ETH_MINT, &reg, 0);

    let init_v2 = |m: Pubkey, owner: Pubkey, sub: u16, reg_a: &Account| -> Account {
        let r = mollusk.process_and_validate_instruction(
            &ix_init_margin(reg, m, owner, Some(PAYER), sub, MarginMode::Cross, 0, ""),
            &[
                (reg, reg_a.clone()),
                (m, Account::default()),
                (owner, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        find_acc(&r.resulting_accounts, &m).clone()
    };

    let (alice_m, _) = margin_pda(&reg, &ALICE, 120);
    let (bob_m, _) = margin_pda(&reg, &BOB, 120);
    let (charlie_m, _) = margin_pda(&reg, &CHARLIE, 120);
    let (dave_m, _) = margin_pda(&reg, &dave, 120);
    let (eve_m, _) = margin_pda(&reg, &eve, 120);
    let mut alice_acc = init_v2(alice_m, ALICE, 120, &reg_acc);
    let mut bob_acc = init_v2(bob_m, BOB, 120, &reg_acc);
    let mut charlie_acc = init_v2(charlie_m, CHARLIE, 120, &reg_acc);
    let mut dave_acc = init_v2(dave_m, dave, 120, &reg_acc);
    let mut eve_acc = init_v2(eve_m, eve, 120, &reg_acc);

    let alice_eth = derive_ata_address(&ALICE, &ETH_MINT);
    let r_ae = mollusk.process_and_validate_instruction(
        &ix_deposit(
            reg, alice_m, ALICE, alice_eth, eth_vault, ETH_MARKET, ONE_BASE,
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (ALICE, system_account(1_000_000_000)),
            (
                alice_eth,
                spl_token_account(&ETH_MINT, &ALICE, 5 * ONE_BASE),
            ),
            (eth_vault, eth_vault_acc),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_ae.resulting_accounts, &reg).clone();
    alice_acc = find_acc(&r_ae.resulting_accounts, &alice_m).clone();

    for (m_key, m_acc, owner, amt) in [
        (bob_m, &mut bob_acc, BOB, 5_000 * ONE_USD),
        (charlie_m, &mut charlie_acc, CHARLIE, 10_000 * ONE_USD),
        (dave_m, &mut dave_acc, dave, 5_000 * ONE_USD),
        (eve_m, &mut eve_acc, eve, 5_000 * ONE_USD),
    ] {
        let ata = derive_ata_address(&owner, &USDC_MINT);
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(reg, m_key, owner, ata, usdc_vault, 0, amt),
            &[
                (reg, reg_acc.clone()),
                (m_key, m_acc.clone()),
                (owner, system_account(1_000_000_000)),
                (ata, spl_token_account(&USDC_MINT, &owner, 50_000 * ONE_USD)),
                (usdc_vault, usdc_vault_acc),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        *m_acc = find_acc(&r.resulting_accounts, &m_key).clone();
        usdc_vault_acc = find_acc(&r.resulting_accounts, &usdc_vault).clone();
    }

    // Open & close 10 ETH-PERP ($2,003.50 -> $1,830.00 = -$1,735 Dave / +$1,735 Eve)
    // and 17.35 SOL-PERP ($100 -> $200 = -$1,735 Alice / +$1,735 Bob).
    let buf_eth_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            dave_m,
            eve_m,
            dave,
            eve,
            ETH_MARKET,
            10 * ONE_BASE,
            2_003_500_000,
        ),
        &[
            (reg, reg_acc.clone()),
            (dave_m, dave_acc),
            (eve_m, eve_acc),
            (dave, system_account(1_000_000_000)),
            (eve, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    dave_acc = find_acc(&buf_eth_open_res.resulting_accounts, &dave_m).clone();
    eve_acc = find_acc(&buf_eth_open_res.resulting_accounts, &eve_m).clone();

    let buf_sol_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            bob_m,
            alice_m,
            BOB,
            ALICE,
            SOL_MARKET,
            17_350_000,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (bob_m, bob_acc),
            (alice_m, alice_acc),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    bob_acc = find_acc(&buf_sol_open_res.resulting_accounts, &bob_m).clone();
    alice_acc = find_acc(&buf_sol_open_res.resulting_accounts, &alice_m).clone();

    for (mid, mint, px) in [
        (ETH_MARKET, ETH_MINT, 1_830 * ONE_USD),
        (SOL_MARKET, SOL_MINT, 200 * ONE_USD),
    ] {
        let r = mollusk.process_and_validate_instruction(
            &ix_upsert_market(
                reg,
                ADMIN,
                mid,
                mint,
                px,
                0,
                8_000,
                9_000,
                12_000,
                11_000,
                500,
                FLAG_SPOT | FLAG_PERP,
                None,
            ),
            &[
                (reg, reg_acc.clone()),
                (ADMIN, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
    }

    let buf_eth_close_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            eve_m,
            dave_m,
            eve,
            dave,
            ETH_MARKET,
            10 * ONE_BASE,
            1_830 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (eve_m, eve_acc),
            (dave_m, dave_acc),
            (eve, system_account(1_000_000_000)),
            (dave, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    dave_acc = find_acc(&buf_eth_close_res.resulting_accounts, &dave_m).clone();
    eve_acc = find_acc(&buf_eth_close_res.resulting_accounts, &eve_m).clone();

    let buf_sol_close_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            alice_m,
            bob_m,
            ALICE,
            BOB,
            SOL_MARKET,
            17_350_000,
            200 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (bob_m, bob_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    bob_acc = find_acc(&buf_sol_close_res.resulting_accounts, &bob_m).clone();
    alice_acc = find_acc(&buf_sol_close_res.resulting_accounts, &alice_m).clone();

    // Dave funds ETH.perp_surplus_e6 = $1,735 -> Eve claims $1,735 cleanly from ETH market!
    let r_ds = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(reg, dave_m, KEEPER, usdc_vault, ETH_MARKET, 0, None),
        &[
            (reg, reg_acc.clone()),
            (dave_m, dave_acc),
            (KEEPER, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_ds.resulting_accounts, &reg).clone();

    let r_eve = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(
            reg,
            eve_m,
            eve,
            usdc_vault,
            ETH_MARKET,
            1_735 * ONE_USD,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (eve_m, eve_acc),
            (eve, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_eve.resulting_accounts, &reg).clone();
    let eve_final =
        open_verified::<MarginAccountV2>(&find_acc(&r_eve.resulting_accounts, &eve_m).data)
            .unwrap();
    assert_eq!(
        eve_final
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (6_735 * ONE_USD) as i64
    );

    // Step 1: Keeper realizes $1,647 from Alice -> SOL.perp_surplus_e6 = $1,647, Alice has -$88 flat SOL-PERP.
    let keeper_first_settle_res = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(reg, alice_m, KEEPER, usdc_vault, SOL_MARKET, 0, Some(PAYER)),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (KEEPER, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&keeper_first_settle_res.resulting_accounts, &reg).clone();
    alice_acc = find_acc(&keeper_first_settle_res.resulting_accounts, &alice_m).clone();

    // Step 2: Charlie liquidates -$1,647 USDC against 1.0 ETH -> seizes 0.945 ETH!
    // Alice now holds 0.055 ETH ($100.65: init = $80.52, maint = $90.585) and -$88 flat SOL-PERP
    // -> EXACT buffer zone: init = -$7.48 < 0 <= maint = +$2.585!
    let r_liq = mollusk.process_and_validate_instruction(
        &ix_liquidate_spot(
            reg,
            alice_m,
            charlie_m,
            CHARLIE,
            0,
            ETH_MARKET,
            1_647 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (charlie_m, charlie_acc),
            (CHARLIE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    alice_acc = find_acc(&r_liq.resulting_accounts, &alice_m).clone();

    // Step 3: Keeper settles Alice's remaining -$88 in the maintenance buffer zone cleanly!
    let alice_lamps = alice_acc.lamports;
    let keeper_second_settle_res = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(reg, alice_m, KEEPER, usdc_vault, SOL_MARKET, 0, None),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (KEEPER, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&keeper_second_settle_res.resulting_accounts, &reg).clone();
    let alice_after_second_settle =
        find_acc(&keeper_second_settle_res.resulting_accounts, &alice_m);
    assert_eq!(alice_after_second_settle.lamports, alice_lamps); // RefundPolicy::Keep!
    let a_v2 = open_verified::<MarginAccountV2>(&alice_after_second_settle.data).unwrap();
    assert!(a_v2.perps().unwrap().is_empty().unwrap());
    assert_eq!(
        a_v2.spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        -(88 * ONE_USD as i64)
    );

    // Step 4: Bob claims 100% ($1,735) from SOL.perp_surplus_e6 with ZERO bad debt!
    let r_bob = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(
            reg,
            bob_m,
            BOB,
            usdc_vault,
            SOL_MARKET,
            1_735 * ONE_USD,
            None,
        ),
        &[
            (reg, reg_acc),
            (bob_m, bob_acc),
            (BOB, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc),
        ],
        &[Check::success()],
    );
    let bob_final =
        open_verified::<MarginAccountV2>(&find_acc(&r_bob.resulting_accounts, &bob_m).data)
            .unwrap();
    assert_eq!(
        bob_final
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (6_735 * ONE_USD) as i64 // $5,000 + $1,735 = 100% recovered!
    );
}

#[test]
fn per_market_surplus_segregation_blocks_insolvent_meme_drain() {
    // Per-market surplus segregation scenario:
    // Eve holds an uncollectible +$5 flat profit on insolvent MEME-PERP (market 3).
    // Alice (healthy, +$100 USDC) holds -$5 flat loss on BTC-PERP (SOL_MARKET = 1) vs Bob (+$5).
    // Eve permissionlessly realizes Alice's -$5 BTC-PERP loss (`BTC.perp_surplus_e6 = $5`), then
    // immediately tries `SettleFlatPerp(MEME, Eve, min_payout = 1)` -> REJECTED (0x9009, 0 inner ix)!
    // Honest Bob claims 100% ($5) cleanly from `BTC.perp_surplus_e6`!
    let mollusk = setup_mollusk();
    let (reg, mut reg_acc, usdc_vault, mut usdc_vault_acc, _sol_vault, _sol_vault_acc) =
        setup_registry_and_sol(&mollusk);

    // List perp-only MEME-PERP (market 3 @ $10).
    let r_meme = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            3,
            Pubkey::default(),
            10 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_meme.resulting_accounts, &reg).clone();

    let eve = Pubkey::new_from_array([0xE3; 32]);
    let sybil = Pubkey::new_from_array([0xE4; 32]);
    let init_v2 = |m: Pubkey, owner: Pubkey, sub: u16, reg_a: &Account| -> Account {
        let r = mollusk.process_and_validate_instruction(
            &ix_init_margin(reg, m, owner, Some(PAYER), sub, MarginMode::Cross, 0, ""),
            &[
                (reg, reg_a.clone()),
                (m, Account::default()),
                (owner, system_account(1_000_000_000)),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            &[Check::success()],
        );
        find_acc(&r.resulting_accounts, &m).clone()
    };

    let (alice_m, _) = margin_pda(&reg, &ALICE, 130);
    let (bob_m, _) = margin_pda(&reg, &BOB, 130);
    let (eve_m, _) = margin_pda(&reg, &eve, 130);
    let (syb_m, _) = margin_pda(&reg, &sybil, 130);
    let mut alice_acc = init_v2(alice_m, ALICE, 130, &reg_acc);
    let mut bob_acc = init_v2(bob_m, BOB, 130, &reg_acc);
    let mut eve_acc = init_v2(eve_m, eve, 130, &reg_acc);
    let mut syb_acc = init_v2(syb_m, sybil, 130, &reg_acc);

    for (m_key, m_acc, owner, amt) in [
        (alice_m, &mut alice_acc, ALICE, 100 * ONE_USD),
        (bob_m, &mut bob_acc, BOB, 100 * ONE_USD),
        (eve_m, &mut eve_acc, eve, 10 * ONE_USD),
        (syb_m, &mut syb_acc, sybil, 2 * ONE_USD), // tiny collateral -> goes bankrupt on MEME!
    ] {
        let ata = derive_ata_address(&owner, &USDC_MINT);
        let r = mollusk.process_and_validate_instruction(
            &ix_deposit(reg, m_key, owner, ata, usdc_vault, 0, amt),
            &[
                (reg, reg_acc.clone()),
                (m_key, m_acc.clone()),
                (owner, system_account(1_000_000_000)),
                (ata, spl_token_account(&USDC_MINT, &owner, 1_000 * ONE_USD)),
                (usdc_vault, usdc_vault_acc),
                (PAYER, system_account(10_000_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
                mollusk_token::keyed_account(),
            ],
            &[Check::success()],
        );
        reg_acc = find_acc(&r.resulting_accounts, &reg).clone();
        *m_acc = find_acc(&r.resulting_accounts, &m_key).clone();
        usdc_vault_acc = find_acc(&r.resulting_accounts, &usdc_vault).clone();
    }

    // Eve & Sybil trade 1 MEME-PERP @ $10 -> MEME jumps to $17 -> flatten -> settle $2 from Sybil,
    // leaving Eve with uncollectible +$5 flat profit on MEME-PERP (Sybil has $0 backing left)!
    let meme_perp_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(reg, eve_m, syb_m, eve, sybil, 3, ONE_BASE, 10 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (eve_m, eve_acc),
            (syb_m, syb_acc),
            (eve, system_account(1_000_000_000)),
            (sybil, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    eve_acc = find_acc(&meme_perp_open_res.resulting_accounts, &eve_m).clone();
    syb_acc = find_acc(&meme_perp_open_res.resulting_accounts, &syb_m).clone();

    let r_me_up = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            3,
            Pubkey::default(),
            17 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_me_up.resulting_accounts, &reg).clone();

    let meme_perp_close_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(reg, syb_m, eve_m, sybil, eve, 3, ONE_BASE, 17 * ONE_USD),
        &[
            (reg, reg_acc.clone()),
            (syb_m, syb_acc),
            (eve_m, eve_acc),
            (sybil, system_account(1_000_000_000)),
            (eve, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    eve_acc = find_acc(&meme_perp_close_res.resulting_accounts, &eve_m).clone();
    syb_acc = find_acc(&meme_perp_close_res.resulting_accounts, &syb_m).clone();

    let r_me_set = mollusk.process_and_validate_instruction(
        &ix_settle_pnl(reg, syb_m, eve_m, None, 3, 10 * ONE_USD),
        &[(reg, reg_acc.clone()), (syb_m, syb_acc), (eve_m, eve_acc)],
        &[Check::success()],
    );
    eve_acc = find_acc(&r_me_set.resulting_accounts, &eve_m).clone();

    // Alice & Bob trade 1 SOL-PERP @ $100 -> $105 -> flatten -> Alice has -$5 flat, Bob has +$5 flat!
    let sol_perp_open_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            bob_m,
            alice_m,
            BOB,
            ALICE,
            SOL_MARKET,
            ONE_BASE,
            100 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (bob_m, bob_acc),
            (alice_m, alice_acc),
            (BOB, system_account(1_000_000_000)),
            (ALICE, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    bob_acc = find_acc(&sol_perp_open_res.resulting_accounts, &bob_m).clone();
    alice_acc = find_acc(&sol_perp_open_res.resulting_accounts, &alice_m).clone();

    let r_sol105 = mollusk.process_and_validate_instruction(
        &ix_upsert_market(
            reg,
            ADMIN,
            SOL_MARKET,
            SOL_MINT,
            105 * ONE_USD,
            0,
            8_000,
            9_000,
            12_000,
            11_000,
            500,
            FLAG_SPOT | FLAG_PERP,
            None,
        ),
        &[
            (reg, reg_acc.clone()),
            (ADMIN, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_sol105.resulting_accounts, &reg).clone();

    let sol_perp_close_res = mollusk.process_and_validate_instruction(
        &ix_trade_perp(
            reg,
            alice_m,
            bob_m,
            ALICE,
            BOB,
            SOL_MARKET,
            ONE_BASE,
            105 * ONE_USD,
        ),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (bob_m, bob_acc),
            (ALICE, system_account(1_000_000_000)),
            (BOB, system_account(1_000_000_000)),
            (PAYER, system_account(10_000_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success()],
    );
    alice_acc = find_acc(&sol_perp_close_res.resulting_accounts, &alice_m).clone();
    bob_acc = find_acc(&sol_perp_close_res.resulting_accounts, &bob_m).clone();

    // Attack: Eve permissionlessly realizes Alice's -$5 SOL-PERP loss -> funds SOL.perp_surplus_e6 = $5,
    // then immediately tries `SettleFlatPerp(MEME, Eve, min_payout = 1)` -> REJECTED (0x9009, 0 inner ix)!
    let r_atk_realize = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(reg, alice_m, eve, usdc_vault, SOL_MARKET, 0, None),
        &[
            (reg, reg_acc.clone()),
            (alice_m, alice_acc),
            (eve, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        &[Check::success()],
    );
    reg_acc = find_acc(&r_atk_realize.resulting_accounts, &reg).clone();

    assert_rejected_custom(
        &mollusk,
        &ix_settle_flat_perp(reg, eve_m, eve, usdc_vault, 3, 1, None),
        &[
            (reg, reg_acc.clone()),
            (eve_m, eve_acc),
            (eve, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc.clone()),
        ],
        MarginError::InsufficientVaultLiquidity as u32,
        0,
    );

    // Honest Bob claims 100% ($5) cleanly from `SOL.perp_surplus_e6`!
    let r_bob_ok = mollusk.process_and_validate_instruction(
        &ix_settle_flat_perp(reg, bob_m, BOB, usdc_vault, SOL_MARKET, 5 * ONE_USD, None),
        &[
            (reg, reg_acc),
            (bob_m, bob_acc),
            (BOB, system_account(1_000_000_000)),
            (usdc_vault, usdc_vault_acc),
        ],
        &[Check::success()],
    );
    let bob_v2 =
        open_verified::<MarginAccountV2>(&find_acc(&r_bob_ok.resulting_accounts, &bob_m).data)
            .unwrap();
    assert_eq!(
        bob_v2
            .spots()
            .unwrap()
            .get(&QUOTE_MARKET_ID)
            .unwrap()
            .unwrap()
            .balance,
        (105 * ONE_USD) as i64
    );
}

/// Verification: `test_support::Harness` confirms `Handle::migrate` cleanly
/// enforces `edit_gen++` & zero-filled spare bytes on compiled `09-margin-account.so`.
#[test]
fn harness_audit_v1_to_v2_migration_passes() {
    use test_support::{Harness, Hint, SchemaSpec};

    let mut h = Harness::new(
        PROGRAM,
        "blubber_example_margin_account",
        &[
            SchemaSpec::of::<MarketRegistry>(),
            SchemaSpec::of::<MarginAccountV1>(),
            SchemaSpec::of::<MarginAccountV2>(),
        ],
    );
    let (reg, _) = registry_pda(&ADMIN);
    let usdc_vault = derive_ata_address(&reg, &USDC_MINT);
    let (alice_m, _) = margin_pda(&reg, &ALICE, 0);

    h.fund(ADMIN, 200_000_000);
    h.fund(PAYER, 200_000_000);
    h.fund(ALICE, 200_000_000);
    h.put(USDC_MINT, spl_mint_account(&ADMIN, 1_000_000_000, 6));

    h.exec(&ix_init_registry(reg, usdc_vault, USDC_MINT));
    h.exec(&ix_init_margin_v1(reg, alice_m, ALICE, 0, 0, "main", None));

    // Upgrading MarginAccountV1 -> MarginAccountV2 cleanly passes all dirty-spare migration audits.
    h.audit_with(
        &ix_upgrade_v1_to_v2(alice_m, Some(PAYER)),
        &[Hint::AnySigner(1)],
    );
}
