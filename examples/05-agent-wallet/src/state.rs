//! Account and 3-level nested schemas for the single-PDA AI-agent smart account.
//!
//! Demonstrates 3-level nesting in a single Blubber account:
//! `AgentWallet` -> `sessions: FlatMap<Address, AgentSession>` -> `AgentSession` ->
//! `mint_limits: FlatMap<Address, SpendWindow>` + `allowed_programs: FlatSet<Address>` + `label: Str`,
//! alongside `guardians: FlatSet<Address>` and `escalations: FlatMap<u64, Proposal>`.
//!
//! `xtask` exports compiled `EXPORT` metadata via `blubber::export_schema_json`
//! and passes that JSON to `blubber-codegen` to generate `ts/schema.ts`.

use blubber::{Address, FixedOption, FlatList, FlatMap, FlatSet, Str};

/// Per-mint rolling-window spend policy stored inside `AgentSession.mint_limits`.
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpendWindow {
    /// Maximum token base units allowed in a single transaction.
    pub per_tx_cap: u64,
    /// Maximum cumulative token base units allowed within `window_secs`.
    pub window_cap: u64,
    /// Rolling window duration in seconds (strictly positive).
    pub window_secs: i64,
    /// Unix timestamp when the active spend window started (`0` before first spend).
    pub window_start: i64,
    /// Cumulative token base units spent during the active window.
    pub window_spent: u64,
}

/// Fixed-size agent session status (`#[blubber::record(fixed, padded)]`).
#[blubber::record(fixed, padded)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SessionStatus {
    /// Agent key may spend within its configured policy limits.
    Active = 0,
    /// Agent key is suspended and cannot spend until re-activated.
    Suspended { suspended_at: i64 } = 1,
}

/// Fixed-size escalation proposal lifecycle status (`#[blubber::record(fixed, padded)]`).
#[blubber::record(fixed, padded)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ProposalStatus {
    /// Awaiting guardian quorum approvals and execution.
    Pending = 0,
    /// Executed on-chain at the recorded Unix timestamp.
    Executed { executed_at: i64 } = 1,
    /// Rejected or cancelled at the recorded Unix timestamp.
    Rejected { rejected_at: i64 } = 2,
}

/// Delegated AI-agent session policy stored inside `AgentWallet.sessions`.
#[blubber::record]
pub struct AgentSession {
    /// Optional Unix expiry timestamp (always 9 bytes, zeroed when `None`).
    pub expires_at: FixedOption<i64>,
    /// Active or suspended session status.
    pub status: SessionStatus,
    /// Human-readable agent label (for example `"dca-bot-v2"`).
    pub label: Str,
    /// Sorted unique set of allowlisted target program IDs this session may invoke.
    pub allowed_programs: FlatSet<Address>,
    /// Per-mint rolling spend limits (`mint -> SpendWindow`).
    pub mint_limits: FlatMap<Address, SpendWindow>,
}

/// Guardian-approved escalation proposal stored inside `AgentWallet.escalations`.
#[blubber::record]
pub struct Proposal {
    /// Signer (owner, guardian, or active agent) that created the proposal.
    pub proposer: Address,
    /// `guardian_epoch` snapshot at creation; guardian rotation invalidates older epochs.
    pub epoch: u32,
    /// Unix timestamp after which this proposal can no longer be approved or executed.
    pub expires_at: i64,
    /// Token base units requested for transfer.
    pub amount: u64,
    /// SPL Token mint address.
    pub mint: Address,
    /// Destination SPL Token account address.
    pub destination: Address,
    /// Current lifecycle status.
    pub status: ProposalStatus,
    /// Human-readable audit memo explaining the escalation.
    pub memo: Str,
    /// Sorted unique set of guardian addresses that have approved this proposal.
    pub approvals: FlatSet<Address>,
    /// Opaque off-chain / CPI audit calldata bytes.
    pub calldata: FlatList<u8>,
}

/// Single-PDA AI-agent smart account and guardian multisig
/// (`seeds = [b"agent_wallet", owner, salt.to_le_bytes()]`).
#[blubber::account]
pub struct AgentWallet {
    /// Primary owner allowed to manage sessions, rotate guardians, unpause, and close.
    pub owner: Address,
    /// Per-owner salt allowing multiple isolated wallets per owner.
    pub salt: u64,
    /// Canonical PDA bump for this `AgentWallet` (also its SPL Token vault authority).
    pub vault_bump: u8,
    /// Guardian quorum threshold (`1 <= threshold <= guardians.len()`).
    pub threshold: u8,
    /// Monotonic guardian-set epoch; incremented on every `UpdateGuardians`.
    pub guardian_epoch: u32,
    /// Next escalation proposal ID to assign (starts at `1`).
    pub next_proposal_id: u64,
    /// Emergency pause switch (usable in RPC `memcmp` filters via `where:`).
    pub paused: bool,
    /// Fixed-prefix count of registered sessions (readable via RPC `dataSlice`).
    pub active_sessions: u32,
    /// Fixed-prefix count of stored escalations (readable via RPC `dataSlice`).
    pub active_escalations: u32,
    /// Sorted unique set of guardian signer addresses (0-byte values).
    pub guardians: FlatSet<Address>,
    /// Delegated AI-agent sessions keyed by agent signing public key.
    pub sessions: FlatMap<Address, AgentSession>,
    /// Escalation proposals keyed by monotonically increasing `proposal_id`.
    pub escalations: FlatMap<u64, Proposal>,
}
