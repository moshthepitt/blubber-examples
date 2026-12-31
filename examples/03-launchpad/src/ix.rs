//! Typed Wire Format v2 instruction payloads for `03-launchpad`.

use blubber::{Address, List, Str};

use crate::state::FeeShare;

/// Parameters for [`LaunchpadIx::InitGlobal`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct InitGlobalParams {
    pub fee_vault: Address,
    pub default_fee_bps: u16,
    pub initial_virtual_sol: u64,
    pub initial_virtual_tokens: u64,
    pub graduation_sol_threshold: u64,
    pub protocol_name: Str,
}

/// Parameters for [`LaunchpadIx::LaunchCurve`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct LaunchCurveParams {
    pub name: Str,
    pub symbol: Str,
    pub uri: Str,
    pub fee_splits: List<FeeShare>,
}

/// Valid graduation venue for [`LaunchpadIx::Graduate`].
#[blubber::record]
#[repr(u8)]
pub enum GraduateChoice {
    Raydium { pool: Address } = 0,
    CustomDex { label: Str, pool: Address } = 1,
}

/// Typed instruction enum for `03-launchpad` (`0..=5`).
#[blubber::record]
#[repr(u8)]
pub enum LaunchpadIx {
    InitGlobal(InitGlobalParams) = 0,
    LaunchCurve(LaunchCurveParams) = 1,
    SetPresaleCap { buyer: Address, max_sol: u64 } = 2,
    Buy { sol_in: u64, min_tokens_out: u64 } = 3,
    UpdateMetadata { uri: Str, tag: Option<Str> } = 4,
    Graduate(GraduateChoice) = 5,
}
