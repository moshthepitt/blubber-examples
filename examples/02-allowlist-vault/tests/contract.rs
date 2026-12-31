//! Host-only contract, account roundtrip, and stateful proptest checks for `02-allowlist-vault`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use blubber::{Address, FixedOption};
use blubber_example_allowlist_vault::logic::{self, QuotaState, VaultTotals};
use blubber_example_allowlist_vault::{QuotaEntry, VaultConfig, VaultConfigInit};
use proptest::prelude::*;

#[test]
fn generated_ts_matches_rustc_contract() {
    let ts = include_str!("../ts/schema.ts");
    let json = blubber::export_schema_json(&[VaultConfig::EXPORT]).expect("export schema IR");
    let doc = blubber_codegen::load_schema_json(&json).expect("load schema IR");
    let expected = blubber_codegen::emit_typescript(
        &doc,
        &blubber_codegen::TsEmitOptions {
            emit_kit_helpers: true,
            program_id: None,
        },
    );
    assert_eq!(ts, expected, "VaultConfig TS contract drifted from rustc");
}

#[test]
fn host_slice_store_quota_map_roundtrip() {
    let auth = Address::new_from_array([1; 32]);
    let mint = Address::new_from_array([2; 32]);
    let alice = Address::new_from_array([3; 32]);
    let mut backing = vec![0u8; 4096];

    VaultConfig::init(
        &mut backing,
        VaultConfigInit {
            authority: auth,
            mint,
            bump: 255,
            rent_payer_bump: 254,
            vault_ata_bump: 253,
            paused: false,
            total_allocated: 1_000,
            total_claimed: 0,
            quotas: &[],
        },
    )
    .unwrap();
    VaultConfig::edit(&mut backing, |mut vault| {
        vault.quotas().insert(
            &alice,
            QuotaEntry {
                max_amount: 1_000,
                claimed: 0,
                expires_at: FixedOption::some(2_000_000_000),
            },
        )?;
        Ok(())
    })
    .unwrap();

    VaultConfig::verify(&backing).unwrap();
    let view = VaultConfig::open(&backing).unwrap();
    let entry = view.quotas().unwrap().get(&alice).unwrap().unwrap();
    assert_eq!(entry.max_amount, 1_000);
    assert_eq!(entry.expires_at.into_inner(), Some(2_000_000_000));
}

#[derive(Debug, Clone)]
enum Op {
    Upsert(u8, u64),
    Claim(u8, u64),
    Revoke(u8),
}

proptest! {
    #[test]
    fn arbitrary_operation_sequences_preserve_conservation(
        ops in prop::collection::vec(
            prop_oneof![
                (0u8..6, 0u64..100_000).prop_map(|(u, m)| Op::Upsert(u, m)),
                (0u8..6, 0u64..100_000).prop_map(|(u, a)| Op::Claim(u, a)),
                (0u8..6).prop_map(Op::Revoke),
            ],
            1..50,
        )
    ) {
        let mut totals = VaultTotals { total_allocated: 0, total_claimed: 0 };
        let mut map: BTreeMap<u8, QuotaState> = BTreeMap::new();

        for op in ops {
            match op {
                Op::Upsert(user, cap) => {
                    let existing = map.get(&user).copied();
                    if let Ok((next_t, next_q)) = logic::plan_upsert_quota(totals, existing, cap, false, 0) {
                        totals = next_t;
                        map.insert(user, next_q);
                    }
                }
                Op::Claim(user, amt) => {
                    if let Some(&q) = map.get(&user) {
                        if let Ok((next_t, next_q)) = logic::plan_claim(totals, q, amt, 100, false) {
                            totals = next_t;
                            map.insert(user, next_q);
                        }
                    }
                }
                Op::Revoke(user) => {
                    if let Some(&q) = map.get(&user) {
                        if let Ok(next_t) = logic::plan_revoke_quota(totals, q) {
                            totals = next_t;
                            map.remove(&user);
                        }
                    }
                }
            }
            let sum_remaining: u128 = map.values().map(|q| u128::from(q.max_amount - q.claimed)).sum();
            prop_assert!(totals.total_claimed <= totals.total_allocated);
            prop_assert_eq!(u128::from(totals.total_allocated - totals.total_claimed), sum_remaining);
        }
    }
}
