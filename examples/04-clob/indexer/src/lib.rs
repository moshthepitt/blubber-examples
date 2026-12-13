//! Off-chain Rust indexer decoder for `04-clob` (Carbon / Yellowstone Vixen pattern).
//!
//! Matches raw Solana account bytes against each schema's 8-byte
//! `DISCRIMINATOR` and decodes them with Blubber's typed readers.

#![forbid(unsafe_code)]

use blubber::{Address, MapRef};
use blubber_example_clob::{logic, AsksBook, BidsBook, MarketHeader, OrderSlot, Seats};

/// Best resting price level (price in ticks and size in base lots) at top of book.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopOfBook {
    pub price_ticks: u64,
    pub base_lots: u64,
}

/// Decoded account emitted by the CLOB indexer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexedAccount {
    MarketHeader {
        authority: Address,
        base_mint: Address,
        quote_mint: Address,
        base_vault: Address,
        quote_vault: Address,
        paused: bool,
        closing: bool,
        taker_fee_bps: u16,
        base_lot_size: u64,
        quote_lot_size: u64,
        tick_size: u64,
        next_seq: u64,
        collected_quote_fees: u64,
        total_base_locked: u64,
        total_quote_locked: u64,
        active_bids: u32,
        active_asks: u32,
        active_seats: u32,
        label: String,
    },
    BidsBook {
        market: Address,
        order_count: u32,
        best_bid: Option<TopOfBook>,
    },
    AsksBook {
        market: Address,
        order_count: u32,
        best_ask: Option<TopOfBook>,
    },
    Seats {
        market: Address,
        seat_count: u32,
    },
}

/// Fixed-prefix market snapshot decoded from a truncated `dataSlice` buffer
/// without walking the trailing variable-width `label`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarketFixedPrefixSnapshot {
    pub authority: Address,
    pub base_mint: Address,
    pub quote_mint: Address,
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
}

/// Decode only the fixed prefix of a `MarketHeader` account (works on both full
/// account buffers and RPC `dataSlice(0, MarketHeader::FIXED_PREFIX_LEN)` payloads).
pub fn decode_market_fixed_prefix(
    data: &[u8],
) -> Result<Option<MarketFixedPrefixSnapshot>, blubber::Error> {
    if data.get(..8) != Some(MarketHeader::DISCRIMINATOR.as_slice()) {
        return Ok(None);
    }
    let prefix = MarketHeader::load_fixed_prefix(data)?;
    Ok(Some(MarketFixedPrefixSnapshot {
        authority: prefix.try_authority()?,
        base_mint: prefix.try_base_mint()?,
        quote_mint: prefix.try_quote_mint()?,
        paused: prefix.try_paused()?,
        closing: prefix.try_closing()?,
        taker_fee_bps: prefix.try_taker_fee_bps()?,
        base_lot_size: prefix.try_base_lot_size()?,
        quote_lot_size: prefix.try_quote_lot_size()?,
        tick_size: prefix.try_tick_size()?,
        next_seq: prefix.try_next_seq()?,
        collected_quote_fees: prefix.try_collected_quote_fees()?,
        total_base_locked: prefix.try_total_base_locked()?,
        total_quote_locked: prefix.try_total_quote_locked()?,
        active_bids: prefix.try_active_bids()?,
        active_asks: prefix.try_active_asks()?,
        active_seats: prefix.try_active_seats()?,
    }))
}

/// Decode the O(1) top-of-book entry from the tail of a `BidsBook` or `AsksBook` map.
fn decode_top_of_book(
    side: logic::Side,
    orders: MapRef<'_, u128, OrderSlot>,
) -> Result<Option<TopOfBook>, blubber::Error> {
    Ok(orders.try_last_key_value()?.map(|(key, slot)| {
        let (price_ticks, _) = logic::decode_order_key(side, key);
        TopOfBook {
            price_ticks,
            base_lots: slot.base_lots,
        }
    }))
}

/// Decode raw account bytes from Yellowstone gRPC, Carbon or Vixen by matching
/// the 8-byte Blubber discriminator across all four CLOB account schemas.
pub fn decode_clob_account(data: &[u8]) -> Result<Option<IndexedAccount>, blubber::Error> {
    let Some(disc) = data.get(..8) else {
        return Ok(None);
    };
    if disc == MarketHeader::DISCRIMINATOR {
        let m = MarketHeader::load(data)?;
        return Ok(Some(IndexedAccount::MarketHeader {
            authority: m.try_authority()?,
            base_mint: m.try_base_mint()?,
            quote_mint: m.try_quote_mint()?,
            base_vault: m.try_base_vault()?,
            quote_vault: m.try_quote_vault()?,
            paused: m.try_paused()?,
            closing: m.try_closing()?,
            taker_fee_bps: m.try_taker_fee_bps()?,
            base_lot_size: m.try_base_lot_size()?,
            quote_lot_size: m.try_quote_lot_size()?,
            tick_size: m.try_tick_size()?,
            next_seq: m.try_next_seq()?,
            collected_quote_fees: m.try_collected_quote_fees()?,
            total_base_locked: m.try_total_base_locked()?,
            total_quote_locked: m.try_total_quote_locked()?,
            active_bids: m.try_active_bids()?,
            active_asks: m.try_active_asks()?,
            active_seats: m.try_active_seats()?,
            label: m.try_label()?.to_owned(),
        }));
    }
    if disc == BidsBook::DISCRIMINATOR {
        let b = BidsBook::load(data)?;
        let orders = b.orders();
        let best_bid = decode_top_of_book(logic::Side::Bid, orders)?;
        return Ok(Some(IndexedAccount::BidsBook {
            market: b.try_market()?,
            order_count: u32::try_from(orders.try_len()?).unwrap_or(u32::MAX),
            best_bid,
        }));
    }
    if disc == AsksBook::DISCRIMINATOR {
        let a = AsksBook::load(data)?;
        let orders = a.orders();
        let best_ask = decode_top_of_book(logic::Side::Ask, orders)?;
        return Ok(Some(IndexedAccount::AsksBook {
            market: a.try_market()?,
            order_count: u32::try_from(orders.try_len()?).unwrap_or(u32::MAX),
            best_ask,
        }));
    }
    if disc == Seats::DISCRIMINATOR {
        let s = Seats::load(data)?;
        return Ok(Some(IndexedAccount::Seats {
            market: s.try_market()?,
            seat_count: u32::try_from(s.entries().try_len()?).unwrap_or(u32::MAX),
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use blubber::SliceStore;
    use blubber_example_clob::{
        AsksBookInit, BidsBookInit, MarketHeaderInit, OrderSlot, SeatBalance, SeatsInit,
    };

    #[test]
    fn decodes_all_four_accounts_fixed_prefix_and_unknown() {
        let authority = Address::new_from_array([1; 32]);
        let base_mint = Address::new_from_array([2; 32]);
        let quote_mint = Address::new_from_array([3; 32]);
        let base_vault = Address::new_from_array([4; 32]);
        let quote_vault = Address::new_from_array([5; 32]);
        let market = Address::new_from_array([6; 32]);
        let alice = Address::new_from_array([7; 32]);
        let bob = Address::new_from_array([8; 32]);

        // 1. MarketHeader + fixed-prefix dataSlice.
        let mut header_buf = vec![0u8; 512];
        let mut store = SliceStore::new(&mut header_buf);
        let h = MarketHeader::initialize(
            &mut store,
            MarketHeaderInit {
                authority,
                base_mint,
                quote_mint,
                base_vault,
                quote_vault,
                bump: 255,
                bids_bump: 254,
                asks_bump: 253,
                seats_bump: 252,
                base_vault_bump: 251,
                quote_vault_bump: 250,
                paused: false,
                closing: false,
                taker_fee_bps: 10,
                base_lot_size: 1_000,
                quote_lot_size: 100,
                tick_size: 1,
                next_seq: 42,
                collected_quote_fees: 750,
                total_base_locked: 10_000,
                total_quote_locked: 500_000,
                active_bids: 2,
                active_asks: 2,
                active_seats: 2,
                label: "SOL/USDC",
            },
        )
        .unwrap();
        let h_len = h.commit().unwrap().used_len as usize;

        assert_eq!(
            decode_clob_account(&header_buf[..h_len]).unwrap(),
            Some(IndexedAccount::MarketHeader {
                authority,
                base_mint,
                quote_mint,
                base_vault,
                quote_vault,
                paused: false,
                closing: false,
                taker_fee_bps: 10,
                base_lot_size: 1_000,
                quote_lot_size: 100,
                tick_size: 1,
                next_seq: 42,
                collected_quote_fees: 750,
                total_base_locked: 10_000,
                total_quote_locked: 500_000,
                active_bids: 2,
                active_asks: 2,
                active_seats: 2,
                label: "SOL/USDC".to_owned(),
            })
        );

        let sliced = &header_buf[..MarketHeader::FIXED_PREFIX_LEN as usize];
        assert_eq!(
            decode_market_fixed_prefix(sliced).unwrap(),
            Some(MarketFixedPrefixSnapshot {
                authority,
                base_mint,
                quote_mint,
                paused: false,
                closing: false,
                taker_fee_bps: 10,
                base_lot_size: 1_000,
                quote_lot_size: 100,
                tick_size: 1,
                next_seq: 42,
                collected_quote_fees: 750,
                total_base_locked: 10_000,
                total_quote_locked: 500_000,
                active_bids: 2,
                active_asks: 2,
                active_seats: 2,
            })
        );
        assert_eq!(decode_market_fixed_prefix(&[0xaa; 32]).unwrap(), None);

        // 2. BidsBook: highest price, earliest sequence sits at tail.
        let mut bids_buf = vec![0u8; 1024];
        let mut store = SliceStore::new(&mut bids_buf);
        let bids = BidsBook::initialize(
            &mut store,
            BidsBookInit {
                market,
                bump: 254,
                orders: &[],
            },
        )
        .unwrap();
        // Empty book returns best_bid = None.
        let empty_bids_len = bids.commit().unwrap().used_len as usize;
        assert_eq!(
            decode_clob_account(&bids_buf[..empty_bids_len]).unwrap(),
            Some(IndexedAccount::BidsBook {
                market,
                order_count: 0,
                best_bid: None,
            })
        );

        let mut bids_buf = vec![0u8; 1024];
        let mut store = SliceStore::new(&mut bids_buf);
        let mut bids = BidsBook::initialize(
            &mut store,
            BidsBookInit {
                market,
                bump: 254,
                orders: &[],
            },
        )
        .unwrap();
        bids.orders_mut()
            .insert(
                logic::encode_bid_key(100, 1),
                OrderSlot {
                    maker: alice,
                    base_lots: 5,
                    client_order_id: 1,
                },
            )
            .unwrap();
        bids.orders_mut()
            .insert(
                logic::encode_bid_key(105, 3),
                OrderSlot {
                    maker: bob,
                    base_lots: 9,
                    client_order_id: 2,
                },
            )
            .unwrap();
        // Earlier seq at same best price (105, seq 2) beats (105, seq 3).
        bids.orders_mut()
            .insert(
                logic::encode_bid_key(105, 2),
                OrderSlot {
                    maker: alice,
                    base_lots: 12,
                    client_order_id: 3,
                },
            )
            .unwrap();
        let bids_len = bids.commit().unwrap().used_len as usize;
        assert_eq!(
            decode_clob_account(&bids_buf[..bids_len]).unwrap(),
            Some(IndexedAccount::BidsBook {
                market,
                order_count: 3,
                best_bid: Some(TopOfBook {
                    price_ticks: 105,
                    base_lots: 12,
                }),
            })
        );

        // 3. AsksBook: lowest price, earliest sequence sits at tail.
        let mut asks_buf = vec![0u8; 1024];
        let mut store = SliceStore::new(&mut asks_buf);
        let mut asks = AsksBook::initialize(
            &mut store,
            AsksBookInit {
                market,
                bump: 253,
                orders: &[],
            },
        )
        .unwrap();
        asks.orders_mut()
            .insert(
                logic::encode_ask_key(112, 1),
                OrderSlot {
                    maker: bob,
                    base_lots: 8,
                    client_order_id: 10,
                },
            )
            .unwrap();
        asks.orders_mut()
            .insert(
                logic::encode_ask_key(108, 5),
                OrderSlot {
                    maker: bob,
                    base_lots: 4,
                    client_order_id: 11,
                },
            )
            .unwrap();
        // Earlier seq at same lowest price (108, seq 4) beats (108, seq 5).
        asks.orders_mut()
            .insert(
                logic::encode_ask_key(108, 4),
                OrderSlot {
                    maker: alice,
                    base_lots: 7,
                    client_order_id: 12,
                },
            )
            .unwrap();
        let asks_len = asks.commit().unwrap().used_len as usize;
        assert_eq!(
            decode_clob_account(&asks_buf[..asks_len]).unwrap(),
            Some(IndexedAccount::AsksBook {
                market,
                order_count: 3,
                best_ask: Some(TopOfBook {
                    price_ticks: 108,
                    base_lots: 7,
                }),
            })
        );

        // 4. Seats.
        let mut seats_buf = vec![0u8; 1024];
        let mut store = SliceStore::new(&mut seats_buf);
        let mut seats = Seats::initialize(
            &mut store,
            SeatsInit {
                market,
                bump: 252,
                entries: &[],
            },
        )
        .unwrap();
        let zero = SeatBalance {
            base_free: 10,
            base_locked: 0,
            quote_free: 20,
            quote_locked: 0,
            open_orders: 0,
        };
        seats.entries_mut().insert(alice, zero).unwrap();
        seats.entries_mut().insert(bob, zero).unwrap();
        let seats_len = seats.commit().unwrap().used_len as usize;
        assert_eq!(
            decode_clob_account(&seats_buf[..seats_len]).unwrap(),
            Some(IndexedAccount::Seats {
                market,
                seat_count: 2,
            })
        );

        // 5. Unknown discriminator and truncated (<8 bytes) slice return Ok(None).
        assert_eq!(decode_clob_account(&[0xaa; 32]).unwrap(), None);
        assert_eq!(decode_clob_account(&[0xaa; 4]).unwrap(), None);
    }
}
