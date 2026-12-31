//! Off-chain Rust indexer and routing decoder for `10-sparse-clmm`
//! (Jupiter / Yellowstone gRPC / Carbon pattern).
//!
//! Provides:
//! - Zero-copy `dataSlice(0, 222)` fixed-prefix decoding of [`Pool`] without
//!   downloading the variable `bins` map.
//! - Full discriminator-dispatched decoding of [`Pool`] and [`Position`] with
//!   O(1) `first_key_value` / `last_key_value` active bin range discovery.
//! - Off-chain exact multi-bin swap quote delegating directly to
//!   [`blubber_example_sparse_clmm::quote_pool`].

#![forbid(unsafe_code)]

#[cfg(test)]
use blubber::WireAddress;
use blubber::{Address, ErrorKind, Schema};
pub use blubber_example_sparse_clmm::SwapQuote;
use blubber_example_sparse_clmm::{quote_pool, BinId, Pool, PoolRef, Position};

/// Byte length of the RPC `dataSlice` needed to stream `Pool`'s fixed prefix
/// (`16 B` Blubber header + `206 B` packed fixed fields = `222 B`).
pub const POOL_FIXED_PREFIX_SLICE_LEN: usize = 16 + Pool::FIXED_PREFIX_LEN;

/// Fixed-prefix `Pool` snapshot decoded zero-copy from a `dataSlice(0, 222)` buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolPrefixSnapshot {
    pub authority: Address,
    pub token_x_mint: Address,
    pub token_y_mint: Address,
    pub vault_x: Address,
    pub vault_y: Address,
    pub paused: bool,
    pub bin_step_bps: u16,
    pub base_fee_bps: u16,
    pub protocol_share_bps: u16,
    pub active_id: BinId,
    pub protocol_fee_x: u64,
    pub protocol_fee_y: u64,
    pub total_reserve_x: u64,
    pub total_reserve_y: u64,
}

/// Decoded account emitted by the sparse CLMM indexer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexedAccount {
    Pool {
        prefix: PoolPrefixSnapshot,
        active_bin_count: u32,
        min_bin_id: Option<BinId>,
        max_bin_id: Option<BinId>,
    },
    Position {
        pool: Address,
        owner: Address,
        bin_count: u32,
        min_bin_id: Option<BinId>,
        max_bin_id: Option<BinId>,
    },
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

fn check_header_prefix(data: &[u8]) -> Result<&[u8], blubber::Error> {
    if data.len() < 16 {
        return Err(blubber::Error::new(ErrorKind::Truncated, 0));
    }
    if data[..8] == [0xFF; 8] {
        return Err(blubber::Error::new(ErrorKind::Closed, 0));
    }
    Ok(&data[..8])
}

fn validate_pool_prefix_header(
    data: &[u8],
    full_account_len: Option<usize>,
) -> Result<(), blubber::Error> {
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
    if used_len < Pool::MIN_ACCOUNT_LEN
        || full_account_len.is_some_and(|full| (used_len as usize) > full)
    {
        return Err(blubber::Error::new(ErrorKind::UsedLength, 8));
    }
    Ok(())
}

fn snapshot_pool_prefix(p: &PoolRef<'_>) -> Result<PoolPrefixSnapshot, blubber::Error> {
    Ok(PoolPrefixSnapshot {
        authority: Address::new_from_array(p.authority().to_bytes()),
        token_x_mint: Address::new_from_array(p.token_x_mint().to_bytes()),
        token_y_mint: Address::new_from_array(p.token_y_mint().to_bytes()),
        vault_x: Address::new_from_array(p.vault_x().to_bytes()),
        vault_y: Address::new_from_array(p.vault_y().to_bytes()),
        paused: p.paused()?,
        bin_step_bps: p.bin_step_bps(),
        base_fee_bps: p.base_fee_bps(),
        protocol_share_bps: p.protocol_share_bps(),
        active_id: p.active_id(),
        protocol_fee_x: p.protocol_fee_x(),
        protocol_fee_y: p.protocol_fee_y(),
        total_reserve_x: p.total_reserve_x(),
        total_reserve_y: p.total_reserve_y(),
    })
}

fn decode_pool_prefix_inner(
    data: &[u8],
    full_account_len: Option<usize>,
) -> Result<Option<PoolPrefixSnapshot>, blubber::Error> {
    let disc = check_header_prefix(data)?;
    if disc != Pool::DISCRIMINATOR {
        return Ok(None);
    }
    validate_pool_prefix_header(data, full_account_len)?;
    if data.len() < POOL_FIXED_PREFIX_SLICE_LEN {
        return Err(blubber::Error::new(ErrorKind::Truncated, data.len() as u32));
    }
    // `Pool` has a single variable field (`bins`), so the fixed prefix has
    // zero trailing directory words and opens directly with zero copying.
    let prefix = <Pool as Schema>::open_ref(&data[16..POOL_FIXED_PREFIX_SLICE_LEN], 16)?;
    Ok(Some(snapshot_pool_prefix(&prefix)?))
}

/// Authenticate Solana account metadata and decode only `Pool`'s 222-byte fixed
/// prefix (`dataSlice(0, 222)`).
pub fn decode_pool_fixed_prefix_checked(
    owner: &Address,
    expected_program_id: &Address,
    executable: bool,
    full_account_len: usize,
    data: &[u8],
) -> Result<Option<PoolPrefixSnapshot>, blubber::Error> {
    check_account_metadata(owner, expected_program_id, executable)?;
    decode_pool_prefix_inner(data, Some(full_account_len))
}

/// Decode `Pool`'s 222-byte fixed prefix from raw bytes.
///
/// # Security
///
/// Does **not** authenticate Solana account metadata (`owner`, `!executable`)
/// or verify `used_len <= full_account_len`. Prefer [`decode_pool_fixed_prefix_checked`]
/// when ingesting untrusted RPC/gRPC account streams.
pub fn decode_pool_fixed_prefix(data: &[u8]) -> Result<Option<PoolPrefixSnapshot>, blubber::Error> {
    decode_pool_prefix_inner(data, None)
}

/// Authenticate Solana account metadata and decode a `Pool` or `Position` by
/// matching its 8-byte Blubber discriminator.
pub fn decode_clmm_account_checked(
    owner: &Address,
    expected_program_id: &Address,
    executable: bool,
    data: &[u8],
) -> Result<Option<IndexedAccount>, blubber::Error> {
    check_account_metadata(owner, expected_program_id, executable)?;
    decode_clmm_account(data)
}

/// Decode a `Pool` or `Position` from raw bytes by discriminator dispatch.
///
/// Returns `Err(Truncated)` on buffers shorter than 16 bytes, `Err(Closed)` on
/// `[0xFF; 8]` tombstones, and `Ok(None)` on unknown non-tombstone discriminators.
///
/// # Security
///
/// Does **not** authenticate Solana account metadata (`owner`, `!executable`).
/// Prefer [`decode_clmm_account_checked`] on untrusted account streams.
pub fn decode_clmm_account(data: &[u8]) -> Result<Option<IndexedAccount>, blubber::Error> {
    let disc = check_header_prefix(data)?;
    if disc == Pool::DISCRIMINATOR {
        Pool::verify(data)?;
        let p = Pool::open(data)?;
        let bins = p.bins()?;
        let min_bin_id = bins.first_key_value()?.map(|(k, _)| k);
        let max_bin_id = bins.last_key_value()?.map(|(k, _)| k);
        return Ok(Some(IndexedAccount::Pool {
            prefix: snapshot_pool_prefix(&p)?,
            active_bin_count: bins.len()?,
            min_bin_id,
            max_bin_id,
        }));
    }
    if disc == Position::DISCRIMINATOR {
        Position::verify(data)?;
        let pos = Position::open(data)?;
        let shares = pos.shares()?;
        let min_bin_id = shares.first_key_value()?.map(|(k, _)| k);
        let max_bin_id = shares.last_key_value()?.map(|(k, _)| k);
        return Ok(Some(IndexedAccount::Position {
            pool: Address::new_from_array(pos.pool().to_bytes()),
            owner: Address::new_from_array(pos.owner().to_bytes()),
            bin_count: shares.len()?,
            min_bin_id,
            max_bin_id,
        }));
    }
    Ok(None)
}

/// Authenticate Solana account metadata and compute an exact off-chain multi-bin
/// swap quote over a `Pool` account.
pub fn quote_swap_checked(
    owner: &Address,
    expected_program_id: &Address,
    executable: bool,
    pool_data: &[u8],
    x_for_y: bool,
    amount_in: u64,
) -> Result<Option<SwapQuote>, blubber::Error> {
    check_account_metadata(owner, expected_program_id, executable)?;
    quote_swap(pool_data, x_for_y, amount_in)
}

/// Off-chain exact multi-bin swap quote over a raw verified `Pool` account.
///
/// Thin wrapper around [`Pool::verify`], [`Pool::open`], and
/// [`blubber_example_sparse_clmm::quote_pool`].
///
/// # Security
///
/// Does **not** authenticate Solana account metadata (`owner`, `!executable`).
/// Prefer [`quote_swap_checked`] on untrusted RPC/gRPC account streams.
pub fn quote_swap(
    pool_data: &[u8],
    x_for_y: bool,
    amount_in: u64,
) -> Result<Option<SwapQuote>, blubber::Error> {
    Pool::verify(pool_data)?;
    let p = Pool::open(pool_data)?;
    quote_pool(&p, x_for_y, amount_in)
}

#[cfg(test)]
mod tests {
    use super::*;
    use blubber_example_sparse_clmm::{logic, BinState, PoolInit, PositionInit};

    fn make_pool(
        bin_step_bps: u16,
        base_fee_bps: u16,
        protocol_share_bps: u16,
        active_id: i32,
        entries: &[(BinId, BinState)],
    ) -> (Vec<u8>, usize) {
        let mut total_rx = 0u64;
        let mut total_ry = 0u64;
        for (_, b) in entries {
            total_rx = total_rx.saturating_add(b.reserve_x);
            total_ry = total_ry.saturating_add(b.reserve_y);
        }
        let mut buf = vec![0u8; 256 + entries.len() * 48];
        Pool::init(
            &mut buf,
            PoolInit {
                authority: WireAddress::new([1; 32]),
                token_x_mint: WireAddress::new([2; 32]),
                token_y_mint: WireAddress::new([3; 32]),
                vault_x: WireAddress::new([4; 32]),
                vault_y: WireAddress::new([5; 32]),
                bump: 255,
                vault_x_bump: 254,
                vault_y_bump: 253,
                paused: false,
                bin_step_bps,
                base_fee_bps,
                protocol_share_bps,
                active_id: BinId(active_id),
                protocol_fee_x: 0,
                protocol_fee_y: 0,
                total_reserve_x: total_rx,
                total_reserve_y: total_ry,
                bins: &[],
            },
        )
        .unwrap();
        let len = Pool::edit(&mut buf, |mut p| {
            p.bins().extend_sorted(entries)?;
            Ok(p.used_len() as usize)
        })
        .unwrap();
        (buf, len)
    }

    #[test]
    fn decodes_pool_prefix_full_accounts_and_quotes_sparse_teleport() {
        assert_eq!(POOL_FIXED_PREFIX_SLICE_LEN, 222);
        assert_eq!(Pool::MIN_ACCOUNT_LEN, 226);
        assert_eq!(Position::MIN_ACCOUNT_LEN, 85);

        let program_id = Address::new_from_array([9; 32]);
        let wrong_owner = Address::new_from_array([8; 32]);
        let (pool_buf, pool_len) = make_pool(
            10,
            25,
            2_000,
            0,
            &[
                (
                    BinId(-500),
                    BinState {
                        reserve_x: 0,
                        reserve_y: 1_000_000,
                        total_shares: 1_000_000,
                    },
                ),
                (
                    BinId(0),
                    BinState {
                        reserve_x: 500_000,
                        reserve_y: 1_000_000,
                        total_shares: 1_500_000,
                    },
                ),
                (
                    BinId(2_000),
                    BinState {
                        reserve_x: 500_000,
                        reserve_y: 0,
                        total_shares: 500_000,
                    },
                ),
            ],
        );

        let slice = &pool_buf[..POOL_FIXED_PREFIX_SLICE_LEN];
        let snap =
            decode_pool_fixed_prefix_checked(&program_id, &program_id, false, pool_len, slice)
                .unwrap()
                .unwrap();
        assert_eq!(snap.bin_step_bps, 10);
        assert_eq!(snap.active_id, BinId(0));
        assert_eq!(snap.total_reserve_x, 1_000_000);
        assert_eq!(snap.total_reserve_y, 2_000_000);

        let indexed =
            decode_clmm_account_checked(&program_id, &program_id, false, &pool_buf[..pool_len])
                .unwrap()
                .unwrap();
        assert_eq!(
            indexed,
            IndexedAccount::Pool {
                prefix: snap,
                active_bin_count: 3,
                min_bin_id: Some(BinId(-500)),
                max_bin_id: Some(BinId(2_000)),
            }
        );

        let q = quote_swap_checked(
            &program_id,
            &program_id,
            false,
            &pool_buf[..pool_len],
            true,
            1_500_000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(q.bins_crossed, 2);
        assert_eq!(q.end_active_id, BinId(-500));
        assert!(q.amount_out > 1_000_000);
        assert!(q.total_protocol_fee > 0 && q.total_lp_fee > 0);

        let mut pos_buf = vec![0u8; 256];
        let pool_addr = Address::new_from_array([11; 32]);
        let owner_addr = Address::new_from_array([12; 32]);
        Position::init(
            &mut pos_buf,
            PositionInit {
                pool: WireAddress::new(pool_addr.to_bytes()),
                owner: WireAddress::new(owner_addr.to_bytes()),
                bump: 252,
                shares: &[],
            },
        )
        .unwrap();
        let pos_len = Position::edit(&mut pos_buf, |mut pos| {
            pos.shares()
                .extend_sorted(&[(BinId(-500), 100), (BinId(2_000), 200)])?;
            Ok(pos.used_len() as usize)
        })
        .unwrap();
        assert_eq!(
            decode_clmm_account(&pos_buf[..pos_len]).unwrap(),
            Some(IndexedAccount::Position {
                pool: pool_addr,
                owner: owner_addr,
                bin_count: 2,
                min_bin_id: Some(BinId(-500)),
                max_bin_id: Some(BinId(2_000)),
            })
        );

        // Negative security checks.
        assert!(matches!(
            decode_pool_fixed_prefix_checked(&wrong_owner, &program_id, false, pool_len, slice),
            Err(blubber::Error::Fault {
                kind: ErrorKind::WrongOwner,
                ..
            })
        ));
        assert!(matches!(
            quote_swap_checked(
                &wrong_owner,
                &program_id,
                false,
                &pool_buf[..pool_len],
                true,
                1000
            ),
            Err(blubber::Error::Fault {
                kind: ErrorKind::WrongOwner,
                ..
            })
        ));
        assert!(matches!(
            decode_clmm_account_checked(&program_id, &program_id, true, &pool_buf[..pool_len]),
            Err(blubber::Error::Fault {
                kind: ErrorKind::Unauthorized,
                ..
            })
        ));
        assert!(matches!(
            decode_pool_fixed_prefix_checked(&program_id, &program_id, false, pool_len - 1, slice),
            Err(blubber::Error::Fault {
                kind: ErrorKind::UsedLength,
                ..
            })
        ));
        assert_eq!(decode_clmm_account(&[0xaa; 32]).unwrap(), None);
        assert_eq!(decode_pool_fixed_prefix(&[0xaa; 32]).unwrap(), None);
    }

    #[test]
    fn rejects_tombstones_with_closed_and_short_buffers_with_truncated() {
        let mut tombstone = [0u8; 32];
        tombstone[..8].copy_from_slice(&[0xFF; 8]);
        assert!(matches!(
            decode_clmm_account(&tombstone),
            Err(blubber::Error::Fault {
                kind: ErrorKind::Closed,
                ..
            })
        ));
        assert!(matches!(
            decode_pool_fixed_prefix(&tombstone),
            Err(blubber::Error::Fault {
                kind: ErrorKind::Closed,
                ..
            })
        ));

        for short in [&[][..], &[0xAA; 8][..], &[0xFF; 15][..]] {
            assert!(matches!(
                decode_clmm_account(short),
                Err(blubber::Error::Fault {
                    kind: ErrorKind::Truncated,
                    ..
                })
            ));
            assert!(matches!(
                decode_pool_fixed_prefix(short),
                Err(blubber::Error::Fault {
                    kind: ErrorKind::Truncated,
                    ..
                })
            ));
        }
    }

    #[test]
    fn adversarial_untrusted_pool_bytes_never_panic_in_quote_swap() {
        let (bad_fee_buf, bad_fee_len) = make_pool(
            10,
            20_000,
            20_000,
            0,
            &[(
                BinId(0),
                BinState {
                    reserve_x: 100,
                    reserve_y: 100,
                    total_shares: 200,
                },
            )],
        );
        assert_eq!(
            quote_swap(&bad_fee_buf[..bad_fee_len], true, 50).unwrap(),
            None
        );

        let (corrupt_bin_buf, corrupt_bin_len) = make_pool(
            10,
            25,
            2_000,
            0,
            &[(
                BinId(0),
                BinState {
                    reserve_x: 0,
                    reserve_y: 100,
                    total_shares: 0,
                },
            )],
        );
        assert_eq!(
            quote_swap(&corrupt_bin_buf[..corrupt_bin_len], true, 50).unwrap(),
            None
        );

        let (mut ovf_buf, ovf_len) = make_pool(
            10,
            0,
            0,
            0,
            &[(
                BinId(0),
                BinState {
                    reserve_x: 100,
                    reserve_y: 1_000,
                    total_shares: 1_100,
                },
            )],
        );
        Pool::edit(&mut ovf_buf, |mut p| {
            p.set_total_reserve_x(u64::MAX - 5);
            Ok(())
        })
        .unwrap();
        assert_eq!(quote_swap(&ovf_buf[..ovf_len], true, 100).unwrap(), None);

        assert!(quote_swap(&[], true, 100).is_err());
        assert!(quote_swap(&[0u8; 256], true, 100).is_err());
        let (mut bad_bool, bad_bool_len) = make_pool(10, 25, 2_000, 0, &[]);
        bad_bool[179] = 2;
        assert!(matches!(
            quote_swap(&bad_bool[..bad_bool_len], true, 100),
            Err(blubber::Error::Fault {
                kind: ErrorKind::InvalidBool,
                ..
            })
        ));
    }

    #[test]
    fn quote_swap_skips_empty_active_side_and_caps_at_32_bins() {
        let mut entries: Vec<(BinId, BinState)> = (1..=34)
            .map(|k| {
                (
                    BinId(-(k * 10)),
                    BinState {
                        reserve_x: 0,
                        reserve_y: 1_000,
                        total_shares: 1_000,
                    },
                )
            })
            .collect();
        entries.push((
            BinId(0),
            BinState {
                reserve_x: 1_000,
                reserve_y: 0,
                total_shares: 1_000,
            },
        ));
        entries.sort_by_key(|(id, _)| *id);
        let (buf, len) = make_pool(1, 0, 0, 0, &entries);

        let q = quote_swap(&buf[..len], true, 1_000_000).unwrap().unwrap();
        assert_eq!(q.bins_crossed, logic::MAX_SWAP_BINS);
        assert_eq!(q.amount_out, 32 * 1_000);
        assert_eq!(q.end_active_id, BinId(-320));
    }
}
