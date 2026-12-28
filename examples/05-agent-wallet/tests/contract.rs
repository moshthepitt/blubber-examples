//! Host-only contract, 3-level nested SliceStore, Borsh 32 KiB heap comparison,
//! and stateful proptest checks for `05-agent-wallet`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use blubber::{Address, FixedOption};
use blubber_example_agent_wallet::logic::{self, PolicyError};
use blubber_example_agent_wallet::{
    AgentSessionInit, AgentWallet, AgentWalletInit, ProposalInit, ProposalStatus, SessionStatus,
    SpendWindow,
};
use borsh::{BorshDeserialize, BorshSerialize};
use proptest::prelude::*;

#[test]
fn generated_ts_matches_rustc_contract() {
    let ts = include_str!("../ts/schema.ts");
    let json = blubber::meta::export_schema_json(&[AgentWallet::META]).expect("export schema IR");
    let doc = blubber_codegen::load_schema_json(&json).expect("load schema IR");
    let expected = blubber_codegen::emit_typescript(
        &doc,
        &blubber_codegen::TsEmitOptions {
            emit_kit_helpers: true,
        },
    );
    assert_eq!(ts, expected, "AgentWallet TS contract drifted from rustc");
}

#[test]
fn host_three_level_nested_slice_store_roundtrip() {
    let owner = Address::new_from_array([1; 32]);
    let g1 = Address::new_from_array([2; 32]);
    let g2 = Address::new_from_array([3; 32]);
    let agent = Address::new_from_array([4; 32]);
    let mint = Address::new_from_array([5; 32]);
    let dest = Address::new_from_array([6; 32]);
    let token_prog = blubber::Address::new_from_array([7; 32]);

    let mut backing = vec![0u8; 4096];
    AgentWallet::init(
        &mut backing,
        AgentWalletInit {
            owner,
            salt: 42,
            vault_bump: 254,
            threshold: 2,
            guardian_epoch: 1,
            next_proposal_id: 1,
            paused: false,
            active_sessions: 0,
            active_escalations: 0,
            guardians: &[g1, g2],
            sessions: &[],
            escalations: &[],
        },
    )
    .unwrap();

    // Level 1 -> Level 2 -> Level 3 nested mutations inside a single Blubber edit.
    AgentWallet::edit(&mut backing, |w| {
        let _ = w.sessions().insert(
            agent,
            AgentSessionInit {
                expires_at: FixedOption::some(2_000_000_000),
                status: SessionStatus::Active,
                label: "dca-bot-v1",
                allowed_programs: &[token_prog],
                mint_limits: &[(
                    mint,
                    SpendWindow {
                        per_tx_cap: 500,
                        window_cap: 1_000,
                        window_secs: 3_600,
                        window_start: 0,
                        window_spent: 0,
                    },
                )],
            },
        )?;
        w.set_active_sessions(1);

        // In-place fixed update at level 3 (`Map<Address, SpendWindow>` inside `AgentSession`).
        let mut limits = w
            .sessions()
            .at_mut(&agent)?
            .into_mint_limits()?
            .fixed_mut()?;
        let mut win = limits.get_mut(&mint)?.unwrap();
        let mut val = win.get()?;
        val.window_start = 1_000;
        val.window_spent = 400;
        win.set(val);

        // Escalation proposal with `List<u8>` calldata (`b.byteList()`).
        let _ = w.escalations().insert(
            1,
            ProposalInit {
                proposer: agent,
                epoch: 1,
                expires_at: 2_000_000_000,
                amount: 25_000,
                mint,
                destination: dest,
                status: ProposalStatus::Pending,
                memo: "rebalance treasury",
                approvals: &[g1],
                calldata: &[0xde, 0xad, 0xbe, 0xef, 0x01, 0x02],
            },
        )?;
        w.set_active_escalations(1);
        Ok(())
    })
    .unwrap();

    let view = AgentWallet::read(&backing).unwrap();
    assert_eq!(view.owner(), owner);
    assert_eq!(view.salt(), 42);
    assert_eq!(view.active_sessions(), 1);
    assert_eq!(view.active_escalations(), 1);

    let session = view.sessions().unwrap().get(&agent).unwrap().unwrap();
    assert_eq!(session.label().unwrap(), "dca-bot-v1");
    assert_eq!(session.status().unwrap(), SessionStatus::Active);
    assert_eq!(
        session.allowed_programs().unwrap().get(0).unwrap(),
        Some(token_prog)
    );
    let win = session.mint_limits().unwrap().get(&mint).unwrap().unwrap();
    assert_eq!(win.window_start, 1_000);
    assert_eq!(win.window_spent, 400);

    let prop = view.escalations().unwrap().get(&1).unwrap().unwrap();
    assert_eq!(prop.memo().unwrap(), "rebalance treasury");
    assert_eq!(prop.approvals().unwrap().get(0).unwrap(), Some(g1));
    assert_eq!(prop.calldata().unwrap().len(), 6);
    assert_eq!(prop.calldata().unwrap().get(0).unwrap(), Some(0xde));
    assert_eq!(prop.calldata().unwrap().get(5).unwrap(), Some(0x02));
}

// ============================================================================
// Borsh 32 KiB SBF Heap OOM Comparison vs Blubber (0 B heap)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
struct BorshSpendWindow {
    per_tx_cap: u64,
    window_cap: u64,
    window_secs: i64,
    window_start: i64,
    window_spent: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
enum BorshSessionStatus {
    Active,
    Suspended { suspended_at: i64 },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
enum BorshProposalStatus {
    Pending,
    Executed { executed_at: i64 },
    Rejected { rejected_at: i64 },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
struct BorshAgentSession {
    expires_at: Option<i64>,
    status: BorshSessionStatus,
    label: String,
    allowed_programs: Vec<[u8; 32]>,
    mint_limits: BTreeMap<[u8; 32], BorshSpendWindow>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
struct BorshProposal {
    proposer: [u8; 32],
    epoch: u32,
    expires_at: i64,
    amount: u64,
    mint: [u8; 32],
    destination: [u8; 32],
    status: BorshProposalStatus,
    memo: String,
    approvals: Vec<[u8; 32]>,
    calldata: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
struct BorshAgentWallet {
    discriminator: [u8; 8],
    owner: [u8; 32],
    salt: u64,
    vault_bump: u8,
    threshold: u8,
    guardian_epoch: u32,
    next_proposal_id: u64,
    paused: bool,
    active_sessions: u32,
    active_escalations: u32,
    guardians: Vec<[u8; 32]>,
    sessions: BTreeMap<[u8; 32], BorshAgentSession>,
    escalations: BTreeMap<u64, BorshProposal>,
}

/// Deterministic lower-bound estimate of heap bytes allocated by a standard Solana
/// bump allocator (`HEAP_LENGTH = 32,768 B`, zero deallocation!) when deserializing
/// a `BorshAgentWallet` via `borsh::from_slice`, mutating one `SpendWindow`, and
/// re-serializing via `borsh::to_vec`:
/// - `Vec::with_capacity` / `String` / `BTreeMap` node buffers allocated during `from_slice`
/// - `BTreeMap` internal B-tree nodes in Rust std (`B = 6`, capacity 11 keys + 11 vals per leaf)
/// - `borsh::to_vec` output buffer growth (`Vec` doubling in bump allocator retains prior slabs!)
fn borsh_bump_heap_lower_bound(w: &BorshAgentWallet, borsh_wire_len: usize) -> usize {
    use core::mem::size_of;
    let mut heap = 0usize;

    // 1. guardians Vec<[u8; 32]>
    heap += w.guardians.len() * 32;

    // 2. sessions BTreeMap<[u8; 32], BorshAgentSession>
    // Each BTreeMap leaf node holds up to 11 (K, V) pairs + node metadata (~32 B).
    let sess_entry_sz = 32 + size_of::<BorshAgentSession>();
    let sess_nodes = w.sessions.len().div_ceil(11).max(1);
    heap += sess_nodes * (11 * sess_entry_sz + 32);

    for s in w.sessions.values() {
        heap += s.label.len();
        heap += s.allowed_programs.len() * 32;
        let lim_entry_sz = 32 + size_of::<BorshSpendWindow>();
        let lim_nodes = s.mint_limits.len().div_ceil(11).max(1);
        heap += lim_nodes * (11 * lim_entry_sz + 32);
    }

    // 3. escalations BTreeMap<u64, BorshProposal>
    let prop_entry_sz = 8 + size_of::<BorshProposal>();
    let prop_nodes = w.escalations.len().div_ceil(11).max(1);
    heap += prop_nodes * (11 * prop_entry_sz + 32);

    for p in w.escalations.values() {
        heap += p.memo.len();
        heap += p.approvals.len() * 32;
        heap += p.calldata.len();
    }

    // 4. Anchor/Borsh re-serialization (`try_serialize` into account or `to_vec`):
    // Even with direct `serialize(&mut &mut account_data[..])` (no to_vec), the
    // deserialized tree alone consumes `heap`. With `to_vec`, add `borsh_wire_len`.
    let _ = borsh_wire_len;
    heap
}

fn key_bytes(tag: u8, idx: usize) -> [u8; 32] {
    let mut k = [0u8; 32];
    k[0] = tag;
    k[1..9].copy_from_slice(&(idx as u64).to_be_bytes());
    k
}

#[test]
fn borsh_32kib_heap_oom_comparison_vs_blubber() {
    const SOLANA_DEFAULT_HEAP_BYTES: usize = 32 * 1024;

    // Realistic production smart-account fleet:
    // 5 guardians, 20 active AI-agent sessions (each with 3 allowed programs + 4 mint limits),
    // and 24 pending/historical escalation proposals (each with 2 approvals + 256 B calldata).
    let n_guardians = 5usize;
    let n_sessions = 20usize;
    let n_progs = 3usize;
    let n_mints = 4usize;
    let n_proposals = 24usize;
    let calldata = vec![0xABu8; 256];

    let guardians_raw: Vec<[u8; 32]> = (0..n_guardians).map(|i| key_bytes(1, i)).collect();
    let guardians_addr: Vec<Address> = guardians_raw
        .iter()
        .copied()
        .map(Address::new_from_array)
        .collect();

    let mut borsh_sessions = BTreeMap::new();
    for s in 0..n_sessions {
        let agent = key_bytes(2, s);
        let allowed_programs: Vec<[u8; 32]> = (0..n_progs).map(|p| key_bytes(3, p)).collect();
        let mut mint_limits = BTreeMap::new();
        for m in 0..n_mints {
            mint_limits.insert(
                key_bytes(4, m),
                BorshSpendWindow {
                    per_tx_cap: 1_000_000,
                    window_cap: 10_000_000,
                    window_secs: 86_400,
                    window_start: 1_700_000_000,
                    window_spent: 250_000,
                },
            );
        }
        borsh_sessions.insert(
            agent,
            BorshAgentSession {
                expires_at: Some(1_800_000_000),
                status: BorshSessionStatus::Active,
                label: format!("autonomous-agent-session-{s:02}"),
                allowed_programs,
                mint_limits,
            },
        );
    }

    let mut borsh_escalations = BTreeMap::new();
    for p in 0..n_proposals {
        borsh_escalations.insert(
            (p + 1) as u64,
            BorshProposal {
                proposer: key_bytes(2, p % n_sessions),
                epoch: 1,
                expires_at: 1_800_000_000,
                amount: 50_000_000,
                mint: key_bytes(4, 0),
                destination: key_bytes(5, p),
                status: BorshProposalStatus::Pending,
                memo: format!("treasury-escalation-proposal-{p:02}"),
                approvals: vec![guardians_raw[0], guardians_raw[1]],
                calldata: calldata.clone(),
            },
        );
    }

    let borsh_wallet = BorshAgentWallet {
        discriminator: AgentWallet::DISCRIMINATOR,
        owner: key_bytes(0, 0),
        salt: 1,
        vault_bump: 255,
        threshold: 3,
        guardian_epoch: 1,
        next_proposal_id: (n_proposals + 1) as u64,
        paused: false,
        active_sessions: n_sessions as u32,
        active_escalations: n_proposals as u32,
        guardians: guardians_raw.clone(),
        sessions: borsh_sessions,
        escalations: borsh_escalations,
    };

    let borsh_wire = borsh::to_vec(&borsh_wallet).expect("borsh serialize");
    let roundtrip = BorshAgentWallet::try_from_slice(&borsh_wire).expect("borsh deserialize");
    assert_eq!(roundtrip, borsh_wallet);
    let borsh_deserialize_heap = borsh_bump_heap_lower_bound(&borsh_wallet, borsh_wire.len());

    // Build the exact equivalent state in Blubber (zero heap allocator in SBF!).
    let mut blubber_buf = vec![0u8; 48 * 1024];
    AgentWallet::init(
        &mut blubber_buf,
        AgentWalletInit {
            owner: Address::new_from_array(key_bytes(0, 0)),
            salt: 1,
            vault_bump: 255,
            threshold: 3,
            guardian_epoch: 1,
            next_proposal_id: (n_proposals + 1) as u64,
            paused: false,
            active_sessions: n_sessions as u32,
            active_escalations: n_proposals as u32,
            guardians: &guardians_addr,
            sessions: &[],
            escalations: &[],
        },
    )
    .unwrap();

    let progs_addr: Vec<Address> = (0..n_progs)
        .map(|p| Address::new_from_array(key_bytes(3, p)))
        .collect();
    let limits_pairs: Vec<(Address, SpendWindow)> = (0..n_mints)
        .map(|m| {
            (
                Address::new_from_array(key_bytes(4, m)),
                SpendWindow {
                    per_tx_cap: 1_000_000,
                    window_cap: 10_000_000,
                    window_secs: 86_400,
                    window_start: 1_700_000_000,
                    window_spent: 250_000,
                },
            )
        })
        .collect();

    let blubber_used = AgentWallet::edit(&mut blubber_buf, |w| {
        for s in 0..n_sessions {
            let label = format!("autonomous-agent-session-{s:02}");
            let _ = w.sessions().insert(
                Address::new_from_array(key_bytes(2, s)),
                AgentSessionInit {
                    expires_at: FixedOption::some(1_800_000_000),
                    status: SessionStatus::Active,
                    label: &label,
                    allowed_programs: &progs_addr,
                    mint_limits: &limits_pairs,
                },
            )?;
        }
        for p in 0..n_proposals {
            let memo = format!("treasury-escalation-proposal-{p:02}");
            let _ = w.escalations().insert(
                (p + 1) as u64,
                ProposalInit {
                    proposer: Address::new_from_array(key_bytes(2, p % n_sessions)),
                    epoch: 1,
                    expires_at: 1_800_000_000,
                    amount: 50_000_000,
                    mint: Address::new_from_array(key_bytes(4, 0)),
                    destination: Address::new_from_array(key_bytes(5, p)),
                    status: ProposalStatus::Pending,
                    memo: &memo,
                    approvals: &[guardians_addr[0], guardians_addr[1]],
                    calldata: &calldata,
                },
            )?;
        }
        Ok(w.used_len())
    })
    .unwrap() as usize;

    // Verify Blubber reads and mutates a single nested SpendWindow in place with 0 B heap.
    let target_agent = Address::new_from_array(key_bytes(2, 7));
    let target_mint = Address::new_from_array(key_bytes(4, 2));
    AgentWallet::edit(&mut blubber_buf[..blubber_used], |w| {
        let mut limits = w
            .sessions()
            .at_mut(&target_agent)?
            .into_mint_limits()?
            .fixed_mut()?;
        let mut cell = limits.get_mut(&target_mint)?.unwrap();
        let mut win = cell.get()?;
        win.window_spent += 100_000;
        cell.set(win);
        Ok(())
    })
    .unwrap();
    let v = AgentWallet::read(&blubber_buf[..blubber_used]).unwrap();
    let updated_win = v
        .sessions()
        .unwrap()
        .get(&target_agent)
        .unwrap()
        .unwrap()
        .mint_limits()
        .unwrap()
        .get(&target_mint)
        .unwrap()
        .unwrap();
    assert_eq!(updated_win.window_spent, 350_000);

    // Borsh's deserialized in-memory BTreeMap/Vec/String tree ALREADY exceeds Solana's 32 KiB
    // default SBF bump heap (before even allocating a re-serialization buffer!), while the
    // serialized account is 21,255 B in Borsh / 21,971 B in Blubber — and Blubber edits it
    // in place with 0 B heap!
    println!(
        "Borsh vs Blubber (20 sessions x 4 mints + 24 escalations x 256B calldata):\n  \
         Borsh wire size:           {} B\n  \
         Blubber wire size:         {} B\n  \
         Borsh deserialize heap:    >= {} B (Solana default SBF heap = {} B -> OOM!)\n  \
         Borsh + to_vec heap:       >= {} B\n  \
         Blubber SBF heap:          0 B (no_allocator!())",
        borsh_wire.len(),
        blubber_used,
        borsh_deserialize_heap,
        SOLANA_DEFAULT_HEAP_BYTES,
        borsh_deserialize_heap + borsh_wire.len(),
    );
    assert!(
        borsh_deserialize_heap > SOLANA_DEFAULT_HEAP_BYTES,
        "expected Borsh deserialize heap ({borsh_deserialize_heap} B) to exceed 32 KiB Solana heap"
    );
    assert!(
        blubber_used < 28 * 1024,
        "Blubber wire footprint should stay compact (< 28 KiB, got {blubber_used} B)"
    );
}

#[test]
fn now_zero_and_negative_timestamps_enforce_rolling_window_cap() {
    let w0 = logic::validate_spend_window(500, 700, 3_600).unwrap();
    // First spend at unix_timestamp == 0 initializes the active window with window_spent = 500.
    let w1 = logic::plan_agent_spend(false, true, false, 0, true, w0, 500, 0).unwrap();
    assert_eq!(w1.window_start, 0);
    assert_eq!(w1.window_spent, 500);
    // Second spend at unix_timestamp == 0 MUST accumulate (no window_start == 0 sentinel reset!).
    assert_eq!(
        logic::plan_agent_spend(false, true, false, 0, true, w1, 201, 0),
        Err(PolicyError::ExceedsWindowCap)
    );
    let w2 = logic::plan_agent_spend(false, true, false, 0, true, w1, 200, 0).unwrap();
    assert_eq!(w2.window_start, 0);
    assert_eq!(w2.window_spent, 700);
    // Negative timestamp (pre-epoch clock skew) also never resets active window.
    assert_eq!(
        logic::plan_agent_spend(false, true, false, 0, true, w2, 1, -100),
        Err(PolicyError::ExceedsWindowCap)
    );
}

proptest! {
    #[test]
    fn rolling_spend_window_never_exceeds_caps_or_resets_on_clock_skew(
        per_tx_cap in 1u64..10_000,
        window_mult in 1u64..10,
        window_secs in 1i64..86_400,
        initial_clock in -500i64..500,
        steps in prop::collection::vec((0u64..15_000, -500i64..100_000), 1..40),
    ) {
        let window_cap = per_tx_cap.saturating_mul(window_mult);
        let mut win = logic::validate_spend_window(per_tx_cap, window_cap, window_secs).unwrap();
        let mut clock = initial_clock;

        for (amount, delta_t) in steps {
            clock = clock.saturating_add(delta_t);
            let prev = win;
            match logic::plan_agent_spend(false, true, false, 0, true, win, amount, clock) {
                Ok(next) => {
                    prop_assert!(amount > 0 && amount <= per_tx_cap);
                    prop_assert!(next.window_spent > 0 && next.window_spent <= window_cap);
                    if prev.window_spent > 0 && clock >= prev.window_start {
                        prop_assert!(next.window_start >= prev.window_start);
                    }
                    // Clock moving backwards must NEVER reset an active window.
                    if prev.window_spent > 0 && clock < prev.window_start {
                        prop_assert_eq!(next.window_start, prev.window_start);
                        prop_assert_eq!(next.window_spent, prev.window_spent + amount);
                    }
                    win = next;
                }
                Err(PolicyError::ZeroAmount) => prop_assert_eq!(amount, 0),
                Err(PolicyError::ExceedsPerTxCap) => prop_assert!(amount > per_tx_cap),
                Err(PolicyError::ExceedsWindowCap) => {
                    prop_assert!(amount > 0 && amount <= per_tx_cap);
                    prop_assert!(prev.window_spent > 0);
                    prop_assert!((clock as i128) < (prev.window_start as i128) + (window_secs as i128));
                    prop_assert!((prev.window_spent as u128) + (amount as u128) > (window_cap as u128));
                }
                Err(other) => prop_assert!(false, "unexpected error {other:?}"),
            }
        }
    }

    #[test]
    fn guardian_config_and_quorum_invariants(
        threshold in 0u8..24,
        guardians_len in 0u8..24,
        approvals in 0u32..24,
        wallet_epoch in 1u32..10,
        prop_epoch in 1u32..10,
        now in 1_000i64..5_000,
        expires_at in 1_000i64..5_000,
    ) {
        let cfg_ok = logic::validate_guardian_config(threshold, guardians_len).is_ok();
        prop_assert_eq!(
            cfg_ok,
            threshold >= 1 && threshold <= guardians_len && guardians_len <= logic::MAX_GUARDIANS
        );
        if threshold >= 1 {
            let exec_ok = logic::check_can_execute(
                false, true, true, prop_epoch, wallet_epoch, now, expires_at, approvals, threshold,
            ).is_ok();
            prop_assert_eq!(
                exec_ok,
                prop_epoch == wallet_epoch && now <= expires_at && approvals >= u32::from(threshold)
            );
        }
    }
}
