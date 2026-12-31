//! Mollusk SBF v3 end-to-end lifecycle, adversarial exploit suite, and live CU
//! benchmark harness for `04-clob`.

#![forbid(unsafe_code)]

use blubber::pinocchio_sdk::error::ProgramError;
use blubber::{Error, ErrorKind, Schema};
use blubber_example_clob::logic::{
    self, MarketParams, Side, BOOK_SPARE_BYTES, MAX_OPEN_ORDERS_PER_SEAT, RECLAIM_SPARE_THRESHOLD,
    SEAT_SPARE_BYTES,
};
use blubber_example_clob::{
    market_params_seed, AsksBook, AsksBookInit, BatchUpdateParamsInit, BidsBook, BidsBookInit,
    ClobError, ClobIx, ClobIxInit, CreateMarketParamsInit, MarketHeader, MarketHeaderInit,
    OrderSlot, OrderType, PostOrder, ReclaimTarget, SeatBalance, Seats, SeatsInit,
    SelfTradeBehavior, ASKS_SEED, BIDS_SEED, MARKET_SEED, SEATS_SEED,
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
    spl_token_account, spl_token_account_with_state, token_balance, token_program_id,
};
use test_support::{
    assert_rejected_atomically, find_non_canonical_pda, mollusk_for, system_account,
    to_blubber_addr,
};

const PROGRAM: Pubkey = Pubkey::new_from_array([0x41; 32]);
const AUTHORITY: Pubkey = Pubkey::new_from_array([0x42; 32]);
const PAYER: Pubkey = Pubkey::new_from_array([0x43; 32]);
const ALICE: Pubkey = Pubkey::new_from_array([0x44; 32]);
const BOB: Pubkey = Pubkey::new_from_array([0x45; 32]);
const CHARLIE: Pubkey = Pubkey::new_from_array([0x46; 32]);
const SWAPPER: Pubkey = Pubkey::new_from_array([0x47; 32]);
const ATTACKER: Pubkey = Pubkey::new_from_array([0x48; 32]);
const RECIPIENT: Pubkey = Pubkey::new_from_array([0x49; 32]);
const BASE_MINT: Pubkey = Pubkey::new_from_array([0x4A; 32]);
const QUOTE_MINT: Pubkey = Pubkey::new_from_array([0x4B; 32]);
const OTHER_MINT: Pubkey = Pubkey::new_from_array([0x4C; 32]);

fn open_verified<A: blubber::Account>(bytes: &[u8]) -> blubber::Result<A::Ref<'_>> {
    A::verify(bytes)?;
    A::open(bytes)
}
const FAKE_PROG: Pubkey = Pubkey::new_from_array([0x4D; 32]);

const BASE_LOT_SIZE: u64 = 1_000;
const QUOTE_LOT_SIZE: u64 = 1;
const TICK_SIZE: u64 = 1;
const TAKER_FEE_BPS: u16 = 10; // 0.10%

fn default_params_seed() -> [u8; 26] {
    market_params_seed(BASE_LOT_SIZE, QUOTE_LOT_SIZE, TICK_SIZE, TAKER_FEE_BPS)
}

fn market_pda_with_params(
    authority: &Pubkey,
    base_mint: &Pubkey,
    quote_mint: &Pubkey,
    base_lot_size: u64,
    quote_lot_size: u64,
    tick_size: u64,
    taker_fee_bps: u16,
) -> (Pubkey, u8) {
    let params_seed = market_params_seed(base_lot_size, quote_lot_size, tick_size, taker_fee_bps);
    Pubkey::find_program_address(
        &[
            MARKET_SEED,
            authority.as_ref(),
            base_mint.as_ref(),
            quote_mint.as_ref(),
            &params_seed,
        ],
        &PROGRAM,
    )
}

fn market_pda(authority: &Pubkey, base_mint: &Pubkey, quote_mint: &Pubkey) -> (Pubkey, u8) {
    market_pda_with_params(
        authority,
        base_mint,
        quote_mint,
        BASE_LOT_SIZE,
        QUOTE_LOT_SIZE,
        TICK_SIZE,
        TAKER_FEE_BPS,
    )
}

fn bids_pda(market: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[BIDS_SEED, market.as_ref()], &PROGRAM)
}

fn asks_pda(market: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[ASKS_SEED, market.as_ref()], &PROGRAM)
}

fn seats_pda(market: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[SEATS_SEED, market.as_ref()], &PROGRAM)
}

fn derive_ata(owner: &Pubkey, mint: &Pubkey) -> Pubkey {
    derive_ata_with_bump(owner, mint).0
}

#[derive(Clone, Copy)]
struct MarketPdas {
    market: Pubkey,
    bids: Pubkey,
    asks: Pubkey,
    seats: Pubkey,
    base_vault: Pubkey,
    quote_vault: Pubkey,
}

impl MarketPdas {
    fn derive(authority: &Pubkey, base_mint: &Pubkey, quote_mint: &Pubkey) -> Self {
        let (market, _) = market_pda(authority, base_mint, quote_mint);
        Self::for_market(market, base_mint, quote_mint)
    }

    fn for_market(market: Pubkey, base_mint: &Pubkey, quote_mint: &Pubkey) -> Self {
        let (bids, _) = bids_pda(&market);
        let (asks, _) = asks_pda(&market);
        let (seats, _) = seats_pda(&market);
        let base_vault = derive_ata(&market, base_mint);
        let quote_vault = derive_ata(&market, quote_mint);
        Self {
            market,
            bids,
            asks,
            seats,
            base_vault,
            quote_vault,
        }
    }
}

fn create_market_accounts(
    pdas: MarketPdas,
    base_mint: Pubkey,
    quote_mint: Pubkey,
    authority: Pubkey,
    payer: Pubkey,
) -> Vec<(Pubkey, Account)> {
    vec![
        (pdas.market, Account::default()),
        (pdas.bids, Account::default()),
        (pdas.asks, Account::default()),
        (pdas.seats, Account::default()),
        (base_mint, spl_mint_account(&authority, 1_000_000_000, 6)),
        (quote_mint, spl_mint_account(&authority, 1_000_000_000, 6)),
        (pdas.base_vault, Account::default()),
        (pdas.quote_vault, Account::default()),
        (authority, system_account(10_000_000)),
        (payer, system_account(500_000_000)),
        mollusk_svm::program::keyed_account_for_system_program(),
        mollusk_token::keyed_account(),
        mollusk_ata::keyed_account(),
    ]
}

fn setup_mollusk() -> Mollusk {
    let mut mollusk = mollusk_for(&PROGRAM, "blubber_example_clob");
    add_token_programs(&mut mollusk);
    mollusk
}

fn encode_ix(ix: &ClobIxInit<'_>) -> Vec<u8> {
    ClobIx::encode_vec(ix).expect("encode ClobIx")
}

#[allow(clippy::too_many_arguments)]
fn ix_create_market(
    pdas: MarketPdas,
    base_mint: Pubkey,
    quote_mint: Pubkey,
    authority: Pubkey,
    payer: Pubkey,
    base_lot_size: u64,
    quote_lot_size: u64,
    tick_size: u64,
    taker_fee_bps: u16,
    label: &str,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(pdas.market, false),
            AccountMeta::new(pdas.bids, false),
            AccountMeta::new(pdas.asks, false),
            AccountMeta::new(pdas.seats, false),
            AccountMeta::new_readonly(base_mint, false),
            AccountMeta::new_readonly(quote_mint, false),
            AccountMeta::new(pdas.base_vault, false),
            AccountMeta::new(pdas.quote_vault, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(payer, true),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(token_program_id(), false),
            AccountMeta::new_readonly(ata_program_id(), false),
        ],
        data: encode_ix(&ClobIxInit::CreateMarket(CreateMarketParamsInit {
            base_lot_size,
            quote_lot_size,
            tick_size,
            taker_fee_bps,
            label,
        })),
    }
}

fn ix_create_market_default(
    pdas: MarketPdas,
    base_mint: Pubkey,
    quote_mint: Pubkey,
    authority: Pubkey,
    payer: Pubkey,
    label: &str,
) -> Instruction {
    ix_create_market(
        pdas,
        base_mint,
        quote_mint,
        authority,
        payer,
        BASE_LOT_SIZE,
        QUOTE_LOT_SIZE,
        TICK_SIZE,
        TAKER_FEE_BPS,
        label,
    )
}

fn ix_open_seat(market: Pubkey, seats: Pubkey, trader: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(seats, false),
            AccountMeta::new(trader, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: encode_ix(&ClobIxInit::OpenSeat),
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_seat_vault_transfer(
    ix: ClobIxInit<'_>,
    market: Pubkey,
    seats: Pubkey,
    trader: Pubkey,
    trader_base_ata: Pubkey,
    trader_quote_ata: Pubkey,
    base_vault: Pubkey,
    quote_vault: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(seats, false),
            AccountMeta::new_readonly(trader, true),
            AccountMeta::new(trader_base_ata, false),
            AccountMeta::new(trader_quote_ata, false),
            AccountMeta::new(base_vault, false),
            AccountMeta::new(quote_vault, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: encode_ix(&ix),
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_deposit(
    market: Pubkey,
    seats: Pubkey,
    trader: Pubkey,
    trader_base_ata: Pubkey,
    trader_quote_ata: Pubkey,
    base_vault: Pubkey,
    quote_vault: Pubkey,
    base_amount: u64,
    quote_amount: u64,
) -> Instruction {
    ix_seat_vault_transfer(
        ClobIxInit::Deposit {
            base_amount,
            quote_amount,
        },
        market,
        seats,
        trader,
        trader_base_ata,
        trader_quote_ata,
        base_vault,
        quote_vault,
    )
}

#[allow(clippy::too_many_arguments)]
fn ix_withdraw(
    market: Pubkey,
    seats: Pubkey,
    trader: Pubkey,
    trader_base_ata: Pubkey,
    trader_quote_ata: Pubkey,
    base_vault: Pubkey,
    quote_vault: Pubkey,
    base_amount: u64,
    quote_amount: u64,
) -> Instruction {
    ix_seat_vault_transfer(
        ClobIxInit::Withdraw {
            base_amount,
            quote_amount,
        },
        market,
        seats,
        trader,
        trader_base_ata,
        trader_quote_ata,
        base_vault,
        quote_vault,
    )
}

#[allow(clippy::too_many_arguments)]
fn ix_place_order(
    market: Pubkey,
    bids: Pubkey,
    asks: Pubkey,
    seats: Pubkey,
    trader: Pubkey,
    side: Side,
    order_type: OrderType,
    price_ticks: u64,
    base_lots: u64,
    client_order_id: u64,
    max_fills: u8,
    stp: SelfTradeBehavior,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(bids, false),
            AccountMeta::new(asks, false),
            AccountMeta::new(seats, false),
            AccountMeta::new(trader, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: encode_ix(&ClobIxInit::PlaceOrder {
            side: side.into(),
            order_type,
            price_ticks,
            base_lots,
            client_order_id,
            max_fills,
            stp,
        }),
    }
}

fn ix_cancel_order(
    market: Pubkey,
    book: Pubkey,
    seats: Pubkey,
    trader: Pubkey,
    side: Side,
    order_key: u128,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(book, false),
            AccountMeta::new(seats, false),
            AccountMeta::new_readonly(trader, true),
        ],
        data: encode_ix(&ClobIxInit::CancelOrder {
            side: side.into(),
            order_key,
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_batch_update(
    market: Pubkey,
    own_book: Pubkey,
    opposite_book: Pubkey,
    seats: Pubkey,
    trader: Pubkey,
    side: Side,
    cancel_keys: &[u128],
    posts: &[(u64, u64, u64)],
) -> Instruction {
    let post_orders: Vec<PostOrder> = posts
        .iter()
        .map(|&(price_ticks, base_lots, client_order_id)| PostOrder {
            price_ticks,
            base_lots,
            client_order_id,
        })
        .collect();
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(own_book, false),
            AccountMeta::new_readonly(opposite_book, false),
            AccountMeta::new(seats, false),
            AccountMeta::new(trader, true),
            AccountMeta::new_readonly(SYSTEM, false),
        ],
        data: encode_ix(&ClobIxInit::BatchUpdate(BatchUpdateParamsInit {
            side: side.into(),
            cancel_keys,
            post_orders: &post_orders,
        })),
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_swap(
    market: Pubkey,
    opposite_book: Pubkey,
    seats: Pubkey,
    taker: Pubkey,
    taker_base_ata: Pubkey,
    taker_quote_ata: Pubkey,
    base_vault: Pubkey,
    quote_vault: Pubkey,
    taker_side: Side,
    limit_price_ticks: u64,
    base_lots: u64,
    max_in_atoms: u64,
    min_out_atoms: u64,
    max_fills: u8,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(opposite_book, false),
            AccountMeta::new(seats, false),
            AccountMeta::new_readonly(taker, true),
            AccountMeta::new(taker_base_ata, false),
            AccountMeta::new(taker_quote_ata, false),
            AccountMeta::new(base_vault, false),
            AccountMeta::new(quote_vault, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: encode_ix(&ClobIxInit::Swap {
            side: taker_side.into(),
            limit_price_ticks,
            base_lots,
            max_in_atoms,
            min_out_atoms,
            max_fills,
        }),
    }
}

fn ix_reclaim_rent(
    market: Pubkey,
    target: Pubkey,
    authority: Pubkey,
    recipient: Pubkey,
    target_kind: ReclaimTarget,
) -> Instruction {
    let data = encode_ix(&ClobIxInit::ReclaimRent {
        target: target_kind,
    });
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new_readonly(market, false),
            AccountMeta::new(target, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(recipient, false),
        ],
        data,
    }
}

fn ix_close_seat_for(
    market: Pubkey,
    seats: Pubkey,
    signer: Pubkey,
    seat_owner: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(seats, false),
            AccountMeta::new_readonly(signer, true),
        ],
        data: encode_ix(&ClobIxInit::CloseSeat {
            seat_owner: to_blubber_addr(seat_owner),
        }),
    }
}

fn ix_close_seat(market: Pubkey, seats: Pubkey, trader: Pubkey) -> Instruction {
    ix_close_seat_for(market, seats, trader, trader)
}

fn ix_withdraw_fees(
    market: Pubkey,
    authority: Pubkey,
    quote_vault: Pubkey,
    fee_destination_ata: Pubkey,
    amount: u64,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(quote_vault, false),
            AccountMeta::new(fee_destination_ata, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: encode_ix(&ClobIxInit::WithdrawFees { amount }),
    }
}

fn ix_set_paused(market: Pubkey, authority: Pubkey, paused: bool) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new_readonly(authority, true),
        ],
        data: encode_ix(&ClobIxInit::SetPaused { paused }),
    }
}

#[allow(clippy::too_many_arguments)]
fn ix_close_market(
    market: Pubkey,
    bids: Pubkey,
    asks: Pubkey,
    seats: Pubkey,
    base_vault: Pubkey,
    quote_vault: Pubkey,
    authority_base_ata: Pubkey,
    authority_quote_ata: Pubkey,
    authority: Pubkey,
    recipient: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(market, false),
            AccountMeta::new(bids, false),
            AccountMeta::new(asks, false),
            AccountMeta::new(seats, false),
            AccountMeta::new(base_vault, false),
            AccountMeta::new(quote_vault, false),
            AccountMeta::new(authority_base_ata, false),
            AccountMeta::new(authority_quote_ata, false),
            AccountMeta::new_readonly(authority, true),
            AccountMeta::new(recipient, false),
            AccountMeta::new_readonly(token_program_id(), false),
        ],
        data: encode_ix(&ClobIxInit::CloseMarket),
    }
}

fn read_seat(seats_acct: &Account, trader: &Pubkey) -> SeatBalance {
    let view = open_verified::<Seats>(&seats_acct.data).unwrap();
    view.entries()
        .unwrap()
        .get(&to_blubber_addr(*trader))
        .unwrap()
        .expect("trader seat missing")
}

/// Assert global conservation across `MarketHeader`, `BidsBook`, `AsksBook`,
/// `Seats`, and both SPL Token vaults.
fn assert_clob_conservation(
    market_acct: &Account,
    bids_acct: &Account,
    asks_acct: &Account,
    seats_acct: &Account,
    base_vault_acct: &Account,
    quote_vault_acct: &Account,
) {
    let m = open_verified::<MarketHeader>(&market_acct.data).unwrap();
    let b = open_verified::<BidsBook>(&bids_acct.data).unwrap();
    let a = open_verified::<AsksBook>(&asks_acct.data).unwrap();
    let s = open_verified::<Seats>(&seats_acct.data).unwrap();

    let params = MarketParams {
        base_lot_size: m.base_lot_size(),
        quote_lot_size: m.quote_lot_size(),
        tick_size: m.tick_size(),
        taker_fee_bps: m.taker_fee_bps(),
    };

    let bids_len = b.orders().unwrap().len().unwrap() as usize;
    let asks_len = a.orders().unwrap().len().unwrap() as usize;
    let seats_len = s.entries().unwrap().len().unwrap() as usize;

    assert_eq!(m.active_bids() as usize, bids_len);
    assert_eq!(m.active_asks() as usize, asks_len);
    assert_eq!(m.active_seats() as usize, seats_len);

    let mut sum_base: u128 = 0;
    let mut sum_quote: u128 = 0;
    let mut sum_base_locked: u128 = 0;
    let mut sum_quote_locked: u128 = 0;
    let mut sum_open_orders: u64 = 0;
    for entry in s.entries().unwrap().iter().unwrap() {
        let (_, bal) = entry.unwrap();
        sum_base += u128::from(bal.base_free) + u128::from(bal.base_locked);
        sum_quote += u128::from(bal.quote_free) + u128::from(bal.quote_locked);
        sum_base_locked += u128::from(bal.base_locked);
        sum_quote_locked += u128::from(bal.quote_locked);
        sum_open_orders += bal.open_orders;
    }

    let mut book_quote_locked: u128 = 0;
    for entry in b.orders().unwrap().iter().unwrap() {
        let (k, slot) = entry.unwrap();
        let (price, _) = logic::decode_bid_key(k);
        book_quote_locked += u128::from(logic::quote_atoms(slot.base_lots, price, params).unwrap());
    }
    let mut book_base_locked: u128 = 0;
    for entry in a.orders().unwrap().iter().unwrap() {
        let (_, slot) = entry.unwrap();
        book_base_locked +=
            u128::from(logic::base_atoms(slot.base_lots, params.base_lot_size).unwrap());
    }

    let total_base = m.total_base_locked();
    let total_quote = m.total_quote_locked();
    let fees = m.collected_quote_fees();
    let base_vault_bal = token_balance(base_vault_acct);
    let quote_vault_bal = token_balance(quote_vault_acct);

    assert_eq!(sum_base, u128::from(total_base), "seat base != header");
    assert_eq!(
        u128::from(base_vault_bal),
        u128::from(total_base),
        "base vault != header"
    );
    assert_eq!(sum_quote, u128::from(total_quote), "seat quote != header");
    assert_eq!(
        u128::from(quote_vault_bal),
        u128::from(total_quote) + u128::from(fees),
        "quote vault != header + fees"
    );
    assert_eq!(sum_base_locked, book_base_locked, "locked base != asks");
    assert_eq!(sum_quote_locked, book_quote_locked, "locked quote != bids");
    assert_eq!(
        sum_open_orders as usize,
        bids_len + asks_len,
        "open_orders != bids + asks"
    );
}

struct LiveMarket {
    mollusk: Mollusk,
    market: Pubkey,
    bids: Pubkey,
    asks: Pubkey,
    seats: Pubkey,
    base_vault: Pubkey,
    quote_vault: Pubkey,
    market_acct: Account,
    bids_acct: Account,
    asks_acct: Account,
    seats_acct: Account,
    base_vault_acct: Account,
    quote_vault_acct: Account,
}

impl LiveMarket {
    fn create() -> Self {
        Self::create_with_mints(AUTHORITY, BASE_MINT, QUOTE_MINT, "SOL/USDC")
    }

    fn create_with_mints(
        authority: Pubkey,
        base_mint: Pubkey,
        quote_mint: Pubkey,
        label: &str,
    ) -> Self {
        let mollusk = setup_mollusk();
        let pdas = MarketPdas::derive(&authority, &base_mint, &quote_mint);
        let ix = ix_create_market_default(pdas, base_mint, quote_mint, authority, PAYER, label);
        let accounts = create_market_accounts(pdas, base_mint, quote_mint, authority, PAYER);
        let res = mollusk.process_and_validate_instruction(
            &ix,
            &accounts,
            &[
                Check::success(),
                Check::account(&pdas.market).owner(&PROGRAM).build(),
                Check::account(&pdas.bids).owner(&PROGRAM).build(),
                Check::account(&pdas.asks).owner(&PROGRAM).build(),
                Check::account(&pdas.seats).owner(&PROGRAM).build(),
                Check::account(&pdas.base_vault)
                    .owner(&token_program_id())
                    .build(),
                Check::account(&pdas.quote_vault)
                    .owner(&token_program_id())
                    .build(),
            ],
        );
        let live = Self {
            mollusk,
            market: pdas.market,
            bids: pdas.bids,
            asks: pdas.asks,
            seats: pdas.seats,
            base_vault: pdas.base_vault,
            quote_vault: pdas.quote_vault,
            market_acct: res.get_account(&pdas.market).unwrap().clone(),
            bids_acct: res.get_account(&pdas.bids).unwrap().clone(),
            asks_acct: res.get_account(&pdas.asks).unwrap().clone(),
            seats_acct: res.get_account(&pdas.seats).unwrap().clone(),
            base_vault_acct: res.get_account(&pdas.base_vault).unwrap().clone(),
            quote_vault_acct: res.get_account(&pdas.quote_vault).unwrap().clone(),
        };
        live.assert_invariants();
        live
    }

    fn assert_invariants(&self) {
        assert_clob_conservation(
            &self.market_acct,
            &self.bids_acct,
            &self.asks_acct,
            &self.seats_acct,
            &self.base_vault_acct,
            &self.quote_vault_acct,
        );
    }

    fn open_seat(&mut self, trader: Pubkey) {
        let ix = ix_open_seat(self.market, self.seats, trader);
        let accts = vec![
            (self.market, self.market_acct.clone()),
            (self.seats, self.seats_acct.clone()),
            (trader, system_account(50_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        let res = self
            .mollusk
            .process_and_validate_instruction(&ix, &accts, &[Check::success()]);
        self.market_acct = res.get_account(&self.market).unwrap().clone();
        self.seats_acct = res.get_account(&self.seats).unwrap().clone();
        self.assert_invariants();
    }

    #[allow(clippy::too_many_arguments)]
    fn seat_vault_transfer(
        &mut self,
        is_withdraw: bool,
        trader: Pubkey,
        trader_base_ata: Pubkey,
        trader_base_acct: &mut Account,
        trader_quote_ata: Pubkey,
        trader_quote_acct: &mut Account,
        base_amount: u64,
        quote_amount: u64,
    ) {
        let ix_payload = if is_withdraw {
            ClobIxInit::Withdraw {
                base_amount,
                quote_amount,
            }
        } else {
            ClobIxInit::Deposit {
                base_amount,
                quote_amount,
            }
        };
        let ix = ix_seat_vault_transfer(
            ix_payload,
            self.market,
            self.seats,
            trader,
            trader_base_ata,
            trader_quote_ata,
            self.base_vault,
            self.quote_vault,
        );
        let accts = vec![
            (self.market, self.market_acct.clone()),
            (self.seats, self.seats_acct.clone()),
            (trader, system_account(10_000_000)),
            (trader_base_ata, trader_base_acct.clone()),
            (trader_quote_ata, trader_quote_acct.clone()),
            (self.base_vault, self.base_vault_acct.clone()),
            (self.quote_vault, self.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ];
        let res = self
            .mollusk
            .process_and_validate_instruction(&ix, &accts, &[Check::success()]);
        self.market_acct = res.get_account(&self.market).unwrap().clone();
        self.seats_acct = res.get_account(&self.seats).unwrap().clone();
        self.base_vault_acct = res.get_account(&self.base_vault).unwrap().clone();
        self.quote_vault_acct = res.get_account(&self.quote_vault).unwrap().clone();
        *trader_base_acct = res.get_account(&trader_base_ata).unwrap().clone();
        *trader_quote_acct = res.get_account(&trader_quote_ata).unwrap().clone();
        self.assert_invariants();
    }

    #[allow(clippy::too_many_arguments)]
    fn deposit(
        &mut self,
        trader: Pubkey,
        trader_base_ata: Pubkey,
        trader_base_acct: &mut Account,
        trader_quote_ata: Pubkey,
        trader_quote_acct: &mut Account,
        base_amount: u64,
        quote_amount: u64,
    ) {
        self.seat_vault_transfer(
            false,
            trader,
            trader_base_ata,
            trader_base_acct,
            trader_quote_ata,
            trader_quote_acct,
            base_amount,
            quote_amount,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn withdraw(
        &mut self,
        trader: Pubkey,
        trader_base_ata: Pubkey,
        trader_base_acct: &mut Account,
        trader_quote_ata: Pubkey,
        trader_quote_acct: &mut Account,
        base_amount: u64,
        quote_amount: u64,
    ) {
        self.seat_vault_transfer(
            true,
            trader,
            trader_base_ata,
            trader_base_acct,
            trader_quote_ata,
            trader_quote_acct,
            base_amount,
            quote_amount,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn place_order(
        &mut self,
        trader: Pubkey,
        side: Side,
        order_type: OrderType,
        price_ticks: u64,
        base_lots: u64,
        client_order_id: u64,
        max_fills: u8,
        stp: SelfTradeBehavior,
    ) {
        let ix = ix_place_order(
            self.market,
            self.bids,
            self.asks,
            self.seats,
            trader,
            side,
            order_type,
            price_ticks,
            base_lots,
            client_order_id,
            max_fills,
            stp,
        );
        let accts = vec![
            (self.market, self.market_acct.clone()),
            (self.bids, self.bids_acct.clone()),
            (self.asks, self.asks_acct.clone()),
            (self.seats, self.seats_acct.clone()),
            (trader, system_account(100_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        let res = self
            .mollusk
            .process_and_validate_instruction(&ix, &accts, &[Check::success()]);
        self.market_acct = res.get_account(&self.market).unwrap().clone();
        self.bids_acct = res.get_account(&self.bids).unwrap().clone();
        self.asks_acct = res.get_account(&self.asks).unwrap().clone();
        self.seats_acct = res.get_account(&self.seats).unwrap().clone();
        self.assert_invariants();
    }

    fn cancel_order(&mut self, trader: Pubkey, side: Side, order_key: u128) {
        let (book_pk, book_acct) = match side {
            Side::Bid => (self.bids, self.bids_acct.clone()),
            Side::Ask => (self.asks, self.asks_acct.clone()),
        };
        let ix = ix_cancel_order(self.market, book_pk, self.seats, trader, side, order_key);
        let accts = vec![
            (self.market, self.market_acct.clone()),
            (book_pk, book_acct),
            (self.seats, self.seats_acct.clone()),
            (trader, system_account(10_000_000)),
        ];
        let res = self
            .mollusk
            .process_and_validate_instruction(&ix, &accts, &[Check::success()]);
        self.market_acct = res.get_account(&self.market).unwrap().clone();
        match side {
            Side::Bid => self.bids_acct = res.get_account(&self.bids).unwrap().clone(),
            Side::Ask => self.asks_acct = res.get_account(&self.asks).unwrap().clone(),
        }
        self.seats_acct = res.get_account(&self.seats).unwrap().clone();
        self.assert_invariants();
    }

    fn batch_update(
        &mut self,
        trader: Pubkey,
        side: Side,
        cancel_keys: &[u128],
        posts: &[(u64, u64, u64)],
    ) {
        let (own_pk, own_acct, opp_pk, opp_acct) = match side {
            Side::Bid => (
                self.bids,
                self.bids_acct.clone(),
                self.asks,
                self.asks_acct.clone(),
            ),
            Side::Ask => (
                self.asks,
                self.asks_acct.clone(),
                self.bids,
                self.bids_acct.clone(),
            ),
        };
        let ix = ix_batch_update(
            self.market,
            own_pk,
            opp_pk,
            self.seats,
            trader,
            side,
            cancel_keys,
            posts,
        );
        let accts = vec![
            (self.market, self.market_acct.clone()),
            (own_pk, own_acct),
            (opp_pk, opp_acct),
            (self.seats, self.seats_acct.clone()),
            (trader, system_account(100_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ];
        let res = self
            .mollusk
            .process_and_validate_instruction(&ix, &accts, &[Check::success()]);
        self.market_acct = res.get_account(&self.market).unwrap().clone();
        match side {
            Side::Bid => self.bids_acct = res.get_account(&self.bids).unwrap().clone(),
            Side::Ask => self.asks_acct = res.get_account(&self.asks).unwrap().clone(),
        }
        self.seats_acct = res.get_account(&self.seats).unwrap().clone();
        self.assert_invariants();
    }

    #[allow(clippy::too_many_arguments)]
    fn swap(
        &mut self,
        taker: Pubkey,
        taker_base_ata: Pubkey,
        taker_base_acct: &mut Account,
        taker_quote_ata: Pubkey,
        taker_quote_acct: &mut Account,
        taker_side: Side,
        limit_price_ticks: u64,
        base_lots: u64,
        max_in_atoms: u64,
        min_out_atoms: u64,
        max_fills: u8,
    ) {
        let (opp_pk, opp_acct) = match taker_side {
            Side::Bid => (self.asks, self.asks_acct.clone()),
            Side::Ask => (self.bids, self.bids_acct.clone()),
        };
        let ix = ix_swap(
            self.market,
            opp_pk,
            self.seats,
            taker,
            taker_base_ata,
            taker_quote_ata,
            self.base_vault,
            self.quote_vault,
            taker_side,
            limit_price_ticks,
            base_lots,
            max_in_atoms,
            min_out_atoms,
            max_fills,
        );
        let accts = vec![
            (self.market, self.market_acct.clone()),
            (opp_pk, opp_acct),
            (self.seats, self.seats_acct.clone()),
            (taker, system_account(10_000_000)),
            (taker_base_ata, taker_base_acct.clone()),
            (taker_quote_ata, taker_quote_acct.clone()),
            (self.base_vault, self.base_vault_acct.clone()),
            (self.quote_vault, self.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ];
        let res = self
            .mollusk
            .process_and_validate_instruction(&ix, &accts, &[Check::success()]);
        self.market_acct = res.get_account(&self.market).unwrap().clone();
        match taker_side {
            Side::Bid => self.asks_acct = res.get_account(&self.asks).unwrap().clone(),
            Side::Ask => self.bids_acct = res.get_account(&self.bids).unwrap().clone(),
        }
        self.seats_acct = res.get_account(&self.seats).unwrap().clone();
        self.base_vault_acct = res.get_account(&self.base_vault).unwrap().clone();
        self.quote_vault_acct = res.get_account(&self.quote_vault).unwrap().clone();
        *taker_base_acct = res.get_account(&taker_base_ata).unwrap().clone();
        *taker_quote_acct = res.get_account(&taker_quote_ata).unwrap().clone();
        self.assert_invariants();
    }

    fn set_paused(&mut self, paused: bool) {
        let ix = ix_set_paused(self.market, AUTHORITY, paused);
        let accts = vec![
            (self.market, self.market_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
        ];
        let res = self
            .mollusk
            .process_and_validate_instruction(&ix, &accts, &[Check::success()]);
        self.market_acct = res.get_account(&self.market).unwrap().clone();
        self.assert_invariants();
    }

    fn close_seat(&mut self, trader: Pubkey) {
        let ix = ix_close_seat(self.market, self.seats, trader);
        let accts = vec![
            (self.market, self.market_acct.clone()),
            (self.seats, self.seats_acct.clone()),
            (trader, system_account(10_000_000)),
        ];
        let res = self
            .mollusk
            .process_and_validate_instruction(&ix, &accts, &[Check::success()]);
        self.market_acct = res.get_account(&self.market).unwrap().clone();
        self.seats_acct = res.get_account(&self.seats).unwrap().clone();
        self.assert_invariants();
    }
}

#[test]
fn full_13_instruction_clob_sbf_lifecycle() {
    let mut m = LiveMarket::create();

    // 1. Open seats for Alice, Bob, Charlie.
    m.open_seat(ALICE);
    m.open_seat(BOB);
    m.open_seat(CHARLIE);

    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let bob_base_ata = derive_ata(&BOB, &BASE_MINT);
    let bob_quote_ata = derive_ata(&BOB, &QUOTE_MINT);
    let charlie_base_ata = derive_ata(&CHARLIE, &BASE_MINT);
    let charlie_quote_ata = derive_ata(&CHARLIE, &QUOTE_MINT);
    let swapper_base_ata = derive_ata(&SWAPPER, &BASE_MINT);
    let swapper_quote_ata = derive_ata(&SWAPPER, &QUOTE_MINT);
    let auth_base_ata = derive_ata(&AUTHORITY, &BASE_MINT);
    let auth_quote_ata = derive_ata(&AUTHORITY, &QUOTE_MINT);

    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 10_000_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 10_000_000);
    let mut bob_base = spl_token_account(&BASE_MINT, &BOB, 10_000_000);
    let mut bob_quote = spl_token_account(&QUOTE_MINT, &BOB, 10_000_000);
    let mut charlie_base = spl_token_account(&BASE_MINT, &CHARLIE, 10_000_000);
    let mut charlie_quote = spl_token_account(&QUOTE_MINT, &CHARLIE, 10_000_000);
    let mut swapper_base = spl_token_account(&BASE_MINT, &SWAPPER, 1_000_000);
    let mut swapper_quote = spl_token_account(&QUOTE_MINT, &SWAPPER, 1_000_000);
    let auth_base = spl_token_account(&BASE_MINT, &AUTHORITY, 0);
    let mut auth_quote = spl_token_account(&QUOTE_MINT, &AUTHORITY, 0);

    // 2. Deposit base & quote for Alice, Bob, Charlie.
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        500_000,
        500_000,
    );
    m.deposit(
        BOB,
        bob_base_ata,
        &mut bob_base,
        bob_quote_ata,
        &mut bob_quote,
        500_000,
        500_000,
    );
    m.deposit(
        CHARLIE,
        charlie_base_ata,
        &mut charlie_base,
        charlie_quote_ata,
        &mut charlie_quote,
        500_000,
        500_000,
    );
    assert_eq!(token_balance(&m.base_vault_acct), 1_500_000);
    assert_eq!(token_balance(&m.quote_vault_acct), 1_500_000);

    // 3. PlaceOrder: PostOnly resting bid (Alice) & PostOnly resting ask (Bob).
    // seq=1: Alice Bid 10 lots @ 100 ticks (quote locked = 10 * 100 = 1_000).
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::PostOnly,
        100,
        10,
        1,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    let alice_s = read_seat(&m.seats_acct, &ALICE);
    assert_eq!(alice_s.quote_locked, 1_000);
    assert_eq!(alice_s.open_orders, 1);

    // seq=2: Bob Ask 10 lots @ 105 ticks (base locked = 10 * 1_000 = 10_000).
    m.place_order(
        BOB,
        Side::Ask,
        OrderType::PostOnly,
        105,
        10,
        2,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    let bob_s = read_seat(&m.seats_acct, &BOB);
    assert_eq!(bob_s.base_locked, 10_000);
    assert_eq!(bob_s.open_orders, 1);

    // 4. PlaceOrder: Limit crossing + resting remainder.
    // Charlie bids 15 lots @ 105 -> fills Bob's 10 lots @ 105 (quote=1_050, fee=ceil(1050*10/10000)=2),
    // posts remaining 5 lots @ 105 (seq=3, quote locked = 525).
    m.place_order(
        CHARLIE,
        Side::Bid,
        OrderType::Limit,
        105,
        15,
        3,
        4,
        SelfTradeBehavior::CancelMaker,
    );
    assert_eq!(
        open_verified::<MarketHeader>(&m.market_acct.data)
            .unwrap()
            .collected_quote_fees(),
        2
    );
    assert_eq!(read_seat(&m.seats_acct, &CHARLIE).base_free, 510_000);
    assert_eq!(read_seat(&m.seats_acct, &CHARLIE).quote_locked, 525);
    assert_eq!(read_seat(&m.seats_acct, &BOB).quote_free, 501_050);

    // 5. PlaceOrder: Self-trade CancelMaker.
    // Charlie sells 2 lots @ 105 with CancelMaker against own resting bid (seq=3, 5 lots @ 105):
    // cancels Charlie's resting bid (unlocking 525 quote, 0 fee) and posts Charlie's 2-lot ask @ 105 (seq=4)!
    let fees_before_stp = open_verified::<MarketHeader>(&m.market_acct.data)
        .unwrap()
        .collected_quote_fees();
    m.place_order(
        CHARLIE,
        Side::Ask,
        OrderType::Limit,
        105,
        2,
        4,
        4,
        SelfTradeBehavior::CancelMaker,
    );
    assert_eq!(
        open_verified::<MarketHeader>(&m.market_acct.data)
            .unwrap()
            .collected_quote_fees(),
        fees_before_stp
    );
    assert_eq!(read_seat(&m.seats_acct, &CHARLIE).quote_locked, 0);
    assert_eq!(read_seat(&m.seats_acct, &CHARLIE).base_locked, 2_000);

    // 6. PlaceOrder: ImmediateOrCancel partial fill (asks for 5 lots @ 105, fills Charlie's 2 lots, drops 3).
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::ImmediateOrCancel,
        105,
        5,
        5,
        4,
        SelfTradeBehavior::CancelMaker,
    );
    assert_eq!(
        open_verified::<MarketHeader>(&m.market_acct.data)
            .unwrap()
            .active_asks(),
        0
    );

    // 7. PlaceOrder: FillOrKill across multiple levels (Bob posts 4 @ 110, Charlie posts 6 @ 111; Alice FOKs 10 @ 111).
    m.place_order(
        BOB,
        Side::Ask,
        OrderType::PostOnly,
        110,
        4,
        6,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    m.place_order(
        CHARLIE,
        Side::Ask,
        OrderType::PostOnly,
        111,
        6,
        7,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::FillOrKill,
        111,
        10,
        8,
        4,
        SelfTradeBehavior::CancelMaker,
    );
    assert_eq!(
        open_verified::<MarketHeader>(&m.market_acct.data)
            .unwrap()
            .active_asks(),
        0
    );

    // 8. Multi-maker 10-fill sweep + partial tail fill (11 resting asks: 5 Bob + 6 Charlie).
    for i in 0..11u64 {
        let maker = if i % 2 == 0 { BOB } else { CHARLIE };
        m.place_order(
            maker,
            Side::Ask,
            OrderType::PostOnly,
            120 + i,
            3,
            100 + i,
            1,
            SelfTradeBehavior::CancelMaker,
        );
    }
    assert_eq!(
        open_verified::<MarketHeader>(&m.market_acct.data)
            .unwrap()
            .active_asks(),
        11
    );
    // Alice sweeps 31 lots @ 130 with max_fills = 16 -> 10 full fills (30 lots via pop_last_n(10))
    // + 11th order partially filled (1 lot taken, 2 lots left resting at 130!).
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::ImmediateOrCancel,
        130,
        31,
        200,
        16,
        SelfTradeBehavior::CancelMaker,
    );
    let asks_view = open_verified::<AsksBook>(&m.asks_acct.data).unwrap();
    assert_eq!(asks_view.orders().unwrap().len().unwrap(), 1);
    let (tail_ask_key, tail_ask_slot) = asks_view
        .orders()
        .unwrap()
        .last_key_value()
        .unwrap()
        .unwrap();
    assert_eq!(logic::decode_ask_key(tail_ask_key).0, 130);
    assert_eq!(tail_ask_slot.base_lots, 2);

    // 9. CancelOrder: Alice cancels her original resting bid (seq=1 @ 100), Bob cancels tail ask.
    let alice_bid_key = logic::encode_bid_key(100, 1);
    m.cancel_order(ALICE, Side::Bid, alice_bid_key);
    m.cancel_order(BOB, Side::Ask, tail_ask_key);
    assert_eq!(
        open_verified::<MarketHeader>(&m.market_acct.data)
            .unwrap()
            .active_bids(),
        0
    );
    assert_eq!(
        open_verified::<MarketHeader>(&m.market_acct.data)
            .unwrap()
            .active_asks(),
        0
    );

    // 10. BatchUpdate: Alice posts 3 bids, then atomically cancels 2 and posts 2 new bids;
    // Bob posts 2 asks via BatchUpdate.
    m.batch_update(
        ALICE,
        Side::Bid,
        &[],
        &[(95, 5, 301), (97, 5, 302), (99, 5, 303)],
    );
    let bids_view = open_verified::<BidsBook>(&m.bids_acct.data).unwrap();
    let bid_keys: Vec<u128> = bids_view
        .orders()
        .unwrap()
        .iter()
        .unwrap()
        .map(|r| r.unwrap().0)
        .collect();
    assert_eq!(bid_keys.len(), 3);
    // Cancel the first 2 bids and post 2 requoted bids at 96 and 98.
    m.batch_update(
        ALICE,
        Side::Bid,
        &bid_keys[..2],
        &[(96, 4, 304), (98, 4, 305)],
    );
    assert_eq!(
        open_verified::<MarketHeader>(&m.market_acct.data)
            .unwrap()
            .active_bids(),
        3
    );
    m.batch_update(BOB, Side::Ask, &[], &[(102, 5, 401), (104, 5, 402)]);

    // 11. Swap (wallet-to-wallet Buy & Sell) with SWAPPER (who has NO seat!).
    // 11a. Swapper buys 5 lots @ 102 from Bob's resting ask.
    // quote = 5 * 102 = 510; fee = ceil(510 * 10 / 10000) = 1; taker_in = 511 quote, taker_out = 5_000 base.
    let swapper_base_before = token_balance(&swapper_base);
    let swapper_quote_before = token_balance(&swapper_quote);
    m.swap(
        SWAPPER,
        swapper_base_ata,
        &mut swapper_base,
        swapper_quote_ata,
        &mut swapper_quote,
        Side::Bid,
        102,
        5,
        511,
        5_000,
        4,
    );
    assert_eq!(token_balance(&swapper_base), swapper_base_before + 5_000);
    assert_eq!(token_balance(&swapper_quote), swapper_quote_before - 511);

    // 11b. Swapper sells 5 lots @ 99 into Alice's resting best bid (5 lots @ 99).
    // quote = 5 * 99 = 495; fee = ceil(495 * 10 / 10000) = 1; taker_in = 5_000 base, taker_out = 494 quote.
    let swapper_base_before = token_balance(&swapper_base);
    let swapper_quote_before = token_balance(&swapper_quote);
    m.swap(
        SWAPPER,
        swapper_base_ata,
        &mut swapper_base,
        swapper_quote_ata,
        &mut swapper_quote,
        Side::Ask,
        99,
        5,
        5_000,
        494,
        4,
    );
    assert_eq!(token_balance(&swapper_base), swapper_base_before - 5_000);
    assert_eq!(token_balance(&swapper_quote), swapper_quote_before + 494);

    // 12. ReclaimRent (strict 4 KiB minimum spare threshold with lamport refund verification).
    // Grow bids book by > RECLAIM_SPARE_THRESHOLD (4,096B) via 5 batches of 16 orders (= 80 orders = 5,120B),
    // then cancel all 80 orders so spare > 4,096B.
    for batch in 0..5u64 {
        let posts: Vec<(u64, u64, u64)> = (0..16u64)
            .map(|j| (10 + batch * 16 + j, 1, 1000 + batch * 16 + j))
            .collect();
        m.batch_update(ALICE, Side::Bid, &[], &posts);
    }
    let all_bid_keys: Vec<u128> = open_verified::<BidsBook>(&m.bids_acct.data)
        .unwrap()
        .orders()
        .unwrap()
        .iter()
        .unwrap()
        .map(|r| r.unwrap().0)
        .collect();
    for chunk in all_bid_keys.chunks(16) {
        m.batch_update(ALICE, Side::Bid, chunk, &[]);
    }
    let bids_phys_before = m.bids_acct.data.len();
    let bids_used_before = 16
        + open_verified::<BidsBook>(&m.bids_acct.data)
            .unwrap()
            .as_bytes()
            .len();
    assert!(bids_phys_before - bids_used_before >= RECLAIM_SPARE_THRESHOLD);

    let mut recipient_acct = system_account(1_000_000);
    let bids_lamports_before = m.bids_acct.lamports;
    let res = m.mollusk.process_and_validate_instruction(
        &ix_reclaim_rent(m.market, m.bids, AUTHORITY, RECIPIENT, ReclaimTarget::Bids),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
            (RECIPIENT, recipient_acct.clone()),
        ],
        &[Check::success()],
    );
    m.bids_acct = res.get_account(&m.bids).unwrap().clone();
    recipient_acct = res.get_account(&RECIPIENT).unwrap().clone();
    assert_eq!(m.bids_acct.data.len(), bids_used_before);
    let reclaimed_bids = bids_lamports_before - m.bids_acct.lamports;
    assert!(reclaimed_bids > 0);
    assert_eq!(recipient_acct.lamports, 1_000_000 + reclaimed_bids);

    // AsksBook has spare == BOOK_SPARE_BYTES (2,048 < 4,096), so the 4 KiB minimum spare threshold strictly rejects it.
    assert_rejected_atomically(
        &m.mollusk,
        &ix_reclaim_rent(m.market, m.asks, AUTHORITY, RECIPIENT, ReclaimTarget::Asks),
        &[
            (m.market, m.market_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
            (RECIPIENT, recipient_acct.clone()),
        ],
        ClobError::BelowReclaimThreshold.into(),
        0,
    );
    m.assert_invariants();

    // 13. WithdrawFees: authority drains all collected quote fees.
    let accrued_fees = open_verified::<MarketHeader>(&m.market_acct.data)
        .unwrap()
        .collected_quote_fees();
    assert!(accrued_fees > 0);
    let res = m.mollusk.process_and_validate_instruction(
        &ix_withdraw_fees(
            m.market,
            AUTHORITY,
            m.quote_vault,
            auth_quote_ata,
            accrued_fees,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
            (m.quote_vault, m.quote_vault_acct.clone()),
            (auth_quote_ata, auth_quote.clone()),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    m.market_acct = res.get_account(&m.market).unwrap().clone();
    m.quote_vault_acct = res.get_account(&m.quote_vault).unwrap().clone();
    auth_quote = res.get_account(&auth_quote_ata).unwrap().clone();
    assert_eq!(token_balance(&auth_quote), accrued_fees);
    assert_eq!(
        open_verified::<MarketHeader>(&m.market_acct.data)
            .unwrap()
            .collected_quote_fees(),
        0
    );
    m.assert_invariants();

    // 14. SetPaused(true): trading/deposit/open_seat/batch_update/swap blocked,
    // while CancelOrder, Withdraw, and CloseSeat STILL SUCCEED!
    m.set_paused(true);
    assert!(open_verified::<MarketHeader>(&m.market_acct.data)
        .unwrap()
        .paused()
        .unwrap());

    // Blocked while paused: OpenSeat, Deposit, PlaceOrder, BatchUpdate, Swap.
    assert_rejected_atomically(
        &m.mollusk,
        &ix_open_seat(m.market, m.seats, ATTACKER),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ATTACKER, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::Paused.into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_deposit(
            m.market,
            m.seats,
            ALICE,
            alice_base_ata,
            alice_quote_ata,
            m.base_vault,
            m.quote_vault,
            1_000,
            0,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            (alice_base_ata, alice_base.clone()),
            (alice_quote_ata, alice_quote.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ClobError::Paused.into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            OrderType::PostOnly,
            50,
            1,
            999,
            1,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::Paused.into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_batch_update(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            &[],
            &[(50, 1, 999)],
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::Paused.into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_swap(
            m.market,
            m.asks,
            m.seats,
            SWAPPER,
            swapper_base_ata,
            swapper_quote_ata,
            m.base_vault,
            m.quote_vault,
            Side::Bid,
            200,
            1,
            u64::MAX,
            1,
            1,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (SWAPPER, system_account(10_000_000)),
            (swapper_base_ata, swapper_base.clone()),
            (swapper_quote_ata, swapper_quote.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ClobError::Paused.into(),
        0,
    );

    // Allowed while paused: Bob cancels his remaining ask @ 104, and everyone withdraws & closes seats!
    let remaining_ask_key = open_verified::<AsksBook>(&m.asks_acct.data)
        .unwrap()
        .orders()
        .unwrap()
        .iter()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .0;
    m.cancel_order(BOB, Side::Ask, remaining_ask_key);

    // 15. Withdraw all free balances for Alice, Bob, Charlie while STILL PAUSED!
    let alice_s = read_seat(&m.seats_acct, &ALICE);
    m.withdraw(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        alice_s.base_free,
        alice_s.quote_free,
    );
    let bob_s = read_seat(&m.seats_acct, &BOB);
    m.withdraw(
        BOB,
        bob_base_ata,
        &mut bob_base,
        bob_quote_ata,
        &mut bob_quote,
        bob_s.base_free,
        bob_s.quote_free,
    );
    let charlie_s = read_seat(&m.seats_acct, &CHARLIE);
    m.withdraw(
        CHARLIE,
        charlie_base_ata,
        &mut charlie_base,
        charlie_quote_ata,
        &mut charlie_quote,
        charlie_s.base_free,
        charlie_s.quote_free,
    );
    assert_eq!(token_balance(&m.base_vault_acct), 0);
    assert_eq!(token_balance(&m.quote_vault_acct), 0);

    // 16. CloseSeat for Alice, Bob, Charlie (still paused!).
    m.close_seat(ALICE);
    m.close_seat(BOB);
    m.close_seat(CHARLIE);

    // 17. CloseMarket closes both SPL Token vaults + all 4 PDAs and refunds all lamports to RECIPIENT.
    let expected_refund = m.market_acct.lamports
        + m.bids_acct.lamports
        + m.asks_acct.lamports
        + m.seats_acct.lamports
        + m.base_vault_acct.lamports
        + m.quote_vault_acct.lamports;
    let recip_start = recipient_acct.lamports;
    let res = m.mollusk.process_and_validate_instruction(
        &ix_close_market(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            m.base_vault,
            m.quote_vault,
            auth_base_ata,
            auth_quote_ata,
            AUTHORITY,
            RECIPIENT,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            (auth_base_ata, auth_base),
            (auth_quote_ata, auth_quote),
            (AUTHORITY, system_account(10_000_000)),
            (RECIPIENT, recipient_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    for pk in [
        m.market,
        m.bids,
        m.asks,
        m.seats,
        m.base_vault,
        m.quote_vault,
    ] {
        let closed = res.get_account(&pk).unwrap();
        assert_eq!(closed.lamports, 0);
        assert!(closed.data.is_empty());
    }
    assert_eq!(
        res.get_account(&RECIPIENT).unwrap().lamports,
        recip_start + expected_refund
    );
}

#[test]
fn adversarial_exploit_suite_rejects_every_attack_atomically() {
    let mut m = LiveMarket::create();
    m.open_seat(ALICE);
    m.open_seat(BOB);

    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let bob_base_ata = derive_ata(&BOB, &BASE_MINT);
    let bob_quote_ata = derive_ata(&BOB, &QUOTE_MINT);
    let swapper_base_ata = derive_ata(&SWAPPER, &BASE_MINT);
    let swapper_quote_ata = derive_ata(&SWAPPER, &QUOTE_MINT);
    let auth_base_ata = derive_ata(&AUTHORITY, &BASE_MINT);
    let auth_quote_ata = derive_ata(&AUTHORITY, &QUOTE_MINT);

    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 1_000_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 1_000_000);
    let mut bob_base = spl_token_account(&BASE_MINT, &BOB, 1_000_000);
    let mut bob_quote = spl_token_account(&QUOTE_MINT, &BOB, 1_000_000);
    let swapper_base = spl_token_account(&BASE_MINT, &SWAPPER, 1_000_000);
    let swapper_quote = spl_token_account(&QUOTE_MINT, &SWAPPER, 1_000_000);
    let auth_base = spl_token_account(&BASE_MINT, &AUTHORITY, 0);
    let auth_quote = spl_token_account(&QUOTE_MINT, &AUTHORITY, 0);

    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        100_000,
        100_000,
    );
    m.deposit(
        BOB,
        bob_base_ata,
        &mut bob_base,
        bob_quote_ata,
        &mut bob_quote,
        100_000,
        100_000,
    );

    // Seed 1 resting bid (Alice @ 100, 5 lots) and 1 resting ask (Bob @ 105, 5 lots),
    // plus execute 1 fill so `collected_quote_fees > 0`.
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::PostOnly,
        100,
        5,
        1,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    m.place_order(
        BOB,
        Side::Ask,
        OrderType::PostOnly,
        105,
        10,
        2,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    // Partial IOC buy by Alice: 5 lots @ 105 -> accrues fee > 0, leaves Bob with 5 lots @ 105.
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::ImmediateOrCancel,
        105,
        5,
        3,
        4,
        SelfTradeBehavior::CancelMaker,
    );
    let alice_bid_key = open_verified::<BidsBook>(&m.bids_acct.data)
        .unwrap()
        .orders()
        .unwrap()
        .iter()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .0;
    let bob_ask_key = open_verified::<AsksBook>(&m.asks_acct.data)
        .unwrap()
        .orders()
        .unwrap()
        .iter()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .0;

    // -------------------------------------------------------------------------
    // 1. Spoofed SPL Token / ATA / System programs.
    // -------------------------------------------------------------------------
    let fake_prog_acct = Account {
        lamports: 1_000_000,
        data: vec![],
        owner: SYSTEM,
        executable: true,
        rent_epoch: 0,
    };

    // 1a. Spoofed SPL Token program on Deposit.
    let mut bad_dep = ix_deposit(
        m.market,
        m.seats,
        ALICE,
        alice_base_ata,
        alice_quote_ata,
        m.base_vault,
        m.quote_vault,
        1_000,
        0,
    );
    bad_dep.accounts[7].pubkey = FAKE_PROG;
    assert_rejected_atomically(
        &m.mollusk,
        &bad_dep,
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            (alice_base_ata, alice_base.clone()),
            (alice_quote_ata, alice_quote.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            (FAKE_PROG, fake_prog_acct.clone()),
        ],
        ProgramError::IncorrectProgramId,
        0,
    );

    // 1b. Spoofed System program on OpenSeat.
    let mut bad_open = ix_open_seat(m.market, m.seats, ATTACKER);
    bad_open.accounts[3].pubkey = FAKE_PROG;
    assert_rejected_atomically(
        &m.mollusk,
        &bad_open,
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ATTACKER, system_account(10_000_000)),
            (FAKE_PROG, fake_prog_acct.clone()),
        ],
        ProgramError::IncorrectProgramId,
        0,
    );

    // 1c. Spoofed ATA program on CreateMarket (using fresh mint pair).
    let alt_market_pdas = MarketPdas::derive(&AUTHORITY, &BASE_MINT, &OTHER_MINT);
    let mut bad_create_ata = ix_create_market_default(
        alt_market_pdas,
        BASE_MINT,
        OTHER_MINT,
        AUTHORITY,
        PAYER,
        "BAD/ATA",
    );
    bad_create_ata.accounts[12].pubkey = FAKE_PROG;
    let mut bad_create_ata_accts =
        create_market_accounts(alt_market_pdas, BASE_MINT, OTHER_MINT, AUTHORITY, PAYER);
    bad_create_ata_accts[12] = (FAKE_PROG, fake_prog_acct);
    assert_rejected_atomically(
        &m.mollusk,
        &bad_create_ata,
        &bad_create_ata_accts,
        ProgramError::IncorrectProgramId,
        0,
    );

    // -------------------------------------------------------------------------
    // 2. Same mint, wrong mint, uninitialized mint, frozen token account.
    // -------------------------------------------------------------------------
    // 2a. Same mint on CreateMarket.
    let same_pdas = MarketPdas::derive(&AUTHORITY, &BASE_MINT, &BASE_MINT);
    let same_mint_ix =
        ix_create_market_default(same_pdas, BASE_MINT, BASE_MINT, AUTHORITY, PAYER, "SAME");
    assert_rejected_atomically(
        &m.mollusk,
        &same_mint_ix,
        &[
            (same_pdas.market, Account::default()),
            (same_pdas.bids, Account::default()),
            (same_pdas.asks, Account::default()),
            (same_pdas.seats, Account::default()),
            (BASE_MINT, spl_mint_account(&AUTHORITY, 1_000_000, 6)),
            (same_pdas.base_vault, Account::default()),
            (AUTHORITY, system_account(10_000_000)),
            (PAYER, system_account(500_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
            mollusk_token::keyed_account(),
            mollusk_ata::keyed_account(),
        ],
        ClobError::SameMint.into(),
        0,
    );

    // 2b. Uninitialized mint on CreateMarket.
    let uninit_mint = Account::new_with_data(10_000_000, vec![0u8; 82], &token_program_id());
    let mut uninit_mint_accts =
        create_market_accounts(alt_market_pdas, BASE_MINT, OTHER_MINT, AUTHORITY, PAYER);
    uninit_mint_accts[5] = (OTHER_MINT, uninit_mint);
    assert_rejected_atomically(
        &m.mollusk,
        &ix_create_market_default(
            alt_market_pdas,
            BASE_MINT,
            OTHER_MINT,
            AUTHORITY,
            PAYER,
            "UNINIT",
        ),
        &uninit_mint_accts,
        ClobError::InvalidMint.into(),
        0,
    );

    // 2c. Wrong mint token account on Deposit.
    let alice_other_ata = derive_ata(&ALICE, &OTHER_MINT);
    assert_rejected_atomically(
        &m.mollusk,
        &ix_deposit(
            m.market,
            m.seats,
            ALICE,
            alice_other_ata,
            alice_quote_ata,
            m.base_vault,
            m.quote_vault,
            1_000,
            0,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            (
                alice_other_ata,
                spl_token_account(&OTHER_MINT, &ALICE, 1_000_000),
            ),
            (alice_quote_ata, alice_quote.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ProgramError::InvalidAccountData,
        0,
    );

    // 2d. Frozen SPL token account rejected on Deposit and Withdraw.
    let frozen_alice_base = spl_token_account_with_state(&BASE_MINT, &ALICE, 1_000_000, true);
    assert_rejected_atomically(
        &m.mollusk,
        &ix_deposit(
            m.market,
            m.seats,
            ALICE,
            alice_base_ata,
            alice_quote_ata,
            m.base_vault,
            m.quote_vault,
            1_000,
            0,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            (alice_base_ata, frozen_alice_base.clone()),
            (alice_quote_ata, alice_quote.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ProgramError::InvalidAccountData,
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_withdraw(
            m.market,
            m.seats,
            ALICE,
            alice_base_ata,
            alice_quote_ata,
            m.base_vault,
            m.quote_vault,
            1_000,
            0,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            (alice_base_ata, frozen_alice_base),
            (alice_quote_ata, alice_quote.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ProgramError::InvalidAccountData,
        0,
    );

    // -------------------------------------------------------------------------
    // 3. Aliased accounts (market == bids, bids == asks, trader_base_ata == base_vault, etc.).
    // -------------------------------------------------------------------------
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.market,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            OrderType::PostOnly,
            90,
            1,
            99,
            1,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        Error::from(ErrorKind::DuplicateAccount).into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.bids,
            m.seats,
            ALICE,
            Side::Bid,
            OrderType::PostOnly,
            90,
            1,
            99,
            1,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        Error::from(ErrorKind::DuplicateAccount).into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_deposit(
            m.market,
            m.seats,
            ALICE,
            m.base_vault,
            alice_quote_ata,
            m.base_vault,
            m.quote_vault,
            1_000,
            0,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            (m.base_vault, m.base_vault_acct.clone()),
            (alice_quote_ata, alice_quote.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        Error::from(ErrorKind::DuplicateAccount).into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_withdraw_fees(m.market, AUTHORITY, m.quote_vault, m.quote_vault, 1),
        &[
            (m.market, m.market_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        Error::from(ErrorKind::DuplicateAccount).into(),
        0,
    );

    // -------------------------------------------------------------------------
    // 4. Non-canonical PDA bump & decoy non-ATA vault rejected.
    // -------------------------------------------------------------------------
    let params_seed = default_params_seed();
    let (bad_m, _) = find_non_canonical_pda(
        &[
            MARKET_SEED,
            AUTHORITY.as_ref(),
            BASE_MINT.as_ref(),
            OTHER_MINT.as_ref(),
            &params_seed,
        ],
        &PROGRAM,
    );
    let bad_pdas = MarketPdas::for_market(bad_m, &BASE_MINT, &OTHER_MINT);
    assert_rejected_atomically(
        &m.mollusk,
        &ix_create_market_default(bad_pdas, BASE_MINT, OTHER_MINT, AUTHORITY, PAYER, "BADBUMP"),
        &create_market_accounts(bad_pdas, BASE_MINT, OTHER_MINT, AUTHORITY, PAYER),
        ProgramError::InvalidSeeds,
        0,
    );

    // Decoy non-ATA vault on CreateMarket (valid SPL token account owned by alt_market_pdas.market, wrong address).
    let decoy_vault = Pubkey::new_from_array([0x5E; 32]);
    let mut decoy_create_pdas = alt_market_pdas;
    decoy_create_pdas.base_vault = decoy_vault;
    let mut decoy_create_accts =
        create_market_accounts(decoy_create_pdas, BASE_MINT, OTHER_MINT, AUTHORITY, PAYER);
    decoy_create_accts[6] = (
        decoy_vault,
        spl_token_account(&BASE_MINT, &alt_market_pdas.market, 0),
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_create_market_default(
            decoy_create_pdas,
            BASE_MINT,
            OTHER_MINT,
            AUTHORITY,
            PAYER,
            "DECOY",
        ),
        &decoy_create_accts,
        ProgramError::InvalidSeeds,
        0,
    );
    // Decoy non-ATA vault on Deposit (valid SPL token account owned by m.market, not stored base_vault).
    assert_rejected_atomically(
        &m.mollusk,
        &ix_deposit(
            m.market,
            m.seats,
            ALICE,
            alice_base_ata,
            alice_quote_ata,
            decoy_vault,
            m.quote_vault,
            1_000,
            0,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            (alice_base_ata, alice_base.clone()),
            (alice_quote_ata, alice_quote.clone()),
            (decoy_vault, spl_token_account(&BASE_MINT, &m.market, 0)),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ProgramError::InvalidSeeds,
        0,
    );

    // -------------------------------------------------------------------------
    // 5. Missing signer, unauthorized authority, unauthorized maker cancel hijack,
    //    wrong owner, swapped book type, and cross-market substitution.
    // -------------------------------------------------------------------------
    // 5a. Missing signer on SetPaused and PlaceOrder.
    let mut unsigned_pause = ix_set_paused(m.market, AUTHORITY, true);
    unsigned_pause.accounts[1].is_signer = false;
    assert_rejected_atomically(
        &m.mollusk,
        &unsigned_pause,
        &[
            (m.market, m.market_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
        ],
        ProgramError::MissingRequiredSignature,
        0,
    );
    let mut unsigned_place = ix_place_order(
        m.market,
        m.bids,
        m.asks,
        m.seats,
        ALICE,
        Side::Bid,
        OrderType::PostOnly,
        90,
        1,
        500,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    unsigned_place.accounts[4].is_signer = false;
    assert_rejected_atomically(
        &m.mollusk,
        &unsigned_place,
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ProgramError::MissingRequiredSignature,
        0,
    );

    // 5b. Wrong owner (valid MarketHeader bytes cloned into a System-owned account).
    let mut wrong_owner_market = m.market_acct.clone();
    wrong_owner_market.owner = SYSTEM;
    assert_rejected_atomically(
        &m.mollusk,
        &ix_set_paused(m.market, AUTHORITY, true),
        &[
            (m.market, wrong_owner_market),
            (AUTHORITY, system_account(10_000_000)),
        ],
        Error::from(ErrorKind::WrongOwner).into(),
        0,
    );

    // 5c. Swapped book account type (BidsBook vs AsksBook discriminator mismatch).
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.asks, // wrong book type in bids slot
            m.bids, // wrong book type in asks slot
            m.seats,
            ALICE,
            Side::Bid,
            OrderType::PostOnly,
            90,
            1,
            500,
            1,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        Error::from(ErrorKind::Discriminator).into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_cancel_order(m.market, m.asks, m.seats, ALICE, Side::Bid, alice_bid_key),
        &[
            (m.market, m.market_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
        ],
        Error::from(ErrorKind::Discriminator).into(),
        0,
    );

    // 5d. Cross-market book & seat substitution (valid program-owned PDAs from a different market).
    let other_market = LiveMarket::create_with_mints(CHARLIE, BASE_MINT, QUOTE_MINT, "OTHER");
    assert_rejected_atomically(
        &m.mollusk,
        &ix_cancel_order(
            m.market,
            other_market.bids,
            m.seats,
            ALICE,
            Side::Bid,
            alice_bid_key,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (other_market.bids, other_market.bids_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
        ],
        ProgramError::InvalidSeeds,
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_open_seat(m.market, other_market.seats, CHARLIE),
        &[
            (m.market, m.market_acct.clone()),
            (other_market.seats, other_market.seats_acct.clone()),
            (CHARLIE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ProgramError::InvalidSeeds,
        0,
    );

    // 5e. Unauthorized authority & unauthorized maker cancel hijack.
    assert_rejected_atomically(
        &m.mollusk,
        &ix_set_paused(m.market, ATTACKER, true),
        &[
            (m.market, m.market_acct.clone()),
            (ATTACKER, system_account(10_000_000)),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_withdraw_fees(m.market, ATTACKER, m.quote_vault, auth_quote_ata, 1),
        &[
            (m.market, m.market_acct.clone()),
            (ATTACKER, system_account(10_000_000)),
            (m.quote_vault, m.quote_vault_acct.clone()),
            (auth_quote_ata, auth_quote.clone()),
            mollusk_token::keyed_account(),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_reclaim_rent(m.market, m.bids, ATTACKER, ATTACKER, ReclaimTarget::Bids),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (ATTACKER, system_account(10_000_000)),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_close_market(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            m.base_vault,
            m.quote_vault,
            auth_base_ata,
            auth_quote_ata,
            ATTACKER,
            RECIPIENT,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            (auth_base_ata, auth_base.clone()),
            (auth_quote_ata, auth_quote.clone()),
            (ATTACKER, system_account(10_000_000)),
            (RECIPIENT, system_account(1_000_000)),
            mollusk_token::keyed_account(),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );
    // Unauthorized maker cancel hijack via CancelOrder (Bob trying to cancel Alice's bid).
    assert_rejected_atomically(
        &m.mollusk,
        &ix_cancel_order(m.market, m.bids, m.seats, BOB, Side::Bid, alice_bid_key),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (BOB, system_account(10_000_000)),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );
    // Unauthorized maker cancel hijack via BatchUpdate (Bob trying to cancel Alice's bid).
    assert_rejected_atomically(
        &m.mollusk,
        &ix_batch_update(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            BOB,
            Side::Bid,
            &[alice_bid_key],
            &[],
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (BOB, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );

    // -------------------------------------------------------------------------
    // 6. PostOnly crossing rejection (PlaceOrder & BatchUpdate, zero state change).
    // -------------------------------------------------------------------------
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            OrderType::PostOnly,
            105, // crosses Bob's ask @ 105
            1,
            501,
            4,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::PostOnlyWouldCross.into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_batch_update(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            &[alice_bid_key],
            &[(105, 1, 502)], // crosses Bob's ask @ 105 -> must abort before cancelling alice_bid_key
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::PostOnlyWouldCross.into(),
        0,
    );

    // -------------------------------------------------------------------------
    // 7. FillOrKill insufficient liquidity rejection (zero state change).
    // -------------------------------------------------------------------------
    // Only 5 lots resting on asks @ 105; requesting 6 lots FOK must fail atomically.
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            OrderType::FillOrKill,
            105,
            6,
            503,
            4,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::FokUnfilled.into(),
        0,
    );

    // -------------------------------------------------------------------------
    // 8. SelfTradeBehavior::Abort rejection + wallet Swap self-trade rejection.
    // -------------------------------------------------------------------------
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Ask,
            OrderType::Limit,
            100, // crosses Alice's own bid @ 100
            1,
            504,
            4,
            SelfTradeBehavior::Abort,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::SelfTradeAborted.into(),
        0,
    );
    // Wallet Swap self-trade rejection: Alice tries to wallet-swap into her own bid @ 100.
    assert_rejected_atomically(
        &m.mollusk,
        &ix_swap(
            m.market,
            m.bids,
            m.seats,
            ALICE,
            alice_base_ata,
            alice_quote_ata,
            m.base_vault,
            m.quote_vault,
            Side::Ask,
            100,
            1,
            u64::MAX,
            1,
            4,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            (alice_base_ata, alice_base),
            (alice_quote_ata, alice_quote),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ClobError::SelfTradeAborted.into(),
        0,
    );

    // -------------------------------------------------------------------------
    // 9. Swap SlippageExceeded rejection (0 fills, min_out_atoms, max_in_atoms).
    // -------------------------------------------------------------------------
    assert_rejected_atomically(
        &m.mollusk,
        &ix_swap(
            m.market,
            m.asks,
            m.seats,
            SWAPPER,
            swapper_base_ata,
            swapper_quote_ata,
            m.base_vault,
            m.quote_vault,
            Side::Bid,
            104, // below best ask 105 -> 0 fills
            1,
            u64::MAX,
            1,
            4,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (SWAPPER, system_account(10_000_000)),
            (swapper_base_ata, swapper_base.clone()),
            (swapper_quote_ata, swapper_quote.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ClobError::SlippageExceeded.into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_swap(
            m.market,
            m.asks,
            m.seats,
            SWAPPER,
            swapper_base_ata,
            swapper_quote_ata,
            m.base_vault,
            m.quote_vault,
            Side::Bid,
            105,
            5,
            u64::MAX,
            5_001, // actual output is 5_000 base atoms < 5_001
            4,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (SWAPPER, system_account(10_000_000)),
            (swapper_base_ata, swapper_base.clone()),
            (swapper_quote_ata, swapper_quote.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ClobError::SlippageExceeded.into(),
        0,
    );
    // max_in_atoms too tight: 5 lots @ 105 = 525 quote + 1 fee = 526 > 525 -> SlippageExceeded.
    assert_rejected_atomically(
        &m.mollusk,
        &ix_swap(
            m.market,
            m.asks,
            m.seats,
            SWAPPER,
            swapper_base_ata,
            swapper_quote_ata,
            m.base_vault,
            m.quote_vault,
            Side::Bid,
            105,
            5,
            525, // actual input is 526 quote atoms > 525
            5_000,
            4,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (SWAPPER, system_account(10_000_000)),
            (swapper_base_ata, swapper_base),
            (swapper_quote_ata, swapper_quote),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ClobError::SlippageExceeded.into(),
        0,
    );
    // Changing immutable market parameters yields a distinct MarketHeader PDA.
    let (default_pda, _) = market_pda(&AUTHORITY, &BASE_MINT, &QUOTE_MINT);
    let (higher_fee_pda, _) = market_pda_with_params(
        &AUTHORITY,
        &BASE_MINT,
        &QUOTE_MINT,
        BASE_LOT_SIZE,
        QUOTE_LOT_SIZE,
        TICK_SIZE,
        TAKER_FEE_BPS + 50,
    );
    assert_ne!(default_pda, higher_fee_pda);

    // -------------------------------------------------------------------------
    // 10. ReclaimRent below threshold rejection (strict 4 KiB minimum spare threshold).
    // -------------------------------------------------------------------------
    assert_rejected_atomically(
        &m.mollusk,
        &ix_reclaim_rent(m.market, m.bids, AUTHORITY, RECIPIENT, ReclaimTarget::Bids),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
            (RECIPIENT, system_account(1_000_000)),
        ],
        ClobError::BelowReclaimThreshold.into(),
        0,
    );

    // -------------------------------------------------------------------------
    // 10b. Limit/IOC/FOK with max_fills == 0, trailing bytes, invalid enums,
    //      and invalid BatchUpdate (duplicate/unsorted cancel keys & 0/0 empty).
    // -------------------------------------------------------------------------
    for order_type in [
        OrderType::Limit,
        OrderType::ImmediateOrCancel,
        OrderType::FillOrKill,
    ] {
        assert_rejected_atomically(
            &m.mollusk,
            &ix_place_order(
                m.market,
                m.bids,
                m.asks,
                m.seats,
                ALICE,
                Side::Bid,
                order_type,
                105,
                1,
                505,
                0, // max_fills == 0 rejected for non-PostOnly
                SelfTradeBehavior::CancelMaker,
            ),
            &[
                (m.market, m.market_acct.clone()),
                (m.bids, m.bids_acct.clone()),
                (m.asks, m.asks_acct.clone()),
                (m.seats, m.seats_acct.clone()),
                (ALICE, system_account(10_000_000)),
                mollusk_svm::program::keyed_account_for_system_program(),
            ],
            ClobError::ZeroAmount.into(),
            0,
        );
    }

    // Trailing instruction bytes rejected (`guard::decode_ix`).
    let mut trailing_pause = ix_set_paused(m.market, AUTHORITY, true);
    trailing_pause.data.push(0);
    assert_rejected_atomically(
        &m.mollusk,
        &trailing_pause,
        &[
            (m.market, m.market_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
        ],
        ProgramError::InvalidInstructionData,
        0,
    );
    let mut trailing_reclaim =
        ix_reclaim_rent(m.market, m.bids, AUTHORITY, RECIPIENT, ReclaimTarget::Bids);
    trailing_reclaim.data.push(1); // old 3-byte force payload now rejected as trailing garbage
    assert_rejected_atomically(
        &m.mollusk,
        &trailing_reclaim,
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
            (RECIPIENT, system_account(1_000_000)),
        ],
        ProgramError::InvalidInstructionData,
        0,
    );

    // Invalid enum bytes: invalid opcode, Side, OrderType, SelfTradeBehavior, target_kind, bool.
    let bad_opcode_ix = Instruction {
        program_id: PROGRAM,
        accounts: vec![],
        data: vec![99],
    };
    assert_rejected_atomically(
        &m.mollusk,
        &bad_opcode_ix,
        &[],
        ProgramError::InvalidInstructionData,
        0,
    );
    let mut bad_bool = ix_set_paused(m.market, AUTHORITY, true);
    bad_bool.data[1] = 2;
    assert_rejected_atomically(
        &m.mollusk,
        &bad_bool,
        &[
            (m.market, m.market_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
        ],
        ProgramError::InvalidInstructionData,
        0,
    );
    let mut bad_reclaim =
        ix_reclaim_rent(m.market, m.bids, AUTHORITY, RECIPIENT, ReclaimTarget::Bids);
    bad_reclaim.data[1] = 3;
    assert_rejected_atomically(
        &m.mollusk,
        &bad_reclaim,
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
            (RECIPIENT, system_account(1_000_000)),
        ],
        ProgramError::InvalidInstructionData,
        0,
    );
    let place_accts = vec![
        (m.market, m.market_acct.clone()),
        (m.bids, m.bids_acct.clone()),
        (m.asks, m.asks_acct.clone()),
        (m.seats, m.seats_acct.clone()),
        (ALICE, system_account(10_000_000)),
        mollusk_svm::program::keyed_account_for_system_program(),
    ];
    for (byte_idx, bad_val) in [(1usize, 2u8), (2, 4), (28, 2)] {
        let mut bad_place = ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            OrderType::PostOnly,
            90,
            1,
            506,
            1,
            SelfTradeBehavior::CancelMaker,
        );
        bad_place.data[byte_idx] = bad_val;
        assert_rejected_atomically(
            &m.mollusk,
            &bad_place,
            &place_accts,
            ProgramError::InvalidInstructionData,
            0,
        );
    }

    // Duplicate cancel keys, unsorted cancel keys, and empty 0/0 BatchUpdate -> InvalidBatch.
    let key_lo = logic::encode_bid_key(90, 1);
    let key_hi = logic::encode_bid_key(100, 1);
    for (cancels, posts) in [
        (vec![alice_bid_key, alice_bid_key], vec![]),
        (vec![key_hi, key_lo], vec![]),
        (vec![], vec![]),
    ] {
        assert_rejected_atomically(
            &m.mollusk,
            &ix_batch_update(
                m.market,
                m.bids,
                m.asks,
                m.seats,
                ALICE,
                Side::Bid,
                &cancels,
                &posts,
            ),
            &place_accts,
            ClobError::InvalidBatch.into(),
            0,
        );
    }

    // -------------------------------------------------------------------------
    // 11. CloseSeat with open orders OR nonzero balance rejected.
    // -------------------------------------------------------------------------
    assert_rejected_atomically(
        &m.mollusk,
        &ix_close_seat(m.market, m.seats, ALICE),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
        ],
        ClobError::OpenOrdersRemaining.into(),
        0,
    );
    // Cancel Alice's open bid; she still has nonzero free balance -> InsufficientFunds.
    m.cancel_order(ALICE, Side::Bid, alice_bid_key);
    assert_rejected_atomically(
        &m.mollusk,
        &ix_close_seat(m.market, m.seats, ALICE),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
        ],
        ClobError::InsufficientFunds.into(),
        0,
    );

    // -------------------------------------------------------------------------
    // 12. CloseMarket with remaining orders, seats, or unwithdrawn fees rejected.
    // -------------------------------------------------------------------------
    let close_ix = ix_close_market(
        m.market,
        m.bids,
        m.asks,
        m.seats,
        m.base_vault,
        m.quote_vault,
        auth_base_ata,
        auth_quote_ata,
        AUTHORITY,
        RECIPIENT,
    );
    let close_accts = |m: &LiveMarket| {
        vec![
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            (auth_base_ata, auth_base.clone()),
            (auth_quote_ata, auth_quote.clone()),
            (AUTHORITY, system_account(10_000_000)),
            (RECIPIENT, system_account(1_000_000)),
            mollusk_token::keyed_account(),
        ]
    };
    // 12a. Remaining ask + seats + fees.
    assert_rejected_atomically(
        &m.mollusk,
        &close_ix,
        &close_accts(&m),
        ClobError::MarketNotEmpty.into(),
        0,
    );
    // 12b. Cancel Bob's ask, drain & close all seats -> still has unwithdrawn fees -> MarketNotEmpty!
    m.cancel_order(BOB, Side::Ask, bob_ask_key);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 0);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 0);
    let a_s = read_seat(&m.seats_acct, &ALICE);
    m.withdraw(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        a_s.base_free,
        a_s.quote_free,
    );
    let b_s = read_seat(&m.seats_acct, &BOB);
    m.withdraw(
        BOB,
        bob_base_ata,
        &mut bob_base,
        bob_quote_ata,
        &mut bob_quote,
        b_s.base_free,
        b_s.quote_free,
    );
    m.close_seat(ALICE);
    // Still 1 active seat (Bob) -> MarketNotEmpty.
    assert_rejected_atomically(
        &m.mollusk,
        &close_ix,
        &close_accts(&m),
        ClobError::MarketNotEmpty.into(),
        0,
    );
    m.close_seat(BOB);
    // 0 orders, 0 seats, but collected_quote_fees > 0 -> MarketNotEmpty!
    assert!(
        open_verified::<MarketHeader>(&m.market_acct.data)
            .unwrap()
            .collected_quote_fees()
            > 0
    );
    assert_rejected_atomically(
        &m.mollusk,
        &close_ix,
        &close_accts(&m),
        ClobError::MarketNotEmpty.into(),
        0,
    );

    // -------------------------------------------------------------------------
    // 13. Pre-created canonical vault ATA & 1-lamport dust PDA griefing defence.
    // -------------------------------------------------------------------------
    // An attacker pre-creates canonical base_vault and quote_vault ATAs AND pre-funds
    // all 4 PDAs with 1 lamport of dust before CreateMarket. Both must succeed cleanly!
    let mut grief_accts =
        create_market_accounts(alt_market_pdas, BASE_MINT, OTHER_MINT, AUTHORITY, PAYER);
    grief_accts[0].1 = system_account(1);
    grief_accts[1].1 = system_account(1);
    grief_accts[2].1 = system_account(1);
    grief_accts[3].1 = system_account(1);
    grief_accts[6].1 = spl_token_account(&BASE_MINT, &alt_market_pdas.market, 0);
    grief_accts[7].1 = spl_token_account(&OTHER_MINT, &alt_market_pdas.market, 0);
    m.mollusk.process_and_validate_instruction(
        &ix_create_market_default(
            alt_market_pdas,
            BASE_MINT,
            OTHER_MINT,
            AUTHORITY,
            PAYER,
            "PRE-ATA",
        ),
        &grief_accts,
        &[
            Check::success(),
            Check::account(&alt_market_pdas.market)
                .owner(&PROGRAM)
                .build(),
            Check::account(&alt_market_pdas.bids)
                .owner(&PROGRAM)
                .build(),
            Check::account(&alt_market_pdas.asks)
                .owner(&PROGRAM)
                .build(),
            Check::account(&alt_market_pdas.seats)
                .owner(&PROGRAM)
                .build(),
            Check::account(&alt_market_pdas.base_vault)
                .owner(&token_program_id())
                .build(),
            Check::account(&alt_market_pdas.quote_vault)
                .owner(&token_program_id())
                .build(),
        ],
    );
}

#[test]
fn limit_order_exhausting_max_fills_drops_remainder_without_crossing_book() {
    let mut m = LiveMarket::create();
    m.open_seat(ALICE);
    m.open_seat(BOB);

    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let bob_base_ata = derive_ata(&BOB, &BASE_MINT);
    let bob_quote_ata = derive_ata(&BOB, &QUOTE_MINT);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 1_000_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 1_000_000);
    let mut bob_base = spl_token_account(&BASE_MINT, &BOB, 1_000_000);
    let mut bob_quote = spl_token_account(&QUOTE_MINT, &BOB, 1_000_000);

    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        100_000,
        500_000,
    );
    m.deposit(
        BOB,
        bob_base_ata,
        &mut bob_base,
        bob_quote_ata,
        &mut bob_quote,
        500_000,
        100_000,
    );

    // Seed resting bid @ 100 and 3 crossing asks @ 105, 106, 107 (2 lots each).
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::PostOnly,
        100,
        2,
        1,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    for (i, price) in [105u64, 106, 107].into_iter().enumerate() {
        m.place_order(
            BOB,
            Side::Ask,
            OrderType::PostOnly,
            price,
            2,
            10 + i as u64,
            1,
            SelfTradeBehavior::CancelMaker,
        );
    }

    // Alice places Limit bid @ 110 for 10 lots with max_fills = 2:
    // fills the 2 best asks (105 and 106 -> 4 lots total), sees ask @ 107 still crosses,
    // and MUST drop the remaining 6 lots instead of posting a crossing bid @ 110!
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::Limit,
        110,
        10,
        20,
        2,
        SelfTradeBehavior::CancelMaker,
    );

    let bids_view = open_verified::<BidsBook>(&m.bids_acct.data).unwrap();
    let asks_view = open_verified::<AsksBook>(&m.asks_acct.data).unwrap();
    assert_eq!(bids_view.orders().unwrap().len().unwrap(), 1);
    assert_eq!(asks_view.orders().unwrap().len().unwrap(), 1);

    let (best_bid_key, _) = bids_view
        .orders()
        .unwrap()
        .last_key_value()
        .unwrap()
        .unwrap();
    let (best_ask_key, _) = asks_view
        .orders()
        .unwrap()
        .last_key_value()
        .unwrap()
        .unwrap();
    let best_bid = logic::decode_bid_key(best_bid_key).0;
    let best_ask = logic::decode_ask_key(best_ask_key).0;
    assert_eq!(best_bid, 100);
    assert_eq!(best_ask, 107);
    assert!(best_bid < best_ask, "book must never be crossed");
    assert_eq!(read_seat(&m.seats_acct, &ALICE).base_free, 104_000);
    assert_eq!(read_seat(&m.seats_acct, &ALICE).open_orders, 1);
}

#[test]
fn max_open_orders_per_seat_rejects_129th_order() {
    let mut m = LiveMarket::create();
    m.open_seat(ALICE);

    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 1_000_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 10_000_000);
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        500_000,
        5_000_000,
    );

    // Fill Alice's seat to exactly MAX_OPEN_ORDERS_PER_SEAT (128) via 8 batches of 16.
    for batch in 0..8u64 {
        let posts: Vec<(u64, u64, u64)> = (0..16u64)
            .map(|j| (10 + batch * 16 + j, 1, 1 + batch * 16 + j))
            .collect();
        m.batch_update(ALICE, Side::Bid, &[], &posts);
    }
    assert_eq!(
        read_seat(&m.seats_acct, &ALICE).open_orders,
        MAX_OPEN_ORDERS_PER_SEAT
    );

    let place_accts = vec![
        (m.market, m.market_acct.clone()),
        (m.bids, m.bids_acct.clone()),
        (m.asks, m.asks_acct.clone()),
        (m.seats, m.seats_acct.clone()),
        (ALICE, system_account(100_000_000)),
        mollusk_svm::program::keyed_account_for_system_program(),
    ];

    // 129th order via PlaceOrder is rejected atomically.
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            OrderType::PostOnly,
            200,
            1,
            999,
            1,
            SelfTradeBehavior::CancelMaker,
        ),
        &place_accts,
        ClobError::MaxOpenOrdersExceeded.into(),
        0,
    );
    // 129th order via BatchUpdate (0 cancels, 1 post) is also rejected atomically
    // (Phase 1 tops up book rent via 1 System CPI before Phase 2 rolls back on MaxOpenOrdersExceeded).
    assert_rejected_atomically(
        &m.mollusk,
        &ix_batch_update(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            &[],
            &[(200, 1, 1000)],
        ),
        &place_accts,
        ClobError::MaxOpenOrdersExceeded.into(),
        1,
    );
    // Atomic 1-cancel + 1-post BatchUpdate at the 128 cap still succeeds (unlocks first, then locks).
    let (best_bid_key, _) = open_verified::<BidsBook>(&m.bids_acct.data)
        .unwrap()
        .orders()
        .unwrap()
        .last_key_value()
        .unwrap()
        .unwrap();
    m.batch_update(ALICE, Side::Bid, &[best_bid_key], &[(200, 1, 1001)]);
    assert_eq!(
        read_seat(&m.seats_acct, &ALICE).open_orders,
        MAX_OPEN_ORDERS_PER_SEAT
    );
}

#[test]
fn cancel_only_batch_update_succeeds_at_zero_spare_bytes_without_rent() {
    let mut m = LiveMarket::create();
    m.open_seat(ALICE);

    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 1_000_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 1_000_000);
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        100_000,
        100_000,
    );
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::PostOnly,
        100,
        5,
        1,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    let (bid_key, _) = open_verified::<BidsBook>(&m.bids_acct.data)
        .unwrap()
        .orders()
        .unwrap()
        .last_key_value()
        .unwrap()
        .unwrap();

    // Trim BidsBook to exact used_len (0 spare bytes) with exact rent minimum balance,
    // and give ALICE 0 lamports so any rent top-up CPI would immediately fail.
    let used = 16
        + open_verified::<BidsBook>(&m.bids_acct.data)
            .unwrap()
            .as_bytes()
            .len();
    m.bids_acct.data.truncate(used);
    m.bids_acct.lamports = m.mollusk.sysvars().rent.minimum_balance(used);

    let res = m.mollusk.process_and_validate_instruction(
        &ix_batch_update(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            &[bid_key],
            &[],
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(0)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    assert_eq!(res.get_account(&ALICE).unwrap().lamports, 0);
    m.market_acct = res.get_account(&m.market).unwrap().clone();
    m.bids_acct = res.get_account(&m.bids).unwrap().clone();
    m.seats_acct = res.get_account(&m.seats).unwrap().clone();
    assert_eq!(
        open_verified::<BidsBook>(&m.bids_acct.data)
            .unwrap()
            .orders()
            .unwrap()
            .len()
            .unwrap(),
        0
    );
    m.assert_invariants();
}

#[test]
fn close_market_sweeps_unsolicited_vault_dust_closes_vaults_and_blocks_closed_access() {
    let mut m = LiveMarket::create();

    // Simulate unsolicited third-party SPL token transfers ("dust") sent directly to vaults.
    let base_dust: u64 = 777;
    let quote_dust: u64 = 333;
    m.base_vault_acct = spl_token_account(&BASE_MINT, &m.market, base_dust);
    m.quote_vault_acct = spl_token_account(&QUOTE_MINT, &m.market, quote_dust);

    let auth_base_ata = derive_ata(&AUTHORITY, &BASE_MINT);
    let auth_quote_ata = derive_ata(&AUTHORITY, &QUOTE_MINT);
    let auth_base = spl_token_account(&BASE_MINT, &AUTHORITY, 100);
    let auth_quote = spl_token_account(&QUOTE_MINT, &AUTHORITY, 200);
    let recipient_acct = system_account(1_000_000);

    let expected_refund = m.market_acct.lamports
        + m.bids_acct.lamports
        + m.asks_acct.lamports
        + m.seats_acct.lamports
        + m.base_vault_acct.lamports
        + m.quote_vault_acct.lamports;

    let res = m.mollusk.process_and_validate_instruction(
        &ix_close_market(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            m.base_vault,
            m.quote_vault,
            auth_base_ata,
            auth_quote_ata,
            AUTHORITY,
            RECIPIENT,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            (auth_base_ata, auth_base),
            (auth_quote_ata, auth_quote),
            (AUTHORITY, system_account(10_000_000)),
            (RECIPIENT, recipient_acct),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );

    // Unsolicited dust swept to authority ATAs.
    assert_eq!(
        token_balance(res.get_account(&auth_base_ata).unwrap()),
        100 + base_dust
    );
    assert_eq!(
        token_balance(res.get_account(&auth_quote_ata).unwrap()),
        200 + quote_dust
    );
    // Both SPL Token vaults and all 4 PDAs closed (lamports == 0, empty data).
    for pk in [
        m.market,
        m.bids,
        m.asks,
        m.seats,
        m.base_vault,
        m.quote_vault,
    ] {
        let closed = res.get_account(&pk).unwrap();
        assert_eq!(closed.lamports, 0, "account {pk} was not closed");
        assert!(closed.data.is_empty(), "account {pk} data not cleared");
    }
    assert_eq!(
        res.get_account(&RECIPIENT).unwrap().lamports,
        1_000_000 + expected_refund
    );

    // Post-CloseMarket account is reassigned to System with 0 lamports (rejected with WrongOwner),
    // and any same-tx zero-lamport program-owned account access is rejected with ErrorKind::Closed.
    let closed_market = res.get_account(&m.market).unwrap().clone();
    assert_eq!(closed_market.lamports, 0);
    assert_eq!(closed_market.owner, SYSTEM);
    assert_rejected_atomically(
        &m.mollusk,
        &ix_set_paused(m.market, AUTHORITY, true),
        &[
            (m.market, closed_market),
            (AUTHORITY, system_account(10_000_000)),
        ],
        Error::from(ErrorKind::WrongOwner).into(),
        0,
    );
    let mut zero_lamport_market = m.market_acct.clone();
    zero_lamport_market.lamports = 0;
    assert_rejected_atomically(
        &m.mollusk,
        &ix_set_paused(m.market, AUTHORITY, true),
        &[
            (m.market, zero_lamport_market),
            (AUTHORITY, system_account(10_000_000)),
        ],
        Error::from(ErrorKind::Closed).into(),
        0,
    );
}

#[test]
fn close_seat_eviction_and_zero_dust_close_market_work_cleanly() {
    let mut m = LiveMarket::create();

    // Stranger (ATTACKER) opens an empty seat and Alice opens a funded seat.
    m.open_seat(ATTACKER);
    m.open_seat(ALICE);
    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 10_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 10_000);
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        5_000,
        0,
    );

    // While unpaused, authority CANNOT evict another user's empty seat (Unauthorized).
    assert_rejected_atomically(
        &m.mollusk,
        &ix_close_seat_for(m.market, m.seats, AUTHORITY, ATTACKER),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );

    // Pause the market for wind-down.
    m.set_paused(true);

    // Non-authority stranger still CANNOT evict someone else's empty seat while paused.
    assert_rejected_atomically(
        &m.mollusk,
        &ix_close_seat_for(m.market, m.seats, BOB, ATTACKER),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (BOB, system_account(10_000_000)),
        ],
        Error::from(ErrorKind::Unauthorized).into(),
        0,
    );

    // Paused authority CANNOT evict Alice's funded seat (InsufficientFunds).
    assert_rejected_atomically(
        &m.mollusk,
        &ix_close_seat_for(m.market, m.seats, AUTHORITY, ALICE),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
        ],
        ClobError::InsufficientFunds.into(),
        0,
    );

    // Paused authority CAN evict ATTACKER's abandoned empty seat so it cannot DoS CloseMarket.
    let res = m.mollusk.process_and_validate_instruction(
        &ix_close_seat_for(m.market, m.seats, AUTHORITY, ATTACKER),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
        ],
        &[Check::success()],
    );
    m.market_acct = res.get_account(&m.market).unwrap().clone();
    m.seats_acct = res.get_account(&m.seats).unwrap().clone();
    m.assert_invariants();

    // Authority eviction permanently latches `closing = true`, blocking unpause so the
    // authority cannot cycle pause -> evict -> reclaim -> unpause to harvest seat rent.
    assert!(open_verified::<MarketHeader>(&m.market_acct.data)
        .unwrap()
        .closing()
        .unwrap());
    assert_rejected_atomically(
        &m.mollusk,
        &ix_set_paused(m.market, AUTHORITY, false),
        &[
            (m.market, m.market_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
        ],
        ClobError::Paused.into(),
        0,
    );

    // Alice withdraws and closes her own seat while paused.
    m.withdraw(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        5_000,
        0,
    );
    m.close_seat(ALICE);

    // CloseMarket with 0 vault dust succeeds even if authority_base_ata is frozen and
    // authority_quote_ata is uninitialized (dummy non-token account).
    let frozen_base_ata = derive_ata(&AUTHORITY, &BASE_MINT);
    let frozen_base = spl_token_account_with_state(&BASE_MINT, &AUTHORITY, 0, true); // Frozen
    let uninit_quote_ata = derive_ata(&AUTHORITY, &QUOTE_MINT);
    let res = m.mollusk.process_and_validate_instruction(
        &ix_close_market(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            m.base_vault,
            m.quote_vault,
            frozen_base_ata,
            uninit_quote_ata,
            AUTHORITY,
            RECIPIENT,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            (frozen_base_ata, frozen_base),
            (uninit_quote_ata, Account::default()),
            (AUTHORITY, system_account(10_000_000)),
            (RECIPIENT, system_account(1_000_000)),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );
    for pk in [
        m.market,
        m.bids,
        m.asks,
        m.seats,
        m.base_vault,
        m.quote_vault,
    ] {
        assert_eq!(res.get_account(&pk).unwrap().lamports, 0);
    }
}

#[test]
fn ask_taker_fills_distinct_bids_full_partial_and_multi_maker_sweep() {
    let mut m = LiveMarket::create();
    m.open_seat(ALICE);
    m.open_seat(BOB);
    m.open_seat(CHARLIE);

    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 100_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 100_000);
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        0,
        50_000,
    );

    let charlie_base_ata = derive_ata(&CHARLIE, &BASE_MINT);
    let charlie_quote_ata = derive_ata(&CHARLIE, &QUOTE_MINT);
    let mut charlie_base = spl_token_account(&BASE_MINT, &CHARLIE, 100_000);
    let mut charlie_quote = spl_token_account(&QUOTE_MINT, &CHARLIE, 100_000);
    m.deposit(
        CHARLIE,
        charlie_base_ata,
        &mut charlie_base,
        charlie_quote_ata,
        &mut charlie_quote,
        0,
        50_000,
    );

    let bob_base_ata = derive_ata(&BOB, &BASE_MINT);
    let bob_quote_ata = derive_ata(&BOB, &QUOTE_MINT);
    let mut bob_base = spl_token_account(&BASE_MINT, &BOB, 100_000);
    let mut bob_quote = spl_token_account(&QUOTE_MINT, &BOB, 100_000);
    m.deposit(
        BOB,
        bob_base_ata,
        &mut bob_base,
        bob_quote_ata,
        &mut bob_quote,
        50_000,
        0,
    );

    // Makers rest 3 Bids across 2 distinct makers:
    // Alice: 3 lots @ 105 (315 quote), Charlie: 5 lots @ 103 (515 quote), Alice: 4 lots @ 100 (400 quote).
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::PostOnly,
        105,
        3,
        1,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    m.place_order(
        CHARLIE,
        Side::Bid,
        OrderType::PostOnly,
        103,
        5,
        2,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::PostOnly,
        100,
        4,
        3,
        1,
        SelfTradeBehavior::CancelMaker,
    );

    // Bob sweeps 10 lots as an Ask taker @ limit 100:
    // - Fill 1 (full): 3 lots @ 105 (q = 315, fee = ceil(315*10/10000) = 1, net = 314)
    // - Fill 2 (full): 5 lots @ 103 (q = 515, fee = ceil(515*10/10000) = 1, net = 514)
    // - Fill 3 (partial): 2 lots @ 100 (q = 200, fee = ceil(200*10/10000) = 1, net = 199), 2 lots remain on Alice's bid
    m.place_order(
        BOB,
        Side::Ask,
        OrderType::Limit,
        100,
        10,
        10,
        16,
        SelfTradeBehavior::CancelMaker,
    );

    let alice_s = read_seat(&m.seats_acct, &ALICE);
    let charlie_s = read_seat(&m.seats_acct, &CHARLIE);
    let bob_s = read_seat(&m.seats_acct, &BOB);

    assert_eq!(alice_s.base_free, 5 * BASE_LOT_SIZE);
    assert_eq!(alice_s.quote_locked, 2 * 100);
    assert_eq!(alice_s.open_orders, 1);

    assert_eq!(charlie_s.base_free, 5 * BASE_LOT_SIZE);
    assert_eq!(charlie_s.quote_locked, 0);
    assert_eq!(charlie_s.open_orders, 0);

    assert_eq!(bob_s.base_free, 50_000 - 10 * BASE_LOT_SIZE);
    assert_eq!(bob_s.quote_free, 314 + 514 + 199);
    assert_eq!(bob_s.open_orders, 0);

    let hdr = open_verified::<MarketHeader>(&m.market_acct.data).unwrap();
    assert_eq!(hdr.collected_quote_fees(), 3);
    assert_eq!(hdr.active_bids(), 1);
    assert_eq!(hdr.active_asks(), 0);

    // Bob places another Ask @ 99 for 5 lots: fills Alice's remaining 2 lots @ 100 and rests 3 lots @ 99.
    m.place_order(
        BOB,
        Side::Ask,
        OrderType::Limit,
        99,
        5,
        11,
        16,
        SelfTradeBehavior::CancelMaker,
    );
    let alice_s = read_seat(&m.seats_acct, &ALICE);
    let bob_s = read_seat(&m.seats_acct, &BOB);
    assert_eq!(alice_s.base_free, 7 * BASE_LOT_SIZE);
    assert_eq!(alice_s.quote_locked, 0);
    assert_eq!(alice_s.open_orders, 0);
    assert_eq!(bob_s.base_locked, 3 * BASE_LOT_SIZE);
    assert_eq!(bob_s.quote_free, 314 + 514 + 199 + 199);
    assert_eq!(bob_s.open_orders, 1);
}

#[test]
fn price_time_fifo_tie_breaker_on_both_bid_and_ask_sides() {
    let mut m = LiveMarket::create();
    m.open_seat(ALICE);
    m.open_seat(CHARLIE);
    m.open_seat(BOB);

    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 100_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 100_000);
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        50_000,
        50_000,
    );

    let charlie_base_ata = derive_ata(&CHARLIE, &BASE_MINT);
    let charlie_quote_ata = derive_ata(&CHARLIE, &QUOTE_MINT);
    let mut charlie_base = spl_token_account(&BASE_MINT, &CHARLIE, 100_000);
    let mut charlie_quote = spl_token_account(&QUOTE_MINT, &CHARLIE, 100_000);
    m.deposit(
        CHARLIE,
        charlie_base_ata,
        &mut charlie_base,
        charlie_quote_ata,
        &mut charlie_quote,
        50_000,
        50_000,
    );

    let bob_base_ata = derive_ata(&BOB, &BASE_MINT);
    let bob_quote_ata = derive_ata(&BOB, &QUOTE_MINT);
    let mut bob_base = spl_token_account(&BASE_MINT, &BOB, 100_000);
    let mut bob_quote = spl_token_account(&QUOTE_MINT, &BOB, 100_000);
    m.deposit(
        BOB,
        bob_base_ata,
        &mut bob_base,
        bob_quote_ata,
        &mut bob_quote,
        50_000,
        50_000,
    );

    // Bid side FIFO: Alice posts first @ 100, Charlie posts second @ 100.
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::PostOnly,
        100,
        5,
        1,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    m.place_order(
        CHARLIE,
        Side::Bid,
        OrderType::PostOnly,
        100,
        5,
        2,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    // Bob sells 5 lots @ 100 IOC -> Alice (earlier seq) must be filled first!
    m.place_order(
        BOB,
        Side::Ask,
        OrderType::ImmediateOrCancel,
        100,
        5,
        3,
        4,
        SelfTradeBehavior::CancelMaker,
    );
    assert_eq!(read_seat(&m.seats_acct, &ALICE).base_free, 50_000 + 5_000);
    assert_eq!(read_seat(&m.seats_acct, &ALICE).open_orders, 0);
    assert_eq!(read_seat(&m.seats_acct, &CHARLIE).base_free, 50_000);
    assert_eq!(read_seat(&m.seats_acct, &CHARLIE).open_orders, 1);

    // Ask side FIFO: Alice posts first @ 110, Charlie posts second @ 110.
    m.place_order(
        ALICE,
        Side::Ask,
        OrderType::PostOnly,
        110,
        5,
        4,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    m.place_order(
        CHARLIE,
        Side::Ask,
        OrderType::PostOnly,
        110,
        5,
        5,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    // Bob buys 5 lots @ 110 IOC -> Alice (earlier seq) must be filled first!
    m.place_order(
        BOB,
        Side::Bid,
        OrderType::ImmediateOrCancel,
        110,
        5,
        6,
        4,
        SelfTradeBehavior::CancelMaker,
    );
    assert_eq!(
        read_seat(&m.seats_acct, &ALICE).quote_free,
        50_000 - 500 + 550
    );
    assert_eq!(read_seat(&m.seats_acct, &ALICE).open_orders, 0);
    assert_eq!(read_seat(&m.seats_acct, &CHARLIE).open_orders, 2);
}

#[test]
fn atomic_rollback_when_phase1_pops_book_and_phase2_fails() {
    let mut m = LiveMarket::create();
    m.open_seat(ALICE);
    m.open_seat(BOB);
    m.open_seat(CHARLIE); // Funded with 0 tokens.

    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 100_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 100_000);
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        0,
        50_000,
    );

    let bob_base_ata = derive_ata(&BOB, &BASE_MINT);
    let bob_quote_ata = derive_ata(&BOB, &QUOTE_MINT);
    let mut bob_base = spl_token_account(&BASE_MINT, &BOB, 100_000);
    let mut bob_quote = spl_token_account(&QUOTE_MINT, &BOB, 100_000);
    m.deposit(
        BOB,
        bob_base_ata,
        &mut bob_base,
        bob_quote_ata,
        &mut bob_quote,
        50_000,
        0,
    );

    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::PostOnly,
        90,
        5,
        1,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    m.place_order(
        BOB,
        Side::Ask,
        OrderType::PostOnly,
        100,
        5,
        2,
        1,
        SelfTradeBehavior::CancelMaker,
    );

    // Phase 1 pops Bob's Ask, Phase 2 fails with SeatNotFound (ATTACKER has no seat).
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ATTACKER,
            Side::Bid,
            OrderType::ImmediateOrCancel,
            100,
            5,
            10,
            4,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ATTACKER, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::SeatNotFound.into(),
        0,
    );

    // Phase 1 pops Bob's Ask, Phase 2 fails with InsufficientFunds (CHARLIE has 0 quote).
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            CHARLIE,
            Side::Bid,
            OrderType::ImmediateOrCancel,
            100,
            5,
            11,
            4,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (CHARLIE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::InsufficientFunds.into(),
        0,
    );

    // Phase 1 pops Alice's Bid, Phase 2 fails with InsufficientFunds (CHARLIE has 0 base).
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            CHARLIE,
            Side::Ask,
            OrderType::ImmediateOrCancel,
            90,
            5,
            12,
            4,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (CHARLIE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::InsufficientFunds.into(),
        0,
    );
    m.assert_invariants();
}

#[test]
fn self_trade_cancel_maker_on_bid_crossing_own_ask_and_fok_rollback() {
    let mut m = LiveMarket::create();
    m.open_seat(ALICE);
    m.open_seat(BOB);

    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 100_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 100_000);
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        50_000,
        50_000,
    );

    let bob_base_ata = derive_ata(&BOB, &BASE_MINT);
    let bob_quote_ata = derive_ata(&BOB, &QUOTE_MINT);
    let mut bob_base = spl_token_account(&BASE_MINT, &BOB, 100_000);
    let mut bob_quote = spl_token_account(&QUOTE_MINT, &BOB, 100_000);
    m.deposit(
        BOB,
        bob_base_ata,
        &mut bob_base,
        bob_quote_ata,
        &mut bob_quote,
        50_000,
        0,
    );

    // Alice rests Ask 5 lots @ 105; Bob rests Ask 3 lots @ 106.
    m.place_order(
        ALICE,
        Side::Ask,
        OrderType::PostOnly,
        105,
        5,
        1,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    m.place_order(
        BOB,
        Side::Ask,
        OrderType::PostOnly,
        106,
        3,
        2,
        1,
        SelfTradeBehavior::CancelMaker,
    );

    // FOK Bid for 5 lots @ 106 with CancelMaker: Alice's own Ask @ 105 is cancelled without
    // filling taker qty, Bob's Ask only provides 3 lots < 5 -> FokUnfilled atomic rollback!
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            OrderType::FillOrKill,
            106,
            5,
            3,
            4,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::FokUnfilled.into(),
        0,
    );

    // Now Alice places Limit Bid for 3 lots @ 106 with CancelMaker:
    // cancels her own Ask @ 105 (unlocking 5_000 base, 0 fee) and fills Bob's 3 lots @ 106 (q=318, fee=1).
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::Limit,
        106,
        3,
        4,
        4,
        SelfTradeBehavior::CancelMaker,
    );
    let alice_s = read_seat(&m.seats_acct, &ALICE);
    assert_eq!(alice_s.base_free, 50_000 + 3_000);
    assert_eq!(alice_s.base_locked, 0);
    assert_eq!(alice_s.quote_free, 50_000 - 319);
    assert_eq!(alice_s.open_orders, 0);
    let bob_s = read_seat(&m.seats_acct, &BOB);
    assert_eq!(bob_s.quote_free, 318);
    assert_eq!(bob_s.open_orders, 0);
}

#[test]
fn validation_guards_duplicate_seat_withdraw_fees_cancel_missing_and_noop_ioc() {
    let mut m = LiveMarket::create();
    m.open_seat(ALICE);
    m.open_seat(BOB);

    // 1. Duplicate OpenSeat -> SeatAlreadyExists.
    assert_rejected_atomically(
        &m.mollusk,
        &ix_open_seat(m.market, m.seats, ALICE),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(50_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::SeatAlreadyExists.into(),
        0,
    );

    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 100_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 100_000);
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        5_000,
        5_000,
    );

    // Lock 500 quote in a resting Bid so only 4_500 quote is free.
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::PostOnly,
        100,
        5,
        1,
        1,
        SelfTradeBehavior::CancelMaker,
    );

    // 2. Withdraw (0, 0) -> ZeroAmount.
    assert_rejected_atomically(
        &m.mollusk,
        &ix_withdraw(
            m.market,
            m.seats,
            ALICE,
            alice_base_ata,
            alice_quote_ata,
            m.base_vault,
            m.quote_vault,
            0,
            0,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            (alice_base_ata, alice_base.clone()),
            (alice_quote_ata, alice_quote.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ClobError::ZeroAmount.into(),
        0,
    );

    // 3. Withdraw locked funds (trying to withdraw all 5_000 quote when 500 is locked) -> InsufficientFunds.
    assert_rejected_atomically(
        &m.mollusk,
        &ix_withdraw(
            m.market,
            m.seats,
            ALICE,
            alice_base_ata,
            alice_quote_ata,
            m.base_vault,
            m.quote_vault,
            0,
            5_000,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            (alice_base_ata, alice_base),
            (alice_quote_ata, alice_quote),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ClobError::InsufficientFunds.into(),
        0,
    );

    // 4. WithdrawFees(0) -> ZeroAmount; WithdrawFees(1) when 0 fees collected -> InsufficientFunds.
    let auth_quote_ata = derive_ata(&AUTHORITY, &QUOTE_MINT);
    let auth_quote = spl_token_account(&QUOTE_MINT, &AUTHORITY, 0);
    assert_rejected_atomically(
        &m.mollusk,
        &ix_withdraw_fees(m.market, AUTHORITY, m.quote_vault, auth_quote_ata, 0),
        &[
            (m.market, m.market_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
            (m.quote_vault, m.quote_vault_acct.clone()),
            (auth_quote_ata, auth_quote.clone()),
            mollusk_token::keyed_account(),
        ],
        ClobError::ZeroAmount.into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_withdraw_fees(m.market, AUTHORITY, m.quote_vault, auth_quote_ata, 1),
        &[
            (m.market, m.market_acct.clone()),
            (AUTHORITY, system_account(10_000_000)),
            (m.quote_vault, m.quote_vault_acct.clone()),
            (auth_quote_ata, auth_quote),
            mollusk_token::keyed_account(),
        ],
        ClobError::InsufficientFunds.into(),
        0,
    );

    // 5. CancelOrder with missing key -> OrderNotFound.
    let bogus_key = logic::encode_bid_key(999, 999);
    assert_rejected_atomically(
        &m.mollusk,
        &ix_cancel_order(m.market, m.bids, m.seats, ALICE, Side::Bid, bogus_key),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
        ],
        ClobError::OrderNotFound.into(),
        0,
    );

    // 6. Non-crossing IOC fast path: succeeds with valid seat without touching market/seats,
    // and still rejects SeatNotFound for a trader without a seat.
    let res = m.mollusk.process_and_validate_instruction(
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            BOB,
            Side::Bid,
            OrderType::ImmediateOrCancel,
            95,
            5,
            99,
            4,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (BOB, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    assert_eq!(res.get_account(&m.market).unwrap().data, m.market_acct.data);
    assert_eq!(res.get_account(&m.seats).unwrap().data, m.seats_acct.data);

    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ATTACKER,
            Side::Bid,
            OrderType::ImmediateOrCancel,
            95,
            5,
            100,
            4,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ATTACKER, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::SeatNotFound.into(),
        0,
    );
}

#[test]
fn reclaim_rent_asks_seats_and_rejects_recipient_equals_market() {
    let mut m = LiveMarket::create();

    // Inflate AsksBook (target_kind = 1) with > RECLAIM_SPARE_THRESHOLD spare bytes.
    let asks_used = 16
        + open_verified::<AsksBook>(&m.asks_acct.data)
            .unwrap()
            .as_bytes()
            .len();
    let mut inflated_asks = m.asks_acct.clone();
    inflated_asks
        .data
        .resize(asks_used + RECLAIM_SPARE_THRESHOLD + 256, 0);
    inflated_asks.lamports = m
        .mollusk
        .sysvars()
        .rent
        .minimum_balance(inflated_asks.data.len());
    let expected_asks_refund =
        inflated_asks.lamports - m.mollusk.sysvars().rent.minimum_balance(asks_used);

    // recipient == market must be rejected atomically!
    assert_rejected_atomically(
        &m.mollusk,
        &ix_reclaim_rent(m.market, m.asks, AUTHORITY, m.market, ReclaimTarget::Asks),
        &[
            (m.market, m.market_acct.clone()),
            (m.asks, inflated_asks.clone()),
            (AUTHORITY, system_account(10_000_000)),
        ],
        Error::from(ErrorKind::DuplicateAccount).into(),
        0,
    );

    // Valid ReclaimRent on AsksBook.
    let res = m.mollusk.process_and_validate_instruction(
        &ix_reclaim_rent(m.market, m.asks, AUTHORITY, RECIPIENT, ReclaimTarget::Asks),
        &[
            (m.market, m.market_acct.clone()),
            (m.asks, inflated_asks),
            (AUTHORITY, system_account(10_000_000)),
            (RECIPIENT, system_account(1_000_000)),
        ],
        &[Check::success()],
    );
    m.asks_acct = res.get_account(&m.asks).unwrap().clone();
    assert_eq!(m.asks_acct.data.len(), asks_used);
    assert_eq!(
        res.get_account(&RECIPIENT).unwrap().lamports,
        1_000_000 + expected_asks_refund
    );

    // Inflate Seats (target_kind = 2) with > RECLAIM_SPARE_THRESHOLD spare bytes.
    let seats_used = 16
        + open_verified::<Seats>(&m.seats_acct.data)
            .unwrap()
            .as_bytes()
            .len();
    let mut inflated_seats = m.seats_acct.clone();
    inflated_seats
        .data
        .resize(seats_used + RECLAIM_SPARE_THRESHOLD + 512, 0);
    inflated_seats.lamports = m
        .mollusk
        .sysvars()
        .rent
        .minimum_balance(inflated_seats.data.len());
    let expected_seats_refund =
        inflated_seats.lamports - m.mollusk.sysvars().rent.minimum_balance(seats_used);

    let res = m.mollusk.process_and_validate_instruction(
        &ix_reclaim_rent(
            m.market,
            m.seats,
            AUTHORITY,
            RECIPIENT,
            ReclaimTarget::Seats,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.seats, inflated_seats),
            (AUTHORITY, system_account(10_000_000)),
            (RECIPIENT, system_account(1_000_000)),
        ],
        &[Check::success()],
    );
    m.seats_acct = res.get_account(&m.seats).unwrap().clone();
    assert_eq!(m.seats_acct.data.len(), seats_used);
    assert_eq!(
        res.get_account(&RECIPIENT).unwrap().lamports,
        1_000_000 + expected_seats_refund
    );
    m.assert_invariants();
}

#[test]
fn cross_market_account_substitution_rejected() {
    let mut m_a = LiveMarket::create();
    let mut m_b = LiveMarket::create_with_mints(AUTHORITY, BASE_MINT, OTHER_MINT, "SOL/OTHER");
    m_a.open_seat(ALICE);
    m_b.open_seat(ALICE);

    // 1. Passing Market B's Seats to Market A's OpenSeat -> InvalidSeeds.
    assert_rejected_atomically(
        &m_a.mollusk,
        &ix_open_seat(m_a.market, m_b.seats, BOB),
        &[
            (m_a.market, m_a.market_acct.clone()),
            (m_b.seats, m_b.seats_acct.clone()),
            (BOB, system_account(50_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ProgramError::InvalidSeeds,
        0,
    );

    // 2. Passing Market B's BidsBook to Market A's PlaceOrder -> InvalidSeeds.
    assert_rejected_atomically(
        &m_a.mollusk,
        &ix_place_order(
            m_a.market,
            m_b.bids,
            m_a.asks,
            m_a.seats,
            ALICE,
            Side::Ask,
            OrderType::ImmediateOrCancel,
            100,
            1,
            1,
            1,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m_a.market, m_a.market_acct.clone()),
            (m_b.bids, m_b.bids_acct.clone()),
            (m_a.asks, m_a.asks_acct.clone()),
            (m_a.seats, m_a.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ProgramError::InvalidSeeds,
        0,
    );

    // 3. Passing Market B's AsksBook to Market A's Swap -> InvalidSeeds.
    let swapper_base_ata = derive_ata(&SWAPPER, &BASE_MINT);
    let swapper_quote_ata = derive_ata(&SWAPPER, &QUOTE_MINT);
    assert_rejected_atomically(
        &m_a.mollusk,
        &ix_swap(
            m_a.market,
            m_b.asks,
            m_a.seats,
            SWAPPER,
            swapper_base_ata,
            swapper_quote_ata,
            m_a.base_vault,
            m_a.quote_vault,
            Side::Bid,
            100,
            1,
            u64::MAX,
            1,
            1,
        ),
        &[
            (m_a.market, m_a.market_acct.clone()),
            (m_b.asks, m_b.asks_acct.clone()),
            (m_a.seats, m_a.seats_acct.clone()),
            (SWAPPER, system_account(10_000_000)),
            (swapper_base_ata, spl_token_account(&BASE_MINT, &SWAPPER, 0)),
            (
                swapper_quote_ata,
                spl_token_account(&QUOTE_MINT, &SWAPPER, 10_000),
            ),
            (m_a.base_vault, m_a.base_vault_acct.clone()),
            (m_a.quote_vault, m_a.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ProgramError::InvalidSeeds,
        0,
    );

    // 4. Passing Market B's base_vault to Market A's Deposit -> InvalidSeeds.
    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    assert_rejected_atomically(
        &m_a.mollusk,
        &ix_deposit(
            m_a.market,
            m_a.seats,
            ALICE,
            alice_base_ata,
            alice_quote_ata,
            m_b.base_vault,
            m_a.quote_vault,
            1_000,
            0,
        ),
        &[
            (m_a.market, m_a.market_acct.clone()),
            (m_a.seats, m_a.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            (
                alice_base_ata,
                spl_token_account(&BASE_MINT, &ALICE, 10_000),
            ),
            (
                alice_quote_ata,
                spl_token_account(&QUOTE_MINT, &ALICE, 10_000),
            ),
            (m_b.base_vault, m_b.base_vault_acct.clone()),
            (m_a.quote_vault, m_a.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ProgramError::InvalidSeeds,
        0,
    );
}

#[test]
fn poison_ask_overflow_dust_bid_swap_min_out_and_bricked_market_rejected() {
    // 1. CreateMarket rejects tick_size * quote_lot_size overflow.
    {
        let mollusk = setup_mollusk();
        let (mkt, _) = market_pda_with_params(
            &AUTHORITY,
            &BASE_MINT,
            &QUOTE_MINT,
            1,
            2,
            u64::MAX,
            TAKER_FEE_BPS,
        );
        let pdas = MarketPdas::for_market(mkt, &BASE_MINT, &QUOTE_MINT);
        let ix = ix_create_market(
            pdas,
            BASE_MINT,
            QUOTE_MINT,
            AUTHORITY,
            PAYER,
            1,
            2,
            u64::MAX,
            TAKER_FEE_BPS,
            "BRICKED",
        );
        let accts = create_market_accounts(pdas, BASE_MINT, QUOTE_MINT, AUTHORITY, PAYER);
        assert_rejected_atomically(
            &mollusk,
            &ix,
            &accts,
            Error::from(ErrorKind::ArithmeticOverflow).into(),
            0,
        );
    }

    // 2. Poison Ask `q + fee` overflow rejected on PlaceOrder and BatchUpdate.
    let mut m = LiveMarket::create();
    m.open_seat(ALICE);
    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 100_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 100_000);
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        50_000,
        50_000,
    );

    // Default market has tick_size = 1, quote_lot_size = 1, taker_fee_bps = 10.
    // At price_ticks = u64::MAX, base_lots = 1: q = u64::MAX (fits u64), fee > 0, q + fee overflows!
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Ask,
            OrderType::PostOnly,
            u64::MAX,
            1,
            1,
            1,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        Error::from(ErrorKind::ArithmeticOverflow).into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_batch_update(
            m.market,
            m.asks,
            m.bids,
            m.seats,
            ALICE,
            Side::Ask,
            &[],
            &[(u64::MAX, 1, 2)],
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        Error::from(ErrorKind::ArithmeticOverflow).into(),
        0,
    );

    // 3. 100% fee extraction dust Bid (q = 1, fee = 1 -> q <= fee) rejected with ZeroAmount!
    assert_rejected_atomically(
        &m.mollusk,
        &ix_place_order(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            OrderType::PostOnly,
            1,
            1,
            3,
            1,
            SelfTradeBehavior::CancelMaker,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::ZeroAmount.into(),
        0,
    );
    assert_rejected_atomically(
        &m.mollusk,
        &ix_batch_update(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            &[],
            &[(1, 1, 4)],
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::ZeroAmount.into(),
        0,
    );

    // 4. Swap with min_out_atoms == 0 rejected with ZeroAmount!
    m.place_order(
        ALICE,
        Side::Ask,
        OrderType::PostOnly,
        100,
        5,
        5,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    let swapper_base_ata = derive_ata(&SWAPPER, &BASE_MINT);
    let swapper_quote_ata = derive_ata(&SWAPPER, &QUOTE_MINT);
    assert_rejected_atomically(
        &m.mollusk,
        &ix_swap(
            m.market,
            m.asks,
            m.seats,
            SWAPPER,
            swapper_base_ata,
            swapper_quote_ata,
            m.base_vault,
            m.quote_vault,
            Side::Bid,
            100,
            1,
            u64::MAX,
            0, // min_out_atoms == 0
            1,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (SWAPPER, system_account(10_000_000)),
            (swapper_base_ata, spl_token_account(&BASE_MINT, &SWAPPER, 0)),
            (
                swapper_quote_ata,
                spl_token_account(&QUOTE_MINT, &SWAPPER, 10_000),
            ),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            mollusk_token::keyed_account(),
        ],
        ClobError::ZeroAmount.into(),
        0,
    );
}

#[test]
fn paused_cancel_only_batch_update_and_net_zero_batch_at_zero_spare() {
    let mut m = LiveMarket::create();
    m.open_seat(ALICE);

    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 100_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 100_000);
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        0,
        50_000,
    );
    m.batch_update(ALICE, Side::Bid, &[], &[(90, 2, 1), (95, 2, 2)]);

    let bid_keys: Vec<u128> = open_verified::<BidsBook>(&m.bids_acct.data)
        .unwrap()
        .orders()
        .unwrap()
        .iter()
        .unwrap()
        .map(|r| r.unwrap().0)
        .collect();
    assert_eq!(bid_keys.len(), 2);

    // Truncate BidsBook to exact used_len (0 spare bytes) and give ALICE 0 lamports.
    // Net-zero BatchUpdate (cancel 2 + post 2) MUST succeed using Grow::None with 0 CPIs!
    let used = 16
        + open_verified::<BidsBook>(&m.bids_acct.data)
            .unwrap()
            .as_bytes()
            .len();
    m.bids_acct.data.truncate(used);
    m.bids_acct.lamports = m.mollusk.sysvars().rent.minimum_balance(used);

    let res = m.mollusk.process_and_validate_instruction(
        &ix_batch_update(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            &bid_keys,
            &[(91, 2, 3), (96, 2, 4)],
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(0)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        &[Check::success(), Check::inner_instruction_count(0)],
    );
    assert_eq!(res.get_account(&ALICE).unwrap().lamports, 0);
    m.market_acct = res.get_account(&m.market).unwrap().clone();
    m.bids_acct = res.get_account(&m.bids).unwrap().clone();
    m.seats_acct = res.get_account(&m.seats).unwrap().clone();
    m.assert_invariants();

    let new_bid_keys: Vec<u128> = open_verified::<BidsBook>(&m.bids_acct.data)
        .unwrap()
        .orders()
        .unwrap()
        .iter()
        .unwrap()
        .map(|r| r.unwrap().0)
        .collect();
    assert_eq!(new_bid_keys.len(), 2);

    // Pause the market: cancel+post BatchUpdate is rejected with Paused,
    // while cancel-only BatchUpdate succeeds!
    m.set_paused(true);
    assert_rejected_atomically(
        &m.mollusk,
        &ix_batch_update(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            ALICE,
            Side::Bid,
            &new_bid_keys,
            &[(92, 1, 5)],
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (ALICE, system_account(10_000_000)),
            mollusk_svm::program::keyed_account_for_system_program(),
        ],
        ClobError::Paused.into(),
        0,
    );

    // Cancel-only BatchUpdate while paused succeeds and unlocks all quote!
    m.batch_update(ALICE, Side::Bid, &new_bid_keys, &[]);
    let alice_s = read_seat(&m.seats_acct, &ALICE);
    assert_eq!(alice_s.open_orders, 0);
    assert_eq!(alice_s.quote_locked, 0);
    assert_eq!(alice_s.quote_free, 50_000);
}

#[test]
fn create_market_clean_recreation_after_close_market() {
    let mut m = LiveMarket::create();
    m.open_seat(ALICE);
    let alice_base_ata = derive_ata(&ALICE, &BASE_MINT);
    let alice_quote_ata = derive_ata(&ALICE, &QUOTE_MINT);
    let mut alice_base = spl_token_account(&BASE_MINT, &ALICE, 100_000);
    let mut alice_quote = spl_token_account(&QUOTE_MINT, &ALICE, 100_000);
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        0,
        10_000,
    );
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::PostOnly,
        100,
        5,
        1,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    let (bid_key, _) = open_verified::<BidsBook>(&m.bids_acct.data)
        .unwrap()
        .orders()
        .unwrap()
        .last_key_value()
        .unwrap()
        .unwrap();
    m.cancel_order(ALICE, Side::Bid, bid_key);
    m.withdraw(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        0,
        10_000,
    );
    m.close_seat(ALICE);

    let auth_base_ata = derive_ata(&AUTHORITY, &BASE_MINT);
    let auth_quote_ata = derive_ata(&AUTHORITY, &QUOTE_MINT);
    let close_res = m.mollusk.process_and_validate_instruction(
        &ix_close_market(
            m.market,
            m.bids,
            m.asks,
            m.seats,
            m.base_vault,
            m.quote_vault,
            auth_base_ata,
            auth_quote_ata,
            AUTHORITY,
            RECIPIENT,
        ),
        &[
            (m.market, m.market_acct.clone()),
            (m.bids, m.bids_acct.clone()),
            (m.asks, m.asks_acct.clone()),
            (m.seats, m.seats_acct.clone()),
            (m.base_vault, m.base_vault_acct.clone()),
            (m.quote_vault, m.quote_vault_acct.clone()),
            (auth_base_ata, Account::default()),
            (auth_quote_ata, Account::default()),
            (AUTHORITY, system_account(10_000_000)),
            (RECIPIENT, system_account(1_000_000)),
            mollusk_token::keyed_account(),
        ],
        &[Check::success()],
    );

    // Recreate the exact same market using the post-close accounts!
    let pdas = MarketPdas::derive(&AUTHORITY, &BASE_MINT, &QUOTE_MINT);
    let recreate_ix =
        ix_create_market_default(pdas, BASE_MINT, QUOTE_MINT, AUTHORITY, PAYER, "SOL/USDC-v2");
    let recreate_accts = vec![
        (
            pdas.market,
            close_res.get_account(&pdas.market).unwrap().clone(),
        ),
        (
            pdas.bids,
            close_res.get_account(&pdas.bids).unwrap().clone(),
        ),
        (
            pdas.asks,
            close_res.get_account(&pdas.asks).unwrap().clone(),
        ),
        (
            pdas.seats,
            close_res.get_account(&pdas.seats).unwrap().clone(),
        ),
        (BASE_MINT, spl_mint_account(&AUTHORITY, 1_000_000_000, 6)),
        (QUOTE_MINT, spl_mint_account(&AUTHORITY, 1_000_000_000, 6)),
        (
            pdas.base_vault,
            close_res.get_account(&pdas.base_vault).unwrap().clone(),
        ),
        (
            pdas.quote_vault,
            close_res.get_account(&pdas.quote_vault).unwrap().clone(),
        ),
        (AUTHORITY, system_account(10_000_000)),
        (PAYER, system_account(500_000_000)),
        mollusk_svm::program::keyed_account_for_system_program(),
        mollusk_token::keyed_account(),
        mollusk_ata::keyed_account(),
    ];
    let res = m.mollusk.process_and_validate_instruction(
        &recreate_ix,
        &recreate_accts,
        &[Check::success()],
    );
    m.market_acct = res.get_account(&pdas.market).unwrap().clone();
    m.bids_acct = res.get_account(&pdas.bids).unwrap().clone();
    m.asks_acct = res.get_account(&pdas.asks).unwrap().clone();
    m.seats_acct = res.get_account(&pdas.seats).unwrap().clone();
    m.base_vault_acct = res.get_account(&pdas.base_vault).unwrap().clone();
    m.quote_vault_acct = res.get_account(&pdas.quote_vault).unwrap().clone();
    m.assert_invariants();

    let hdr = open_verified::<MarketHeader>(&m.market_acct.data).unwrap();
    assert_eq!(hdr.next_seq(), 1);
    assert_eq!(hdr.label().unwrap(), "SOL/USDC-v2");
    m.open_seat(ALICE);
    m.deposit(
        ALICE,
        alice_base_ata,
        &mut alice_base,
        alice_quote_ata,
        &mut alice_quote,
        0,
        5_000,
    );
    m.place_order(
        ALICE,
        Side::Bid,
        OrderType::PostOnly,
        100,
        2,
        77,
        1,
        SelfTradeBehavior::CancelMaker,
    );
    assert_eq!(
        open_verified::<MarketHeader>(&m.market_acct.data)
            .unwrap()
            .next_seq(),
        2
    );
}

// =============================================================================
// Live SBF v3 CU Benchmark Harness (N = 500, N = 2,048, N = 10,000)
// =============================================================================

struct BenchFixture {
    market: Pubkey,
    bids: Pubkey,
    asks: Pubkey,
    seats: Pubkey,
    base_vault: Pubkey,
    quote_vault: Pubkey,
    market_acct: Account,
    bids_acct: Account,
    asks_acct: Account,
    seats_acct: Account,
    base_vault_acct: Account,
    quote_vault_acct: Account,
    makers: [Pubkey; 16],
    taker: Pubkey,
    new_trader: Pubkey,
    swapper: Pubkey,
    bid_keys: Vec<u128>,
    best_bid_price: u64,
    best_ask_price: u64,
}

fn build_bench_fixture(mollusk: &Mollusk, n: usize) -> BenchFixture {
    let (market, market_bump) = market_pda(&AUTHORITY, &BASE_MINT, &QUOTE_MINT);
    let (bids, bids_bump) = bids_pda(&market);
    let (asks, asks_bump) = asks_pda(&market);
    let (seats, seats_bump) = seats_pda(&market);
    let (base_vault, base_vault_bump) = derive_ata_with_bump(&market, &BASE_MINT);
    let (quote_vault, quote_vault_bump) = derive_ata_with_bump(&market, &QUOTE_MINT);

    let makers: [Pubkey; 16] = core::array::from_fn(|i| {
        let mut bytes = [0x60u8; 32];
        bytes[0] = 0x60 + i as u8;
        Pubkey::new_from_array(bytes)
    });
    let taker = Pubkey::new_from_array([0x71; 32]);
    let new_trader = Pubkey::new_from_array([0x72; 32]);
    let swapper = Pubkey::new_from_array([0x73; 32]);

    let params = MarketParams {
        base_lot_size: BASE_LOT_SIZE,
        quote_lot_size: QUOTE_LOT_SIZE,
        tick_size: TICK_SIZE,
        taker_fee_bps: TAKER_FEE_BPS,
    };

    let order_lots: u64 = 10;
    let bid_base_price: u64 = 2_000;
    let ask_base_price: u64 = 50_000;

    // Build N strictly ascending bid entries.
    // Assign the exact keys cancelled by benchmarks 6, 7, 11, 12 to makers[0] (<= 21 orders,
    // staying strictly below MAX_OPEN_ORDERS_PER_SEAT = 128 during BatchUpdate posts) and spread
    // the remaining orders across makers[1..16].
    let step = n / 10;
    let mut bid_entries: Vec<(u128, OrderSlot)> = Vec::with_capacity(n);
    let mut bid_keys: Vec<u128> = Vec::with_capacity(n);
    let mut maker_quote_locked = [0u64; 16];
    let mut maker_bid_count = [0u64; 16];
    for i in 0..n {
        let price = bid_base_price + 2 * (i as u64);
        let seq = 1 + i as u64;
        let key = logic::encode_bid_key(price, seq);
        let is_primary_maker = i >= n - 10 || i == n / 2 || (i % step == 0 && i / step < 10);
        let maker_idx = if is_primary_maker { 0 } else { 1 + (i % 15) };
        bid_keys.push(key);
        bid_entries.push((
            key,
            OrderSlot {
                maker: to_blubber_addr(makers[maker_idx]),
                base_lots: order_lots,
                client_order_id: seq,
            },
        ));
        maker_quote_locked[maker_idx] += logic::quote_atoms(order_lots, price, params).unwrap();
        maker_bid_count[maker_idx] += 1;
    }
    let best_bid_price = bid_base_price + 2 * ((n - 1) as u64);

    // Build N strictly ascending ask entries (lowest price = ask_base_price sits at the tail!).
    // Top 10 asks belong to 10 distinct makers (makers[0..10]) so the 10-fill sweep settles 10
    // distinct seats; deeper asks go to makers[1..16] so makers[0].open_orders stays <= 22.
    let mut ask_entries: Vec<(u128, OrderSlot)> = Vec::with_capacity(n);
    let mut maker_base_locked = [0u64; 16];
    let mut maker_ask_count = [0u64; 16];
    let base_per_order = logic::base_atoms(order_lots, BASE_LOT_SIZE).unwrap();
    for i in 0..n {
        let rank_from_tail = n - 1 - i;
        let price = ask_base_price + 2 * (rank_from_tail as u64);
        let seq = (n as u64) + 1 + (i as u64);
        let maker_idx = if rank_from_tail < 10 {
            rank_from_tail
        } else {
            1 + (rank_from_tail % 15)
        };
        let key = logic::encode_ask_key(price, seq);
        ask_entries.push((
            key,
            OrderSlot {
                maker: to_blubber_addr(makers[maker_idx]),
                base_lots: order_lots,
                client_order_id: seq,
            },
        ));
        maker_base_locked[maker_idx] += base_per_order;
        maker_ask_count[maker_idx] += 1;
    }
    let best_ask_price = ask_base_price;

    // 1. Serialize BidsBook with BOOK_SPARE_BYTES headroom.
    let mut bids_buf = vec![0u8; 128 + n * 64 + BOOK_SPARE_BYTES as usize];
    let bids_used = BidsBook::init(
        &mut bids_buf,
        BidsBookInit {
            market: to_blubber_addr(market),
            bump: bids_bump,
            orders: &bid_entries,
        },
    )
    .unwrap() as usize;
    bids_buf.truncate(bids_used + BOOK_SPARE_BYTES as usize);
    let bids_lamports = mollusk.sysvars().rent.minimum_balance(bids_buf.len());
    let bids_acct = Account::new_with_data(bids_lamports, bids_buf, &PROGRAM);

    // 2. Serialize AsksBook with BOOK_SPARE_BYTES headroom.
    let mut asks_buf = vec![0u8; 128 + n * 64 + BOOK_SPARE_BYTES as usize];
    let asks_used = AsksBook::init(
        &mut asks_buf,
        AsksBookInit {
            market: to_blubber_addr(market),
            bump: asks_bump,
            orders: &ask_entries,
        },
    )
    .unwrap() as usize;
    asks_buf.truncate(asks_used + BOOK_SPARE_BYTES as usize);
    let asks_lamports = mollusk.sysvars().rent.minimum_balance(asks_buf.len());
    let asks_acct = Account::new_with_data(asks_lamports, asks_buf, &PROGRAM);

    // 3. Serialize Seats (16 makers + 1 taker = 17 seats) with SEAT_SPARE_BYTES headroom.
    let free_base: u64 = 10_000_000_000;
    let free_quote: u64 = 10_000_000_000;
    let mut seat_entries: Vec<(blubber::Address, SeatBalance)> = Vec::with_capacity(17);
    let mut total_base_locked: u64 = 0;
    let mut total_quote_locked: u64 = 0;
    for (idx, pk) in makers.iter().enumerate() {
        let open_orders = maker_ask_count[idx] + maker_bid_count[idx];
        let sb = SeatBalance {
            base_free: free_base,
            base_locked: maker_base_locked[idx],
            quote_free: free_quote,
            quote_locked: maker_quote_locked[idx],
            open_orders,
        };
        total_base_locked += sb.base_free + sb.base_locked;
        total_quote_locked += sb.quote_free + sb.quote_locked;
        seat_entries.push((to_blubber_addr(*pk), sb));
    }
    let taker_sb = SeatBalance {
        base_free: free_base,
        base_locked: 0,
        quote_free: free_quote,
        quote_locked: 0,
        open_orders: 0,
    };
    total_base_locked += taker_sb.base_free;
    total_quote_locked += taker_sb.quote_free;
    seat_entries.push((to_blubber_addr(taker), taker_sb));
    seat_entries.sort_by(|a, b| a.0.as_ref().cmp(b.0.as_ref()));

    let mut seats_buf = vec![0u8; 128 + seat_entries.len() * 80 + SEAT_SPARE_BYTES as usize];
    let seats_used = Seats::init(
        &mut seats_buf,
        SeatsInit {
            market: to_blubber_addr(market),
            bump: seats_bump,
            entries: &seat_entries,
        },
    )
    .unwrap() as usize;
    seats_buf.truncate(seats_used + SEAT_SPARE_BYTES as usize);
    let seats_lamports = mollusk.sysvars().rent.minimum_balance(seats_buf.len());
    let seats_acct = Account::new_with_data(seats_lamports, seats_buf, &PROGRAM);

    // 4. Serialize MarketHeader.
    let mut market_buf = vec![0u8; 512];
    let market_used = MarketHeader::init(
        &mut market_buf,
        MarketHeaderInit {
            authority: to_blubber_addr(AUTHORITY),
            base_mint: to_blubber_addr(BASE_MINT),
            quote_mint: to_blubber_addr(QUOTE_MINT),
            base_vault: to_blubber_addr(base_vault),
            quote_vault: to_blubber_addr(quote_vault),
            bump: market_bump,
            bids_bump,
            asks_bump,
            seats_bump,
            base_vault_bump,
            quote_vault_bump,
            paused: false,
            closing: false,
            taker_fee_bps: TAKER_FEE_BPS,
            base_lot_size: BASE_LOT_SIZE,
            quote_lot_size: QUOTE_LOT_SIZE,
            tick_size: TICK_SIZE,
            next_seq: (2 * n as u64) + 100,
            collected_quote_fees: 0,
            total_base_locked,
            total_quote_locked,
            active_bids: n as u32,
            active_asks: n as u32,
            active_seats: seat_entries.len() as u32,
            label: "SOL/USDC",
        },
    )
    .unwrap() as usize;
    market_buf.truncate(market_used);
    let market_lamports = mollusk.sysvars().rent.minimum_balance(market_buf.len());
    let market_acct = Account::new_with_data(market_lamports, market_buf, &PROGRAM);

    let base_vault_acct = spl_token_account(&BASE_MINT, &market, total_base_locked);
    let quote_vault_acct = spl_token_account(&QUOTE_MINT, &market, total_quote_locked);

    BenchFixture {
        market,
        bids,
        asks,
        seats,
        base_vault,
        quote_vault,
        market_acct,
        bids_acct,
        asks_acct,
        seats_acct,
        base_vault_acct,
        quote_vault_acct,
        makers,
        taker,
        new_trader,
        swapper,
        bid_keys,
        best_bid_price,
        best_ask_price,
    }
}

#[test]
fn sbf_v3_clob_cu_benchmarks() {
    let mollusk = setup_mollusk();

    let sizes = [500usize, 2_048, 10_000];
    let labels = [
        "OpenSeat",
        "Deposit (single-leg quote)",
        "Withdraw (single-leg quote)",
        "PlaceOrder Limit BBO (tail append)",
        "PlaceOrder Limit Mid (mid-book insert)",
        "CancelOrder BBO",
        "CancelOrder Mid",
        "PlaceOrder IOC 1-fill",
        "PlaceOrder IOC 10-fill BBO sweep (`pop_last_n(10)`)",
        "Swap wallet-to-wallet 1-fill (incl. 2 SPL Token CPIs)",
        "BatchUpdate 10-cancel + 10-post at BBO",
        "BatchUpdate 10-cancel + 10-post spread",
        "ReclaimRent (`pinocchio::trim`, 8 KiB reclaimed)",
    ];
    let mut results = [[0u64; 3]; 13];

    for (col, &n) in sizes.iter().enumerate() {
        let fx = build_bench_fixture(&mollusk, n);

        // 1. OpenSeat
        {
            let res = mollusk.process_and_validate_instruction(
                &ix_open_seat(fx.market, fx.seats, fx.new_trader),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.seats, fx.seats_acct.clone()),
                    (fx.new_trader, system_account(50_000_000)),
                    mollusk_svm::program::keyed_account_for_system_program(),
                ],
                &[Check::success()],
            );
            results[0][col] = res.compute_units_consumed;
        }

        // 2. Deposit (single-leg quote)
        {
            let taker_base_ata = derive_ata(&fx.taker, &BASE_MINT);
            let taker_quote_ata = derive_ata(&fx.taker, &QUOTE_MINT);
            let res = mollusk.process_and_validate_instruction(
                &ix_deposit(
                    fx.market,
                    fx.seats,
                    fx.taker,
                    taker_base_ata,
                    taker_quote_ata,
                    fx.base_vault,
                    fx.quote_vault,
                    0,
                    100_000,
                ),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.seats, fx.seats_acct.clone()),
                    (fx.taker, system_account(10_000_000)),
                    (taker_base_ata, spl_token_account(&BASE_MINT, &fx.taker, 0)),
                    (
                        taker_quote_ata,
                        spl_token_account(&QUOTE_MINT, &fx.taker, 1_000_000),
                    ),
                    (fx.base_vault, fx.base_vault_acct.clone()),
                    (fx.quote_vault, fx.quote_vault_acct.clone()),
                    mollusk_token::keyed_account(),
                ],
                &[Check::success()],
            );
            results[1][col] = res.compute_units_consumed;
        }

        // 3. Withdraw (single-leg quote)
        {
            let taker_base_ata = derive_ata(&fx.taker, &BASE_MINT);
            let taker_quote_ata = derive_ata(&fx.taker, &QUOTE_MINT);
            let res = mollusk.process_and_validate_instruction(
                &ix_withdraw(
                    fx.market,
                    fx.seats,
                    fx.taker,
                    taker_base_ata,
                    taker_quote_ata,
                    fx.base_vault,
                    fx.quote_vault,
                    0,
                    100_000,
                ),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.seats, fx.seats_acct.clone()),
                    (fx.taker, system_account(10_000_000)),
                    (taker_base_ata, spl_token_account(&BASE_MINT, &fx.taker, 0)),
                    (
                        taker_quote_ata,
                        spl_token_account(&QUOTE_MINT, &fx.taker, 0),
                    ),
                    (fx.base_vault, fx.base_vault_acct.clone()),
                    (fx.quote_vault, fx.quote_vault_acct.clone()),
                    mollusk_token::keyed_account(),
                ],
                &[Check::success()],
            );
            results[2][col] = res.compute_units_consumed;
        }

        // 4. PlaceOrder Limit BBO (tail append)
        {
            let res = mollusk.process_and_validate_instruction(
                &ix_place_order(
                    fx.market,
                    fx.bids,
                    fx.asks,
                    fx.seats,
                    fx.taker,
                    Side::Bid,
                    OrderType::Limit,
                    fx.best_bid_price + 2,
                    10,
                    900_001,
                    1,
                    SelfTradeBehavior::CancelMaker,
                ),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.bids, fx.bids_acct.clone()),
                    (fx.asks, fx.asks_acct.clone()),
                    (fx.seats, fx.seats_acct.clone()),
                    (fx.taker, system_account(50_000_000)),
                    mollusk_svm::program::keyed_account_for_system_program(),
                ],
                &[Check::success()],
            );
            results[3][col] = res.compute_units_consumed;
        }

        // 5. PlaceOrder Limit Mid (mid-book insert)
        {
            let mid_price = 2_000 + 2 * ((n / 2) as u64) + 1;
            let res = mollusk.process_and_validate_instruction(
                &ix_place_order(
                    fx.market,
                    fx.bids,
                    fx.asks,
                    fx.seats,
                    fx.taker,
                    Side::Bid,
                    OrderType::Limit,
                    mid_price,
                    10,
                    900_002,
                    1,
                    SelfTradeBehavior::CancelMaker,
                ),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.bids, fx.bids_acct.clone()),
                    (fx.asks, fx.asks_acct.clone()),
                    (fx.seats, fx.seats_acct.clone()),
                    (fx.taker, system_account(50_000_000)),
                    mollusk_svm::program::keyed_account_for_system_program(),
                ],
                &[Check::success()],
            );
            results[4][col] = res.compute_units_consumed;
        }

        // 6. CancelOrder BBO
        {
            let bbo_key = fx.bid_keys[n - 1];
            let res = mollusk.process_and_validate_instruction(
                &ix_cancel_order(
                    fx.market,
                    fx.bids,
                    fx.seats,
                    fx.makers[0],
                    Side::Bid,
                    bbo_key,
                ),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.bids, fx.bids_acct.clone()),
                    (fx.seats, fx.seats_acct.clone()),
                    (fx.makers[0], system_account(10_000_000)),
                ],
                &[Check::success()],
            );
            results[5][col] = res.compute_units_consumed;
        }

        // 7. CancelOrder Mid
        {
            let mid_key = fx.bid_keys[n / 2];
            let res = mollusk.process_and_validate_instruction(
                &ix_cancel_order(
                    fx.market,
                    fx.bids,
                    fx.seats,
                    fx.makers[0],
                    Side::Bid,
                    mid_key,
                ),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.bids, fx.bids_acct.clone()),
                    (fx.seats, fx.seats_acct.clone()),
                    (fx.makers[0], system_account(10_000_000)),
                ],
                &[Check::success()],
            );
            results[6][col] = res.compute_units_consumed;
        }

        // 8. PlaceOrder IOC 1-fill
        {
            let res = mollusk.process_and_validate_instruction(
                &ix_place_order(
                    fx.market,
                    fx.bids,
                    fx.asks,
                    fx.seats,
                    fx.taker,
                    Side::Bid,
                    OrderType::ImmediateOrCancel,
                    fx.best_ask_price,
                    10,
                    900_003,
                    1,
                    SelfTradeBehavior::CancelMaker,
                ),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.bids, fx.bids_acct.clone()),
                    (fx.asks, fx.asks_acct.clone()),
                    (fx.seats, fx.seats_acct.clone()),
                    (fx.taker, system_account(10_000_000)),
                    mollusk_svm::program::keyed_account_for_system_program(),
                ],
                &[Check::success()],
            );
            results[7][col] = res.compute_units_consumed;
        }

        // 9. PlaceOrder IOC 10-fill BBO sweep (`pop_last_n(10)`)
        {
            let res = mollusk.process_and_validate_instruction(
                &ix_place_order(
                    fx.market,
                    fx.bids,
                    fx.asks,
                    fx.seats,
                    fx.taker,
                    Side::Bid,
                    OrderType::ImmediateOrCancel,
                    fx.best_ask_price + 20,
                    100,
                    900_004,
                    10,
                    SelfTradeBehavior::CancelMaker,
                ),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.bids, fx.bids_acct.clone()),
                    (fx.asks, fx.asks_acct.clone()),
                    (fx.seats, fx.seats_acct.clone()),
                    (fx.taker, system_account(10_000_000)),
                    mollusk_svm::program::keyed_account_for_system_program(),
                ],
                &[Check::success()],
            );
            let after_asks =
                open_verified::<AsksBook>(&res.get_account(&fx.asks).unwrap().data).unwrap();
            assert_eq!(after_asks.orders().unwrap().len().unwrap() as usize, n - 10);
            results[8][col] = res.compute_units_consumed;
        }

        // 10. Swap wallet-to-wallet 1-fill (incl. 2 SPL Token CPIs)
        {
            let sw_base_ata = derive_ata(&fx.swapper, &BASE_MINT);
            let sw_quote_ata = derive_ata(&fx.swapper, &QUOTE_MINT);
            let res = mollusk.process_and_validate_instruction(
                &ix_swap(
                    fx.market,
                    fx.asks,
                    fx.seats,
                    fx.swapper,
                    sw_base_ata,
                    sw_quote_ata,
                    fx.base_vault,
                    fx.quote_vault,
                    Side::Bid,
                    fx.best_ask_price,
                    10,
                    u64::MAX,
                    10_000,
                    1,
                ),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.asks, fx.asks_acct.clone()),
                    (fx.seats, fx.seats_acct.clone()),
                    (fx.swapper, system_account(10_000_000)),
                    (sw_base_ata, spl_token_account(&BASE_MINT, &fx.swapper, 0)),
                    (
                        sw_quote_ata,
                        spl_token_account(&QUOTE_MINT, &fx.swapper, 10_000_000),
                    ),
                    (fx.base_vault, fx.base_vault_acct.clone()),
                    (fx.quote_vault, fx.quote_vault_acct.clone()),
                    mollusk_token::keyed_account(),
                ],
                &[Check::success()],
            );
            results[9][col] = res.compute_units_consumed;
        }

        // 11. BatchUpdate 10-cancel + 10-post at BBO
        {
            let cancel_keys = &fx.bid_keys[(n - 10)..n];
            let posts: Vec<(u64, u64, u64)> = (0..10u64)
                .map(|j| (fx.best_bid_price + 2 + 2 * j, 10, 910_000 + j))
                .collect();
            let res = mollusk.process_and_validate_instruction(
                &ix_batch_update(
                    fx.market,
                    fx.bids,
                    fx.asks,
                    fx.seats,
                    fx.makers[0],
                    Side::Bid,
                    cancel_keys,
                    &posts,
                ),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.bids, fx.bids_acct.clone()),
                    (fx.asks, fx.asks_acct.clone()),
                    (fx.seats, fx.seats_acct.clone()),
                    (fx.makers[0], system_account(50_000_000)),
                    mollusk_svm::program::keyed_account_for_system_program(),
                ],
                &[Check::success()],
            );
            results[10][col] = res.compute_units_consumed;
        }

        // 12. BatchUpdate 10-cancel + 10-post spread
        {
            let step = n / 10;
            let cancel_keys: Vec<u128> = (0..10).map(|k| fx.bid_keys[k * step]).collect();
            let posts: Vec<(u64, u64, u64)> = (0..10)
                .map(|k| {
                    let idx = k * step;
                    (2_000 + 2 * (idx as u64) + 1, 10, 920_000 + k as u64)
                })
                .collect();
            let res = mollusk.process_and_validate_instruction(
                &ix_batch_update(
                    fx.market,
                    fx.bids,
                    fx.asks,
                    fx.seats,
                    fx.makers[0],
                    Side::Bid,
                    &cancel_keys,
                    &posts,
                ),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.bids, fx.bids_acct.clone()),
                    (fx.asks, fx.asks_acct.clone()),
                    (fx.seats, fx.seats_acct.clone()),
                    (fx.makers[0], system_account(50_000_000)),
                    mollusk_svm::program::keyed_account_for_system_program(),
                ],
                &[Check::success()],
            );
            results[11][col] = res.compute_units_consumed;
        }

        // 13. ReclaimRent (`pinocchio::trim`, 8 KiB reclaimed)
        {
            let mut inflated = fx.bids_acct.clone();
            let used = 16
                + open_verified::<BidsBook>(&inflated.data)
                    .unwrap()
                    .as_bytes()
                    .len();
            inflated.data.resize(used + 8_192, 0);
            inflated.lamports = mollusk.sysvars().rent.minimum_balance(inflated.data.len());
            let expected_refund = inflated.lamports - mollusk.sysvars().rent.minimum_balance(used);

            let res = mollusk.process_and_validate_instruction(
                &ix_reclaim_rent(
                    fx.market,
                    fx.bids,
                    AUTHORITY,
                    RECIPIENT,
                    ReclaimTarget::Bids,
                ),
                &[
                    (fx.market, fx.market_acct.clone()),
                    (fx.bids, inflated),
                    (AUTHORITY, system_account(10_000_000)),
                    (RECIPIENT, system_account(1_000_000)),
                ],
                &[Check::success()],
            );
            let after_bids = res.get_account(&fx.bids).unwrap();
            let after_recip = res.get_account(&RECIPIENT).unwrap();
            assert_eq!(after_bids.data.len(), used);
            assert_eq!(after_recip.lamports, 1_000_000 + expected_refund);
            results[12][col] = res.compute_units_consumed;
        }
    }

    println!();
    println!("| # | Operation | N = 500 CU | N = 2,048 CU | N = 10,000 CU |");
    println!("|---:|---|---:|---:|---:|");
    for (i, label) in labels.iter().enumerate() {
        println!(
            "| {} | {} | {} | {} | {} |",
            i + 1,
            label,
            results[i][0],
            results[i][1],
            results[i][2],
        );
    }
    println!();
}
