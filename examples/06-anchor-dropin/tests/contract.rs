//! Host-only TypeScript and Codama contract parity check for `06-anchor-dropin`.

#![forbid(unsafe_code)]

use blubber_example_anchor_dropin::{BalanceLedger, TreasuryLedger};

#[test]
fn generated_ts_and_codama_match_rustc_contract() {
    let accounts = &[TreasuryLedger::EXPORT, BalanceLedger::EXPORT];
    test_support::assert_ts_contract_matches(include_str!("../ts/schema.ts"), accounts);
    test_support::assert_codama_contract_matches(
        include_str!("../ts/codama-accounts.ts"),
        accounts,
        "./schema.ts",
    );
}
