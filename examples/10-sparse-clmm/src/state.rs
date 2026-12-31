//! On-chain Blubber account and record schemas for `10-sparse-clmm`.
//!
//! All four types (`BinId`, `BinState`, `Pool`, `Position`) use Blubber `0.8.0`'s
//! stateless `verus` mode directly (**zero** manual mirror structs).
//!
//! Layout sizes (100% Wire Format v2 compatible):
//! - [`BinId`]: `4 B` signed ascending `FixedKey` (`i32`).
//! - [`BinState`]: `32 B` `Pod` fixed record -> `36 B/bin` in [`Pool::bins`]
//!   (uncached `price_q64`, `4.0x` denser than Meteora's `144 B/bin`).
//! - [`Pool`]: `226 B` min (`16 B` header + `206 B` fixed prefix = `222 B`
//!   RPC `dataSlice` prefix + `4 B` map length, `0 B` variable directory).
//! - [`Position`]: `85 B` min (`16 B` header + `65 B` fixed prefix + `4 B`
//!   map length, `20 B/bin` in [`Position::shares`], no 70-bin cap).

use blubber::{Map, WireAddress};

/// Signed bin identifier (`i32` ascending `FixedKey`, 4 bytes).
///
/// Bin `0` sits at price `1.0` (`ONE_Q64`); positive IDs hold higher Y-per-X
/// prices and negative IDs hold lower Y-per-X prices.
#[blubber::newtype(verus)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BinId(pub i32);

/// Per-bin reserves and LP share supply (`32 B` `Pod` fixed record).
///
/// `price_q64` is intentionally uncached and derived on demand from
/// `(pool.bin_step_bps, bin_id)` to keep each bin entry to `36 B`.
#[blubber::record(fixed, verus)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BinState {
    pub reserve_x: u64,
    pub reserve_y: u64,
    pub total_shares: u128,
}

/// Single-PDA sparse dynamic bin AMM pool.
///
/// PDA seeds: `[b"pool", authority, token_x_mint, token_y_mint, &bin_step_bps.to_le_bytes()]`.
/// Fixed prefix (`16 B` header + `206 B` fixed fields = `222 B`) can be streamed
/// via RPC `dataSlice(0, 222)` without downloading the variable `bins` map.
#[blubber::account(verus)]
pub struct Pool {
    pub authority: WireAddress,
    pub token_x_mint: WireAddress,
    pub token_y_mint: WireAddress,
    pub vault_x: WireAddress,
    pub vault_y: WireAddress,
    pub bump: u8,
    pub vault_x_bump: u8,
    pub vault_y_bump: u8,
    pub paused: bool,
    pub bin_step_bps: u16,
    pub base_fee_bps: u16,
    pub protocol_share_bps: u16,
    pub active_id: BinId,
    pub protocol_fee_x: u64,
    pub protocol_fee_y: u64,
    pub total_reserve_x: u64,
    pub total_reserve_y: u64,
    /// Sparse sorted map of all active non-empty bins (`36 B/bin`, `0 B` dir).
    pub bins: Map<BinId, BinState>,
}

/// Per-owner dynamic LP position across an unbounded number of sparse bins.
///
/// PDA seeds: `[b"position", pool, owner]`.
#[blubber::account(verus)]
pub struct Position {
    pub pool: WireAddress,
    pub owner: WireAddress,
    pub bump: u8,
    /// Sparse sorted map of `BinId -> LP shares` (`20 B/bin`, `0 B` dir).
    pub shares: Map<BinId, u128>,
}
