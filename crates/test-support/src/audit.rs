//! Zero-reinvention stateful `MolluskContext` harness and 22-vector differential adversarial auditor.

use std::collections::{HashMap, HashSet};

use blubber::Account as BlubberAccount;
use mollusk_svm::result::{InstructionResult, ProgramResult};
use mollusk_svm::{Mollusk, MolluskContext};
use solana_account::Account;
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;
use solana_sdk_ids::system_program::ID as SYSTEM;

use crate::chaos::Chaos;
use crate::oracle::{
    parse_mint_supply, parse_token_balance, verify_post_step, SchemaSpec, FLAG_CLOSED,
    FLAG_CPI_LOCK, SPL_TOKEN_ID, TOKEN_2022_ID, TOMBSTONE, WIRE_VERSION,
};

const ATTACKER: Pubkey = Pubkey::new_from_array([0xDE; 32]);
const FAKE_PROGRAM: Pubkey = Pubkey::new_from_array([0xFE; 32]);
const ATA_ID: Pubkey = solana_pubkey::pubkey!("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL");
const SYSVAR_IX_ID: Pubkey = solana_pubkey::pubkey!("Sysvar1nstructions1111111111111111111111111");

/// Optional non-inferable hints for [`Harness::audit_with`].
#[derive(Clone, Copy, Debug)]
pub enum Hint<'a> {
    /// Account slot `idx` is a canonical PDA derived from `seeds` under `program_id`.
    Pda(usize, &'a [&'a [u8]]),
    /// Account slot `idx` is a signer whose exact identity is not restricted (e.g. a permissionless crank or pure fee payer).
    AnySigner(usize),
    /// Account slots `(a, b)` are intentionally allowed to alias the same address (e.g. `owner == payer`).
    AllowAlias(usize, usize),
    /// Account slot `idx` intentionally drains/sweeps surplus lamports (e.g. native SOL custody PDA or explicit close).
    AllowSurplusLoss(usize),
    /// Account slot `idx` is an intentionally non-audited vault token (e.g. user token account owned by PDA).
    SkipVaultAudit(usize),
    /// Account slot `idx` is explicitly a protocol vault token account (forces full vault probes even if authority is an empty System PDA).
    Vault(usize),
    /// Instruction ends with a parent-delimited UTF-8 `Str` tail whose minimum fixed/directory prefix
    /// length is `min_len`: skips truncation probes at lengths `>= min_len` (which remain valid shorter
    /// UTF-8 strings) while keeping `trunc[0]`, `trunc[1]`, `trunc[min_len - 1]`, `trailing_byte(0x99)`, and `bad_opcode(0xFE)`.
    ParentDelimitedTail(usize),
}

/// Stateful compiled-`.so` test harness built directly on `mollusk_svm::MolluskContext` with
/// mainnet `6_960` lamports/byte rent, `32 KiB` heap, and automatic Blubber invariant checking.
pub struct Harness {
    pub ctx: MolluskContext<HashMap<Pubkey, Account>>,
    pub program_id: Pubkey,
    /// When `true` (default), `try_exec` panics on `blubber::ErrorKind::Capacity` (`0xB10E`).
    /// Set to `false` only for fixed-capacity programs that intentionally return `Capacity`.
    pub forbid_capacity_err: bool,
    schemas: Vec<SchemaSpec>,
}

impl Harness {
    /// Create a mainnet-rent (`6_960` lamports/byte), `32 KiB` heap stateful harness for `elf_name`.
    /// Automatically loads SPL Token, Token-2022 (`token_2022.so`), and ATA when `spl-token` is enabled.
    pub fn new(program_id: Pubkey, elf_name: &str, schemas: &[SchemaSpec]) -> Self {
        let mut mollusk = Mollusk::new(&program_id, elf_name);
        mollusk.set_compute_unit_limit(1_400_000);
        #[cfg(feature = "spl-token")]
        crate::spl::add_token_programs(&mut mollusk);
        let mut ctx = mollusk.with_context(HashMap::new());
        ctx.hydrate_store = false;
        Self {
            ctx,
            program_id,
            forbid_capacity_err: true,
            schemas: schemas.to_vec(),
        }
    }

    /// Insert or overwrite an account in the persistent store.
    pub fn put(&mut self, key: Pubkey, account: Account) {
        self.ctx.account_store.borrow_mut().insert(key, account);
    }

    /// Insert a funded System-owned wallet account and return its pubkey.
    pub fn fund(&mut self, key: Pubkey, lamports: u64) -> Pubkey {
        self.put(key, crate::system_account(lamports));
        key
    }

    /// Read a copy of `key` from the persistent store (or `Account::default()` if absent).
    pub fn account(&self, key: &Pubkey) -> Account {
        self.ctx
            .account_store
            .borrow()
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    /// Verify and open a live Blubber account `A` from the store and run `f`.
    pub fn read<A: BlubberAccount, R>(&self, key: &Pubkey, f: impl FnOnce(A::Ref<'_>) -> R) -> R {
        let acc = self.account(key);
        A::verify(&acc.data).unwrap_or_else(|e| {
            panic!(
                "Harness::read<{}>({key}) verify failed: {e:?}",
                A::NAMESPACE
            )
        });
        let view = A::open(&acc.data).unwrap_or_else(|e| {
            panic!("Harness::read<{}>({key}) open failed: {e:?}", A::NAMESPACE)
        });
        f(view)
    }

    /// Snapshot accounts needed by `ix` from `ctx.account_store`, sysvars, or `program_cache`.
    fn load_accounts(&self, ix: &Instruction) -> Vec<(Pubkey, Account)> {
        let mut out = Vec::with_capacity(ix.accounts.len());
        let mut seen = HashSet::with_capacity(ix.accounts.len());
        let store = self.ctx.account_store.borrow();
        let sysvars = self.ctx.mollusk.sysvars();
        for meta in &ix.accounts {
            if meta.pubkey == SYSVAR_IX_ID || !seen.insert(meta.pubkey) {
                continue;
            }
            let acc = store
                .get(&meta.pubkey)
                .cloned()
                .or_else(|| {
                    sysvars
                        .get_all_keyed_sysvar_accounts()
                        .into_iter()
                        .find(|(k, _)| *k == meta.pubkey)
                        .map(|(_, a)| a)
                })
                .or_else(|| builtin_program_account(&meta.pubkey))
                .unwrap_or_default();
            out.push((meta.pubkey, acc));
        }
        out
    }

    fn exec_inner(
        &mut self,
        ix: &Instruction,
        label: &str,
        forbid_capacity_err: bool,
    ) -> InstructionResult {
        let pre = self.load_accounts(ix);
        let res = self.ctx.mollusk.process_instruction(ix, &pre);
        verify_post_step(
            label,
            &self.program_id,
            &self.ctx.mollusk,
            &self.schemas,
            &pre,
            &res,
            forbid_capacity_err,
            false,
        );
        if res.program_result.is_ok() {
            let mut store = self.ctx.account_store.borrow_mut();
            for (k, acc) in &res.resulting_accounts {
                store.insert(*k, acc.clone());
            }
        }
        res
    }

    /// Execute `ix`, run the Universal Post-Step Oracle, and persist changes on `Success`.
    /// Does NOT panic on clean `ProgramError` failures (except `0xB10E` when `forbid_capacity_err`).
    pub fn try_exec(&mut self, ix: &Instruction) -> InstructionResult {
        self.exec_inner(ix, "try_exec", self.forbid_capacity_err)
    }

    /// Execute `ix`, asserting `Success` and running the Universal Post-Step Oracle (forbids `Capacity`).
    pub fn exec(&mut self, ix: &Instruction) -> InstructionResult {
        let res = self.exec_inner(ix, "exec", true);
        assert!(
            res.program_result.is_ok(),
            "Harness::exec expected Success, got {:?}",
            res.program_result
        );
        res
    }

    fn assert_probe_rejects(&self, tag: &str, m_ix: &Instruction, m_accs: &[(Pubkey, Account)]) {
        let mollusk = &self.ctx.mollusk;
        let r = mollusk.process_instruction(m_ix, m_accs);
        let allow_priv = tag.starts_with("probe:strip_");
        verify_post_step(
            tag,
            &self.program_id,
            mollusk,
            &self.schemas,
            m_accs,
            &r,
            false,
            allow_priv,
        );
        let rejected = matches!(r.program_result, ProgramResult::Failure(_))
            || (allow_priv
                && matches!(&r.program_result, ProgramResult::UnknownError(ie) if format!("{ie:?}") == "PrivilegeEscalation"));
        assert!(
            rejected,
            "[{tag}] adversarial probe unexpectedly succeeded!"
        );
    }

    fn assert_probe_succeeds(
        &self,
        tag: &str,
        m_ix: &Instruction,
        m_accs: &[(Pubkey, Account)],
        forbid_capacity_err: bool,
        reason: &str,
    ) -> InstructionResult {
        let mollusk = &self.ctx.mollusk;
        let r = mollusk.process_instruction(m_ix, m_accs);
        verify_post_step(
            tag,
            &self.program_id,
            mollusk,
            &self.schemas,
            m_accs,
            &r,
            forbid_capacity_err,
            false,
        );
        assert!(
            r.program_result.is_ok(),
            "[{tag}] {reason}: {:?}",
            r.program_result
        );
        r
    }

    fn probe_reject_acc(
        &self,
        tag: &str,
        ix: &Instruction,
        pre: &[(Pubkey, Account)],
        key: Pubkey,
        mutate: impl FnOnce(&mut Account),
    ) {
        let mut m_accs = pre.to_vec();
        set_acc(&mut m_accs, key, mutate);
        self.assert_probe_rejects(tag, ix, &m_accs);
    }

    /// Probes (4..11, 21) for live registered Blubber accounts and legacy program accounts.
    #[allow(clippy::too_many_arguments)]
    fn probe_blubber_slot(
        &self,
        ix: &Instruction,
        pre: &[(Pubkey, Account)],
        post: &[(Pubkey, Account)],
        idx: usize,
        is_registered_blubber: bool,
        has_system: bool,
        allow_surplus: bool,
    ) {
        let mollusk = &self.ctx.mollusk;
        let meta = &ix.accounts[idx];
        let key = meta.pubkey;
        let pre_acc = find_acc(pre, &key).unwrap();
        let post_acc = find_acc(post, &key).unwrap();

        // (4) Wrong owner (SYSTEM).
        self.probe_reject_acc(&format!("probe:wrong_owner[{idx}]"), ix, pre, key, |a| {
            a.owner = SYSTEM;
        });

        // (5) Bad discriminator.
        self.probe_reject_acc(&format!("probe:bad_disc[{idx}]"), ix, pre, key, |a| {
            a.data[0] ^= 0xFF;
        });

        // (6) Cross-schema type cosplay (with rent topped up if sibling is larger).
        let cur_disc = &pre_acc.data[0..8];
        for sib in &self.schemas {
            if sib.disc != cur_disc {
                let buf = sib.minimal_valid_buffer();
                let need_rent = mollusk.rent().minimum_balance(buf.len());
                self.probe_reject_acc(
                    &format!("probe:cosplay[{idx}:{}]", sib.name),
                    ix,
                    pre,
                    key,
                    |a| {
                        a.data = buf;
                        a.lamports = a.lamports.max(need_rent);
                    },
                );
            }
        }

        // (7) Canonical tombstone header `TOMBSTONE` + `WIRE_VERSION` + `FLAG_CLOSED`.
        self.probe_reject_acc(
            &format!("probe:tombstone[{idx}]"),
            ix,
            pre,
            key,
            write_canonical_tombstone,
        );

        // (8) Zero-lamport revival.
        self.probe_reject_acc(&format!("probe:zero_lamport[{idx}]"), ix, pre, key, |a| {
            a.lamports = 0;
        });

        // (9) Armed FLAG_CPI_LOCK: applies to Blubber Wire v2 accounts.
        if is_registered_blubber {
            self.probe_reject_acc(&format!("probe:cpi_locked[{idx}]"), ix, pre, key, |a| {
                a.data[13] |= FLAG_CPI_LOCK;
            });
        }

        // (10) Surplus-SOL rent-siphon probe: donate 0.1 SOL (> max 10 KiB growth rent)
        // and assert success + loss <= exact shrunk rent delta.
        let is_close =
            post_acc.lamports == 0 || post_acc.data.get(0..8) == Some(TOMBSTONE.as_slice());
        if !is_close && !allow_surplus {
            let bonus = 100_000_000u64;
            let mut m_accs = pre.to_vec();
            set_acc(&mut m_accs, key, |a| a.lamports += bonus);
            let r = self.assert_probe_succeeds(
                &format!("probe:rent_siphon[{idx}]"),
                ix,
                &m_accs,
                false,
                "unsolicited SOL donation bricked instruction",
            );
            let p_after = find_acc(&r.resulting_accounts, &key).unwrap();
            let pre_lam = pre_acc.lamports + bonus;
            let lost = pre_lam.saturating_sub(p_after.lamports);
            let shrunk_delta = mollusk
                .rent()
                .minimum_balance(pre_acc.data.len())
                .saturating_sub(mollusk.rent().minimum_balance(p_after.data.len()));
            assert!(
                lost <= shrunk_delta,
                "[probe:rent_siphon[{idx}]] account {key} lost {lost} lamports (> shrunk rent delta {shrunk_delta}): surplus SOL siphon!"
            );
        }

        // (11) Spare-hit funding-bypass probe: pad PDA with +4_096 B spare,
        // spoof ALL occurrences of system_program, and test unsigned payer on spare hit.
        if is_registered_blubber && has_system && meta.is_writable && !is_close {
            let new_len = pre_acc.data.len() + 4_096;
            let new_rent = mollusk.rent().minimum_balance(new_len);
            let mut padded_accs = pre.to_vec();
            set_acc(&mut padded_accs, key, |a| {
                a.data.resize(new_len, 0);
                a.lamports = a.lamports.max(new_rent);
            });

            // (11a) Spoof ALL occurrences of SYSTEM with executable FAKE_PROGRAM.
            let m_ix = map_ix_metas(ix, SYSTEM, |m| m.pubkey = FAKE_PROGRAM);
            let mut m_accs = padded_accs.clone();
            replace_or_push(&mut m_accs, FAKE_PROGRAM, make_exec_fake());
            self.assert_probe_rejects(&format!("probe:spare_hit_fake_sys[{idx}]"), &m_ix, &m_accs);

            // (11b) Strip signer on any pure/funded payer slot under padded spare.
            for (p_idx, p_meta) in ix.accounts.iter().enumerate() {
                if p_meta.is_signer && p_meta.pubkey != key {
                    let p_pre = find_acc(pre, &p_meta.pubkey).unwrap();
                    let p_post = find_acc(post, &p_meta.pubkey).unwrap();
                    if p_post.lamports < p_pre.lamports {
                        let m_ix = map_ix_metas(ix, p_meta.pubkey, |m| m.is_signer = false);
                        self.assert_probe_rejects(
                            &format!("probe:spare_hit_payer_unsigned[{idx}:payer={p_idx}]"),
                            &m_ix,
                            &padded_accs,
                        );
                    }
                }
            }
        }

        // (21) Dirty-spare migration probe: discriminator changed across ix!
        if post_acc.owner == self.program_id
            && post_acc.data.len() >= 16
            && post_acc.data[0..8] != TOMBSTONE
            && pre_acc.data[0..8] != post_acc.data[0..8]
        {
            let mut m_accs = pre.to_vec();
            let pad_len = pre_acc.data.len().max(post_acc.data.len()) + 128;
            let pad_rent = mollusk.rent().minimum_balance(pad_len);
            let pre_used = if is_registered_blubber {
                u32::from_le_bytes(pre_acc.data[8..12].try_into().unwrap()) as usize
            } else {
                pre_acc.data.len()
            };
            set_acc(&mut m_accs, key, |a| {
                a.data.resize(pad_len, 0xAA);
                if pre_used < a.data.len() {
                    a.data[pre_used..].fill(0xAA);
                }
                a.lamports = a.lamports.max(pad_rent);
            });
            let r = self.assert_probe_succeeds(
                &format!("probe:dirty_spare_migration[{idx}]"),
                ix,
                &m_accs,
                true,
                "migration failed on padded dirty buffer",
            );
            let p_after = find_acc(&r.resulting_accounts, &key).unwrap();
            let new_used = u32::from_le_bytes(p_after.data[8..12].try_into().unwrap()) as usize;
            assert!(
                p_after.data[new_used..].iter().all(|&b| b == 0),
                "[probe:dirty_spare_migration[{idx}]] dirty spare bytes survived migration!"
            );
        }
    }

    /// Probe (20): auto-detected or hinted vault token account probes (SPL Token & Token-2022).
    fn probe_vault_slot(
        &self,
        ix: &Instruction,
        pre: &[(Pubkey, Account)],
        post: &[(Pubkey, Account)],
        idx: usize,
        explicit_vault: bool,
    ) {
        let mollusk = &self.ctx.mollusk;
        let key = ix.accounts[idx].pubkey;
        let pre_acc = find_acc(pre, &key).unwrap();
        let post_acc = find_acc(post, &key).unwrap();
        let is_token_acc = (pre_acc.owner == SPL_TOKEN_ID && pre_acc.data.len() == 165)
            || (pre_acc.owner == TOKEN_2022_ID && pre_acc.data.len() >= 165);
        if !is_token_acc || pre_acc.data[108] != 1 {
            return;
        }
        let tok_mint = Pubkey::new_from_array(pre_acc.data[0..32].try_into().unwrap());
        let tok_owner = Pubkey::new_from_array(pre_acc.data[32..64].try_into().unwrap());
        let owner_is_program_pda = find_acc(pre, &tok_owner)
            .is_some_and(|a| a.owner == self.program_id)
            || find_acc(post, &tok_owner).is_some_and(|a| a.owner == self.program_id);
        let owner_is_signer = ix
            .accounts
            .iter()
            .any(|m| m.pubkey == tok_owner && m.is_signer);
        let pre_bal = parse_token_balance(pre_acc).map_or(0, |(_, b)| b);
        let post_bal = parse_token_balance(post_acc).map_or(0, |(_, b)| b);
        let pda_signed_spend = post_bal < pre_bal && !owner_is_signer;

        if !(owner_is_program_pda || pda_signed_spend || explicit_vault) {
            return;
        }

        // (a) Frozen vault.
        self.probe_reject_acc(&format!("probe:vault_frozen[{idx}]"), ix, pre, key, |a| {
            a.data[108] = 2;
        });

        // (b) Delegate = Some(ATTACKER).
        self.probe_reject_acc(&format!("probe:vault_delegate[{idx}]"), ix, pre, key, |a| {
            a.data[72..76].copy_from_slice(&1u32.to_le_bytes());
            a.data[76..108].copy_from_slice(ATTACKER.as_ref());
            a.data[121..129].copy_from_slice(&1_000_000u64.to_le_bytes());
        });

        // (c) CloseAuthority = Some(ATTACKER).
        self.probe_reject_acc(
            &format!("probe:vault_close_auth[{idx}]"),
            ix,
            pre,
            key,
            |a| {
                a.data[129..133].copy_from_slice(&1u32.to_le_bytes());
                a.data[133..165].copy_from_slice(ATTACKER.as_ref());
            },
        );

        // (d) Token-2022 TLV traps with exact canonical TLV lengths + rent top-up
        // (TransferFeeAmount=2 [8B], CpiGuard=11 [1B=1], TransferHookAccount=15 [1B=1], Pausable=26 [0B], unknown=64 [8B]).
        let tlv_specs: &[(u16, &[u8])] = &[
            (2, &[0u8; 8]),
            (11, &[1u8]),
            (15, &[1u8]),
            (26, &[]),
            (64, &[0u8; 8]),
        ];
        for &(tlv_tag, payload) in tlv_specs {
            let mut m_accs = pre.to_vec();
            // If instruction used SPL_TOKEN_ID, also swap token program + sibling mint/token accounts
            // to TOKEN_2022_ID so Token-2022 CPI actually executes unless the program's guard rejects first.
            let m_ix = if pre_acc.owner == SPL_TOKEN_ID {
                if let Some(t22_prog) = builtin_program_account(&TOKEN_2022_ID) {
                    replace_or_push(&mut m_accs, TOKEN_2022_ID, t22_prog);
                }
                for (ak, acc) in &mut m_accs {
                    if acc.owner == SPL_TOKEN_ID
                        && (*ak == tok_mint
                            || parse_token_balance(acc).is_some_and(|(m, _)| m == tok_mint))
                    {
                        acc.owner = TOKEN_2022_ID;
                    }
                }
                map_ix_metas(ix, SPL_TOKEN_ID, |m| m.pubkey = TOKEN_2022_ID)
            } else {
                ix.clone()
            };
            set_acc(&mut m_accs, key, |a| {
                a.owner = TOKEN_2022_ID;
                append_raw_tlv(&mut a.data, tlv_tag, payload);
                let need = mollusk.rent().minimum_balance(a.data.len());
                a.lamports = a.lamports.max(need);
            });
            self.assert_probe_rejects(
                &format!("probe:vault_token2022_tlv{tlv_tag}[{idx}]"),
                &m_ix,
                &m_accs,
            );
        }
    }

    /// Probe (15): pairwise account aliasing across distinct slots (same-owner + program-vs-SYSTEM self-alias).
    fn probe_aliasing(&self, ix: &Instruction, pre: &[(Pubkey, Account)], hints: &[Hint<'_>]) {
        for i in 0..ix.accounts.len() {
            for j in (i + 1)..ix.accounts.len() {
                if ix.accounts[i].pubkey == ix.accounts[j].pubkey {
                    continue;
                }
                if !ix.accounts[i].is_writable && !ix.accounts[j].is_writable {
                    continue;
                }
                if is_known_program(&ix.accounts[i].pubkey)
                    || is_known_program(&ix.accounts[j].pubkey)
                {
                    continue;
                }
                let allowed = hints.iter().any(|h| {
                    matches!(h, Hint::AllowAlias(a, b) if (*a == i && *b == j) || (*a == j && *b == i))
                });
                if allowed {
                    continue;
                }
                let (Some(ai), Some(aj)) = (
                    find_acc(pre, &ix.accounts[i].pubkey),
                    find_acc(pre, &ix.accounts[j].pubkey),
                ) else {
                    continue;
                };
                if ai.owner == aj.owner {
                    let mut m_ix = ix.clone();
                    m_ix.accounts[j].pubkey = m_ix.accounts[i].pubkey;
                    self.assert_probe_rejects(&format!("probe:alias[{i},{j}]"), &m_ix, pre);
                    if (ai.lamports == 0) != (aj.lamports == 0) {
                        let mut m_ix_rev = ix.clone();
                        m_ix_rev.accounts[i].pubkey = m_ix_rev.accounts[j].pubkey;
                        self.assert_probe_rejects(&format!("probe:alias[{j},{i}]"), &m_ix_rev, pre);
                    }
                } else if ai.owner == self.program_id
                    && aj.owner == SYSTEM
                    && !ix.accounts[j].is_signer
                {
                    // Test state == recipient / non-signer SYSTEM slot.
                    let mut m_ix = ix.clone();
                    m_ix.accounts[j].pubkey = m_ix.accounts[i].pubkey;
                    self.assert_probe_rejects(
                        &format!("probe:alias_state_sys[{i},{j}]"),
                        &m_ix,
                        pre,
                    );
                } else if aj.owner == self.program_id
                    && ai.owner == SYSTEM
                    && !ix.accounts[i].is_signer
                {
                    let mut m_ix = ix.clone();
                    m_ix.accounts[i].pubkey = m_ix.accounts[j].pubkey;
                    self.assert_probe_rejects(
                        &format!("probe:alias_sys_state[{i},{j}]"),
                        &m_ix,
                        pre,
                    );
                }
            }
        }
    }

    /// Probes (16..18): instruction wire fuzzing (empty, truncations, trailing byte, bogus opcode/sighash).
    fn probe_wire_fuzz(&self, ix: &Instruction, pre: &[(Pubkey, Account)], hints: &[Hint<'_>]) {
        if ix.data.is_empty() {
            return;
        }
        let tail_min = hints.iter().find_map(|h| match *h {
            Hint::ParentDelimitedTail(m) => Some(m),
            _ => None,
        });
        if let Some(min_len) = tail_min {
            assert!(
                min_len >= 1 && min_len <= ix.data.len(),
                "Hint::ParentDelimitedTail({min_len}) out of bounds for {}-byte instruction",
                ix.data.len()
            );
        }
        let mut truncs = vec![0usize];
        if ix.data.len() > 1 {
            match tail_min {
                Some(min_len) => {
                    if 1 < min_len {
                        truncs.push(1);
                    }
                    if min_len > 1 && min_len - 1 < ix.data.len() && min_len - 1 != 1 {
                        truncs.push(min_len - 1);
                    }
                }
                None => {
                    truncs.push(1);
                    truncs.push(ix.data.len() - 1);
                }
            }
        }
        for t in truncs {
            let mut m_ix = ix.clone();
            m_ix.data.truncate(t);
            self.assert_probe_rejects(&format!("probe:trunc[{t}]"), &m_ix, pre);
        }
        let mut m_ix = ix.clone();
        m_ix.data.push(0x99);
        self.assert_probe_rejects("probe:trailing_byte", &m_ix, pre);

        let mut m_ix = ix.clone();
        if m_ix.data.len() >= 8 {
            m_ix.data[0..8].fill(0xFE);
        } else {
            m_ix.data[0] = 0xFE;
        }
        self.assert_probe_rejects("probe:bad_opcode", &m_ix, pre);
    }

    /// Run the 22-vector differential adversarial audit on `ix` (dry-run probes, zero store
    /// pollution), then execute and commit the real `ix`.
    pub fn audit(&mut self, ix: &Instruction) -> InstructionResult {
        self.audit_with(ix, &[])
    }

    /// Like [`Harness::audit`], with optional non-inferable [`Hint`]s.
    pub fn audit_with(&mut self, ix: &Instruction, hints: &[Hint<'_>]) -> InstructionResult {
        let pre = self.load_accounts(ix);
        let dry = self.ctx.mollusk.process_instruction(ix, &pre);
        assert!(
            dry.program_result.is_ok(),
            "Harness::audit base instruction failed before probes: {:?}",
            dry.program_result
        );
        verify_post_step(
            "audit:base",
            &self.program_id,
            &self.ctx.mollusk,
            &self.schemas,
            &pre,
            &dry,
            true,
            false,
        );
        let post = &dry.resulting_accounts;
        let mollusk = &self.ctx.mollusk;

        let has_system = ix.accounts.iter().any(|m| m.pubkey == SYSTEM);
        let any_size_or_owner_changed = post.iter().any(|(k, a)| {
            find_acc(&pre, k).is_some_and(|p| p.data.len() != a.data.len() || p.owner != a.owner)
        });

        // --- Per-slot probes (1..14, 20..22) ---
        for (idx, meta) in ix.accounts.iter().enumerate() {
            let key = meta.pubkey;
            let Some(pre_acc) = find_acc(&pre, &key) else {
                continue;
            };
            let post_acc = find_acc(post, &key).unwrap();
            let mutated = pre_acc != post_acc;

            // (1) Strip signer flag.
            if meta.is_signer {
                let m_ix = map_ix_metas(ix, key, |m| m.is_signer = false);
                self.assert_probe_rejects(&format!("probe:strip_signer[{idx}]"), &m_ix, &pre);

                // (2) Swap signer with funded ATTACKER (only skipped when explicitly Hint::AnySigner).
                if !hints
                    .iter()
                    .any(|h| matches!(h, Hint::AnySigner(i) if *i == idx))
                {
                    let m_ix = map_ix_metas(ix, key, |m| m.pubkey = ATTACKER);
                    let mut m_accs = pre.clone();
                    replace_or_push(
                        &mut m_accs,
                        ATTACKER,
                        crate::system_account(pre_acc.lamports.max(100_000_000)),
                    );
                    self.assert_probe_rejects(&format!("probe:swap_signer[{idx}]"), &m_ix, &m_accs);
                }
            }

            // (3) Downgrade writability on mutated slots.
            if meta.is_writable && mutated {
                let m_ix = map_ix_metas(ix, key, |m| m.is_writable = false);
                self.assert_probe_rejects(&format!("probe:strip_writable[{idx}]"), &m_ix, &pre);
            }

            // (4..11, 21) Live Blubber account vs legacy migration vs fresh pre-allocated account probes.
            let is_registered_blubber = pre_acc.owner == self.program_id
                && pre_acc.data.len() >= 16
                && self.schemas.iter().any(|s| s.disc == pre_acc.data[0..8]);
            let is_legacy_program_acc = pre_acc.owner == self.program_id
                && pre_acc.data.len() >= 16
                && !is_registered_blubber
                && pre_acc.data[0..8] != [0u8; 8];
            let is_prealloc_uninit = pre_acc.owner == self.program_id
                && pre_acc.data.len() >= 16
                && pre_acc.data[0..8] == [0u8; 8]
                && post_acc.owner == self.program_id
                && self.schemas.iter().any(|s| s.disc == post_acc.data[0..8]);

            if is_registered_blubber || is_legacy_program_acc {
                self.probe_blubber_slot(
                    ix,
                    &pre,
                    post,
                    idx,
                    is_registered_blubber,
                    has_system,
                    hints
                        .iter()
                        .any(|h| matches!(h, Hint::AllowSurplusLoss(i) if *i == idx)),
                );
            }

            if is_prealloc_uninit {
                self.probe_reject_acc(
                    &format!("probe:prealloc_wrong_owner[{idx}]"),
                    ix,
                    &pre,
                    key,
                    |a| a.owner = SYSTEM,
                );
                self.probe_reject_acc(
                    &format!("probe:prealloc_tombstone[{idx}]"),
                    ix,
                    &pre,
                    key,
                    write_canonical_tombstone,
                );
                self.probe_reject_acc(
                    &format!("probe:prealloc_zero_lamport[{idx}]"),
                    ix,
                    &pre,
                    key,
                    |a| a.lamports = 0,
                );
                self.probe_reject_acc(
                    &format!("probe:prealloc_bad_disc[{idx}]"),
                    ix,
                    &pre,
                    key,
                    |a| a.data[0] = 0xAA,
                );
                self.probe_reject_acc(
                    &format!("probe:prealloc_cpi_locked[{idx}]"),
                    ix,
                    &pre,
                    key,
                    |a| {
                        a.data[0] = 0x01;
                        a.data[12] = WIRE_VERSION;
                        a.data[13] = FLAG_CPI_LOCK;
                    },
                );
                self.assert_probe_rejects(
                    &format!("probe:prealloc_reinit_replay[{idx}]"),
                    ix,
                    post,
                );
            }

            // (12, 13) Newly created PDA probes (1-lamport prefund resilience + re-init replay + tombstone create).
            let is_fresh_create = pre_acc.owner == SYSTEM
                && pre_acc.data.is_empty()
                && pre_acc.lamports == 0
                && post_acc.owner == self.program_id
                && !post_acc.data.is_empty();
            if is_fresh_create {
                let mut m_accs = pre.clone();
                set_acc(&mut m_accs, key, |a| a.lamports = 1);
                self.assert_probe_succeeds(
                    &format!("probe:prefund_1lamport[{idx}]"),
                    ix,
                    &m_accs,
                    false,
                    "fresh PDA create failed on 1-lamport dust griefing",
                );
                self.assert_probe_rejects(&format!("probe:reinit_replay[{idx}]"), ix, post);

                // Re-creating over a closed tombstone owned by program_id must reject.
                let mut m_accs = pre.clone();
                let mut tomb = Account::new_with_data(
                    mollusk.rent().minimum_balance(16),
                    vec![0u8; 16],
                    &self.program_id,
                );
                write_canonical_tombstone(&mut tomb);
                replace_or_push(&mut m_accs, key, tomb);
                self.assert_probe_rejects(
                    &format!("probe:create_over_tombstone[{idx}]"),
                    ix,
                    &m_accs,
                );
            }

            // (14) Executable CPI program spoof (replaces ALL occurrences of `key`).
            if is_known_program(&key) {
                let need_check = key != SYSTEM || any_size_or_owner_changed;
                if need_check {
                    let m_ix = map_ix_metas(ix, key, |m| m.pubkey = FAKE_PROGRAM);
                    let mut m_accs = pre.clone();
                    replace_or_push(&mut m_accs, FAKE_PROGRAM, make_exec_fake());
                    self.assert_probe_rejects(
                        &format!("probe:fake_program[{idx}:{key}]"),
                        &m_ix,
                        &m_accs,
                    );
                }
            }

            // (20) Auto-detected or hinted vault token account probes (SPL Token & Token-2022).
            if !hints
                .iter()
                .any(|h| matches!(h, Hint::SkipVaultAudit(i) if *i == idx))
            {
                self.probe_vault_slot(
                    ix,
                    &pre,
                    post,
                    idx,
                    hints
                        .iter()
                        .any(|h| matches!(h, Hint::Vault(i) if *i == idx)),
                );
            }

            // (22) 1-atom close dust probe: closing a program account alongside a closed 0-balance vault token.
            let is_state_close = is_registered_blubber
                && (post_acc.lamports == 0
                    || post_acc.data.get(0..8) == Some(TOMBSTONE.as_slice()));
            if is_state_close {
                for (v_idx, v_meta) in ix.accounts.iter().enumerate() {
                    let Some(v_pre) = find_acc(&pre, &v_meta.pubkey) else {
                        continue;
                    };
                    let v_post = find_acc(post, &v_meta.pubkey).unwrap();
                    if v_post.lamports != 0 {
                        continue;
                    }
                    if let Some((mint_pk, 0)) = parse_token_balance(v_pre) {
                        if v_pre.owner == SPL_TOKEN_ID || v_pre.owner == TOKEN_2022_ID {
                            let mut m_accs = pre.clone();
                            set_acc(&mut m_accs, v_meta.pubkey, |a| {
                                a.data[64..72].copy_from_slice(&1u64.to_le_bytes());
                            });
                            if let Some(s) = find_acc(&m_accs, &mint_pk).and_then(parse_mint_supply)
                            {
                                if s < u64::MAX {
                                    set_acc(&mut m_accs, mint_pk, |a| {
                                        a.data[36..44].copy_from_slice(&(s + 1).to_le_bytes());
                                    });
                                }
                            }
                            self.assert_probe_succeeds(
                                &format!("probe:close_1atom_dust[state={idx},vault={v_idx}]"),
                                ix,
                                &m_accs,
                                false,
                                "1-atom dust bricked close",
                            );
                        }
                    }
                }
            }
        }

        // (15) Pairwise account aliasing across distinct slots.
        self.probe_aliasing(ix, &pre, hints);

        // (16..18) Instruction wire fuzzing.
        self.probe_wire_fuzz(ix, &pre, hints);

        // (19) Explicit non-canonical PDA bump hints.
        for hint in hints {
            if let Hint::Pda(idx, seeds) = *hint {
                let (non_canon, _) = crate::find_non_canonical_pda(seeds, &self.program_id);
                let orig_key = ix.accounts[idx].pubkey;
                let orig_acc = find_acc(&pre, &orig_key).unwrap().clone();
                let mut m_ix = ix.clone();
                m_ix.accounts[idx].pubkey = non_canon;
                let mut m_accs = pre.clone();
                replace_or_push(&mut m_accs, non_canon, orig_acc);
                self.assert_probe_rejects(
                    &format!("probe:non_canonical_pda[{idx}]"),
                    &m_ix,
                    &m_accs,
                );
            }
        }

        // Commit the real instruction.
        self.exec(ix)
    }

    /// Apply a [`Chaos`] perturbation to the live store. Returns `true` if `AuditNext` was triggered.
    pub fn apply_chaos(&mut self, chaos: Chaos, pdas: &[Pubkey], tokens: &[Pubkey]) -> bool {
        match chaos {
            Chaos::WarpSlots(slots) => {
                let delta_slots = u64::from(slots);
                crate::advance_clock(
                    &mut self.ctx.mollusk,
                    (delta_slots as i64).saturating_mul(1) / 2,
                    delta_slots,
                );
                false
            }
            Chaos::DonateLamports { target, lamports } => {
                if !pdas.is_empty() {
                    let key = pdas[(target as usize) % pdas.len()];
                    if let Some(acc) = self.ctx.account_store.borrow_mut().get_mut(&key) {
                        acc.lamports = acc.lamports.saturating_add(u64::from(lamports));
                    }
                }
                false
            }
            Chaos::DonateTokenDust { target, atoms } => {
                if !tokens.is_empty() {
                    let key = tokens[(target as usize) % tokens.len()];
                    let mint_opt = self
                        .ctx
                        .account_store
                        .borrow()
                        .get(&key)
                        .and_then(parse_token_balance)
                        .map(|(m, _)| m);
                    if let Some(mint_key) = mint_opt {
                        let mut store = self.ctx.account_store.borrow_mut();
                        let tok_headroom = store
                            .get(&key)
                            .and_then(parse_token_balance)
                            .map_or(0, |(_, b)| u64::MAX - b);
                        let mint_headroom = store
                            .get(&mint_key)
                            .and_then(parse_mint_supply)
                            .map_or(u64::MAX, |s| u64::MAX - s);
                        let add = u64::from(atoms).min(tok_headroom).min(mint_headroom);
                        if add > 0 {
                            if let Some(tok) = store.get_mut(&key) {
                                let cur = u64::from_le_bytes(tok.data[64..72].try_into().unwrap());
                                tok.data[64..72].copy_from_slice(&(cur + add).to_le_bytes());
                            }
                            if let Some(mint) = store.get_mut(&mint_key) {
                                if parse_mint_supply(mint).is_some() {
                                    let cur =
                                        u64::from_le_bytes(mint.data[36..44].try_into().unwrap());
                                    mint.data[36..44].copy_from_slice(&(cur + add).to_le_bytes());
                                }
                            }
                        }
                    }
                }
                false
            }
            Chaos::AuditNext => true,
        }
    }
}

fn builtin_program_account(key: &Pubkey) -> Option<Account> {
    if *key == SYSTEM {
        return Some(mollusk_svm::program::keyed_account_for_system_program().1);
    }
    #[cfg(feature = "spl-token")]
    {
        if *key == SPL_TOKEN_ID {
            return Some(mollusk_svm_programs_token::token::keyed_account().1);
        }
        if *key == TOKEN_2022_ID {
            return Some(mollusk_svm_programs_token::token2022::keyed_account().1);
        }
        if *key == ATA_ID {
            return Some(mollusk_svm_programs_token::associated_token::keyed_account().1);
        }
    }
    None
}

fn find_acc<'a>(accs: &'a [(Pubkey, Account)], k: &Pubkey) -> Option<&'a Account> {
    accs.iter().find(|(pk, _)| pk == k).map(|(_, a)| a)
}

fn set_acc(accs: &mut [(Pubkey, Account)], key: Pubkey, f: impl FnOnce(&mut Account)) {
    if let Some((_, a)) = accs.iter_mut().find(|(k, _)| *k == key) {
        f(a);
    }
}

fn replace_or_push(accs: &mut Vec<(Pubkey, Account)>, key: Pubkey, acc: Account) {
    if let Some((_, slot)) = accs.iter_mut().find(|(k, _)| *k == key) {
        *slot = acc;
    } else {
        accs.push((key, acc));
    }
}

fn is_known_program(pk: &Pubkey) -> bool {
    *pk == SYSTEM || *pk == SPL_TOKEN_ID || *pk == TOKEN_2022_ID || *pk == ATA_ID
}

fn make_exec_fake() -> Account {
    let mut fake_prog = Account::new_with_data(1_000_000, vec![0; 16], &SYSTEM);
    fake_prog.executable = true;
    fake_prog
}

fn map_ix_metas(ix: &Instruction, key: Pubkey, mut f: impl FnMut(&mut AccountMeta)) -> Instruction {
    let mut m_ix = ix.clone();
    for meta in &mut m_ix.accounts {
        if meta.pubkey == key {
            f(meta);
        }
    }
    m_ix
}

fn write_canonical_tombstone(a: &mut Account) {
    if a.data.len() < 16 {
        a.data.resize(16, 0);
    }
    a.data[0..8].copy_from_slice(&TOMBSTONE);
    a.data[8..12].fill(0);
    a.data[12] = WIRE_VERSION;
    a.data[13] = FLAG_CLOSED;
    a.data[14..16].fill(0);
}

/// Append a raw Token-2022 TLV entry (`AccountType::Account = 2`, 2B tag, 2B len, payload).
fn append_raw_tlv(data: &mut Vec<u8>, tag: u16, payload: &[u8]) {
    if data.len() == 165 {
        data.push(2); // AccountType::Account
    }
    data.extend_from_slice(&tag.to_le_bytes());
    data.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    data.extend_from_slice(payload);
}
