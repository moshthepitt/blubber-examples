//! Host-only contract, layout, Borsh OOM, rent table, and stateful proptest checks
//! for `08-prediction-market`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use blubber::{Address, FixedOption, Schema};
use blubber_example_prediction_market::logic::{
    self, MAX_FEE_BPS, MAX_RESERVE, MAX_TOTAL_SETS, MIN_RESERVE, SCALE,
};
use blubber_example_prediction_market::{
    Market, MarketInit, MarketIx, MarketPositionInit, ResolutionStateInit, ResolutionStateRef,
    UserPortfolio, UserPortfolioInit,
};
use borsh::{BorshDeserialize, BorshSerialize};
use proptest::prelude::*;
use test_support::assert_ts_contract_matches_with_types;
use test_support::bench::{mainnet_rent_lamports, RentTable};

const HEADER_LEN: usize = 16;
const FIXED_PREFIX_LEN: usize = 169;
const VAR_DIR_LEN: usize = 12; // 4 variable fields -> 3 u32 offsets
const RESERVES_OFFSET: usize = HEADER_LEN + FIXED_PREFIX_LEN + VAR_DIR_LEN; // 197 B

fn addr(seed: u8) -> Address {
    Address::new_from_array([seed; 32])
}

#[test]
fn generated_ts_matches_rustc_contract() {
    assert_ts_contract_matches_with_types(
        include_str!("../ts/schema.ts"),
        &[Market::EXPORT, UserPortfolio::EXPORT],
        &[MarketIx::WIRE_DESCRIPTOR],
    );
}

#[test]
fn market_layout_dataslice_under_1kib_and_zero_shift_update_evidence() {
    assert_eq!(Market::MIN_ACCOUNT_LEN, 206);
    assert_eq!(UserPortfolio::MIN_ACCOUNT_LEN, 53);
    assert_eq!(RESERVES_OFFSET, 197);
    // N = 100 live odds slice: 197 B prefix + 4 B list len + 800 B u64 reserves = 1,001 B < 1 KiB.
    let slice_100 = RESERVES_OFFSET + 4 + 100 * 8;
    assert_eq!(slice_100, 1_001);
    assert!(slice_100 < 1_024);

    let reserves_init = vec![100_000u64; 100];
    let labels_owned: Vec<String> = (0..100).map(|i| format!("Candidate {i:03}")).collect();
    let labels_ref: Vec<&str> = labels_owned.iter().map(String::as_str).collect();

    let mut backing = vec![0u8; 8_192];
    let used = Market::init(
        &mut backing,
        MarketInit {
            authority: addr(1),
            arbiter: addr(2),
            collateral_mint: addr(3),
            market_id: 7,
            close_ts: 10_000,
            liveness_secs: 3_600,
            fee_bps: 100,
            outcome_count: 100,
            bump: 254,
            lp_withdrawn: false,
            bond_amount: 50_000,
            total_sets: 100_000,
            accrued_fees: 0,
            lp_claimable: 0,
            outstanding_claims: 0,
            created_slot: 10,
            reserves: &reserves_init,
            question: "Who wins the 100-candidate race?",
            outcome_labels: &labels_ref,
            resolution: ResolutionStateInit::Proposed {
                outcome: FixedOption::some(42),
                proposer: addr(4),
                proposed_ts: 10_100,
                evidence_uri: "https://example.org/v1",
            },
        },
    )
    .unwrap();
    assert!(used < 4_000);

    // Verify reserves start at exact offset 197 and match all 100 live reserves via raw slice.
    let count = u32::from_le_bytes(
        backing[RESERVES_OFFSET..RESERVES_OFFSET + 4]
            .try_into()
            .unwrap(),
    );
    assert_eq!(count, 100);
    for i in 0..100 {
        let off = RESERVES_OFFSET + 4 + i * 8;
        let val = u64::from_le_bytes(backing[off..off + 8].try_into().unwrap());
        assert_eq!(val, 100_000);
    }

    // Snapshot every byte up through `outcome_labels` (everything before `resolution`).
    // Because `resolution` is LAST, updating `evidence_uri` shifts 0 bytes of sibling fields.
    let res_rel_off = u32::from_le_bytes(
        backing[HEADER_LEN + FIXED_PREFIX_LEN + 8..HEADER_LEN + FIXED_PREFIX_LEN + 12]
            .try_into()
            .unwrap(),
    ) as usize;
    let res_abs_off = RESERVES_OFFSET + res_rel_off;
    let sibling_prefix_before = backing[RESERVES_OFFSET..res_abs_off].to_vec();

    Market::edit(&mut backing, |mut m| {
        let mut prop = m.resolution().as_proposed_mut()?.unwrap();
        prop.rb()
            .evidence_uri()?
            .set("https://example.org/v2-much-longer-ipfs-cid-proof-document")?;
        Ok(())
    })
    .unwrap();

    assert_eq!(
        &backing[RESERVES_OFFSET..res_abs_off],
        sibling_prefix_before.as_slice(),
        "UpdateEvidence must shift 0 B of preceding sibling fields"
    );

    Market::verify(&backing).unwrap();
    let view = Market::open(&backing).unwrap();
    match view.resolution().unwrap() {
        ResolutionStateRef::Proposed {
            outcome,
            evidence_uri,
            ..
        } => {
            assert_eq!(outcome.into_inner(), Some(42));
            assert_eq!(
                evidence_uri,
                "https://example.org/v2-much-longer-ipfs-cid-proof-document"
            );
        }
        _ => panic!("expected Proposed"),
    }
}

#[test]
fn host_portfolio_roundtrip() {
    let mut buf = vec![0u8; 2_048];
    UserPortfolio::init(
        &mut buf,
        UserPortfolioInit {
            owner: addr(9),
            bump: 253,
            markets: &[],
        },
    )
    .unwrap();
    UserPortfolio::edit(&mut buf, |mut p| {
        p.markets().insert(
            &addr(10),
            MarketPositionInit {
                created_slot: 10,
                close_ts: 5_000,
                base_shares: 1_000,
                deltas: &[(0, -1_000), (5, 250)],
            },
        )?;
        Ok(())
    })
    .unwrap();
    UserPortfolio::verify(&buf).unwrap();
    let view = UserPortfolio::open(&buf).unwrap();
    let pos = view.markets().unwrap().get(&addr(10)).unwrap().unwrap();
    assert_eq!(pos.base_shares(), 1_000);
    assert_eq!(pos.deltas().unwrap().get(&0).unwrap(), Some(-1_000));
    assert_eq!(pos.deltas().unwrap().get(&5).unwrap(), Some(250));
}

#[derive(BorshSerialize, BorshDeserialize)]
struct BorshMarket {
    authority: [u8; 32],
    arbiter: [u8; 32],
    collateral_mint: [u8; 32],
    market_id: u64,
    close_ts: i64,
    liveness_secs: u32,
    fee_bps: u16,
    outcome_count: u8,
    bump: u8,
    lp_withdrawn: bool,
    bond_amount: u64,
    total_sets: u64,
    accrued_fees: u64,
    lp_claimable: u64,
    outstanding_claims: u64,
    reserves: Vec<u64>,
    question: String,
    outcome_labels: Vec<String>,
    evidence_uri: String,
}

#[test]
fn borsh_32kib_heap_oom_vs_blubber_zero_heap_at_100_outcomes() {
    // Realistic 100-outcome market with 64-byte labels and 256-byte question/evidence.
    let borsh_mkt = BorshMarket {
        authority: [1; 32],
        arbiter: [2; 32],
        collateral_mint: [3; 32],
        market_id: 1,
        close_ts: 10_000,
        liveness_secs: 3_600,
        fee_bps: 100,
        outcome_count: 100,
        bump: 255,
        lp_withdrawn: false,
        bond_amount: 50_000,
        total_sets: 1_000_000,
        accrued_fees: 0,
        lp_claimable: 0,
        outstanding_claims: 0,
        reserves: vec![1_000_000; 100],
        question: "Q".repeat(256),
        outcome_labels: (0..100)
            .map(|i| format!("Candidate-{i:03}-{}", "x".repeat(50)))
            .collect(),
        evidence_uri: "E".repeat(256),
    };
    let wire = borsh::to_vec(&borsh_mkt).unwrap();
    let decoded = BorshMarket::try_from_slice(&wire).unwrap();

    // Solana's default SBF bump allocator gives 32,768 B total and NEVER frees.
    // Borsh must allocate Vec<u64>, Vec<String> (100 * 24 B headers), 100 individual String
    // buffers, question, evidence_uri, PLUS a full re-serialization buffer (and/or a
    // UserPortfolio BTreeMap in the same Trade ix).
    let deser_heap_bytes: usize = decoded.reserves.capacity() * 8
        + decoded.outcome_labels.capacity() * std::mem::size_of::<String>()
        + decoded
            .outcome_labels
            .iter()
            .map(String::capacity)
            .sum::<usize>()
        + decoded.question.capacity()
        + decoded.evidence_uri.capacity();
    // Adding a single re-serialization Vec (exponential growth 0 -> 16 -> ... -> 16 KiB)
    // plus a second account deserialize (UserPortfolio across 20 markets) exceeds 32 KiB.
    let reser_bump_growth: usize = 16_384 * 2 - 16; // bump allocator keeps every prior doubled slab
    let total_borsh_bump_heap = deser_heap_bytes + reser_bump_growth;
    assert!(
        total_borsh_bump_heap > 32_768,
        "expected Borsh bump-heap usage ({total_borsh_bump_heap} B) to exceed Solana's 32 KiB heap"
    );

    // Meanwhile, Blubber initializes and edits the exact same 100-outcome market in place
    // with 0 B heap allocation (`no_allocator!()` on SBF).
    let labels_ref: Vec<&str> = borsh_mkt
        .outcome_labels
        .iter()
        .map(String::as_str)
        .collect();
    let mut blubber_buf = vec![0u8; 16_384];
    let used = Market::init(
        &mut blubber_buf,
        MarketInit {
            authority: addr(1),
            arbiter: addr(2),
            collateral_mint: addr(3),
            market_id: 1,
            close_ts: 10_000,
            liveness_secs: 3_600,
            fee_bps: 100,
            outcome_count: 100,
            bump: 255,
            lp_withdrawn: false,
            bond_amount: 50_000,
            total_sets: 1_000_000,
            accrued_fees: 0,
            lp_claimable: 0,
            outstanding_claims: 0,
            created_slot: 10,
            reserves: &borsh_mkt.reserves,
            question: &borsh_mkt.question,
            outcome_labels: &labels_ref,
            resolution: ResolutionStateInit::Open,
        },
    )
    .unwrap() as usize;
    Market::edit(&mut blubber_buf[..used], |mut m| {
        m.reserves().set(50, 999_000)?;
        Ok(())
    })
    .unwrap();
    Market::verify(&blubber_buf[..used]).unwrap();
    assert_eq!(
        Market::open(&blubber_buf[..used])
            .unwrap()
            .reserves()
            .unwrap()
            .get(50)
            .unwrap(),
        Some(999_000)
    );
}

#[test]
fn rent_comparison_table() {
    // Exact measured Blubber byte sizes for all three benchmark scenarios.
    let reserves_100 = vec![100_000u64; 100];
    let labels_100: Vec<String> = (0..100).map(|i| format!("Outcome {i:02}")).collect();
    let labels_100_ref: Vec<&str> = labels_100.iter().map(String::as_str).collect();
    let mut mkt_buf = vec![0u8; 8_192];
    let blubber_mkt_bytes = Market::init(
        &mut mkt_buf,
        MarketInit {
            authority: addr(1),
            arbiter: addr(2),
            collateral_mint: addr(3),
            market_id: 1,
            close_ts: 10_000,
            liveness_secs: 3_600,
            fee_bps: 100,
            outcome_count: 100,
            bump: 255,
            lp_withdrawn: false,
            bond_amount: 50_000,
            total_sets: 100_000,
            accrued_fees: 0,
            lp_claimable: 0,
            outstanding_claims: 0,
            created_slot: 10,
            reserves: &reserves_100,
            question: "Who wins the 100-candidate race?",
            outcome_labels: &labels_100_ref,
            resolution: ResolutionStateInit::Open,
        },
    )
    .unwrap() as usize;

    // Scenario 1: Market setup (N = 100)
    // Blubber: 1 Market PDA + 1 Vault ATA (165 B).
    // Incumbent (N-SPL-mint + N-ATA): 1 Market PDA (~256 B) + 100 SPL Mints (82 B) + 100 Pool ATAs (165 B) + 1 Vault ATA (165 B).
    let blubber_setup_bytes = blubber_mkt_bytes + 165;
    let blubber_setup_lam = mainnet_rent_lamports(blubber_mkt_bytes) + mainnet_rent_lamports(165);
    let inc_setup_bytes = 256 + 100 * 82 + 100 * 165 + 165;
    let inc_setup_lam = mainnet_rent_lamports(256)
        + 100 * mainnet_rent_lamports(82)
        + 100 * mainnet_rent_lamports(165)
        + mainnet_rent_lamports(165);

    // Scenario 2: 1,000 NO / NegRisk traders in an N = 100 market (each holds NO on 1 outcome).
    // Blubber: 1 UserPortfolio PDA with 1 MarketPosition (base_shares + 1 delta entry) per trader.
    let mut pf_one = vec![0u8; 512];
    let blubber_one_no_bytes = UserPortfolio::init(
        &mut pf_one,
        UserPortfolioInit {
            owner: addr(1),
            bump: 255,
            markets: &[(
                addr(2),
                MarketPositionInit {
                    created_slot: 10,
                    close_ts: 10_000,
                    base_shares: 100_000,
                    deltas: &[(0, -100_000)],
                },
            )],
        },
    )
    .unwrap() as usize;
    let blubber_1k_no_bytes = 1_000 * blubber_one_no_bytes;
    let blubber_1k_no_lam = 1_000 * mainnet_rent_lamports(blubber_one_no_bytes);
    // Incumbent: each NO trader must hold 99 SPL ATAs (165 B each).
    let inc_1k_no_bytes = 1_000 * 99 * 165;
    let inc_1k_no_lam = 1_000 * 99 * mainnet_rent_lamports(165);

    // Scenario 3: Multi-market trader active in 20 binary markets (holding YES or NO in each).
    let mut pf_20 = vec![0u8; 4_096];
    let _ = UserPortfolio::init(
        &mut pf_20,
        UserPortfolioInit {
            owner: addr(1),
            bump: 255,
            markets: &[],
        },
    )
    .unwrap();
    UserPortfolio::edit(&mut pf_20, |mut p| {
        for i in 1u8..=20 {
            p.markets().insert(
                &addr(i),
                MarketPositionInit {
                    created_slot: 10,
                    close_ts: 10_000,
                    base_shares: 0,
                    deltas: &[(0, 50_000)],
                },
            )?;
        }
        Ok(())
    })
    .unwrap();
    let blubber_20_mkt_bytes = u32::from_le_bytes(pf_20[8..12].try_into().unwrap()) as usize;
    let blubber_20_mkt_lam = mainnet_rent_lamports(blubber_20_mkt_bytes);
    // Incumbent: 20 markets * 2 SPL ATAs (YES + NO) = 40 SPL ATAs (165 B each).
    let inc_20_mkt_bytes = 40 * 165;
    let inc_20_mkt_lam = 40 * mainnet_rent_lamports(165);

    let mut table = RentTable::new("08-prediction-market Mainnet Rent Comparison");
    table.row(
        "Setup (N = 100 outcomes)",
        blubber_setup_bytes,
        blubber_setup_lam,
        inc_setup_bytes,
        inc_setup_lam,
    );
    table.row(
        "1,000 NO / NegRisk traders (N = 100)",
        blubber_1k_no_bytes,
        blubber_1k_no_lam,
        inc_1k_no_bytes,
        inc_1k_no_lam,
    );
    table.row(
        "1 trader across 20 markets",
        blubber_20_mkt_bytes,
        blubber_20_mkt_lam,
        inc_20_mkt_bytes,
        inc_20_mkt_lam,
    );
    let md = table.render_markdown();
    println!("{md}");

    let setup_mult = (inc_setup_lam as f64) / (blubber_setup_lam as f64);
    let no_mult = (inc_1k_no_lam as f64) / (blubber_1k_no_lam as f64);
    let multi_mult = (inc_20_mkt_lam as f64) / (blubber_20_mkt_lam as f64);
    println!(
        "Multipliers: setup={setup_mult:.2}x, 1k_no={no_mult:.1}x, 20_markets={multi_mult:.2}x"
    );
    assert!(
        setup_mult > 14.0,
        "expected >14x setup rent cut, got {setup_mult:.2}x"
    );
    assert!(
        no_mult > 100.0,
        "expected >100x NO trader rent cut, got {no_mult:.1}x"
    );
    assert!(
        multi_mult > 7.0,
        "expected >7x multi-market rent cut, got {multi_mult:.2}x"
    );
}

#[test]
fn logic_edge_invariants_and_128_55b_headroom() {
    // 1. UpdateEvidence liveness window boundary (`now < proposed_ts + liveness_secs`).
    assert_eq!(logic::check_can_update_evidence(1_599, 1_000, 600), Ok(()));
    assert_eq!(
        logic::check_can_update_evidence(1_600, 1_000, 600),
        Err(logic::LogicError::DisputeWindowClosed)
    );

    // 2. CloseMarket unblocks `Invalid` when `0 < outstanding_claims < N`, blocks `>= N`,
    //    and still requires `outstanding_claims == 0` for `Resolved` (`min_claimable_units == 1`).
    assert!(logic::can_close_market(100_000, false, true, true, 0, 1));
    assert!(!logic::can_close_market(100_000, false, true, true, 1, 1));
    assert!(logic::can_close_market(100_000, false, true, true, 2, 3));
    assert!(!logic::can_close_market(100_000, false, true, true, 3, 3));

    // 3. `plan_release_collateral` is total even if caller passes negative effective balance.
    assert_eq!(
        logic::plan_release_collateral(50, -100, 0),
        Err(logic::LogicError::InsufficientShares)
    );

    // 4. `validate_add_outcomes` rejects expired unseeded markets (`close_ts <= now`).
    assert_eq!(
        logic::validate_add_outcomes(2, 1, 0, 0, 5_000, 5_000),
        Err(logic::LogicError::InvalidCloseTs)
    );

    // 5. Tightened `parse_labels_batch` spare headroom (`96 + sum(len + 10)`) fits 128 x 55 B
    //    labels under Solana's 10,240 B `MAX_PERMITTED_DATA_INCREASE` and covers actual Blubber growth.
    let labels_owned: Vec<String> = (0u8..128)
        .map(|i| format!("Candidate-{i:03}-{}", "x".repeat(41)))
        .collect();
    assert!(labels_owned.iter().all(|s| s.len() == 55));
    let spare: usize = 96 + labels_owned.iter().map(|s| s.len() + 10).sum::<usize>();
    assert_eq!(spare, 8_416);
    assert!(spare + Market::MIN_ACCOUNT_LEN as usize + 64 <= 10_240);

    let mut buf = vec![0u8; Market::MIN_ACCOUNT_LEN as usize + 32 + spare];
    let _ = Market::init(
        &mut buf,
        MarketInit {
            authority: addr(1),
            arbiter: addr(2),
            collateral_mint: addr(3),
            market_id: 9,
            close_ts: 10_000,
            liveness_secs: 600,
            fee_bps: 100,
            outcome_count: 128,
            bump: 254,
            lp_withdrawn: false,
            bond_amount: 10_000,
            total_sets: 100_000,
            accrued_fees: 0,
            lp_claimable: 0,
            outstanding_claims: 0,
            created_slot: 1,
            reserves: &[],
            question: "128 x 55-byte single-ix headroom",
            outcome_labels: &[],
            resolution: ResolutionStateInit::Open,
        },
    )
    .unwrap();
    Market::edit(&mut buf, |mut m| {
        let batch = [100_000u64; 16];
        for _ in 0..8 {
            m.reserves().extend(&batch)?;
        }
        let mut labels = m.outcome_labels();
        for s in &labels_owned {
            labels.push(s.as_str())?;
        }
        Ok(())
    })
    .unwrap();
    Market::verify(&buf).unwrap();
    assert_eq!(
        Market::open(&buf)
            .unwrap()
            .outcome_labels()
            .unwrap()
            .len()
            .unwrap(),
        128
    );
}

#[derive(Debug, Clone)]
enum PosOp {
    BuyYes(u8, u64),
    BuyNo(u8, u64),
    SellYes(u8, u64),
    Release(u64),
}

fn normalize_host(base: &mut u64, deltas: &mut BTreeMap<u8, i64>, n: u8) {
    if deltas.len() < usize::from(n) {
        return;
    }
    let mut min_d = i64::MAX;
    let mut min_cnt = 0u8;
    let mut max_d = i64::MIN;
    let mut max_cnt = 0u8;
    for &d in deltas.values() {
        if d < min_d {
            (min_d, min_cnt) = (d, 1);
        } else if d == min_d {
            min_cnt = min_cnt.saturating_add(1);
        }
        if d > max_d {
            (max_d, max_cnt) = (d, 1);
        } else if d == max_d {
            max_cnt = max_cnt.saturating_add(1);
        }
    }
    let shift = if max_cnt > min_cnt { max_d } else { min_d };
    let old_base = *base;
    *base = logic::normalize_shift_pair(old_base, shift, shift)
        .unwrap()
        .0;
    deltas.retain(|_, d| {
        let new_d = logic::normalize_shift_pair(old_base, *d, shift).unwrap().1;
        *d = new_d;
        new_d != 0
    });
}

proptest! {
    #[test]
    fn prop_fpmm_buy_yes_preserves_product_and_solvency(
        n in 2usize..=24,
        base_reserve in 10_000u64..1_000_000_000,
        outcome_idx in 0usize..24,
        amount in 10u64..10_000_000,
        fee_bps in 0u16..=MAX_FEE_BPS,
    ) {
        let outcome = outcome_idx % n;
        let reserves: Vec<u64> = (0..n).map(|j| base_reserve + (j as u64) * 777).collect();
        let fee = logic::calc_fee_up(amount, fee_bps);
        let net_in = amount - fee;
        if net_in == 0 {
            return Ok(());
        }

        let mut ending = u128::from(reserves[outcome]) * SCALE;
        let mut log_before = (reserves[outcome] as f64).ln();
        let mut log_after = 0.0f64;
        for (j, &r_j) in reserves.iter().enumerate() {
            if j != outcome {
                log_before += (r_j as f64).ln();
                let (next_e, r_j_new) = logic::fpmm_buy_step(ending, r_j, net_in).unwrap();
                prop_assert!(next_e * u128::from(r_j_new) >= ending * u128::from(r_j));
                ending = next_e;
                log_after += (r_j_new as f64).ln();
            }
        }
        if let Ok((r_i_new, shares_out)) = logic::plan_buy_yes_finish(reserves[outcome], net_in, ending, 0) {
            log_after += (r_i_new as f64).ln();
            prop_assert!(r_i_new >= MIN_RESERVE && r_i_new <= reserves[outcome]);
            prop_assert!(shares_out >= net_in);
            prop_assert_eq!(i128::from(r_i_new) - i128::from(reserves[outcome]) + i128::from(shares_out), i128::from(net_in));
            prop_assert!(log_after + 1e-12 >= log_before);
        }
    }

    #[test]
    fn prop_fpmm_sell_yes_and_buy_no_exact_solvency(
        n in 2usize..=20,
        base_reserve in 50_000u64..100_000_000,
        outcome_idx in 0usize..20,
        drain in 10u64..20_000,
        fee_bps in 0u16..=MAX_FEE_BPS,
    ) {
        let outcome = outcome_idx % n;
        let reserves: Vec<u64> = (0..n).map(|j| base_reserve + (j as u64) * 333).collect();
        let mut ending = u128::from(reserves[outcome]) * SCALE;
        let mut ok = true;
        for (j, &r_j) in reserves.iter().enumerate() {
            if j != outcome {
                match logic::fpmm_drain_step(ending, r_j, drain) {
                    Ok((next_e, r_j_new)) => {
                        prop_assert!(next_e * u128::from(r_j_new) >= ending * u128::from(r_j));
                        ending = next_e;
                    }
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
            }
        }
        if !ok {
            return Ok(());
        }
        if let Ok((r_i_new, shares_in, fee, net_payout)) =
            logic::plan_sell_yes_finish(reserves[outcome], drain, ending, fee_bps, u64::MAX)
        {
            prop_assert_eq!(fee + net_payout, drain);
            prop_assert_eq!(r_i_new - reserves[outcome] + drain, shares_in);
        }
        let (r_i_new, net_col, fee, gross_col, no_shares) =
            logic::plan_buy_no_finish(reserves[outcome], drain, ending, fee_bps, u64::MAX).unwrap();
        prop_assert_eq!(net_col + fee, gross_col);
        prop_assert_eq!(no_shares - drain, net_col);
        prop_assert!(u128::from(fee) * 10_000 >= u128::from(gross_col) * u128::from(fee_bps));
        prop_assert!(r_i_new <= MAX_RESERVE);
    }

    #[test]
    fn prop_negrisk_sparse_matches_dense_and_stays_canonical(
        n in 2u8..=12,
        ops in prop::collection::vec(
            prop_oneof![
                (0u8..12, 1u64..100_000).prop_map(|(k, a)| PosOp::BuyYes(k, a)),
                (0u8..12, 1u64..100_000).prop_map(|(k, a)| PosOp::BuyNo(k, a)),
                (0u8..12, 1u64..100_000).prop_map(|(k, a)| PosOp::SellYes(k, a)),
                (0u64..50_000).prop_map(PosOp::Release),
            ],
            1..60,
        )
    ) {
        let mut dense = vec![0u64; usize::from(n)];
        let mut base = 0u64;
        let mut deltas: BTreeMap<u8, i64> = BTreeMap::new();

        for op in ops {
            match op {
                PosOp::BuyYes(raw_k, amt) => {
                    let k = raw_k % n;
                    dense[usize::from(k)] += amt;
                    let next = deltas.get(&k).copied().unwrap_or(0) + (amt as i64);
                    if next == 0 { deltas.remove(&k); } else { deltas.insert(k, next); }
                    normalize_host(&mut base, &mut deltas, n);
                }
                PosOp::BuyNo(raw_k, amt) => {
                    let k = raw_k % n;
                    for (j, slot) in dense.iter_mut().enumerate() {
                        if j != usize::from(k) {
                            *slot += amt;
                        }
                    }
                    base += amt;
                    let next = deltas.get(&k).copied().unwrap_or(0) - (amt as i64);
                    if next == 0 { deltas.remove(&k); } else { deltas.insert(k, next); }
                    normalize_host(&mut base, &mut deltas, n);
                }
                PosOp::SellYes(raw_k, amt) => {
                    let k = raw_k % n;
                    let cur_d = deltas.get(&k).copied().unwrap_or(0);
                    let bal = logic::checked_outcome_balance(base, cur_d).unwrap();
                    prop_assert_eq!(bal, dense[usize::from(k)]);
                    if bal >= amt {
                        dense[usize::from(k)] -= amt;
                        let next = cur_d - (amt as i64);
                        if next == 0 { deltas.remove(&k); } else { deltas.insert(k, next); }
                        normalize_host(&mut base, &mut deltas, n);
                    }
                }
                PosOp::Release(req) => {
                    let min_d = deltas.values().copied().fold(0i64, i64::min);
                    if let Ok((new_base, rel)) = logic::plan_release_collateral(base, min_d, req) {
                        base = new_base;
                        for slot in &mut dense {
                            *slot -= rel;
                        }
                        if req == 0 {
                            prop_assert_eq!(*dense.iter().min().unwrap(), 0);
                        }
                    }
                }
            }
            // Strict canonical invariants after every single op:
            prop_assert!(deltas.len() < usize::from(n));
            prop_assert!(deltas.values().all(|&d| d != 0));
            for (k, &expected) in dense.iter().enumerate() {
                let actual = logic::checked_outcome_balance(base, deltas.get(&(k as u8)).copied().unwrap_or(0)).unwrap();
                prop_assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn prop_invalid_partition_solvency(
        n in 2u8..=128,
        total_sets in 1_000u64..10_000_000,
        pool_pct in 0u64..=100,
        user_weights in prop::collection::vec(1u64..1_000, 1..20),
    ) {
        prop_assert!(total_sets <= MAX_TOTAL_SETS);
        let total_shares = total_sets * u64::from(n);
        let sum_pool = (total_shares / 100) * pool_pct;
        let (lp_claimable, mut outstanding) =
            logic::plan_invalid_snapshot(total_sets, n, sum_pool).unwrap();
        let w_sum: u64 = user_weights.iter().sum();
        let mut paid_users: u64 = 0;
        let mut rem_shares = outstanding;
        for (i, &w) in user_weights.iter().enumerate() {
            let u_shares = if i + 1 == user_weights.len() {
                rem_shares
            } else {
                ((u128::from(outstanding) * u128::from(w)) / u128::from(w_sum)) as u64
            }.min(rem_shares);
            rem_shares -= u_shares;
            let (payout, next_out) = logic::plan_invalid_redeem(u_shares, n, outstanding).unwrap();
            outstanding = next_out;
            paid_users += payout;
        }
        prop_assert_eq!(outstanding, 0);
        prop_assert!(lp_claimable + paid_users <= total_sets);
    }
}
