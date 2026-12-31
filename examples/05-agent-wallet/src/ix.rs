//! Typed Wire Format v2 instruction payloads for `05-agent-wallet`.

use blubber::{Address, FixedOption, List, Str};

/// Per-mint spend window limit inside [`RegisterSessionParams`] (`56 B` fixed).
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpendLimitEntry {
    pub mint: Address,
    pub per_tx_cap: u64,
    pub window_cap: u64,
    pub window_secs: i64,
}

/// Parameters for [`WalletIx::RegisterSession`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct RegisterSessionParams {
    pub agent: Address,
    pub expires_at: FixedOption<i64>,
    pub active: bool,
    pub label: Str,
    pub allowed_programs: List<Address>,
    pub mint_limits: List<SpendLimitEntry>,
}

/// Parameters for [`WalletIx::ProposeEscalation`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct ProposeEscalationParams {
    pub mint: Address,
    pub destination: Address,
    pub amount: u64,
    pub expires_at: i64,
    pub memo: Str,
    pub calldata: List<u8>,
}

/// Typed instruction enum for `05-agent-wallet` (`0..=11`).
#[blubber::record]
#[repr(u8)]
pub enum WalletIx {
    InitWallet {
        salt: u64,
        threshold: u8,
        guardians: List<Address>,
    } = 0,
    RegisterSession(RegisterSessionParams) = 1,
    RevokeSession {
        agent: Address,
    } = 2,
    AgentSpend {
        mint: Address,
        amount: u64,
    } = 3,
    ProposeEscalation(ProposeEscalationParams) = 4,
    ApproveEscalation {
        proposal_id: u64,
    } = 5,
    ExecuteEscalation {
        proposal_id: u64,
    } = 6,
    UpdateGuardians {
        new_threshold: u8,
        guardians: List<Address>,
    } = 7,
    PruneProposals = 8,
    SetPaused {
        paused: bool,
    } = 9,
    CloseWallet = 10,
    RejectEscalation {
        proposal_id: u64,
    } = 11,
}
