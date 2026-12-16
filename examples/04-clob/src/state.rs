//! On-chain account schemas for `04-clob`.
//!
//! Architecture: Pure Option A on Blubber v0.4.1 - four static PDAs:
//! - [`MarketHeader`]: market config, vault addresses, sequence counter, totals and label.
//! - [`BidsBook`]: sole-variable-field `Map<u128, OrderSlot>` with best bid at the tail.
//! - [`AsksBook`]: sole-variable-field `Map<u128, OrderSlot>` with best ask at the tail.
//! - [`Seats`]: sole-variable-field `Map<Address, SeatBalance>` with in-place `FixedMapMut`.
//!
//! Keeping each collection as the sole variable field of its account activates
//! Blubber v0.4.1's `Offset::Tail` fast paths (`try_fixed_tail_map_upsert`,
//! `try_fixed_tail_map_pop_n`, `try_fixed_tail_map_extend_sorted` and
//! `try_fixed_tail_map_remove_sorted`) using `sol_memmove_` (4.1 CU/KiB) with
//! zero pointers, zero heap allocator and zero unsafe code.

use blubber::{Address, Map, Str};

/// Fixed 48-byte resting order value (64-byte entry stride with its 16-byte `u128` key).
#[derive(blubber::Fixed, Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrderSlot {
    pub maker: Address,
    pub base_lots: u64,
    pub client_order_id: u64,
}

/// Fixed 40-byte per-trader balance entry inside [`Seats`].
#[derive(blubber::Fixed, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeatBalance {
    pub base_free: u64,
    pub base_locked: u64,
    pub quote_free: u64,
    pub quote_locked: u64,
    pub open_orders: u64,
}

/// Market configuration, SPL vault pointers, monotonic sequence counter and
/// accounting totals. Fixed fields sit at the front so off-chain indexers can
/// stream live state via `MarketHeader::load_fixed_prefix` / RPC `dataSlice`.
#[blubber::schema(account)]
pub struct MarketHeader {
    pub authority: Address,
    pub base_mint: Address,
    pub quote_mint: Address,
    pub base_vault: Address,
    pub quote_vault: Address,
    pub bump: u8,
    pub bids_bump: u8,
    pub asks_bump: u8,
    pub seats_bump: u8,
    pub base_vault_bump: u8,
    pub quote_vault_bump: u8,
    pub paused: bool,
    pub closing: bool,
    pub taker_fee_bps: u16,
    pub base_lot_size: u64,
    pub quote_lot_size: u64,
    pub tick_size: u64,
    pub next_seq: u64,
    pub collected_quote_fees: u64,
    pub total_base_locked: u64,
    pub total_quote_locked: u64,
    pub active_bids: u32,
    pub active_asks: u32,
    pub active_seats: u32,
    pub label: Str,
}

/// Resting bid book PDA (`[b"bids", market]`).
///
/// Key layout: `((price_ticks as u128) << 64) | ((u64::MAX - seq) as u128)`.
/// Best bid (highest price, earliest sequence) always sits at the tail.
#[blubber::schema(account)]
pub struct BidsBook {
    pub market: Address,
    pub bump: u8,
    pub orders: Map<u128, OrderSlot>,
}

/// Resting ask book PDA (`[b"asks", market]`).
///
/// Key layout: `(((u64::MAX - price_ticks) as u128) << 64) | ((u64::MAX - seq) as u128)`.
/// Best ask (lowest price, earliest sequence) always sits at the tail.
#[blubber::schema(account)]
pub struct AsksBook {
    pub market: Address,
    pub bump: u8,
    pub orders: Map<u128, OrderSlot>,
}

/// Trader balance sheet PDA (`[b"seats", market]`).
///
/// Maps each trader's `Address` to their free and locked base/quote balances.
#[blubber::schema(account)]
pub struct Seats {
    pub market: Address,
    pub bump: u8,
    pub entries: Map<Address, SeatBalance>,
}
