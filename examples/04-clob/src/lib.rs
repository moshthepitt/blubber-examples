//! Central Limit Order Book (CLOB) built with Pinocchio and Blubber
//! that settles maker fills inline with no separate crank.
//!
//! Architecture: four static PDAs with no heap allocator and
//! `#![forbid(unsafe_code)]`:
//! - [`MarketHeader`]: config, canonical SPL Token vaults, monotonic sequence,
//!   conservation totals, and trailing market label (fixed-prefix `dataSlice` ready).
//! - [`BidsBook`]: sole-variable-field `Map<u128, OrderSlot>` with best bid at
//!   the tail (`(price << 64) | (u64::MAX - seq)`).
//! - [`AsksBook`]: sole-variable-field `Map<u128, OrderSlot>` with best ask at
//!   the tail (`((u64::MAX - price) << 64) | (u64::MAX - seq)`).
//! - [`Seats`]: sole-variable-field `Map<Address, SeatBalance>` settled in place
//!   with `at_mut` and `get_disjoint_mut`.
//!
//! Every pricing, fee, matching, and custody transition delegates to [`logic`],
//! whose exact Rust bodies are verified by Verus (`--no-cheating`).

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{
    AsksBook, AsksBookInit, AsksBookMut, AsksBookRef, BidsBook, BidsBookInit, BidsBookMut,
    BidsBookRef, MarketHeader, MarketHeaderInit, MarketHeaderMut, MarketHeaderRef, OrderSlot,
    SeatBalance, Seats, SeatsInit, SeatsMut, SeatsRef,
};

use blubber::collections::{MapMut, MapRef};
use blubber::guard::{
    require_authority, require_canonical_pda, require_distinct, require_pda, require_program,
    require_signer, require_writable, IxCursor,
};
use blubber::pinocchio::{self, Handle, Payer};
use blubber::pinocchio_sdk::{
    address::address_eq,
    cpi::{Seed, Signer},
    error::ProgramError,
    AccountView, Address, ProgramResult,
};
use blubber::ErrorKind;
use pinocchio_associated_token_account::instructions::CreateIdempotent;
use pinocchio_token::instructions::{CloseAccount as SplCloseAccount, Transfer as SplTransfer};
use pinocchio_token::state::{Account as SplTokenAccount, AccountState as SplAccountState};

use logic::{
    LogicError, MarketParams, MarketTotals, SeatState, Side, BOOK_SPARE_BYTES, MAX_BATCH_OPS,
    MAX_FILLS_PER_IX, MAX_LABEL_BYTES, MAX_TAKER_FEE_BPS, SEAT_SPARE_BYTES,
};

pub const MARKET_SEED: &[u8] = b"market";
pub const BIDS_SEED: &[u8] = b"bids";
pub const ASKS_SEED: &[u8] = b"asks";
pub const SEATS_SEED: &[u8] = b"seats";

/// Pack immutable market parameters into the 26-byte seed component bound into
/// the `MarketHeader` PDA so a closed market cannot be recreated at the same
/// address with altered lot, tick, or fee rules.
pub fn market_params_seed(
    base_lot_size: u64,
    quote_lot_size: u64,
    tick_size: u64,
    taker_fee_bps: u16,
) -> [u8; 26] {
    let mut out = [0u8; 26];
    out[0..8].copy_from_slice(&base_lot_size.to_le_bytes());
    out[8..16].copy_from_slice(&quote_lot_size.to_le_bytes());
    out[16..24].copy_from_slice(&tick_size.to_le_bytes());
    out[24..26].copy_from_slice(&taker_fee_bps.to_le_bytes());
    out
}

blubber::entrypoint!(process_instruction, 16);

/// Program custom error codes (disjoint from Blubber's `0xB101..=0xB126`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClobError {
    Paused = 0x4001,
    SameMint = 0x4002,
    InvalidFeeBps = 0x4003,
    ZeroAmount = 0x4004,
    ZeroPrice = 0x4005,
    InsufficientFunds = 0x4006,
    SeatAlreadyExists = 0x4007,
    SeatNotFound = 0x4008,
    OrderNotFound = 0x4009,
    PostOnlyWouldCross = 0x400A,
    FokUnfilled = 0x400B,
    SelfTradeAborted = 0x400C,
    SlippageExceeded = 0x400D,
    OpenOrdersRemaining = 0x400E,
    MarketNotEmpty = 0x400F,
    InvalidBatch = 0x4010,
    BelowReclaimThreshold = 0x4011,
    InvalidMint = 0x4012,
    MaxOpenOrdersExceeded = 0x4013,
}

impl From<ClobError> for ProgramError {
    fn from(err: ClobError) -> Self {
        ProgramError::Custom(err as u32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderType {
    Limit = 0,
    PostOnly = 1,
    ImmediateOrCancel = 2,
    FillOrKill = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelfTradeBehavior {
    CancelMaker = 0,
    Abort = 1,
}

#[derive(Clone, Copy)]
struct MarketSnapshot {
    authority: Address,
    base_mint: Address,
    quote_mint: Address,
    base_vault: Address,
    quote_vault: Address,
    bump: u8,
    paused: bool,
    closing: bool,
    params: MarketParams,
    next_seq: u64,
    totals: MarketTotals,
    active_bids: u32,
    active_asks: u32,
    active_seats: u32,
}

#[derive(Clone, Copy)]
struct MatchSpec<'a> {
    taker: &'a Address,
    limit_price_ticks: u64,
    base_lots: u64,
    max_fills: usize,
    order_type: OrderType,
    stp: SelfTradeBehavior,
}

#[derive(Clone, Copy)]
struct FillRecord {
    maker: Address,
    price_ticks: u64,
    fill_lots: u64,
    maker_fully_filled: bool,
    is_self_trade: bool,
}

impl FillRecord {
    const EMPTY: Self = Self {
        maker: Address::new_from_array([0; 32]),
        price_ticks: 0,
        fill_lots: 0,
        maker_fully_filled: false,
        is_self_trade: false,
    };
}

struct MatchSummary {
    fills: [FillRecord; MAX_FILLS_PER_IX],
    fill_count: usize,
    full_fills: usize,
    remaining_lots: u64,
    still_crossing: bool,
}

#[derive(Clone, Copy)]
struct CancelledOrderInfo {
    price_ticks: u64,
    base_lots: u64,
}

impl CancelledOrderInfo {
    const EMPTY: Self = Self {
        price_ticks: 0,
        base_lots: 0,
    };
}

#[inline(always)]
fn overflow_err() -> ProgramError {
    ProgramError::from(blubber::Error::from(ErrorKind::ArithmeticOverflow))
}

#[inline(always)]
fn checked_add_u32(a: u32, b: u32) -> Result<u32, ProgramError> {
    a.checked_add(b).ok_or_else(overflow_err)
}

#[inline(always)]
fn checked_sub_u32(a: u32, b: u32) -> Result<u32, ProgramError> {
    a.checked_sub(b).ok_or_else(overflow_err)
}

fn map_logic_err(err: LogicError) -> ProgramError {
    match err {
        LogicError::ZeroAmount => ClobError::ZeroAmount.into(),
        LogicError::ZeroPrice => ClobError::ZeroPrice.into(),
        LogicError::InvalidFeeBps => ClobError::InvalidFeeBps.into(),
        LogicError::InsufficientFunds => ClobError::InsufficientFunds.into(),
        LogicError::Overflow | LogicError::InvalidOrderCount => overflow_err(),
        LogicError::OpenOrdersRemaining => ClobError::OpenOrdersRemaining.into(),
        LogicError::MaxOpenOrdersExceeded => ClobError::MaxOpenOrdersExceeded.into(),
    }
}

fn map_missing_seat(err: blubber::Error) -> ProgramError {
    match err {
        blubber::Error::Fault {
            kind: ErrorKind::MissingKey,
            ..
        } => ClobError::SeatNotFound.into(),
        other => other.into(),
    }
}

fn parse_side(byte: u8) -> Result<Side, ProgramError> {
    match byte {
        0 => Ok(Side::Bid),
        1 => Ok(Side::Ask),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

fn parse_order_type(byte: u8) -> Result<OrderType, ProgramError> {
    match byte {
        0 => Ok(OrderType::Limit),
        1 => Ok(OrderType::PostOnly),
        2 => Ok(OrderType::ImmediateOrCancel),
        3 => Ok(OrderType::FillOrKill),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

fn parse_stp(byte: u8) -> Result<SelfTradeBehavior, ProgramError> {
    match byte {
        0 => Ok(SelfTradeBehavior::CancelMaker),
        1 => Ok(SelfTradeBehavior::Abort),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(always)]
fn to_seat_state(s: SeatBalance) -> SeatState {
    SeatState {
        base_free: s.base_free,
        base_locked: s.base_locked,
        quote_free: s.quote_free,
        quote_locked: s.quote_locked,
        open_orders: s.open_orders,
    }
}

#[inline(always)]
fn from_seat_state(s: SeatState) -> SeatBalance {
    SeatBalance {
        base_free: s.base_free,
        base_locked: s.base_locked,
        quote_free: s.quote_free,
        quote_locked: s.quote_locked,
        open_orders: s.open_orders,
    }
}

#[inline(always)]
fn take_str_max<'a>(cur: &mut IxCursor<'a>, max_bytes: usize) -> Result<&'a str, ProgramError> {
    let s = cur.take_str_u16()?;
    if s.len() > max_bytes {
        return Err(ProgramError::InvalidInstructionData);
    }
    Ok(s)
}

/// Validate an SPL Token account via `pinocchio-token`, rejecting non-SPL-Token
/// owners (including Token-2022 TLVs), wrong length, uninitialized/frozen states,
/// and mint/owner mismatches. When `strict_vault` is true, also rejects any
/// delegate or close authority.
#[inline(never)]
fn check_spl_token_account(
    account: &AccountView,
    expected_mint: &Address,
    expected_owner: Option<&Address>,
    strict_vault: bool,
) -> Result<u64, ProgramError> {
    let tok = SplTokenAccount::from_account_view(account)?;
    if tok.state()? != SplAccountState::Initialized {
        return Err(ProgramError::InvalidAccountData);
    }
    if !address_eq(tok.mint(), expected_mint) {
        return Err(ProgramError::InvalidAccountData);
    }
    if let Some(owner) = expected_owner {
        if !address_eq(tok.owner(), owner) {
            return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
        }
    }
    if strict_vault && (tok.has_delegate() || tok.has_close_authority()) {
        return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
    }
    Ok(tok.amount())
}

#[inline(never)]
fn require_spl_mint(account: &AccountView) -> ProgramResult {
    if !account.owned_by(&pinocchio_token::ID) {
        return Err(ProgramError::IllegalOwner);
    }
    let mint = pinocchio_token::state::Mint::from_account_view(account)?;
    if !mint.is_initialized() {
        return Err(ClobError::InvalidMint.into());
    }
    Ok(())
}

#[inline(never)]
fn require_vault_ata(
    account: &AccountView,
    expected_mint: &Address,
    expected_owner: &Address,
    ata_bump: u8,
) -> Result<u64, ProgramError> {
    require_pda(
        account.address(),
        &pinocchio_associated_token_account::ID,
        &[
            expected_owner.as_ref(),
            pinocchio_token::ID.as_ref(),
            expected_mint.as_ref(),
        ],
        ata_bump,
    )?;
    check_spl_token_account(account, expected_mint, Some(expected_owner), true)
}

#[inline(always)]
fn snapshot_market(m: &MarketHeaderRef<'_>) -> Result<MarketSnapshot, ProgramError> {
    Ok(MarketSnapshot {
        authority: m.authority(),
        base_mint: m.base_mint(),
        quote_mint: m.quote_mint(),
        base_vault: m.base_vault(),
        quote_vault: m.quote_vault(),
        bump: m.bump(),
        paused: m.paused()?,
        closing: m.closing()?,
        params: MarketParams {
            base_lot_size: m.base_lot_size(),
            quote_lot_size: m.quote_lot_size(),
            tick_size: m.tick_size(),
            taker_fee_bps: m.taker_fee_bps(),
        },
        next_seq: m.next_seq(),
        totals: MarketTotals {
            total_base_locked: m.total_base_locked(),
            total_quote_locked: m.total_quote_locked(),
            collected_quote_fees: m.collected_quote_fees(),
        },
        active_bids: m.active_bids(),
        active_asks: m.active_asks(),
        active_seats: m.active_seats(),
    })
}

#[inline(never)]
fn load_market_snapshot(
    market: &AccountView,
    program_id: &Address,
) -> Result<MarketSnapshot, ProgramError> {
    // MarketHeader accounts are only created by `ix_create_market` after
    // `require_canonical_pda`, and Blubber authenticates program ownership,
    // discriminator, and non-closed state on every open.
    pinocchio::read::<MarketHeader, _>(market, program_id, |m| snapshot_market(&m))
}

#[inline(always)]
fn require_belongs_to_market(stored_market: Address, market_addr: &Address) -> ProgramResult {
    if !address_eq(&stored_market, market_addr) {
        return Err(ProgramError::InvalidSeeds);
    }
    Ok(())
}

#[inline(always)]
fn require_stored_vault(
    vault: &AccountView,
    expected_vault: &Address,
    expected_mint: &Address,
    market_addr: &Address,
) -> Result<u64, ProgramError> {
    if !address_eq(vault.address(), expected_vault) {
        return Err(ProgramError::InvalidSeeds);
    }
    check_spl_token_account(vault, expected_mint, Some(market_addr), true)
}

#[inline(always)]
fn with_market_signer<R>(snap: &MarketSnapshot, f: impl FnOnce(&[Signer<'_, '_>]) -> R) -> R {
    let params_seed = market_params_seed(
        snap.params.base_lot_size,
        snap.params.quote_lot_size,
        snap.params.tick_size,
        snap.params.taker_fee_bps,
    );
    let bump_slice = [snap.bump];
    let seeds = [
        Seed::from(MARKET_SEED),
        Seed::from(snap.authority.as_ref()),
        Seed::from(snap.base_mint.as_ref()),
        Seed::from(snap.quote_mint.as_ref()),
        Seed::from(&params_seed),
        Seed::from(&bump_slice),
    ];
    let signer = Signer::from(&seeds);
    f(core::slice::from_ref(&signer))
}

#[inline(never)]
fn transfer_from_vault(
    vault: &AccountView,
    destination: &AccountView,
    market: &AccountView,
    snap: &MarketSnapshot,
    amount: u64,
) -> ProgramResult {
    with_market_signer(snap, |signers| {
        SplTransfer::new(vault, destination, market, amount).invoke_signed(signers)
    })
}

#[inline(never)]
fn close_vault_account(
    vault: &AccountView,
    recipient: &AccountView,
    market: &AccountView,
    snap: &MarketSnapshot,
) -> ProgramResult {
    with_market_signer(snap, |signers| {
        SplCloseAccount::new(vault, recipient, market).invoke_signed(signers)
    })
}

#[inline(always)]
fn read_book<R>(
    book: &AccountView,
    market_addr: &Address,
    program_id: &Address,
    side: Side,
    f: impl FnOnce(MapRef<'_, u128, OrderSlot>) -> Result<R, ProgramError>,
) -> Result<R, ProgramError> {
    match side {
        Side::Bid => pinocchio::read::<BidsBook, _>(book, program_id, |b| {
            require_belongs_to_market(b.market(), market_addr)?;
            f(b.orders()?)
        }),
        Side::Ask => pinocchio::read::<AsksBook, _>(book, program_id, |a| {
            require_belongs_to_market(a.market(), market_addr)?;
            f(a.orders()?)
        }),
    }
}

#[inline(always)]
fn edit_book<R>(
    book: &mut AccountView,
    market_addr: &Address,
    program_id: &Address,
    side: Side,
    f: impl FnOnce(MapMut<'_, u128, OrderSlot>) -> Result<R, ProgramError>,
) -> Result<R, ProgramError> {
    match side {
        Side::Bid => {
            let mut h = pinocchio::open::<BidsBook>(book, program_id, |b| {
                require_belongs_to_market(b.market(), market_addr)
            })?;
            h.edit(|mut b| f(b.orders()))
        }
        Side::Ask => {
            let mut h = pinocchio::open::<AsksBook>(book, program_id, |a| {
                require_belongs_to_market(a.market(), market_addr)
            })?;
            h.edit(|mut a| f(a.orders()))
        }
    }
}

#[inline(always)]
fn edit_book_grow<R>(
    book: &mut AccountView,
    market_addr: &Address,
    program_id: &Address,
    side: Side,
    payer: Payer<'_>,
    f: impl FnOnce(MapMut<'_, u128, OrderSlot>) -> Result<R, ProgramError>,
) -> Result<R, ProgramError> {
    match side {
        Side::Bid => {
            let mut h = pinocchio::open::<BidsBook>(book, program_id, |b| {
                require_belongs_to_market(b.market(), market_addr)
            })?;
            h.edit_grow(payer, |mut b| f(b.orders()))
        }
        Side::Ask => {
            let mut h = pinocchio::open::<AsksBook>(book, program_id, |a| {
                require_belongs_to_market(a.market(), market_addr)
            })?;
            h.edit_grow(payer, |mut a| f(a.orders()))
        }
    }
}

#[inline(never)]
fn edit_single_seat_handle<R>(
    seats_h: &mut Handle<'_, Seats>,
    trader: &Address,
    f: impl FnOnce(SeatState) -> Result<(SeatState, R), ProgramError>,
) -> Result<R, ProgramError> {
    seats_h.edit(|mut s| {
        let mut seat_mut = s.entries().at_mut(trader).map_err(map_missing_seat)?;
        let cur = to_seat_state(seat_mut.get());
        let (next_seat, out) = f(cur)?;
        seat_mut.set(from_seat_state(next_seat));
        Ok(out)
    })
}

#[inline(never)]
fn edit_single_seat<R>(
    seats: &mut AccountView,
    market_addr: &Address,
    program_id: &Address,
    trader: &Address,
    f: impl FnOnce(SeatState) -> Result<(SeatState, R), ProgramError>,
) -> Result<R, ProgramError> {
    let mut seats_h = pinocchio::open::<Seats>(seats, program_id, |s| {
        require_belongs_to_market(s.market(), market_addr)
    })?;
    edit_single_seat_handle(&mut seats_h, trader, f)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn validate_deposit_or_withdraw_legs(
    snap: &MarketSnapshot,
    market_addr: &Address,
    trader_addr: &Address,
    trader_base_ata: &AccountView,
    trader_quote_ata: &AccountView,
    base_vault: &AccountView,
    quote_vault: &AccountView,
    base_amount: u64,
    quote_amount: u64,
    require_vault_liquidity: bool,
) -> ProgramResult {
    if base_amount > 0 {
        require_distinct(&[trader_base_ata.address(), base_vault.address()])?;
        let bal = require_stored_vault(base_vault, &snap.base_vault, &snap.base_mint, market_addr)?;
        let _ =
            check_spl_token_account(trader_base_ata, &snap.base_mint, Some(trader_addr), false)?;
        if require_vault_liquidity && bal < base_amount {
            return Err(ProgramError::InsufficientFunds);
        }
    }
    if quote_amount > 0 {
        require_distinct(&[trader_quote_ata.address(), quote_vault.address()])?;
        let bal = require_stored_vault(
            quote_vault,
            &snap.quote_vault,
            &snap.quote_mint,
            market_addr,
        )?;
        let _ =
            check_spl_token_account(trader_quote_ata, &snap.quote_mint, Some(trader_addr), false)?;
        if require_vault_liquidity && bal < quote_amount {
            return Err(ProgramError::InsufficientFunds);
        }
    }
    Ok(())
}

/// Entrypoint handling thirteen CLOB instructions:
/// - `0`: `CreateMarket`
/// - `1`: `OpenSeat`
/// - `2`: `Deposit`
/// - `3`: `Withdraw`
/// - `4`: `PlaceOrder` (Limit / PostOnly / IOC / FOK)
/// - `5`: `CancelOrder`
/// - `6`: `BatchUpdate` (atomic PostOnly market-maker requote)
/// - `7`: `Swap` (crankless wallet-to-wallet IOC swap)
/// - `8`: `ReclaimRent` (trim once spare reaches 4 KiB minimum spare threshold)
/// - `9`: `CloseSeat`
/// - `10`: `WithdrawFees`
/// - `11`: `SetPaused`
/// - `12`: `CloseMarket`
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let mut cur = IxCursor::new(data);
    match cur.take::<u8>()? {
        0 => ix_create_market(program_id, accounts, cur),
        1 => ix_open_seat(program_id, accounts, cur),
        2 => ix_deposit_or_withdraw(program_id, accounts, cur, false),
        3 => ix_deposit_or_withdraw(program_id, accounts, cur, true),
        4 => ix_place_order(program_id, accounts, cur),
        5 => ix_cancel_order(program_id, accounts, cur),
        6 => ix_batch_update(program_id, accounts, cur),
        7 => ix_swap(program_id, accounts, cur),
        8 => ix_reclaim_rent(program_id, accounts, cur),
        9 => ix_close_seat(program_id, accounts, cur),
        10 => ix_withdraw_fees(program_id, accounts, cur),
        11 => ix_set_paused(program_id, accounts, cur),
        12 => ix_close_market(program_id, accounts, cur),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn ix_create_market(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, bids, asks, seats, base_mint, quote_mint, base_vault, quote_vault, authority, payer, system_program, token_program, ata_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let base_lot_size = cur.take::<u64>()?;
    let quote_lot_size = cur.take::<u64>()?;
    let tick_size = cur.take::<u64>()?;
    let taker_fee_bps = cur.take::<u16>()?;
    let label = take_str_max(&mut cur, MAX_LABEL_BYTES)?;
    cur.finish()?;

    if base_lot_size == 0 || quote_lot_size == 0 || tick_size == 0 {
        return Err(ClobError::ZeroAmount.into());
    }
    if tick_size.checked_mul(quote_lot_size).is_none() {
        return Err(overflow_err());
    }
    if taker_fee_bps > MAX_TAKER_FEE_BPS {
        return Err(ClobError::InvalidFeeBps.into());
    }

    let authority_addr = *require_signer(authority)?;
    let _ = require_signer(payer)?;
    let base_mint_addr = *base_mint.address();
    let quote_mint_addr = *quote_mint.address();
    if address_eq(&base_mint_addr, &quote_mint_addr) {
        return Err(ClobError::SameMint.into());
    }
    require_program(system_program, &pinocchio_system::ID)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_program(ata_program, &pinocchio_associated_token_account::ID)?;
    require_spl_mint(base_mint)?;
    require_spl_mint(quote_mint)?;

    require_distinct(&[
        market.address(),
        bids.address(),
        asks.address(),
        seats.address(),
    ])?;
    require_distinct(&[base_vault.address(), quote_vault.address()])?;

    // Scope market PDA by authority and immutable market params so nobody can
    // front-run a token pair or close-and-recreate at the same address with altered rules.
    let params_seed = market_params_seed(base_lot_size, quote_lot_size, tick_size, taker_fee_bps);
    let market_addr = *market.address();
    let bump = require_canonical_pda(
        market.address(),
        program_id,
        &[
            MARKET_SEED,
            authority_addr.as_ref(),
            base_mint_addr.as_ref(),
            quote_mint_addr.as_ref(),
            &params_seed,
        ],
    )?;
    let bids_bump = require_canonical_pda(
        bids.address(),
        program_id,
        &[BIDS_SEED, market_addr.as_ref()],
    )?;
    let asks_bump = require_canonical_pda(
        asks.address(),
        program_id,
        &[ASKS_SEED, market_addr.as_ref()],
    )?;
    let seats_bump = require_canonical_pda(
        seats.address(),
        program_id,
        &[SEATS_SEED, market_addr.as_ref()],
    )?;
    let base_vault_bump = require_canonical_pda(
        base_vault.address(),
        &pinocchio_associated_token_account::ID,
        &[
            market_addr.as_ref(),
            pinocchio_token::ID.as_ref(),
            base_mint_addr.as_ref(),
        ],
    )?;
    let quote_vault_bump = require_canonical_pda(
        quote_vault.address(),
        &pinocchio_associated_token_account::ID,
        &[
            market_addr.as_ref(),
            pinocchio_token::ID.as_ref(),
            quote_mint_addr.as_ref(),
        ],
    )?;

    let (mut market_h, mut bids_h, mut asks_h, mut seats_h) = create_market_pdas(
        program_id,
        market,
        bids,
        asks,
        seats,
        payer,
        system_program,
        authority_addr,
        base_mint_addr,
        quote_mint_addr,
        *base_vault.address(),
        *quote_vault.address(),
        bump,
        bids_bump,
        asks_bump,
        seats_bump,
        base_vault_bump,
        quote_vault_bump,
        taker_fee_bps,
        base_lot_size,
        quote_lot_size,
        tick_size,
        label,
    )?;

    // Idempotent canonical SPL Token vault creation locked across all four created PDAs.
    create_vault_atas_locked(
        &mut market_h,
        &mut bids_h,
        &mut asks_h,
        &mut seats_h,
        payer,
        base_vault,
        quote_vault,
        base_mint,
        quote_mint,
        system_program,
        token_program,
    )?;

    let _ = require_vault_ata(base_vault, &base_mint_addr, &market_addr, base_vault_bump)?;
    let _ = require_vault_ata(
        quote_vault,
        &quote_mint_addr,
        &market_addr,
        quote_vault_bump,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn create_vault_atas_locked(
    market_h: &mut Handle<'_, MarketHeader>,
    bids_h: &mut Handle<'_, BidsBook>,
    asks_h: &mut Handle<'_, AsksBook>,
    seats_h: &mut Handle<'_, Seats>,
    payer: &AccountView,
    base_vault: &AccountView,
    quote_vault: &AccountView,
    base_mint: &AccountView,
    quote_mint: &AccountView,
    system_program: &AccountView,
    token_program: &AccountView,
) -> ProgramResult {
    pinocchio::cpi_locked(
        (market_h, bids_h, asks_h, seats_h),
        |[market_view, _, _, _]| {
            CreateIdempotent {
                funding_account: payer,
                account: base_vault,
                wallet: market_view,
                mint: base_mint,
                system_program,
                token_program,
            }
            .invoke()?;
            CreateIdempotent {
                funding_account: payer,
                account: quote_vault,
                wallet: market_view,
                mint: quote_mint,
                system_program,
                token_program,
            }
            .invoke()
        },
    )
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
#[inline(never)]
fn create_market_pdas<'a>(
    program_id: &'a Address,
    market: &'a mut AccountView,
    bids: &'a mut AccountView,
    asks: &'a mut AccountView,
    seats: &'a mut AccountView,
    payer: &AccountView,
    system_program: &AccountView,
    authority: Address,
    base_mint: Address,
    quote_mint: Address,
    base_vault: Address,
    quote_vault: Address,
    bump: u8,
    bids_bump: u8,
    asks_bump: u8,
    seats_bump: u8,
    base_vault_bump: u8,
    quote_vault_bump: u8,
    taker_fee_bps: u16,
    base_lot_size: u64,
    quote_lot_size: u64,
    tick_size: u64,
    label: &str,
) -> Result<
    (
        Handle<'a, MarketHeader>,
        Handle<'a, BidsBook>,
        Handle<'a, AsksBook>,
        Handle<'a, Seats>,
    ),
    ProgramError,
> {
    let market_addr = *market.address();
    let params_seed = market_params_seed(base_lot_size, quote_lot_size, tick_size, taker_fee_bps);
    let market_seeds: [&[u8]; 5] = [
        MARKET_SEED,
        authority.as_ref(),
        base_mint.as_ref(),
        quote_mint.as_ref(),
        &params_seed,
    ];
    let mut market_h = pinocchio::create::<MarketHeader>(
        market,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        0,
        Some(&market_seeds),
        MarketHeaderInit {
            authority,
            base_mint,
            quote_mint,
            base_vault,
            quote_vault,
            bump,
            bids_bump,
            asks_bump,
            seats_bump,
            base_vault_bump,
            quote_vault_bump,
            paused: false,
            closing: false,
            taker_fee_bps,
            base_lot_size,
            quote_lot_size,
            tick_size,
            next_seq: 1,
            collected_quote_fees: 0,
            total_base_locked: 0,
            total_quote_locked: 0,
            active_bids: 0,
            active_asks: 0,
            active_seats: 0,
            label,
        },
    )?;

    let bids_seeds: [&[u8]; 2] = [BIDS_SEED, market_addr.as_ref()];
    let mut bids_h = pinocchio::cpi_locked(&mut market_h, |_| {
        pinocchio::create::<BidsBook>(
            bids,
            program_id,
            Payer::Signer {
                payer,
                system_program,
            },
            BOOK_SPARE_BYTES,
            Some(&bids_seeds),
            BidsBookInit {
                market: market_addr,
                bump: bids_bump,
                orders: &[],
            },
        )
    })?;

    let asks_seeds: [&[u8]; 2] = [ASKS_SEED, market_addr.as_ref()];
    let mut asks_h = pinocchio::cpi_locked((&mut market_h, &mut bids_h), |_| {
        pinocchio::create::<AsksBook>(
            asks,
            program_id,
            Payer::Signer {
                payer,
                system_program,
            },
            BOOK_SPARE_BYTES,
            Some(&asks_seeds),
            AsksBookInit {
                market: market_addr,
                bump: asks_bump,
                orders: &[],
            },
        )
    })?;

    let seats_seeds: [&[u8]; 2] = [SEATS_SEED, market_addr.as_ref()];
    let seats_h = pinocchio::cpi_locked((&mut market_h, &mut bids_h, &mut asks_h), |_| {
        pinocchio::create::<Seats>(
            seats,
            program_id,
            Payer::Signer {
                payer,
                system_program,
            },
            SEAT_SPARE_BYTES,
            Some(&seats_seeds),
            SeatsInit {
                market: market_addr,
                bump: seats_bump,
                entries: &[],
            },
        )
    })?;

    Ok((market_h, bids_h, asks_h, seats_h))
}

#[inline(never)]
fn ix_open_seat(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, seats, trader, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;
    let trader_addr = *require_signer(trader)?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_distinct(&[market.address(), seats.address()])?;
    require_writable(market)?;

    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;
    if snap.paused {
        return Err(ClobError::Paused.into());
    }

    // Authorise market binding and reject duplicate seat before any resize or rent CPI.
    {
        let mut seats_h = pinocchio::open::<Seats>(seats, program_id, |s| {
            require_belongs_to_market(s.market(), &market_addr)?;
            if s.entries()?.contains_key(&trader_addr)? {
                return Err(ClobError::SeatAlreadyExists.into());
            }
            Ok(())
        })?;
        seats_h.edit_grow(
            Payer::Signer {
                payer: trader,
                system_program,
            },
            |mut s| {
                s.entries()
                    .insert(
                        &trader_addr,
                        SeatBalance {
                            base_free: 0,
                            base_locked: 0,
                            quote_free: 0,
                            quote_locked: 0,
                            open_orders: 0,
                        },
                    )
                    .map_err(|e| match e {
                        blubber::Error::Fault {
                            kind: ErrorKind::DuplicateKey,
                            ..
                        } => ProgramError::from(ClobError::SeatAlreadyExists),
                        other => other.into(),
                    })
            },
        )?;
    }

    let next_seats = checked_add_u32(snap.active_seats, 1)?;
    let mut market_h = pinocchio::open::<MarketHeader>(market, program_id, |m| {
        if m.paused()? {
            return Err(ClobError::Paused.into());
        }
        Ok(())
    })?;
    market_h.edit(|mut m| {
        m.set_active_seats(next_seats);
        Ok(())
    })
}

#[inline(never)]
fn ix_deposit_or_withdraw(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
    is_withdraw: bool,
) -> ProgramResult {
    let [market, seats, trader, trader_base_ata, trader_quote_ata, base_vault, quote_vault, token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let base_amount = cur.take::<u64>()?;
    let quote_amount = cur.take::<u64>()?;
    cur.finish()?;
    if base_amount == 0 && quote_amount == 0 {
        return Err(ClobError::ZeroAmount.into());
    }

    let trader_addr = *require_signer(trader)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_distinct(&[market.address(), seats.address()])?;
    require_distinct(&[base_vault.address(), quote_vault.address()])?;

    let market_addr = *market.address();
    let mut market_h = pinocchio::open::<MarketHeader>(market, program_id, |m| {
        // Withdrawals stay allowed even while paused so trader funds can never be trapped.
        if !is_withdraw && m.paused()? {
            return Err(ClobError::Paused.into());
        }
        Ok(())
    })?;
    let snap = market_h.read(|m| snapshot_market(&m))?;

    validate_deposit_or_withdraw_legs(
        &snap,
        &market_addr,
        &trader_addr,
        trader_base_ata,
        trader_quote_ata,
        base_vault,
        quote_vault,
        base_amount,
        quote_amount,
        is_withdraw,
    )?;

    let mut seats_h = pinocchio::open::<Seats>(seats, program_id, |s| {
        require_belongs_to_market(s.market(), &market_addr)
    })?;
    let next_totals = edit_single_seat_handle(&mut seats_h, &trader_addr, |cur| {
        if is_withdraw {
            logic::plan_withdraw(cur, snap.totals, base_amount, quote_amount)
        } else {
            logic::plan_deposit(cur, snap.totals, base_amount, quote_amount)
        }
        .map_err(map_logic_err)
    })?;

    market_h.edit(|mut m| {
        m.set_total_base_locked(next_totals.total_base_locked);
        m.set_total_quote_locked(next_totals.total_quote_locked);
        Ok(())
    })?;

    pinocchio::cpi_locked((&mut market_h, &mut seats_h), |[market_view, _]| {
        if is_withdraw {
            if base_amount > 0 {
                transfer_from_vault(base_vault, trader_base_ata, market_view, &snap, base_amount)?;
            }
            if quote_amount > 0 {
                transfer_from_vault(
                    quote_vault,
                    trader_quote_ata,
                    market_view,
                    &snap,
                    quote_amount,
                )?;
            }
        } else {
            if base_amount > 0 {
                SplTransfer::new(trader_base_ata, base_vault, trader, base_amount).invoke()?;
            }
            if quote_amount > 0 {
                SplTransfer::new(trader_quote_ata, quote_vault, trader, quote_amount).invoke()?;
            }
        }
        Ok(())
    })
}

#[inline(never)]
fn read_opposite_best_price(
    opposite_book: &AccountView,
    market_addr: &Address,
    program_id: &Address,
    opposite_side: Side,
) -> Result<Option<u64>, ProgramError> {
    read_book(
        opposite_book,
        market_addr,
        program_id,
        opposite_side,
        |orders| {
            Ok(orders
                .last_key_value()?
                .map(|(k, _)| logic::decode_order_key(opposite_side, k).0))
        },
    )
}

#[inline(never)]
fn match_orders_in_map(
    mut orders: MapMut<'_, u128, OrderSlot>,
    taker_side: Side,
    spec: MatchSpec<'_>,
    summary: &mut MatchSummary,
) -> ProgramResult {
    let opposite_side = taker_side.opposite();
    let mut partial_update: Option<(u128, u64)> = None;
    {
        let orders_ref = orders.as_ref()?;
        let mut rem = spec.base_lots;
        let mut count = 0usize;
        let mut full = 0usize;
        for item in orders_ref.iter()?.rev() {
            if rem == 0 {
                break;
            }
            let (key, slot) = item?;
            let (maker_price, _) = logic::decode_order_key(opposite_side, key);
            if !logic::prices_cross(taker_side, spec.limit_price_ticks, maker_price) {
                break;
            }
            // Check crossing before the fill cap so a cut-off Limit order never
            // posts a remainder across an unconsumed resting opposite order.
            if count >= spec.max_fills {
                summary.still_crossing = true;
                break;
            }
            let is_self = address_eq(&slot.maker, spec.taker);
            if is_self {
                if spec.stp == SelfTradeBehavior::Abort {
                    return Err(ClobError::SelfTradeAborted.into());
                }
                summary.fills[count] = FillRecord {
                    maker: slot.maker,
                    price_ticks: maker_price,
                    fill_lots: slot.base_lots,
                    maker_fully_filled: true,
                    is_self_trade: true,
                };
                count += 1;
                full += 1;
                continue;
            }
            if rem >= slot.base_lots {
                summary.fills[count] = FillRecord {
                    maker: slot.maker,
                    price_ticks: maker_price,
                    fill_lots: slot.base_lots,
                    maker_fully_filled: true,
                    is_self_trade: false,
                };
                rem -= slot.base_lots;
                count += 1;
                full += 1;
            } else {
                summary.fills[count] = FillRecord {
                    maker: slot.maker,
                    price_ticks: maker_price,
                    fill_lots: rem,
                    maker_fully_filled: false,
                    is_self_trade: false,
                };
                partial_update = Some((key, slot.base_lots - rem));
                rem = 0;
                count += 1;
                break;
            }
        }
        if spec.order_type == OrderType::FillOrKill && rem > 0 {
            return Err(ClobError::FokUnfilled.into());
        }
        summary.fill_count = count;
        summary.full_fills = full;
        summary.remaining_lots = rem;
    }
    if summary.full_fills > 0 {
        let removed = orders.pop_last_n(summary.full_fills as u32)? as usize;
        if removed != summary.full_fills {
            return Err(ClobError::OrderNotFound.into());
        }
    }
    if let Some((pkey, new_lots)) = partial_update {
        let mut slot_mut = orders.at_mut(&pkey)?;
        let mut slot = slot_mut.get();
        slot.base_lots = new_lots;
        slot_mut.set(slot);
    }
    Ok(())
}

#[inline(never)]
fn match_opposite_book(
    opposite_book: &mut AccountView,
    market_addr: &Address,
    program_id: &Address,
    taker_side: Side,
    spec: MatchSpec<'_>,
) -> Result<MatchSummary, ProgramError> {
    let opposite_side = taker_side.opposite();
    let mut summary = MatchSummary {
        fills: [FillRecord::EMPTY; MAX_FILLS_PER_IX],
        fill_count: 0,
        full_fills: 0,
        remaining_lots: spec.base_lots,
        still_crossing: false,
    };

    // Read-only BBO peek avoids opening a mutable edit on non-crossing orders.
    let crosses =
        match read_opposite_best_price(opposite_book, market_addr, program_id, opposite_side)? {
            Some(best_opp) => logic::prices_cross(taker_side, spec.limit_price_ticks, best_opp),
            None => false,
        };
    if !crosses {
        if spec.order_type == OrderType::FillOrKill {
            return Err(ClobError::FokUnfilled.into());
        }
        return Ok(summary);
    }
    if spec.order_type == OrderType::PostOnly {
        return Err(ClobError::PostOnlyWouldCross.into());
    }

    edit_book(
        opposite_book,
        market_addr,
        program_id,
        opposite_side,
        |orders| match_orders_in_map(orders, taker_side, spec, &mut summary),
    )?;
    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn settle_place_order_seats(
    seats: &mut AccountView,
    market_addr: &Address,
    program_id: &Address,
    taker: &Address,
    taker_side: Side,
    summary: &MatchSummary,
    post_lots: u64,
    price_ticks: u64,
    params: MarketParams,
    mut totals: MarketTotals,
) -> Result<MarketTotals, ProgramError> {
    let resting_side = taker_side.opposite();
    let mut seats_h = pinocchio::open::<Seats>(seats, program_id, |s| {
        require_belongs_to_market(s.market(), market_addr)
    })?;
    seats_h.edit(|mut s| {
        if !s.entries().contains_key(taker)? {
            return Err(ClobError::SeatNotFound.into());
        }

        for fill in &summary.fills[..summary.fill_count] {
            if fill.is_self_trade {
                let mut t_mut = s.entries().at_mut(taker).map_err(map_missing_seat)?;
                let next_taker = logic::plan_fill_self_trade(
                    to_seat_state(t_mut.get()),
                    resting_side,
                    fill.fill_lots,
                    fill.price_ticks,
                    fill.maker_fully_filled,
                    params,
                )
                .map_err(map_logic_err)?;
                t_mut.set(from_seat_state(next_taker));
            } else {
                let mut map = s.entries();
                let [mut m_mut, mut t_mut] = map
                    .get_disjoint_mut([&fill.maker, taker])
                    .map_err(map_missing_seat)?;
                let (next_maker, next_taker, next_totals) = logic::plan_fill_distinct(
                    to_seat_state(m_mut.get()),
                    to_seat_state(t_mut.get()),
                    totals,
                    taker_side,
                    fill.fill_lots,
                    fill.price_ticks,
                    fill.maker_fully_filled,
                    params,
                )
                .map_err(map_logic_err)?;
                m_mut.set(from_seat_state(next_maker));
                t_mut.set(from_seat_state(next_taker));
                totals = next_totals;
            }
        }

        if post_lots > 0 {
            let mut t_mut = s.entries().at_mut(taker).map_err(map_missing_seat)?;
            let next_taker = logic::plan_lock_order(
                to_seat_state(t_mut.get()),
                taker_side,
                post_lots,
                price_ticks,
                params,
            )
            .map_err(map_logic_err)?;
            t_mut.set(from_seat_state(next_taker));
        }
        Ok(())
    })?;
    Ok(totals)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn post_resting_order(
    book: &mut AccountView,
    market_addr: &Address,
    program_id: &Address,
    payer: &AccountView,
    system_program: &AccountView,
    side: Side,
    key: u128,
    slot: OrderSlot,
) -> ProgramResult {
    edit_book_grow(
        book,
        market_addr,
        program_id,
        side,
        Payer::Signer {
            payer,
            system_program,
        },
        |mut orders| orders.insert(&key, slot).map_err(ProgramError::from),
    )
}

#[inline(never)]
fn ix_place_order(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, bids, asks, seats, trader, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let side = parse_side(cur.take::<u8>()?)?;
    let order_type = parse_order_type(cur.take::<u8>()?)?;
    let price_ticks = cur.take::<u64>()?;
    let base_lots = cur.take::<u64>()?;
    let client_order_id = cur.take::<u64>()?;
    let max_fills_u8 = cur.take::<u8>()?;
    let stp = parse_stp(cur.take::<u8>()?)?;
    cur.finish()?;

    if base_lots == 0 {
        return Err(ClobError::ZeroAmount.into());
    }
    if price_ticks == 0 {
        return Err(ClobError::ZeroPrice.into());
    }
    let max_fills = usize::from(max_fills_u8).min(MAX_FILLS_PER_IX);
    if order_type != OrderType::PostOnly && max_fills == 0 {
        return Err(ClobError::ZeroAmount.into());
    }

    let trader_addr = *require_signer(trader)?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_distinct(&[
        market.address(),
        bids.address(),
        asks.address(),
        seats.address(),
    ])?;
    require_writable(market)?;

    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;
    if snap.paused {
        return Err(ClobError::Paused.into());
    }

    // Phase 1: Match against opposite book tail (pop_last_n + partial tail update).
    let match_spec = MatchSpec {
        taker: &trader_addr,
        limit_price_ticks: price_ticks,
        base_lots,
        max_fills,
        order_type,
        stp,
    };
    let summary = match side {
        Side::Bid => match_opposite_book(asks, &market_addr, program_id, side, match_spec)?,
        Side::Ask => match_opposite_book(bids, &market_addr, program_id, side, match_spec)?,
    };

    // Never rest a cut-off Limit order across unconsumed crossing liquidity.
    let should_post = matches!(order_type, OrderType::Limit | OrderType::PostOnly)
        && summary.remaining_lots > 0
        && !summary.still_crossing;
    let post_lots = if should_post {
        summary.remaining_lots
    } else {
        0
    };

    // Fast path for no-op IOC orders: verify seat existence read-only without
    // opening writable `Seats` or `MarketHeader` edit handles.
    if summary.fill_count == 0 && post_lots == 0 {
        pinocchio::read::<Seats, _>(seats, program_id, |s| {
            require_belongs_to_market(s.market(), &market_addr)?;
            if !s.entries()?.contains_key(&trader_addr)? {
                return Err(ClobError::SeatNotFound.into());
            }
            Ok(())
        })?;
        return Ok(());
    }

    // Phase 2: Settle all maker fills + taker fills + posted remainder lock in one Seats pass.
    let next_totals = settle_place_order_seats(
        seats,
        &market_addr,
        program_id,
        &trader_addr,
        side,
        &summary,
        post_lots,
        price_ticks,
        snap.params,
        snap.totals,
    )?;

    // Phase 3: Insert posted remainder into own book (if any).
    let mut next_seq = snap.next_seq;
    let mut active_bids = snap.active_bids;
    let mut active_asks = snap.active_asks;
    let removed_u32 = u32::try_from(summary.full_fills).map_err(|_| overflow_err())?;
    match side {
        Side::Bid => active_asks = checked_sub_u32(active_asks, removed_u32)?,
        Side::Ask => active_bids = checked_sub_u32(active_bids, removed_u32)?,
    }

    if post_lots > 0 {
        let seq = next_seq;
        next_seq = seq.checked_add(1).ok_or_else(overflow_err)?;
        let key = logic::encode_order_key(side, price_ticks, seq);
        let slot = OrderSlot {
            maker: trader_addr,
            base_lots: post_lots,
            client_order_id,
        };
        let own_book = match side {
            Side::Bid => bids,
            Side::Ask => asks,
        };
        post_resting_order(
            own_book,
            &market_addr,
            program_id,
            trader,
            system_program,
            side,
            key,
            slot,
        )?;
        match side {
            Side::Bid => active_bids = checked_add_u32(active_bids, 1)?,
            Side::Ask => active_asks = checked_add_u32(active_asks, 1)?,
        }
    }

    // Phase 4: Commit updated header counters & totals.
    let mut market_h = pinocchio::open::<MarketHeader>(market, program_id, |m| {
        if m.paused()? {
            return Err(ClobError::Paused.into());
        }
        Ok(())
    })?;
    market_h.edit(|mut m| {
        m.set_next_seq(next_seq);
        m.set_collected_quote_fees(next_totals.collected_quote_fees);
        m.set_total_base_locked(next_totals.total_base_locked);
        m.set_total_quote_locked(next_totals.total_quote_locked);
        m.set_active_bids(active_bids);
        m.set_active_asks(active_asks);
        Ok(())
    })
}

#[inline(never)]
fn remove_single_order_from_book(
    book: &mut AccountView,
    market_addr: &Address,
    program_id: &Address,
    side: Side,
    order_key: u128,
    expected_maker: &Address,
) -> Result<OrderSlot, ProgramError> {
    edit_book(book, market_addr, program_id, side, |mut orders| {
        let slot = orders.get(&order_key)?.ok_or(ClobError::OrderNotFound)?;
        require_authority(slot.maker, expected_maker)?;
        let _ = orders.remove(&order_key)?;
        Ok(slot)
    })
}

#[inline(never)]
fn ix_cancel_order(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, book, seats, trader] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let side = parse_side(cur.take::<u8>()?)?;
    let order_key = cur.take::<u128>()?;
    cur.finish()?;

    let trader_addr = *require_signer(trader)?;
    require_distinct(&[market.address(), book.address(), seats.address()])?;

    // Cancels stay allowed even while paused so makers can always unlock funds.
    let market_addr = *market.address();
    let mut snap_opt = None;
    let mut market_h = pinocchio::open::<MarketHeader>(market, program_id, |m| {
        let params_seed = market_params_seed(
            m.base_lot_size(),
            m.quote_lot_size(),
            m.tick_size(),
            m.taker_fee_bps(),
        );
        let auth = m.authority();
        let base_mint = m.base_mint();
        let quote_mint = m.quote_mint();
        require_pda(
            &market_addr,
            program_id,
            &[
                MARKET_SEED,
                auth.as_ref(),
                base_mint.as_ref(),
                quote_mint.as_ref(),
                &params_seed,
            ],
            m.bump(),
        )?;
        snap_opt = Some(snapshot_market(&m)?);
        Ok(())
    })?;
    let snap = snap_opt.ok_or(ProgramError::InvalidAccountData)?;

    let slot = remove_single_order_from_book(
        book,
        &market_addr,
        program_id,
        side,
        order_key,
        &trader_addr,
    )?;
    let (price_ticks, _) = logic::decode_order_key(side, order_key);

    edit_single_seat(seats, &market_addr, program_id, &trader_addr, |cur| {
        let next = logic::plan_unlock_cancel(cur, side, slot.base_lots, price_ticks, snap.params)
            .map_err(map_logic_err)?;
        Ok((next, ()))
    })?;

    market_h.edit(|mut m| {
        match side {
            Side::Bid => {
                let next = checked_sub_u32(snap.active_bids, 1)?;
                m.set_active_bids(next);
            }
            Side::Ask => {
                let next = checked_sub_u32(snap.active_asks, 1)?;
                m.set_active_asks(next);
            }
        }
        Ok(())
    })
}

#[inline(always)]
fn verify_batch_cancels(
    orders_ref: MapRef<'_, u128, OrderSlot>,
    side: Side,
    maker: &Address,
    cancel_keys: &[u128],
    cancelled_out: &mut [CancelledOrderInfo; MAX_BATCH_OPS],
) -> ProgramResult {
    for (i, &key) in cancel_keys.iter().enumerate() {
        let slot = orders_ref.get(&key)?.ok_or(ClobError::OrderNotFound)?;
        require_authority(slot.maker, maker)?;
        let (price_ticks, _) = logic::decode_order_key(side, key);
        cancelled_out[i] = CancelledOrderInfo {
            price_ticks,
            base_lots: slot.base_lots,
        };
    }
    Ok(())
}

#[inline(always)]
fn apply_batch_orders(
    mut orders: MapMut<'_, u128, OrderSlot>,
    cancel_keys: &[u128],
    new_entries: &[(u128, OrderSlot)],
) -> ProgramResult {
    if !cancel_keys.is_empty() {
        let removed = orders.remove_sorted(cancel_keys)? as usize;
        if removed != cancel_keys.len() {
            return Err(ClobError::OrderNotFound.into());
        }
    }
    if !new_entries.is_empty() {
        let inserted = orders.extend_sorted(new_entries)? as usize;
        if inserted != new_entries.len() {
            return Err(blubber::Error::from(ErrorKind::DuplicateKey).into());
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn batch_cancel_and_extend_book(
    book: &mut AccountView,
    market_addr: &Address,
    program_id: &Address,
    payer: &AccountView,
    system_program: &AccountView,
    side: Side,
    maker: &Address,
    cancel_keys: &[u128],
    new_entries: &[(u128, OrderSlot)],
    cancelled_out: &mut [CancelledOrderInfo; MAX_BATCH_OPS],
) -> ProgramResult {
    // Net-zero and net-shrinking batches never grow storage and pay zero rent top-up.
    let net_new = new_entries.len().saturating_sub(cancel_keys.len());
    match side {
        Side::Bid => {
            let mut h = pinocchio::open::<BidsBook>(book, program_id, |b| {
                require_belongs_to_market(b.market(), market_addr)?;
                verify_batch_cancels(b.orders()?, side, maker, cancel_keys, cancelled_out)
            })?;
            if net_new == 0 {
                h.edit(|mut b| apply_batch_orders(b.orders(), cancel_keys, new_entries))
            } else {
                h.edit_grow(
                    Payer::Signer {
                        payer,
                        system_program,
                    },
                    |mut b| apply_batch_orders(b.orders(), cancel_keys, new_entries),
                )
            }
        }
        Side::Ask => {
            let mut h = pinocchio::open::<AsksBook>(book, program_id, |a| {
                require_belongs_to_market(a.market(), market_addr)?;
                verify_batch_cancels(a.orders()?, side, maker, cancel_keys, cancelled_out)
            })?;
            if net_new == 0 {
                h.edit(|mut a| apply_batch_orders(a.orders(), cancel_keys, new_entries))
            } else {
                h.edit_grow(
                    Payer::Signer {
                        payer,
                        system_program,
                    },
                    |mut a| apply_batch_orders(a.orders(), cancel_keys, new_entries),
                )
            }
        }
    }
}

#[inline(never)]
fn ix_batch_update(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, own_book, opposite_book, seats, trader, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let side = parse_side(cur.take::<u8>()?)?;
    let cancel_len = usize::from(cur.take::<u8>()?);
    if cancel_len > MAX_BATCH_OPS {
        return Err(ClobError::InvalidBatch.into());
    }
    let mut cancel_keys = [0u128; MAX_BATCH_OPS];
    for i in 0..cancel_len {
        let k = cur.take::<u128>()?;
        if i > 0 && k <= cancel_keys[i - 1] {
            return Err(ClobError::InvalidBatch.into());
        }
        cancel_keys[i] = k;
    }
    let post_len = usize::from(cur.take::<u8>()?);
    if post_len > MAX_BATCH_OPS || (cancel_len == 0 && post_len == 0) {
        return Err(ClobError::InvalidBatch.into());
    }

    let trader_addr = *require_signer(trader)?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_distinct(&[
        market.address(),
        own_book.address(),
        opposite_book.address(),
        seats.address(),
    ])?;
    require_writable(market)?;

    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;
    if snap.paused && post_len > 0 {
        return Err(ClobError::Paused.into());
    }
    let opposite_side = side.opposite();

    // Validate new PostOnly orders against opposite BBO before mutating anything.
    let opposite_best = if post_len > 0 {
        read_opposite_best_price(opposite_book, &market_addr, program_id, opposite_side)?
    } else {
        None
    };

    let mut next_seq = snap.next_seq;
    let empty_slot = OrderSlot {
        maker: trader_addr,
        base_lots: 0,
        client_order_id: 0,
    };
    let mut new_entries = [(0u128, empty_slot); MAX_BATCH_OPS];
    let mut post_prices = [0u64; MAX_BATCH_OPS];
    let mut post_lots_arr = [0u64; MAX_BATCH_OPS];

    for i in 0..post_len {
        let price_ticks = cur.take::<u64>()?;
        let base_lots = cur.take::<u64>()?;
        let client_order_id = cur.take::<u64>()?;
        if base_lots == 0 {
            return Err(ClobError::ZeroAmount.into());
        }
        if price_ticks == 0 {
            return Err(ClobError::ZeroPrice.into());
        }
        if let Some(best_opp) = opposite_best {
            if logic::prices_cross(side, price_ticks, best_opp) {
                return Err(ClobError::PostOnlyWouldCross.into());
            }
        }
        let seq = next_seq;
        next_seq = seq.checked_add(1).ok_or_else(overflow_err)?;
        let key = logic::encode_order_key(side, price_ticks, seq);
        new_entries[i] = (
            key,
            OrderSlot {
                maker: trader_addr,
                base_lots,
                client_order_id,
            },
        );
        post_prices[i] = price_ticks;
        post_lots_arr[i] = base_lots;
    }
    cur.finish()?;

    // Sort new_entries strictly ascending by key (insertion sort over <= 16 entries on stack).
    for i in 1..post_len {
        let mut j = i;
        while j > 0 && new_entries[j - 1].0 > new_entries[j].0 {
            new_entries.swap(j - 1, j);
            j -= 1;
        }
    }

    // Phase 1: Batch cancel + batch insert in a single book open.
    let mut cancelled_info = [CancelledOrderInfo::EMPTY; MAX_BATCH_OPS];
    batch_cancel_and_extend_book(
        own_book,
        &market_addr,
        program_id,
        trader,
        system_program,
        side,
        &trader_addr,
        &cancel_keys[..cancel_len],
        &new_entries[..post_len],
        &mut cancelled_info,
    )?;

    // Phase 2: Settle maker's seat (unlock cancelled orders first, then lock posted orders).
    edit_single_seat(seats, &market_addr, program_id, &trader_addr, |mut seat| {
        for info in &cancelled_info[..cancel_len] {
            seat = logic::plan_unlock_cancel(
                seat,
                side,
                info.base_lots,
                info.price_ticks,
                snap.params,
            )
            .map_err(map_logic_err)?;
        }
        for i in 0..post_len {
            seat =
                logic::plan_lock_order(seat, side, post_lots_arr[i], post_prices[i], snap.params)
                    .map_err(map_logic_err)?;
        }
        Ok((seat, ()))
    })?;

    // Phase 3: Update header sequence and active order count.
    let cancel_u32 = u32::try_from(cancel_len).map_err(|_| overflow_err())?;
    let post_u32 = u32::try_from(post_len).map_err(|_| overflow_err())?;
    let mut market_h = pinocchio::open::<MarketHeader>(market, program_id, |m| {
        if m.paused()? && post_len > 0 {
            return Err(ClobError::Paused.into());
        }
        Ok(())
    })?;
    market_h.edit(|mut m| {
        m.set_next_seq(next_seq);
        match side {
            Side::Bid => {
                let next =
                    checked_add_u32(checked_sub_u32(snap.active_bids, cancel_u32)?, post_u32)?;
                m.set_active_bids(next);
            }
            Side::Ask => {
                let next =
                    checked_add_u32(checked_sub_u32(snap.active_asks, cancel_u32)?, post_u32)?;
                m.set_active_asks(next);
            }
        }
        Ok(())
    })
}

#[inline(never)]
fn settle_wallet_swap_seats_handle(
    seats_h: &mut Handle<'_, Seats>,
    taker_side: Side,
    summary: &MatchSummary,
    params: MarketParams,
    mut totals: MarketTotals,
) -> Result<(MarketTotals, u64, u64), ProgramError> {
    let mut total_taker_in = 0u64;
    let mut total_taker_out = 0u64;

    seats_h.edit(|mut s| {
        for fill in &summary.fills[..summary.fill_count] {
            let mut m_mut = s.entries().at_mut(&fill.maker).map_err(map_missing_seat)?;
            let step = logic::plan_wallet_swap_fill(
                to_seat_state(m_mut.get()),
                totals,
                taker_side,
                fill.fill_lots,
                fill.price_ticks,
                fill.maker_fully_filled,
                params,
            )
            .map_err(map_logic_err)?;
            m_mut.set(from_seat_state(step.next_maker));
            totals = step.next_totals;
            total_taker_in = total_taker_in
                .checked_add(step.taker_in_atoms)
                .ok_or_else(overflow_err)?;
            total_taker_out = total_taker_out
                .checked_add(step.taker_out_atoms)
                .ok_or_else(overflow_err)?;
        }
        Ok(())
    })?;
    Ok((totals, total_taker_in, total_taker_out))
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn execute_swap_transfers_locked<B: blubber::Account>(
    market_h: &mut Handle<'_, MarketHeader>,
    opp_h: &mut Handle<'_, B>,
    seats_h: &mut Handle<'_, Seats>,
    taker_side: Side,
    taker: &AccountView,
    taker_base_ata: &AccountView,
    taker_quote_ata: &AccountView,
    base_vault: &AccountView,
    quote_vault: &AccountView,
    snap: &MarketSnapshot,
    taker_in: u64,
    taker_out: u64,
) -> ProgramResult {
    pinocchio::cpi_locked((market_h, opp_h, seats_h), |[market_view, _, _]| {
        match taker_side {
            Side::Bid => {
                if taker_in > 0 {
                    SplTransfer::new(taker_quote_ata, quote_vault, taker, taker_in).invoke()?;
                }
                if taker_out > 0 {
                    transfer_from_vault(base_vault, taker_base_ata, market_view, snap, taker_out)?;
                }
            }
            Side::Ask => {
                if taker_in > 0 {
                    SplTransfer::new(taker_base_ata, base_vault, taker, taker_in).invoke()?;
                }
                if taker_out > 0 {
                    transfer_from_vault(
                        quote_vault,
                        taker_quote_ata,
                        market_view,
                        snap,
                        taker_out,
                    )?;
                }
            }
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn finish_swap<B: blubber::Account>(
    market_h: &mut Handle<'_, MarketHeader>,
    opp_h: &mut Handle<'_, B>,
    seats_h: &mut Handle<'_, Seats>,
    taker_side: Side,
    taker: &AccountView,
    taker_base_ata: &AccountView,
    taker_quote_ata: &AccountView,
    base_vault: &AccountView,
    quote_vault: &AccountView,
    snap: &MarketSnapshot,
    summary: &MatchSummary,
    max_in_atoms: u64,
    min_out_atoms: u64,
    base_vault_bal: u64,
    quote_vault_bal: u64,
) -> ProgramResult {
    if summary.fill_count == 0 {
        return Err(ClobError::SlippageExceeded.into());
    }

    let (next_totals, taker_in, taker_out) =
        settle_wallet_swap_seats_handle(seats_h, taker_side, summary, snap.params, snap.totals)?;
    if taker_in > max_in_atoms || taker_out < min_out_atoms {
        return Err(ClobError::SlippageExceeded.into());
    }

    match taker_side {
        Side::Bid => {
            if base_vault_bal < taker_out {
                return Err(ProgramError::InsufficientFunds);
            }
        }
        Side::Ask => {
            if quote_vault_bal < taker_out {
                return Err(ProgramError::InsufficientFunds);
            }
        }
    }

    let removed_u32 = u32::try_from(summary.full_fills).map_err(|_| overflow_err())?;
    market_h.edit(|mut m| {
        m.set_collected_quote_fees(next_totals.collected_quote_fees);
        m.set_total_base_locked(next_totals.total_base_locked);
        m.set_total_quote_locked(next_totals.total_quote_locked);
        match taker_side {
            Side::Bid => {
                let next = checked_sub_u32(snap.active_asks, removed_u32)?;
                m.set_active_asks(next);
            }
            Side::Ask => {
                let next = checked_sub_u32(snap.active_bids, removed_u32)?;
                m.set_active_bids(next);
            }
        }
        Ok(())
    })?;

    execute_swap_transfers_locked(
        market_h,
        opp_h,
        seats_h,
        taker_side,
        taker,
        taker_base_ata,
        taker_quote_ata,
        base_vault,
        quote_vault,
        snap,
        taker_in,
        taker_out,
    )
}

#[inline(never)]
fn ix_swap(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, opposite_book, seats, taker, taker_base_ata, taker_quote_ata, base_vault, quote_vault, token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let taker_side = parse_side(cur.take::<u8>()?)?;
    let limit_price_ticks = cur.take::<u64>()?;
    let base_lots = cur.take::<u64>()?;
    let max_in_atoms = cur.take::<u64>()?;
    let min_out_atoms = cur.take::<u64>()?;
    let max_fills_u8 = cur.take::<u8>()?;
    cur.finish()?;

    if base_lots == 0 {
        return Err(ClobError::ZeroAmount.into());
    }
    if limit_price_ticks == 0 {
        return Err(ClobError::ZeroPrice.into());
    }
    if min_out_atoms == 0 {
        return Err(ClobError::ZeroAmount.into());
    }
    let max_fills = usize::from(max_fills_u8).min(MAX_FILLS_PER_IX);
    if max_fills == 0 {
        return Err(ClobError::ZeroAmount.into());
    }

    let taker_addr = *require_signer(taker)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_distinct(&[market.address(), opposite_book.address(), seats.address()])?;
    require_distinct(&[base_vault.address(), quote_vault.address()])?;
    require_distinct(&[taker_base_ata.address(), base_vault.address()])?;
    require_distinct(&[taker_quote_ata.address(), quote_vault.address()])?;

    let market_addr = *market.address();
    let mut market_h = pinocchio::open::<MarketHeader>(market, program_id, |m| {
        if m.paused()? {
            return Err(ClobError::Paused.into());
        }
        Ok(())
    })?;
    let snap = market_h.read(|m| snapshot_market(&m))?;

    let _ = check_spl_token_account(taker_base_ata, &snap.base_mint, Some(&taker_addr), false)?;
    let _ = check_spl_token_account(taker_quote_ata, &snap.quote_mint, Some(&taker_addr), false)?;
    let base_vault_bal =
        require_stored_vault(base_vault, &snap.base_vault, &snap.base_mint, &market_addr)?;
    let quote_vault_bal = require_stored_vault(
        quote_vault,
        &snap.quote_vault,
        &snap.quote_mint,
        &market_addr,
    )?;

    let mut seats_h = pinocchio::open::<Seats>(seats, program_id, |s| {
        require_belongs_to_market(s.market(), &market_addr)
    })?;

    // Wallet swaps always abort on self-trade against the taker's own resting orders.
    let swap_spec = MatchSpec {
        taker: &taker_addr,
        limit_price_ticks,
        base_lots,
        max_fills,
        order_type: OrderType::ImmediateOrCancel,
        stp: SelfTradeBehavior::Abort,
    };
    let mut summary = MatchSummary {
        fills: [FillRecord::EMPTY; MAX_FILLS_PER_IX],
        fill_count: 0,
        full_fills: 0,
        remaining_lots: base_lots,
        still_crossing: false,
    };

    macro_rules! run_swap_book {
        ($book_ty:ty) => {{
            let mut opp_h = pinocchio::open::<$book_ty>(opposite_book, program_id, |b| {
                require_belongs_to_market(b.market(), &market_addr)
            })?;
            opp_h.edit(|mut b| {
                match_orders_in_map(b.orders(), taker_side, swap_spec, &mut summary)
            })?;
            finish_swap(
                &mut market_h,
                &mut opp_h,
                &mut seats_h,
                taker_side,
                taker,
                taker_base_ata,
                taker_quote_ata,
                base_vault,
                quote_vault,
                &snap,
                &summary,
                max_in_atoms,
                min_out_atoms,
                base_vault_bal,
                quote_vault_bal,
            )
        }};
    }
    match taker_side {
        Side::Bid => run_swap_book!(AsksBook),
        Side::Ask => run_swap_book!(BidsBook),
    }
}

#[inline(always)]
fn check_reclaim_eligibility(
    stored_market: Address,
    market_addr: &Address,
    physical_len: usize,
    used_len: usize,
) -> ProgramResult {
    require_belongs_to_market(stored_market, market_addr)?;
    if !logic::should_reclaim_rent(physical_len, used_len) {
        return Err(ClobError::BelowReclaimThreshold.into());
    }
    Ok(())
}

#[inline(never)]
fn ix_reclaim_rent(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, target, authority, recipient] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let target_kind = cur.take::<u8>()?;
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    require_distinct(&[market.address(), target.address(), recipient.address()])?;

    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;
    require_authority(snap.authority, &authority_addr)?;

    let physical_len = target.data_len();
    macro_rules! reclaim_target {
        ($ty:ty) => {{
            let mut h = pinocchio::open::<$ty>(target, program_id, |acc| {
                check_reclaim_eligibility(
                    acc.market(),
                    &market_addr,
                    physical_len,
                    16 + acc.as_bytes().len(),
                )
            })?;
            h.trim(Some(recipient))?;
        }};
    }
    match target_kind {
        0 => reclaim_target!(BidsBook),
        1 => reclaim_target!(AsksBook),
        2 => reclaim_target!(Seats),
        _ => return Err(ProgramError::InvalidInstructionData),
    }
    Ok(())
}

#[inline(never)]
fn ix_close_seat(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, seats, signer] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let seat_owner = cur.take::<Address>()?;
    cur.finish()?;
    let signer_addr = *require_signer(signer)?;
    require_distinct(&[market.address(), seats.address()])?;

    let market_addr = *market.address();
    let is_self = address_eq(&signer_addr, &seat_owner);

    // Seat owners can always close their own empty seat (even while paused).
    // The market authority can evict abandoned empty seats only while paused so
    // empty seats cannot permanently grief `CloseMarket`.
    let mut market_h = pinocchio::open::<MarketHeader>(market, program_id, |m| {
        let is_paused_authority = m.paused()? && address_eq(&signer_addr, &m.authority());
        if !is_self && !is_paused_authority {
            return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
        }
        Ok(())
    })?;
    let snap = market_h.read(|m| snapshot_market(&m))?;

    let mut seats_h = pinocchio::open::<Seats>(seats, program_id, |s| {
        require_belongs_to_market(s.market(), &market_addr)
    })?;
    seats_h.edit(|mut s| {
        let cur = s
            .entries()
            .get(&seat_owner)?
            .ok_or(ClobError::SeatNotFound)?;
        logic::check_seat_closeable(to_seat_state(cur)).map_err(map_logic_err)?;
        if !s.entries().remove(&seat_owner)? {
            return Err(ClobError::SeatNotFound.into());
        }
        Ok(())
    })?;

    market_h.edit(|mut m| {
        let next = checked_sub_u32(snap.active_seats, 1)?;
        m.set_active_seats(next);
        // Permanently latch wind-down mode on authority eviction so an authority
        // cannot cycle pause -> evict -> reclaim -> unpause to harvest seat rent.
        if !is_self && !snap.closing {
            m.set_closing(true);
        }
        Ok(())
    })
}

#[inline(never)]
fn ix_withdraw_fees(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, authority, quote_vault, fee_destination_ata, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let amount = cur.take::<u64>()?;
    cur.finish()?;
    if amount == 0 {
        return Err(ClobError::ZeroAmount.into());
    }

    let authority_addr = *require_signer(authority)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_distinct(&[quote_vault.address(), fee_destination_ata.address()])?;

    let market_addr = *market.address();
    let mut market_h = pinocchio::open::<MarketHeader>(market, program_id, |m| {
        require_authority(m.authority(), &authority_addr)?;
        if amount > m.collected_quote_fees() {
            return Err(ClobError::InsufficientFunds.into());
        }
        Ok(())
    })?;
    let snap = market_h.read(|m| snapshot_market(&m))?;

    let vault_bal = require_stored_vault(
        quote_vault,
        &snap.quote_vault,
        &snap.quote_mint,
        &market_addr,
    )?;
    if vault_bal < amount {
        return Err(ProgramError::InsufficientFunds);
    }
    let _ = check_spl_token_account(
        fee_destination_ata,
        &snap.quote_mint,
        Some(&authority_addr),
        false,
    )?;

    let next_fees = snap.totals.collected_quote_fees - amount;
    market_h.edit(|mut m| {
        m.set_collected_quote_fees(next_fees);
        Ok(())
    })?;

    pinocchio::cpi_locked(&mut market_h, |[market_view]| {
        transfer_from_vault(quote_vault, fee_destination_ata, market_view, &snap, amount)
    })
}

#[inline(never)]
fn ix_set_paused(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, authority] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let paused = cur.take::<bool>()?;
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let mut market_h = pinocchio::open::<MarketHeader>(market, program_id, |m| {
        require_authority(m.authority(), &authority_addr)?;
        if !paused && m.closing()? {
            return Err(ClobError::Paused.into());
        }
        Ok(())
    })?;

    market_h.edit(|mut m| {
        m.set_paused(paused);
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn sweep_and_close_vaults_locked(
    market_h: &mut Handle<'_, MarketHeader>,
    bids_h: &mut Handle<'_, BidsBook>,
    asks_h: &mut Handle<'_, AsksBook>,
    seats_h: &mut Handle<'_, Seats>,
    base_vault: &AccountView,
    quote_vault: &AccountView,
    authority_base_ata: &AccountView,
    authority_quote_ata: &AccountView,
    recipient: &AccountView,
    snap: &MarketSnapshot,
    base_dust: u64,
    quote_dust: u64,
) -> ProgramResult {
    pinocchio::cpi_locked(
        (market_h, bids_h, asks_h, seats_h),
        |[market_view, _, _, _]| {
            if base_dust > 0 {
                transfer_from_vault(base_vault, authority_base_ata, market_view, snap, base_dust)?;
            }
            if quote_dust > 0 {
                transfer_from_vault(
                    quote_vault,
                    authority_quote_ata,
                    market_view,
                    snap,
                    quote_dust,
                )?;
            }
            close_vault_account(base_vault, recipient, market_view, snap)?;
            close_vault_account(quote_vault, recipient, market_view, snap)
        },
    )
}

#[inline(never)]
fn ix_close_market(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [market, bids, asks, seats, base_vault, quote_vault, authority_base_ata, authority_quote_ata, authority, recipient, token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_distinct(&[
        market.address(),
        bids.address(),
        asks.address(),
        seats.address(),
        base_vault.address(),
        quote_vault.address(),
        recipient.address(),
    ])?;

    let market_addr = *market.address();
    let mut market_h = pinocchio::open::<MarketHeader>(market, program_id, |m| {
        require_authority(m.authority(), &authority_addr)?;
        if m.active_bids() != 0
            || m.active_asks() != 0
            || m.active_seats() != 0
            || m.collected_quote_fees() != 0
            || m.total_base_locked() != 0
            || m.total_quote_locked() != 0
        {
            return Err(ClobError::MarketNotEmpty.into());
        }
        Ok(())
    })?;
    let snap = market_h.read(|m| snapshot_market(&m))?;

    let base_dust =
        require_stored_vault(base_vault, &snap.base_vault, &snap.base_mint, &market_addr)?;
    let quote_dust = require_stored_vault(
        quote_vault,
        &snap.quote_vault,
        &snap.quote_mint,
        &market_addr,
    )?;
    if base_dust > 0 {
        require_distinct(&[base_vault.address(), authority_base_ata.address()])?;
        let _ = check_spl_token_account(
            authority_base_ata,
            &snap.base_mint,
            Some(&authority_addr),
            false,
        )?;
    }
    if quote_dust > 0 {
        require_distinct(&[quote_vault.address(), authority_quote_ata.address()])?;
        let _ = check_spl_token_account(
            authority_quote_ata,
            &snap.quote_mint,
            Some(&authority_addr),
            false,
        )?;
    }

    let mut bids_h = pinocchio::open::<BidsBook>(bids, program_id, |b| {
        require_belongs_to_market(b.market(), &market_addr)?;
        if !b.orders()?.is_empty()? {
            return Err(ClobError::MarketNotEmpty.into());
        }
        Ok(())
    })?;
    let mut asks_h = pinocchio::open::<AsksBook>(asks, program_id, |a| {
        require_belongs_to_market(a.market(), &market_addr)?;
        if !a.orders()?.is_empty()? {
            return Err(ClobError::MarketNotEmpty.into());
        }
        Ok(())
    })?;
    let mut seats_h = pinocchio::open::<Seats>(seats, program_id, |s| {
        require_belongs_to_market(s.market(), &market_addr)?;
        if !s.entries()?.is_empty()? {
            return Err(ClobError::MarketNotEmpty.into());
        }
        Ok(())
    })?;

    // Sweep any unsolicited dust tokens and close both SPL Token vaults under 4-handle CPI lock.
    sweep_and_close_vaults_locked(
        &mut market_h,
        &mut bids_h,
        &mut asks_h,
        &mut seats_h,
        base_vault,
        quote_vault,
        authority_base_ata,
        authority_quote_ata,
        recipient,
        &snap,
        base_dust,
        quote_dust,
    )?;

    bids_h.close(recipient)?;
    asks_h.close(recipient)?;
    seats_h.close(recipient)?;
    market_h.close(recipient)
}
