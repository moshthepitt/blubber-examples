//! Mollusk SBF integration, adversarial exploit matrix, `N = 100` live tests,
//! and SBF v3 CU benchmarks for `08-prediction-market`.

#![forbid(unsafe_code)]

use blubber::pinocchio_sdk::error::ProgramError;
use blubber::{Error, ErrorKind, FixedOption, Schema};
use blubber_example_prediction_market::{
    CreateMarketParamsInit, Market, MarketError, MarketIx, MarketIxInit, ResolutionStateRef,
    TradeSide, UserPortfolio, MARKET_SEED, PORTFOLIO_SEED,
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
    spl_token_account_with_delegate, token_balance, token_program_id,
};
use test_support::{
    advance_clock, assert_rejected_atomically, assert_rejected_custom, find_non_canonical_pda,
    set_clock, system_account, to_blubber_addr,
};

const PROGRAM: Pubkey = Pubkey::new_from_array([0x81; 32]);
const AUTHORITY: Pubkey = Pubkey::new_from_array([0x82; 32]);
const ARBITER: Pubkey = Pubkey::new_from_array([0x83; 32]);
const ALICE: Pubkey = Pubkey::new_from_array([0x84; 32]);
const BOB: Pubkey = Pubkey::new_from_array([0x85; 32]);
const ATTACKER: Pubkey = Pubkey::new_from_array([0x86; 32]);
const MINT: Pubkey = Pubkey::new_from_array([0x87; 32]);
const FAKE_TOKEN: Pubkey = Pubkey::new_from_array([0x88; 32]);

const SIDE_BUY_YES: TradeSide = TradeSide::BuyYes;
const SIDE_SELL_YES: TradeSide = TradeSide::SellYes;
const SIDE_BUY_NO: TradeSide = TradeSide::BuyNo;

fn market_pda(authority: &Pubkey, market_id: u64) -> Pubkey {
    Pubkey::find_program_address(
        &[MARKET_SEED, authority.as_ref(), &market_id.to_le_bytes()],
        &PROGRAM,
    )
    .0
}

fn portfolio_pda(owner: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[PORTFOLIO_SEED, owner.as_ref()], &PROGRAM).0
}

fn harness(ts: i64) -> Mollusk {
    mollusk_with_spl(&PROGRAM, "blubber_example_prediction_market", ts, 10)
}

fn sys_pair() -> (Pubkey, Account) {
    mollusk_svm::program::keyed_account_for_system_program()
}

fn tok_pair() -> (Pubkey, Account) {
    mollusk_token::keyed_account()
}

fn ata_pair() -> (Pubkey, Account) {
    mollusk_ata::keyed_account()
}

fn find_acc(accounts: &[(Pubkey, Account)], key: &Pubkey) -> Account {
    accounts
        .iter()
        .find(|(k, _)| k == key)
        .expect("account present")
        .1
        .clone()
}

fn exec_ok(
    mollusk: &Mollusk,
    ix: &Instruction,
    accounts: &[(Pubkey, Account)],
) -> (Vec<(Pubkey, Account)>, u64) {
    let res = mollusk.process_and_validate_instruction(ix, accounts, &[Check::success()]);
    (res.resulting_accounts, res.compute_units_consumed)
}

// ---------------------------------------------------------------------------
// Instruction builders
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn ix_create_market(
    market: Pubkey,
    vault_ata: Pubkey,
    authority: Pubkey,
    authority_ata: Pubkey,
    market_id: u64,
    arbiter: Pubkey,
    close_ts: i64,
    liveness_secs: u32,
    fee_bps: u16,
    bond_amount: u64,
    initial_liquidity: u64,
    question: &str,
    labels: &[&str],
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new_readonly(MINT, false),
            AccountMeta::new(authority, true),
            AccountMeta::new(authority_ata, false),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
            AccountMeta::new_readonly(ata_program_id(), false),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::CreateMarket(CreateMarketParamsInit {
            market_id,
            arbiter: to_blubber_addr(arbiter),
            close_ts,
            liveness_secs,
            fee_bps,
            bond_amount,
            initial_liquidity,
            question,
            labels,
        }))
        .unwrap(),
    }
}

fn ix_add_outcomes(
    market: Pubkey,
    vault_ata: Pubkey,
    authority: Pubkey,
    authority_ata: Pubkey,
    initial_liquidity: u64,
    labels: &[&str],
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(authority, true),
            AccountMeta::new(authority_ata, false),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::AddOutcomes {
            initial_liquidity,
            labels,
        })
        .unwrap(),
    }
}

fn ix_init_portfolio(portfolio: Pubkey, owner: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(portfolio, false),
            AccountMeta::new(owner, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::InitPortfolio).unwrap(),
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_trade(
    market: Pubkey,
    portfolio: Pubkey,
    vault_ata: Pubkey,
    trader_ata: Pubkey,
    trader: Pubkey,
    token_prog: Pubkey,
    side: TradeSide,
    outcome: u8,
    amount: u64,
    limit: u64,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(portfolio, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(trader_ata, false),
            AccountMeta::new(trader, true),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_prog, false),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::Trade {
            side,
            outcome,
            amount,
            limit,
        })
        .unwrap(),
    }
}

fn ix_release(
    market: Pubkey,
    portfolio: Pubkey,
    vault_ata: Pubkey,
    owner_ata: Pubkey,
    owner: Pubkey,
    amount: u64,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(portfolio, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(owner_ata, false),
            AccountMeta::new(owner, true),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::ReleaseCollateral { amount }).unwrap(),
    }
}

fn ix_propose(
    market: Pubkey,
    vault_ata: Pubkey,
    proposer_ata: Pubkey,
    proposer: Pubkey,
    outcome: Option<u8>,
    evidence_uri: &str,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(proposer_ata, false),
            AccountMeta::new(proposer, true),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::ProposeOutcome {
            outcome: FixedOption::from(outcome),
            evidence_uri,
        })
        .unwrap(),
    }
}

fn ix_update_evidence(market: Pubkey, proposer: Pubkey, evidence_uri: &str) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(proposer, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::UpdateEvidence { evidence_uri }).unwrap(),
    }
}

fn ix_dispute(
    market: Pubkey,
    vault_ata: Pubkey,
    disputer_ata: Pubkey,
    disputer: Pubkey,
    reason: &str,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(disputer_ata, false),
            AccountMeta::new(disputer, true),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::DisputeOutcome {
            dispute_reason: reason,
        })
        .unwrap(),
    }
}

fn ix_resolve(
    market: Pubkey,
    vault_ata: Pubkey,
    bond_recipient_ata: Pubkey,
    bond_recipient: Pubkey,
    caller: Pubkey,
    outcome: Option<u8>,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(bond_recipient_ata, false),
            AccountMeta::new(bond_recipient, false),
            AccountMeta::new_readonly(caller, true),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::ResolveMarket {
            outcome: FixedOption::from(outcome),
        })
        .unwrap(),
    }
}

fn ix_redeem(
    market: Pubkey,
    portfolio: Pubkey,
    vault_ata: Pubkey,
    owner_ata: Pubkey,
    owner: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(portfolio, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(owner_ata, false),
            AccountMeta::new(owner, true),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::Redeem).unwrap(),
    }
}

fn ix_withdraw_lp(
    market: Pubkey,
    vault_ata: Pubkey,
    authority_ata: Pubkey,
    authority: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(authority_ata, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::WithdrawLpAndFees).unwrap(),
    }
}

fn ix_close_market(
    market: Pubkey,
    vault_ata: Pubkey,
    authority_ata: Pubkey,
    authority: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(vault_ata, false),
            AccountMeta::new(authority_ata, false),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::CloseMarket).unwrap(),
    }
}

fn ix_close_portfolio(portfolio: Pubkey, owner: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(portfolio, false),
            AccountMeta::new(owner, true),
        ],
        data: MarketIx::encode_vec(&MarketIxInit::ClosePortfolio).unwrap(),
    }
}

// ---------------------------------------------------------------------------
// 1. Full lifecycle + Dispute + Overturn + Redeem + Withdraw + Close
// ---------------------------------------------------------------------------

#[test]
fn full_lifecycle_dispute_and_close() {
    let mut mollusk = harness(1_000);
    let mkt = market_pda(&AUTHORITY, 1);
    let vault = derive_ata_address(&mkt, &MINT);
    let auth_ata = derive_ata_address(&AUTHORITY, &MINT);
    let alice_ata = derive_ata_address(&ALICE, &MINT);
    let bob_ata = derive_ata_address(&BOB, &MINT);
    let alice_pf = portfolio_pda(&ALICE);
    let bob_pf = portfolio_pda(&BOB);

    // Create 3-outcome seeded market in 1 tx.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            1,
            ARBITER,
            5_000,
            600,
            100,
            25_000,
            100_000,
            "Who wins?",
            &["Alice", "Bob", "Carol"],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let mut mkt_acc = find_acc(&res, &mkt);
    let mut vault_acc = find_acc(&res, &vault);
    let mut auth_acc = find_acc(&res, &AUTHORITY);
    let mut auth_ata_acc = find_acc(&res, &auth_ata);
    assert_eq!(token_balance(&vault_acc), 100_000);

    // Init portfolios for Alice and Bob.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_init_portfolio(alice_pf, ALICE),
        &[
            (alice_pf, Account::default()),
            (ALICE, system_account(10_000_000_000)),
            sys_pair(),
        ],
    );
    let mut alice_pf_acc = find_acc(&res, &alice_pf);
    let mut alice_acc = find_acc(&res, &ALICE);
    let mut alice_ata_acc = spl_token_account(&MINT, &ALICE, 500_000);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_init_portfolio(bob_pf, BOB),
        &[
            (bob_pf, Account::default()),
            (BOB, system_account(10_000_000_000)),
            sys_pair(),
        ],
    );
    let mut bob_pf_acc = find_acc(&res, &bob_pf);
    let mut bob_acc = find_acc(&res, &BOB);
    let mut bob_ata_acc = spl_token_account(&MINT, &BOB, 500_000);

    // Alice: BuyYes on 0 (10_000 USDC).
    let (res, _) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            10_000,
            10_000,
        ),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // Bob: BuyNo on 0 (drain=2_000) and BuyNo on 1 (drain=2_000) -> holds complete sets -> ReleaseCollateral(0)!
    for outcome in [0u8, 1u8] {
        let (res, _) = exec_ok(
            &mollusk,
            &ix_trade(
                mkt,
                bob_pf,
                vault,
                bob_ata,
                BOB,
                token_program_id(),
                SIDE_BUY_NO,
                outcome,
                2_000,
                100_000,
            ),
            &[
                (mkt, mkt_acc),
                (bob_pf, bob_pf_acc),
                (vault, vault_acc),
                (bob_ata, bob_ata_acc),
                (BOB, bob_acc),
                sys_pair(),
                tok_pair(),
            ],
        );
        mkt_acc = find_acc(&res, &mkt);
        bob_pf_acc = find_acc(&res, &bob_pf);
        vault_acc = find_acc(&res, &vault);
        bob_ata_acc = find_acc(&res, &bob_ata);
        bob_acc = find_acc(&res, &BOB);
    }

    let bob_bal_before = token_balance(&bob_ata_acc);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_release(mkt, bob_pf, vault, bob_ata, BOB, 0),
        &[
            (mkt, mkt_acc),
            (bob_pf, bob_pf_acc),
            (vault, vault_acc),
            (bob_ata, bob_ata_acc),
            (BOB, bob_acc),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    bob_pf_acc = find_acc(&res, &bob_pf);
    vault_acc = find_acc(&res, &vault);
    bob_ata_acc = find_acc(&res, &bob_ata);
    bob_acc = find_acc(&res, &BOB);
    assert!(token_balance(&bob_ata_acc) > bob_bal_before);

    // Alice: SellYes on 0 (drain=1_000).
    let (res, _) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_SELL_YES,
            0,
            1_000,
            50_000,
        ),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // Close trading -> Alice proposes outcome 0 -> UpdateEvidence -> Bob disputes -> Arbiter resolves to 2!
    set_clock(&mut mollusk, 5_000, 20);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_propose(mkt, vault, alice_ata, ALICE, Some(0), "https://ev/1"),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_update_evidence(mkt, ALICE, "https://ev/updated-v2"),
        &[(mkt, mkt_acc), (ALICE, alice_acc), sys_pair()],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_acc = find_acc(&res, &ALICE);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_dispute(mkt, vault, bob_ata, BOB, "Carol won"),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (bob_ata, bob_ata_acc),
            (BOB, bob_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    bob_ata_acc = find_acc(&res, &bob_ata);
    bob_acc = find_acc(&res, &BOB);

    let bob_before_bond = token_balance(&bob_ata_acc);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_resolve(mkt, vault, bob_ata, BOB, ARBITER, Some(2)),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (bob_ata, bob_ata_acc),
            (BOB, bob_acc),
            (ARBITER, system_account(1_000_000_000)),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    bob_ata_acc = find_acc(&res, &bob_ata);
    bob_acc = find_acc(&res, &BOB);
    assert_eq!(token_balance(&bob_ata_acc) - bob_before_bond, 50_000);

    // Bob (winner of outcome 2) redeems!
    let bob_before_redeem = token_balance(&bob_ata_acc);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_redeem(mkt, bob_pf, vault, bob_ata, BOB),
        &[
            (mkt, mkt_acc),
            (bob_pf, bob_pf_acc),
            (vault, vault_acc),
            (bob_ata, bob_ata_acc),
            (BOB, bob_acc),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    bob_pf_acc = find_acc(&res, &bob_pf);
    vault_acc = find_acc(&res, &vault);
    bob_ata_acc = find_acc(&res, &bob_ata);
    bob_acc = find_acc(&res, &BOB);
    assert!(token_balance(&bob_ata_acc) > bob_before_redeem);

    // LP withdraws; market closes even before loser Alice purges her losing position!
    let (res, _) = exec_ok(
        &mollusk,
        &ix_withdraw_lp(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (auth_ata, auth_ata_acc),
            (AUTHORITY, auth_acc),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    auth_ata_acc = find_acc(&res, &auth_ata);
    auth_acc = find_acc(&res, &AUTHORITY);
    assert_eq!(token_balance(&vault_acc), 0);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_close_market(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (auth_ata, auth_ata_acc),
            (AUTHORITY, auth_acc),
            tok_pair(),
        ],
    );
    let closed_mkt = find_acc(&res, &mkt);
    assert_eq!(closed_mkt.lamports, 0);
    assert!(closed_mkt.data.is_empty());
    assert_eq!(closed_mkt.owner, SYSTEM);

    // Loser Alice can still purge her closed market from UserPortfolio so her portfolio never bricks!
    let (res, _) = exec_ok(
        &mollusk,
        &ix_redeem(mkt, alice_pf, vault, alice_ata, ALICE),
        &[
            (mkt, Account::default()),
            (alice_pf, alice_pf_acc),
            (vault, Account::default()),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            tok_pair(),
        ],
    );
    alice_pf_acc = find_acc(&res, &alice_pf);
    alice_acc = find_acc(&res, &ALICE);

    // Both portfolios close cleanly with tombstone!
    let (res, _) = exec_ok(
        &mollusk,
        &ix_close_portfolio(alice_pf, ALICE),
        &[(alice_pf, alice_pf_acc), (ALICE, alice_acc)],
    );
    let closed_alice = find_acc(&res, &alice_pf);
    assert_eq!(closed_alice.lamports, 0);
    assert!(closed_alice.data.is_empty());
    assert_eq!(closed_alice.owner, SYSTEM);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_close_portfolio(bob_pf, BOB),
        &[(bob_pf, bob_pf_acc), (BOB, bob_acc)],
    );
    let closed_bob = find_acc(&res, &bob_pf);
    assert_eq!(closed_bob.lamports, 0);
    assert!(closed_bob.data.is_empty());
    assert_eq!(closed_bob.owner, SYSTEM);
}

// ---------------------------------------------------------------------------
// 2. Comprehensive Adversarial Exploit Matrix
// ---------------------------------------------------------------------------

#[test]
fn adversarial_exploit_matrix() {
    let mut mollusk = harness(1_000);
    let mkt = market_pda(&AUTHORITY, 2);
    let vault = derive_ata_address(&mkt, &MINT);
    let auth_ata = derive_ata_address(&AUTHORITY, &MINT);
    let alice_ata = derive_ata_address(&ALICE, &MINT);
    let bob_ata = derive_ata_address(&BOB, &MINT);
    let att_ata = derive_ata_address(&ATTACKER, &MINT);
    let alice_pf = portfolio_pda(&ALICE);

    // Reject non-canonical PDA on CreateMarket.
    let (bad_mkt, _) = find_non_canonical_pda(
        &[MARKET_SEED, AUTHORITY.as_ref(), &2u64.to_le_bytes()],
        &PROGRAM,
    );
    let bad_vault = derive_ata_address(&bad_mkt, &MINT);
    assert_rejected_atomically(
        &mollusk,
        &ix_create_market(
            bad_mkt,
            bad_vault,
            AUTHORITY,
            auth_ata,
            2,
            ARBITER,
            5_000,
            600,
            100,
            10_000,
            100_000,
            "Q",
            &["A", "B"],
        ),
        &[
            (bad_mkt, Account::default()),
            (bad_vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
        ProgramError::InvalidSeeds,
        0,
    );

    // Create valid unseeded market first -> test unauthorized AddOutcomes.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            2,
            ARBITER,
            5_000,
            600,
            100,
            10_000,
            0,
            "Exploit test?",
            &["A", "B"],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let mut mkt_acc = find_acc(&res, &mkt);
    let mut vault_acc = find_acc(&res, &vault);
    let mut auth_acc = find_acc(&res, &AUTHORITY);
    let mut auth_ata_acc = find_acc(&res, &auth_ata);

    // Unauthorized AddOutcomes.
    assert_rejected_atomically(
        &mollusk,
        &ix_add_outcomes(mkt, vault, ATTACKER, att_ata, 100_000, &["C"]),
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (ATTACKER, system_account(10_000_000_000)),
            (att_ata, spl_token_account(&MINT, &ATTACKER, 500_000)),
            sys_pair(),
            tok_pair(),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );

    // Seed market with outcome C.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_add_outcomes(mkt, vault, AUTHORITY, auth_ata, 100_000, &["C"]),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (AUTHORITY, auth_acc),
            (auth_ata, auth_ata_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    auth_acc = find_acc(&res, &AUTHORITY);
    auth_ata_acc = find_acc(&res, &auth_ata);

    // Init Alice portfolio.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_init_portfolio(alice_pf, ALICE),
        &[
            (alice_pf, Account::default()),
            (ALICE, system_account(10_000_000_000)),
            sys_pair(),
        ],
    );
    let mut alice_pf_acc = find_acc(&res, &alice_pf);
    let mut alice_acc = find_acc(&res, &ALICE);
    let mut alice_ata_acc = spl_token_account(&MINT, &ALICE, 500_000);

    // Reject trailing garbage bytes on Trade.
    let mut trailing_ix = ix_trade(
        mkt,
        alice_pf,
        vault,
        alice_ata,
        ALICE,
        token_program_id(),
        SIDE_BUY_YES,
        0,
        10_000,
        0,
    );
    trailing_ix.data.push(0x99);
    assert_rejected_atomically(
        &mollusk,
        &trailing_ix,
        &[
            (mkt, mkt_acc.clone()),
            (alice_pf, alice_pf_acc.clone()),
            (vault, vault_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        ProgramError::InvalidInstructionData,
        0,
    );

    // Reject fake token program on Trade.
    assert_rejected_atomically(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            FAKE_TOKEN,
            SIDE_BUY_YES,
            0,
            10_000,
            0,
        ),
        &[
            (mkt, mkt_acc.clone()),
            (alice_pf, alice_pf_acc.clone()),
            (vault, vault_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
            (
                FAKE_TOKEN,
                Account {
                    executable: true,
                    ..Account::default()
                },
            ),
        ],
        ProgramError::IncorrectProgramId,
        0,
    );

    // Reject vault ATA with delegate or close authority set (`VaultHasAuthority`).
    let bad_delegate_vault =
        spl_token_account_with_delegate(&MINT, &mkt, 100_000, Some(&ATTACKER), None);
    assert_rejected_custom(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            10_000,
            0,
        ),
        &[
            (mkt, mkt_acc.clone()),
            (alice_pf, alice_pf_acc.clone()),
            (vault, bad_delegate_vault),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::VaultHasAuthority as u32,
        1, // portfolio grow happened before vault check; entire tx reverted atomically
    );
    let bad_close_vault =
        spl_token_account_with_delegate(&MINT, &mkt, 100_000, None, Some(&ATTACKER));
    assert_rejected_custom(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            10_000,
            0,
        ),
        &[
            (mkt, mkt_acc.clone()),
            (alice_pf, alice_pf_acc.clone()),
            (vault, bad_close_vault),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::VaultHasAuthority as u32,
        1,
    );

    // Execute legitimate BuyYes so Alice holds a live position.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            10_000,
            10_000,
        ),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // Pre-close ProposeOutcome rejected (`MarketNotClosed`).
    assert_rejected_custom(
        &mollusk,
        &ix_propose(mkt, vault, alice_ata, ALICE, Some(0), "too-early"),
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::MarketNotClosed as u32,
        0,
    );

    // Advance past close_ts -> Trade after close rejected (`MarketClosed`).
    set_clock(&mut mollusk, 5_000, 20);
    assert_rejected_custom(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            5_000,
            0,
        ),
        &[
            (mkt, mkt_acc.clone()),
            (alice_pf, alice_pf_acc.clone()),
            (vault, vault_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::MarketClosed as u32,
        0,
    );

    // Alice proposes outcome 0.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_propose(mkt, vault, alice_ata, ALICE, Some(0), "ev1"),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // Self-dispute rejected (`SelfDispute`).
    assert_rejected_custom(
        &mollusk,
        &ix_dispute(mkt, vault, alice_ata, ALICE, "self"),
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::SelfDispute as u32,
        0,
    );

    // Unauthorized UpdateEvidence rejected.
    assert_rejected_atomically(
        &mollusk,
        &ix_update_evidence(mkt, ATTACKER, "spoof"),
        &[
            (mkt, mkt_acc.clone()),
            (ATTACKER, system_account(1_000_000_000)),
            sys_pair(),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );

    // Premature optimistic ResolveMarket rejected (`LivenessNotElapsed`).
    assert_rejected_custom(
        &mollusk,
        &ix_resolve(mkt, vault, alice_ata, ALICE, BOB, Some(0)),
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            (BOB, system_account(1_000_000_000)),
            tok_pair(),
        ],
        MarketError::LivenessNotElapsed as u32,
        0,
    );

    // Post-deadline DisputeOutcome and UpdateEvidence both rejected (`DisputeWindowClosed`).
    advance_clock(&mut mollusk, 600, 10);
    assert_rejected_custom(
        &mollusk,
        &ix_update_evidence(mkt, ALICE, "https://ev/after-deadline"),
        &[
            (mkt, mkt_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
        ],
        MarketError::DisputeWindowClosed as u32,
        0,
    );
    assert_rejected_custom(
        &mollusk,
        &ix_dispute(mkt, vault, bob_ata, BOB, "too-late"),
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (bob_ata, spl_token_account(&MINT, &BOB, 500_000)),
            (BOB, system_account(1_000_000_000)),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::DisputeWindowClosed as u32,
        0,
    );

    // Rewind inside liveness -> Bob disputes -> wrong arbiter rejected -> real arbiter resolves!
    set_clock(&mut mollusk, 5_100, 22);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_dispute(mkt, vault, bob_ata, BOB, "challenge"),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (bob_ata, spl_token_account(&MINT, &BOB, 500_000)),
            (BOB, system_account(1_000_000_000)),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);

    assert_rejected_atomically(
        &mollusk,
        &ix_resolve(mkt, vault, alice_ata, ALICE, ATTACKER, Some(0)),
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            (ATTACKER, system_account(1_000_000_000)),
            tok_pair(),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );

    // Arbiter confirms outcome 0 -> proposer Alice wins bond; passing Bob as bond_recipient/ATA must fail!
    assert_rejected_atomically(
        &mollusk,
        &ix_resolve(mkt, vault, bob_ata, BOB, ARBITER, Some(0)),
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (bob_ata, spl_token_account(&MINT, &BOB, 500_000)),
            (BOB, system_account(1_000_000_000)),
            (ARBITER, system_account(1_000_000_000)),
            tok_pair(),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );

    let (res, _) = exec_ok(
        &mollusk,
        &ix_resolve(mkt, vault, alice_ata, ALICE, ARBITER, Some(0)),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            (ARBITER, system_account(1_000_000_000)),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // Trade after resolve rejected (`MarketNotOpen`).
    set_clock(&mut mollusk, 2_000, 25);
    assert_rejected_custom(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            1_000,
            0,
        ),
        &[
            (mkt, mkt_acc.clone()),
            (alice_pf, alice_pf_acc.clone()),
            (vault, vault_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::MarketNotOpen as u32,
        0,
    );

    // CloseMarket with outstanding claims & before LP withdraw rejected (`MarketNotClosable`).
    assert_rejected_custom(
        &mollusk,
        &ix_close_market(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (auth_ata, auth_ata_acc.clone()),
            (AUTHORITY, auth_acc.clone()),
            tok_pair(),
        ],
        MarketError::MarketNotClosable as u32,
        0,
    );

    // Alice redeems once -> double redeem rejected (`PositionNotFound`)!
    let (res, _) = exec_ok(
        &mollusk,
        &ix_redeem(mkt, alice_pf, vault, alice_ata, ALICE),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    assert_rejected_custom(
        &mollusk,
        &ix_redeem(mkt, alice_pf, vault, alice_ata, ALICE),
        &[
            (mkt, mkt_acc.clone()),
            (alice_pf, alice_pf_acc.clone()),
            (vault, vault_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            tok_pair(),
        ],
        MarketError::PositionNotFound as u32,
        0,
    );

    // Withdraw LP -> CloseMarket -> closed tombstone rejects reuse (`Closed`).
    let (res, _) = exec_ok(
        &mollusk,
        &ix_withdraw_lp(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (auth_ata, auth_ata_acc),
            (AUTHORITY, auth_acc),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    auth_ata_acc = find_acc(&res, &auth_ata);
    auth_acc = find_acc(&res, &AUTHORITY);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_close_market(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (auth_ata, auth_ata_acc),
            (AUTHORITY, auth_acc),
            tok_pair(),
        ],
    );
    let closed_mkt = find_acc(&res, &mkt);
    let closed_vault = find_acc(&res, &vault);
    let auth_ata_after = find_acc(&res, &auth_ata);
    let auth_after = find_acc(&res, &AUTHORITY);
    assert_eq!(closed_mkt.lamports, 0);
    assert!(closed_mkt.data.is_empty());
    assert_eq!(closed_mkt.owner, SYSTEM);
    // Reclaimed closed account rejects reuse with InvalidAccountOwner.
    assert_rejected_atomically(
        &mollusk,
        &ix_withdraw_lp(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, closed_mkt),
            (vault, closed_vault.clone()),
            (auth_ata, auth_ata_after.clone()),
            (AUTHORITY, auth_after.clone()),
            tok_pair(),
        ],
        ProgramError::InvalidAccountOwner,
        0,
    );
    // Same-tx revived [0xFF; 8] tombstone still owned by PROGRAM rejects with ErrorKind::Closed.
    let mut revived = Account::new_with_data(10_000_000, vec![0u8; 32], &PROGRAM);
    revived.data[..8].copy_from_slice(&[0xFF; 8]);
    revived.data[13] = 0x01; // FLAG_CLOSED
    assert_rejected_atomically(
        &mollusk,
        &ix_withdraw_lp(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, revived),
            (vault, closed_vault),
            (auth_ata, auth_ata_after),
            (AUTHORITY, auth_after),
            tok_pair(),
        ],
        Error::from(ErrorKind::Closed).into(),
        0,
    );
}

// ---------------------------------------------------------------------------
// 3. Unbounded NegRisk Normalization Stress Test (`BuyNo` on ALL N outcomes!)
// ---------------------------------------------------------------------------

#[test]
fn negrisk_canonical_normalization_stress_test() {
    let mollusk = harness(1_000);
    let n: u8 = 5;
    let mkt = market_pda(&AUTHORITY, 99);
    let vault = derive_ata_address(&mkt, &MINT);
    let auth_ata = derive_ata_address(&AUTHORITY, &MINT);
    let alice_ata = derive_ata_address(&ALICE, &MINT);
    let alice_pf = portfolio_pda(&ALICE);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            99,
            ARBITER,
            9_000,
            600,
            0,
            1_000,
            500_000,
            "5-way NegRisk stress",
            &["O0", "O1", "O2", "O3", "O4"],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let mut mkt_acc = find_acc(&res, &mkt);
    let mut vault_acc = find_acc(&res, &vault);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_init_portfolio(alice_pf, ALICE),
        &[
            (alice_pf, Account::default()),
            (ALICE, system_account(10_000_000_000)),
            sys_pair(),
        ],
    );
    let mut alice_pf_acc = find_acc(&res, &alice_pf);
    let mut alice_acc = find_acc(&res, &ALICE);
    let mut alice_ata_acc = spl_token_account(&MINT, &ALICE, 5_000_000);

    // Repeat 3 full rounds of BuyNo across ALL 5 outcomes (15 trades -> hits deltas.len() == N repeatedly!).
    for _round in 0..3 {
        for outcome in 0..n {
            let (res, _) = exec_ok(
                &mollusk,
                &ix_trade(
                    mkt,
                    alice_pf,
                    vault,
                    alice_ata,
                    ALICE,
                    token_program_id(),
                    SIDE_BUY_NO,
                    outcome,
                    1_000,
                    500_000,
                ),
                &[
                    (mkt, mkt_acc),
                    (alice_pf, alice_pf_acc),
                    (vault, vault_acc),
                    (alice_ata, alice_ata_acc),
                    (ALICE, alice_acc),
                    sys_pair(),
                    tok_pair(),
                ],
            );
            mkt_acc = find_acc(&res, &mkt);
            alice_pf_acc = find_acc(&res, &alice_pf);
            vault_acc = find_acc(&res, &vault);
            alice_ata_acc = find_acc(&res, &alice_ata);
            alice_acc = find_acc(&res, &ALICE);

            // Assert strict canonical invariant after EVERY single trade!
            Market::verify(&mkt_acc.data).unwrap();
            let mview = Market::open(&mkt_acc.data).unwrap();
            UserPortfolio::verify(&alice_pf_acc.data).unwrap();
            let pf = UserPortfolio::open(&alice_pf_acc.data).unwrap();
            let pos = pf
                .markets()
                .unwrap()
                .get(&to_blubber_addr(mkt))
                .unwrap()
                .unwrap();
            assert!(
                pos.deltas().unwrap().len().unwrap() < u32::from(n),
                "canonical invariant violated: deltas.len() >= outcome_count"
            );
            assert!(
                pos.base_shares() <= mview.total_sets(),
                "unbounded base_shares inflation detected"
            );
        }
    }

    // Release all complete sets in one O(1) instruction.
    let before = token_balance(&alice_ata_acc);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_release(mkt, alice_pf, vault, alice_ata, ALICE, 0),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            tok_pair(),
        ],
    );
    assert!(token_balance(&find_acc(&res, &alice_ata)) > before);
}

// ---------------------------------------------------------------------------
// 3b. Invalid `1 / N` Resolution + Floor-Dust Sweep on CloseMarket
// ---------------------------------------------------------------------------

#[test]
fn invalid_resolution_dust_sweep_and_close() {
    let mut mollusk = harness(1_000);
    let mkt = market_pda(&AUTHORITY, 77);
    let vault = derive_ata_address(&mkt, &MINT);
    let auth_ata = derive_ata_address(&AUTHORITY, &MINT);
    let alice_ata = derive_ata_address(&ALICE, &MINT);
    let bob_ata = derive_ata_address(&BOB, &MINT);
    let alice_pf = portfolio_pda(&ALICE);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            77,
            ARBITER,
            5_000,
            300,
            0,
            5_000,
            100_000,
            "Invalid path?",
            &["A", "B", "C"],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let mut mkt_acc = find_acc(&res, &mkt);
    let mut vault_acc = find_acc(&res, &vault);
    let mut auth_acc = find_acc(&res, &AUTHORITY);
    let mut auth_ata_acc = find_acc(&res, &auth_ata);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_init_portfolio(alice_pf, ALICE),
        &[
            (alice_pf, Account::default()),
            (ALICE, system_account(10_000_000_000)),
            sys_pair(),
        ],
    );
    let mut alice_pf_acc = find_acc(&res, &alice_pf);
    let mut alice_acc = find_acc(&res, &ALICE);
    let mut alice_ata_acc = spl_token_account(&MINT, &ALICE, 500_000);

    // Alice buys YES on outcome 0 (non-multiple-of-3 shares to trigger 1/3 floor dust).
    let (res, _) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            10_001,
            10_001,
        ),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // Propose Invalid (None), advance past liveness, permissionlessly resolve!
    set_clock(&mut mollusk, 5_000, 20);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_propose(mkt, vault, alice_ata, ALICE, None, "cancelled"),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    advance_clock(&mut mollusk, 300, 5);
    let alice_before_bond = token_balance(&alice_ata_acc);
    let alice_lamports_before = alice_acc.lamports;
    let bob_lamports_before = 1_000_000_000u64;
    let (res, _) = exec_ok(
        &mollusk,
        &ix_resolve(mkt, vault, alice_ata, ALICE, BOB, None),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            (BOB, system_account(bob_lamports_before)),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);
    assert_eq!(token_balance(&alice_ata_acc) - alice_before_bond, 5_000);
    assert!(
        alice_acc.lamports > alice_lamports_before,
        "bond_recipient (Alice) must receive refunded resolution SOL rent"
    );
    assert_eq!(
        find_acc(&res, &BOB).lamports,
        bob_lamports_before,
        "third-party keeper (Bob) must NOT siphon SOL rent"
    );
    Market::verify(&mkt_acc.data).unwrap();
    assert!(matches!(
        Market::open(&mkt_acc.data).unwrap().resolution().unwrap(),
        ResolutionStateRef::Invalid
    ));

    // Alice redeems 1/3 per share, LP withdraws, CloseMarket sweeps any floor dust and closes!
    let alice_before_red = token_balance(&alice_ata_acc);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_redeem(mkt, alice_pf, vault, alice_ata, ALICE),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);
    assert!(token_balance(&alice_ata_acc) > alice_before_red);
    Market::verify(&mkt_acc.data).unwrap();
    assert_eq!(Market::open(&mkt_acc.data).unwrap().outstanding_claims(), 0);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_withdraw_lp(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (auth_ata, auth_ata_acc),
            (AUTHORITY, auth_acc),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    auth_ata_acc = find_acc(&res, &auth_ata);
    auth_acc = find_acc(&res, &AUTHORITY);

    let dust = token_balance(&vault_acc);
    assert!(
        dust <= 2,
        "Invalid floor dust should be at most 2 atoms, got {dust}"
    );
    let auth_before_close = token_balance(&auth_ata_acc);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_close_market(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (auth_ata, auth_ata_acc),
            (AUTHORITY, auth_acc),
            tok_pair(),
        ],
    );
    assert_eq!(
        token_balance(&find_acc(&res, &auth_ata)) - auth_before_close,
        dust
    );
    let closed_inv = find_acc(&res, &mkt);
    assert_eq!(closed_inv.lamports, 0);
    assert!(closed_inv.data.is_empty());
    assert_eq!(closed_inv.owner, SYSTEM);
    let _ = bob_ata;

    let (res, _) = exec_ok(
        &mollusk,
        &ix_close_portfolio(alice_pf, ALICE),
        &[(alice_pf, alice_pf_acc), (ALICE, alice_acc)],
    );
    let closed_pf = find_acc(&res, &alice_pf);
    assert_eq!(closed_pf.lamports, 0);
    assert!(closed_pf.data.is_empty());
    assert_eq!(closed_pf.owner, SYSTEM);
}

// ---------------------------------------------------------------------------
// 4. Live N = 100 Market + dataSlice < 1 KiB + SBF v3 CU Benchmark Table
// ---------------------------------------------------------------------------

fn bench_for_n(n: u8, market_id: u64) -> [u64; 7] {
    let mut mollusk = harness(1_000);
    let mkt = market_pda(&AUTHORITY, market_id);
    let vault = derive_ata_address(&mkt, &MINT);
    let auth_ata = derive_ata_address(&AUTHORITY, &MINT);
    let alice_ata = derive_ata_address(&ALICE, &MINT);
    let alice_pf = portfolio_pda(&ALICE);

    let labels_owned: Vec<String> = (0..n).map(|i| format!("Opt-{i:03}")).collect();
    let labels_ref: Vec<&str> = labels_owned.iter().map(String::as_str).collect();

    let first_batch = labels_ref.len().min(25);
    let single_tx_seed = if first_batch == labels_ref.len() {
        1_000_000
    } else {
        0
    };

    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            market_id,
            ARBITER,
            5_000,
            600,
            100,
            10_000,
            single_tx_seed,
            "Benchmark market",
            &labels_ref[..first_batch],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 100_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 10_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let mut mkt_acc = find_acc(&res, &mkt);
    let mut vault_acc = find_acc(&res, &vault);
    let mut auth_acc = find_acc(&res, &AUTHORITY);
    let mut auth_ata_acc = find_acc(&res, &auth_ata);

    let mut offset = first_batch;
    while offset < labels_ref.len() {
        let end = (offset + 25).min(labels_ref.len());
        let seed = if end == labels_ref.len() {
            1_000_000
        } else {
            0
        };
        let (res, _) = exec_ok(
            &mollusk,
            &ix_add_outcomes(
                mkt,
                vault,
                AUTHORITY,
                auth_ata,
                seed,
                &labels_ref[offset..end],
            ),
            &[
                (mkt, mkt_acc),
                (vault, vault_acc),
                (AUTHORITY, auth_acc),
                (auth_ata, auth_ata_acc),
                sys_pair(),
                tok_pair(),
            ],
        );
        mkt_acc = find_acc(&res, &mkt);
        vault_acc = find_acc(&res, &vault);
        auth_acc = find_acc(&res, &AUTHORITY);
        auth_ata_acc = find_acc(&res, &auth_ata);
        offset = end;
    }

    // Verify N = 100 live dataSlice < 1 KiB!
    if n == 100 {
        let slice_len = 197 + 4 + 8 * 100;
        assert_eq!(slice_len, 1_001);
        assert!(mkt_acc.data.len() >= slice_len);
        let list_len = u32::from_le_bytes(mkt_acc.data[197..201].try_into().unwrap());
        assert_eq!(list_len, 100);
        let last_outcome_reserve = u64::from_le_bytes(
            mkt_acc.data[201 + 99 * 8..201 + 100 * 8]
                .try_into()
                .unwrap(),
        );
        assert_eq!(last_outcome_reserve, 1_000_000);
    }

    let (res, _) = exec_ok(
        &mollusk,
        &ix_init_portfolio(alice_pf, ALICE),
        &[
            (alice_pf, Account::default()),
            (ALICE, system_account(10_000_000_000)),
            sys_pair(),
        ],
    );
    let mut alice_pf_acc = find_acc(&res, &alice_pf);
    let mut alice_acc = find_acc(&res, &ALICE);
    let mut alice_ata_acc = spl_token_account(&MINT, &ALICE, 10_000_000);

    // 1. BuyYes
    let (res, cu_buy_yes) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            20_000,
            0,
        ),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // 2. BuyNo (drain = 1_000 works cleanly across N = 2..100 with 1_000_000 liquidity!)
    let (res, cu_buy_no) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_NO,
            1,
            1_000,
            5_000_000,
        ),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // 3. SellYes
    let (res, cu_sell_yes) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_SELL_YES,
            0,
            500,
            5_000_000,
        ),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // BuyNo on outcome 0 too so Alice has releasable complete sets for ReleaseCollateral benchmark.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_NO,
            0,
            500,
            5_000_000,
        ),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // 4. ReleaseCollateral
    let (res, cu_release) = exec_ok(
        &mollusk,
        &ix_release(mkt, alice_pf, vault, alice_ata, ALICE, 0),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // 5. Propose -> UpdateEvidence -> Resolve -> Redeem
    set_clock(&mut mollusk, 5_000, 20);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_propose(mkt, vault, alice_ata, ALICE, Some(0), "https://ev/v1"),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    let (res, cu_update_ev) = exec_ok(
        &mollusk,
        &ix_update_evidence(mkt, ALICE, "https://ev/v2-longer-proof-uri"),
        &[(mkt, mkt_acc), (ALICE, alice_acc), sys_pair()],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_acc = find_acc(&res, &ALICE);

    advance_clock(&mut mollusk, 600, 10);
    let (res, cu_resolve) = exec_ok(
        &mollusk,
        &ix_resolve(mkt, vault, alice_ata, ALICE, BOB, Some(0)),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            (BOB, system_account(1_000_000_000)),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);
    Market::verify(&mkt_acc.data).unwrap();
    assert!(matches!(
        Market::open(&mkt_acc.data).unwrap().resolution().unwrap(),
        ResolutionStateRef::Resolved { winner: 0 }
    ));

    let (_, cu_redeem) = exec_ok(
        &mollusk,
        &ix_redeem(mkt, alice_pf, vault, alice_ata, ALICE),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            tok_pair(),
        ],
    );

    [
        cu_buy_yes,
        cu_buy_no,
        cu_sell_yes,
        cu_release,
        cu_update_ev,
        cu_resolve,
        cu_redeem,
    ]
}

#[test]
fn sbf_v3_cu_benchmark_table() {
    let n2 = bench_for_n(2, 102);
    let n10 = bench_for_n(10, 110);
    let n50 = bench_for_n(50, 150);
    let n100 = bench_for_n(100, 200);

    let mut table = CuTable::new(
        "08-prediction-market SBF v3 Compute Units",
        &["N = 2", "N = 10", "N = 50", "N = 100"],
    );
    let labels = [
        "Trade::BuyYes",
        "Trade::BuyNo",
        "Trade::SellYes",
        "ReleaseCollateral",
        "UpdateEvidence (0 B shift)",
        "ResolveMarket",
        "Redeem",
    ];
    for (i, label) in labels.iter().enumerate() {
        table.row(*label, &[n2[i], n10[i], n50[i], n100[i]]);
    }
    println!("{}", table.render_markdown());
}

// ---------------------------------------------------------------------------
// 5. Security Regression Tests (Incarnation Binding, Dust Griefing, Rent Siphon, 128 Outcomes)
// ---------------------------------------------------------------------------

#[test]
fn recreated_market_pda_cannot_drain_vault() {
    let mut mollusk = harness(1_000);
    let mkt = market_pda(&AUTHORITY, 500);
    let vault = derive_ata_address(&mkt, &MINT);
    let auth_ata = derive_ata_address(&AUTHORITY, &MINT);
    let alice_ata = derive_ata_address(&ALICE, &MINT);
    let bob_ata = derive_ata_address(&BOB, &MINT);
    let alice_pf = portfolio_pda(&ALICE);
    let bob_pf = portfolio_pda(&BOB);

    // Incarnation #1 (slot 10): Alice buys outcome 0 (winner), Bob buys outcome 1 (loser).
    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            500,
            ARBITER,
            5_000,
            300,
            0,
            5_000,
            100_000,
            "Incarnation 1",
            &["Yes", "No"],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 5_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let mut mkt_acc = find_acc(&res, &mkt);
    let mut vault_acc = find_acc(&res, &vault);
    let mut auth_acc = find_acc(&res, &AUTHORITY);
    let mut auth_ata_acc = find_acc(&res, &auth_ata);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_init_portfolio(alice_pf, ALICE),
        &[
            (alice_pf, Account::default()),
            (ALICE, system_account(10_000_000_000)),
            sys_pair(),
        ],
    );
    let mut alice_pf_acc = find_acc(&res, &alice_pf);
    let mut alice_acc = find_acc(&res, &ALICE);
    let mut alice_ata_acc = spl_token_account(&MINT, &ALICE, 500_000);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_init_portfolio(bob_pf, BOB),
        &[
            (bob_pf, Account::default()),
            (BOB, system_account(10_000_000_000)),
            sys_pair(),
        ],
    );
    let mut bob_pf_acc = find_acc(&res, &bob_pf);
    let mut bob_acc = find_acc(&res, &BOB);
    let mut bob_ata_acc = spl_token_account(&MINT, &BOB, 500_000);

    // Alice buys YES on 0; Bob buys YES on 1.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            20_000,
            0,
        ),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt,
            bob_pf,
            vault,
            bob_ata,
            BOB,
            token_program_id(),
            SIDE_BUY_YES,
            1,
            30_000,
            0,
        ),
        &[
            (mkt, mkt_acc),
            (bob_pf, bob_pf_acc),
            (vault, vault_acc),
            (bob_ata, bob_ata_acc),
            (BOB, bob_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    bob_pf_acc = find_acc(&res, &bob_pf);
    vault_acc = find_acc(&res, &vault);
    bob_ata_acc = find_acc(&res, &bob_ata);
    bob_acc = find_acc(&res, &BOB);

    // Settle to outcome 0 -> Alice redeems -> LP withdraws -> CloseMarket (Bob keeps stale losing pos!).
    set_clock(&mut mollusk, 5_000, 20);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_propose(mkt, vault, alice_ata, ALICE, Some(0), "v1"),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    advance_clock(&mut mollusk, 300, 5);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_resolve(mkt, vault, alice_ata, ALICE, ALICE, Some(0)),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_redeem(mkt, alice_pf, vault, alice_ata, ALICE),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_withdraw_lp(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (auth_ata, auth_ata_acc),
            (AUTHORITY, auth_acc),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    auth_ata_acc = find_acc(&res, &auth_ata);
    auth_acc = find_acc(&res, &AUTHORITY);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_close_market(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (auth_ata, auth_ata_acc),
            (AUTHORITY, auth_acc),
            tok_pair(),
        ],
    );
    auth_ata_acc = find_acc(&res, &auth_ata);
    auth_acc = find_acc(&res, &AUTHORITY);

    // Incarnation #2 at the EXACT same PDA `(AUTHORITY, 500)` on a newer slot (slot 50)!
    set_clock(&mut mollusk, 6_000, 50);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            500,
            ARBITER,
            10_000,
            300,
            0,
            5_000,
            500_000,
            "Incarnation 2",
            &["Yes", "No"],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, auth_acc),
            (auth_ata, auth_ata_acc),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let recreated_mkt_acc = find_acc(&res, &mkt);
    let recreated_vault_acc = find_acc(&res, &vault);
    assert_eq!(token_balance(&recreated_vault_acc), 500_000);

    // Attack 1: Bob tries to SellYes his stale incarnation #1 shares into incarnation #2 -> REJECTED!
    assert_rejected_custom(
        &mollusk,
        &ix_trade(
            mkt,
            bob_pf,
            vault,
            bob_ata,
            BOB,
            token_program_id(),
            SIDE_SELL_YES,
            1,
            1_000,
            100_000,
        ),
        &[
            (mkt, recreated_mkt_acc.clone()),
            (bob_pf, bob_pf_acc.clone()),
            (vault, recreated_vault_acc.clone()),
            (bob_ata, bob_ata_acc.clone()),
            (BOB, bob_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::InsufficientShares as u32,
        0,
    );

    // Attack 2: Bob tries ReleaseCollateral against incarnation #2 -> REJECTED (`PositionNotFound`)!
    assert_rejected_custom(
        &mollusk,
        &ix_release(mkt, bob_pf, vault, bob_ata, BOB, 0),
        &[
            (mkt, recreated_mkt_acc.clone()),
            (bob_pf, bob_pf_acc.clone()),
            (vault, recreated_vault_acc.clone()),
            (bob_ata, bob_ata_acc.clone()),
            (BOB, bob_acc.clone()),
            tok_pair(),
        ],
        MarketError::PositionNotFound as u32,
        0,
    );

    // Legitimate cleanup: Bob calls Redeem against live incarnation #2 -> purges stale entry, 0 USDC moved!
    let bob_usdc_before = token_balance(&bob_ata_acc);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_redeem(mkt, bob_pf, vault, bob_ata, BOB),
        &[
            (mkt, recreated_mkt_acc),
            (bob_pf, bob_pf_acc),
            (vault, recreated_vault_acc),
            (bob_ata, bob_ata_acc),
            (BOB, bob_acc),
            tok_pair(),
        ],
    );
    assert_eq!(token_balance(&find_acc(&res, &bob_ata)), bob_usdc_before);
    assert_eq!(token_balance(&find_acc(&res, &vault)), 500_000);
    let bob_pf_after = find_acc(&res, &bob_pf);
    UserPortfolio::verify(&bob_pf_after.data).unwrap();
    let pf_after = UserPortfolio::open(&bob_pf_after.data).unwrap();
    assert_eq!(pf_after.markets().unwrap().len().unwrap(), 0);
}

#[test]
fn dust_griefed_closed_market_pda_allows_redeem_and_close_portfolio() {
    let mollusk = harness(1_000);
    let mkt = market_pda(&AUTHORITY, 501);
    let vault = derive_ata_address(&mkt, &MINT);
    let auth_ata = derive_ata_address(&AUTHORITY, &MINT);
    let alice_ata = derive_ata_address(&ALICE, &MINT);
    let alice_pf = portfolio_pda(&ALICE);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            501,
            ARBITER,
            5_000,
            300,
            0,
            5_000,
            100_000,
            "Dust test",
            &["Win", "Lose"],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let mkt_acc = find_acc(&res, &mkt);
    let vault_acc = find_acc(&res, &vault);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_init_portfolio(alice_pf, ALICE),
        &[
            (alice_pf, Account::default()),
            (ALICE, system_account(10_000_000_000)),
            sys_pair(),
        ],
    );
    let mut alice_pf_acc = find_acc(&res, &alice_pf);
    let mut alice_acc = find_acc(&res, &ALICE);
    let mut alice_ata_acc = spl_token_account(&MINT, &ALICE, 500_000);

    // Alice buys losing outcome 1.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            1,
            5_000,
            0,
        ),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    alice_pf_acc = find_acc(&res, &alice_pf);
    alice_acc = find_acc(&res, &ALICE);
    alice_ata_acc = find_acc(&res, &alice_ata);

    // Simulate closed Market PDA griefed with rent-exempt SOL dust (`1_000_000` lamports, System-owned, empty data).
    let dust_griefed_mkt = system_account(1_000_000);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_redeem(mkt, alice_pf, vault, alice_ata, ALICE),
        &[
            (mkt, dust_griefed_mkt),
            (alice_pf, alice_pf_acc),
            (vault, Account::default()),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            tok_pair(),
        ],
    );
    alice_pf_acc = find_acc(&res, &alice_pf);
    alice_acc = find_acc(&res, &ALICE);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_close_portfolio(alice_pf, ALICE),
        &[(alice_pf, alice_pf_acc), (ALICE, alice_acc)],
    );
    let closed_pf = find_acc(&res, &alice_pf);
    assert_eq!(closed_pf.lamports, 0);
    assert!(closed_pf.data.is_empty());
    assert_eq!(closed_pf.owner, SYSTEM);
}

#[test]
fn dispute_no_rent_siphon_and_zero_bond_rejected() {
    let mut mollusk = harness(1_000);
    let mkt = market_pda(&AUTHORITY, 502);
    let vault = derive_ata_address(&mkt, &MINT);
    let auth_ata = derive_ata_address(&AUTHORITY, &MINT);
    let alice_ata = derive_ata_address(&ALICE, &MINT);
    let bob_ata = derive_ata_address(&BOB, &MINT);

    // Zero bond must be rejected (`ZeroAmount`).
    assert_rejected_custom(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            502,
            ARBITER,
            5_000,
            600,
            0,
            0,
            100_000,
            "Zero bond?",
            &["A", "B"],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
        MarketError::ZeroAmount as u32,
        0,
    );

    // Create valid market, propose with max 256-byte evidence_uri, dispute with 1-byte reason.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            502,
            ARBITER,
            5_000,
            600,
            0,
            10_000,
            100_000,
            "Dispute rent test",
            &["A", "B"],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let mut mkt_acc = find_acc(&res, &mkt);
    let mut vault_acc = find_acc(&res, &vault);

    set_clock(&mut mollusk, 5_000, 20);
    let long_uri = "E".repeat(256);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_propose(mkt, vault, alice_ata, ALICE, Some(0), &long_uri),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, spl_token_account(&MINT, &ALICE, 100_000)),
            (ALICE, system_account(10_000_000_000)),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);

    let bob_before_lamports = 10_000_000_000u64;
    let (res, _) = exec_ok(
        &mollusk,
        &ix_dispute(mkt, vault, bob_ata, BOB, "X"),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (bob_ata, spl_token_account(&MINT, &BOB, 100_000)),
            (BOB, system_account(bob_before_lamports)),
            sys_pair(),
            tok_pair(),
        ],
    );
    assert_eq!(
        find_acc(&res, &BOB).lamports,
        bob_before_lamports,
        "DisputeOutcome must never siphon proposer's SOL rent to disputer"
    );
}

#[test]
fn single_tx_128_outcomes_and_lifecycle_edge_guards() {
    let mut mollusk = harness(1_000);
    let mkt128 = market_pda(&AUTHORITY, 503);
    let vault128 = derive_ata_address(&mkt128, &MINT);
    let auth_ata = derive_ata_address(&AUTHORITY, &MINT);
    let alice_ata = derive_ata_address(&ALICE, &MINT);
    let alice_pf = portfolio_pda(&ALICE);

    // 1. Single-tx CreateMarket with 128 3-byte labels + pre-funded 1-lamport PDA + pre-created vault ATA!
    let labels_128_owned: Vec<String> = (0u8..128).map(|i| format!("O{i:02x}")).collect();
    let labels_128: Vec<&str> = labels_128_owned.iter().map(String::as_str).collect();
    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt128,
            vault128,
            AUTHORITY,
            auth_ata,
            503,
            ARBITER,
            5_000,
            600,
            100,
            10_000,
            100_000,
            "128 outcomes",
            &labels_128,
        ),
        &[
            (mkt128, system_account(1)), // 1-lamport pre-fund griefing defense
            (vault128, spl_token_account(&MINT, &mkt128, 0)), // pre-created ATA defense
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let mkt128_acc = find_acc(&res, &mkt128);
    let vault128_acc = find_acc(&res, &vault128);
    let auth_acc = find_acc(&res, &AUTHORITY);
    let auth_ata_acc = find_acc(&res, &auth_ata);
    Market::verify(&mkt128_acc.data).unwrap();
    assert_eq!(Market::open(&mkt128_acc.data).unwrap().outcome_count(), 128);

    // 2. Re-seeding an already-seeded market via AddOutcomes is rejected (`MarketAlreadySeeded`).
    assert_rejected_custom(
        &mollusk,
        &ix_add_outcomes(mkt128, vault128, AUTHORITY, auth_ata, 100_000, &[]),
        &[
            (mkt128, mkt128_acc.clone()),
            (vault128, vault128_acc.clone()),
            (AUTHORITY, auth_acc.clone()),
            (auth_ata, auth_ata_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::MarketAlreadySeeded as u32,
        0,
    );

    // 3. Unseeded market rejects Trade (`MarketNotSeeded`) and ProposeOutcome (`MarketNotSeeded`).
    let mkt_un = market_pda(&AUTHORITY, 504);
    let vault_un = derive_ata_address(&mkt_un, &MINT);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt_un,
            vault_un,
            AUTHORITY,
            auth_ata,
            504,
            ARBITER,
            5_000,
            600,
            100,
            10_000,
            0,
            "Unseeded",
            &["A", "B"],
        ),
        &[
            (mkt_un, Account::default()),
            (vault_un, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, auth_acc),
            (auth_ata, auth_ata_acc),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let mkt_un_acc = find_acc(&res, &mkt_un);
    let vault_un_acc = find_acc(&res, &vault_un);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_init_portfolio(alice_pf, ALICE),
        &[
            (alice_pf, Account::default()),
            (ALICE, system_account(10_000_000_000)),
            sys_pair(),
        ],
    );
    let mut alice_pf_acc = find_acc(&res, &alice_pf);
    let mut alice_acc = find_acc(&res, &ALICE);
    let alice_ata_acc = spl_token_account(&MINT, &ALICE, 500_000);

    assert_rejected_custom(
        &mollusk,
        &ix_trade(
            mkt_un,
            alice_pf,
            vault_un,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            5_000,
            0,
        ),
        &[
            (mkt_un, mkt_un_acc.clone()),
            (alice_pf, alice_pf_acc.clone()),
            (vault_un, vault_un_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::MarketNotSeeded as u32,
        0,
    );

    set_clock(&mut mollusk, 5_000, 20);
    assert_rejected_custom(
        &mollusk,
        &ix_propose(mkt_un, vault_un, alice_ata, ALICE, Some(0), "ev"),
        &[
            (mkt_un, mkt_un_acc),
            (vault_un, vault_un_acc),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::MarketNotSeeded as u32,
        0,
    );

    // 4. Duplicate account aliasing rejected (`DuplicateAccount`).
    set_clock(&mut mollusk, 1_000, 10);
    assert_rejected_atomically(
        &mollusk,
        &ix_trade(
            mkt128,
            mkt128,
            vault128,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            5_000,
            0,
        ),
        &[
            (mkt128, mkt128_acc.clone()),
            (vault128, vault128_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        Error::from(ErrorKind::DuplicateAccount).into(),
        0,
    );

    // 5. Non-empty portfolio rejects ClosePortfolio (`PortfolioNotEmpty`).
    let (res, _) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt128,
            alice_pf,
            vault128,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            500,
            0,
        ),
        &[
            (mkt128, mkt128_acc),
            (alice_pf, alice_pf_acc),
            (vault128, vault128_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    alice_pf_acc = find_acc(&res, &alice_pf);
    alice_acc = find_acc(&res, &ALICE);
    assert_rejected_custom(
        &mollusk,
        &ix_close_portfolio(alice_pf, ALICE),
        &[(alice_pf, alice_pf_acc), (ALICE, alice_acc)],
        MarketError::PortfolioNotEmpty as u32,
        0,
    );
}

// ---------------------------------------------------------------------------
// 6. Security Regressions (Empty Evidence, Rent MEV, Duplicate Labels, Invalid Dust Close)
// ---------------------------------------------------------------------------

#[test]
fn evidence_labels_rent_mev_and_invalid_sub_n_dust_close() {
    let mut mollusk = harness(1_000);
    let mkt = market_pda(&AUTHORITY, 505);
    let vault = derive_ata_address(&mkt, &MINT);
    let auth_ata = derive_ata_address(&AUTHORITY, &MINT);
    let alice_ata = derive_ata_address(&ALICE, &MINT);
    let bob_ata = derive_ata_address(&BOB, &MINT);
    let alice_pf = portfolio_pda(&ALICE);

    // 1. Intra-batch duplicate outcome labels rejected (`InvalidOutcome`).
    assert_rejected_custom(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            505,
            ARBITER,
            5_000,
            600,
            0,
            5_000,
            100_000,
            "Dup intra-batch?",
            &["Alpha", "Alpha"],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
        MarketError::InvalidOutcome as u32,
        0,
    );

    // Create unseeded market with ["Alpha", "Beta"], then verify cross-tx duplicate rejected.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            505,
            ARBITER,
            5_000,
            600,
            0,
            5_000,
            0,
            "Edge-case market test?",
            &["Alpha", "Beta"],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let mut mkt_acc = find_acc(&res, &mkt);
    let mut vault_acc = find_acc(&res, &vault);
    let mut auth_acc = find_acc(&res, &AUTHORITY);
    let mut auth_ata_acc = find_acc(&res, &auth_ata);

    // 2. Cross-tx duplicate label rejected (`InvalidOutcome`).
    assert_rejected_custom(
        &mollusk,
        &ix_add_outcomes(mkt, vault, AUTHORITY, auth_ata, 0, &["Beta"]),
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (AUTHORITY, auth_acc.clone()),
            (auth_ata, auth_ata_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::InvalidOutcome as u32,
        0,
    );

    // 3. Expired unseeded AddOutcomes rejected (`InvalidCloseTs`).
    set_clock(&mut mollusk, 5_000, 15);
    assert_rejected_custom(
        &mollusk,
        &ix_add_outcomes(mkt, vault, AUTHORITY, auth_ata, 0, &["Gamma"]),
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (AUTHORITY, auth_acc.clone()),
            (auth_ata, auth_ata_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::InvalidCloseTs as u32,
        0,
    );

    // Rewind before close_ts, append unique "Gamma" and seed with 100_000 USDC.
    set_clock(&mut mollusk, 1_000, 16);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_add_outcomes(mkt, vault, AUTHORITY, auth_ata, 100_000, &["Gamma"]),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (AUTHORITY, auth_acc),
            (auth_ata, auth_ata_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    auth_acc = find_acc(&res, &AUTHORITY);
    auth_ata_acc = find_acc(&res, &auth_ata);

    // Init Alice portfolio and buy 1 unit of USDC -> exactly 2 YES shares in 3-outcome market (< N)!
    let (res, _) = exec_ok(
        &mollusk,
        &ix_init_portfolio(alice_pf, ALICE),
        &[
            (alice_pf, Account::default()),
            (ALICE, system_account(10_000_000_000)),
            sys_pair(),
        ],
    );
    let mut alice_pf_acc = find_acc(&res, &alice_pf);
    let mut alice_acc = find_acc(&res, &ALICE);
    let mut alice_ata_acc = spl_token_account(&MINT, &ALICE, 100_000);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_trade(
            mkt,
            alice_pf,
            vault,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            1,
            1,
        ),
        &[
            (mkt, mkt_acc),
            (alice_pf, alice_pf_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    alice_pf_acc = find_acc(&res, &alice_pf);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // 4. Empty evidence_uri rejected on ProposeOutcome (`InvalidStringLen`).
    set_clock(&mut mollusk, 5_000, 20);
    assert_rejected_custom(
        &mollusk,
        &ix_propose(mkt, vault, alice_ata, ALICE, None, ""),
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
            tok_pair(),
        ],
        MarketError::InvalidStringLen as u32,
        0,
    );

    // Propose Invalid with long evidence_uri so ResolveMarket frees significant SOL rent.
    let long_ev = "https://evidence.example/".to_string() + &"a".repeat(200);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_propose(mkt, vault, alice_ata, ALICE, None, &long_ev),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);

    // 5. Empty evidence_uri rejected on UpdateEvidence (`InvalidStringLen`).
    assert_rejected_custom(
        &mollusk,
        &ix_update_evidence(mkt, ALICE, ""),
        &[
            (mkt, mkt_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
        ],
        MarketError::InvalidStringLen as u32,
        0,
    );

    // 6. Post-liveness UpdateEvidence rejected (`DisputeWindowClosed`).
    advance_clock(&mut mollusk, 600, 10);
    assert_rejected_custom(
        &mollusk,
        &ix_update_evidence(mkt, ALICE, "https://evidence.example/late"),
        &[
            (mkt, mkt_acc.clone()),
            (ALICE, alice_acc.clone()),
            sys_pair(),
        ],
        MarketError::DisputeWindowClosed as u32,
        0,
    );

    // 7. Permissionless ResolveMarket by third-party BOB rejects wrong bond_recipient (BOB != ALICE).
    assert_rejected_atomically(
        &mollusk,
        &ix_resolve(mkt, vault, alice_ata, BOB, BOB, None),
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (BOB, system_account(1_000_000_000)),
            tok_pair(),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );

    // Permissionless ResolveMarket by BOB refunds SOL rent to bond_recipient == ALICE, NOT BOB!
    let alice_sol_before = alice_acc.lamports;
    let bob_sol_before = 1_000_000_000u64;
    let (res, _) = exec_ok(
        &mollusk,
        &ix_resolve(mkt, vault, alice_ata, ALICE, BOB, None),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            (BOB, system_account(bob_sol_before)),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    alice_ata_acc = find_acc(&res, &alice_ata);
    alice_acc = find_acc(&res, &ALICE);
    assert!(
        alice_acc.lamports > alice_sol_before,
        "proposer (bond_recipient) must recover resolution SOL rent"
    );
    assert_eq!(
        find_acc(&res, &BOB).lamports,
        bob_sol_before,
        "third-party keeper must not siphon SOL rent"
    );

    // 8. Verify 0 < outstanding_claims < N (2 < 3): LP withdraws and CloseMarket succeeds
    //    even while Alice's 0-payout dust position is unredeemed!
    Market::verify(&mkt_acc.data).unwrap();
    let outstanding = Market::open(&mkt_acc.data).unwrap().outstanding_claims();
    assert!(
        outstanding > 0 && outstanding < 3,
        "expected 0 < outstanding_claims < 3, got {outstanding}"
    );

    let (res, _) = exec_ok(
        &mollusk,
        &ix_withdraw_lp(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (auth_ata, auth_ata_acc),
            (AUTHORITY, auth_acc),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    auth_ata_acc = find_acc(&res, &auth_ata);
    auth_acc = find_acc(&res, &AUTHORITY);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_close_market(mkt, vault, auth_ata, AUTHORITY),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (auth_ata, auth_ata_acc),
            (AUTHORITY, auth_acc),
            tok_pair(),
        ],
    );
    assert_eq!(find_acc(&res, &mkt).owner, SYSTEM);
    let _ = bob_ata;

    // Alice can still purge her 0-payout closed-market entry and close her portfolio cleanly.
    let (res, _) = exec_ok(
        &mollusk,
        &ix_redeem(mkt, alice_pf, vault, alice_ata, ALICE),
        &[
            (mkt, Account::default()),
            (alice_pf, alice_pf_acc),
            (vault, Account::default()),
            (alice_ata, alice_ata_acc),
            (ALICE, alice_acc),
            tok_pair(),
        ],
    );
    alice_pf_acc = find_acc(&res, &alice_pf);
    alice_acc = find_acc(&res, &ALICE);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_close_portfolio(alice_pf, ALICE),
        &[(alice_pf, alice_pf_acc), (ALICE, alice_acc)],
    );
    assert_eq!(find_acc(&res, &alice_pf).owner, SYSTEM);
}

// ---------------------------------------------------------------------------
// 7. Security Regression: Executable bond_recipient vs Read-Only EOA
// ---------------------------------------------------------------------------

#[test]
fn executable_bond_recipient_unbricks_resolve_while_readonly_eoa_rejected() {
    let mut mollusk = harness(1_000);
    let mkt = market_pda(&AUTHORITY, 506);
    let vault = derive_ata_address(&mkt, &MINT);
    let auth_ata = derive_ata_address(&AUTHORITY, &MINT);
    let alice_ata = derive_ata_address(&ALICE, &MINT);

    let (res, _) = exec_ok(
        &mollusk,
        &ix_create_market(
            mkt,
            vault,
            AUTHORITY,
            auth_ata,
            506,
            ARBITER,
            5_000,
            300,
            0,
            5_000,
            100_000,
            "Executable proposer DoS test",
            &["Yes", "No"],
        ),
        &[
            (mkt, Account::default()),
            (vault, Account::default()),
            (MINT, spl_mint_account(&AUTHORITY, 10_000_000, 6)),
            (AUTHORITY, system_account(10_000_000_000)),
            (auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000)),
            sys_pair(),
            tok_pair(),
            ata_pair(),
        ],
    );
    let mut mkt_acc = find_acc(&res, &mkt);
    let mut vault_acc = find_acc(&res, &vault);

    // Alice proposes with a long evidence URI after close_ts, then liveness elapses.
    set_clock(&mut mollusk, 5_000, 20);
    let long_ev = "https://evidence.example/".to_string() + &"z".repeat(180);
    let (res, _) = exec_ok(
        &mollusk,
        &ix_propose(mkt, vault, alice_ata, ALICE, Some(0), &long_ev),
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, spl_token_account(&MINT, &ALICE, 100_000)),
            (ALICE, system_account(10_000_000_000)),
            sys_pair(),
            tok_pair(),
        ],
    );
    mkt_acc = find_acc(&res, &mkt);
    vault_acc = find_acc(&res, &vault);
    let alice_ata_acc = find_acc(&res, &alice_ata);
    let alice_acc = find_acc(&res, &ALICE);

    advance_clock(&mut mollusk, 300, 5);

    // Build a ResolveMarket ix where bond_recipient (index 3) is READONLY.
    let mut ro_resolve = ix_resolve(mkt, vault, alice_ata, ALICE, BOB, Some(0));
    ro_resolve.accounts[3] = AccountMeta::new_readonly(ALICE, false);

    // 1. Non-executable EOA bond_recipient passed read-only MUST still be rejected (`NotWritable`),
    //    so a keeper cannot pass an honest proposer read-only to deny their SOL rent refund.
    assert_rejected_atomically(
        &mollusk,
        &ro_resolve,
        &[
            (mkt, mkt_acc.clone()),
            (vault, vault_acc.clone()),
            (alice_ata, alice_ata_acc.clone()),
            (ALICE, alice_acc),
            (BOB, system_account(1_000_000_000)),
            tok_pair(),
        ],
        Error::from(ErrorKind::NotWritable).into(),
        0,
    );

    // 2. If proposer later deployed a BPF program at ALICE (`executable = true`, `writable = false`),
    //    ResolveMarket MUST still succeed via `RefundPolicy::Keep` (cannot brick market TVL!).
    let mkt_lamports_before = mkt_acc.lamports;
    let exec_alice = Account {
        lamports: 1_000_000_000,
        executable: true,
        ..Account::default()
    };
    let (res, _) = exec_ok(
        &mollusk,
        &ro_resolve,
        &[
            (mkt, mkt_acc),
            (vault, vault_acc),
            (alice_ata, alice_ata_acc),
            (ALICE, exec_alice),
            (BOB, system_account(1_000_000_000)),
            tok_pair(),
        ],
    );
    let mkt_after = find_acc(&res, &mkt);
    assert_eq!(mkt_after.lamports, mkt_lamports_before);
    Market::verify(&mkt_after.data).unwrap();
    assert!(matches!(
        Market::open(&mkt_after.data).unwrap().resolution().unwrap(),
        ResolutionStateRef::Resolved { winner: 0 }
    ));
    assert_eq!(token_balance(&find_acc(&res, &alice_ata)), 100_000);
}

/// Verification: `test_support::Harness` passes all probes (including SPL Token /
/// Token-2022 vault checks and surplus-SOL siphon protection) on `08-prediction-market`.
#[test]
fn harness_audit_vault_and_rent_probes_pass() {
    use test_support::{Harness, Hint, SchemaSpec};

    let mut h = Harness::new(
        PROGRAM,
        "blubber_example_prediction_market",
        &[
            SchemaSpec::of::<Market>(),
            SchemaSpec::of::<UserPortfolio>(),
        ],
    );
    set_clock(&mut h.ctx.mollusk, 1_000, 10);
    let mkt = market_pda(&AUTHORITY, 1);
    let vault_ata = derive_ata_address(&mkt, &MINT);
    let auth_ata = derive_ata_address(&AUTHORITY, &MINT);
    let alice_p = portfolio_pda(&ALICE);
    let alice_ata = derive_ata_address(&ALICE, &MINT);

    h.fund(AUTHORITY, 200_000_000);
    h.fund(ALICE, 200_000_000);
    h.put(MINT, spl_mint_account(&AUTHORITY, 2_000_000, 6));
    h.put(auth_ata, spl_token_account(&MINT, &AUTHORITY, 1_000_000));
    h.put(alice_ata, spl_token_account(&MINT, &ALICE, 1_000_000));

    h.exec(&ix_create_market(
        mkt,
        vault_ata,
        AUTHORITY,
        auth_ata,
        1,
        ARBITER,
        5_000,
        60,
        30,
        10_000,
        100_000,
        "Will it rain?",
        &["Yes", "No"],
    ));
    h.exec(&ix_init_portfolio(alice_p, ALICE));

    h.audit_with(
        &ix_trade(
            mkt,
            alice_p,
            vault_ata,
            alice_ata,
            ALICE,
            token_program_id(),
            SIDE_BUY_YES,
            0,
            10_000,
            1,
        ),
        &[Hint::AnySigner(4)],
    );
}
