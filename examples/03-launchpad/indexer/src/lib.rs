//! Off-chain Rust indexer decoder (Carbon / Yellowstone Vixen pattern).
//!
//! Matches raw Solana account bytes against each schema's 8-byte
//! `DISCRIMINATOR` and decodes them with Blubber's typed readers.

#![forbid(unsafe_code)]

use blubber::{Account, Address, ErrorKind, Schema};
use blubber_example_launchpad::{Curve, CurveRef, GlobalConfig, GraduationTargetRef};

/// Byte length of the RPC `dataSlice` needed to stream `Curve`'s fixed prefix
/// (16-byte account header + packed fixed fields).
pub const CURVE_FIXED_PREFIX_SLICE_LEN: usize = 16 + Curve::FIXED_PREFIX_LEN;

// 7 variable fields on `Curve` -> 6 4-byte directory offsets before payload bytes.
const CURVE_VAR_DIR_LEN: usize = 6 * 4;

/// Decoded account emitted by the launchpad indexer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexedAccount {
    Global {
        protocol_name: String,
        default_fee_bps: u16,
        paused: bool,
    },
    Curve {
        symbol: String,
        name: String,
        uri: String,
        complete: bool,
        virtual_sol_reserves: u64,
        virtual_token_reserves: u64,
        real_sol_reserves: u64,
        tag_count: u32,
        fee_split_count: u32,
        graduation_label: String,
    },
}

/// Fixed-prefix reserve snapshot decoded from a `dataSlice` buffer without
/// walking variable-width metadata, tags, or presale allowlist entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CurveReserveSnapshot {
    pub complete: bool,
    pub virtual_sol_reserves: u64,
    pub virtual_token_reserves: u64,
    pub real_sol_reserves: u64,
    pub real_token_reserves: u64,
    pub total_fee_bps: u16,
}

fn check_account_metadata(
    owner: &Address,
    expected_program_id: &Address,
    executable: bool,
) -> Result<(), blubber::Error> {
    if owner != expected_program_id {
        return Err(ErrorKind::WrongOwner.into());
    }
    if executable {
        return Err(ErrorKind::Unauthorized.into());
    }
    Ok(())
}

fn parse_prefix_header<A: Account>(
    data: &[u8],
    full_account_len: Option<usize>,
) -> Result<u32, blubber::Error> {
    if data.len() < 16 {
        return Err(blubber::Error::new(ErrorKind::Truncated, 0));
    }
    if data[..8] == [0xFF; 8] {
        return Err(blubber::Error::new(ErrorKind::Closed, 0));
    }
    if data[..8] != A::DISCRIMINATOR {
        return Err(blubber::Error::new(ErrorKind::Discriminator, 0));
    }
    if u32::from(data[12]) != blubber::WIRE_VERSION {
        return Err(blubber::Error::new(ErrorKind::UnsupportedVersion, 12));
    }
    let flags = data[13];
    if (flags & !0x03) != 0 {
        return Err(blubber::Error::new(ErrorKind::InvalidFlags, 13));
    }
    if (flags & 0x01) != 0 {
        return Err(blubber::Error::new(ErrorKind::Closed, 13));
    }
    if (flags & 0x02) != 0 {
        return Err(blubber::Error::new(ErrorKind::CpiLocked, 13));
    }
    let used_len = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
    if used_len < A::MIN_ACCOUNT_LEN
        || full_account_len.is_some_and(|full| (used_len as usize) > full)
    {
        return Err(blubber::Error::new(ErrorKind::UsedLength, 8));
    }
    Ok(used_len)
}

fn snapshot_curve_prefix(prefix: &CurveRef<'_>) -> Result<CurveReserveSnapshot, blubber::Error> {
    Ok(CurveReserveSnapshot {
        complete: prefix.complete()?,
        virtual_sol_reserves: prefix.virtual_sol_reserves(),
        virtual_token_reserves: prefix.virtual_token_reserves(),
        real_sol_reserves: prefix.real_sol_reserves(),
        real_token_reserves: prefix.real_token_reserves(),
        total_fee_bps: prefix.total_fee_bps(),
    })
}

fn decode_curve_prefix_inner(
    data: &[u8],
    full_account_len: Option<usize>,
) -> Result<Option<CurveReserveSnapshot>, blubber::Error> {
    if data.get(..8) != Some(Curve::DISCRIMINATOR.as_slice()) {
        return Ok(None);
    }
    let _ = parse_prefix_header::<Curve>(data, full_account_len)?;
    if data.len() < CURVE_FIXED_PREFIX_SLICE_LEN {
        return Err(blubber::Error::new(ErrorKind::Truncated, data.len() as u32));
    }
    let mut padded = [0u8; Curve::FIXED_PREFIX_LEN + CURVE_VAR_DIR_LEN];
    padded[..Curve::FIXED_PREFIX_LEN].copy_from_slice(&data[16..CURVE_FIXED_PREFIX_SLICE_LEN]);
    let prefix = <Curve as Schema>::open_ref(&padded, 16)?;
    Ok(Some(snapshot_curve_prefix(&prefix)?))
}

/// Authenticate account metadata and decode only the fixed prefix of a `Curve`
/// account.
///
/// Rejects accounts owned by another program ([`ErrorKind::WrongOwner`]),
/// executable accounts ([`ErrorKind::Unauthorized`]), and prefix buffers whose
/// recorded `used_len` exceeds `full_account_len` ([`ErrorKind::UsedLength`]).
/// Works on both full account buffers and RPC
/// `dataSlice(0, CURVE_FIXED_PREFIX_SLICE_LEN)` payloads.
pub fn decode_curve_fixed_prefix_checked(
    owner: &Address,
    expected_program_id: &Address,
    executable: bool,
    full_account_len: usize,
    data: &[u8],
) -> Result<Option<CurveReserveSnapshot>, blubber::Error> {
    check_account_metadata(owner, expected_program_id, executable)?;
    decode_curve_prefix_inner(data, Some(full_account_len))
}

/// Decode only the fixed prefix of a `Curve` account (works on both full
/// account buffers and RPC `dataSlice(0, CURVE_FIXED_PREFIX_SLICE_LEN)` payloads).
///
/// # Security
///
/// This raw `&[u8]` helper does **not** authenticate Solana account metadata or
/// verify that the account's recorded `used_len` fits inside its true on-chain
/// buffer length. Callers must verify `owner == expected_program_id`,
/// `!executable`, and `used_len <= full_account_len` before trusting the
/// returned snapshot, or use [`decode_curve_fixed_prefix_checked`] instead.
pub fn decode_curve_fixed_prefix(
    data: &[u8],
) -> Result<Option<CurveReserveSnapshot>, blubber::Error> {
    decode_curve_prefix_inner(data, None)
}

/// Authenticate account metadata and decode raw account bytes from Yellowstone
/// gRPC, Carbon, or Vixen across all launchpad account schemas.
///
/// Rejects accounts owned by another program ([`ErrorKind::WrongOwner`]) and
/// executable accounts ([`ErrorKind::Unauthorized`]) before inspecting `data`.
pub fn decode_launchpad_account_checked(
    owner: &Address,
    expected_program_id: &Address,
    executable: bool,
    data: &[u8],
) -> Result<Option<IndexedAccount>, blubber::Error> {
    check_account_metadata(owner, expected_program_id, executable)?;
    decode_launchpad_account(data)
}

/// Decode raw account bytes from Yellowstone gRPC, Carbon, or Vixen by matching
/// the 8-byte Blubber discriminator.
///
/// # Security
///
/// This raw `&[u8]` helper does **not** authenticate Solana account metadata.
/// An attacker can write arbitrary bytes matching a launchpad discriminator
/// into an account owned by a different program. Callers must verify
/// `owner == expected_program_id` and `!executable` before trusting decoded
/// events, or use [`decode_launchpad_account_checked`] instead.
pub fn decode_launchpad_account(data: &[u8]) -> Result<Option<IndexedAccount>, blubber::Error> {
    let Some(disc) = data.get(..8) else {
        return Ok(None);
    };
    if disc == GlobalConfig::DISCRIMINATOR {
        GlobalConfig::verify(data)?;
        let g = GlobalConfig::open(data)?;
        return Ok(Some(IndexedAccount::Global {
            protocol_name: g.protocol_name()?.to_owned(),
            default_fee_bps: g.default_fee_bps(),
            paused: g.paused()?,
        }));
    }
    if disc == Curve::DISCRIMINATOR {
        Curve::verify(data)?;
        let c = Curve::open(data)?;
        let graduation_label = match c.graduation_target()? {
            GraduationTargetRef::Pending => "pending".to_owned(),
            GraduationTargetRef::Raydium { .. } => "raydium".to_owned(),
            GraduationTargetRef::CustomDex { label, .. } => label.to_owned(),
        };
        return Ok(Some(IndexedAccount::Curve {
            symbol: c.symbol()?.to_owned(),
            name: c.name()?.to_owned(),
            uri: c.uri()?.to_owned(),
            complete: c.complete()?,
            virtual_sol_reserves: c.virtual_sol_reserves(),
            virtual_token_reserves: c.virtual_token_reserves(),
            real_sol_reserves: c.real_sol_reserves(),
            tag_count: c.tags()?.len()?,
            fee_split_count: c.fee_splits()?.len()?,
            graduation_label,
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use blubber::{Address, FixedOption};
    use blubber_example_launchpad::{CurveInit, FeeShare, GlobalConfigInit, GraduationTargetInit};

    #[test]
    fn dispatches_global_and_curve_by_discriminator() {
        let admin = Address::new_from_array([1; 32]);
        let mint = Address::new_from_array([2; 32]);
        let pool = Address::new_from_array([3; 32]);

        let mut global_buf = vec![0u8; 512];
        let g_len = GlobalConfig::init(
            &mut global_buf,
            GlobalConfigInit {
                admin,
                fee_vault: admin,
                bump: 255,
                default_fee_bps: 100,
                paused: false,
                initial_virtual_sol: 30_000_000_000,
                initial_virtual_tokens: 1_000_000_000_000,
                graduation_sol_threshold: 85_000_000_000,
                protocol_name: "BlubberPump",
            },
        )
        .unwrap() as usize;

        assert_eq!(
            decode_launchpad_account(&global_buf[..g_len]).unwrap(),
            Some(IndexedAccount::Global {
                protocol_name: "BlubberPump".to_owned(),
                default_fee_bps: 100,
                paused: false,
            })
        );

        let mut curve_buf = vec![0u8; 1024];
        let c_len = Curve::init(
            &mut curve_buf,
            CurveInit {
                mint,
                creator: admin,
                bump: 254,
                sol_vault_bump: 253,
                complete: true,
                virtual_sol_reserves: 115_000_000_000,
                virtual_token_reserves: 200_000_000_000,
                real_sol_reserves: 85_000_000_000,
                real_token_reserves: 200_000_000_000,
                total_fee_bps: 100,
                graduation_ts: FixedOption::some(1_800_000_000),
                name: "Blubber Coin",
                symbol: "BLUB",
                uri: "https://example.com/blub.json",
                tags: &["defi", "verified"],
                fee_splits: &[FeeShare {
                    recipient: admin,
                    share_bps: 5_000,
                }],
                presale_allowlist: &[],
                graduation_target: GraduationTargetInit::CustomDex {
                    label: "meteora-dlmm",
                    pool,
                },
            },
        )
        .unwrap() as usize;

        let indexed = decode_launchpad_account(&curve_buf[..c_len])
            .unwrap()
            .unwrap();
        assert_eq!(
            indexed,
            IndexedAccount::Curve {
                symbol: "BLUB".to_owned(),
                name: "Blubber Coin".to_owned(),
                uri: "https://example.com/blub.json".to_owned(),
                complete: true,
                virtual_sol_reserves: 115_000_000_000,
                virtual_token_reserves: 200_000_000_000,
                real_sol_reserves: 85_000_000_000,
                tag_count: 2,
                fee_split_count: 1,
                graduation_label: "meteora-dlmm".to_owned(),
            }
        );

        // Fixed-prefix fast path works on a truncated dataSlice(0, CURVE_FIXED_PREFIX_SLICE_LEN).
        let sliced = &curve_buf[..CURVE_FIXED_PREFIX_SLICE_LEN];
        assert_eq!(
            decode_curve_fixed_prefix(sliced).unwrap(),
            Some(CurveReserveSnapshot {
                complete: true,
                virtual_sol_reserves: 115_000_000_000,
                virtual_token_reserves: 200_000_000_000,
                real_sol_reserves: 85_000_000_000,
                real_token_reserves: 200_000_000_000,
                total_fee_bps: 100,
            })
        );
        assert_eq!(decode_curve_fixed_prefix(&[0xaa; 32]).unwrap(), None);

        // Unknown discriminator returns Ok(None).
        assert_eq!(decode_launchpad_account(&[0xaa; 32]).unwrap(), None);
    }

    fn assert_fault(err: blubber::Error, expected: ErrorKind) {
        assert!(
            matches!(err, blubber::Error::Fault { kind, .. } if kind == expected),
            "expected fault {expected:?}, got {err:?}",
        );
    }

    fn build_sample_curve() -> (Vec<u8>, usize) {
        let admin = Address::new_from_array([1; 32]);
        let mint = Address::new_from_array([2; 32]);
        let pool = Address::new_from_array([3; 32]);
        let mut curve_buf = vec![0u8; 1024];
        let c_len = Curve::init(
            &mut curve_buf,
            CurveInit {
                mint,
                creator: admin,
                bump: 254,
                sol_vault_bump: 253,
                complete: true,
                virtual_sol_reserves: 115_000_000_000,
                virtual_token_reserves: 200_000_000_000,
                real_sol_reserves: 85_000_000_000,
                real_token_reserves: 200_000_000_000,
                total_fee_bps: 100,
                graduation_ts: FixedOption::some(1_800_000_000),
                name: "Blubber Coin",
                symbol: "BLUB",
                uri: "https://example.com/blub.json",
                tags: &["defi"],
                fee_splits: &[FeeShare {
                    recipient: admin,
                    share_bps: 5_000,
                }],
                presale_allowlist: &[],
                graduation_target: GraduationTargetInit::CustomDex {
                    label: "meteora-dlmm",
                    pool,
                },
            },
        )
        .unwrap() as usize;
        (curve_buf, c_len)
    }

    #[test]
    fn checked_decoders_and_negative_inputs() {
        let program_id = Address::new_from_array([9; 32]);
        let wrong_owner = Address::new_from_array([10; 32]);
        let (curve_buf, c_len) = build_sample_curve();
        let sliced = &curve_buf[..CURVE_FIXED_PREFIX_SLICE_LEN];

        // Valid metadata succeeds.
        assert!(decode_launchpad_account_checked(
            &program_id,
            &program_id,
            false,
            &curve_buf[..c_len]
        )
        .unwrap()
        .is_some());
        assert!(
            decode_curve_fixed_prefix_checked(&program_id, &program_id, false, c_len, sliced,)
                .unwrap()
                .is_some()
        );

        // Wrong owner -> WrongOwner.
        assert_fault(
            decode_launchpad_account_checked(&wrong_owner, &program_id, false, &curve_buf[..c_len])
                .unwrap_err(),
            ErrorKind::WrongOwner,
        );
        assert_fault(
            decode_curve_fixed_prefix_checked(&wrong_owner, &program_id, false, c_len, sliced)
                .unwrap_err(),
            ErrorKind::WrongOwner,
        );

        // Executable account -> Unauthorized.
        assert_fault(
            decode_launchpad_account_checked(&program_id, &program_id, true, &curve_buf[..c_len])
                .unwrap_err(),
            ErrorKind::Unauthorized,
        );
        assert_fault(
            decode_curve_fixed_prefix_checked(&program_id, &program_id, true, c_len, sliced)
                .unwrap_err(),
            ErrorKind::Unauthorized,
        );

        // Prefix used_len > full_account_len -> UsedLength.
        assert_fault(
            decode_curve_fixed_prefix_checked(&program_id, &program_id, false, c_len - 1, sliced)
                .unwrap_err(),
            ErrorKind::UsedLength,
        );

        // Empty and closed zeroed accounts return Ok(None).
        assert_eq!(decode_launchpad_account(&[]).unwrap(), None);
        assert_eq!(
            decode_launchpad_account_checked(&program_id, &program_id, false, &[]).unwrap(),
            None
        );
        assert_eq!(decode_curve_fixed_prefix(&[]).unwrap(), None);
        assert_eq!(
            decode_curve_fixed_prefix_checked(&program_id, &program_id, false, 0, &[]).unwrap(),
            None
        );
        let zeroed = [0u8; 256];
        assert_eq!(decode_launchpad_account(&zeroed).unwrap(), None);
        assert_eq!(decode_curve_fixed_prefix(&zeroed).unwrap(), None);

        // Truncated valid-discriminator payloads fail:
        // - 8 bytes (missing rest of 16-byte header) -> Truncated
        // - 16 bytes with version 2 and zeroed used_len -> UsedLength
        for disc in [GlobalConfig::DISCRIMINATOR, Curve::DISCRIMINATOR] {
            assert_fault(
                decode_launchpad_account(&disc).unwrap_err(),
                ErrorKind::Truncated,
            );
            let mut zero_used = [0u8; 16];
            zero_used[..8].copy_from_slice(&disc);
            zero_used[12] = blubber::WIRE_VERSION as u8;
            assert_fault(
                decode_launchpad_account(&zero_used).unwrap_err(),
                ErrorKind::UsedLength,
            );
        }
        let short_slice = &curve_buf[..CURVE_FIXED_PREFIX_SLICE_LEN - 1];
        assert_fault(
            decode_curve_fixed_prefix(short_slice).unwrap_err(),
            ErrorKind::Truncated,
        );
        assert_fault(
            decode_curve_fixed_prefix_checked(&program_id, &program_id, false, c_len, short_slice)
                .unwrap_err(),
            ErrorKind::Truncated,
        );
    }
}
