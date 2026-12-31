//! Typed Wire Format v2 instruction payloads for `10-sparse-clmm`.

use blubber::List;

use crate::state::BinId;

/// Per-bin deposit entry for [`ClmmIx::AddLiquidity`] (`20 B` fixed).
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AddBinEntry {
    pub bin_id: BinId,
    pub amount_x: u64,
    pub amount_y: u64,
}

/// Per-bin burn entry for [`ClmmIx::RemoveLiquidity`] (`20 B` fixed).
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RemoveBinEntry {
    pub bin_id: BinId,
    pub burn_shares: u128,
}

/// Typed instruction enum for `10-sparse-clmm` (`0..=8`).
#[blubber::record]
#[repr(u8)]
pub enum ClmmIx {
    InitializePool {
        bin_step_bps: u16,
        base_fee_bps: u16,
        protocol_share_bps: u16,
        active_id: BinId,
    } = 0,
    OpenPosition = 1,
    AddLiquidity {
        entries: List<AddBinEntry>,
    } = 2,
    RemoveLiquidity {
        min_out_x: u64,
        min_out_y: u64,
        entries: List<RemoveBinEntry>,
    } = 3,
    ClosePosition = 4,
    Swap {
        x_for_y: bool,
        amount_in: u64,
        min_amount_out: u64,
    } = 5,
    SetPaused {
        paused: bool,
    } = 6,
    CollectProtocolFees = 7,
    ClosePool = 8,
}
