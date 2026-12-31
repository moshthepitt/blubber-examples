//! Host-only schema contract, NIST SHA-256 vectors, proptest solvency properties,
//! and ORE v4 (Steel) rent comparison benchmarks for `11-ore-clone`.

#![forbid(unsafe_code)]

use blubber::{Account, Address, Fixed, Schema};

fn open_verified<A: Account>(bytes: &[u8]) -> blubber::Result<A::Ref<'_>> {
    A::verify(bytes)?;
    A::open(bytes)
}
use blubber_example_ore_clone::entropy;
use blubber_example_ore_clone::logic::{
    self, SolLedger, ALL_SQUARES_MASK, DEFAULT_SOLO_MASK, MAX_ORE_SUPPLY, MIN_DEPLOY_SOL,
    NUM_SQUARES, ONE_ORE,
};
use blubber_example_ore_clone::{
    AutomationConfig, AutomationStrategy, BetKey, MinerAccount, MinerAccountInit, OreIx, Protocol,
    ProtocolInit, RoundArchive, RoundArchiveInit, RoundId, RoundResult, SquareBet, SquareSlot,
    FLAG_MOTHERLODE, FLAG_SOLO,
};
use proptest::prelude::*;
use test_support::bench::{mainnet_rent_lamports, RentTable};

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[test]
fn generated_ts_matches_rustc_contract() {
    let ts = include_str!("../ts/schema.ts");
    test_support::assert_ts_contract_matches_with_types(
        ts,
        &[Protocol::EXPORT, RoundArchive::EXPORT, MinerAccount::EXPORT],
        &[OreIx::WIRE_DESCRIPTOR],
    );
}

#[test]
fn exact_account_and_record_sizes_and_roundtrips() {
    assert_eq!(SquareSlot::SIZE, 20);
    assert_eq!(RoundResult::SIZE, 34);
    assert_eq!(SquareBet::SIZE, 24);
    assert_eq!(AutomationConfig::SIZE, 62);
    assert_eq!(MinerAccount::MIN_ACCOUNT_LEN, 142);
    assert_eq!(RoundArchive::MIN_ACCOUNT_LEN, 53);

    let admin = Address::new_from_array([1; 32]);
    let fee_recipient = Address::new_from_array([2; 32]);
    let entropy_authority = Address::new_from_array([3; 32]);
    let ore_mint = Address::new_from_array([4; 32]);
    let ore_vault = Address::new_from_array([5; 32]);
    let zero_squares = [SquareSlot::ZERO; NUM_SQUARES as usize];

    let proto_init = ProtocolInit {
        admin,
        fee_recipient,
        entropy_authority,
        ore_mint,
        ore_vault,
        bump: 255,
        sol_vault_bump: 254,
        round_id: RoundId(1),
        round_start_slot: 100,
        round_end_slot: 250,
        round_duration_slots: 150,
        entropy_grace_slots: 50,
        archive_retention: 720,
        solo_mask: DEFAULT_SOLO_MASK,
        entropy_commit: [9u8; 32],
        round_total_sol: 0,
        motherlode_ore: 0,
        total_minted_ore: 0,
        total_burned_ore: 0,
        total_unclaimed_ore: 0,
        total_refined_ore: 0,
        refined_ore_factor: 0,
        total_staked_ore: 0,
        total_stake_yield_ore: 0,
        stake_yield_factor: 0,
        vaulted_sol: 0,
        total_claimable_sol: 0,
        total_automation_sol: 0,
        admin_fees_sol: 0,
        squares: &zero_squares,
    };
    let proto_len = 16 + Protocol::measure(&proto_init).unwrap();
    assert_eq!(proto_len, 890);

    let mut proto_buf = vec![0u8; proto_len as usize];
    Protocol::init(&mut proto_buf, proto_init).unwrap();
    let p_view = open_verified::<Protocol>(&proto_buf).unwrap();
    assert_eq!(p_view.squares().unwrap().len().unwrap(), 25);
    assert_eq!(p_view.round_id(), RoundId(1));

    // MinerAccount idle = 142 B; with Automation = 204 B; with 1 bet = 236 B.
    let miner_init = MinerAccountInit {
        authority: admin,
        bump: 250,
        last_deployed_round: RoundId(0),
        last_deployed_mask: 0,
        rewards_sol: 0,
        rewards_ore: 0,
        refined_ore: 0,
        ore_rewards_factor: 0,
        staked_ore: 0,
        stake_yield_ore: 0,
        stake_yield_factor: 0,
        automation: None,
        pending_bets: &[],
    };
    assert_eq!(16 + MinerAccount::measure(&miner_init).unwrap(), 142);

    let mut miner_buf = vec![0u8; 512];
    MinerAccount::init(&mut miner_buf, miner_init).unwrap();
    MinerAccount::edit(&mut miner_buf, |mut m| {
        m.automation().set_some(AutomationConfig {
            executor: fee_recipient,
            balance: 1_000_000,
            amount_per_square: 10_000,
            fee_per_deploy: 500,
            mask: 0b101,
            strategy: AutomationStrategy::Preferred,
            reload: true,
        })?;
        m.pending_bets().extend_sorted(&[
            (
                BetKey::new(1, 0),
                SquareBet {
                    deployed_sol: 9_900,
                    mass: 19_800,
                    cumulative_mass: 0,
                },
            ),
            (
                BetKey::new(1, 2),
                SquareBet {
                    deployed_sol: 9_900,
                    mass: 19_800,
                    cumulative_mass: 500,
                },
            ),
        ])?;
        Ok(())
    })
    .unwrap();

    let m_view = open_verified::<MinerAccount>(&miner_buf).unwrap();
    assert_eq!(
        u32::from_le_bytes(miner_buf[8..12].try_into().unwrap()),
        142 + 62 + 64
    );
    assert!(m_view.automation().unwrap().is_some());
    assert_eq!(m_view.pending_bets().unwrap().len().unwrap(), 2);

    // RoundArchive with 1 round = 53 + 42 = 95 B.
    let mut archive_buf = vec![0u8; 256];
    RoundArchive::init(
        &mut archive_buf,
        RoundArchiveInit {
            protocol: admin,
            bump: 253,
            rounds: &[(
                RoundId(1),
                RoundResult {
                    winning_square: 7,
                    flags: FLAG_SOLO | FLAG_MOTHERLODE,
                    winning_mass: 19_800,
                    ore_reward: ONE_ORE,
                    motherlode_reward: ONE_ORE / 5,
                    top_miner_sample: 42,
                },
            )],
        },
    )
    .unwrap();
    let a_view = open_verified::<RoundArchive>(&archive_buf).unwrap();
    assert_eq!(
        u32::from_le_bytes(archive_buf[8..12].try_into().unwrap()),
        53 + 42
    );
    assert_eq!(
        a_view
            .rounds()
            .unwrap()
            .get(&RoundId(1))
            .unwrap()
            .unwrap()
            .winning_square,
        7
    );
}

#[test]
fn sha256_nist_fips_180_4_test_vectors() {
    // 1. Empty string ""
    assert_eq!(
        hex(&entropy::sha256_hash(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    // 2. Single block "abc"
    assert_eq!(
        hex(&entropy::sha256_hash(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    // 3. Exact 56-byte boundary (forces second padding block)
    assert_eq!(
        hex(&entropy::sha256_hash(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    // 4. Exact 55-byte boundary (fits in 1 block)
    assert_eq!(
        hex(&entropy::sha256_hash(&[b'a'; 55])),
        "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
    );
    // 5. Exact 64-byte boundary (1 full block + 1 padding block)
    assert_eq!(
        hex(&entropy::sha256_hash(&[b'a'; 64])),
        "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
    );
    // 6. 112-byte NIST multi-block vector
    assert_eq!(
        hex(&entropy::sha256_hash(
            b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
        )),
        "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
    );
    // 7. Random mask selects exact unique count within 0..25
    let commit = entropy::sha256_hash(b"seed-1");
    let auth = Address::new_from_array([7u8; 32]);
    for count in 1..=25u32 {
        let mask = entropy::derive_random_mask(&commit, &auth, 42, count);
        assert_eq!(mask.count_ones(), count);
        assert_eq!(mask & !ALL_SQUARES_MASK, 0);
    }
}

proptest! {
    #[test]
    fn time_weighted_mass_is_bounded_and_monotonic(
        gross in MIN_DEPLOY_SOL..10_000_000_000u64,
        duration in 1u64..10_000u64,
        s1 in 0u64..10_000u64,
        s2 in 0u64..10_000u64,
    ) {
        let rem1 = s1 % (duration + 1);
        let rem2 = s2 % (duration + 1);
        let (lo, hi) = if rem1 <= rem2 { (rem1, rem2) } else { (rem2, rem1) };
        let p_lo = logic::plan_deploy_square(gross, lo, duration).unwrap();
        let p_hi = logic::plan_deploy_square(gross, hi, duration).unwrap();
        prop_assert_eq!(p_lo.admin_fee + p_lo.net_sol, gross);
        prop_assert!(p_lo.mass >= p_lo.net_sol && p_lo.mass <= 2 * p_lo.net_sol);
        prop_assert!(p_hi.mass >= p_lo.mass);

        let multi = logic::plan_deploy(gross, 7, hi, duration).unwrap();
        prop_assert_eq!(multi.total_net + multi.total_admin_fee, multi.total_gross);
        prop_assert_eq!(multi.total_gross, gross * 7);
    }

    #[test]
    fn independent_return_solvency_holds_for_arbitrary_round_bets(
        bets in prop::collection::vec((0u8..25u8, MIN_DEPLOY_SOL..1_000_000_000u64, 0u64..151u64), 0..40),
        winning_square in 0u8..25u8,
        is_solo in any::<bool>(),
        motherlode_hit in any::<bool>(),
        sample_raw in any::<u64>(),
    ) {
        let duration = 150u64;
        let mut ledger = SolLedger {
            round_total_sol: 0,
            total_claimable_sol: 0,
            vaulted_sol: 0,
            total_automation_sol: 0,
            admin_fees_sol: 0,
        };
        let mut sq_sol = [0u64; 25];
        let mut sq_mass = [0u64; 25];
        let mut recorded = Vec::with_capacity(bets.len());

        for (sq, gross, rem) in bets {
            let p = logic::plan_deploy_square(gross, rem, duration).unwrap();
            let cum = sq_mass[sq as usize];
            sq_sol[sq as usize] += p.net_sol;
            sq_mass[sq as usize] += p.mass;
            ledger = logic::apply_manual_deploy_ledger(ledger, p.net_sol, p.admin_fee).unwrap();
            recorded.push((sq, p.net_sol, p.mass, cum));
        }

        let win_sol = sq_sol[winning_square as usize];
        let win_mass = sq_mass[winning_square as usize];
        let sample = if win_mass > 0 { sample_raw % win_mass } else { 0 };

        let rp = logic::plan_reset(ledger, win_sol, win_mass, 50_000_000_000, 0, motherlode_hit, false).unwrap();
        prop_assert_eq!(rp.vault_cut + rp.claimable_added, ledger.round_total_sol);
        prop_assert!(rp.next_total_minted_ore <= MAX_ORE_SUPPLY);

        let mut total_sol_out: u128 = 0;
        let mut total_ore_out: u128 = 0;
        for (sq, net, mass, cum) in &recorded {
            let pay = logic::settle_bet(
                *sq,
                *net,
                *mass,
                *cum,
                winning_square,
                is_solo,
                false,
                win_mass,
                rp.ore_reward,
                rp.motherlode_reward,
                sample,
            ).unwrap();
            total_sol_out += u128::from(pay.sol_return);
            total_ore_out += u128::from(pay.ore_return);
        }

        prop_assert!(total_sol_out <= u128::from(rp.claimable_added));
        prop_assert!(total_ore_out <= u128::from(rp.ore_reward) + u128::from(rp.motherlode_reward));

        // Also check fallback void/push settlement refunds 100% of net SOL and mints 0 ORE!
        let fb = logic::plan_reset(ledger, 0, 0, 50_000_000_000, 0, true, true).unwrap();
        prop_assert_eq!(fb.vault_cut, 0);
        prop_assert_eq!(fb.mint_amount, 0);
        prop_assert_eq!(fb.claimable_added, ledger.round_total_sol);
        let mut fb_sol_out: u128 = 0;
        for (sq, net, mass, cum) in &recorded {
            let pay = logic::settle_bet(*sq, *net, *mass, *cum, 0, false, true, 0, 0, 0, 0).unwrap();
            prop_assert_eq!(pay.sol_return, *net);
            prop_assert_eq!(pay.ore_return, 0);
            fb_sol_out += u128::from(pay.sol_return);
        }
        prop_assert_eq!(fb_sol_out, u128::from(fb.claimable_added));
    }

    #[test]
    fn q80_48_refining_and_stake_yield_conserve_every_atom(
        weights in prop::collection::vec(10u64..100_000_000_000u64, 2..12),
        bury_ore in 10u64..100_000_000_000u64,
    ) {
        // 1. Multi-miner refining tax conservation (ClaimOre sequentially).
        let mut total_unclaimed: u64 = weights.iter().copied().sum();
        let initial_total = total_unclaimed;
        let mut total_refined = 0u64;
        let mut factor = 0u128;
        let mut motherlode = 0u64;
        let mut factors = vec![0u128; weights.len()];
        let mut total_paid = 0u128;

        for i in 0..weights.len() {
            let settled_ref = logic::settle_q48_accrual(weights[i], 0, factors[i], factor).unwrap();
            prop_assert!(settled_ref <= total_refined);
            let plan = logic::plan_claim_ore(
                weights[i],
                settled_ref,
                total_unclaimed,
                total_refined,
                factor,
                motherlode,
                true,
                true,
            ).unwrap();
            total_paid += u128::from(plan.payout);
            total_unclaimed = plan.next_total_unclaimed_ore;
            total_refined = plan.next_total_refined_ore;
            factor = plan.next_refined_ore_factor;
            motherlode = plan.next_motherlode_ore;
            factors[i] = factor;
        }
        prop_assert_eq!(total_unclaimed, 0);
        prop_assert_eq!(
            total_paid + u128::from(total_refined) + u128::from(motherlode),
            u128::from(initial_total)
        );

        // 2. Multi-staker Bury 90/10 conservation.
        let total_staked: u64 = weights.iter().copied().sum();
        let ledger = SolLedger {
            round_total_sol: 0,
            total_claimable_sol: 0,
            vaulted_sol: 1_000_000,
            total_automation_sol: 0,
            admin_fees_sol: 0,
        };
        let bp = logic::plan_bury(ledger, 500_000, bury_ore, false, total_staked, 0, 0, 0).unwrap();
        prop_assert_eq!(bp.burn_ore + bp.yield_ore, bury_ore);
        let mut sum_yield = 0u128;
        for &w in &weights {
            let y = logic::settle_q48_accrual(w, 0, 0, bp.next_stake_yield_factor).unwrap();
            sum_yield += u128::from(y);
        }
        prop_assert!(sum_yield <= u128::from(bp.yield_ore));
    }
}

#[test]
fn rent_comparison_vs_ore_v4_steel() {
    let mut table = RentTable::new("11-ore-clone vs ORE v4 (Steel) Mainnet Rent");

    // 1. Idle user setup: Blubber 1 unified PDA (142 B) vs ORE v4 3 PDAs
    // (Miner ~624 B + Stake ~160 B + Automation ~112 B, each paying 128 B storage overhead).
    let blubber_user_bytes = MinerAccount::MIN_ACCOUNT_LEN as usize;
    let blubber_user_rent = mainnet_rent_lamports(blubber_user_bytes);
    let ore_miner_bytes = 624usize;
    let ore_stake_bytes = 160usize;
    let ore_auto_bytes = 112usize;
    let ore_user_bytes = ore_miner_bytes + ore_stake_bytes + ore_auto_bytes;
    let ore_user_rent = mainnet_rent_lamports(ore_miner_bytes)
        + mainnet_rent_lamports(ore_stake_bytes)
        + mainnet_rent_lamports(ore_auto_bytes);
    table.row(
        "Idle user account (1 PDA vs 3 PDAs)",
        blubber_user_bytes,
        blubber_user_rent,
        ore_user_bytes,
        ore_user_rent,
    );

    // 2. Active automated miner (25 pending bets + automation enabled) vs ORE v4 3 PDAs.
    let blubber_active_bytes = blubber_user_bytes + 62 + 25 * 32;
    let blubber_active_rent = mainnet_rent_lamports(blubber_active_bytes);
    table.row(
        "Active miner + automation + 25 pending bets",
        blubber_active_bytes,
        blubber_active_rent,
        ore_user_bytes,
        ore_user_rent,
    );

    // 3. 720-round history (~12 hours): 1 RoundArchive PDA vs 720 ORE v4 Round PDAs (~552 B each).
    let blubber_720_bytes =
        (RoundArchive::MIN_ACCOUNT_LEN as usize) + 720 * (8 + RoundResult::SIZE as usize);
    let blubber_720_rent = mainnet_rent_lamports(blubber_720_bytes);
    let ore_round_pda_bytes = 552usize;
    let ore_720_bytes = 720 * ore_round_pda_bytes;
    let ore_720_rent = 720 * mainnet_rent_lamports(ore_round_pda_bytes);
    table.row(
        "720-round history (1 archive PDA vs 720 PDAs)",
        blubber_720_bytes,
        blubber_720_rent,
        ore_720_bytes,
        ore_720_rent,
    );

    println!("{}", table.render_markdown());
    assert!(blubber_user_rent * 4 < ore_user_rent);
    assert!(blubber_720_rent * 15 < ore_720_rent);
}
