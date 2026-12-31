//! Typed Wire Format v2 instruction payloads for `11-ore-clone`.

use blubber::Address;

use crate::state::AutomationStrategy;

/// Parameters for [`OreIx::Initialize`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct InitializeParams {
    pub fee_recipient: Address,
    pub entropy_authority: Address,
    pub round_duration_slots: u64,
    pub entropy_grace_slots: u64,
    pub archive_retention: u32,
    pub solo_mask: u32,
    pub entropy_commit: [u8; 32],
}

/// Deploy execution mode for [`OreIx::Deploy`].
#[blubber::record]
#[repr(u8)]
pub enum DeployMode {
    Manual {
        amount_per_square: u64,
        square_mask: u32,
    } = 0,
    Automated = 1,
}

/// Parameters for enabling/updating automation in [`OreIx::ConfigureAutomation`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct AutomationParams {
    pub executor: Address,
    pub amount_per_square: u64,
    pub fee_per_deploy: u64,
    pub mask: u32,
    pub strategy: AutomationStrategy,
    pub reload: bool,
    pub deposit_sol: u64,
    pub withdraw_sol: u64,
}

/// Parameters for [`OreIx::Reset`] (`24 B` Ref on SBF).
#[blubber::record]
pub struct ResetParams {
    pub use_fallback: bool,
    pub reveal_seed: [u8; 32],
    pub next_commit: [u8; 32],
}

/// Claim mode for [`OreIx::ClaimOre`] (`1 B` fixed).
#[blubber::record(fixed)]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimOreMode {
    All = 0,
    RefinedOnly = 1,
    UnrefinedOnly = 2,
}

/// Staking action for [`OreIx::ManageStake`] (`1 B` fixed).
#[blubber::record(fixed)]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StakeAction {
    Deposit = 0,
    Withdraw = 1,
    ClaimYield = 2,
}

/// Typed instruction enum for `11-ore-clone` (`0..=10`).
#[blubber::record]
#[repr(u8)]
pub enum OreIx {
    Initialize(InitializeParams) = 0,
    CreateMiner = 1,
    Deploy(DeployMode) = 2,
    ConfigureAutomation {
        config: Option<AutomationParams>,
    } = 3,
    Reset(ResetParams) = 4,
    Checkpoint {
        max_bets: u8,
    } = 5,
    ClaimSol {
        amount: u64,
    } = 6,
    ClaimOre {
        mode: ClaimOreMode,
    } = 7,
    ManageStake {
        action: StakeAction,
        amount: u64,
    } = 8,
    Bury {
        sol_spent: u64,
        ore_bought: u64,
        sweep_admin_fees: bool,
    } = 9,
    CloseMiner = 10,
}
