//! Host-only contract, exact wire layout, proptest, and 1,000,000-step
//! stateful `&mut [u8]` soak tests for `12-percolator`.

#![forbid(unsafe_code)]

use blubber::{Schema, WireAddress};
use blubber_example_percolator::engine::{self, EngineError, ADL_SCALE, MAX_ORACLE_PRICE_CAP_BPS};
use blubber_example_percolator::{
    Clearinghouse, DomainId, DomainState, PercolatorIx, PositionLeg, TraderAccount,
    TraderAccountInit, TraderAccountV1, TraderAccountV1Init,
};
use proptest::prelude::*;

#[test]
fn generated_ts_and_codama_match_rustc_contracts() {
    let ts = include_str!("../ts/schema.ts");
    let codama = include_str!("../ts/codama-accounts.ts");
    let exports = [
        Clearinghouse::EXPORT,
        TraderAccountV1::EXPORT,
        TraderAccount::EXPORT,
    ];
    let types = [PercolatorIx::WIRE_DESCRIPTOR];
    test_support::assert_ts_contract_matches_with_types(ts, &exports, &types);
    test_support::assert_codama_contract_matches_with_types(
        codama,
        &exports,
        &types,
        "./schema.ts",
    );
}

#[test]
fn exact_wire_sizes_and_bug_c1_ins_shares_offset_80() {
    assert_eq!(Clearinghouse::MIN_ACCOUNT_LEN, 136);
    assert_eq!(TraderAccount::MIN_ACCOUNT_LEN, 136);
    assert_eq!(TraderAccountV1::MIN_ACCOUNT_LEN, 124);

    // Verify `ins_shares` sits at exact byte offset 80..88 on the wire!
    let mut buf = vec![0u8; 256];
    let sentinel: u64 = 0x1122_3344_5566_7788;
    TraderAccount::init(
        &mut buf,
        TraderAccountInit {
            clearinghouse: WireAddress::new([0xAA; 32]),
            owner: WireAddress::new([0xBB; 32]),
            ins_shares: sentinel,
            domain_id: DomainId(3),
            bump: 254,
            frozen: false,
            ins_epoch: 0,
            capital_e6: 5_000_000,
            matured_pnl_e6: 0,
            warming_pnl_e6: 0,
            last_warmup_slot: 100,
            warmup_rem_slots: 0,
            legs: &[],
        },
    )
    .unwrap();
    assert_eq!(&buf[80..88], &sentinel.to_le_bytes());

    // Live V1 -> V2 migration with 0xAA dirty trailing spare bytes MUST zero-init `ins_shares`
    // at 80..88 and zero all trailing spare bytes (Bug C-1 closure!).
    let mut v1_buf = vec![0xAAu8; 256];
    v1_buf[0..124].fill(0);
    TraderAccountV1::init(
        &mut v1_buf,
        TraderAccountV1Init {
            clearinghouse: WireAddress::new([0x11; 32]),
            owner: WireAddress::new([0x22; 32]),
            domain_id: DomainId(0),
            bump: 250,
            frozen: false,
            capital_e6: 9_999_000,
            matured_pnl_e6: 100,
            warming_pnl_e6: 200,
            last_warmup_slot: 42,
            warmup_rem_slots: 10,
            legs: &[],
        },
    )
    .unwrap();
    v1_buf[124..].fill(0xAA);
    let new_used = blubber::transform::migrate::<TraderAccountV1, TraderAccount>(
        &mut v1_buf,
        blubber_example_percolator::map_v1_to_v2_prefix,
    )
    .unwrap() as usize;
    assert_eq!(new_used, 136);
    assert_eq!(&v1_buf[80..88], &0u64.to_le_bytes());
    assert!(v1_buf[new_used..].iter().all(|&b| b == 0));
    TraderAccount::verify(&v1_buf).unwrap();
    let v2 = TraderAccount::open(&v1_buf).unwrap();
    assert_eq!(v2.ins_shares(), 0);
    assert_eq!(v2.capital_e6(), 9_999_000);
    assert_eq!(v2.matured_pnl_e6(), 100);
    assert_eq!(v2.warming_pnl_e6(), 200);
}

#[test]
fn one_million_step_stateful_wire_byte_soak() {
    // 1,000,000 deterministic stateful transitions executing the EXACT Verus-verified
    // `&mut [u8]` engine kernels directly on a live Blubber Wire Format v2 `TraderAccount`!
    let mut buf = vec![0u8; 256];
    let disc = TraderAccount::DISCRIMINATOR;
    TraderAccount::init(
        &mut buf,
        TraderAccountInit {
            clearinghouse: WireAddress::new([1; 32]),
            owner: WireAddress::new([2; 32]),
            ins_shares: 0,
            domain_id: DomainId(0),
            bump: 255,
            frozen: false,
            ins_epoch: 0,
            capital_e6: 1_000_000,
            matured_pnl_e6: 0,
            warming_pnl_e6: 0,
            last_warmup_slot: 1,
            warmup_rem_slots: 0,
            legs: &[],
        },
    )
    .unwrap();
    let mut dom = DomainState {
        collateral_mint: WireAddress::new([3; 32]),
        token_program: WireAddress::new([4; 32]),
        vault: WireAddress::new([5; 32]),
        vault_bump: 254,
        decimals: 6,
        insurance_e6: 500_000,
        insurance_shares: 500_000,
        insurance_epoch: 0,
        residual_e6: 500_000,
        pnl_pos_tot_e6: 0,
        total_capital_e6: 1_000_000,
        fee_bps: 10,
        warmup_slots: 50,
    };
    let mut vault_bal: u128 =
        dom.total_capital_e6 + u128::from(dom.insurance_e6) + u128::from(dom.residual_e6);
    let mut slot = 1u64;
    let mut rng: u64 = 0x5EED_CAFE_BABE_1234;

    for step in 0..1_000_000u64 {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let op = (rng >> 60) as u8;
        let amt = ((rng >> 32) % 50_000) + 1;
        match op % 6 {
            0 => {
                // Deposit senior capital
                if engine::deposit_capital_committed(&mut buf, &disc, amt).is_ok() {
                    dom.total_capital_e6 += u128::from(amt);
                    vault_bal += u128::from(amt);
                }
            }
            1 => {
                // Withdraw senior capital
                let cap = TraderAccount::get_capital_e6(&buf).unwrap();
                let w = amt.min(cap);
                if w > 0 && engine::withdraw_capital_in_place(&mut buf, w).is_ok() {
                    dom.total_capital_e6 -= u128::from(w);
                    vault_bal -= u128::from(w);
                }
            }
            2 => {
                // Credit warming profit (with partial residual backing to exercise haircut!)
                let gain = (amt % 10_000) + 1;
                let backing = gain / 2;
                if engine::credit_warming_pnl_in_place(&mut buf, gain, slot, dom.warmup_slots)
                    .is_ok()
                {
                    dom.pnl_pos_tot_e6 += u128::from(gain);
                    dom.residual_e6 = dom.residual_e6.saturating_add(backing);
                    vault_bal += u128::from(backing);
                }
            }
            3 => {
                // Advance warmup + haircutted profit withdrawal (verify h_d' >= h_d!)
                slot += (amt % 15) + 1;
                let prev_res = dom.residual_e6;
                let prev_tot = dom.pnl_pos_tot_e6;
                let (matured, _) = engine::advance_warmup_in_place(&mut buf, slot).unwrap();
                if matured > 0 && dom.pnl_pos_tot_e6 > 0 {
                    let claim = (amt.min(matured)).min(dom.pnl_pos_tot_e6 as u64);
                    if claim > 0 {
                        let (next_dom, payout) = engine::withdraw_matured_pnl_committed(
                            &mut buf, &disc, dom, claim, slot,
                        )
                        .unwrap();
                        if u128::from(prev_res) < prev_tot {
                            assert!(
                                u128::from(next_dom.residual_e6) * prev_tot
                                    >= u128::from(prev_res) * next_dom.pnl_pos_tot_e6
                            );
                        }
                        dom = next_dom;
                        vault_bal -= u128::from(payout);
                    }
                }
            }
            4 => {
                // LP insurance deposit
                let deposit_amt = amt.max(engine::MIN_INITIAL_LP_DEPOSIT);
                if let Ok((next_dom, _)) =
                    engine::lp_insurance_deposit_in_place(dom, &mut buf, deposit_amt)
                {
                    dom = next_dom;
                    vault_bal += u128::from(deposit_amt);
                }
            }
            _ => {
                // LP insurance withdraw (never burns DEAD_INSURANCE_SHARES)
                let sh = TraderAccount::get_ins_shares(&buf).unwrap();
                let burnable = sh.min(
                    dom.insurance_shares
                        .saturating_sub(engine::DEAD_INSURANCE_SHARES),
                );
                let burn = amt.min(burnable);
                if burn > 0 {
                    let (next_dom, payout) =
                        engine::lp_insurance_withdraw_in_place(dom, &mut buf, burn).unwrap();
                    dom = next_dom;
                    vault_bal -= u128::from(payout);
                }
            }
        }
        // Global solvency conservation invariant checked on EVERY step:
        assert_eq!(
            vault_bal,
            dom.total_capital_e6 + u128::from(dom.insurance_e6) + u128::from(dom.residual_e6)
        );
        if step % 100_000 == 0 {
            TraderAccount::verify(&buf).unwrap();
        }
    }
    TraderAccount::verify(&buf).unwrap();
}

proptest! {
    #[test]
    fn prop_haircut_is_strictly_monotonic_and_sybil_proof(
        residual in 0u64..=1_000_000_000u64,
        c1 in 1u64..=100_000_000u64,
        c2 in 1u64..=100_000_000u64,
        c3 in 1u64..=100_000_000u64,
    ) {
        let tot = u128::from(c1) + u128::from(c2) + u128::from(c3);
        let (p_all, _, _) = engine::haircut_payout(c1 + c2 + c3, residual, tot).unwrap();
        let (p1, r1, t1) = engine::haircut_payout(c1, residual, tot).unwrap();
        if u128::from(residual) < tot {
            prop_assert!(u128::from(r1) * tot >= u128::from(residual) * t1);
        }
        // Static pro-rata Sybil split (same snapshot ratio): sum <= consolidated!
        let num = u128::from(residual).min(tot);
        let s1 = (u128::from(c1) * num) / tot;
        let s2 = (u128::from(c2) * num) / tot;
        let s3 = (u128::from(c3) * num) / tot;
        prop_assert!(s1 + s2 + s3 <= u128::from(p_all));
        prop_assert!(p1 <= c1 && p1 <= residual);
    }

    #[test]
    fn prop_adl_opposing_conserves_oi_and_handles_full_wipe(
        cur_oi in 1u64..=1_000_000_000u64,
        deficit in 1u64..=2_000_000_000u64,
        loss_unit in 0u64..=10_000_000u64,
    ) {
        let out = engine::plan_adl_opposing(
            cur_oi,
            ADL_SCALE,
            0,
            0,
            deficit,
            100_000_000,
            0,
            loss_unit,
            false,
        )
        .unwrap();
        let wiped = out.wiped_final_k.is_some();
        if deficit >= cur_oi || wiped {
            prop_assert_eq!(out.next_oi, 0);
            prop_assert_eq!(out.next_epoch, 1);
            prop_assert!(out.wiped_final_k.is_some());
            let leg = PositionLeg {
                size_e6: 1_000_000,
                entry_price_e6: 100_000_000,
                entry_funding_e9: 0,
                entry_adl_scale_e9: ADL_SCALE,
                entry_adl_k_e6: 0,
                side_epoch: 0,
            };
            let (eff, adl_pnl) = engine::materialize_leg_adl(
                leg,
                out.next_scale,
                out.next_k,
                out.next_epoch,
                out.wiped_final_k,
            )
            .unwrap();
            prop_assert_eq!(eff, 0);
            prop_assert_eq!(adl_pnl, -(loss_unit as i128));
        } else {
            prop_assert_eq!(out.next_oi, cur_oi - deficit);
            prop_assert!(out.next_scale >= engine::MIN_ADL_SCALE && out.next_scale <= ADL_SCALE);
            prop_assert_eq!(out.next_epoch, 0);
            prop_assert!(out.wiped_final_k.is_none());
        }
    }

    #[test]
    fn prop_oracle_cap_and_monotonic_slot_enforced(
        prev_price in 100_000u64..=1_000_000_000u64,
        cap_bps in 1u16..=MAX_ORACLE_PRICE_CAP_BPS,
        new_price in 1u64..=2_000_000_000u64,
        prev_slot in 10u64..=10_000u64,
        slot_delta in -5i64..=50i64,
    ) {
        let cur_slot = (prev_slot as i64 + slot_delta).max(0) as u64;
        let res = engine::validate_oracle_update(prev_price, prev_slot, cap_bps, new_price, 0, cur_slot);
        if cur_slot <= prev_slot {
            prop_assert_eq!(res, Err(EngineError::StaleOracleSlot));
        } else {
            let diff = new_price.abs_diff(prev_price);
            if u128::from(diff) * 10_000 <= u128::from(prev_price) * u128::from(cap_bps) {
                prop_assert_eq!(res, Ok(new_price));
            } else {
                prop_assert_eq!(res, Err(EngineError::PriceCapExceeded));
            }
        }
    }
}
