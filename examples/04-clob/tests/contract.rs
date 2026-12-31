//! Host-only TS schema contract checks, account roundtrips, and stateful
//! `proptest` conservation properties for `04-clob`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use blubber::{Address, Schema};
use blubber_example_clob::logic::{
    self, LogicError, MarketParams, MarketTotals, SeatState, Side, BPS_DENOM,
    MAX_OPEN_ORDERS_PER_SEAT, MAX_TAKER_FEE_BPS,
};
use blubber_example_clob::{
    AsksBook, AsksBookInit, BidsBook, BidsBookInit, MarketHeader, MarketHeaderInit, OrderSlot,
    SeatBalance, Seats, SeatsInit,
};
use proptest::prelude::*;

#[test]
fn generated_ts_matches_rustc_contracts() {
    let ts = include_str!("../ts/schema.ts");
    let json = blubber::export_schema_json(&[
        MarketHeader::EXPORT,
        BidsBook::EXPORT,
        AsksBook::EXPORT,
        Seats::EXPORT,
    ])
    .expect("export schema IR");
    let doc = blubber_codegen::load_schema_json(&json).expect("load schema IR");
    let expected = blubber_codegen::emit_typescript(
        &doc,
        &blubber_codegen::TsEmitOptions {
            emit_kit_helpers: true,
            program_id: None,
        },
    );
    assert_eq!(ts, expected, "CLOB TS contract drifted from rustc");
}

#[test]
fn host_slice_store_roundtrip_all_four_accounts_and_fixed_prefix() {
    let authority = Address::new_from_array([0x11; 32]);
    let base_mint = Address::new_from_array([0x12; 32]);
    let quote_mint = Address::new_from_array([0x13; 32]);
    let base_vault = Address::new_from_array([0x14; 32]);
    let quote_vault = Address::new_from_array([0x15; 32]);
    let market = Address::new_from_array([0x16; 32]);
    let alice = Address::new_from_array([0x17; 32]);
    let bob = Address::new_from_array([0x18; 32]);

    // 1. MarketHeader + load_fixed_prefix on truncated dataSlice.
    let mut header_buf = vec![0u8; 512];
    let header_len = MarketHeader::init(
        &mut header_buf,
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
            paused: true,
            closing: false,
            taker_fee_bps: 25,
            base_lot_size: 1_000,
            quote_lot_size: 10,
            tick_size: 5,
            next_seq: 99,
            collected_quote_fees: 1_234,
            total_base_locked: 50_000,
            total_quote_locked: 900_000,
            active_bids: 1,
            active_asks: 1,
            active_seats: 2,
            label: "SOL/USDC-PERP",
        },
    )
    .unwrap() as usize;

    MarketHeader::verify(&header_buf[..header_len]).unwrap();
    let view = MarketHeader::open(&header_buf[..header_len]).unwrap();
    assert_eq!(view.authority(), authority);
    assert_eq!(view.base_mint(), base_mint);
    assert_eq!(view.quote_mint(), quote_mint);
    assert_eq!(view.base_vault(), base_vault);
    assert_eq!(view.quote_vault(), quote_vault);
    assert!(view.paused().unwrap());
    assert!(!view.closing().unwrap());
    assert_eq!(view.taker_fee_bps(), 25);
    assert_eq!(view.base_lot_size(), 1_000);
    assert_eq!(view.quote_lot_size(), 10);
    assert_eq!(view.tick_size(), 5);
    assert_eq!(view.next_seq(), 99);
    assert_eq!(view.collected_quote_fees(), 1_234);
    assert_eq!(view.total_base_locked(), 50_000);
    assert_eq!(view.total_quote_locked(), 900_000);
    assert_eq!(view.active_bids(), 1);
    assert_eq!(view.active_asks(), 1);
    assert_eq!(view.active_seats(), 2);
    assert_eq!(view.label().unwrap(), "SOL/USDC-PERP");

    let prefix = <MarketHeader as Schema>::open_ref(
        &header_buf[16..16 + MarketHeader::FIXED_PREFIX_LEN],
        16,
    )
    .unwrap();
    assert_eq!(prefix.authority(), authority);
    assert_eq!(prefix.base_mint(), base_mint);
    assert_eq!(prefix.quote_mint(), quote_mint);
    assert!(prefix.paused().unwrap());
    assert!(!prefix.closing().unwrap());
    assert_eq!(prefix.taker_fee_bps(), 25);
    assert_eq!(prefix.next_seq(), 99);
    assert_eq!(prefix.collected_quote_fees(), 1_234);
    assert_eq!(prefix.total_base_locked(), 50_000);
    assert_eq!(prefix.total_quote_locked(), 900_000);
    assert_eq!(prefix.active_bids(), 1);
    assert_eq!(prefix.active_asks(), 1);
    assert_eq!(prefix.active_seats(), 2);

    // 2. BidsBook roundtrip.
    let mut bids_buf = vec![0u8; 1024];
    BidsBook::init(
        &mut bids_buf,
        BidsBookInit {
            market,
            bump: 254,
            orders: &[],
        },
    )
    .unwrap();
    let bid_key = logic::encode_bid_key(100, 1);
    let bid_slot = OrderSlot {
        maker: alice,
        base_lots: 10,
        client_order_id: 777,
    };
    let bids_len = BidsBook::edit(&mut bids_buf, |mut bids| {
        bids.orders().insert(&bid_key, bid_slot)?;
        Ok(bids.used_len() as usize)
    })
    .unwrap();
    BidsBook::verify(&bids_buf[..bids_len]).unwrap();
    let bids_view = BidsBook::open(&bids_buf[..bids_len]).unwrap();
    assert_eq!(bids_view.market(), market);
    assert_eq!(bids_view.bump(), 254);
    assert_eq!(
        bids_view.orders().unwrap().get(&bid_key).unwrap(),
        Some(bid_slot)
    );

    // 3. AsksBook roundtrip.
    let mut asks_buf = vec![0u8; 1024];
    AsksBook::init(
        &mut asks_buf,
        AsksBookInit {
            market,
            bump: 253,
            orders: &[],
        },
    )
    .unwrap();
    let ask_key = logic::encode_ask_key(102, 2);
    let ask_slot = OrderSlot {
        maker: bob,
        base_lots: 7,
        client_order_id: 888,
    };
    let asks_len = AsksBook::edit(&mut asks_buf, |mut asks| {
        asks.orders().insert(&ask_key, ask_slot)?;
        Ok(asks.used_len() as usize)
    })
    .unwrap();
    AsksBook::verify(&asks_buf[..asks_len]).unwrap();
    let asks_view = AsksBook::open(&asks_buf[..asks_len]).unwrap();
    assert_eq!(asks_view.market(), market);
    assert_eq!(asks_view.bump(), 253);
    assert_eq!(
        asks_view.orders().unwrap().get(&ask_key).unwrap(),
        Some(ask_slot)
    );

    // 4. Seats roundtrip.
    let mut seats_buf = vec![0u8; 1024];
    Seats::init(
        &mut seats_buf,
        SeatsInit {
            market,
            bump: 252,
            entries: &[],
        },
    )
    .unwrap();
    let alice_bal = SeatBalance {
        base_free: 100,
        base_locked: 20,
        quote_free: 5_000,
        quote_locked: 1_000,
        open_orders: 1,
    };
    let bob_bal = SeatBalance {
        base_free: 300,
        base_locked: 70,
        quote_free: 0,
        quote_locked: 0,
        open_orders: 1,
    };
    let seats_len = Seats::edit(&mut seats_buf, |mut seats| {
        seats.entries().insert(&alice, alice_bal)?;
        seats.entries().insert(&bob, bob_bal)?;
        Ok(seats.used_len() as usize)
    })
    .unwrap();
    Seats::verify(&seats_buf[..seats_len]).unwrap();
    let seats_view = Seats::open(&seats_buf[..seats_len]).unwrap();
    assert_eq!(seats_view.market(), market);
    assert_eq!(seats_view.bump(), 252);
    assert_eq!(seats_view.entries().unwrap().len().unwrap(), 2);
    assert_eq!(
        seats_view.entries().unwrap().get(&alice).unwrap(),
        Some(alice_bal)
    );
    assert_eq!(
        seats_view.entries().unwrap().get(&bob).unwrap(),
        Some(bob_bal)
    );
}

#[test]
fn plan_lock_order_enforces_max_open_orders_per_seat() {
    let params = MarketParams {
        base_lot_size: 1_000,
        quote_lot_size: 1,
        tick_size: 1,
        taker_fee_bps: 10,
    };
    for side in [Side::Bid, Side::Ask] {
        let seat_at_limit_minus_one = SeatState {
            base_free: 1_000_000,
            base_locked: 0,
            quote_free: 1_000_000,
            quote_locked: 0,
            open_orders: MAX_OPEN_ORDERS_PER_SEAT - 1,
        };
        let next = logic::plan_lock_order(seat_at_limit_minus_one, side, 1, 100, params)
            .expect("order #128 should be allowed");
        assert_eq!(next.open_orders, MAX_OPEN_ORDERS_PER_SEAT);

        let rejected = logic::plan_lock_order(next, side, 1, 100, params);
        assert_eq!(rejected, Err(LogicError::MaxOpenOrdersExceeded));
        assert_eq!(
            logic::plan_lock_order(next, side.opposite(), 1, 100, params),
            Err(LogicError::MaxOpenOrdersExceeded)
        );
    }
}

#[derive(Debug, Clone)]
struct RestingOrder {
    maker: u8,
    side: Side,
    price_ticks: u64,
    base_lots: u64,
}

#[derive(Debug, Clone)]
enum ClobOp {
    Deposit {
        trader: u8,
        base: u64,
        quote: u64,
    },
    LockOrder {
        trader: u8,
        side: Side,
        price_ticks: u64,
        base_lots: u64,
    },
    FillOrder {
        order_idx: usize,
        taker: u8,
        fill_lots: u64,
    },
    CancelOrder {
        order_idx: usize,
    },
    WalletSwap {
        order_idx: usize,
        fill_lots: u64,
    },
    Withdraw {
        trader: u8,
        base: u64,
        quote: u64,
    },
}

fn arb_side() -> impl Strategy<Value = Side> {
    prop_oneof![Just(Side::Bid), Just(Side::Ask)]
}

fn arb_op() -> impl Strategy<Value = ClobOp> {
    prop_oneof![
        (0u8..5, 0u64..50_000, 0u64..500_000).prop_map(|(trader, base, quote)| ClobOp::Deposit {
            trader,
            base,
            quote
        }),
        (0u8..5, arb_side(), 1u64..200, 1u64..20).prop_map(
            |(trader, side, price_ticks, base_lots)| ClobOp::LockOrder {
                trader,
                side,
                price_ticks,
                base_lots
            }
        ),
        (0usize..16, 0u8..5, 1u64..20).prop_map(|(order_idx, taker, fill_lots)| {
            ClobOp::FillOrder {
                order_idx,
                taker,
                fill_lots,
            }
        }),
        (0usize..16).prop_map(|order_idx| ClobOp::CancelOrder { order_idx }),
        (0usize..16, 1u64..20).prop_map(|(order_idx, fill_lots)| ClobOp::WalletSwap {
            order_idx,
            fill_lots
        }),
        (0u8..5, 0u64..50_000, 0u64..500_000).prop_map(|(trader, base, quote)| ClobOp::Withdraw {
            trader,
            base,
            quote
        }),
    ]
}

proptest! {
    #[test]
    fn price_time_keys_are_bijective_and_strictly_ordered(
        p1 in any::<u64>(),
        s1 in any::<u64>(),
        p2 in any::<u64>(),
        s2 in any::<u64>(),
    ) {
        // Bijectivity for both sides.
        let bid_k1 = logic::encode_bid_key(p1, s1);
        prop_assert_eq!(logic::decode_bid_key(bid_k1), (p1, s1));
        let ask_k1 = logic::encode_ask_key(p1, s1);
        prop_assert_eq!(logic::decode_ask_key(ask_k1), (p1, s1));

        // Strict price-time ordering at tail:
        // Bids: higher price wins; equal price -> earlier seq wins.
        let bid_k2 = logic::encode_bid_key(p2, s2);
        let bid_better = p1 > p2 || (p1 == p2 && s1 < s2);
        prop_assert_eq!(bid_k1 > bid_k2, bid_better);
        prop_assert_eq!(bid_k1 == bid_k2, p1 == p2 && s1 == s2);

        // Asks: lower price wins; equal price -> earlier seq wins.
        let ask_k2 = logic::encode_ask_key(p2, s2);
        let ask_better = p1 < p2 || (p1 == p2 && s1 < s2);
        prop_assert_eq!(ask_k1 > ask_k2, ask_better);
        prop_assert_eq!(ask_k1 == ask_k2, p1 == p2 && s1 == s2);
    }

    #[test]
    fn quote_atoms_is_strictly_additive_across_split_fills(
        a in 1u64..100_000,
        b in 1u64..100_000,
        price_ticks in 1u64..100_000,
        tick_size in 1u64..500,
        quote_lot_size in 1u64..500,
    ) {
        let params = MarketParams {
            base_lot_size: 100,
            quote_lot_size,
            tick_size,
            taker_fee_bps: 10,
        };
        let total = logic::quote_atoms(a + b, price_ticks, params);
        let qa = logic::quote_atoms(a, price_ticks, params);
        let qb = logic::quote_atoms(b, price_ticks, params);
        if let Ok(qt) = total {
            let qa = qa.expect("part a must fit if a+b fits");
            let qb = qb.expect("part b must fit if a+b fits");
            prop_assert_eq!(qt, qa + qb);
        }
    }

    #[test]
    fn ceiling_taker_fee_satisfies_exact_bounds(
        quote in any::<u64>(),
        bps in any::<u16>(),
    ) {
        let res = logic::compute_taker_fee(quote, bps);
        if bps > MAX_TAKER_FEE_BPS {
            prop_assert_eq!(res, Err(LogicError::InvalidFeeBps));
        } else {
            let fee = res.unwrap();
            prop_assert!(fee <= quote);
            let lhs = u128::from(fee) * BPS_DENOM;
            let rhs = u128::from(quote) * u128::from(bps);
            prop_assert!(lhs >= rhs);
            prop_assert!(lhs < rhs + BPS_DENOM);
            if quote == 0 || bps == 0 {
                prop_assert_eq!(fee, 0);
            } else {
                prop_assert!(fee >= 1);
            }
        }
    }

    #[test]
    fn arbitrary_clob_sequences_preserve_exact_vault_conservation(
        fee_bps in 0u16..=MAX_TAKER_FEE_BPS,
        base_lot_size in 1u64..500,
        quote_lot_size in 1u64..20,
        tick_size in 1u64..20,
        ops in prop::collection::vec(arb_op(), 1..80),
    ) {
        let params = MarketParams {
            base_lot_size,
            quote_lot_size,
            tick_size,
            taker_fee_bps: fee_bps,
        };
        let mut seats: BTreeMap<u8, SeatState> = (0u8..5)
            .map(|id| {
                (
                    id,
                    SeatState {
                        base_free: 0,
                        base_locked: 0,
                        quote_free: 0,
                        quote_locked: 0,
                        open_orders: 0,
                    },
                )
            })
            .collect();
        let mut totals = MarketTotals {
            total_base_locked: 0,
            total_quote_locked: 0,
            collected_quote_fees: 0,
        };
        let mut base_vault: u128 = 0;
        let mut quote_vault: u128 = 0;
        let mut book: Vec<RestingOrder> = Vec::new();

        for op in ops {
            match op {
                ClobOp::Deposit { trader, base, quote } => {
                    let s = seats[&trader];
                    if let Ok((next_s, next_t)) = logic::plan_deposit(s, totals, base, quote) {
                        seats.insert(trader, next_s);
                        totals = next_t;
                        base_vault += u128::from(base);
                        quote_vault += u128::from(quote);
                    }
                }
                ClobOp::LockOrder {
                    trader,
                    side,
                    price_ticks,
                    base_lots,
                } => {
                    let s = seats[&trader];
                    if let Ok(next_s) = logic::plan_lock_order(s, side, base_lots, price_ticks, params) {
                        seats.insert(trader, next_s);
                        book.push(RestingOrder {
                            maker: trader,
                            side,
                            price_ticks,
                            base_lots,
                        });
                    }
                }
                ClobOp::FillOrder {
                    order_idx,
                    taker,
                    fill_lots,
                } => {
                    if book.is_empty() {
                        continue;
                    }
                    let idx = order_idx % book.len();
                    let order = book[idx].clone();
                    let actual_fill = fill_lots.min(order.base_lots);
                    let fully_filled = actual_fill == order.base_lots;
                    if order.maker == taker {
                        // Self-trade CancelMaker: unlock entire resting order.
                        let maker_s = seats[&order.maker];
                        if let Ok(next_m) = logic::plan_fill_self_trade(
                            maker_s,
                            order.side,
                            order.base_lots,
                            order.price_ticks,
                            true,
                            params,
                        ) {
                            seats.insert(order.maker, next_m);
                            book.remove(idx);
                        }
                    } else {
                        let taker_side = order.side.opposite();
                        let maker_s = seats[&order.maker];
                        let taker_s = seats[&taker];
                        if let Ok((next_m, next_tk, next_t)) = logic::plan_fill_distinct(
                            maker_s,
                            taker_s,
                            totals,
                            taker_side,
                            actual_fill,
                            order.price_ticks,
                            fully_filled,
                            params,
                        ) {
                            seats.insert(order.maker, next_m);
                            seats.insert(taker, next_tk);
                            totals = next_t;
                            if fully_filled {
                                book.remove(idx);
                            } else {
                                book[idx].base_lots -= actual_fill;
                            }
                        }
                    }
                }
                ClobOp::CancelOrder { order_idx } => {
                    if book.is_empty() {
                        continue;
                    }
                    let idx = order_idx % book.len();
                    let order = book[idx].clone();
                    let maker_s = seats[&order.maker];
                    if let Ok(next_m) = logic::plan_unlock_cancel(
                        maker_s,
                        order.side,
                        order.base_lots,
                        order.price_ticks,
                        params,
                    ) {
                        seats.insert(order.maker, next_m);
                        book.remove(idx);
                    }
                }
                ClobOp::WalletSwap {
                    order_idx,
                    fill_lots,
                } => {
                    if book.is_empty() {
                        continue;
                    }
                    let idx = order_idx % book.len();
                    let order = book[idx].clone();
                    let actual_fill = fill_lots.min(order.base_lots);
                    let fully_filled = actual_fill == order.base_lots;
                    let taker_side = order.side.opposite();
                    let maker_s = seats[&order.maker];
                    if let Ok(step) = logic::plan_wallet_swap_fill(
                        maker_s,
                        totals,
                        taker_side,
                        actual_fill,
                        order.price_ticks,
                        fully_filled,
                        params,
                    ) {
                        seats.insert(order.maker, step.next_maker);
                        totals = step.next_totals;
                        match taker_side {
                            Side::Bid => {
                                quote_vault += u128::from(step.taker_in_atoms);
                                base_vault -= u128::from(step.taker_out_atoms);
                            }
                            Side::Ask => {
                                base_vault += u128::from(step.taker_in_atoms);
                                quote_vault -= u128::from(step.taker_out_atoms);
                            }
                        }
                        if fully_filled {
                            book.remove(idx);
                        } else {
                            book[idx].base_lots -= actual_fill;
                        }
                    }
                }
                ClobOp::Withdraw { trader, base, quote } => {
                    let s = seats[&trader];
                    if let Ok((next_s, next_t)) = logic::plan_withdraw(s, totals, base, quote) {
                        seats.insert(trader, next_s);
                        totals = next_t;
                        base_vault -= u128::from(base);
                        quote_vault -= u128::from(quote);
                    }
                }
            }

            // Global conservation invariants after every single step:
            let sum_base: u128 = seats
                .values()
                .map(|s| u128::from(s.base_free) + u128::from(s.base_locked))
                .sum();
            let sum_quote: u128 = seats
                .values()
                .map(|s| u128::from(s.quote_free) + u128::from(s.quote_locked))
                .sum();
            let sum_open_orders: u64 = seats.values().map(|s| s.open_orders).sum();

            prop_assert_eq!(sum_base, u128::from(totals.total_base_locked));
            prop_assert_eq!(sum_base, base_vault);
            prop_assert_eq!(sum_quote, u128::from(totals.total_quote_locked));
            prop_assert_eq!(
                u128::from(totals.total_quote_locked) + u128::from(totals.collected_quote_fees),
                quote_vault
            );
            prop_assert_eq!(sum_open_orders as usize, book.len());
            for s in seats.values() {
                prop_assert!(s.open_orders <= MAX_OPEN_ORDERS_PER_SEAT);
            }
        }
    }

    #[test]
    fn max_open_orders_per_seat_cap_never_exceeded(
        side in arb_side(),
        open_orders in MAX_OPEN_ORDERS_PER_SEAT..=u64::MAX,
        base_lots in 1u64..100,
        price_ticks in 1u64..100,
    ) {
        let params = MarketParams {
            base_lot_size: 100,
            quote_lot_size: 1,
            tick_size: 1,
            taker_fee_bps: 10,
        };
        let seat = SeatState {
            base_free: u64::MAX / 4,
            base_locked: 0,
            quote_free: u64::MAX / 4,
            quote_locked: 0,
            open_orders,
        };
        prop_assert_eq!(
            logic::plan_lock_order(seat, side, base_lots, price_ticks, params),
            Err(LogicError::MaxOpenOrdersExceeded)
        );
    }
}

#[test]
fn dust_bid_single_lot_zero_net_quote_is_rejected_for_multi_lot_orders() {
    let params = MarketParams {
        base_lot_size: 1,
        quote_lot_size: 1,
        tick_size: 1,
        taker_fee_bps: 5,
    };
    let seat = SeatState {
        base_free: 100,
        base_locked: 0,
        quote_free: 100,
        quote_locked: 0,
        open_orders: 0,
    };
    // 3 lots at price_ticks=1 yields quote=3, fee=1 (looks net-positive at 3 lots),
    // but a 2-lot partial fill leaves 1 lot where quote=1 and ceil_fee=1 (net 0 -> unfillable).
    assert_eq!(
        logic::plan_lock_order(seat, Side::Bid, 3, 1, params),
        Err(LogicError::ZeroAmount)
    );
    // price_ticks=2 has single-lot quote=2 > fee=1, so every partial fill stays net-positive.
    assert!(logic::plan_lock_order(seat, Side::Bid, 3, 2, params).is_ok());
    // With 0 taker fee, single-lot quote=1 has fee=0, so price_ticks=1 is permitted.
    let zero_fee = MarketParams {
        taker_fee_bps: 0,
        ..params
    };
    assert!(logic::plan_lock_order(seat, Side::Bid, 3, 1, zero_fee).is_ok());
}
