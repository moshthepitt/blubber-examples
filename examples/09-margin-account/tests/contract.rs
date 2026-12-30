//! Host-only schema contract, V1->V2 migration proptest, accounting solvency
//! proptest, and incumbent rent comparison benchmarks for `09-margin-account`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use blubber::{Address, Fixed, Schema};
use blubber_example_margin_account::logic::{
    self, HealthTotals, LogicError, MarketParams, PerpState, BPS_DENOM, PRICE_SCALE,
};
use blubber_example_margin_account::{
    migrate_v1_to_v2_bytes, MarginAccountV1, MarginAccountV1Init, MarginAccountV2,
    MarginAccountV2Init, MarginMode, MarketConfig, MarketId, MarketRegistry, PerpPos, SpotPos,
    V1_TO_V2_PREFIX_DELTA,
};
use proptest::prelude::*;
use test_support::assert_ts_contract_matches;
use test_support::bench::{mainnet_rent_lamports, RentTable};

#[test]
fn generated_ts_matches_rustc_contract() {
    assert_ts_contract_matches(
        include_str!("../ts/schema.ts"),
        &[
            MarketRegistry::EXPORT,
            MarginAccountV1::EXPORT,
            MarginAccountV2::EXPORT,
        ],
    );
}

#[test]
fn exact_wire_sizes_and_epochs() {
    assert_eq!(MarketId::SIZE, 2);
    assert_eq!(MarginMode::SIZE, 3);
    assert_eq!(MarketConfig::SIZE, 76);
    assert_eq!(SpotPos::SIZE, 8);
    assert_eq!(PerpPos::SIZE, 24);
    assert_eq!(MarketRegistry::MIN_ACCOUNT_LEN, 85);
    assert_eq!(MarginAccountV1::FIXED_PREFIX_LEN, 67);
    assert_eq!(MarginAccountV1::MIN_ACCOUNT_LEN, 99);
    assert_eq!(MarginAccountV2::FIXED_PREFIX_LEN, 75);
    assert_eq!(MarginAccountV2::MIN_ACCOUNT_LEN, 107);
    assert_eq!(V1_TO_V2_PREFIX_DELTA, 8);
    assert_ne!(
        MarginAccountV1::DISCRIMINATOR,
        MarginAccountV2::DISCRIMINATOR,
        "V1 (epoch 1) and V2 (epoch 2) must have distinct discriminators"
    );
}

#[test]
fn codex_counterexample_regressions() {
    // 1. Rounded spot liquidation maintenance-health invariant:
    // debt_price = coll_price = 500_000, weights = 10_000, bonus = 0, debt = -4, coll = +2:
    // before maint = -2 + 1 = -1; repay 1 / seize 1 gives -2 + 0 = -2 (worse!) -> MUST reject!
    let p_half = MarketParams {
        price_e6: 500_000,
        init_asset_weight_bps: 10_000,
        maint_asset_weight_bps: 10_000,
        init_liab_weight_bps: 10_000,
        maint_liab_weight_bps: 10_000,
        liq_bonus_bps: 0,
    };
    assert_eq!(
        logic::apply_liquidate_spot_pair(-4, 2, 10, 0, p_half, p_half, 1, false),
        Err(LogicError::InvalidLiquidation)
    );
    // Repaying 2 and seizing 2 gives debt = -2 (-1), coll = 0 (0) -> maint = -1 >= -1: SUCCEEDS!
    let (bd, bc, _, _, repay, seize) =
        logic::apply_liquidate_spot_pair(-4, 2, 10, 0, p_half, p_half, 2, false).unwrap();
    assert_eq!((bd, bc, repay, seize), (-2, 0, 2, 2));

    // 2. Healthy, leverage-cap-compliant account MUST NOT get risk-reducing exemption to breach cap:
    let old_h = HealthTotals {
        init_health_e6: 0,
        maint_health_e6: 0,
        equity_e6: 2,
        notional_e6: 3,
        has_positive_collateral: true,
    };
    let new_h = HealthTotals {
        init_health_e6: 0,
        maint_health_e6: 0,
        equity_e6: 1,
        notional_e6: 2,
        has_positive_collateral: true,
    };
    assert!(logic::check_leverage_cap(
        old_h.equity_e6,
        old_h.notional_e6,
        6_000
    ));
    assert!(!logic::check_leverage_cap(
        new_h.equity_e6,
        new_h.notional_e6,
        6_000
    ));
    assert!(!logic::is_risk_reducing_trade_allowed(
        old_h, new_h, 2, 1, 6_000
    ));

    // 3. Final collateral unit (`raw_seize == avail_coll == 1`) exact repay cap:
    let debt_p = MarketParams {
        price_e6: 1_000_000,
        init_asset_weight_bps: 10_000,
        maint_asset_weight_bps: 10_000,
        init_liab_weight_bps: 10_000,
        maint_liab_weight_bps: 10_000,
        liq_bonus_bps: 0,
    };
    let coll_p = MarketParams {
        price_e6: 100_000_000,
        init_asset_weight_bps: 8_000,
        maint_asset_weight_bps: 9_000,
        init_liab_weight_bps: 12_000,
        maint_liab_weight_bps: 11_000,
        liq_bonus_bps: 0,
    };
    let (_, _, _, _, repay_199, seize_199) =
        logic::apply_liquidate_spot_pair(-500, 1, 500, 0, debt_p, coll_p, 199, true).unwrap();
    let (_, _, _, _, repay_200, seize_200) =
        logic::apply_liquidate_spot_pair(-500, 1, 500, 0, debt_p, coll_p, 200, true).unwrap();
    assert_eq!((repay_199, seize_199), (100, 1));
    assert_eq!((repay_200, seize_200), (100, 1));

    // 4. Zero-quote perp fill (`base = 1, price = 500_000` -> `floor == 0`) rejected!
    let z = PerpState {
        base_size: 0,
        quote_entry_e6: 0,
        last_cum_funding_e6: 0,
    };
    assert_eq!(
        logic::apply_trade_perp_pair(z, z, 1, 500_000, 500_000, false, false),
        Err(LogicError::ZeroAmount)
    );
}

#[test]
fn round_a_security_and_edge_case_regressions() {
    // CRITICAL-1: Perp liquidation bonus is strictly capped by `bonus_cap_e6` (0 when bankrupt!).
    let p_sol = MarketParams {
        price_e6: 80_000_000,
        init_asset_weight_bps: 8_000,
        maint_asset_weight_bps: 9_000,
        init_liab_weight_bps: 12_000,
        maint_liab_weight_bps: 11_000,
        liq_bonus_bps: 500,
    };
    let b_perp = PerpState {
        base_size: 1_000_000,
        quote_entry_e6: -100_000_000,
        last_cum_funding_e6: 0,
    };
    let l_perp = PerpState {
        base_size: 0,
        quote_entry_e6: 0,
        last_cum_funding_e6: 0,
    };
    // With bonus_cap_e6 <= 0 (bankrupt borrower), liquidator receives 0 bonus (mark takeover only).
    let (nb0, nl0, taken0) =
        logic::apply_liquidate_perp_pair(b_perp, l_perp, 1_000_000, p_sol, 0).unwrap();
    assert_eq!(taken0, 1_000_000);
    assert_eq!(nb0.quote_entry_e6, -20_000_000); // -100 + 80 - 0 bonus
    assert_eq!(nl0.quote_entry_e6, -80_000_000);
    // With bonus_cap_e6 = 1_500_000 (< raw_bonus = 4_000_000), bonus is capped at 1_500_000.
    let (nb1, nl1, _) =
        logic::apply_liquidate_perp_pair(b_perp, l_perp, 1_000_000, p_sol, 1_500_000).unwrap();
    assert_eq!(nb1.quote_entry_e6, -21_500_000);
    assert_eq!(nl1.quote_entry_e6, -78_500_000);

    // HIGH-1 & Round B/E/H: Flat-perp settlement enforces `min_payout`, per-market segregated
    // `perp_surplus_e6` (zero cross-market leakage), backing cap, and vault solvency!
    let flat_loss = PerpState {
        base_size: 0,
        quote_entry_e6: -2,
        last_cum_funding_e6: 0,
    };
    let (next_p_loss, next_q_loss, next_net_loss, next_surp_loss, amt_loss) =
        logic::apply_flat_perp_self_settle(flat_loss, 1_000, 5_000, 5_000, 0, 0, None).unwrap();
    assert_eq!(
        (
            next_p_loss.quote_entry_e6,
            next_q_loss,
            next_net_loss,
            next_surp_loss,
            amt_loss
        ),
        (0, 998, 4_998, 2, 2)
    );
    // Round E [HIGH-1]: Permissionless realization bounded by `Some(spot_maint)`:
    let big_loss = PerpState {
        base_size: 0,
        quote_entry_e6: -1_700,
        last_cum_funding_e6: 0,
    };
    let (np_part, nq_part, nn_part, ns_part, amt_part) =
        logic::apply_flat_perp_self_settle(big_loss, 0, 5_000, 5_000, 0, 0, Some(1_647)).unwrap();
    assert_eq!(
        (np_part.quote_entry_e6, nq_part, nn_part, ns_part, amt_part),
        (-53, -1_647, 3_353, 1_647, 1_647)
    );
    // Bankrupt account (`spot_maint == 0`) rejected with NothingToSettle (0 fake surplus)!
    assert_eq!(
        logic::apply_flat_perp_self_settle(big_loss, 0, 5_000, 5_000, 0, 0, Some(0)),
        Err(LogicError::NothingToSettle)
    );
    // Winner claims +5 against only 2 market surplus:
    // - with min_payout = 5 (or 3), rejected with InsufficientVaultLiquidity (prevents front-run wipe)!
    let flat_win = PerpState {
        base_size: 0,
        quote_entry_e6: 5,
        last_cum_funding_e6: 0,
    };
    assert_eq!(
        logic::apply_flat_perp_self_settle(flat_win, 100, 4_998, 5_000, 2, 5, None),
        Err(LogicError::InsufficientVaultLiquidity)
    );
    assert_eq!(
        logic::apply_flat_perp_self_settle(flat_win, 100, 4_998, 5_000, 2, 3, None),
        Err(LogicError::InsufficientVaultLiquidity)
    );
    // Round H [HIGH-1]: Cross-market isolation — even with global surplus = 100, a market with
    // `market_perp_surplus_e6 == 0` CANNOT drain another market's surplus!
    assert_eq!(
        logic::apply_flat_perp_self_settle(flat_win, 100, 4_900, 5_000, 0, 1, None),
        Err(LogicError::InsufficientVaultLiquidity)
    );
    // Permissionless backing path cannot touch positive flat claims!
    assert_eq!(
        logic::apply_flat_perp_self_settle(flat_win, 100, 4_998, 5_000, 2, 0, Some(1_000)),
        Err(LogicError::NothingToSettle)
    );
    // - with min_payout = 2 (explicitly consenting to 2 payout + 3 write-off), succeeds!
    let (np_win, next_q_win, next_net_win, next_surp_win, amt_win) =
        logic::apply_flat_perp_self_settle(flat_win, 100, 4_998, 5_000, 2, 2, None).unwrap();
    assert_eq!(
        (
            np_win.quote_entry_e6,
            next_q_win,
            next_net_win,
            next_surp_win,
            amt_win
        ),
        (0, 102, 5_000, 0, 2)
    );
    // Open perp (base != 0) rejected!
    assert_eq!(
        logic::apply_flat_perp_self_settle(b_perp, 100, 5_000, 5_000, 0, 0, None),
        Err(LogicError::NothingToSettle)
    );

    // HIGH-2 & Round C: Organic ETH ($1,670, maint_asset_w = 9_000, liq_bonus = 500) / USDC dust
    // converts 1 micro-ETH at exact fair price `repay_for_one = 1,591` micro-USDC (leaving +11 USDC!).
    let usdc_p = MarketParams {
        price_e6: 1_000_000,
        init_asset_weight_bps: 10_000,
        maint_asset_weight_bps: 10_000,
        init_liab_weight_bps: 10_000,
        maint_liab_weight_bps: 10_000,
        liq_bonus_bps: 0,
    };
    let eth_p = MarketParams {
        price_e6: 1_670_000_000,
        init_asset_weight_bps: 8_000,
        maint_asset_weight_bps: 9_000,
        init_liab_weight_bps: 12_000,
        maint_liab_weight_bps: 11_000,
        liq_bonus_bps: 500,
    };
    let (bd, bc, ld, lc, repay, seize) =
        logic::apply_liquidate_spot_pair(-1_580, 1, 10_000, 0, usdc_p, eth_p, 10_000, true)
            .unwrap();
    assert_eq!((bd, bc, ld, lc, repay, seize), (11, 0, 8_409, 1, 1_591, 1));
    // Partial dust repay below fair `repay_for_one` (1,590 < 1,591) rejected!
    assert_eq!(
        logic::apply_liquidate_spot_pair(-1_580, 1, 10_000, 0, usdc_p, eth_p, 1_590, true),
        Err(LogicError::InvalidLiquidation)
    );

    // Round C [HIGH]: perp_health_contribution clamps maint_e6 <= 0 (unsettled positive perp PnL
    // offsets its own maint_req but never spills positive maint into shielding spot borrows!).
    let flat_pos = PerpState {
        base_size: 0,
        quote_entry_e6: 3_200_000_000,
        last_cum_funding_e6: 0,
    };
    let flat_h = logic::perp_health_contribution(flat_pos, p_sol, 0);
    assert_eq!(
        (flat_h.init_e6, flat_h.maint_e6, flat_h.equity_e6),
        (0, 0, 3_200_000_000)
    );

    // Round C/D [MEDIUM-a]: Flooring boundary (`1` micro-ETH @ `$1,671.111` vs `-1,503` micro-USDC)
    // applies 5% bonus ONLY to `-1,503` repaid debt and 0% bonus to surplus -> `repay = 1,596` (+93)!
    let eth_bound_p = MarketParams {
        price_e6: 1_671_111_000,
        ..eth_p
    };
    let (bbd, bbc, _, _, brepay, bseize) =
        logic::apply_liquidate_spot_pair(-1_503, 1, 10_000, 0, usdc_p, eth_bound_p, 10_000, true)
            .unwrap();
    assert_eq!((bbd, bbc, brepay, bseize), (93, 0, 1_596, 1));

    // Round C/D [MEDIUM-b]: Multi-debt pure-spot (`1` micro-ETH vs `-900` USDC, and `0` USDC variant)
    // applies bonus ONLY to repaid quote debt and 0% oracle price to positive `spots[USDC]` surplus!
    let (mbd, mbc, _, _, mrepay, mseize) =
        logic::apply_liquidate_spot_pair(-900, 1, 10_000, 0, usdc_p, eth_p, 10_000, true).unwrap();
    assert_eq!((mbd, mbc, mrepay, mseize), (725, 0, 1_625, 1));
    let (zbd, zbc, _, _, zrepay, zseize) =
        logic::apply_liquidate_spot_pair(0, 1, 10_000, 0, usdc_p, eth_p, 10_000, true).unwrap();
    assert_eq!((zbd, zbc, zrepay, zseize), (1_670, 0, 1_670, 1));
    // Non-quote conversion (`allow_convert_to_quote == false`) still rejects `borrower_debt == 0`!
    assert_eq!(
        logic::apply_liquidate_spot_pair(0, 1, 10_000, 0, usdc_p, eth_p, 10_000, false),
        Err(LogicError::InvalidLiquidation)
    );

    // Round C/D [MEDIUM-c]: 0%-weight collateral (`1` atom @ $1.00 = price_e6 1e12, 20% bonus, -1 USDC)
    // rejects `max_repay = 1` AND `999_999` (bonus ONLY on -1 debt, 0% on surplus -> exact `1_000_000`!).
    let zero_w_p = MarketParams {
        price_e6: 1_000_000_000_000,
        init_asset_weight_bps: 0,
        maint_asset_weight_bps: 0,
        init_liab_weight_bps: 12_000,
        maint_liab_weight_bps: 11_000,
        liq_bonus_bps: 2_000,
    };
    assert_eq!(
        logic::apply_liquidate_spot_pair(-1, 1, 2_000_000, 0, usdc_p, zero_w_p, 1, true),
        Err(LogicError::InvalidLiquidation)
    );
    assert_eq!(
        logic::apply_liquidate_spot_pair(-1, 1, 2_000_000, 0, usdc_p, zero_w_p, 999_999, true),
        Err(LogicError::InvalidLiquidation)
    );
    let (wbd, wbc, _, _, wrepay, wseize) =
        logic::apply_liquidate_spot_pair(-1, 1, 2_000_000, 0, usdc_p, zero_w_p, 1_000_000, true)
            .unwrap();
    assert_eq!((wbd, wbc, wrepay, wseize), (999_999, 0, 1_000_000, 1));

    // Round D/E [HIGH]: Compound double-bonus ping-pong (`100` COLL @ $1.00/atom 20% bonus vs
    // `-$70` DEBT 20% bonus, `0` USDC) charges exact `$1.00/atom` (0% bonus, $0 equity loss) on Leg 1!
    let coll_20 = MarketParams {
        price_e6: 1_000_000_000_000, // $1.00/atom
        init_asset_weight_bps: 6_000,
        maint_asset_weight_bps: 7_000,
        init_liab_weight_bps: 14_000,
        maint_liab_weight_bps: 13_000,
        liq_bonus_bps: 2_000,
    };
    let (pbd, pbc, _, _, prepay, pseize) =
        logic::apply_liquidate_spot_pair(0, 100, 5_000_000, 0, usdc_p, coll_20, 2_000_000, true)
            .unwrap();
    assert_eq!((pbd, pbc, prepay, pseize), (2_000_000, 98, 2_000_000, 2));

    // Round E [HIGH-2]: Multi-atom oracle (0% bonus) conversion of 0%-weight MEME ($1.00 & $0.10)
    // converts $200 worth in 1 single call with 0 overpayment!
    let meme_1 = MarketParams {
        price_e6: 1_000_000, // $1.00
        init_asset_weight_bps: 0,
        maint_asset_weight_bps: 0,
        init_liab_weight_bps: 12_000,
        maint_liab_weight_bps: 11_000,
        liq_bonus_bps: 500,
    };
    let (m1_bd, m1_bc, _, _, m1_repay, m1_seize) = logic::apply_liquidate_spot_pair(
        0,
        1_000_000_000,
        500_000_000,
        0,
        usdc_p,
        meme_1,
        200_000_000,
        true,
    )
    .unwrap();
    assert_eq!(
        (m1_bd, m1_bc, m1_repay, m1_seize),
        (200_000_000, 800_000_000, 200_000_000, 200_000_000)
    );
    let meme_10c = MarketParams {
        price_e6: 100_000, // $0.10
        ..meme_1
    };
    let (mc_bd, mc_bc, _, _, mc_repay, mc_seize) = logic::apply_liquidate_spot_pair(
        0,
        10_000_000_000,
        500_000_000,
        0,
        usdc_p,
        meme_10c,
        200_000_000,
        true,
    )
    .unwrap();
    assert_eq!(
        (mc_bd, mc_bc, mc_repay, mc_seize),
        (200_000_000, 8_000_000_000, 200_000_000, 2_000_000_000)
    );

    // MEDIUM-1: apply_settle_pnl_pair settles large i128 funding delta without premature i64 overflow!
    let edge_loser = PerpState {
        base_size: 1_000_000,
        quote_entry_e6: i64::MIN + 100,
        last_cum_funding_e6: 0,
    };
    let edge_winner = PerpState {
        base_size: -1_000_000,
        quote_entry_e6: i64::MAX - 100,
        last_cum_funding_e6: 0,
    };
    let (nl, nw, nlq, nwq, settled) = logic::apply_settle_pnl_pair(
        edge_loser,
        edge_winner,
        10_000,
        0,
        10_000,
        1_000_000,
        500, // loser funding delta = -500 -> loser_pre_q = i64::MIN - 400 (overflows i64 before +600!)
        600,
    )
    .unwrap();
    assert_eq!(settled, 600);
    assert_eq!(nl.quote_entry_e6, i64::MIN + 200);
    assert_eq!(nw.quote_entry_e6, i64::MAX - 200);
    assert_eq!((nlq, nwq), (9_400, 600));
    // validate_funding_step rejects |diff| > price_e6!
    assert_eq!(
        logic::validate_funding_step(0, 10_001, 10_000),
        Err(LogicError::InvalidMarketParams)
    );
    assert!(logic::validate_funding_step(0, -10_000, 10_000).is_ok());

    // LOW-1a: migrate_v1_to_v2_bytes leaves non-V1 / CPI-locked buffers byte-for-byte untouched on Err!
    let mut bad_buf = vec![0xAAu8; 160];
    let bad_snap = bad_buf.clone();
    assert!(migrate_v1_to_v2_bytes(&mut bad_buf).is_err());
    assert_eq!(bad_buf, bad_snap);

    let v1_init = MarginAccountV1Init {
        registry: Address::new_from_array([0x11; 32]),
        owner: Address::new_from_array([0x22; 32]),
        subaccount_id: 0,
        bump: 254,
        spots: &[],
        perps: &[],
        label: "locked",
    };
    let v1_len = 16usize + MarginAccountV1::measure(&v1_init).unwrap() as usize;
    let mut locked_buf = vec![0u8; v1_len + V1_TO_V2_PREFIX_DELTA as usize];
    MarginAccountV1::init(&mut locked_buf, v1_init).unwrap();
    locked_buf[13] = 0x02; // Set FLAG_CPI_LOCK in Blubber envelope header
    let locked_snap = locked_buf.clone();
    assert!(migrate_v1_to_v2_bytes(&mut locked_buf).is_err());
    assert_eq!(locked_buf, locked_snap);

    // LOW-1b: 0%-weight spot token (nominal equity > 0, maint < 0) cannot bypass off-oracle guard!
    let old_zero_w = HealthTotals {
        init_health_e6: -20_000_000,
        maint_health_e6: -10_000_000,
        equity_e6: 90_000_000,
        notional_e6: 100_000_000,
        has_positive_collateral: true,
    };
    let new_zero_w = HealthTotals {
        init_health_e6: -15_000_000,
        maint_health_e6: -5_000_000, // still < 0!
        equity_e6: 85_000_000,       // bled $5 off-oracle, even though nominal equity > 0!
        notional_e6: 0,
        has_positive_collateral: true,
    };
    assert!(!logic::is_risk_reducing_trade_allowed(
        old_zero_w, new_zero_w, 1_000_000, 0, 0
    ));
}

proptest! {
    #[test]
    fn v1_to_v2_inplace_migration_preserves_0_to_40_positions(
        subaccount_id in any::<u16>(),
        bump in any::<u8>(),
        spots_raw in prop::collection::btree_map(0u16..64, any::<i64>().prop_filter("nonzero", |&v| v != 0), 0..=20),
        perps_raw in prop::collection::btree_map(1u16..64, (any::<i64>(), any::<i64>(), any::<i64>()), 0..=20),
        label in "[a-zA-Z0-9_-]{0,64}",
    ) {
        let registry = Address::new_from_array([0x11; 32]);
        let owner = Address::new_from_array([0x22; 32]);
        let spots: Vec<(MarketId, SpotPos)> = spots_raw
            .iter()
            .map(|(&k, &bal)| (MarketId(k), SpotPos { balance: bal }))
            .collect();
        let perps: Vec<(MarketId, PerpPos)> = perps_raw
            .iter()
            .map(|(&k, &(b, q, f))| (MarketId(k), PerpPos {
                base_size: b,
                quote_entry_e6: q,
                last_cum_funding_e6: f,
            }))
            .collect();

        let init = MarginAccountV1Init {
            registry,
            owner,
            subaccount_id,
            bump,
            spots: &spots,
            perps: &perps,
            label: &label,
        };
        let v1_len = 16usize + MarginAccountV1::measure(&init).unwrap() as usize;
        let mut buf = vec![0u8; v1_len];
        let old_used = MarginAccountV1::init(&mut buf, init).unwrap();
        prop_assert_eq!(old_used as usize, v1_len);

        // Pre-grow by exact +8 B delta and migrate in place via shared program helper.
        buf.resize(v1_len + V1_TO_V2_PREFIX_DELTA as usize, 0);
        let new_used = migrate_v1_to_v2_bytes(&mut buf).unwrap();
        prop_assert_eq!(new_used, old_used + V1_TO_V2_PREFIX_DELTA);

        let v2 = MarginAccountV2::open_verified(&buf).unwrap();
        prop_assert_eq!(v2.registry(), registry);
        prop_assert_eq!(v2.owner(), owner);
        prop_assert_eq!(v2.subaccount_id(), subaccount_id);
        prop_assert_eq!(v2.bump(), bump);
        prop_assert_eq!(v2.margin_mode().unwrap(), MarginMode::Cross);
        prop_assert_eq!(v2.max_margin_ratio_bps(), 0);
        prop_assert!(!v2.reduce_only().unwrap());
        prop_assert_eq!(v2.liquidation_count(), 0);
        prop_assert_eq!(v2.label().unwrap(), label.as_str());

        let v2_spots = v2.spots().unwrap();
        prop_assert_eq!(v2_spots.len().unwrap() as usize, spots.len());
        for (k, v) in &spots {
            prop_assert_eq!(v2_spots.get(k).unwrap(), Some(*v));
        }

        let v2_perps = v2.perps().unwrap();
        prop_assert_eq!(v2_perps.len().unwrap() as usize, perps.len());
        for (k, v) in &perps {
            prop_assert_eq!(v2_perps.get(k).unwrap(), Some(*v));
        }
    }

    #[test]
    fn spot_deposit_withdraw_conservation_and_health_ordering(
        ops in prop::collection::vec((0u8..4, any::<bool>(), 1u64..1_000_000), 1..40),
        price_e6 in 1_000u64..500_000_000u64,
    ) {
        let params = MarketParams {
            price_e6,
            init_asset_weight_bps: 8_000,
            maint_asset_weight_bps: 9_000,
            init_liab_weight_bps: 12_000,
            maint_liab_weight_bps: 11_000,
            liq_bonus_bps: 500,
        };
        prop_assert!(logic::validate_market_params(params).is_ok());

        let mut net_balance = 0u64;
        let mut users: BTreeMap<u8, i64> = BTreeMap::new();
        for (u, is_dep, amt) in ops {
            let bal = *users.get(&u).unwrap_or(&0);
            if is_dep {
                if let Ok((nb, nn)) = logic::apply_deposit(bal, net_balance, amt) {
                    users.insert(u, nb);
                    net_balance = nn;
                }
            } else if let Ok((nb, nn)) = logic::apply_withdraw(bal, net_balance, amt, false) {
                users.insert(u, nb);
                net_balance = nn;
            }
            let sum_bal: i128 = users.values().map(|&b| i128::from(b)).sum();
            prop_assert_eq!(sum_bal, i128::from(net_balance));
            for &b in users.values() {
                let h = logic::spot_health_contribution(b, params);
                prop_assert!(h.init_e6 <= h.maint_e6);
            }
        }
    }

    #[test]
    fn perp_trade_funding_and_settle_pnl_conservation(
        base_qty in 1u64..100_000_000u64,
        entry_price in 1_000_000u64..500_000_000u64,
        mark_price in 1_000_000u64..500_000_000u64,
        cum_funding in -5_000_000i64..5_000_000i64,
    ) {
        let zero = PerpState {
            base_size: 0,
            quote_entry_e6: 0,
            last_cum_funding_e6: 0,
        };
        let (long_p, short_p) = logic::apply_trade_perp_pair(
            zero,
            zero,
            base_qty,
            entry_price,
            entry_price,
            false,
            false,
        )
        .unwrap();
        prop_assert_eq!(long_p.base_size + short_p.base_size, 0);
        prop_assert_eq!(long_p.quote_entry_e6 + short_p.quote_entry_e6, 0);

        let df_long = logic::perp_funding_delta_i128(long_p.base_size, cum_funding, 0);
        let df_short = logic::perp_funding_delta_i128(short_p.base_size, cum_funding, 0);
        prop_assert!(df_long + df_short <= 0);

        let long_funded = logic::settle_perp_funding(long_p, cum_funding).unwrap();
        let short_funded = logic::settle_perp_funding(short_p, cum_funding).unwrap();
        let long_pnl = logic::perp_mark_pnl(long_funded.base_size, long_funded.quote_entry_e6, mark_price);
        let short_pnl = logic::perp_mark_pnl(short_funded.base_size, short_funded.quote_entry_e6, mark_price);
        prop_assert!(long_pnl + short_pnl <= 0);

        // If long is profitable, trying to settle with long as loser MUST fail (zero false drain).
        if long_pnl >= 0 {
            prop_assert!(logic::apply_settle_pnl_pair(
                long_p, short_p, 10_000_000, 10_000_000, 10_000_000, mark_price, cum_funding, u64::MAX
            ).is_err());
        }
        // If one side lost and the other won, settlement respects backing cap and preserves BOTH accounts' exact equity.
        if long_pnl < 0 && short_pnl > 0 {
            let (nl, nw, nlq, nwq, settled) = logic::apply_settle_pnl_pair(
                long_p, short_p, 50_000_000, 50_000_000, 50_000_000, mark_price, cum_funding, u64::MAX
            ).unwrap();
            prop_assert!(settled > 0 && settled <= 50_000_000);
            prop_assert_eq!(nlq + nwq, 100_000_000);
            let nl_pnl = logic::perp_mark_pnl(nl.base_size, nl.quote_entry_e6, mark_price);
            let nw_pnl = logic::perp_mark_pnl(nw.base_size, nw.quote_entry_e6, mark_price);
            prop_assert_eq!(nl_pnl + i128::from(nlq), long_pnl + 50_000_000);
            prop_assert_eq!(nw_pnl + i128::from(nwq), short_pnl + 50_000_000);
            // Zero backing blocks settlement completely.
            prop_assert!(logic::apply_settle_pnl_pair(
                long_p, short_p, 50_000_000, 50_000_000, 0, mark_price, cum_funding, u64::MAX
            ).is_err());
        }
    }

    #[test]
    fn perp_liquidation_is_zero_sum_and_never_worsens_borrower_maint_health(
        base_size in -50_000_000i64..50_000_000i64,
        quote_entry in -5_000_000_000i64..5_000_000_000i64,
        takeover in 1u64..50_000_000u64,
        price_e6 in 1_000_000u64..500_000_000u64,
    ) {
        prop_assume!(base_size != 0);
        let p = MarketParams {
            price_e6,
            init_asset_weight_bps: 8_000,
            maint_asset_weight_bps: 9_000,
            init_liab_weight_bps: 12_000,
            maint_liab_weight_bps: 11_000,
            liq_bonus_bps: 500,
        };
        let b = PerpState { base_size, quote_entry_e6: quote_entry, last_cum_funding_e6: 0 };
        let l = PerpState { base_size: 0, quote_entry_e6: 0, last_cum_funding_e6: 0 };
        let h_before = logic::perp_health_contribution(b, p, 0);
        let (nb, nl, taken) =
            logic::apply_liquidate_perp_pair(b, l, takeover, p, i128::MAX).unwrap();
        let h_after = logic::perp_health_contribution(nb, p, 0);
        prop_assert!(taken > 0);
        prop_assert_eq!(i128::from(nb.base_size) + i128::from(nl.base_size), i128::from(base_size));
        prop_assert_eq!(i128::from(nb.quote_entry_e6) + i128::from(nl.quote_entry_e6), i128::from(quote_entry));
        prop_assert!(h_after.maint_e6 >= h_before.maint_e6);
    }
}

fn measure_v2_size(spot_count: usize, perp_count: usize, label: &str) -> usize {
    let spots: Vec<(MarketId, SpotPos)> = (0..spot_count)
        .map(|i| (MarketId(i as u16), SpotPos { balance: 1_000_000 }))
        .collect();
    let perps: Vec<(MarketId, PerpPos)> = (0..perp_count)
        .map(|i| {
            (
                MarketId((i + 1) as u16),
                PerpPos {
                    base_size: 1_000_000,
                    quote_entry_e6: -100_000_000,
                    last_cum_funding_e6: 0,
                },
            )
        })
        .collect();
    let init = MarginAccountV2Init {
        registry: Address::new_from_array([1; 32]),
        owner: Address::new_from_array([2; 32]),
        subaccount_id: 0,
        bump: 255,
        margin_mode: MarginMode::Cross,
        max_margin_ratio_bps: 0,
        reduce_only: false,
        liquidation_count: 0,
        spots: &spots,
        perps: &perps,
        label,
    };
    16 + MarginAccountV2::measure(&init).unwrap() as usize
}

#[test]
fn incumbent_rent_comparison_table() {
    // Incumbent fixed account sizes (mainnet Solana rent: (bytes + 128) * 6,960 lamports):
    const DRIFT_USER_BYTES: usize = 4_376; // Drift v2/v3 fixed User PDA (8 spot + 8 perp + 32 orders)
    const KAMINO_OBLIGATION_BYTES: usize = 3_344; // Kamino Lend fixed Obligation PDA
    const MARGINFI_ACCOUNT_BYTES: usize = 2_312; // Marginfi fixed MarginfiAccount PDA
    const MANGO_V4_EMPTY_BYTES: usize = 520; // Mango v4 empty fixed header (+ fixed slot arrays)
    const JUPITER_PERP_POS_BYTES: usize = 216; // Jupiter Perps isolated Position PDA per position

    let empty = measure_v2_size(0, 0, "");
    let pos1 = measure_v2_size(1, 0, "");
    let pos4 = measure_v2_size(2, 2, "");
    let pos8 = measure_v2_size(4, 4, "");
    let pos20 = measure_v2_size(10, 10, "");
    let pos30 = measure_v2_size(15, 15, "");

    assert_eq!(empty, 107);
    assert_eq!(pos1, 117);
    assert_eq!(pos4, 179);
    assert_eq!(pos8, 251);
    assert_eq!(pos20, 467);
    assert_eq!(pos30, 647);

    let mut table = RentTable::new("09-margin-account vs Incumbents (Mainnet Rent)");
    table.row(
        "Empty account vs Drift (4,376 B)",
        empty,
        mainnet_rent_lamports(empty),
        DRIFT_USER_BYTES,
        mainnet_rent_lamports(DRIFT_USER_BYTES),
    );
    table.row(
        "1 pos (1 spot) vs Drift",
        pos1,
        mainnet_rent_lamports(pos1),
        DRIFT_USER_BYTES,
        mainnet_rent_lamports(DRIFT_USER_BYTES),
    );
    table.row(
        "4 pos (2 spot + 2 perp) vs Marginfi",
        pos4,
        mainnet_rent_lamports(pos4),
        MARGINFI_ACCOUNT_BYTES,
        mainnet_rent_lamports(MARGINFI_ACCOUNT_BYTES),
    );
    table.row(
        "8 pos (4 spot + 4 perp) vs Kamino",
        pos8,
        mainnet_rent_lamports(pos8),
        KAMINO_OBLIGATION_BYTES,
        mainnet_rent_lamports(KAMINO_OBLIGATION_BYTES),
    );
    table.row(
        "20 pos (10 spot + 10 perp) vs Jupiter Perps (20 PDAs)",
        pos20,
        mainnet_rent_lamports(pos20),
        20 * JUPITER_PERP_POS_BYTES,
        20 * mainnet_rent_lamports(JUPITER_PERP_POS_BYTES),
    );
    table.row(
        "30 pos (15 spot + 15 perp) vs Drift (capped at 16)",
        pos30,
        mainnet_rent_lamports(pos30),
        DRIFT_USER_BYTES,
        mainnet_rent_lamports(DRIFT_USER_BYTES),
    );
    table.row(
        "Empty account vs Mango v4 header (520 B)",
        empty,
        mainnet_rent_lamports(empty),
        MANGO_V4_EMPTY_BYTES,
        mainnet_rent_lamports(MANGO_V4_EMPTY_BYTES),
    );

    println!("{}", table.render_markdown());
    // Drift empty ratio: (4376 + 128) / (107 + 128) = 4504 / 235 = 19.16x cheaper!
    assert!(mainnet_rent_lamports(DRIFT_USER_BYTES) / mainnet_rent_lamports(empty) >= 19);
    // Keep unused imports clean for BPS_DENOM/PRICE_SCALE sanity check:
    assert_eq!(BPS_DENOM, 10_000);
    assert_eq!(PRICE_SCALE, 1_000_000);
}
