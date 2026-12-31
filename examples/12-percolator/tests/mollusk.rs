//! Compiled-`.so` Mollusk integration, 22-vector `Harness::audit`, Token-2022
//! `token_2022.so` TransferFee, 5 mainnet exploit regressions (`Bug C-1`, `#183`,
//! `#82/#36/#78`, `#22`, `#24`), and randomized `.so` chaos soak for `12-percolator`.

#![forbid(unsafe_code)]
#![allow(clippy::too_many_arguments)]

use blubber::pinocchio_sdk::error::ProgramError;
use blubber::Schema;
use blubber_example_percolator::{
    Clearinghouse, DomainId, MarketId, PercolatorError, PercolatorIx, PercolatorIxInit,
    TraderAccount, TraderAccountV1, CLEARINGHOUSE_SEED, TRADER_SEED, VAULT_SEED,
};
use mollusk_svm::result::ProgramResult;
use solana_account::Account;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;
use solana_sdk_ids::system_program::ID as SYSTEM;
use test_support::spl::{
    spl_mint_account, spl_token_account, token2022_program_id, token_balance, token_program_id,
};
use test_support::{Harness, Hint, SchemaSpec};

const PROGRAM: Pubkey = Pubkey::new_from_array([0xC1; 32]);
const AUTHORITY: Pubkey = Pubkey::new_from_array([0xC2; 32]);
const KEEPER: Pubkey = Pubkey::new_from_array([0xC3; 32]);
const ALICE: Pubkey = Pubkey::new_from_array([0xC4; 32]);
const BOB: Pubkey = Pubkey::new_from_array([0xC5; 32]);
const LIQ: Pubkey = Pubkey::new_from_array([0xC6; 32]);
const MINT_USDC: Pubkey = Pubkey::new_from_array([0xC7; 32]);
const MINT_T22: Pubkey = Pubkey::new_from_array([0xC8; 32]);

const SCHEMAS: &[SchemaSpec] = &[
    SchemaSpec::of::<Clearinghouse>(),
    SchemaSpec::of::<TraderAccountV1>(),
    SchemaSpec::of::<TraderAccount>(),
];

fn ch_pda(authority: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[CLEARINGHOUSE_SEED, authority.as_ref()], &PROGRAM).0
}

fn vault_pda(ch: &Pubkey, domain_id: u16) -> Pubkey {
    Pubkey::find_program_address(
        &[VAULT_SEED, ch.as_ref(), &domain_id.to_le_bytes()],
        &PROGRAM,
    )
    .0
}

fn trader_pda(ch: &Pubkey, owner: &Pubkey, domain_id: u16) -> Pubkey {
    Pubkey::find_program_address(
        &[
            TRADER_SEED,
            ch.as_ref(),
            owner.as_ref(),
            &domain_id.to_le_bytes(),
        ],
        &PROGRAM,
    )
    .0
}

fn ix_init_ch(
    ch: Pubkey,
    authority: Pubkey,
    keeper: Pubkey,
    max_cap_bps: u16,
    min_warmup: u32,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(ch, false),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(keeper, false),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: PercolatorIx::encode_vec(&PercolatorIxInit::InitializeClearinghouse {
            max_price_cap_bps: max_cap_bps,
            min_warmup_slots: min_warmup,
        })
        .unwrap(),
    }
}

fn ix_add_domain(
    ch: Pubkey,
    authority: Pubkey,
    mint: Pubkey,
    vault: Pubkey,
    tok_prog: Pubkey,
    fee_bps: u16,
    warmup_slots: u32,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(ch, false),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new(vault, false),
            AccountMeta::new_readonly(tok_prog, false),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: PercolatorIx::encode_vec(&PercolatorIxInit::AddDomain {
            fee_bps,
            warmup_slots,
        })
        .unwrap(),
    }
}

fn ix_add_market(
    ch: Pubkey,
    authority: Pubkey,
    domain_id: u16,
    oracle_price_e6: u64,
    cap_bps: u16,
    imr_bps: u16,
    mmr_bps: u16,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(ch, false),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: PercolatorIx::encode_vec(&PercolatorIxInit::AddMarket {
            domain_id: DomainId(domain_id),
            oracle_price_e6,
            oracle_price_cap_bps: cap_bps,
            imr_bps,
            mmr_bps,
        })
        .unwrap(),
    }
}

fn open_trader_ix(
    ix: PercolatorIxInit<'_>,
    ch: Pubkey,
    trader: Pubkey,
    owner: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new_readonly(ch, false),
            AccountMeta::new(trader, false),
            AccountMeta::new(owner, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: PercolatorIx::encode_vec(&ix).unwrap(),
    }
}

fn ix_open_trader(ch: Pubkey, trader: Pubkey, owner: Pubkey, domain_id: u16) -> Instruction {
    open_trader_ix(
        PercolatorIxInit::OpenTrader {
            domain_id: DomainId(domain_id),
        },
        ch,
        trader,
        owner,
    )
}

fn ix_open_trader_v1(ch: Pubkey, trader: Pubkey, owner: Pubkey, domain_id: u16) -> Instruction {
    open_trader_ix(
        PercolatorIxInit::OpenTraderV1 {
            domain_id: DomainId(domain_id),
        },
        ch,
        trader,
        owner,
    )
}

fn vault_ix(
    ch: Pubkey,
    trader: Pubkey,
    owner: Pubkey,
    mint: Pubkey,
    user_tok: Pubkey,
    vault: Pubkey,
    tok_prog: Pubkey,
    ix: PercolatorIxInit<'_>,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(ch, false),
            AccountMeta::new(trader, false),
            AccountMeta::new_readonly(owner, true),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new(user_tok, false),
            AccountMeta::new(vault, false),
            AccountMeta::new_readonly(tok_prog, false),
        ],
        data: PercolatorIx::encode_vec(&ix).unwrap(),
    }
}

fn ix_deposit(
    ch: Pubkey,
    trader: Pubkey,
    owner: Pubkey,
    mint: Pubkey,
    user_tok: Pubkey,
    vault: Pubkey,
    tok_prog: Pubkey,
    amount: u64,
) -> Instruction {
    vault_ix(
        ch,
        trader,
        owner,
        mint,
        user_tok,
        vault,
        tok_prog,
        PercolatorIxInit::DepositCapital { amount },
    )
}

fn ix_withdraw(
    ch: Pubkey,
    trader: Pubkey,
    owner: Pubkey,
    mint: Pubkey,
    user_tok: Pubkey,
    vault: Pubkey,
    tok_prog: Pubkey,
    amount: u64,
) -> Instruction {
    vault_ix(
        ch,
        trader,
        owner,
        mint,
        user_tok,
        vault,
        tok_prog,
        PercolatorIxInit::WithdrawCapital { amount },
    )
}

fn ix_update_oracle(
    ch: Pubkey,
    signer: Pubkey,
    market_id: u16,
    new_price_e6: u64,
    funding_delta_e9: i64,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(ch, false),
            AccountMeta::new_readonly(signer, true),
        ],
        data: PercolatorIx::encode_vec(&PercolatorIxInit::UpdateOracle {
            market_id: MarketId(market_id),
            new_price_e6,
            funding_delta_e9,
        })
        .unwrap(),
    }
}

fn ix_trade(
    ch: Pubkey,
    taker_acc: Pubkey,
    maker_acc: Pubkey,
    taker: Pubkey,
    maker: Pubkey,
    market_id: u16,
    delta_size_e6: i64,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(ch, false),
            AccountMeta::new(taker_acc, false),
            AccountMeta::new(maker_acc, false),
            AccountMeta::new(taker, true),
            AccountMeta::new_readonly(maker, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: PercolatorIx::encode_vec(&PercolatorIxInit::TradePerp {
            market_id: MarketId(market_id),
            delta_size_e6,
        })
        .unwrap(),
    }
}

fn ix_warmup_withdraw(
    ch: Pubkey,
    trader: Pubkey,
    owner: Pubkey,
    mint: Pubkey,
    user_tok: Pubkey,
    vault: Pubkey,
    tok_prog: Pubkey,
    claim_e6: u64,
) -> Instruction {
    vault_ix(
        ch,
        trader,
        owner,
        mint,
        user_tok,
        vault,
        tok_prog,
        PercolatorIxInit::WarmupAndWithdrawPnl { claim_e6 },
    )
}

fn ix_liquidate(
    ch: Pubkey,
    victim: Pubkey,
    liq_trader: Pubkey,
    liquidator: Pubkey,
    market_id: u16,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(ch, false),
            AccountMeta::new(victim, false),
            AccountMeta::new(liq_trader, false),
            AccountMeta::new(liquidator, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: PercolatorIx::encode_vec(&PercolatorIxInit::Liquidate {
            market_id: MarketId(market_id),
        })
        .unwrap(),
    }
}

fn ix_lp_insurance(
    ch: Pubkey,
    trader: Pubkey,
    owner: Pubkey,
    mint: Pubkey,
    user_tok: Pubkey,
    vault: Pubkey,
    tok_prog: Pubkey,
    is_deposit: bool,
    amt: u64,
) -> Instruction {
    vault_ix(
        ch,
        trader,
        owner,
        mint,
        user_tok,
        vault,
        tok_prog,
        PercolatorIxInit::LpInsurance {
            is_deposit,
            amount_or_shares: amt,
        },
    )
}

fn ix_migrate_v1_to_v2(trader: Pubkey, owner: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(trader, false),
            AccountMeta::new(owner, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: PercolatorIx::encode_vec(&PercolatorIxInit::MigrateTraderV1ToV2).unwrap(),
    }
}

fn ix_close_trader(trader: Pubkey, owner: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(trader, false),
            AccountMeta::new(owner, true),
        ],
        data: PercolatorIx::encode_vec(&PercolatorIxInit::CloseTrader).unwrap(),
    }
}

fn ix_set_paused(ch: Pubkey, authority: Pubkey, paused: bool) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(ch, false),
            AccountMeta::new_readonly(authority, true),
        ],
        data: PercolatorIx::encode_vec(&PercolatorIxInit::SetPaused { paused }).unwrap(),
    }
}

/// Build a real Token-2022 Mint carrying `TransferFeeConfig` (tag 1, `fee_bps` transfer fee).
fn token2022_mint_with_transfer_fee(
    authority: &Pubkey,
    supply: u64,
    decimals: u8,
    fee_bps: u16,
) -> Account {
    // Base mint (82 B) + zero padding up to 165 + AccountType::Mint(1) + TLV(tag=1, len=108):
    // TransferFeeConfig layout (108 B):
    //   0..32: transfer_fee_config_authority
    //  32..64: withdraw_withheld_authority
    //  64..72: withheld_amount (u64)
    //  72..90: older_transfer_fee { epoch: u64, max_fee: u64, bps: u16 }
    //  90..108: newer_transfer_fee { epoch: u64, max_fee: u64, bps: u16 }
    let mut data = vec![0u8; 166 + 4 + 108];
    data[0..4].copy_from_slice(&1u32.to_le_bytes());
    data[4..36].copy_from_slice(authority.as_ref());
    data[36..44].copy_from_slice(&supply.to_le_bytes());
    data[44] = decimals;
    data[45] = 1;
    data[165] = 1; // AccountType::Mint
    data[166..168].copy_from_slice(&1u16.to_le_bytes()); // ExtensionType::TransferFeeConfig
    data[168..170].copy_from_slice(&108u16.to_le_bytes());
    let base = 170;
    // older_transfer_fee: epoch=0, max_fee=u64::MAX, bps=fee_bps
    data[base + 72..base + 80].copy_from_slice(&0u64.to_le_bytes());
    data[base + 80..base + 88].copy_from_slice(&u64::MAX.to_le_bytes());
    data[base + 88..base + 90].copy_from_slice(&fee_bps.to_le_bytes());
    // newer_transfer_fee: epoch=0, max_fee=u64::MAX, bps=fee_bps
    data[base + 90..base + 98].copy_from_slice(&0u64.to_le_bytes());
    data[base + 98..base + 106].copy_from_slice(&u64::MAX.to_le_bytes());
    data[base + 106..base + 108].copy_from_slice(&fee_bps.to_le_bytes());
    Account::new_with_data(50_000_000, data, &token2022_program_id())
}

/// Build a real Token-2022 Token Account carrying `TransferFeeAmount` (tag 2, 8 B).
fn token2022_account_with_transfer_fee(mint: &Pubkey, owner: &Pubkey, amount: u64) -> Account {
    let mut data = vec![0u8; 166 + 4 + 8];
    data[0..32].copy_from_slice(mint.as_ref());
    data[32..64].copy_from_slice(owner.as_ref());
    data[64..72].copy_from_slice(&amount.to_le_bytes());
    data[108] = 1; // Initialized
    data[165] = 2; // AccountType::Account
    data[166..168].copy_from_slice(&2u16.to_le_bytes()); // ExtensionType::TransferFeeAmount
    data[168..170].copy_from_slice(&8u16.to_le_bytes());
    Account::new_with_data(50_000_000, data, &token2022_program_id())
}

fn setup_harness() -> (Harness, Pubkey, Pubkey, Pubkey, Pubkey, Pubkey) {
    let mut h = Harness::new(PROGRAM, "blubber_example_percolator", SCHEMAS);
    h.ctx.mollusk.sysvars_mut().clock.slot = 100;
    h.fund(AUTHORITY, 50_000_000_000);
    h.fund(KEEPER, 5_000_000_000);
    h.fund(ALICE, 50_000_000_000);
    h.fund(BOB, 50_000_000_000);
    h.fund(LIQ, 50_000_000_000);
    h.put(MINT_USDC, spl_mint_account(&AUTHORITY, 10_000_000_000, 6));
    let alice_tok = Pubkey::new_from_array([0xD1; 32]);
    let bob_tok = Pubkey::new_from_array([0xD2; 32]);
    let liq_tok = Pubkey::new_from_array([0xD3; 32]);
    h.put(
        alice_tok,
        spl_token_account(&MINT_USDC, &ALICE, 1_000_000_000),
    );
    h.put(bob_tok, spl_token_account(&MINT_USDC, &BOB, 1_000_000_000));
    h.put(liq_tok, spl_token_account(&MINT_USDC, &LIQ, 1_000_000_000));

    let ch = ch_pda(&AUTHORITY);
    let vault0 = vault_pda(&ch, 0);
    h.audit_with(
        &ix_init_ch(ch, AUTHORITY, KEEPER, 2_500, 20),
        &[Hint::AllowAlias(1, 2)],
    );
    h.audit(&ix_add_domain(
        ch,
        AUTHORITY,
        MINT_USDC,
        vault0,
        token_program_id(),
        10,
        20,
    ));
    h.audit(&ix_add_market(
        ch,
        AUTHORITY,
        0,
        100_000_000,
        2_000,
        1_000,
        500,
    ));
    (h, ch, vault0, alice_tok, bob_tok, liq_tok)
}

#[test]
fn full_lifecycle_22_vector_audit_and_flat_exit_liveness() {
    let (mut h, ch, vault0, alice_tok, bob_tok, liq_tok) = setup_harness();
    let alice_t = trader_pda(&ch, &ALICE, 0);
    let bob_t = trader_pda(&ch, &BOB, 0);
    let liq_t = trader_pda(&ch, &LIQ, 0);

    h.audit(&ix_open_trader(ch, alice_t, ALICE, 0));
    h.audit(&ix_open_trader(ch, bob_t, BOB, 0));
    h.audit(&ix_open_trader(ch, liq_t, LIQ, 0));

    // Deposit + LP insurance audited across all 22 adversarial vectors!
    h.audit(&ix_deposit(
        ch,
        alice_t,
        ALICE,
        MINT_USDC,
        alice_tok,
        vault0,
        token_program_id(),
        50_000_000,
    ));
    h.audit(&ix_deposit(
        ch,
        bob_t,
        BOB,
        MINT_USDC,
        bob_tok,
        vault0,
        token_program_id(),
        50_000_000,
    ));
    h.audit(&ix_lp_insurance(
        ch,
        liq_t,
        LIQ,
        MINT_USDC,
        liq_tok,
        vault0,
        token_program_id(),
        true,
        10_000_000,
    ));

    // Trade: Alice goes long 1.0 unit @ $100, Bob goes short 1.0 unit @ $100.
    h.audit(&ix_trade(ch, alice_t, bob_t, ALICE, BOB, 0, 1_000_000));

    // Oracle rises +10% ($100 -> $110) within 20% cap; slot advances to 105.
    h.ctx.mollusk.sysvars_mut().clock.slot = 105;
    h.audit(&ix_update_oracle(ch, KEEPER, 0, 110_000_000, 0));

    // Close trade: Alice realizes +$10 - fee into warming_pnl_e6; Bob pays loss from capital_e6 into Residual_d.
    h.exec(&ix_trade(ch, alice_t, bob_t, ALICE, BOB, 0, -1_000_000));

    let (a_warm, a_mat) =
        h.read::<TraderAccount, _>(&alice_t, |t| (t.warming_pnl_e6(), t.matured_pnl_e6()));
    assert!(
        a_warm > 9_000_000 && a_mat == 0,
        "positive PnL must enter warming_pnl_e6"
    );

    // Advance clock 20 slots so Alice's profit matures linearly, then withdraw via haircutted warmup!
    h.ctx.mollusk.sysvars_mut().clock.slot = 125;
    h.audit(&ix_warmup_withdraw(
        ch,
        alice_t,
        ALICE,
        MINT_USDC,
        alice_tok,
        vault0,
        token_program_id(),
        a_warm,
    ));

    // Pause clearinghouse and verify flat-exit liveness (#81 / #250): Alice can still withdraw 100% of senior capital!
    h.audit(&ix_set_paused(ch, AUTHORITY, true));
    let a_cap = h.read::<TraderAccount, _>(&alice_t, |t| t.capital_e6());
    h.audit(&ix_withdraw(
        ch,
        alice_t,
        ALICE,
        MINT_USDC,
        alice_tok,
        vault0,
        token_program_id(),
        a_cap,
    ));

    // Close flat empty trader cleanly!
    h.audit(&ix_close_trader(alice_t, ALICE));
}

#[test]
fn bug_c1_dirty_spare_v1_to_v2_migration_zeroes_ins_shares() {
    let (mut h, ch, _, _, _, _) = setup_harness();
    let alice_t = trader_pda(&ch, &ALICE, 0);
    h.exec(&ix_open_trader_v1(ch, alice_t, ALICE, 0));

    // Run full 22-vector audit on MigrateTraderV1ToV2 - includes probe:dirty_spare_migration
    // which pads account with 0xAA dirty spare bytes before executing migration on .so!
    h.audit(&ix_migrate_v1_to_v2(alice_t, ALICE));

    let acc = h.account(&alice_t);
    assert_eq!(acc.data.len(), 136);
    assert_eq!(&acc.data[80..88], &0u64.to_le_bytes());
    let ins_shares = h.read::<TraderAccount, _>(&alice_t, |t| t.ins_shares());
    assert_eq!(
        ins_shares, 0,
        "Bug C-1: ins_shares at byte 80..88 must be 0 after V1->V2 migration"
    );
}

#[test]
fn issue_183_token2022_transfer_fee_credits_exact_received_delta() {
    let (mut h, ch, _, _, _, _) = setup_harness();
    // Create Domain 1 backed by a REAL Token-2022 Mint with a 5% (500 bps) TransferFee!
    h.put(
        MINT_T22,
        token2022_mint_with_transfer_fee(&AUTHORITY, 10_000_000_000, 6, 500),
    );
    let alice_t22_tok = Pubkey::new_from_array([0xD9; 32]);
    h.put(
        alice_t22_tok,
        token2022_account_with_transfer_fee(&MINT_T22, &ALICE, 100_000_000),
    );

    let t22_vault = vault_pda(&ch, 1);
    h.exec(&ix_add_domain(
        ch,
        AUTHORITY,
        MINT_T22,
        t22_vault,
        token2022_program_id(),
        10,
        20,
    ));
    let alice_t22_trader = trader_pda(&ch, &ALICE, 1);
    h.exec(&ix_open_trader(ch, alice_t22_trader, ALICE, 1));

    // Alice deposits 10,000,000 nominal units; Token-2022 withholds 5% (500,000) transfer fee,
    // so vault actually receives 9,500,000!
    h.exec(&ix_deposit(
        ch,
        alice_t22_trader,
        ALICE,
        MINT_T22,
        alice_t22_tok,
        t22_vault,
        token2022_program_id(),
        10_000_000,
    ));

    let vault_bal = token_balance(&h.account(&t22_vault));
    let credited = h.read::<TraderAccount, _>(&alice_t22_trader, |t| t.capital_e6());
    let dom_cap = h.read::<Clearinghouse, _>(&ch, |c| {
        c.domains()
            .unwrap()
            .get(&DomainId(1))
            .unwrap()
            .unwrap()
            .total_capital_e6
    });
    assert_eq!(vault_bal, 9_500_000);
    assert_eq!(
        credited, 9_500_000,
        "#183: must credit exact post-fee received delta, not nominal 10M"
    );
    assert_eq!(dom_cap, 9_500_000);

    // Verify Alice can withdraw her exact 9.5M received balance without insolvency!
    h.exec(&ix_withdraw(
        ch,
        alice_t22_trader,
        ALICE,
        MINT_T22,
        alice_t22_tok,
        t22_vault,
        token2022_program_id(),
        9_500_000,
    ));
    assert_eq!(token_balance(&h.account(&t22_vault)), 0);
}

#[test]
fn issues_82_36_78_oracle_cap_and_monotonic_slot() {
    let (mut h, ch, _, _, _, _) = setup_harness();

    // #36: Reject market creation with oracle_price_cap_bps == 0 or > 2_500!
    let r_zero = h.try_exec(&ix_add_market(ch, AUTHORITY, 0, 100_000_000, 0, 1_000, 500));
    assert_eq!(
        r_zero.program_result,
        ProgramResult::Failure(ProgramError::Custom(PercolatorError::InvalidParams as u32))
    );
    let r_high = h.try_exec(&ix_add_market(
        ch,
        AUTHORITY,
        0,
        100_000_000,
        2_501,
        1_000,
        500,
    ));
    assert_eq!(
        r_high.program_result,
        ProgramResult::Failure(ProgramError::Custom(PercolatorError::InvalidParams as u32))
    );

    // #82: Reject oracle jump exceeding 20% cap ($100 -> $121)!
    h.ctx.mollusk.sysvars_mut().clock.slot = 105;
    let r_jump = h.try_exec(&ix_update_oracle(ch, KEEPER, 0, 121_000_000, 0));
    assert_eq!(
        r_jump.program_result,
        ProgramResult::Failure(ProgramError::Custom(
            PercolatorError::PriceCapExceeded as u32
        ))
    );

    // Valid jump within cap ($100 -> $120) succeeds at slot 105.
    h.exec(&ix_update_oracle(ch, KEEPER, 0, 120_000_000, 0));

    // #82 same-slot chaining MUST be rejected (`current_slot == prev_slot` -> StaleOracleSlot)!
    let r_same_slot = h.try_exec(&ix_update_oracle(ch, KEEPER, 0, 130_000_000, 0));
    assert_eq!(
        r_same_slot.program_result,
        ProgramResult::Failure(ProgramError::Custom(
            PercolatorError::StaleOracleSlot as u32
        ))
    );

    // Unbounded funding delta MUST be rejected (`InvalidParams`)!
    h.ctx.mollusk.sysvars_mut().clock.slot = 106;
    let r_fund = h.try_exec(&ix_update_oracle(ch, KEEPER, 0, 120_000_000, i64::MAX));
    assert_eq!(
        r_fund.program_result,
        ProgramResult::Failure(ProgramError::Custom(PercolatorError::InvalidParams as u32))
    );

    // #78: Reject stale oracle slot (104 < 105)!
    h.ctx.mollusk.sysvars_mut().clock.slot = 104;
    let r_stale = h.try_exec(&ix_update_oracle(ch, KEEPER, 0, 121_000_000, 0));
    assert_eq!(
        r_stale.program_result,
        ProgramResult::Failure(ProgramError::Custom(
            PercolatorError::StaleOracleSlot as u32
        ))
    );
}

#[test]
fn issue_22_liquidation_bonus_enters_warming_pnl_and_triggers_adl_wipe() {
    let (mut h, ch, vault0, alice_tok, bob_tok, liq_tok) = setup_harness();
    let alice_t = trader_pda(&ch, &ALICE, 0);
    let bob_t = trader_pda(&ch, &BOB, 0);
    let liq_t = trader_pda(&ch, &LIQ, 0);
    h.exec(&ix_open_trader(ch, alice_t, ALICE, 0));
    h.exec(&ix_open_trader(ch, bob_t, BOB, 0));
    h.exec(&ix_open_trader(ch, liq_t, LIQ, 0));

    // Alice deposits 11 USDC (10% IMR on $100 notional + fees); Bob deposits 100 USDC.
    h.exec(&ix_deposit(
        ch,
        alice_t,
        ALICE,
        MINT_USDC,
        alice_tok,
        vault0,
        token_program_id(),
        11_000_000,
    ));
    h.exec(&ix_deposit(
        ch,
        bob_t,
        BOB,
        MINT_USDC,
        bob_tok,
        vault0,
        token_program_id(),
        100_000_000,
    ));
    h.exec(&ix_trade(ch, alice_t, bob_t, ALICE, BOB, 0, 1_000_000));

    // Price drops -8% ($100 -> $92): Alice equity = 10.9 - 8 = 2.9 < 5% MMR (4.6) -> liquidatable with bonus!
    h.ctx.mollusk.sysvars_mut().clock.slot = 110;
    h.exec(&ix_update_oracle(ch, KEEPER, 0, 92_000_000, 0));
    h.exec(&ix_liquidate(ch, alice_t, liq_t, LIQ, 0));

    // #22: Liquidator bonus MUST be in warming_pnl_e6, NOT capital_e6 or matured_pnl_e6!
    let (l_cap, l_mat, l_warm) = h.read::<TraderAccount, _>(&liq_t, |t| {
        (t.capital_e6(), t.matured_pnl_e6(), t.warming_pnl_e6())
    });
    assert_eq!(l_cap, 0);
    assert_eq!(l_mat, 0);
    assert!(
        l_warm > 0,
        "#22: liquidator bonus must route strictly into warming_pnl_e6"
    );

    // Attempting immediate profit withdrawal at slot 110 fails (not yet warmed up)!
    let r_early = h.try_exec(&ix_warmup_withdraw(
        ch,
        liq_t,
        LIQ,
        MINT_USDC,
        liq_tok,
        vault0,
        token_program_id(),
        l_warm,
    ));
    assert_eq!(
        r_early.program_result,
        ProgramResult::Failure(ProgramError::Custom(
            PercolatorError::InsufficientCapital as u32
        ))
    );

    // Also test bad-debt -> 100% opposing-side ADL wipe (`#276`, `#449`) on a fresh Market 1,
    // paused flat-exit liveness, and zombie-share epoch invalidation.
    // First have LIQ deposit small LP insurance (5 USDC), then create Market 1 @ $92:
    h.exec(&ix_lp_insurance(
        ch,
        liq_t,
        LIQ,
        MINT_USDC,
        liq_tok,
        vault0,
        token_program_id(),
        true,
        5_000_000,
    ));
    h.exec(&ix_add_market(
        ch, AUTHORITY, 0, 92_000_000, 2_000, 1_000, 500,
    ));

    // Close Bob's existing Market 0 short first by using a fresh trader CAROL (clean 100% wipe on Market 1!):
    let carol = Pubkey::new_from_array([0xC9; 32]);
    let carol_tok = Pubkey::new_from_array([0xD4; 32]);
    h.fund(carol, 10_000_000_000);
    h.put(
        carol_tok,
        spl_token_account(&MINT_USDC, &carol, 1_000_000_000),
    );
    let carol_t = trader_pda(&ch, &carol, 0);
    h.exec(&ix_open_trader(ch, carol_t, carol, 0));
    h.exec(&ix_deposit(
        ch,
        carol_t,
        carol,
        MINT_USDC,
        carol_tok,
        vault0,
        token_program_id(),
        100_000_000,
    ));

    // Alice deposits 20 USDC, goes long 2.0 @ $92 against Carol short 2.0 @ $92 on Market 1,
    // then price crashes -20% ($92 -> $73.60 -> loss = $36.80 > Alice cap ~$20 + LP insurance $5 -> wipes LP pool AND triggers 100% ADL wipe!).
    h.exec(&ix_deposit(
        ch,
        alice_t,
        ALICE,
        MINT_USDC,
        alice_tok,
        vault0,
        token_program_id(),
        20_000_000,
    ));
    h.exec(&ix_trade(ch, alice_t, carol_t, ALICE, carol, 1, 2_000_000));
    h.ctx.mollusk.sysvars_mut().clock.slot = 120;
    h.exec(&ix_update_oracle(ch, KEEPER, 1, 73_600_000, 0));
    h.exec(&ix_liquidate(ch, alice_t, liq_t, LIQ, 1));

    let (adl_events, usdc_dom, adl_market) = h.read::<Clearinghouse, _>(&ch, |c| {
        (
            c.total_adl_events(),
            c.domains().unwrap().get(&DomainId(0)).unwrap().unwrap(),
            c.markets().unwrap().get(&MarketId(1)).unwrap().unwrap(),
        )
    });
    assert!(
        adl_events >= 1,
        "uncovered bad debt must trigger O(1) opposing ADL"
    );
    assert_eq!(
        adl_market.short.epoch, 1,
        "100% opposing short wipe must bump short.epoch to 1"
    );
    assert_eq!(
        usdc_dom.insurance_e6, 0,
        "bad debt must exhaust LP insurance before ADL"
    );
    assert_eq!(
        usdc_dom.insurance_epoch, 1,
        "wiped LP pool must bump insurance_epoch"
    );
    assert_eq!(
        usdc_dom.insurance_shares, 0,
        "wiped LP pool must zero insurance_shares"
    );

    // Zombie-share epoch invalidation: Carol deposits fresh LP insurance into epoch 1;
    // LIQ's wiped epoch-0 shares MUST be rejected on withdrawal (cannot dilute Carol)!
    h.exec(&ix_lp_insurance(
        ch,
        carol_t,
        carol,
        MINT_USDC,
        carol_tok,
        vault0,
        token_program_id(),
        true,
        10_000_000,
    ));
    let r_zombie = h.try_exec(&ix_lp_insurance(
        ch,
        liq_t,
        LIQ,
        MINT_USDC,
        liq_tok,
        vault0,
        token_program_id(),
        false,
        1_000_000,
    ));
    assert_eq!(
        r_zombie.program_result,
        ProgramResult::Failure(ProgramError::Custom(
            PercolatorError::InsufficientShares as u32
        ))
    );

    // Paused flat-exit liveness + exact ADL settlement: pause clearinghouse, then Carol calls
    // WithdrawCapital while holding the 100%-wiped Market 1 short leg -> settles exact winning
    // ADL PnL (~$25, NOT -$0.017!) into `warming_pnl_e6` and lets Carol withdraw 100% of her
    // senior capital even while paused!
    h.exec(&ix_set_paused(ch, AUTHORITY, true));
    let carol_cap_before = h.read::<TraderAccount, _>(&carol_t, |t| t.capital_e6());
    h.exec(&ix_withdraw(
        ch,
        carol_t,
        carol,
        MINT_USDC,
        carol_tok,
        vault0,
        token_program_id(),
        carol_cap_before,
    ));
    let (carol_cap_after, carol_warm_after, carol_legs_after) =
        h.read::<TraderAccount, _>(&carol_t, |t| {
            (
                t.capital_e6(),
                t.warming_pnl_e6(),
                t.legs().unwrap().len().unwrap(),
            )
        });
    assert_eq!(
        carol_cap_after, 0,
        "wiped-leg trader must exit 100% capital while paused"
    );
    assert_eq!(carol_legs_after, 0, "wiped leg must be pruned cleanly");
    assert!(
        carol_warm_after > 24_000_000,
        "opposing short must receive full ~$25 ADL profit (seized cap + LP ins, got {carol_warm_after})"
    );
}

#[test]
fn issue_24_sybil_lp_hardening_and_sbf_chaos_soak() {
    let (mut h, ch, vault0, alice_tok, bob_tok, liq_tok) = setup_harness();
    let alice_t = trader_pda(&ch, &ALICE, 0);
    let bob_t = trader_pda(&ch, &BOB, 0);
    let liq_t = trader_pda(&ch, &LIQ, 0);
    h.exec(&ix_open_trader(ch, alice_t, ALICE, 0));
    h.exec(&ix_open_trader(ch, bob_t, BOB, 0));
    h.exec(&ix_open_trader(ch, liq_t, LIQ, 0));
    h.exec(&ix_deposit(
        ch,
        alice_t,
        ALICE,
        MINT_USDC,
        alice_tok,
        vault0,
        token_program_id(),
        200_000_000,
    ));
    h.exec(&ix_deposit(
        ch,
        bob_t,
        BOB,
        MINT_USDC,
        bob_tok,
        vault0,
        token_program_id(),
        200_000_000,
    ));

    // Fees before any LP deposit MUST route 100% to residual_e6 (insurance_e6 == 0),
    // and first LP deposit must lock DEAD_INSURANCE_SHARES (1,000) so 1-atom deposit is rejected!
    h.exec(&ix_trade(ch, alice_t, bob_t, ALICE, BOB, 0, 1_000_000));
    let dom_pre_lp = h.read::<Clearinghouse, _>(&ch, |c| {
        c.domains().unwrap().get(&DomainId(0)).unwrap().unwrap()
    });
    assert_eq!(
        dom_pre_lp.insurance_e6, 0,
        "unowned fees must never enter insurance_e6"
    );
    let r_tiny_lp = h.try_exec(&ix_lp_insurance(
        ch,
        liq_t,
        LIQ,
        MINT_USDC,
        liq_tok,
        vault0,
        token_program_id(),
        true,
        1,
    ));
    assert_eq!(
        r_tiny_lp.program_result,
        ProgramResult::Failure(ProgramError::Custom(PercolatorError::InvalidParams as u32))
    );
    h.exec(&ix_lp_insurance(
        ch,
        liq_t,
        LIQ,
        MINT_USDC,
        liq_tok,
        vault0,
        token_program_id(),
        true,
        10_000_000,
    ));
    let liq_shares = h.read::<TraderAccount, _>(&liq_t, |t| t.ins_shares());
    assert_eq!(
        liq_shares,
        10_000_000 - 1_000,
        "first LP locks 1,000 dead shares"
    );

    // #24 Sybil non-extraction on compiled `.so` + randomized chaos soak (incl. trade, oracle, warmup, LP, withdraw):
    let steps: usize = std::env::var("PERCOLATOR_SOAK_STEPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(250);
    let mut rng: u64 = 0xDEAD_BEEF_1234_5678;
    let mut cur_price = 100_000_000u64;
    for i in 0..steps {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
        match (rng >> 60) % 6 {
            0 => {
                let amt = ((rng >> 32) % 1_000_000) + 10_000;
                h.try_exec(&ix_deposit(
                    ch,
                    alice_t,
                    ALICE,
                    MINT_USDC,
                    alice_tok,
                    vault0,
                    token_program_id(),
                    amt,
                ));
            }
            1 => {
                let sz = (((rng >> 32) % 500_000) + 10_000) as i64;
                let signed = if (rng & 1) == 0 { sz } else { -sz };
                h.try_exec(&ix_trade(ch, alice_t, bob_t, ALICE, BOB, 0, signed));
            }
            2 => {
                h.ctx.mollusk.sysvars_mut().clock.slot += 1;
                let pct = ((rng >> 32) % 401) as i64 - 200;
                let next = ((cur_price as i128) * (10_000 + pct as i128) / 10_000)
                    .clamp(50_000_000, 200_000_000) as u64;
                if h.try_exec(&ix_update_oracle(ch, KEEPER, 0, next, 0))
                    .program_result
                    .is_ok()
                {
                    cur_price = next;
                }
            }
            3 => {
                h.ctx.mollusk.sysvars_mut().clock.slot += 5;
                let matured = h.read::<TraderAccount, _>(&alice_t, |t| t.matured_pnl_e6());
                if matured > 0 {
                    h.try_exec(&ix_warmup_withdraw(
                        ch,
                        alice_t,
                        ALICE,
                        MINT_USDC,
                        alice_tok,
                        vault0,
                        token_program_id(),
                        matured,
                    ));
                }
            }
            4 => {
                let amt = ((rng >> 32) % 500_000) + 10_000;
                let is_dep = (rng & 1) == 0;
                h.try_exec(&ix_lp_insurance(
                    ch,
                    liq_t,
                    LIQ,
                    MINT_USDC,
                    liq_tok,
                    vault0,
                    token_program_id(),
                    is_dep,
                    amt,
                ));
            }
            _ => {
                let amt = ((rng >> 32) % 500_000) + 1_000;
                h.try_exec(&ix_withdraw(
                    ch,
                    bob_t,
                    BOB,
                    MINT_USDC,
                    bob_tok,
                    vault0,
                    token_program_id(),
                    amt,
                ));
            }
        }
        if i % 50 == 0 {
            let vault_bal = u128::from(token_balance(&h.account(&vault0)));
            let dom = h.read::<Clearinghouse, _>(&ch, |c| {
                c.domains().unwrap().get(&DomainId(0)).unwrap().unwrap()
            });
            assert_eq!(
                vault_bal,
                dom.total_capital_e6 + u128::from(dom.insurance_e6) + u128::from(dom.residual_e6),
                "step {i}: exact vault solvency conservation violated!"
            );
        }
    }
}

#[test]
fn long_entry_ceiling_and_signed_pnl_floor_block_rounding_exploits() {
    let (mut h, ch, vault0, alice_tok, bob_tok, _liq_tok) = setup_harness();
    let alice_t = trader_pda(&ch, &ALICE, 0);
    let bob_t = trader_pda(&ch, &BOB, 0);
    h.exec(&ix_open_trader(ch, alice_t, ALICE, 0));
    h.exec(&ix_open_trader(ch, bob_t, BOB, 0));
    h.exec(&ix_deposit(
        ch,
        alice_t,
        ALICE,
        MINT_USDC,
        alice_tok,
        vault0,
        token_program_id(),
        500_000_000,
    ));
    h.exec(&ix_deposit(
        ch,
        bob_t,
        BOB,
        MINT_USDC,
        bob_tok,
        vault0,
        token_program_id(),
        500_000_000,
    ));

    // Exploit A guard: Alice opens 10 units LONG at $100 ($1,000 notional on $500 capital),
    // oracle moves to $101, Alice adds 0.001 units (+1_000) and immediately reduces -1_000.
    // Ceiling rounding must raise entry_price strictly above $100 (100_000_001),
    // preventing zero-cost warming_pnl_e6 minting.
    h.exec(&ix_trade(ch, alice_t, bob_t, ALICE, BOB, 0, 10_000_000));
    h.ctx.mollusk.sysvars_mut().clock.slot += 1;
    h.exec(&ix_update_oracle(ch, KEEPER, 0, 101_000_000, 0));
    h.exec(&ix_trade(ch, alice_t, bob_t, ALICE, BOB, 0, 1_000));
    let leg_after_add = h.read::<TraderAccount, _>(&alice_t, |t| {
        t.legs().unwrap().get(&MarketId(0)).unwrap().unwrap()
    });
    assert!(
        leg_after_add.entry_price_e6 > 100_000_000,
        "long weighted-average entry must round UP (ceiling), got {}",
        leg_after_add.entry_price_e6
    );
    // Reduce back to 10_000_000: realized warming_pnl must be < 1_000.
    h.exec(&ix_trade(ch, alice_t, bob_t, ALICE, BOB, 0, -1_000));
    let alice_warm = h.read::<TraderAccount, _>(&alice_t, |t| t.warming_pnl_e6());
    assert!(
        alice_warm < 1_000,
        "dust add+reduce must not mint unbacked warming_pnl: got {alice_warm}"
    );

    // Exploit B guard: oracle drops to $99 (Alice underwater); a sub-atom long add (+1 atom,
    // exact average = pre_entry - 0.1 atoms) MUST round UP to pre_entry (0 atoms erased),
    // whereas floor rounding would drop entry_price by a full atom!
    h.ctx.mollusk.sysvars_mut().clock.slot += 1;
    h.exec(&ix_update_oracle(ch, KEEPER, 0, 99_000_000, 0));
    let pre_entry = h.read::<TraderAccount, _>(&alice_t, |t| {
        t.legs()
            .unwrap()
            .get(&MarketId(0))
            .unwrap()
            .unwrap()
            .entry_price_e6
    });
    h.exec(&ix_trade(ch, alice_t, bob_t, ALICE, BOB, 0, 1));
    let post_entry = h.read::<TraderAccount, _>(&alice_t, |t| {
        t.legs()
            .unwrap()
            .get(&MarketId(0))
            .unwrap()
            .unwrap()
            .entry_price_e6
    });
    assert_eq!(
        post_entry, pre_entry,
        "sub-atom underwater add must not erase long loss via floor rounding"
    );

    // Signed PnL floor guard: closing a losing slice whose exact loss is fractional (-0.999 atoms)
    // MUST floor to -1 atom (charging the losing trader), never truncate to 0!
    let pre_cap = h.read::<TraderAccount, _>(&alice_t, |t| t.capital_e6());
    // Oracle is $99, entry is ~$100.0001 -> closing -1 atom has exact PnL = -1 * 1_000_100 / 1_000_000 = -1.0001
    // Move oracle to pre_entry - 500_000 ($0.50 loss per unit -> -0.5 atoms on -1 atom close):
    h.ctx.mollusk.sysvars_mut().clock.slot += 1;
    h.exec(&ix_update_oracle(ch, KEEPER, 0, pre_entry - 500_000, 0));
    h.exec(&ix_trade(ch, alice_t, bob_t, ALICE, BOB, 0, -1));
    let post_cap = h.read::<TraderAccount, _>(&alice_t, |t| t.capital_e6());
    assert!(
        post_cap < pre_cap,
        "fractional loss on losing close must floor to >= 1 atom debit (pre={pre_cap}, post={post_cap})"
    );
}

#[test]
fn token2022_immutable_owner_ata_accepted() {
    let (mut h, ch, _vault0, _alice_tok, _bob_tok, _liq_tok) = setup_harness();
    let t22_mint = Pubkey::new_unique();
    h.put(
        t22_mint,
        token2022_mint_with_transfer_fee(&AUTHORITY, 10_000_000, 6, 500),
    );
    let t22_vault = vault_pda(&ch, 1);
    h.exec(&ix_add_domain(
        ch,
        AUTHORITY,
        t22_mint,
        t22_vault,
        token2022_program_id(),
        10,
        100,
    ));

    // Standard SPL Associated Token Account on Token-2022 carries BOTH
    // ImmutableOwner (tag 7, len 0) and TransferFeeAmount (tag 2, len 8).
    let alice_t22_ata = Pubkey::new_unique();
    let mut data = vec![0u8; 166 + 4 + 4 + 8];
    data[0..32].copy_from_slice(t22_mint.as_ref());
    data[32..64].copy_from_slice(ALICE.as_ref());
    data[64..72].copy_from_slice(&10_000_000u64.to_le_bytes());
    data[108] = 1; // Initialized
    data[165] = 2; // AccountType::Account
    data[166..168].copy_from_slice(&7u16.to_le_bytes()); // ExtensionType::ImmutableOwner
    data[168..170].copy_from_slice(&0u16.to_le_bytes());
    data[170..172].copy_from_slice(&2u16.to_le_bytes()); // ExtensionType::TransferFeeAmount
    data[172..174].copy_from_slice(&8u16.to_le_bytes());
    h.put(
        alice_t22_ata,
        Account::new_with_data(50_000_000, data, &token2022_program_id()),
    );

    let alice_t = trader_pda(&ch, &ALICE, 1);
    h.exec(&ix_open_trader(ch, alice_t, ALICE, 1));
    h.exec(&ix_deposit(
        ch,
        alice_t,
        ALICE,
        t22_mint,
        alice_t22_ata,
        t22_vault,
        token2022_program_id(),
        1_000_000,
    ));
    let cap = h.read::<TraderAccount, _>(&alice_t, |t| t.capital_e6());
    assert_eq!(
        cap, 950_000,
        "Token-2022 ATA with ImmutableOwner + 5% TransferFee must deposit exact 950,000 received"
    );
}
