//! Compiled SBF `.so` adversarial Mollusk tests for `06-anchor-dropin`.

#![cfg(feature = "sbf-tests")]
#![forbid(unsafe_code)]

use blubber_example_anchor_dropin::{
    rent_exempt_minimum, BalanceLedger, TreasuryLedger, LEGACY_BORSH_DISC, LEGACY_SLAB_DISC,
    LEGACY_SLAB_LEN, SIGHASH_INIT, SIGHASH_MIGRATE_BORSH, SIGHASH_MIGRATE_SLAB, SIGHASH_TRANSFER,
};
use solana_account::Account;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;
use test_support::{push_u16_str, Harness, Hint, SchemaSpec};

const PROGRAM: Pubkey = Pubkey::new_from_array([0x66; 32]);
const AUTH: Pubkey = Pubkey::new_from_array([0x61; 32]);
const ALICE: Pubkey = Pubkey::new_from_array([0x62; 32]);
const BOB: Pubkey = Pubkey::new_from_array([0x63; 32]);
const FEE_VAULT: Pubkey = Pubkey::new_from_array([0x64; 32]);
const RECIPIENT: Pubkey = Pubkey::new_from_array([0x65; 32]);

fn ix_init(ledger: Pubkey, auth: Pubkey, fee_bps: u16, entries: &[(Pubkey, u64)]) -> Instruction {
    let mut data = SIGHASH_INIT.to_vec();
    data.extend_from_slice(&fee_bps.to_le_bytes());
    data.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (k, v) in entries {
        data.extend_from_slice(k.as_ref());
        data.extend_from_slice(&v.to_le_bytes());
    }
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(ledger, false),
            AccountMeta::new_readonly(auth, true),
        ],
        data,
    }
}

fn ix_transfer(
    ledger: Pubkey,
    auth: Pubkey,
    from: Pubkey,
    to: Pubkey,
    fee_vault: Pubkey,
    amount: u64,
    memo: &str,
) -> Instruction {
    let mut data = SIGHASH_TRANSFER.to_vec();
    data.extend_from_slice(from.as_ref());
    data.extend_from_slice(to.as_ref());
    data.extend_from_slice(fee_vault.as_ref());
    data.extend_from_slice(&amount.to_le_bytes());
    push_u16_str(&mut data, memo);
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(ledger, false),
            AccountMeta::new_readonly(auth, true),
        ],
        data,
    }
}

fn ix_migrate_borsh(ledger: Pubkey, auth: Pubkey, legacy_payload_len: u32) -> Instruction {
    let mut data = SIGHASH_MIGRATE_BORSH.to_vec();
    data.extend_from_slice(&legacy_payload_len.to_le_bytes());
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(ledger, false),
            AccountMeta::new_readonly(auth, true),
        ],
        data,
    }
}

fn ix_migrate_slab(
    ledger: Pubkey,
    auth: Pubkey,
    recipient: Pubkey,
    fee_bps: u16,
    note: &str,
) -> Instruction {
    let mut data = SIGHASH_MIGRATE_SLAB.to_vec();
    data.extend_from_slice(&fee_bps.to_le_bytes());
    push_u16_str(&mut data, note);
    Instruction {
        program_id: PROGRAM,
        accounts: vec![
            AccountMeta::new(ledger, false),
            AccountMeta::new_readonly(auth, true),
            AccountMeta::new(recipient, false),
        ],
        data,
    }
}

#[test]
fn sbf_anchor_dropin_full_adversarial_matrix() {
    let mut h = Harness::new(
        PROGRAM,
        "blubber_example_anchor_dropin",
        &[
            SchemaSpec::of::<TreasuryLedger>(),
            SchemaSpec::of::<BalanceLedger>(),
        ],
    );
    h.fund(AUTH, 10_000_000);
    h.fund(RECIPIENT, 10_000_000);

    // 1. Pre-allocated Anchor account -> init + transfer audited across all 22 vectors!
    let treasury_ledger = Pubkey::new_from_array([0x71; 32]);
    let treasury_len = 512usize;
    h.put(
        treasury_ledger,
        Account::new_with_data(
            rent_exempt_minimum(treasury_len),
            vec![0u8; treasury_len],
            &PROGRAM,
        ),
    );
    h.audit_with(
        &ix_init(
            treasury_ledger,
            AUTH,
            100,
            &[(ALICE, 1_000), (BOB, 250), (FEE_VAULT, 0)],
        ),
        &[Hint::AnySigner(1)],
    );
    h.audit(&ix_transfer(
        treasury_ledger,
        AUTH,
        ALICE,
        BOB,
        FEE_VAULT,
        100,
        "inv-42",
    ));

    // 2. Legacy Anchor Borsh account (pre-grown by 8 B) -> migrate in place!
    let borsh_ledger = Pubkey::new_from_array([0x72; 32]);
    let mut borsh_bytes = Vec::new();
    borsh_bytes.extend_from_slice(&LEGACY_BORSH_DISC);
    borsh_bytes.extend_from_slice(AUTH.as_ref());
    borsh_bytes.extend_from_slice(&250u16.to_le_bytes());
    borsh_bytes.extend_from_slice(&2u32.to_le_bytes());
    borsh_bytes.extend_from_slice(ALICE.as_ref());
    borsh_bytes.extend_from_slice(&500u64.to_le_bytes());
    borsh_bytes.extend_from_slice(BOB.as_ref());
    borsh_bytes.extend_from_slice(&900u64.to_le_bytes());
    let legacy_payload_len = (borsh_bytes.len() - 8) as u32;
    borsh_bytes.resize(borsh_bytes.len() + 8, 0); // Anchor resize(+8)
    let borsh_len = borsh_bytes.len();
    h.put(
        borsh_ledger,
        Account::new_with_data(rent_exempt_minimum(borsh_len), borsh_bytes, &PROGRAM),
    );
    h.audit(&ix_migrate_borsh(borsh_ledger, AUTH, legacy_payload_len));

    // 3. Legacy 10,280 B Anchor zero_copy slab -> migrate + shrink + refund rent!
    let slab_ledger = Pubkey::new_from_array([0x73; 32]);
    let mut slab = vec![0u8; LEGACY_SLAB_LEN];
    slab[0..8].copy_from_slice(&LEGACY_SLAB_DISC);
    slab[8..40].copy_from_slice(AUTH.as_ref());
    slab[40..72].copy_from_slice(ALICE.as_ref());
    slab[72..80].copy_from_slice(&777u64.to_le_bytes());
    h.put(
        slab_ledger,
        Account::new_with_data(rent_exempt_minimum(LEGACY_SLAB_LEN), slab, &PROGRAM),
    );
    let pre_rcpt = h.account(&RECIPIENT).lamports;
    h.audit_with(
        &ix_migrate_slab(slab_ledger, AUTH, RECIPIENT, 50, "v1-slab"),
        &[Hint::AllowAlias(1, 2)],
    );
    assert!(
        h.account(&RECIPIENT).lamports > pre_rcpt + 60_000_000,
        "expected >0.06 SOL rent refund after shrinking 10,280 B slab"
    );
    assert!(h.account(&slab_ledger).data.len() < 200);
}
