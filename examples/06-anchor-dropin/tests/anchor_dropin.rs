//! Integration tests for the Blubber 0.8.0 Anchor `&mut [u8]` drop-in example.

#![forbid(unsafe_code)]

use blubber::prelude::*;
use blubber_example_anchor_dropin::{
    export_anchor_schema_json, init_treasury, migrate_borsh_in_place, migrate_zero_copy_slab,
    rent_exempt_minimum, rent_refund_lamports, transfer_with_fee, BalanceLedger, TreasuryLedger,
    TreasuryLedgerInit, LEGACY_BORSH_DISC, LEGACY_ENTRY_LEN, LEGACY_SLAB_DISC, LEGACY_SLAB_LEN,
};

/// Minimal stand-in for Anchor's `AccountInfo` showing `try_borrow_mut_data` + `resize`.
struct SimulatedAnchorAccount {
    data: Vec<u8>,
    lamports: u64,
}

impl SimulatedAnchorAccount {
    fn new(len: usize) -> Self {
        Self {
            data: vec![0u8; len],
            lamports: rent_exempt_minimum(len),
        }
    }

    fn try_borrow_mut_data(&mut self) -> &mut [u8] {
        &mut self.data
    }

    fn resize_and_refund(&mut self, new_len: usize) -> u64 {
        let old_len = self.data.len();
        self.data.resize(new_len, 0);
        let refund = rent_refund_lamports(old_len, new_len);
        self.lamports -= refund;
        refund
    }
}

fn addr(tag: u8) -> Address {
    let mut bytes = [0u8; 32];
    bytes[0] = tag;
    bytes[31] = tag;
    Address::new_from_array(bytes)
}

#[test]
fn rent_comparison_fixed_zero_copy_slab_vs_blubber() {
    let auth = addr(1);
    let slab_rent = rent_exempt_minimum(LEGACY_SLAB_LEN);
    assert_eq!(LEGACY_SLAB_LEN, 10_280);
    assert_eq!(slab_rent, 72_439_680); // 0.07243968 SOL

    // `TreasuryLedger` (0 notes):
    // 16 B header + 34 B fixed prefix + 4 B var dir + 4 B Map hdr + 4 B empty List hdr = 62 B base, + 40 B per entry.
    for (count, expected_bytes) in [(0usize, 62usize), (5, 262), (20, 862), (50, 2_062)] {
        let entries: Vec<(Address, u64)> = (1..=count)
            .map(|i| (addr(i as u8), (i as u64) * 1_000))
            .collect();
        let init = TreasuryLedgerInit {
            authority: auth,
            fee_bps: 100,
            balances: &entries,
            notes: &[],
        };
        let encoded_len = TreasuryLedger::encoded_len_of(&init).unwrap() as usize;
        assert_eq!(encoded_len, expected_bytes);

        let mut buf = vec![0u8; encoded_len];
        let used = init_treasury(&mut buf, auth, 100, &entries).unwrap() as usize;
        assert_eq!(used, expected_bytes);
    }

    // At 20 entries: 862 B vs 10,280 B -> >90% rent saved.
    let blubber_20_rent = rent_exempt_minimum(862);
    assert_eq!(blubber_20_rent, 6_890_400); // 0.00689040 SOL
    let saved_pct = ((slab_rent - blubber_20_rent) as f64 / slab_rent as f64) * 100.0;
    assert!(
        saved_pct > 90.0,
        "expected >90% rent savings at 20 entries, got {saved_pct:.2}%"
    );
}

#[test]
fn anchor_mut_slice_init_and_disjoint_edit() {
    let auth = addr(1);
    let alice = addr(2);
    let bob = addr(3);
    let fee_vault = addr(4);

    let mut account = SimulatedAnchorAccount::new(512);
    let init_used = init_treasury(
        account.try_borrow_mut_data(),
        auth,
        100, // 1% fee
        &[(alice, 1_000), (bob, 250), (fee_vault, 0)],
    )
    .unwrap();
    assert_eq!(init_used, 182); // 62 + 3 * 40

    let after_used = transfer_with_fee(
        account.try_borrow_mut_data(),
        auth,
        alice,
        bob,
        fee_vault,
        100,
        "invoice-42",
    )
    .unwrap();
    // First item in empty List<Str> adds 4 B chunk_count + 2 B chunk_hdr + 10 B payload = 16 B.
    assert_eq!(after_used, init_used + 16);

    // 16-byte account header checks: ver == 2, flags == 0, edit_gen == 1 after one edit.
    assert_eq!(account.data[12], 2);
    assert_eq!(account.data[13], 0);
    assert_eq!(u16::from_le_bytes([account.data[14], account.data[15]]), 1);

    // Reopen across simulated CPI boundary with full verification and check exact balances and memo.
    TreasuryLedger::verify(&account.data).unwrap();
    let view = TreasuryLedger::open(&account.data).unwrap();
    assert_eq!(view.authority(), auth);
    assert_eq!(view.fee_bps(), 100);
    assert_eq!(view.balances().unwrap().get(&alice).unwrap(), Some(900));
    assert_eq!(view.balances().unwrap().get(&bob).unwrap(), Some(349));
    assert_eq!(view.balances().unwrap().get(&fee_vault).unwrap(), Some(1));
    assert_eq!(view.notes().unwrap().get(0).unwrap(), Some("invoice-42"));
}

#[test]
fn same_pda_borsh_to_blubber_in_place_migration() {
    let auth = addr(1);
    let entries = [(addr(2), 500u64), (addr(5), 1_500u64), (addr(9), 2_500u64)];

    // Build an Anchor Borsh #[account] layout:
    // [8 B disc | 32 B authority | 2 B fee_bps | 4 B u32 map len | sorted (Address, u64) pairs].
    let mut borsh_payload = Vec::new();
    borsh_payload.extend_from_slice(&auth.to_bytes());
    borsh_payload.extend_from_slice(&50u16.to_le_bytes());
    borsh_payload.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (k, v) in entries {
        borsh_payload.extend_from_slice(&k.to_bytes());
        borsh_payload.extend_from_slice(&v.to_le_bytes());
    }
    let payload_len = borsh_payload.len();

    let mut account = SimulatedAnchorAccount::new(8 + payload_len);
    account.data[..8].copy_from_slice(&LEGACY_BORSH_DISC);
    account.data[8..].copy_from_slice(&borsh_payload);

    // Anchor handler grows by +8 B (`AccountInfo::resize(old_len + 8)`) for the 16-byte header.
    account.data.resize(16 + payload_len, 0xAA);

    let used =
        migrate_borsh_in_place(account.try_borrow_mut_data(), auth, payload_len).unwrap() as usize;
    assert_eq!(used, 16 + payload_len);
    assert_eq!(&account.data[..8], &BalanceLedger::DISCRIMINATOR);
    assert_eq!(account.data[12], 2);

    BalanceLedger::verify(&account.data).unwrap();
    let view = BalanceLedger::open(&account.data).unwrap();
    assert_eq!(view.authority(), auth);
    assert_eq!(view.fee_bps(), 50);
    for (k, v) in entries {
        assert_eq!(view.balances().unwrap().get(&k).unwrap(), Some(v));
    }

    // Running migration a second time fails the legacy discriminator check cleanly.
    let err = migrate_borsh_in_place(account.try_borrow_mut_data(), auth, payload_len).unwrap_err();
    assert!(matches!(
        err,
        Error::Fault {
            kind: ErrorKind::Discriminator,
            ..
        }
    ));

    // Unsorted Borsh payload is rejected BEFORE shifting or touching any byte.
    let mut bad = vec![0x77u8; 16 + 32 + 2 + 4 + 2 * 40];
    bad[..8].copy_from_slice(&LEGACY_BORSH_DISC);
    bad[8..40].copy_from_slice(&auth.to_bytes());
    bad[40..42].copy_from_slice(&50u16.to_le_bytes());
    bad[42..46].copy_from_slice(&2u32.to_le_bytes());
    bad[46..78].copy_from_slice(&addr(9).to_bytes()); // descending keys!
    bad[78..86].copy_from_slice(&1u64.to_le_bytes());
    bad[86..118].copy_from_slice(&addr(2).to_bytes());
    bad[118..126].copy_from_slice(&2u64.to_le_bytes());
    let snapshot = bad.clone();
    let bad_err = migrate_borsh_in_place(&mut bad, auth, 32 + 2 + 4 + 2 * 40).unwrap_err();
    assert!(matches!(
        bad_err,
        Error::Fault {
            kind: ErrorKind::UnsortedKeys,
            ..
        }
    ));
    assert_eq!(
        bad, snapshot,
        "failed prefix migration must not mutate bytes"
    );

    // Invalid fee_bps (> 10_000) is also rejected BEFORE shifting or touching any byte.
    let mut bad_fee = vec![0x55u8; 16 + 32 + 2 + 4];
    bad_fee[..8].copy_from_slice(&LEGACY_BORSH_DISC);
    bad_fee[8..40].copy_from_slice(&auth.to_bytes());
    bad_fee[40..42].copy_from_slice(&10_001u16.to_le_bytes());
    bad_fee[42..46].copy_from_slice(&0u32.to_le_bytes());
    let fee_snap = bad_fee.clone();
    assert!(matches!(
        migrate_borsh_in_place(&mut bad_fee, auth, 32 + 2 + 4).unwrap_err(),
        Error::Fault {
            kind: ErrorKind::InvalidBoundary,
            ..
        }
    ));
    assert_eq!(
        bad_fee, fee_snap,
        "invalid fee_bps migration must not mutate bytes"
    );
}

#[test]
fn same_pda_zero_copy_slab_to_compact_blubber_and_rent_refund() {
    let auth = addr(1);
    let mut account = SimulatedAnchorAccount::new(LEGACY_SLAB_LEN);
    account.data[..8].copy_from_slice(&LEGACY_SLAB_DISC);
    account.data[8..40].copy_from_slice(&auth.to_bytes());

    // Populate 20 entries in reverse order scattered across the 256-slot fixed slab.
    for i in 0..20usize {
        let slot_index = (19 - i) * 5;
        let offset = 40 + slot_index * LEGACY_ENTRY_LEN;
        let owner = addr((i + 10) as u8);
        let balance = ((i + 1) as u64) * 500;
        account.data[offset..offset + 32].copy_from_slice(&owner.to_bytes());
        account.data[offset + 32..offset + 40].copy_from_slice(&balance.to_le_bytes());
    }

    let receipt =
        migrate_zero_copy_slab(account.try_borrow_mut_data(), auth, 75, "migrated").unwrap();
    assert_eq!(receipt.old_len, 10_280);
    assert_eq!(receipt.migrated_entries, 20);
    // 862 B (20 entries, empty notes) + 6 B (List non-empty hdr) + 8 B ("migrated") = 876 B.
    assert_eq!(receipt.new_len, 862 + 6 + "migrated".len());
    assert_eq!(receipt.new_len, 876);
    assert_eq!(
        receipt.rent_refund_lamports,
        rent_refund_lamports(10_280, receipt.new_len)
    );
    assert_eq!(receipt.rent_refund_lamports, 65_451_840); // 0.06545184 SOL refunded (>90%)

    // Trailing spare bytes in the pre-shrink slab are zeroed before resize.
    assert!(account.data[receipt.new_len..].iter().all(|&b| b == 0));

    // Anchor handler drops borrow, resizes to `new_len`, and refunds excess lamports.
    let refunded = account.resize_and_refund(receipt.new_len);
    assert_eq!(refunded, receipt.rent_refund_lamports);
    assert_eq!(account.lamports, rent_exempt_minimum(receipt.new_len));

    TreasuryLedger::verify(&account.data).unwrap();
    let view = TreasuryLedger::open(&account.data).unwrap();
    assert_eq!(view.authority(), auth);
    assert_eq!(view.fee_bps(), 75);
    assert_eq!(view.balances().unwrap().len().unwrap(), 20);
    assert_eq!(view.notes().unwrap().get(0).unwrap(), Some("migrated"));
    for i in 0..20usize {
        let owner = addr((i + 10) as u8);
        let expected = ((i + 1) as u64) * 500;
        assert_eq!(
            view.balances().unwrap().get(&owner).unwrap(),
            Some(expected)
        );
    }
}

#[test]
fn full_256_entry_zero_copy_slab_migrates_when_pre_grown() {
    let auth = addr(1);
    let mut account = SimulatedAnchorAccount::new(LEGACY_SLAB_LEN);
    account.data[..8].copy_from_slice(&LEGACY_SLAB_DISC);
    account.data[8..40].copy_from_slice(&auth.to_bytes());

    let make_unique_addr = |idx: usize| -> Address {
        let mut bytes = [0u8; 32];
        let tag = (idx as u16) + 1;
        bytes[..2].copy_from_slice(&tag.to_be_bytes());
        Address::new_from_array(bytes)
    };

    for i in 0..256usize {
        let offset = 40 + i * LEGACY_ENTRY_LEN;
        let owner = make_unique_addr(255 - i);
        let balance = ((i + 1) as u64) * 10;
        account.data[offset..offset + 32].copy_from_slice(&owner.to_bytes());
        account.data[offset + 32..offset + 40].copy_from_slice(&balance.to_le_bytes());
    }

    // Without pre-growing, a full 256-entry slab needs 62 + 256 * 40 = 10,302 B > 10,280 B
    // and fails atomically with Capacity (leaving the slab untouched).
    let snap = account.data.clone();
    let err = migrate_zero_copy_slab(account.try_borrow_mut_data(), auth, 50, "").unwrap_err();
    assert!(matches!(
        err,
        Error::Fault {
            kind: ErrorKind::Capacity,
            ..
        }
    ));
    assert_eq!(account.data, snap);

    // Pre-grow the account to 10,368 B (matching Anchor `AccountInfo::resize(10_368)`),
    // then migrate all 256 entries plus a migration note cleanly in place.
    account.data.resize(10_368, 0);
    let receipt =
        migrate_zero_copy_slab(account.try_borrow_mut_data(), auth, 50, "full-256").unwrap();
    assert_eq!(receipt.old_len, 10_368);
    assert_eq!(receipt.migrated_entries, 256);
    assert_eq!(receipt.new_len, 62 + 256 * 40 + 6 + "full-256".len()); // 10,316 B
    assert!(account.data[receipt.new_len..].iter().all(|&b| b == 0));

    TreasuryLedger::verify(&account.data).unwrap();
    let view = TreasuryLedger::open(&account.data).unwrap();
    assert_eq!(view.authority(), auth);
    assert_eq!(view.fee_bps(), 50);
    assert_eq!(view.balances().unwrap().len().unwrap(), 256);
    assert_eq!(view.notes().unwrap().get(0).unwrap(), Some("full-256"));
    assert_eq!(
        view.balances()
            .unwrap()
            .get(&make_unique_addr(255))
            .unwrap(),
        Some(10)
    );
    assert_eq!(
        view.balances().unwrap().get(&make_unique_addr(0)).unwrap(),
        Some(2_560)
    );
}

#[test]
fn zero_writes_on_capacity_error() {
    let auth = addr(1);
    let alice = addr(2);
    let bob = addr(3);
    let fee_vault = addr(4);

    // Exact-fit buffer with 0 spare bytes: any non-empty memo must fail with Capacity
    // and leave EVERY byte (including balances!) untouched.
    let init = TreasuryLedgerInit {
        authority: auth,
        fee_bps: 100,
        balances: &[(alice, 1_000), (bob, 200), (fee_vault, 0)],
        notes: &[],
    };
    let exact_len = TreasuryLedger::encoded_len_of(&init).unwrap() as usize;
    let mut data = vec![0u8; exact_len];
    init_treasury(
        &mut data,
        auth,
        100,
        &[(alice, 1_000), (bob, 200), (fee_vault, 0)],
    )
    .unwrap();
    let snapshot = data.clone();

    let err =
        transfer_with_fee(&mut data, auth, alice, bob, fee_vault, 100, "too-big").unwrap_err();
    assert!(matches!(
        err,
        Error::Fault {
            kind: ErrorKind::Capacity,
            ..
        }
    ));
    assert_eq!(
        data, snapshot,
        "Capacity failure must leave account bytes untouched"
    );

    // `TreasuryLedger::init` also leaves every byte untouched on an undersized buffer.
    let mut tiny = vec![0u8; 32];
    let tiny_snap = tiny.clone();
    let init_err = TreasuryLedger::init(&mut tiny, init).unwrap_err();
    assert!(matches!(
        init_err,
        Error::Fault {
            kind: ErrorKind::UsedLength,
            ..
        }
    ));
    assert_eq!(tiny, tiny_snap);
}

#[test]
fn exports_schema_json_for_blubber_codegen_codama() {
    let json = export_anchor_schema_json().unwrap();
    assert!(json.contains("\"version\": 3"));
    assert!(json.contains("\"TreasuryLedger\""));
    assert!(json.contains("\"BalanceLedger\""));
    assert!(json.contains("\"map\""));
    assert!(json.contains("\"list\""));
    assert!(json.contains("\"balances\""));
    assert!(json.contains("\"notes\""));
}
