//! Crankless, formally verified Central Limit Order Book (CLOB) built with
//! Pinocchio and Blubber v0.4.0.
//!
//! Architecture (Pure Option A — four static PDAs, zero pointers, zero heap,
//! `#![forbid(unsafe_code)]`):
//! - [`MarketHeader`]: config, canonical SPL Token vaults, monotonic sequence,
//!   conservation totals and trailing market label (`load_fixed_prefix` ready).
//! - [`BidsBook`]: sole-variable-field `Map<u128, OrderSlot>` with best bid at
//!   the tail (`(price << 64) | (u64::MAX - seq)`).
//! - [`AsksBook`]: sole-variable-field `Map<u128, OrderSlot>` with best ask at
//!   the tail (`((u64::MAX - price) << 64) | (u64::MAX - seq)`).
//! - [`Seats`]: sole-variable-field `Map<Address, SeatBalance>` settled in place
//!   with [`blubber::FixedMapMut`] (`get_mut` / `get_two_mut`).
//!
//! Every pricing, fee, matching and custody transition delegates to [`logic`],
//! whose exact Rust bodies are verified by Verus (`--no-cheating`).

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{
    AsksBook, AsksBookInit, AsksBookRef, BidsBook, BidsBookInit, BidsBookRef, MarketHeader,
    MarketHeaderInit, MarketHeaderRef, OrderSlot, SeatBalance, Seats, SeatsInit, SeatsRef,
};

use blubber::pinocchio::{CreateOptions, EditOptions, Funding, Headroom};
use blubber::pinocchio_sdk::{
    cpi::{Seed, Signer},
    error::ProgramError,
    AccountView, Address, ProgramResult,
};
use blubber::ErrorKind;
use pinocchio_associated_token_account::instructions::CreateIdempotent;
use pinocchio_guard::{
    require_authority, require_canonical_pda, require_distinct, require_eof, require_program,
    require_signer, require_spl_token_account, require_spl_token_vault_ata, take_bool, take_str,
    take_u128, take_u16, take_u64, take_u8,
};
use pinocchio_token::instructions::Transfer as SplTransfer;

use logic::{
    LogicError, MarketParams, MarketTotals, SeatState, Side, BOOK_SPARE_BYTES, MAX_BATCH_OPS,
    MAX_FILLS_PER_IX, MAX_LABEL_BYTES, MAX_TAKER_FEE_BPS, SEAT_SPARE_BYTES,
};

pub const MARKET_SEED: &[u8] = b"market";
pub const BIDS_SEED: &[u8] = b"bids";
pub const ASKS_SEED: &[u8] = b"asks";
pub const SEATS_SEED: &[u8] = b"seats";

#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::program_entrypoint!(process_instruction, 16);
#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::no_allocator!();
#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::nostd_panic_handler!();

/// Program custom error codes (disjoint from Blubber's `0xB101..=0xB121`).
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
}

fn map_logic_err(err: LogicError) -> blubber::Error {
    match err {
        LogicError::ZeroAmount => ProgramError::from(ClobError::ZeroAmount).into(),
        LogicError::ZeroPrice => ProgramError::from(ClobError::ZeroPrice).into(),
        LogicError::InvalidFeeBps => ProgramError::from(ClobError::InvalidFeeBps).into(),
        LogicError::InsufficientFunds => ProgramError::from(ClobError::InsufficientFunds).into(),
        LogicError::Overflow => ErrorKind::ArithmeticOverflow.into(),
        LogicError::OpenOrdersRemaining => {
            ProgramError::from(ClobError::OpenOrdersRemaining).into()
        }
        LogicError::InvalidOrderCount => ErrorKind::ArithmeticOverflow.into(),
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
fn address_eq(a: &Address, b: &Address) -> bool {
    a.as_ref() == b.as_ref()
}

#[inline(never)]
fn require_spl_mint(account: &AccountView) -> Result<(), ProgramError> {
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
fn load_market_snapshot(
    market: &AccountView,
    program_id: &Address,
) -> Result<MarketSnapshot, ProgramError> {
    // MarketHeader accounts are only created by `ix_create_market` after
    // `require_canonical_pda`, and Blubber authenticates program ownership,
    // discriminator and non-closed state on every open.
    let snap = MarketHeader::with_read(market, program_id, |m| {
        Ok(MarketSnapshot {
            authority: m.try_authority()?,
            base_mint: m.try_base_mint()?,
            quote_mint: m.try_quote_mint()?,
            base_vault: m.try_base_vault()?,
            quote_vault: m.try_quote_vault()?,
            bump: m.try_bump()?,
            paused: m.try_paused()?,
            params: MarketParams {
                base_lot_size: m.try_base_lot_size()?,
                quote_lot_size: m.try_quote_lot_size()?,
                tick_size: m.try_tick_size()?,
                taker_fee_bps: m.try_taker_fee_bps()?,
            },
            next_seq: m.try_next_seq()?,
            totals: MarketTotals {
                total_base_locked: m.try_total_base_locked()?,
                total_quote_locked: m.try_total_quote_locked()?,
                collected_quote_fees: m.try_collected_quote_fees()?,
            },
            active_bids: m.try_active_bids()?,
            active_asks: m.try_active_asks()?,
            active_seats: m.try_active_seats()?,
        })
    })?;
    Ok(snap)
}

#[inline(always)]
fn require_belongs_to_market(
    stored_market: Address,
    market_addr: &Address,
) -> Result<(), blubber::Error> {
    if !address_eq(&stored_market, market_addr) {
        return Err(ProgramError::InvalidSeeds.into());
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
    require_spl_token_account(vault, expected_mint, market_addr)
}

/// Entrypoint handling twelve CLOB instructions:
/// - `0`: `CreateMarket`
/// - `1`: `OpenSeat`
/// - `2`: `Deposit`
/// - `3`: `Withdraw`
/// - `4`: `PlaceOrder` (Limit / PostOnly / IOC / FOK)
/// - `5`: `CancelOrder`
/// - `6`: `BatchUpdate` (atomic PostOnly market-maker requote)
/// - `7`: `Swap` (crankless wallet-to-wallet IOC swap)
/// - `8`: `ReclaimRent` (rent-hysteresis `shrink_to_fit`)
/// - `9`: `CloseSeat`
/// - `10`: `WithdrawFees`
/// - `11`: `SetPaused`
/// - `12`: `CloseMarket`
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let (&opcode, payload) = data
        .split_first()
        .ok_or(ProgramError::InvalidInstructionData)?;
    match opcode {
        0 => ix_create_market(program_id, accounts, payload),
        1 => ix_open_seat(program_id, accounts, payload),
        2 => ix_deposit(program_id, accounts, payload),
        3 => ix_withdraw(program_id, accounts, payload),
        4 => ix_place_order(program_id, accounts, payload),
        5 => ix_cancel_order(program_id, accounts, payload),
        6 => ix_batch_update(program_id, accounts, payload),
        7 => ix_swap(program_id, accounts, payload),
        8 => ix_reclaim_rent(program_id, accounts, payload),
        9 => ix_close_seat(program_id, accounts, payload),
        10 => ix_withdraw_fees(program_id, accounts, payload),
        11 => ix_set_paused(program_id, accounts, payload),
        12 => ix_close_market(program_id, accounts, payload),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn ix_create_market(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [market, bids, asks, seats, base_mint, quote_mint, base_vault, quote_vault, authority, payer, system_program, token_program, ata_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (base_lot_size, rest) = take_u64(payload)?;
    let (quote_lot_size, rest) = take_u64(rest)?;
    let (tick_size, rest) = take_u64(rest)?;
    let (taker_fee_bps, rest) = take_u16(rest)?;
    let (label, rest) = take_str(rest, MAX_LABEL_BYTES)?;
    require_eof(rest)?;

    if base_lot_size == 0 || quote_lot_size == 0 || tick_size == 0 {
        return Err(ClobError::ZeroAmount.into());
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

    require_distinct(market, bids)?;
    require_distinct(market, asks)?;
    require_distinct(market, seats)?;
    require_distinct(bids, asks)?;
    require_distinct(bids, seats)?;
    require_distinct(asks, seats)?;
    require_distinct(base_vault, quote_vault)?;

    let market_addr = *market.address();
    let bump = require_canonical_pda(
        market,
        &[
            MARKET_SEED,
            base_mint_addr.as_ref(),
            quote_mint_addr.as_ref(),
        ],
        program_id,
    )?;
    let bids_bump = require_canonical_pda(bids, &[BIDS_SEED, market_addr.as_ref()], program_id)?;
    let asks_bump = require_canonical_pda(asks, &[ASKS_SEED, market_addr.as_ref()], program_id)?;
    let seats_bump = require_canonical_pda(seats, &[SEATS_SEED, market_addr.as_ref()], program_id)?;
    let base_vault_bump = require_canonical_pda(
        base_vault,
        &[
            market_addr.as_ref(),
            pinocchio_token::ID.as_ref(),
            base_mint_addr.as_ref(),
        ],
        &pinocchio_associated_token_account::ID,
    )?;
    let quote_vault_bump = require_canonical_pda(
        quote_vault,
        &[
            market_addr.as_ref(),
            pinocchio_token::ID.as_ref(),
            quote_mint_addr.as_ref(),
        ],
        &pinocchio_associated_token_account::ID,
    )?;

    create_market_pdas(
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

    // Idempotent canonical SPL Token vault creation prevents pre-create griefing.
    CreateIdempotent {
        funding_account: payer,
        account: base_vault,
        wallet: market,
        mint: base_mint,
        system_program,
        token_program,
    }
    .invoke()?;
    CreateIdempotent {
        funding_account: payer,
        account: quote_vault,
        wallet: market,
        mint: quote_mint,
        system_program,
        token_program,
    }
    .invoke()?;

    let _ = require_spl_token_vault_ata(
        base_vault,
        &base_mint_addr,
        &market_addr,
        base_vault_bump,
        &pinocchio_associated_token_account::ID,
    )?;
    let _ = require_spl_token_vault_ata(
        quote_vault,
        &quote_mint_addr,
        &market_addr,
        quote_vault_bump,
        &pinocchio_associated_token_account::ID,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn create_market_pdas(
    program_id: &Address,
    market: &mut AccountView,
    bids: &mut AccountView,
    asks: &mut AccountView,
    seats: &mut AccountView,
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
) -> ProgramResult {
    let market_addr = *market.address();
    let market_bump_slice = [bump];
    let market_seeds: [&[u8]; 4] = [
        MARKET_SEED,
        base_mint.as_ref(),
        quote_mint.as_ref(),
        &market_bump_slice,
    ];
    MarketHeader::create_with_options(
        market,
        program_id,
        CreateOptions::new(Funding::TopUp {
            payer,
            system_program,
        })
        .with_pda_seeds(&market_seeds),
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

    let bids_bump_slice = [bids_bump];
    let bids_seeds: [&[u8]; 3] = [BIDS_SEED, market_addr.as_ref(), &bids_bump_slice];
    BidsBook::create_with_options(
        bids,
        program_id,
        CreateOptions::new(Funding::TopUp {
            payer,
            system_program,
        })
        .with_reserve(BOOK_SPARE_BYTES)
        .with_pda_seeds(&bids_seeds),
        BidsBookInit {
            market: market_addr,
            bump: bids_bump,
            orders: &[],
        },
    )?;

    let asks_bump_slice = [asks_bump];
    let asks_seeds: [&[u8]; 3] = [ASKS_SEED, market_addr.as_ref(), &asks_bump_slice];
    AsksBook::create_with_options(
        asks,
        program_id,
        CreateOptions::new(Funding::TopUp {
            payer,
            system_program,
        })
        .with_reserve(BOOK_SPARE_BYTES)
        .with_pda_seeds(&asks_seeds),
        AsksBookInit {
            market: market_addr,
            bump: asks_bump,
            orders: &[],
        },
    )?;

    let seats_bump_slice = [seats_bump];
    let seats_seeds: [&[u8]; 3] = [SEATS_SEED, market_addr.as_ref(), &seats_bump_slice];
    Seats::create_with_options(
        seats,
        program_id,
        CreateOptions::new(Funding::TopUp {
            payer,
            system_program,
        })
        .with_reserve(SEAT_SPARE_BYTES)
        .with_pda_seeds(&seats_seeds),
        SeatsInit {
            market: market_addr,
            bump: seats_bump,
            entries: &[],
        },
    )?;
    Ok(())
}

#[inline(never)]
fn ix_open_seat(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [market, seats, trader, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    require_eof(payload)?;
    let trader_addr = *require_signer(trader)?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_distinct(market, seats)?;

    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;
    if snap.paused {
        return Err(ClobError::Paused.into());
    }

    Seats::with_edit_options(
        seats,
        program_id,
        EditOptions::new(Funding::TopUp {
            payer: trader,
            system_program,
        })
        .with_headroom(Headroom::EnsureSpare(SEAT_SPARE_BYTES as usize)),
        |s| {
            require_belongs_to_market(s.try_market()?, &market_addr)?;
            if s.entries().try_contains_key(&trader_addr)? {
                return Err(ProgramError::from(ClobError::SeatAlreadyExists).into());
            }
            s.entries_mut().insert(
                trader_addr,
                SeatBalance {
                    base_free: 0,
                    base_locked: 0,
                    quote_free: 0,
                    quote_locked: 0,
                    open_orders: 0,
                },
            )?;
            Ok(())
        },
    )?;

    let next_seats =
        snap.active_seats
            .checked_add(1)
            .ok_or(ProgramError::from(blubber::Error::from(
                ErrorKind::ArithmeticOverflow,
            )))?;
    MarketHeader::with_edit(market, program_id, Funding::Prepaid, |m| {
        m.active_seats_mut().set(next_seats)?;
        Ok(())
    })?;
    Ok(())
}

#[inline(never)]
fn ix_deposit(program_id: &Address, accounts: &mut [AccountView], payload: &[u8]) -> ProgramResult {
    let [market, seats, trader, trader_base_ata, trader_quote_ata, base_vault, quote_vault, token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (base_amount, rest) = take_u64(payload)?;
    let (quote_amount, rest) = take_u64(rest)?;
    require_eof(rest)?;
    if base_amount == 0 && quote_amount == 0 {
        return Err(ClobError::ZeroAmount.into());
    }

    let trader_addr = *require_signer(trader)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_distinct(market, seats)?;
    require_distinct(base_vault, quote_vault)?;

    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;
    if snap.paused {
        return Err(ClobError::Paused.into());
    }

    if base_amount > 0 {
        require_distinct(trader_base_ata, base_vault)?;
        let _ = require_spl_token_account(trader_base_ata, &snap.base_mint, &trader_addr)?;
        let _ = require_stored_vault(base_vault, &snap.base_vault, &snap.base_mint, &market_addr)?;
    }
    if quote_amount > 0 {
        require_distinct(trader_quote_ata, quote_vault)?;
        let _ = require_spl_token_account(trader_quote_ata, &snap.quote_mint, &trader_addr)?;
        let _ = require_stored_vault(
            quote_vault,
            &snap.quote_vault,
            &snap.quote_mint,
            &market_addr,
        )?;
    }

    let (next_totals, _) = Seats::with_edit(seats, program_id, Funding::Prepaid, |s| {
        require_belongs_to_market(s.try_market()?, &market_addr)?;
        let mut entries_mut = s.entries_mut();
        let mut map = entries_mut.fixed_mut()?;
        let mut seat_mut = map
            .get_mut(&trader_addr)?
            .ok_or(ProgramError::from(ClobError::SeatNotFound))?;
        let cur = to_seat_state(seat_mut.try_get()?);
        let (next_seat, next_totals) =
            logic::plan_deposit(cur, snap.totals, base_amount, quote_amount)
                .map_err(map_logic_err)?;
        seat_mut.set(from_seat_state(next_seat))?;
        Ok(next_totals)
    })?;

    MarketHeader::with_edit(market, program_id, Funding::Prepaid, |m| {
        m.total_base_locked_mut()
            .set(next_totals.total_base_locked)?;
        m.total_quote_locked_mut()
            .set(next_totals.total_quote_locked)?;
        Ok(())
    })?;

    if base_amount > 0 {
        SplTransfer::new(trader_base_ata, base_vault, trader, base_amount).invoke()?;
    }
    if quote_amount > 0 {
        SplTransfer::new(trader_quote_ata, quote_vault, trader, quote_amount).invoke()?;
    }
    MarketHeader::with_read_checked(market, program_id, |_| Ok(()))?;
    Ok(())
}

#[inline(never)]
fn ix_withdraw(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [market, seats, trader, trader_base_ata, trader_quote_ata, base_vault, quote_vault, token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (base_amount, rest) = take_u64(payload)?;
    let (quote_amount, rest) = take_u64(rest)?;
    require_eof(rest)?;
    if base_amount == 0 && quote_amount == 0 {
        return Err(ClobError::ZeroAmount.into());
    }

    let trader_addr = *require_signer(trader)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_distinct(market, seats)?;
    require_distinct(base_vault, quote_vault)?;

    // Withdrawals stay allowed even while paused so trader funds can never be trapped.
    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;

    if base_amount > 0 {
        require_distinct(trader_base_ata, base_vault)?;
        let _ = require_spl_token_account(trader_base_ata, &snap.base_mint, &trader_addr)?;
        let bal =
            require_stored_vault(base_vault, &snap.base_vault, &snap.base_mint, &market_addr)?;
        if bal < base_amount {
            return Err(ProgramError::InsufficientFunds);
        }
    }
    if quote_amount > 0 {
        require_distinct(trader_quote_ata, quote_vault)?;
        let _ = require_spl_token_account(trader_quote_ata, &snap.quote_mint, &trader_addr)?;
        let bal = require_stored_vault(
            quote_vault,
            &snap.quote_vault,
            &snap.quote_mint,
            &market_addr,
        )?;
        if bal < quote_amount {
            return Err(ProgramError::InsufficientFunds);
        }
    }

    let (next_totals, _) = Seats::with_edit(seats, program_id, Funding::Prepaid, |s| {
        require_belongs_to_market(s.try_market()?, &market_addr)?;
        let mut entries_mut = s.entries_mut();
        let mut map = entries_mut.fixed_mut()?;
        let mut seat_mut = map
            .get_mut(&trader_addr)?
            .ok_or(ProgramError::from(ClobError::SeatNotFound))?;
        let cur = to_seat_state(seat_mut.try_get()?);
        let (next_seat, next_totals) =
            logic::plan_withdraw(cur, snap.totals, base_amount, quote_amount)
                .map_err(map_logic_err)?;
        seat_mut.set(from_seat_state(next_seat))?;
        Ok(next_totals)
    })?;

    MarketHeader::with_edit(market, program_id, Funding::Prepaid, |m| {
        m.total_base_locked_mut()
            .set(next_totals.total_base_locked)?;
        m.total_quote_locked_mut()
            .set(next_totals.total_quote_locked)?;
        Ok(())
    })?;

    let bump_slice = [snap.bump];
    let seeds = [
        Seed::from(MARKET_SEED),
        Seed::from(snap.base_mint.as_ref()),
        Seed::from(snap.quote_mint.as_ref()),
        Seed::from(&bump_slice),
    ];
    let signer = Signer::from(&seeds);
    if base_amount > 0 {
        SplTransfer::new(base_vault, trader_base_ata, market, base_amount)
            .invoke_signed(core::slice::from_ref(&signer))?;
    }
    if quote_amount > 0 {
        SplTransfer::new(quote_vault, trader_quote_ata, market, quote_amount)
            .invoke_signed(core::slice::from_ref(&signer))?;
    }
    MarketHeader::with_read_checked(market, program_id, |_| Ok(()))?;
    Ok(())
}

#[inline(never)]
fn match_opposite_asks(
    asks: &mut AccountView,
    market_addr: &Address,
    program_id: &Address,
    spec: MatchSpec<'_>,
) -> Result<MatchSummary, ProgramError> {
    let mut summary = MatchSummary {
        fills: [FillRecord::EMPTY; MAX_FILLS_PER_IX],
        fill_count: 0,
        full_fills: 0,
        remaining_lots: spec.base_lots,
    };
    // Read-only BBO peek avoids opening a write lease on non-crossing Limit/PostOnly orders.
    let crosses = AsksBook::with_read(asks, program_id, |book| {
        require_belongs_to_market(book.try_market()?, market_addr)?;
        let Some((key, _)) = book.orders().try_iter().next_back().transpose()? else {
            return Ok(false);
        };
        let (best_ask, _) = logic::decode_ask_key(key);
        Ok(logic::prices_cross(
            Side::Bid,
            spec.limit_price_ticks,
            best_ask,
        ))
    })?;
    if !crosses {
        if spec.order_type == OrderType::FillOrKill {
            return Err(ClobError::FokUnfilled.into());
        }
        return Ok(summary);
    }
    if spec.order_type == OrderType::PostOnly {
        return Err(ClobError::PostOnlyWouldCross.into());
    }
    let mut partial_new_lots: Option<u64> = None;

    AsksBook::with_edit(asks, program_id, Funding::Prepaid, |book| {
        require_belongs_to_market(book.try_market()?, market_addr)?;
        {
            let orders_ref = book.orders();
            let mut rem = spec.base_lots;
            let mut count = 0usize;
            let mut full = 0usize;
            for item in orders_ref.try_iter().rev() {
                if rem == 0 || count >= spec.max_fills {
                    break;
                }
                let (key, slot) = item?;
                let (maker_price, _) = logic::decode_ask_key(key);
                if !logic::prices_cross(Side::Bid, spec.limit_price_ticks, maker_price) {
                    break;
                }
                if spec.order_type == OrderType::PostOnly {
                    return Err(ProgramError::from(ClobError::PostOnlyWouldCross).into());
                }
                let is_self = address_eq(&slot.maker, spec.taker);
                if is_self {
                    if spec.stp == SelfTradeBehavior::Abort {
                        return Err(ProgramError::from(ClobError::SelfTradeAborted).into());
                    }
                    // CancelMaker: cancel the entire resting self-order without consuming taker lots.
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
                    partial_new_lots = Some(slot.base_lots - rem);
                    rem = 0;
                    count += 1;
                    break;
                }
            }
            if spec.order_type == OrderType::FillOrKill && rem > 0 {
                return Err(ProgramError::from(ClobError::FokUnfilled).into());
            }
            summary.fill_count = count;
            summary.full_fills = full;
            summary.remaining_lots = rem;
        }
        if summary.full_fills > 0 {
            book.orders_mut().pop_last_n(summary.full_fills)?;
        }
        if let Some(new_lots) = partial_new_lots {
            let mut orders_mut = book.orders_mut();
            let mut map = orders_mut.fixed_mut()?;
            let last_idx = map
                .len()
                .checked_sub(1)
                .ok_or(ProgramError::from(ClobError::OrderNotFound))?;
            let mut slot_mut = map
                .value_at_mut(last_idx)?
                .ok_or(ProgramError::from(ClobError::OrderNotFound))?;
            let mut slot = slot_mut.try_get()?;
            slot.base_lots = new_lots;
            slot_mut.set(slot)?;
        }
        Ok(())
    })?;
    Ok(summary)
}

#[inline(never)]
fn match_opposite_bids(
    bids: &mut AccountView,
    market_addr: &Address,
    program_id: &Address,
    spec: MatchSpec<'_>,
) -> Result<MatchSummary, ProgramError> {
    let mut summary = MatchSummary {
        fills: [FillRecord::EMPTY; MAX_FILLS_PER_IX],
        fill_count: 0,
        full_fills: 0,
        remaining_lots: spec.base_lots,
    };
    // Read-only BBO peek avoids opening a write lease on non-crossing Limit/PostOnly orders.
    let crosses = BidsBook::with_read(bids, program_id, |book| {
        require_belongs_to_market(book.try_market()?, market_addr)?;
        let Some((key, _)) = book.orders().try_iter().next_back().transpose()? else {
            return Ok(false);
        };
        let (best_bid, _) = logic::decode_bid_key(key);
        Ok(logic::prices_cross(
            Side::Ask,
            spec.limit_price_ticks,
            best_bid,
        ))
    })?;
    if !crosses {
        if spec.order_type == OrderType::FillOrKill {
            return Err(ClobError::FokUnfilled.into());
        }
        return Ok(summary);
    }
    if spec.order_type == OrderType::PostOnly {
        return Err(ClobError::PostOnlyWouldCross.into());
    }
    let mut partial_new_lots: Option<u64> = None;

    BidsBook::with_edit(bids, program_id, Funding::Prepaid, |book| {
        require_belongs_to_market(book.try_market()?, market_addr)?;
        {
            let orders_ref = book.orders();
            let mut rem = spec.base_lots;
            let mut count = 0usize;
            let mut full = 0usize;
            for item in orders_ref.try_iter().rev() {
                if rem == 0 || count >= spec.max_fills {
                    break;
                }
                let (key, slot) = item?;
                let (maker_price, _) = logic::decode_bid_key(key);
                if !logic::prices_cross(Side::Ask, spec.limit_price_ticks, maker_price) {
                    break;
                }
                if spec.order_type == OrderType::PostOnly {
                    return Err(ProgramError::from(ClobError::PostOnlyWouldCross).into());
                }
                let is_self = address_eq(&slot.maker, spec.taker);
                if is_self {
                    if spec.stp == SelfTradeBehavior::Abort {
                        return Err(ProgramError::from(ClobError::SelfTradeAborted).into());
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
                    partial_new_lots = Some(slot.base_lots - rem);
                    rem = 0;
                    count += 1;
                    break;
                }
            }
            if spec.order_type == OrderType::FillOrKill && rem > 0 {
                return Err(ProgramError::from(ClobError::FokUnfilled).into());
            }
            summary.fill_count = count;
            summary.full_fills = full;
            summary.remaining_lots = rem;
        }
        if summary.full_fills > 0 {
            book.orders_mut().pop_last_n(summary.full_fills)?;
        }
        if let Some(new_lots) = partial_new_lots {
            let mut orders_mut = book.orders_mut();
            let mut map = orders_mut.fixed_mut()?;
            let last_idx = map
                .len()
                .checked_sub(1)
                .ok_or(ProgramError::from(ClobError::OrderNotFound))?;
            let mut slot_mut = map
                .value_at_mut(last_idx)?
                .ok_or(ProgramError::from(ClobError::OrderNotFound))?;
            let mut slot = slot_mut.try_get()?;
            slot.base_lots = new_lots;
            slot_mut.set(slot)?;
        }
        Ok(())
    })?;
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
    let resting_side = match taker_side {
        Side::Bid => Side::Ask,
        Side::Ask => Side::Bid,
    };
    Seats::with_edit(seats, program_id, Funding::Prepaid, |s| {
        require_belongs_to_market(s.try_market()?, market_addr)?;
        let mut entries_mut = s.entries_mut();
        let mut map = entries_mut.fixed_mut()?;
        let taker_idx = map
            .search(taker)?
            .ok_or(ProgramError::from(ClobError::SeatNotFound))?;

        for fill in &summary.fills[..summary.fill_count] {
            if fill.is_self_trade {
                let mut t_mut = map
                    .value_at_mut(taker_idx)?
                    .ok_or(ProgramError::from(ClobError::SeatNotFound))?;
                let next_taker = logic::plan_fill_self_trade(
                    to_seat_state(t_mut.try_get()?),
                    resting_side,
                    fill.fill_lots,
                    fill.price_ticks,
                    fill.maker_fully_filled,
                    params,
                )
                .map_err(map_logic_err)?;
                t_mut.set(from_seat_state(next_taker))?;
            } else {
                let maker_idx = map
                    .search(&fill.maker)?
                    .ok_or(ProgramError::from(ClobError::SeatNotFound))?;
                let (mut m_mut, mut t_mut) = map
                    .get_two_mut(maker_idx, taker_idx)?
                    .ok_or(ProgramError::from(ClobError::SeatNotFound))?;
                let (next_maker, next_taker, next_totals) = logic::plan_fill_distinct(
                    to_seat_state(m_mut.try_get()?),
                    to_seat_state(t_mut.try_get()?),
                    totals,
                    taker_side,
                    fill.fill_lots,
                    fill.price_ticks,
                    fill.maker_fully_filled,
                    params,
                )
                .map_err(map_logic_err)?;
                m_mut.set(from_seat_state(next_maker))?;
                t_mut.set(from_seat_state(next_taker))?;
                totals = next_totals;
            }
        }

        if post_lots > 0 {
            let mut t_mut = map
                .value_at_mut(taker_idx)?
                .ok_or(ProgramError::from(ClobError::SeatNotFound))?;
            let next_taker = logic::plan_lock_order(
                to_seat_state(t_mut.try_get()?),
                taker_side,
                post_lots,
                price_ticks,
                params,
            )
            .map_err(map_logic_err)?;
            t_mut.set(from_seat_state(next_taker))?;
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
    let opts = EditOptions::new(Funding::TopUp {
        payer,
        system_program,
    })
    .with_headroom(Headroom::EnsureSpare(BOOK_SPARE_BYTES as usize));
    match side {
        Side::Bid => {
            BidsBook::with_edit_options(book, program_id, opts, |b| {
                require_belongs_to_market(b.try_market()?, market_addr)?;
                b.orders_mut().insert(key, slot)?;
                Ok(())
            })?;
        }
        Side::Ask => {
            AsksBook::with_edit_options(book, program_id, opts, |a| {
                require_belongs_to_market(a.try_market()?, market_addr)?;
                a.orders_mut().insert(key, slot)?;
                Ok(())
            })?;
        }
    }
    Ok(())
}

#[inline(never)]
fn ix_place_order(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [market, bids, asks, seats, trader, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (side_b, rest) = take_u8(payload)?;
    let (order_type_b, rest) = take_u8(rest)?;
    let (price_ticks, rest) = take_u64(rest)?;
    let (base_lots, rest) = take_u64(rest)?;
    let (client_order_id, rest) = take_u64(rest)?;
    let (max_fills_u8, rest) = take_u8(rest)?;
    let (stp_b, rest) = take_u8(rest)?;
    require_eof(rest)?;

    let side = parse_side(side_b)?;
    let order_type = parse_order_type(order_type_b)?;
    let stp = parse_stp(stp_b)?;
    if base_lots == 0 {
        return Err(ClobError::ZeroAmount.into());
    }
    if price_ticks == 0 {
        return Err(ClobError::ZeroPrice.into());
    }
    let max_fills = usize::from(max_fills_u8).min(MAX_FILLS_PER_IX);

    let trader_addr = *require_signer(trader)?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_distinct(market, bids)?;
    require_distinct(market, asks)?;
    require_distinct(market, seats)?;
    require_distinct(bids, asks)?;
    require_distinct(bids, seats)?;
    require_distinct(asks, seats)?;

    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;
    if snap.paused {
        return Err(ClobError::Paused.into());
    }

    // Phase 1: Match against the opposite book tail (O(1) pop_last_n + optional partial tail).
    let match_cap = if order_type == OrderType::PostOnly {
        1
    } else {
        max_fills
    };
    let match_spec = MatchSpec {
        taker: &trader_addr,
        limit_price_ticks: price_ticks,
        base_lots,
        max_fills: match_cap,
        order_type,
        stp,
    };
    let summary = match side {
        Side::Bid => match_opposite_asks(asks, &market_addr, program_id, match_spec)?,
        Side::Ask => match_opposite_bids(bids, &market_addr, program_id, match_spec)?,
    };

    let should_post =
        matches!(order_type, OrderType::Limit | OrderType::PostOnly) && summary.remaining_lots > 0;
    let post_lots = if should_post {
        summary.remaining_lots
    } else {
        0
    };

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

    // Phase 3: Insert posted remainder into own book (if Limit/PostOnly with remaining lots).
    let mut next_seq = snap.next_seq;
    let mut active_bids = snap.active_bids;
    let mut active_asks = snap.active_asks;
    let removed_u32 = u32::try_from(summary.full_fills)
        .map_err(|_| ProgramError::from(blubber::Error::from(ErrorKind::ArithmeticOverflow)))?;
    match side {
        Side::Bid => {
            active_asks = active_asks
                .checked_sub(removed_u32)
                .ok_or(ProgramError::from(blubber::Error::from(
                    ErrorKind::ArithmeticOverflow,
                )))?;
        }
        Side::Ask => {
            active_bids = active_bids
                .checked_sub(removed_u32)
                .ok_or(ProgramError::from(blubber::Error::from(
                    ErrorKind::ArithmeticOverflow,
                )))?;
        }
    }

    if post_lots > 0 {
        let seq = next_seq;
        next_seq = seq
            .checked_add(1)
            .ok_or(ProgramError::from(blubber::Error::from(
                ErrorKind::ArithmeticOverflow,
            )))?;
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
            Side::Bid => {
                active_bids =
                    active_bids
                        .checked_add(1)
                        .ok_or(ProgramError::from(blubber::Error::from(
                            ErrorKind::ArithmeticOverflow,
                        )))?;
            }
            Side::Ask => {
                active_asks =
                    active_asks
                        .checked_add(1)
                        .ok_or(ProgramError::from(blubber::Error::from(
                            ErrorKind::ArithmeticOverflow,
                        )))?;
            }
        }
    }

    // Phase 4: Commit updated header counters & totals.
    MarketHeader::with_edit(market, program_id, Funding::Prepaid, |m| {
        m.next_seq_mut().set(next_seq)?;
        m.collected_quote_fees_mut()
            .set(next_totals.collected_quote_fees)?;
        m.total_base_locked_mut()
            .set(next_totals.total_base_locked)?;
        m.total_quote_locked_mut()
            .set(next_totals.total_quote_locked)?;
        m.active_bids_mut().set(active_bids)?;
        m.active_asks_mut().set(active_asks)?;
        Ok(())
    })?;
    Ok(())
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
    let keys = [order_key];
    let (slot, _) = match side {
        Side::Bid => BidsBook::with_edit(book, program_id, Funding::Prepaid, |b| {
            require_belongs_to_market(b.try_market()?, market_addr)?;
            let slot = b
                .orders()
                .try_get(&order_key)?
                .ok_or(ProgramError::from(ClobError::OrderNotFound))?;
            require_authority(slot.maker, expected_maker)?;
            // remove_sorted(&[key]) activates the sparse copy_within fast path (2x faster at N=10k).
            let removed = b.orders_mut().remove_sorted(&keys)?;
            if removed != 1 {
                return Err(ProgramError::from(ClobError::OrderNotFound).into());
            }
            Ok(slot)
        })?,
        Side::Ask => AsksBook::with_edit(book, program_id, Funding::Prepaid, |a| {
            require_belongs_to_market(a.try_market()?, market_addr)?;
            let slot = a
                .orders()
                .try_get(&order_key)?
                .ok_or(ProgramError::from(ClobError::OrderNotFound))?;
            require_authority(slot.maker, expected_maker)?;
            let removed = a.orders_mut().remove_sorted(&keys)?;
            if removed != 1 {
                return Err(ProgramError::from(ClobError::OrderNotFound).into());
            }
            Ok(slot)
        })?,
    };
    Ok(slot)
}

#[inline(never)]
fn ix_cancel_order(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [market, book, seats, trader] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (side_b, rest) = take_u8(payload)?;
    let (order_key, rest) = take_u128(rest)?;
    require_eof(rest)?;
    let side = parse_side(side_b)?;

    let trader_addr = *require_signer(trader)?;
    require_distinct(market, book)?;
    require_distinct(market, seats)?;
    require_distinct(book, seats)?;

    // Cancels stay allowed even while paused so makers can always unlock funds.
    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;

    let slot = remove_single_order_from_book(
        book,
        &market_addr,
        program_id,
        side,
        order_key,
        &trader_addr,
    )?;
    let (price_ticks, _) = logic::decode_order_key(side, order_key);

    Seats::with_edit(seats, program_id, Funding::Prepaid, |s| {
        require_belongs_to_market(s.try_market()?, &market_addr)?;
        let mut entries_mut = s.entries_mut();
        let mut map = entries_mut.fixed_mut()?;
        let mut seat_mut = map
            .get_mut(&trader_addr)?
            .ok_or(ProgramError::from(ClobError::SeatNotFound))?;
        let next = logic::plan_unlock_cancel(
            to_seat_state(seat_mut.try_get()?),
            side,
            slot.base_lots,
            price_ticks,
            snap.params,
        )
        .map_err(map_logic_err)?;
        seat_mut.set(from_seat_state(next))?;
        Ok(())
    })?;

    MarketHeader::with_edit(market, program_id, Funding::Prepaid, |m| {
        match side {
            Side::Bid => {
                let next = snap
                    .active_bids
                    .checked_sub(1)
                    .ok_or(ErrorKind::ArithmeticOverflow)?;
                m.active_bids_mut().set(next)?;
            }
            Side::Ask => {
                let next = snap
                    .active_asks
                    .checked_sub(1)
                    .ok_or(ErrorKind::ArithmeticOverflow)?;
                m.active_asks_mut().set(next)?;
            }
        }
        Ok(())
    })?;
    Ok(())
}

#[inline(never)]
fn read_opposite_best_price(
    opposite_book: &AccountView,
    market_addr: &Address,
    program_id: &Address,
    opposite_side: Side,
) -> Result<Option<u64>, ProgramError> {
    let best = match opposite_side {
        Side::Bid => BidsBook::with_read(opposite_book, program_id, |b| {
            require_belongs_to_market(b.try_market()?, market_addr)?;
            Ok(b.orders()
                .try_iter()
                .next_back()
                .transpose()?
                .map(|(k, _)| logic::decode_bid_key(k).0))
        })?,
        Side::Ask => AsksBook::with_read(opposite_book, program_id, |a| {
            require_belongs_to_market(a.try_market()?, market_addr)?;
            Ok(a.orders()
                .try_iter()
                .next_back()
                .transpose()?
                .map(|(k, _)| logic::decode_ask_key(k).0))
        })?,
    };
    Ok(best)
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
    let opts = EditOptions::new(Funding::TopUp {
        payer,
        system_program,
    })
    .with_headroom(Headroom::EnsureSpare(BOOK_SPARE_BYTES as usize));
    match side {
        Side::Bid => {
            BidsBook::with_edit_options(book, program_id, opts, |b| {
                require_belongs_to_market(b.try_market()?, market_addr)?;
                if !cancel_keys.is_empty() {
                    {
                        let orders_ref = b.orders();
                        for (i, &key) in cancel_keys.iter().enumerate() {
                            let slot = orders_ref
                                .try_get(&key)?
                                .ok_or(ProgramError::from(ClobError::OrderNotFound))?;
                            require_authority(slot.maker, maker)?;
                            let (price_ticks, _) = logic::decode_bid_key(key);
                            cancelled_out[i] = CancelledOrderInfo {
                                price_ticks,
                                base_lots: slot.base_lots,
                            };
                        }
                    }
                    let removed = b.orders_mut().remove_sorted(cancel_keys)?;
                    if removed != cancel_keys.len() {
                        return Err(ProgramError::from(ClobError::OrderNotFound).into());
                    }
                }
                if !new_entries.is_empty() {
                    b.orders_mut().extend_sorted(new_entries)?;
                }
                Ok(())
            })?;
        }
        Side::Ask => {
            AsksBook::with_edit_options(book, program_id, opts, |a| {
                require_belongs_to_market(a.try_market()?, market_addr)?;
                if !cancel_keys.is_empty() {
                    {
                        let orders_ref = a.orders();
                        for (i, &key) in cancel_keys.iter().enumerate() {
                            let slot = orders_ref
                                .try_get(&key)?
                                .ok_or(ProgramError::from(ClobError::OrderNotFound))?;
                            require_authority(slot.maker, maker)?;
                            let (price_ticks, _) = logic::decode_ask_key(key);
                            cancelled_out[i] = CancelledOrderInfo {
                                price_ticks,
                                base_lots: slot.base_lots,
                            };
                        }
                    }
                    let removed = a.orders_mut().remove_sorted(cancel_keys)?;
                    if removed != cancel_keys.len() {
                        return Err(ProgramError::from(ClobError::OrderNotFound).into());
                    }
                }
                if !new_entries.is_empty() {
                    a.orders_mut().extend_sorted(new_entries)?;
                }
                Ok(())
            })?;
        }
    }
    Ok(())
}

#[inline(never)]
fn ix_batch_update(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [market, own_book, opposite_book, seats, trader, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (side_b, rest) = take_u8(payload)?;
    let side = parse_side(side_b)?;
    let (cancel_len_u8, mut rest) = take_u8(rest)?;
    let cancel_len = usize::from(cancel_len_u8);
    if cancel_len > MAX_BATCH_OPS {
        return Err(ClobError::InvalidBatch.into());
    }
    let mut cancel_keys = [0u128; MAX_BATCH_OPS];
    for i in 0..cancel_len {
        let (k, next) = take_u128(rest)?;
        if i > 0 && k <= cancel_keys[i - 1] {
            return Err(ClobError::InvalidBatch.into());
        }
        cancel_keys[i] = k;
        rest = next;
    }
    let (post_len_u8, mut rest) = take_u8(rest)?;
    let post_len = usize::from(post_len_u8);
    if post_len > MAX_BATCH_OPS || (cancel_len == 0 && post_len == 0) {
        return Err(ClobError::InvalidBatch.into());
    }

    let trader_addr = *require_signer(trader)?;
    require_program(system_program, &pinocchio_system::ID)?;
    require_distinct(market, own_book)?;
    require_distinct(market, opposite_book)?;
    require_distinct(market, seats)?;
    require_distinct(own_book, opposite_book)?;
    require_distinct(own_book, seats)?;
    require_distinct(opposite_book, seats)?;

    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;
    if snap.paused {
        return Err(ClobError::Paused.into());
    }
    let opposite_side = match side {
        Side::Bid => Side::Ask,
        Side::Ask => Side::Bid,
    };

    // Parse and validate new PostOnly orders against opposite BBO before mutating anything.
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
        let (price_ticks, r1) = take_u64(rest)?;
        let (base_lots, r2) = take_u64(r1)?;
        let (client_order_id, r3) = take_u64(r2)?;
        rest = r3;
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
        next_seq = seq
            .checked_add(1)
            .ok_or(ProgramError::from(blubber::Error::from(
                ErrorKind::ArithmeticOverflow,
            )))?;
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
    require_eof(rest)?;

    // Sort new_entries strictly ascending by key (insertion sort over <= 16 entries on stack).
    for i in 1..post_len {
        let mut j = i;
        while j > 0 && new_entries[j - 1].0 > new_entries[j].0 {
            new_entries.swap(j - 1, j);
            j -= 1;
        }
    }

    // Phase 1: Batch cancel + batch extend_sorted in a single book open.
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
    Seats::with_edit(seats, program_id, Funding::Prepaid, |s| {
        require_belongs_to_market(s.try_market()?, &market_addr)?;
        let mut entries_mut = s.entries_mut();
        let mut map = entries_mut.fixed_mut()?;
        let mut seat_mut = map
            .get_mut(&trader_addr)?
            .ok_or(ProgramError::from(ClobError::SeatNotFound))?;
        let mut seat = to_seat_state(seat_mut.try_get()?);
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
        seat_mut.set(from_seat_state(seat))?;
        Ok(())
    })?;

    // Phase 3: Update header sequence and active order count.
    let cancel_u32 = u32::try_from(cancel_len)
        .map_err(|_| ProgramError::from(blubber::Error::from(ErrorKind::ArithmeticOverflow)))?;
    let post_u32 = u32::try_from(post_len)
        .map_err(|_| ProgramError::from(blubber::Error::from(ErrorKind::ArithmeticOverflow)))?;
    MarketHeader::with_edit(market, program_id, Funding::Prepaid, |m| {
        m.next_seq_mut().set(next_seq)?;
        match side {
            Side::Bid => {
                let next = snap
                    .active_bids
                    .checked_sub(cancel_u32)
                    .and_then(|v| v.checked_add(post_u32))
                    .ok_or(ErrorKind::ArithmeticOverflow)?;
                m.active_bids_mut().set(next)?;
            }
            Side::Ask => {
                let next = snap
                    .active_asks
                    .checked_sub(cancel_u32)
                    .and_then(|v| v.checked_add(post_u32))
                    .ok_or(ErrorKind::ArithmeticOverflow)?;
                m.active_asks_mut().set(next)?;
            }
        }
        Ok(())
    })?;
    Ok(())
}

#[inline(never)]
fn settle_wallet_swap_seats(
    seats: &mut AccountView,
    market_addr: &Address,
    program_id: &Address,
    taker_side: Side,
    summary: &MatchSummary,
    params: MarketParams,
    mut totals: MarketTotals,
) -> Result<(MarketTotals, u64, u64), ProgramError> {
    let mut total_taker_in = 0u64;
    let mut total_taker_out = 0u64;

    Seats::with_edit(seats, program_id, Funding::Prepaid, |s| {
        require_belongs_to_market(s.try_market()?, market_addr)?;
        let mut entries_mut = s.entries_mut();
        let mut map = entries_mut.fixed_mut()?;
        for fill in &summary.fills[..summary.fill_count] {
            let mut m_mut = map
                .get_mut(&fill.maker)?
                .ok_or(ProgramError::from(ClobError::SeatNotFound))?;
            let step = logic::plan_wallet_swap_fill(
                to_seat_state(m_mut.try_get()?),
                totals,
                taker_side,
                fill.fill_lots,
                fill.price_ticks,
                fill.maker_fully_filled,
                params,
            )
            .map_err(map_logic_err)?;
            m_mut.set(from_seat_state(step.next_maker))?;
            totals = step.next_totals;
            total_taker_in = total_taker_in
                .checked_add(step.taker_in_atoms)
                .ok_or(ErrorKind::ArithmeticOverflow)?;
            total_taker_out = total_taker_out
                .checked_add(step.taker_out_atoms)
                .ok_or(ErrorKind::ArithmeticOverflow)?;
        }
        Ok(())
    })?;
    Ok((totals, total_taker_in, total_taker_out))
}

#[inline(never)]
fn ix_swap(program_id: &Address, accounts: &mut [AccountView], payload: &[u8]) -> ProgramResult {
    let [market, opposite_book, seats, taker, taker_base_ata, taker_quote_ata, base_vault, quote_vault, token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (side_b, rest) = take_u8(payload)?;
    let (limit_price_ticks, rest) = take_u64(rest)?;
    let (base_lots, rest) = take_u64(rest)?;
    let (min_out_atoms, rest) = take_u64(rest)?;
    let (max_fills_u8, rest) = take_u8(rest)?;
    require_eof(rest)?;

    let taker_side = parse_side(side_b)?;
    if base_lots == 0 {
        return Err(ClobError::ZeroAmount.into());
    }
    if limit_price_ticks == 0 {
        return Err(ClobError::ZeroPrice.into());
    }
    let max_fills = usize::from(max_fills_u8).min(MAX_FILLS_PER_IX);
    if max_fills == 0 {
        return Err(ClobError::ZeroAmount.into());
    }

    let taker_addr = *require_signer(taker)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_distinct(market, opposite_book)?;
    require_distinct(market, seats)?;
    require_distinct(opposite_book, seats)?;
    require_distinct(base_vault, quote_vault)?;
    require_distinct(taker_base_ata, base_vault)?;
    require_distinct(taker_quote_ata, quote_vault)?;

    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;
    if snap.paused {
        return Err(ClobError::Paused.into());
    }

    let _ = require_spl_token_account(taker_base_ata, &snap.base_mint, &taker_addr)?;
    let _ = require_spl_token_account(taker_quote_ata, &snap.quote_mint, &taker_addr)?;
    let base_vault_bal =
        require_stored_vault(base_vault, &snap.base_vault, &snap.base_mint, &market_addr)?;
    let quote_vault_bal = require_stored_vault(
        quote_vault,
        &snap.quote_vault,
        &snap.quote_mint,
        &market_addr,
    )?;

    // Wallet swaps always abort on self-trade against the taker's own resting orders.
    let swap_spec = MatchSpec {
        taker: &taker_addr,
        limit_price_ticks,
        base_lots,
        max_fills,
        order_type: OrderType::ImmediateOrCancel,
        stp: SelfTradeBehavior::Abort,
    };
    let summary = match taker_side {
        Side::Bid => match_opposite_asks(opposite_book, &market_addr, program_id, swap_spec)?,
        Side::Ask => match_opposite_bids(opposite_book, &market_addr, program_id, swap_spec)?,
    };

    if summary.fill_count == 0 {
        return Err(ClobError::SlippageExceeded.into());
    }

    let (next_totals, taker_in, taker_out) = settle_wallet_swap_seats(
        seats,
        &market_addr,
        program_id,
        taker_side,
        &summary,
        snap.params,
        snap.totals,
    )?;
    if taker_out < min_out_atoms {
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

    let removed_u32 = u32::try_from(summary.full_fills)
        .map_err(|_| ProgramError::from(blubber::Error::from(ErrorKind::ArithmeticOverflow)))?;
    MarketHeader::with_edit(market, program_id, Funding::Prepaid, |m| {
        m.collected_quote_fees_mut()
            .set(next_totals.collected_quote_fees)?;
        m.total_base_locked_mut()
            .set(next_totals.total_base_locked)?;
        m.total_quote_locked_mut()
            .set(next_totals.total_quote_locked)?;
        match taker_side {
            Side::Bid => {
                let next = snap
                    .active_asks
                    .checked_sub(removed_u32)
                    .ok_or(ErrorKind::ArithmeticOverflow)?;
                m.active_asks_mut().set(next)?;
            }
            Side::Ask => {
                let next = snap
                    .active_bids
                    .checked_sub(removed_u32)
                    .ok_or(ErrorKind::ArithmeticOverflow)?;
                m.active_bids_mut().set(next)?;
            }
        }
        Ok(())
    })?;

    let bump_slice = [snap.bump];
    let seeds = [
        Seed::from(MARKET_SEED),
        Seed::from(snap.base_mint.as_ref()),
        Seed::from(snap.quote_mint.as_ref()),
        Seed::from(&bump_slice),
    ];
    let signer = Signer::from(&seeds);
    match taker_side {
        Side::Bid => {
            if taker_in > 0 {
                SplTransfer::new(taker_quote_ata, quote_vault, taker, taker_in).invoke()?;
            }
            if taker_out > 0 {
                SplTransfer::new(base_vault, taker_base_ata, market, taker_out)
                    .invoke_signed(&[signer])?;
            }
        }
        Side::Ask => {
            if taker_in > 0 {
                SplTransfer::new(taker_base_ata, base_vault, taker, taker_in).invoke()?;
            }
            if taker_out > 0 {
                SplTransfer::new(quote_vault, taker_quote_ata, market, taker_out)
                    .invoke_signed(&[signer])?;
            }
        }
    }
    MarketHeader::with_read_checked(market, program_id, |_| Ok(()))?;
    Ok(())
}

#[inline(never)]
fn ix_reclaim_rent(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [market, target, authority, recipient] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (target_kind, rest) = take_u8(payload)?;
    let (force, rest) = take_bool(rest)?;
    require_eof(rest)?;

    let authority_addr = *require_signer(authority)?;
    require_distinct(market, target)?;
    require_distinct(target, recipient)?;

    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;
    require_authority(snap.authority, &authority_addr)?;

    let physical_len = target.data_len();
    match target_kind {
        0 => {
            BidsBook::with_edit_options(
                target,
                program_id,
                EditOptions::new(Funding::Prepaid).with_refund(recipient),
                |b| {
                    require_belongs_to_market(b.try_market()?, &market_addr)?;
                    let used = b.used_len() as usize;
                    if !force && !logic::should_reclaim_rent(physical_len, used) {
                        return Err(ProgramError::from(ClobError::BelowReclaimThreshold).into());
                    }
                    b.shrink_to_fit()?;
                    Ok(())
                },
            )?;
        }
        1 => {
            AsksBook::with_edit_options(
                target,
                program_id,
                EditOptions::new(Funding::Prepaid).with_refund(recipient),
                |a| {
                    require_belongs_to_market(a.try_market()?, &market_addr)?;
                    let used = a.used_len() as usize;
                    if !force && !logic::should_reclaim_rent(physical_len, used) {
                        return Err(ProgramError::from(ClobError::BelowReclaimThreshold).into());
                    }
                    a.shrink_to_fit()?;
                    Ok(())
                },
            )?;
        }
        2 => {
            Seats::with_edit_options(
                target,
                program_id,
                EditOptions::new(Funding::Prepaid).with_refund(recipient),
                |s| {
                    require_belongs_to_market(s.try_market()?, &market_addr)?;
                    let used = s.used_len() as usize;
                    if !force && !logic::should_reclaim_rent(physical_len, used) {
                        return Err(ProgramError::from(ClobError::BelowReclaimThreshold).into());
                    }
                    s.shrink_to_fit()?;
                    Ok(())
                },
            )?;
        }
        _ => return Err(ProgramError::InvalidInstructionData),
    }
    Ok(())
}

#[inline(never)]
fn ix_close_seat(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [market, seats, trader] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    require_eof(payload)?;
    let trader_addr = *require_signer(trader)?;
    require_distinct(market, seats)?;

    // Closing an empty seat stays allowed even while paused.
    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;

    let keys = [trader_addr];
    Seats::with_edit(seats, program_id, Funding::Prepaid, |s| {
        require_belongs_to_market(s.try_market()?, &market_addr)?;
        let cur = s
            .entries()
            .try_get(&trader_addr)?
            .ok_or(ProgramError::from(ClobError::SeatNotFound))?;
        logic::check_seat_closeable(to_seat_state(cur)).map_err(map_logic_err)?;
        let removed = s.entries_mut().remove_sorted(&keys)?;
        if removed != 1 {
            return Err(ProgramError::from(ClobError::SeatNotFound).into());
        }
        Ok(())
    })?;

    MarketHeader::with_edit(market, program_id, Funding::Prepaid, |m| {
        let next = snap
            .active_seats
            .checked_sub(1)
            .ok_or(ErrorKind::ArithmeticOverflow)?;
        m.active_seats_mut().set(next)?;
        Ok(())
    })?;
    Ok(())
}

#[inline(never)]
fn ix_withdraw_fees(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [market, authority, quote_vault, fee_destination_ata, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (amount, rest) = take_u64(payload)?;
    require_eof(rest)?;
    if amount == 0 {
        return Err(ClobError::ZeroAmount.into());
    }

    let authority_addr = *require_signer(authority)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_distinct(quote_vault, fee_destination_ata)?;

    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;
    require_authority(snap.authority, &authority_addr)?;
    if amount > snap.totals.collected_quote_fees {
        return Err(ClobError::InsufficientFunds.into());
    }

    let vault_bal = require_stored_vault(
        quote_vault,
        &snap.quote_vault,
        &snap.quote_mint,
        &market_addr,
    )?;
    if vault_bal < amount {
        return Err(ProgramError::InsufficientFunds);
    }
    let _ = require_spl_token_account(fee_destination_ata, &snap.quote_mint, &authority_addr)?;

    let next_fees = snap.totals.collected_quote_fees - amount;
    MarketHeader::with_edit(market, program_id, Funding::Prepaid, |m| {
        m.collected_quote_fees_mut().set(next_fees)?;
        Ok(())
    })?;

    let bump_slice = [snap.bump];
    let seeds = [
        Seed::from(MARKET_SEED),
        Seed::from(snap.base_mint.as_ref()),
        Seed::from(snap.quote_mint.as_ref()),
        Seed::from(&bump_slice),
    ];
    let signer = Signer::from(&seeds);
    SplTransfer::new(quote_vault, fee_destination_ata, market, amount).invoke_signed(&[signer])?;
    MarketHeader::with_read_checked(market, program_id, |_| Ok(()))?;
    Ok(())
}

#[inline(never)]
fn ix_set_paused(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [market, authority] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (paused, rest) = take_bool(payload)?;
    require_eof(rest)?;

    let authority_addr = *require_signer(authority)?;
    let snap = load_market_snapshot(market, program_id)?;
    require_authority(snap.authority, &authority_addr)?;

    MarketHeader::with_edit(market, program_id, Funding::Prepaid, |m| {
        m.paused_mut().set(paused)?;
        Ok(())
    })?;
    Ok(())
}

#[inline(never)]
fn ix_close_market(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [market, bids, asks, seats, authority, recipient] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    require_eof(payload)?;

    let authority_addr = *require_signer(authority)?;
    require_distinct(market, bids)?;
    require_distinct(market, asks)?;
    require_distinct(market, seats)?;
    require_distinct(bids, asks)?;
    require_distinct(bids, seats)?;
    require_distinct(asks, seats)?;
    require_distinct(market, recipient)?;
    require_distinct(bids, recipient)?;
    require_distinct(asks, recipient)?;
    require_distinct(seats, recipient)?;

    let market_addr = *market.address();
    let snap = load_market_snapshot(market, program_id)?;
    require_authority(snap.authority, &authority_addr)?;
    if snap.active_bids != 0
        || snap.active_asks != 0
        || snap.active_seats != 0
        || snap.totals.collected_quote_fees != 0
        || snap.totals.total_base_locked != 0
        || snap.totals.total_quote_locked != 0
    {
        return Err(ClobError::MarketNotEmpty.into());
    }

    BidsBook::with_read(bids, program_id, |b| {
        require_belongs_to_market(b.try_market()?, &market_addr)?;
        if !b.orders().try_is_empty()? {
            return Err(ProgramError::from(ClobError::MarketNotEmpty).into());
        }
        Ok(())
    })?;
    AsksBook::with_read(asks, program_id, |a| {
        require_belongs_to_market(a.try_market()?, &market_addr)?;
        if !a.orders().try_is_empty()? {
            return Err(ProgramError::from(ClobError::MarketNotEmpty).into());
        }
        Ok(())
    })?;
    Seats::with_read(seats, program_id, |s| {
        require_belongs_to_market(s.try_market()?, &market_addr)?;
        if !s.entries().try_is_empty()? {
            return Err(ProgramError::from(ClobError::MarketNotEmpty).into());
        }
        Ok(())
    })?;

    BidsBook::close(bids, program_id, recipient)?;
    AsksBook::close(asks, program_id, recipient)?;
    Seats::close(seats, program_id, recipient)?;
    MarketHeader::close(market, program_id, recipient)?;
    Ok(())
}
