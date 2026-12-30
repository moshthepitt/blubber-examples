//! On-chain account schemas for `11-ore-clone` (faithful ORE v4 on Blubber).
//!
//! Architecture: three program-owned PDAs plus isolated `SolVault` & `OreVault`:
//! - [`Protocol`] (`[b"protocol"]`, constant `890 B`, `dataSlice`-ready): global config,
//!   commit-reveal entropy, Q80.48 accumulators, solvency ledgers, and a sole-variable
//!   25-element `List<SquareSlot>` (`Pod` -> `O(1)` `cpi_locked`, `20 B` in-place edits).
//! - [`RoundArchive`] (`[b"archive"]`): single growable `Map<RoundId, RoundResult>` holding
//!   rolling settled rounds (`42 B/round`), replacing hundreds of per-round PDAs.
//! - [`MinerAccount`] (`[b"miner", authority]`, `142 B` idle): unified per-user mining,
//!   optional automation (`1 B` when `None`, `63 B` when `Some`), staking, and multi-round
//!   `pending_bets: Map<BetKey, SquareBet>` (`32 B/entry`).

use blubber::{Address, List, Map};

/// Monotonic round identifier (starts at `1`).
#[blubber::newtype]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoundId(pub u64);

/// Composite key `(round_id << 8) | square` for `MinerAccount.pending_bets`.
///
/// Sorts strictly ascending by `(round_id, square)` so the oldest settled bets
/// always sit at the front of the map for `O(1)`-scan batch checkpointing.
#[blubber::newtype]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BetKey(pub u64);

impl BetKey {
    /// Pack a `(round_id, square)` pair into a sortable `BetKey`.
    pub const fn new(round_id: u64, square: u8) -> Self {
        Self((round_id << 8) | (square as u64))
    }

    /// Extract the round identifier.
    pub const fn round_id(self) -> u64 {
        self.0 >> 8
    }

    /// Extract the 0..25 square index.
    pub const fn square(self) -> u8 {
        (self.0 & 0xFF) as u8
    }
}

/// Live state for one tile of the 5x5 grid (`20 B` `Pod`).
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SquareSlot {
    /// Net SOL lamports deployed on this square in the active round (after 1% admin fee).
    pub sol: u64,
    /// Cumulative time-weighted mass (`1.0x..2.0x` of `sol`) on this square.
    pub mass: u64,
    /// Number of distinct miner deployments on this square in the active round.
    pub miners: u32,
}

impl SquareSlot {
    /// Zeroed tile used to initialize and reset the 5x5 grid in one pass.
    pub const ZERO: Self = Self {
        sol: 0,
        mass: 0,
        miners: 0,
    };
}

/// Flag bit on [`RoundResult::flags`]: winning square is a Solo tile (winner takes base ORE).
pub const FLAG_SOLO: u8 = 1 << 0;
/// Flag bit on [`RoundResult::flags`]: 1-in-625 Motherlode jackpot triggered on this round.
pub const FLAG_MOTHERLODE: u8 = 1 << 1;
/// Flag bit on [`RoundResult::flags`]: settled via permissionless grace-timeout fallback entropy.
pub const FLAG_FALLBACK_ENTROPY: u8 = 1 << 2;

/// Settled outcome for one non-empty round inside [`RoundArchive`] (`34 B` `Pod`, `42 B/entry`).
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundResult {
    /// Winning square index (`0..25`).
    pub winning_square: u8,
    /// Bitfield of `FLAG_SOLO | FLAG_MOTHERLODE | FLAG_FALLBACK_ENTROPY`.
    pub flags: u8,
    /// Total mass deployed on `winning_square` (`0` if nobody bet on the winning tile).
    pub winning_mass: u64,
    /// Base ORE reward minted for the winning square (up to `1.0 ORE`).
    pub ore_reward: u64,
    /// Motherlode ORE won on this round (`0` if not triggered).
    pub motherlode_reward: u64,
    /// Random sample in `[0, winning_mass)` selecting the Solo winner interval.
    pub top_miner_sample: u64,
}

/// One pending square deployment stored in [`MinerAccount::pending_bets`] (`24 B` `Pod`, `32 B/entry`).
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SquareBet {
    /// Net SOL lamports deployed on this square (after 1% admin fee).
    pub deployed_sol: u64,
    /// Time-weighted mass earned by this deployment.
    pub mass: u64,
    /// Square's cumulative mass immediately BEFORE this deployment (defines `[c, c + mass)`).
    pub cumulative_mass: u64,
}

/// Strategy used by an automated executor when deploying on a miner's behalf (`1 B`).
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum AutomationStrategy {
    /// Deploy to the explicit 25-bit square bitmask in [`AutomationConfig::mask`].
    Preferred = 0,
    /// Deploy equally to all 25 tiles every round.
    AllSquares = 1,
    /// Deterministically sample `mask` (`1..=25`) distinct squares from round entropy.
    Random = 2,
}

/// Per-miner delegated automation config (`62 B` inside `Option<AutomationConfig>`, `1 B` when `None`).
#[blubber::record(fixed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutomationConfig {
    /// Authorized crank/bot signer permitted to trigger `Deploy(Automated)`.
    pub executor: Address,
    /// Escrowed SOL lamports held in `SolVault` dedicated to automated deploys & tips.
    pub balance: u64,
    /// Gross SOL lamports deployed per selected square.
    pub amount_per_square: u64,
    /// Tip lamports paid from `balance` to `executor` on each automated deploy.
    pub fee_per_deploy: u64,
    /// 25-bit square bitmask (`Preferred`) or square count `1..=25` (`Random`).
    pub mask: u32,
    /// Tile selection strategy.
    pub strategy: AutomationStrategy,
    /// When `true`, automatically sweeps `miner.rewards_sol` into `balance` on automated deploys.
    pub reload: bool,
}

/// Global protocol singleton PDA (`[b"protocol"]`, constant `890 B`, `dataSlice`-ready).
#[blubber::account]
pub struct Protocol {
    /// Protocol administrator (authorized to execute `Bury`).
    pub admin: Address,
    /// Recipient of swept 1% admin deploy fees.
    pub fee_recipient: Address,
    /// Authority submitting commit-reveal seeds on `Reset`.
    pub entropy_authority: Address,
    /// ORE SPL Token mint (`11` decimals, mint authority = `Protocol` PDA).
    pub ore_mint: Address,
    /// Canonical SPL Token ATA owned by `Protocol` PDA holding all protocol ORE.
    pub ore_vault: Address,
    /// Canonical PDA bump for `Protocol`.
    pub bump: u8,
    /// Canonical PDA bump for `SolVault` (`[b"sol_vault"]`).
    pub sol_vault_bump: u8,
    /// Active round identifier (starts at `1`).
    pub round_id: RoundId,
    /// Slot when the active round started.
    pub round_start_slot: u64,
    /// Slot at or after which `Reset` may settle the active round.
    pub round_end_slot: u64,
    /// Duration of each round in slots.
    pub round_duration_slots: u64,
    /// Grace slots after `round_end_slot` before permissionless fallback `Reset` unlocks.
    pub entropy_grace_slots: u64,
    /// Number of recent settled rounds retained in [`RoundArchive`].
    pub archive_retention: u32,
    /// 25-bit mask of Solo tiles (`1` = Solo, `0` = Split; typically 10 Solo / 15 Split).
    pub solo_mask: u32,
    /// Active SHA-256 hash commitment `SHA256(next_reveal_seed)`.
    pub entropy_commit: [u8; 32],
    /// Total net SOL deployed across all 25 squares in the active round.
    pub round_total_sol: u64,
    /// Accumulated ORE sitting in the 1-in-625 Motherlode jackpot pool.
    pub motherlode_ore: u64,
    /// Cumulative ORE minted (hard-capped at `5,000,000 ORE`).
    pub total_minted_ore: u64,
    /// Cumulative ORE burned via `Bury`.
    pub total_burned_ore: u64,
    /// Total checkpointed unrefined `rewards_ore` across all miners.
    pub total_unclaimed_ore: u64,
    /// Total refining-tax ORE pool accrued across miners.
    pub total_refined_ore: u64,
    /// Unsigned Q80.48 cumulative refining-tax-per-ORE accumulator.
    pub refined_ore_factor: u128,
    /// Total ORE currently staked across all miners.
    pub total_staked_ore: u64,
    /// Total unclaimed Buyback & Bury 10% staker yield pool.
    pub total_stake_yield_ore: u64,
    /// Unsigned Q80.48 cumulative stake-yield-per-ORE accumulator.
    pub stake_yield_factor: u128,
    /// Protocol-vaulted SOL from the 10% losing-square cut awaiting `Bury`.
    pub vaulted_sol: u64,
    /// SOL reserved in `SolVault` for miner winning/losing returns (`rewards_sol` + uncheckpointed).
    pub total_claimable_sol: u64,
    /// Total SOL escrowed across all miners' `automation.balance`.
    pub total_automation_sol: u64,
    /// Accrued 1% admin deploy fees held in `SolVault`.
    pub admin_fees_sol: u64,
    /// Active 5x5 grid (`25 x 20 B` `Pod` -> `O(1)` `cpi_locked`, `squares.fill(SquareSlot::ZERO)`).
    pub squares: List<SquareSlot>,
}

/// Rolling archive of settled rounds (`[b"archive"]`).
#[blubber::account]
pub struct RoundArchive {
    /// Owning [`Protocol`] PDA address.
    pub protocol: Address,
    /// Canonical PDA bump for `RoundArchive`.
    pub bump: u8,
    /// Sorted settled round history (`42 B/round`).
    pub rounds: Map<RoundId, RoundResult>,
}

/// Unified per-user mining, staking, automation, and multi-round bet account
/// (`[b"miner", authority]`, `142 B` idle).
#[blubber::account]
pub struct MinerAccount {
    /// Miner wallet authority.
    pub authority: Address,
    /// Canonical PDA bump for `MinerAccount`.
    pub bump: u8,
    /// Most recent round deployed to (used with `last_deployed_mask` for `O(1)` duplicate guard).
    pub last_deployed_round: RoundId,
    /// 25-bit mask of squares already deployed in `last_deployed_round`.
    pub last_deployed_mask: u32,
    /// Checkpointed SOL rewards ready for `ClaimSol` or automation auto-reload.
    pub rewards_sol: u64,
    /// Checkpointed unrefined ORE rewards (accrues `refined_ore`; 10% tax on claim).
    pub rewards_ore: u64,
    /// Settled refined ORE rewards (0% tax on claim).
    pub refined_ore: u64,
    /// Snapshot of `Protocol.refined_ore_factor` at last `rewards_ore` update.
    pub ore_rewards_factor: u128,
    /// Staked ORE balance earning 10% of `Bury` buybacks.
    pub staked_ore: u64,
    /// Settled staking yield ORE ready for `ManageStake::ClaimYield`.
    pub stake_yield_ore: u64,
    /// Snapshot of `Protocol.stake_yield_factor` at last `staked_ore` update.
    pub stake_yield_factor: u128,
    /// Optional delegated automation config (`1 B` when `None`, `63 B` when `Some`).
    pub automation: Option<AutomationConfig>,
    /// Uncheckpointed bets across arbitrary rounds (`32 B/entry`, sorted by `(round_id, square)`).
    pub pending_bets: Map<BetKey, SquareBet>,
}
