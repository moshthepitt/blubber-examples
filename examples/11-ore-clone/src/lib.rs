//! Faithful ORE v4 (`ore-api 3.9+`) protocol clone built with Pinocchio and Blubber (`0.8.1`).
//!
//! Architecture (`#![no_std]`, `#![forbid(unsafe_code)]`, zero heap):
//! - [`Protocol`] (`[b"protocol"]`, constant `890 B`): global config, SHA-256 commit-reveal,
//!   unsigned Q80.48 accumulators, solvency ledgers, and 25-tile `List<SquareSlot>`.
//! - [`RoundArchive`] (`[b"archive"]`): single rolling `Map<RoundId, RoundResult>` replacing
//!   hundreds of per-round PDAs.
//! - [`MinerAccount`] (`[b"miner", authority]`, `142 B` idle): unified mining, optional
//!   automation (`1 B` when `None`), staking, and multi-round `pending_bets: Map<BetKey, SquareBet>`.
//! - `SolVault` (`[b"sol_vault"]`, `0 B` System PDA) + `OreVault` (canonical SPL Token ATA).

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod entropy;
mod instructions;
pub mod ix;
pub mod logic;
pub mod state;
use instructions::*;

pub use ix::{
    AutomationParams, AutomationParamsInit, AutomationParamsRef, ClaimOreMode, DeployMode,
    DeployModeInit, DeployModeRef, InitializeParams, InitializeParamsInit, InitializeParamsRef,
    OreIx, OreIxInit, OreIxRef, ResetParams, ResetParamsInit, ResetParamsRef, StakeAction,
};
pub use state::{
    AutomationConfig, AutomationStrategy, BetKey, MinerAccount, MinerAccountInit, MinerAccountMut,
    MinerAccountRef, Protocol, ProtocolInit, ProtocolMut, ProtocolRef, RoundArchive,
    RoundArchiveInit, RoundArchiveMut, RoundArchiveRef, RoundId, RoundResult, SquareBet,
    SquareSlot, FLAG_FALLBACK_ENTROPY, FLAG_MOTHERLODE, FLAG_SOLO,
};

pub(crate) use blubber::guard::{
    decode_ix, require_authority, require_canonical_pda, require_distinct, require_pda,
    require_program, require_signer,
};
pub(crate) use blubber::pinocchio::{self, Handle, Payer};
pub(crate) use blubber::pinocchio_sdk::{
    address::address_eq,
    cpi::{Seed, Signer},
    error::ProgramError,
    sysvars::{clock::Clock, rent::Rent, Sysvar},
    AccountView, Address, ProgramResult,
};
pub(crate) use blubber::{ErrorKind, Fixed};
pub(crate) use pinocchio_associated_token_account::instructions::CreateIdempotent;
pub(crate) use pinocchio_system::instructions::Transfer as SystemTransfer;
pub(crate) use pinocchio_token::instructions::{
    Burn as SplBurn, MintTo as SplMintTo, Transfer as SplTransfer,
};

pub(crate) use logic::{
    OreLogicError, SolLedger, ALL_SQUARES_MASK, MAX_ARCHIVE_RETENTION, MAX_CHECKPOINT_BATCH,
    MAX_PENDING_BETS, MIN_DEPLOY_SOL, MOTHERLODE_ODDS, NUM_SQUARES, TOKEN_DECIMALS,
};

/// PDA seed for [`Protocol`] singleton.
pub const PROTOCOL_SEED: &[u8] = b"protocol";
/// PDA seed for [`RoundArchive`] singleton.
pub const ARCHIVE_SEED: &[u8] = b"archive";
/// PDA seed for the isolated `0 B` System-owned SOL vault.
pub const SOL_VAULT_SEED: &[u8] = b"sol_vault";
/// PDA seed prefix for [`MinerAccount`] (`[MINER_SEED, authority]`).
pub const MINER_SEED: &[u8] = b"miner";

/// Wire size of one `Map<BetKey, SquareBet>` entry (`8 + 24 = 32 B`).
pub(crate) const BET_ENTRY_BYTES: u32 = BetKey::SIZE + SquareBet::SIZE;

blubber::entrypoint!(process_instruction, 12);

/// Program custom error codes (`0xC001..`, disjoint from Blubber's `0xB101..=0xB126`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OreError {
    InvalidConfig = 0xC001,
    ZeroAmount = 0xC002,
    InvalidSquareMask = 0xC003,
    DuplicateSquare = 0xC004,
    RoundEnded = 0xC005,
    RoundNotEnded = 0xC006,
    InvalidEntropyReveal = 0xC007,
    GracePeriodNotElapsed = 0xC008,
    MaxPendingBetsExceeded = 0xC009,
    AutomationNotConfigured = 0xC00A,
    InsufficientAutomationBalance = 0xC00B,
    InsufficientBalance = 0xC00C,
    MinerNotEmpty = 0xC00D,
    ExceedsVaultedSol = 0xC00E,
    NoSettledBets = 0xC010,
    InvalidMint = 0xC011,
}

impl From<OreError> for ProgramError {
    fn from(err: OreError) -> Self {
        ProgramError::Custom(err as u32)
    }
}

pub(crate) fn map_logic_err(err: OreLogicError) -> ProgramError {
    match err {
        OreLogicError::ZeroAmount => OreError::ZeroAmount.into(),
        OreLogicError::InvalidConfig => OreError::InvalidConfig.into(),
        OreLogicError::InsufficientBalance => OreError::InsufficientBalance.into(),
        OreLogicError::ExceedsVaultedSol => OreError::ExceedsVaultedSol.into(),
        OreLogicError::Overflow => blubber::Error::from(ErrorKind::ArithmeticOverflow).into(),
    }
}

/// Entrypoint handling 11 instructions (`0..=10`):
/// - `0`: `Initialize`
/// - `1`: `CreateMiner`
/// - `2`: `Deploy` (`Manual | Automated`)
/// - `3`: `ConfigureAutomation`
/// - `4`: `Reset` (commit-reveal or permissionless grace-timeout fallback)
/// - `5`: `Checkpoint` (permissionless, up to 32 settled bets)
/// - `6`: `ClaimSol` (`amount == 0` claims full `rewards_sol`)
/// - `7`: `ClaimOre` (10% refining tax, subtract-before-divide)
/// - `8`: `ManageStake` (`Deposit | Withdraw | ClaimYield`)
/// - `9`: `Bury` (admin buyback-and-bury 90/10 + optional admin fee sweep)
/// - `10`: `CloseMiner`
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    match decode_ix::<OreIx>(data)? {
        OreIxRef::Initialize(params) => ix_initialize(program_id, accounts, params),
        OreIxRef::CreateMiner => ix_create_miner(program_id, accounts),
        OreIxRef::Deploy(mode) => ix_deploy(program_id, accounts, mode),
        OreIxRef::ConfigureAutomation { config } => {
            ix_configure_automation(program_id, accounts, config)
        }
        OreIxRef::Reset(params) => ix_reset(program_id, accounts, params),
        OreIxRef::Checkpoint { max_bets } => ix_checkpoint(program_id, accounts, max_bets),
        OreIxRef::ClaimSol { amount } => ix_claim_sol(program_id, accounts, amount),
        OreIxRef::ClaimOre { mode } => ix_claim_ore(program_id, accounts, mode),
        OreIxRef::ManageStake { action, amount } => {
            ix_manage_stake(program_id, accounts, action, amount)
        }
        OreIxRef::Bury {
            sol_spent,
            ore_bought,
            sweep_admin_fees,
        } => ix_bury(
            program_id,
            accounts,
            sol_spent,
            ore_bought,
            sweep_admin_fees,
        ),
        OreIxRef::CloseMiner => ix_close_miner(program_id, accounts),
    }
}

// ---------------------------------------------------------------------------
// Shared PDA / SPL / ledger helpers
// ---------------------------------------------------------------------------

#[inline(always)]
pub(crate) fn read_ledger_mut(p: &mut ProtocolMut<'_>) -> SolLedger {
    SolLedger {
        round_total_sol: p.round_total_sol(),
        total_claimable_sol: p.total_claimable_sol(),
        vaulted_sol: p.vaulted_sol(),
        total_automation_sol: p.total_automation_sol(),
        admin_fees_sol: p.admin_fees_sol(),
    }
}

#[inline(always)]
pub(crate) fn write_ledger(p: &mut ProtocolMut<'_>, l: SolLedger) {
    p.set_round_total_sol(l.round_total_sol);
    p.set_total_claimable_sol(l.total_claimable_sol);
    p.set_vaulted_sol(l.vaulted_sol);
    p.set_total_automation_sol(l.total_automation_sol);
    p.set_admin_fees_sol(l.admin_fees_sol);
}

#[inline(always)]
pub(crate) fn verify_protocol_pda(
    p: &ProtocolRef<'_>,
    protocol_addr: &Address,
    program_id: &Address,
) -> ProgramResult {
    require_pda(protocol_addr, program_id, &[PROTOCOL_SEED], p.bump())
}

#[inline(always)]
pub(crate) fn verify_sol_vault_pda(
    sol_vault_bump: u8,
    sol_vault: &AccountView,
    program_id: &Address,
) -> ProgramResult {
    require_pda(
        sol_vault.address(),
        program_id,
        &[SOL_VAULT_SEED],
        sol_vault_bump,
    )
}

#[inline(always)]
pub(crate) fn verify_archive_pda(
    a: &RoundArchiveRef<'_>,
    archive_addr: &Address,
    protocol_addr: &Address,
    program_id: &Address,
) -> ProgramResult {
    require_authority(a.protocol(), protocol_addr)?;
    require_pda(archive_addr, program_id, &[ARCHIVE_SEED], a.bump())
}

#[inline(always)]
pub(crate) fn verify_miner_pda(
    m: &MinerAccountRef<'_>,
    miner_addr: &Address,
    program_id: &Address,
) -> ProgramResult {
    let auth = m.authority();
    require_pda(
        miner_addr,
        program_id,
        &[MINER_SEED, auth.as_ref()],
        m.bump(),
    )
}

/// Validate a classic SPL Token account via `pinocchio_token::state::Account`.
#[inline(never)]
pub(crate) fn require_spl_token_account(
    account: &AccountView,
    expected_mint: &Address,
    expected_owner: &Address,
    reject_authorities: bool,
) -> Result<u64, ProgramError> {
    if !account.owned_by(&pinocchio_token::ID) {
        return Err(ProgramError::IllegalOwner);
    }
    let state = pinocchio_token::state::Account::from_account_view(account)?;
    if state.state() != Ok(pinocchio_token::state::AccountState::Initialized)
        || !address_eq(state.mint(), expected_mint)
        || !address_eq(state.owner(), expected_owner)
    {
        return Err(ProgramError::InvalidAccountData);
    }
    if reject_authorities && (state.has_delegate() || state.has_close_authority()) {
        return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
    }
    Ok(state.amount())
}

/// Validate a fresh classic SPL Token mint (82 B): initialized, `decimals == 11`,
/// `supply == 0`, no freeze authority, and `mint_authority == Some(expected_authority)`.
#[inline(never)]
pub(crate) fn require_ore_mint(mint: &AccountView, expected_authority: &Address) -> ProgramResult {
    let state = pinocchio_token::state::Mint::from_account_view(mint)?;
    if !state.is_initialized()
        || state.decimals() != TOKEN_DECIMALS
        || state.supply() != 0
        || state.has_freeze_authority()
        || state.mint_authority() != Some(expected_authority)
    {
        return Err(OreError::InvalidMint.into());
    }
    Ok(())
}

/// Validate the canonical protocol ORE vault ATA (owner = `Protocol`, initialized,
/// unfrozen, no delegate or close authority) in a single borrow.
#[inline(never)]
pub(crate) fn require_ore_vault(
    ore_vault: &AccountView,
    expected_vault: &Address,
    expected_mint: &Address,
    protocol_addr: &Address,
) -> Result<u64, ProgramError> {
    require_authority(*expected_vault, ore_vault.address())?;
    require_spl_token_account(ore_vault, expected_mint, protocol_addr, true)
}

/// Shared validator for `ClaimOre` (`stake_mode = false`) and `ManageStake` (`stake_mode = true`).
/// Opens an authenticated `Handle<'a, Protocol>` and returns
/// `(protocol_h, protocol_bump, ore_vault_balance, global_q48_factor, authority_addr)`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_miner_ore_context<'a>(
    program_id: &'a Address,
    protocol: &'a mut AccountView,
    ore_vault: &AccountView,
    miner: &AccountView,
    authority: &AccountView,
    miner_ore_ata: &AccountView,
    token_program: &AccountView,
    stake_mode: bool,
) -> Result<(Handle<'a, Protocol>, u8, u64, u128, Address), ProgramError> {
    let authority_addr = *require_signer(authority)?;
    let protocol_addr = *protocol.address();
    require_distinct(&[
        &protocol_addr,
        ore_vault.address(),
        miner.address(),
        miner_ore_ata.address(),
    ])?;
    require_program(token_program, &pinocchio_token::ID)?;

    let protocol_h = pinocchio::open::<Protocol>(protocol, program_id, |p| {
        verify_protocol_pda(&p, &protocol_addr, program_id)
    })?;

    let (bump, ore_mint, ore_vault_expected, global_factor) = protocol_h.read(|p| {
        let factor = if stake_mode {
            p.stake_yield_factor()
        } else {
            p.refined_ore_factor()
        };
        Ok((p.bump(), p.ore_mint(), p.ore_vault(), factor))
    })?;

    let vault_bal = require_ore_vault(ore_vault, &ore_vault_expected, &ore_mint, &protocol_addr)?;
    let _ = require_spl_token_account(miner_ore_ata, &ore_mint, &authority_addr, false)?;
    Ok((protocol_h, bump, vault_bal, global_factor, authority_addr))
}

#[inline(never)]
pub(crate) fn transfer_sol_from_vault(
    sol_vault: &AccountView,
    to: &AccountView,
    lamports: u64,
    sol_vault_bump: u8,
) -> ProgramResult {
    if lamports == 0 {
        return Ok(());
    }
    let bump_slice = [sol_vault_bump];
    let seeds = [Seed::from(SOL_VAULT_SEED), Seed::from(&bump_slice)];
    let signer = Signer::from(&seeds);
    SystemTransfer {
        from: sol_vault,
        to,
        lamports,
    }
    .invoke_signed(&[signer])
}

#[inline(never)]
pub(crate) fn transfer_ore_from_vault_locked(
    protocol_h: &mut Handle<'_, Protocol>,
    miner_h: &mut Handle<'_, MinerAccount>,
    bump: u8,
    ore_vault: &AccountView,
    dst_ata: &AccountView,
    amount: u64,
) -> ProgramResult {
    let bump_slice = [bump];
    let seeds = [Seed::from(PROTOCOL_SEED), Seed::from(&bump_slice)];
    let signers = [Signer::from(&seeds)];
    pinocchio::cpi_locked((protocol_h, miner_h), |[protocol_view, _miner_view]| {
        SplTransfer::new(ore_vault, dst_ata, protocol_view, amount).invoke_signed(&signers)
    })
}
