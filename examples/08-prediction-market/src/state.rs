//! Account and record schemas for the multi-outcome categorical prediction market.
//!
//! Layout highlights:
//! - `Market` keeps its `169 B` fixed prefix (`197 B` with header + var directory)
//!   immediately followed by `reserves: List<u64>`, so a single RPC `dataSlice(0, 197 + 4 + 8*N)`
//!   reads all `N = 100` live outcome odds in `1,001 B` (< 1 KiB).
//! - `resolution: ResolutionState` sits last in the variable tail so in-place
//!   `UpdateEvidence` edits shift `0 B` of sibling data.
//! - `UserPortfolio` stores every market position for a wallet in a single global PDA
//!   (`seeds = [b"portfolio", owner]`) using sparse `(base_shares, deltas)` NegRisk
//!   accounting (`deltas.len() < outcome_count` always) bound to `(created_slot, close_ts)`
//!   so closed-market PDA re-creation can never honor stale shares from a prior incarnation.

use blubber::{Address, FixedOption, List, Map, Str};

/// Lifecycle state of a prediction market's optimistic / arbiter resolution.
#[blubber::record]
#[repr(u8)]
pub enum ResolutionState {
    /// Active trading before resolution is proposed.
    Open = 0,
    /// An outcome (or `None` for `Invalid`) has been proposed with a posted bond.
    Proposed {
        /// Proposed winning outcome index, or `None` to propose `Invalid`.
        outcome: FixedOption<u8>,
        /// Wallet that posted the proposal bond and may update `evidence_uri`.
        proposer: Address,
        /// Unix timestamp when the proposal was submitted.
        proposed_ts: i64,
        /// Off-chain evidence URI (updatable in place via `UpdateEvidence`).
        evidence_uri: Str,
    } = 1,
    /// The proposal was challenged within the liveness window; awaiting arbiter ruling.
    Disputed {
        /// Original proposed outcome (compared against arbiter ruling for bond payout).
        proposed_outcome: FixedOption<u8>,
        /// Original proposer wallet.
        proposer: Address,
        /// Disputer wallet that posted the matching counter-bond.
        disputer: Address,
        /// Unix timestamp of the original proposal.
        proposed_ts: i64,
        /// Human-readable dispute justification or evidence URI.
        dispute_reason: Str,
    } = 2,
    /// Market settled with a single winning outcome (`1` collateral per winning share).
    Resolved {
        /// Winning outcome index (`0 <= winner < outcome_count`).
        winner: u8,
    } = 3,
    /// Market settled as invalid (`1 / outcome_count` collateral per share across all outcomes).
    Invalid = 4,
}

/// Canonical multi-outcome prediction market PDA
/// (`seeds = [b"market", authority, market_id.to_le_bytes()]`).
#[blubber::account]
pub struct Market {
    /// Market creator, initial liquidity provider, and fee/dust recipient.
    pub authority: Address,
    /// Designated dispute arbiter authorized to settle `Disputed` markets.
    pub arbiter: Address,
    /// SPL Token collateral mint (for example USDC).
    pub collateral_mint: Address,
    /// Per-authority unique market identifier.
    pub market_id: u64,
    /// Unix timestamp after which trading closes and proposals may be submitted.
    pub close_ts: i64,
    /// Optimistic challenge window in seconds after a proposal is posted.
    pub liveness_secs: u32,
    /// Trading fee in basis points (`0..=1_000`).
    pub fee_bps: u16,
    /// Number of categorical outcomes (`2..=128` once seeded).
    pub outcome_count: u8,
    /// Canonical PDA bump for this `Market` account.
    pub bump: u8,
    /// Whether the LP has already withdrawn `lp_claimable + accrued_fees`.
    pub lp_withdrawn: bool,
    /// Required collateral bond (`>= 1`) for `ProposeOutcome` and `DisputeOutcome`.
    pub bond_amount: u64,
    /// Total outstanding complete sets minted across pool reserves and user portfolios.
    pub total_sets: u64,
    /// Cumulative protocol/LP trading fees held in the vault.
    pub accrued_fees: u64,
    /// Snapshotted collateral owed to the LP upon settlement.
    pub lp_claimable: u64,
    /// Remaining unredeemed user winning shares (`Resolved`) or total user shares (`Invalid`).
    pub outstanding_claims: u64,
    /// Creation slot binding positions to this specific PDA incarnation.
    pub created_slot: u64,
    /// Hot AMM outcome reserves (placed FIRST for `< 1 KiB` `dataSlice` odds streaming at `N = 100`).
    pub reserves: List<u64>,
    /// Market question text.
    pub question: Str,
    /// Human-readable label for each outcome (`outcome_labels.len() == outcome_count`).
    pub outcome_labels: List<Str>,
    /// Resolution state machine (placed LAST so `UpdateEvidence` shifts `0 B`).
    pub resolution: ResolutionState,
}

/// Sparse algebraic NegRisk position inside `UserPortfolio.markets`.
///
/// Effective balance of outcome `k` is `base_shares + deltas.get(k).unwrap_or(0)`.
/// Maintains the strict canonical invariant `deltas.len() < outcome_count`, never
/// stores zero deltas, and binds to `(created_slot, close_ts)` of the `Market`
/// incarnation it was opened in.
#[blubber::record]
pub struct MarketPosition {
    /// `Market.created_slot` snapshot preventing cross-incarnation replay after PDA close.
    pub created_slot: u64,
    /// `Market.close_ts` snapshot binding this position to its exact market incarnation.
    pub close_ts: i64,
    /// Uniform share offset across all outcomes (`BuyNo` increments `base_shares` in `O(1)`).
    pub base_shares: u64,
    /// Sparse non-zero per-outcome signed offsets (`outcome_index -> delta`).
    pub deltas: Map<u8, i64>,
}

/// Global single-PDA portfolio per user across all prediction markets
/// (`seeds = [b"portfolio", owner]`).
#[blubber::account]
pub struct UserPortfolio {
    /// Wallet that owns this portfolio and signs trades, releases, redemptions, and closure.
    pub owner: Address,
    /// Canonical PDA bump for this `UserPortfolio` account.
    pub bump: u8,
    /// Active market positions keyed by `Market` PDA address.
    pub markets: Map<Address, MarketPosition>,
}
