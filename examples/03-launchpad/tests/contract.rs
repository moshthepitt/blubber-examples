//! Host-only contract (`GlobalConfig` + `Curve`) and constant-product proptest checks.

#![forbid(unsafe_code)]

use blubber_example_launchpad::{logic, Curve, GlobalConfig};
use proptest::prelude::*;

#[test]
fn generated_ts_matches_rustc_contracts() {
    let ts = include_str!("../ts/schema.ts");
    let json = blubber::export_schema_json(&[GlobalConfig::EXPORT, Curve::EXPORT])
        .expect("export schema IR");
    let doc = blubber_codegen::load_schema_json(&json).expect("load schema IR");
    let expected = blubber_codegen::emit_typescript(
        &doc,
        &blubber_codegen::TsEmitOptions {
            emit_kit_helpers: true,
            program_id: None,
        },
    );
    assert_eq!(ts, expected, "Launchpad TS contract drifted from rustc");
}

proptest! {
    #[test]
    fn buy_quote_never_decreases_constant_product_k(
        v_sol in 1_000_000u64..100_000_000_000u64,
        v_tok in 1_000_000u64..1_000_000_000_000u64,
        sol_in in 1u64..50_000_000_000u64,
        fee_bps in 0u16..=2_000u16,
    ) {
        if let Ok(q) = logic::quote_buy(v_sol, v_tok, 0, v_tok, sol_in, fee_bps, 0) {
            let k_before = u128::from(v_sol) * u128::from(v_tok);
            let k_after = u128::from(q.next_virtual_sol) * u128::from(q.next_virtual_tokens);
            prop_assert!(k_after >= k_before, "k decreased: {k_after} < {k_before}");
            prop_assert_eq!(q.net_sol_in + q.fee_lamports, sol_in);
            prop_assert!(q.tokens_out > 0);
            prop_assert!(q.next_virtual_tokens < v_tok);
        }
    }
}
