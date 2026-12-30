//! Host-only TS schema contract checks, exhaustive `bin_price_q64` monotonicity
//! sweeps, `proptest` math/ERC-4626/swap invariants, and incumbent rent tables
//! for `10-sparse-clmm`.

#![forbid(unsafe_code)]

use blubber::{Address, Schema};
use blubber_example_sparse_clmm::logic::{
    self, BinSnapshot, LogicError, BPS_DENOM, MAX_BIN_ID, MAX_BIN_STEP_BPS, MAX_FEE_BPS,
    MAX_INITIAL_SHARES, MAX_PRICE_Q64, MAX_PROTOCOL_SHARE_BPS, MIN_PRICE_Q64, ONE_Q64,
};
use blubber_example_sparse_clmm::{BinId, BinState, Pool, PoolInit, Position, PositionInit};
use proptest::prelude::*;
use test_support::bench::{mainnet_rent_lamports, RentTable};

#[test]
fn generated_ts_matches_rustc_contracts() {
    let ts = include_str!("../ts/schema.ts");
    test_support::assert_ts_contract_matches(ts, &[Pool::EXPORT, Position::EXPORT]);
}

#[test]
fn layout_sizes_and_fixed_prefix_dataslice_match_spec() {
    assert_eq!(Pool::FIXED_PREFIX_LEN, 206);
    assert_eq!(16 + Pool::FIXED_PREFIX_LEN, 222);
    assert_eq!(Pool::MIN_ACCOUNT_LEN, 226);
    assert_eq!(Position::MIN_ACCOUNT_LEN, 85);

    let authority = Address::new_from_array([0x11; 32]);
    let token_x_mint = Address::new_from_array([0x12; 32]);
    let token_y_mint = Address::new_from_array([0x13; 32]);
    let vault_x = Address::new_from_array([0x14; 32]);
    let vault_y = Address::new_from_array([0x15; 32]);

    let mut pool_buf = vec![0u8; 512];
    let pool_len = Pool::init(
        &mut pool_buf,
        PoolInit {
            authority,
            token_x_mint,
            token_y_mint,
            vault_x,
            vault_y,
            bump: 255,
            vault_x_bump: 254,
            vault_y_bump: 253,
            paused: false,
            bin_step_bps: 10,
            base_fee_bps: 25,
            protocol_share_bps: 2_000,
            active_id: BinId(-42),
            protocol_fee_x: 11,
            protocol_fee_y: 22,
            total_reserve_x: 333,
            total_reserve_y: 444,
            bins: &[],
        },
    )
    .unwrap() as usize;
    assert_eq!(pool_len, 226);

    // Zero-copy 222 B fixed-prefix decode without trailing variable `bins` map.
    let prefix = <Pool as Schema>::open_ref(&pool_buf[16..222], 16).unwrap();
    assert_eq!(prefix.authority(), authority);
    assert_eq!(prefix.bin_step_bps(), 10);
    assert_eq!(prefix.active_id(), BinId(-42));
    assert_eq!(prefix.total_reserve_x(), 333);
    assert_eq!(prefix.total_reserve_y(), 444);

    // 1 bin adds exactly 36 B to Pool; 1 bin adds exactly 20 B to Position.
    let after_one_bin = Pool::edit(&mut pool_buf, |mut p| {
        p.bins().upsert(
            &BinId(-42),
            BinState {
                reserve_x: 100,
                reserve_y: 200,
                total_shares: 300,
            },
        )?;
        Ok(p.used_len() as usize)
    })
    .unwrap();
    assert_eq!(after_one_bin, 226 + 36);

    let mut pos_buf = vec![0u8; 256];
    let pos_len = Position::init(
        &mut pos_buf,
        PositionInit {
            pool: authority,
            owner: token_x_mint,
            bump: 252,
            shares: &[],
        },
    )
    .unwrap() as usize;
    assert_eq!(pos_len, 85);

    let after_one_share = Position::edit(&mut pos_buf, |mut pos| {
        pos.shares().upsert(&BinId(-42), 300)?;
        Ok(pos.used_len() as usize)
    })
    .unwrap();
    assert_eq!(after_one_share, 85 + 20);
}

#[test]
fn exhaustive_bin_price_monotonicity_all_443637_bins_at_step_1() {
    // Exhaustive sweep over every single valid bin at step = 1 bps:
    // -221_818 ..= +221_818 (443,637 bins total). Runs in < 50 ms.
    let mut prev = logic::bin_price_q64(1, -MAX_BIN_ID).expect("min bin price in bounds");
    assert!(prev >= MIN_PRICE_Q64);
    let mut count = 1usize;
    for id in (-MAX_BIN_ID + 1)..=MAX_BIN_ID {
        let cur = logic::bin_price_q64(1, id).expect("bin price in bounds");
        assert!(
            prev < cur,
            "strict monotonicity violated at bin_id={id}: prev={prev} cur={cur}"
        );
        if id == 0 {
            assert_eq!(cur, ONE_Q64);
        }
        prev = cur;
        count += 1;
    }
    assert_eq!(count, 443_637);
    assert!(prev <= MAX_PRICE_Q64);

    // Out-of-range bin IDs rejected cleanly.
    assert_eq!(
        logic::bin_price_q64(1, MAX_BIN_ID + 1),
        Err(LogicError::InvalidBinId)
    );
    assert_eq!(
        logic::bin_price_q64(1, -MAX_BIN_ID - 1),
        Err(LogicError::InvalidBinId)
    );
}

#[test]
fn bin_price_boundary_sweeps_across_all_steps_1_to_500() {
    for step in 1..=MAX_BIN_STEP_BPS {
        assert_eq!(logic::bin_price_q64(step, 0).unwrap(), ONE_Q64);

        // Find highest positive valid bin via binary search and verify boundary + strict monotonicity near extremes.
        let mut lo = 0i32;
        let mut hi = MAX_BIN_ID;
        while lo < hi {
            let mid = lo + (hi - lo + 1) / 2;
            if logic::bin_price_q64(step, mid).is_ok() {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let max_valid = lo;
        assert!(max_valid >= 450, "step={step} max_valid={max_valid}");
        let p_hi = logic::bin_price_q64(step, max_valid).unwrap();
        let p_prev = logic::bin_price_q64(step, max_valid - 1).unwrap();
        assert!(p_prev < p_hi && p_hi <= MAX_PRICE_Q64);
        if max_valid < MAX_BIN_ID {
            assert!(logic::bin_price_q64(step, max_valid + 1).is_err());
        }

        // Negative boundary.
        let mut nlo = 0i32;
        let mut nhi = MAX_BIN_ID;
        while nlo < nhi {
            let mid = nlo + (nhi - nlo + 1) / 2;
            if logic::bin_price_q64(step, -mid).is_ok() {
                nlo = mid;
            } else {
                nhi = mid - 1;
            }
        }
        let min_valid = -nlo;
        let p_lo = logic::bin_price_q64(step, min_valid).unwrap();
        let p_next = logic::bin_price_q64(step, min_valid + 1).unwrap();
        assert!(MIN_PRICE_Q64 <= p_lo && p_lo < p_next);
        if nlo < MAX_BIN_ID {
            assert!(logic::bin_price_q64(step, min_valid - 1).is_err());
        }
    }
}

#[test]
fn mul_q64_floor_rejects_p_hh_overflow_that_checked_shl_would_miss() {
    // a = 2^97, b = 2^97 -> a_hi = 2^33, b_hi = 2^33 -> p_hh = 2^66 > u64::MAX.
    // Rust's `p_hh.checked_shl(64)` would silently wrap; `mul_q64_floor` MUST return Overflow.
    let big = 1u128 << 97;
    assert_eq!(logic::mul_q64_floor(big, big), Err(LogicError::Overflow));
    assert_eq!(
        logic::mul_q64_floor(u128::MAX, u128::MAX),
        Err(LogicError::Overflow)
    );
}

#[test]
fn total_logic_edge_cases_and_reserve_plus_fee_bounds() {
    // HIGH-1: Partial-bin swap never confiscates unconvertible remainder and is monotonic in liquidity.
    let low_price = logic::bin_price_q64(10, -3000).unwrap(); // ~0.0499 Y/X -> 1 Y costs 21 X net
    let step_r1 = logic::plan_swap_bin(
        BinSnapshot {
            reserve_x: 0,
            reserve_y: 1,
            total_shares: 100,
        },
        low_price,
        true,
        35,
        0,
        0,
    )
    .unwrap();
    let step_r2 = logic::plan_swap_bin(
        BinSnapshot {
            reserve_x: 0,
            reserve_y: 2,
            total_shares: 200,
        },
        low_price,
        true,
        35,
        0,
        0,
    )
    .unwrap();
    assert_eq!(step_r1.amount_out, 1);
    assert_eq!(step_r2.amount_out, 1);
    assert!(step_r1.exhausted);
    assert!(!step_r2.exhausted);
    // Identical output MUST charge identical input (< 35, leaving remainder unconfiscated!).
    assert_eq!(step_r1.used_in, step_r2.used_in);
    assert!(step_r2.used_in < 35);

    // HIGH-2: apply_collect_fees sweeps direct token donations above total_reserve.
    let (next, cx, cy) = logic::apply_collect_fees(
        logic::PoolTotals {
            total_reserve_x: 100,
            total_reserve_y: 200,
            protocol_fee_x: 0,
            protocol_fee_y: 0,
        },
        101,
        200,
    )
    .unwrap();
    assert_eq!((cx, cy), (1, 0));
    assert_eq!((next.total_reserve_x, next.total_reserve_y), (100, 200));

    // HIGH-3: Total stateful functions reject out-of-domain inputs cleanly without panicking.
    assert_eq!(
        logic::plan_swap_bin(
            BinSnapshot {
                reserve_x: 10,
                reserve_y: 10,
                total_shares: 20,
            },
            ONE_Q64,
            true,
            5,
            20_000,
            20_000,
        ),
        Err(LogicError::InvalidParams)
    );
    assert_eq!(
        logic::plan_add_liquidity(
            BinSnapshot {
                reserve_x: 10,
                reserve_y: 0,
                total_shares: 0,
            },
            0,
            0,
            ONE_Q64,
            10,
            0,
        ),
        Err(LogicError::InvalidParams)
    );
    assert_eq!(
        logic::plan_remove_liquidity(
            BinSnapshot {
                reserve_x: 10,
                reserve_y: 0,
                total_shares: 5,
            },
            10,
            5,
        ),
        Err(LogicError::InsufficientShares)
    );
    assert_eq!(
        logic::apply_totals_swap(logic::PoolTotals::default(), true, 5, 0, 10),
        Err(LogicError::Overflow)
    );

    // LOW-2: `total_reserve + protocol_fee <= u64::MAX` enforced on both add and swap!
    assert_eq!(
        logic::apply_totals_add(
            logic::PoolTotals {
                total_reserve_x: u64::MAX - 10,
                total_reserve_y: 0,
                protocol_fee_x: 10,
                protocol_fee_y: 0,
            },
            1,
            0,
        ),
        Err(LogicError::Overflow)
    );
    assert_eq!(
        logic::apply_totals_swap(
            logic::PoolTotals {
                total_reserve_x: u64::MAX - 10,
                total_reserve_y: 100,
                protocol_fee_x: 10,
                protocol_fee_y: 0,
            },
            true,
            1,
            1,
            0,
        ),
        Err(LogicError::Overflow)
    );
}

#[test]
fn add_liquidity_oversized_non_limiting_input_succeeds_in_high_share_bin() {
    // High-share two-sided bin (`total_shares` near 2^97, small reserves):
    // `total_shares * u64::MAX / reserve` overflows u128 on the non-limiting side,
    // yet the finite limiting side must succeed with exact-pull and zero dilution!
    let high_shares: u128 = 1u128 << 96;
    let bin = BinSnapshot {
        reserve_x: 1_000,
        reserve_y: 2_000,
        total_shares: high_shares,
    };

    // Case A: oversized `amount_x = u64::MAX`, finite `amount_y = 200` (limiting).
    assert_eq!(
        logic::mul_u128_u64_div_u64_floor(high_shares, u64::MAX, 1_000),
        Err(LogicError::Overflow)
    );
    let plan_a = logic::plan_add_liquidity(bin, 0, 0, ONE_Q64, u64::MAX, 200).unwrap();
    assert_eq!(plan_a.used_x, 100);
    assert_eq!(plan_a.used_y, 200);
    assert_eq!(plan_a.minted_shares, high_shares / 10);
    let rem_a = logic::plan_remove_liquidity(plan_a.next_bin, high_shares, high_shares).unwrap();
    assert_eq!((rem_a.out_x, rem_a.out_y), (1_000, 2_000));

    // Case B: symmetric — finite `amount_x = 100` (limiting), oversized `amount_y = u64::MAX`.
    assert_eq!(
        logic::mul_u128_u64_div_u64_floor(high_shares, u64::MAX, 2_000),
        Err(LogicError::Overflow)
    );
    let plan_b = logic::plan_add_liquidity(bin, 0, 0, ONE_Q64, 100, u64::MAX).unwrap();
    assert_eq!(plan_b.used_x, 100);
    assert_eq!(plan_b.used_y, 200);
    assert_eq!(plan_b.minted_shares, high_shares / 10);
    let rem_b = logic::plan_remove_liquidity(plan_b.next_bin, high_shares, high_shares).unwrap();
    assert_eq!((rem_b.out_x, rem_b.out_y), (1_000, 2_000));

    // Case C: both sides overflow u128 -> still cleanly returns Overflow.
    assert_eq!(
        logic::plan_add_liquidity(bin, 0, 0, ONE_Q64, u64::MAX, u64::MAX),
        Err(LogicError::Overflow)
    );
}

#[test]
fn rent_comparison_table_vs_incumbents() {
    // Incumbent account sizes:
    // - Meteora DLMM: LbPair (904 B), BinArray (10,136 B, 70 bins/array), PositionV2 (8,120 B, 70-bin cap)
    // - Orca Whirlpools Legacy: TickArray (9,988 B, 88 ticks/array)
    // - Orca Whirlpools Dynamic (2025): DynamicTickArray (148 B + 113 B/active tick)
    // - Raydium CLMM: TickArrayState (10,240 B, 60 ticks/array)
    const VAULT_RENT_PAIR: u64 = 2 * ((165 + 128) * 6_960);
    const METEORA_LB_PAIR: usize = 904;
    const METEORA_BIN_ARRAY: usize = 10_136;
    const METEORA_POSITION_V2: usize = 8_120;
    const ORCA_LEGACY_TA: usize = 9_988;
    const RAYDIUM_TA: usize = 10_240;

    let mut table = RentTable::new("10-sparse-clmm vs Meteora DLMM / Orca / Raydium CLMM");

    // 1. 10 sparse bins across 10 distant arrays (Pool + 2 vaults):
    let blub_10_bytes = 226 + 10 * 36 + 2 * 165;
    let blub_10_lam = mainnet_rent_lamports(226 + 10 * 36) + VAULT_RENT_PAIR;
    let met_10_bytes = METEORA_LB_PAIR + 10 * METEORA_BIN_ARRAY + 2 * 165;
    let met_10_lam = mainnet_rent_lamports(METEORA_LB_PAIR)
        + 10 * mainnet_rent_lamports(METEORA_BIN_ARRAY)
        + VAULT_RENT_PAIR;
    table.row(
        "Pool: 10 sparse bins across 10 arrays (vs Meteora DLMM)",
        blub_10_bytes,
        blub_10_lam,
        met_10_bytes,
        met_10_lam,
    );
    assert!(
        met_10_lam / blub_10_lam >= 80,
        "expected >=80x savings on 10 sparse bins across 10 arrays, got {:.1}x",
        met_10_lam as f64 / blub_10_lam as f64
    );

    // 2. 10 sparse bins vs Orca Legacy (10 TickArrays) & Orca 2025 Dynamic (10 DynamicTickArrays w/ 1 tick each):
    let orca_legacy_10_lam = 10 * mainnet_rent_lamports(ORCA_LEGACY_TA);
    table.row(
        "Bins only: 10 sparse bins (vs 10 Orca Legacy TickArrays)",
        226 + 10 * 36,
        mainnet_rent_lamports(226 + 10 * 36),
        10 * ORCA_LEGACY_TA,
        orca_legacy_10_lam,
    );
    let orca_dyn_10_lam = 10 * mainnet_rent_lamports(148 + 113);
    table.row(
        "Bins only: 10 sparse bins (vs 10 Orca Dynamic TickArrays)",
        226 + 10 * 36,
        mainnet_rent_lamports(226 + 10 * 36),
        10 * (148 + 113),
        orca_dyn_10_lam,
    );

    // 3. 70 contiguous bins vs Meteora (1 BinArray) & Raydium (2 TickArrays):
    let blub_70_lam = mainnet_rent_lamports(226 + 70 * 36);
    let met_70_lam = mainnet_rent_lamports(METEORA_BIN_ARRAY);
    table.row(
        "Pool state: 70 bins (vs 1 Meteora BinArray)",
        226 + 70 * 36,
        blub_70_lam,
        METEORA_BIN_ARRAY,
        met_70_lam,
    );

    // 4. 300 active bins vs Meteora (5 BinArrays) & Raydium (5 TickArrays):
    let blub_300_lam = mainnet_rent_lamports(226 + 300 * 36);
    let ray_300_lam = 5 * mainnet_rent_lamports(RAYDIUM_TA);
    table.row(
        "Pool state: 300 active bins (vs 5 Raydium TickArrays)",
        226 + 300 * 36,
        blub_300_lam,
        5 * RAYDIUM_TA,
        ray_300_lam,
    );

    // 5. Position: 1 bin vs Meteora PositionV2 (8,120 B fixed):
    let blub_pos_1_lam = mainnet_rent_lamports(85 + 20);
    let met_pos_lam = mainnet_rent_lamports(METEORA_POSITION_V2);
    table.row(
        "Position: 1 bin (vs Meteora PositionV2)",
        85 + 20,
        blub_pos_1_lam,
        METEORA_POSITION_V2,
        met_pos_lam,
    );
    assert!(
        met_pos_lam / blub_pos_1_lam >= 35,
        "expected >=35x cheaper Position at 1 bin"
    );

    println!("{}", table.render_markdown());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn prop_mul_div_192_bit_slow_path_matches_exact_arithmetic(
        a_hi in 1u64..=u64::MAX,
        a_lo in any::<u64>(),
        b in 1u64..=u64::MAX,
        d_scale in 1u64..=u64::MAX,
    ) {
        // Force a * b >= 2^128 to exercise the 192-bit binary search slow path!
        let a: u128 = ((a_hi as u128) << 64) | (a_lo as u128);
        // Pick d >= a so floor(a*b/d) <= b <= u64::MAX always fits.
        let d: u128 = a.saturating_add(d_scale as u128).max(a);
        let q_floor = logic::mul_div_u128_u64_floor(a, b, d).unwrap();
        let q_ceil = logic::mul_div_u128_u64_ceil(a, b, d).unwrap();

        let (p_hi, p_lo) = logic::mul_u128_u64_wide(a, b);
        let (f_hi, f_lo) = logic::mul_u128_u64_wide(d, q_floor);
        // f <= p
        prop_assert!((f_hi, f_lo) <= (p_hi, p_lo));
        // If q_floor < u64::MAX, (q_floor + 1) * d > p
        if q_floor < u64::MAX {
            let (n_hi, n_lo) = logic::mul_u128_u64_wide(d, q_floor + 1);
            prop_assert!((p_hi, p_lo) < (n_hi, n_lo));
        }
        // ceil vs floor exact relation
        if (f_hi, f_lo) == (p_hi, p_lo) {
            prop_assert_eq!(q_ceil, q_floor);
        } else {
            prop_assert_eq!(q_ceil, q_floor + 1);
        }
    }

    #[test]
    fn prop_erc4626_exact_pull_zero_atom_inflation_profit(
        attacker_shares in 1u128..=1_000_000u128,
        inflated_rx in 1u64..=10_000_000_000u64,
        victim_deposit in 1u64..=10_000_000_000u64,
    ) {
        let bin = BinSnapshot {
            reserve_x: inflated_rx,
            reserve_y: 0,
            total_shares: attacker_shares,
        };
        if let Ok(plan) = logic::plan_add_liquidity(bin, 10, 0, ONE_Q64, victim_deposit, 0) {
            prop_assert!(plan.used_x <= victim_deposit);
            // Attacker immediately redeems all shares after victim deposit:
            let rem = logic::plan_remove_liquidity(
                plan.next_bin,
                attacker_shares,
                attacker_shares,
            )
            .unwrap();
            // Attacker's profit is literally ZERO atoms!
            prop_assert_eq!(rem.out_x, inflated_rx);
            // Victim immediately redeems all minted shares and cannot gain either:
            let victim_rem = logic::plan_remove_liquidity(
                plan.next_bin,
                plan.minted_shares,
                plan.minted_shares,
            )
            .unwrap();
            prop_assert!(victim_rem.out_x <= plan.used_x);
        }
    }

    #[test]
    fn prop_initial_bin_shares_bounds_any_nonzero_deposit(
        x in any::<u64>(),
        y in any::<u64>(),
        bin_id in -5000i32..=5000i32,
        step in 1u16..=50u16,
    ) {
        prop_assume!(x > 0 || y > 0);
        if let Ok(price_q64) = logic::bin_price_q64(step, bin_id) {
            let s = logic::initial_bin_shares(x, y, bin_id, price_q64).unwrap();
            prop_assert!(s >= 1);
            prop_assert!(s < MAX_INITIAL_SHARES);
        }
    }

    #[test]
    fn prop_swap_bin_conserves_constant_sum_and_fees(
        rx in 0u64..=10_000_000_000u64,
        ry in 0u64..=10_000_000_000u64,
        rem_in in 1u64..=10_000_000_000u64,
        x_for_y in any::<bool>(),
        fee_bps in 0u16..=MAX_FEE_BPS,
        proto_bps in 0u16..=MAX_PROTOCOL_SHARE_BPS,
        bin_id in -2000i32..=2000i32,
    ) {
        prop_assume!(rx > 0 || ry > 0);
        let price_q64 = logic::bin_price_q64(10, bin_id).unwrap();
        let shares = logic::initial_bin_shares(rx, ry, bin_id, price_q64).unwrap();
        let bin = BinSnapshot {
            reserve_x: rx,
            reserve_y: ry,
            total_shares: shares,
        };
        let step = logic::plan_swap_bin(bin, price_q64, x_for_y, rem_in, fee_bps, proto_bps).unwrap();
        prop_assert!(step.used_in <= rem_in);
        prop_assert!(step.next_bin.reserve_x > 0 || step.next_bin.reserve_y > 0);
        prop_assert_eq!(step.next_bin.total_shares, bin.total_shares);
        // Fee rounds up
        let total_fee = (step.lp_fee as u128) + (step.protocol_fee as u128);
        prop_assert!(total_fee * BPS_DENOM >= (step.used_in as u128) * (fee_bps as u128));
        // Constant-sum invariant P * x' + y' >= P * x + y using 192-bit comparison
        let (p0h, p0l) = logic::mul_u128_u64_wide(price_q64, bin.reserve_x);
        let (y0h, y0l) = logic::mul_u128_u64_wide(ONE_Q64, bin.reserve_y);
        let (p1h, p1l) = logic::mul_u128_u64_wide(price_q64, step.next_bin.reserve_x);
        let (y1h, y1l) = logic::mul_u128_u64_wide(ONE_Q64, step.next_bin.reserve_y);
        let add192 = |(h1, l1): (u64, u128), (h2, l2): (u64, u128)| -> (u128, u128) {
            let (lo, carry) = l1.overflowing_add(l2);
            (h1 as u128 + h2 as u128 + carry as u128, lo)
        };
        prop_assert!(add192((p1h, p1l), (y1h, y1l)) >= add192((p0h, p0l), (y0h, y0l)));
    }
}
