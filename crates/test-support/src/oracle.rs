//! Universal Blubber post-step invariant oracle for compiled SBF execution.

use std::collections::HashSet;

use blubber::Account as BlubberAccount;
use mollusk_svm::result::{InstructionResult, ProgramResult};
use mollusk_svm::Mollusk;
use solana_account::Account;
use solana_pubkey::Pubkey;

pub(crate) const TOMBSTONE: [u8; 8] = [0xFF; 8];
pub(crate) const WIRE_VERSION: u8 = 2;
pub(crate) const FLAG_CLOSED: u8 = 0x01;
pub(crate) const FLAG_CPI_LOCK: u8 = 0x02;
const KNOWN_FLAGS_MASK: u8 = FLAG_CLOSED | FLAG_CPI_LOCK;
/// `blubber::ErrorKind::Capacity` custom error code (`0xB10E`).
pub(crate) const CAPACITY_ERR_CODE: u32 = 0xB10E;

pub(crate) const SPL_TOKEN_ID: Pubkey =
    solana_pubkey::pubkey!("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
pub(crate) const TOKEN_2022_ID: Pubkey =
    solana_pubkey::pubkey!("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");
const NATIVE_MINT: Pubkey = solana_pubkey::pubkey!("So11111111111111111111111111111111111111112");

/// Type-erased Blubber account schema descriptor registered on a [`crate::Harness`].
#[derive(Clone, Copy)]
pub struct SchemaSpec {
    pub(crate) name: &'static str,
    pub(crate) disc: [u8; 8],
    pub(crate) min_len: u32,
    pub(crate) verify: fn(&[u8]) -> Result<(), String>,
}

impl SchemaSpec {
    /// Construct a `SchemaSpec` for any `#[blubber::account]` type `A`.
    pub const fn of<A: BlubberAccount>() -> Self {
        fn verify_impl<A: BlubberAccount>(bytes: &[u8]) -> Result<(), String> {
            A::verify(bytes).map_err(|e| format!("{e:?}"))
        }
        Self {
            name: A::NAMESPACE,
            disc: A::DISCRIMINATOR,
            min_len: A::MIN_ACCOUNT_LEN,
            verify: verify_impl::<A>,
        }
    }

    pub(crate) fn minimal_valid_buffer(&self) -> Vec<u8> {
        let len = (self.min_len as usize).max(16);
        let mut buf = vec![0u8; len];
        buf[0..8].copy_from_slice(&self.disc);
        buf[8..12].copy_from_slice(&self.min_len.to_le_bytes());
        buf[12] = WIRE_VERSION;
        buf
    }
}

/// Parse `(mint, total_amount_including_withheld_fee)` from an initialized SPL Token or Token-2022 account.
pub(crate) fn parse_token_balance(acc: &Account) -> Option<(Pubkey, u64)> {
    let is_2022 = if acc.owner == SPL_TOKEN_ID {
        if acc.data.len() != 165 {
            return None;
        }
        false
    } else if acc.owner == TOKEN_2022_ID {
        if acc.data.len() < 165 || (acc.data.len() > 165 && acc.data[165] != 2) {
            return None;
        }
        true
    } else {
        return None;
    };
    if !matches!(acc.data[108], 1 | 2) {
        return None;
    }
    let mint = Pubkey::new_from_array(acc.data[0..32].try_into().ok()?);
    let mut amount = u64::from_le_bytes(acc.data[64..72].try_into().ok()?);
    if is_2022 && acc.data.len() > 166 {
        // Include Token-2022 TransferFeeAmount (TLV tag 2) withheld fees in supply conservation.
        let mut off = 166usize;
        while off + 4 <= acc.data.len() {
            let tag = u16::from_le_bytes([acc.data[off], acc.data[off + 1]]);
            let len = usize::from(u16::from_le_bytes([acc.data[off + 2], acc.data[off + 3]]));
            off += 4;
            if tag == 0 || off + len > acc.data.len() {
                break;
            }
            if tag == 2 && len == 8 {
                let withheld = u64::from_le_bytes(acc.data[off..off + 8].try_into().ok()?);
                amount = amount.saturating_add(withheld);
            }
            off += len;
        }
    }
    Some((mint, amount))
}

/// Parse `supply` from an initialized classic SPL Token or Token-2022 mint.
pub(crate) fn parse_mint_supply(acc: &Account) -> Option<u64> {
    if acc.owner == SPL_TOKEN_ID {
        if acc.data.len() != 82 {
            return None;
        }
    } else if acc.owner == TOKEN_2022_ID {
        if acc.data.len() < 82
            || (acc.data.len() > 82 && (acc.data.len() <= 165 || acc.data[165] != 1))
        {
            return None;
        }
    } else {
        return None;
    }
    if acc.data[45] != 1 {
        return None;
    }
    Some(u64::from_le_bytes(acc.data[36..44].try_into().ok()?))
}

/// Assert zero VM crashes, atomicity on error, full Blubber wire validity, monotonic `edit_gen`,
/// rent-exemption, and exact lamport + SPL supply conservation.
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_post_step(
    label: &str,
    program_id: &Pubkey,
    mollusk: &Mollusk,
    schemas: &[SchemaSpec],
    pre: &[(Pubkey, Account)],
    res: &InstructionResult,
    forbid_capacity_err: bool,
    allow_privilege_err: bool,
) {
    match &res.program_result {
        ProgramResult::UnknownError(ie) => {
            if allow_privilege_err && format!("{ie:?}") == "PrivilegeEscalation" {
                assert_eq!(
                    res.resulting_accounts, pre,
                    "[{label}] rejected instruction ({ie:?}) mutated account state"
                );
                return;
            }
            panic!("[{label}] fatal SVM error (panic/OOM/stack/UnbalancedInstruction): {ie:?}");
        }
        ProgramResult::Failure(pe) => {
            if forbid_capacity_err
                && *pe == blubber::pinocchio_sdk::error::ProgramError::Custom(CAPACITY_ERR_CODE)
            {
                panic!("[{label}] unexpected Blubber Capacity error (0xB10E): likely insufficient headroom / 32 KiB chunk-widen bug");
            }
            assert_eq!(
                res.resulting_accounts, pre,
                "[{label}] rejected instruction ({pe:?}) mutated account state"
            );
            return;
        }
        ProgramResult::Success => {}
    }

    // 1. Exact global lamport conservation.
    let pre_lamports: u128 = pre.iter().map(|(_, a)| u128::from(a.lamports)).sum();
    let post_lamports: u128 = res
        .resulting_accounts
        .iter()
        .map(|(_, a)| u128::from(a.lamports))
        .sum();
    assert_eq!(
        pre_lamports, post_lamports,
        "[{label}] lamport conservation violated: pre={pre_lamports}, post={post_lamports}"
    );

    // 2. Per-mint SPL Token / Token-2022 conservation across union of all observed mints (including Transfer without Mint account).
    let mut mints: HashSet<Pubkey> = HashSet::new();
    for (k, a) in pre.iter().chain(res.resulting_accounts.iter()) {
        if parse_mint_supply(a).is_some() {
            mints.insert(*k);
        }
        if let Some((m, _)) = parse_token_balance(a) {
            mints.insert(m);
        }
    }
    mints.remove(&NATIVE_MINT);
    for mint_key in mints {
        let pre_mint = pre
            .iter()
            .find(|(k, _)| *k == mint_key)
            .and_then(|(_, a)| parse_mint_supply(a));
        let post_mint = res
            .resulting_accounts
            .iter()
            .find(|(k, _)| *k == mint_key)
            .and_then(|(_, a)| parse_mint_supply(a));
        let pre_sum: u128 = pre
            .iter()
            .filter_map(|(_, a)| parse_token_balance(a))
            .filter(|(m, _)| *m == mint_key)
            .map(|(_, amt)| u128::from(amt))
            .sum();
        let post_sum: u128 = res
            .resulting_accounts
            .iter()
            .filter_map(|(_, a)| parse_token_balance(a))
            .filter(|(m, _)| *m == mint_key)
            .map(|(_, amt)| u128::from(amt))
            .sum();
        let bal_delta = (post_sum as i128) - (pre_sum as i128);
        let sup_delta = match (pre_mint, post_mint) {
            (None, None) => 0i128,
            (p, q) => (q.unwrap_or(0) as i128) - (p.unwrap_or(0) as i128),
        };
        assert_eq!(
            bal_delta, sup_delta,
            "[{label}] SPL balance delta ({bal_delta}) != mint supply delta ({sup_delta}) for mint {mint_key}"
        );
    }

    // 3. Universal Blubber envelope, full verify, monotonic edit_gen, and rent-exemption checks.
    for (key, post) in &res.resulting_accounts {
        if post.owner != *program_id || post.data.is_empty() {
            continue;
        }
        assert!(
            post.data.len() >= 16,
            "[{label}] program-owned account {key} shorter than 16 B header ({} B)",
            post.data.len()
        );
        let disc: [u8; 8] = post.data[0..8].try_into().unwrap();
        let used_len = u32::from_le_bytes(post.data[8..12].try_into().unwrap()) as usize;
        let ver = post.data[12];
        let flags = post.data[13];
        let post_gen = u16::from_le_bytes(post.data[14..16].try_into().unwrap());

        assert_eq!(
            flags & FLAG_CPI_LOCK,
            0,
            "[{label}] account {key} leaked armed FLAG_CPI_LOCK after instruction"
        );
        assert_eq!(
            flags & !KNOWN_FLAGS_MASK,
            0,
            "[{label}] account {key} has unknown header flags 0x{flags:02x}"
        );
        assert_eq!(
            ver, WIRE_VERSION,
            "[{label}] account {key} has unexpected wire version {ver}"
        );

        let min_rent = mollusk.rent().minimum_balance(post.data.len());
        if disc == TOMBSTONE {
            assert!(
                post.lamports == 0 || post.lamports >= min_rent,
                "[{label}] tombstone {key} has non-zero sub-rent lamports: {} < {min_rent}",
                post.lamports
            );
            assert_eq!(
                used_len, 0,
                "[{label}] tombstone {key} has non-zero used_len {used_len}"
            );
            assert_eq!(
                flags, FLAG_CLOSED,
                "[{label}] tombstone {key} missing FLAG_CLOSED"
            );
            assert_eq!(
                post_gen, 0,
                "[{label}] tombstone {key} has non-zero edit_gen {post_gen}"
            );
            continue;
        }

        assert!(
            post.lamports >= min_rent,
            "[{label}] program-owned account {key} below rent exemption: {} < {min_rent} ({} B)",
            post.lamports,
            post.data.len()
        );
        assert_eq!(
            flags & FLAG_CLOSED,
            0,
            "[{label}] non-tombstone account {key} has FLAG_CLOSED set"
        );
        let spec = schemas.iter().find(|s| s.disc == disc).unwrap_or_else(|| {
            panic!("[{label}] account {key} has unregistered Blubber discriminator {disc:02x?}")
        });
        if let Err(err) = (spec.verify)(&post.data) {
            panic!(
                "[{label}] account {key} ({}) failed Account::verify: {err}",
                spec.name
            );
        }

        // Monotonic edit_gen across both same-schema edits AND Blubber Old -> New migrations.
        if let Some((_, prev)) = pre.iter().find(|(k, _)| k == key) {
            let prev_is_blubber = prev.owner == *program_id
                && prev.data.len() >= 16
                && schemas.iter().any(|s| s.disc == prev.data[0..8]);
            if prev_is_blubber {
                let prev_used = u32::from_le_bytes(prev.data[8..12].try_into().unwrap()) as usize;
                let prev_gen = u16::from_le_bytes(prev.data[14..16].try_into().unwrap());
                let disc_changed = prev.data[0..8] != disc;
                let payload_changed = disc_changed
                    || prev_used != used_len
                    || prev.data.get(16..prev_used) != post.data.get(16..used_len);
                let delta = post_gen.wrapping_sub(prev_gen);
                if payload_changed {
                    assert!(
                        (1..=1024).contains(&delta),
                        "[{label}] account {key} ({}) mutated/migrated with non-monotonic edit_gen: prev={prev_gen}, post={post_gen} (delta={delta})",
                        spec.name
                    );
                } else {
                    assert!(
                        delta < 0x8000,
                        "[{label}] account {key} ({}) decreased edit_gen: prev={prev_gen}, post={post_gen}",
                        spec.name
                    );
                }
            }
        }
    }
}
