//! Single-PDA sparse dynamic bin AMM (`10-sparse-clmm`) built with Pinocchio
//! and Blubber (`#![forbid(unsafe_code)]`, `#![no_std]`, zero heap).
//!
//! Architecture:
//! - [`Pool`]: single PDA storing config, custody totals, and a sparse sorted
//!   `Map<BinId, BinState>` (`36 B/bin`, `0 B` variable directory, `222 B`
//!   fixed `dataSlice` prefix). Swaps teleport directly across arbitrary gaps
//!   of empty bins in 1 Pool PDA (7 accounts total).
//! - [`Position`]: per-owner PDA storing `Map<BinId, u128>` (`20 B/bin`, no
//!   70-bin cap) with live rent refunds on `RemoveLiquidity`.
//! - Every fixed-point pricing, exact-pull share accounting, and constant-sum
//!   swap rule delegates to [`logic`], verified directly by Verus (`--no-cheating`).

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{
    BinId, BinState, Pool, PoolInit, PoolMut, PoolRef, Position, PositionInit, PositionMut,
    PositionRef,
};

use blubber::collections::MapRef;
use blubber::guard::{
    check_spl_token_account, require_all_distinct, require_authority, require_canonical_pda,
    require_distinct, require_program, require_signer, require_signer_writable,
    require_system_program, IxCursor, SPL_TOKEN_ACCOUNT_LEN,
};
use blubber::pinocchio::{self, Grow, Payer, RefundPolicy, StateAuth};
use blubber::pinocchio_sdk::{
    address::address_eq,
    cpi::{Seed, Signer},
    error::ProgramError,
    sysvars::{rent::Rent, Sysvar},
    AccountView, Address, ProgramResult,
};
use blubber::{ErrorKind, Map};
use pinocchio_system::instructions::{CreateAccountAllowPrefund, Funding as SysFunding};
use pinocchio_token::instructions::{
    CloseAccount as SplCloseAccount, InitializeAccount3 as SplInitAccount3, Transfer as SplTransfer,
};

use logic::{
    BinSnapshot, LogicError, PoolTotals, SwapStep, MAX_ADD_BINS, MAX_REMOVE_BINS, MAX_SWAP_BINS,
};

pub const POOL_SEED: &[u8] = b"pool";
pub const VAULT_X_SEED: &[u8] = b"vault_x";
pub const VAULT_Y_SEED: &[u8] = b"vault_y";
pub const POSITION_SEED: &[u8] = b"position";

const SPL_MINT_LEN: usize = 82;

blubber::entrypoint!(process_instruction, 10);

/// Custom error codes for `10-sparse-clmm` (`0xA001..`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClmmError {
    Paused = 0xA001,
    SameMint = 0xA002,
    InvalidParams = 0xA003,
    InvalidBinId = 0xA004,
    PriceOutOfBounds = 0xA005,
    ZeroAmount = 0xA006,
    WrongSideDeposit = 0xA007,
    UnsortedBins = 0xA008,
    InvalidBatchSize = 0xA009,
    InsufficientLiquidity = 0xA00A,
    InsufficientShares = 0xA00B,
    SlippageExceeded = 0xA00C,
    PositionNotEmpty = 0xA00D,
    PoolNotEmpty = 0xA00E,
    FeesRemaining = 0xA00F,
    NoFeesToCollect = 0xA010,
    InvalidMint = 0xA011,
    Overflow = 0xA012,
}

impl From<ClmmError> for ProgramError {
    fn from(err: ClmmError) -> Self {
        ProgramError::Custom(err as u32)
    }
}

impl From<LogicError> for ProgramError {
    fn from(err: LogicError) -> Self {
        let code = match err {
            LogicError::InvalidParams => ClmmError::InvalidParams,
            LogicError::InvalidBinId => ClmmError::InvalidBinId,
            LogicError::PriceOutOfBounds => ClmmError::PriceOutOfBounds,
            LogicError::ZeroAmount => ClmmError::ZeroAmount,
            LogicError::WrongSideDeposit => ClmmError::WrongSideDeposit,
            LogicError::InsufficientLiquidity => ClmmError::InsufficientLiquidity,
            LogicError::InsufficientShares => ClmmError::InsufficientShares,
            LogicError::Overflow => ClmmError::Overflow,
        };
        code.into()
    }
}

#[inline(always)]
fn to_snapshot(b: BinState) -> BinSnapshot {
    BinSnapshot {
        reserve_x: b.reserve_x,
        reserve_y: b.reserve_y,
        total_shares: b.total_shares,
    }
}

#[inline(always)]
fn from_snapshot(b: BinSnapshot) -> BinState {
    BinState {
        reserve_x: b.reserve_x,
        reserve_y: b.reserve_y,
        total_shares: b.total_shares,
    }
}

#[derive(Clone, Copy)]
struct PoolSignerSeeds {
    authority: Address,
    token_x_mint: Address,
    token_y_mint: Address,
    bin_step_le: [u8; 2],
    bump: [u8; 1],
}

impl PoolSignerSeeds {
    fn from_ref(p: &PoolRef<'_>) -> Self {
        Self {
            authority: p.authority(),
            token_x_mint: p.token_x_mint(),
            token_y_mint: p.token_y_mint(),
            bin_step_le: p.bin_step_bps().to_le_bytes(),
            bump: [p.bump()],
        }
    }

    fn as_seeds(&self) -> [Seed<'_>; 6] {
        [
            Seed::from(POOL_SEED),
            Seed::from(self.authority.as_ref()),
            Seed::from(self.token_x_mint.as_ref()),
            Seed::from(self.token_y_mint.as_ref()),
            Seed::from(&self.bin_step_le),
            Seed::from(&self.bump),
        ]
    }
}

fn read_totals(p: &PoolRef<'_>) -> PoolTotals {
    PoolTotals {
        total_reserve_x: p.total_reserve_x(),
        total_reserve_y: p.total_reserve_y(),
        protocol_fee_x: p.protocol_fee_x(),
        protocol_fee_y: p.protocol_fee_y(),
    }
}

fn read_totals_mut(p: &mut PoolMut<'_>) -> PoolTotals {
    PoolTotals {
        total_reserve_x: p.total_reserve_x(),
        total_reserve_y: p.total_reserve_y(),
        protocol_fee_x: p.protocol_fee_x(),
        protocol_fee_y: p.protocol_fee_y(),
    }
}

fn write_totals(p: &mut PoolMut<'_>, t: PoolTotals) {
    p.set_total_reserve_x(t.total_reserve_x);
    p.set_total_reserve_y(t.total_reserve_y);
    p.set_protocol_fee_x(t.protocol_fee_x);
    p.set_protocol_fee_y(t.protocol_fee_y);
}

fn check_spl_mint(mint: &AccountView) -> ProgramResult {
    if !mint.owned_by(&pinocchio_token::ID) || mint.data_len() != SPL_MINT_LEN {
        return Err(ClmmError::InvalidMint.into());
    }
    let data = mint.try_borrow()?;
    if data[45] != 1 {
        return Err(ClmmError::InvalidMint.into());
    }
    Ok(())
}

fn check_pool_vaults(
    p: &PoolRef<'_>,
    pool_addr: &Address,
    vault_x: &AccountView,
    vault_y: &AccountView,
) -> Result<(u64, u64), ProgramError> {
    if !address_eq(&p.vault_x(), vault_x.address()) || !address_eq(&p.vault_y(), vault_y.address())
    {
        return Err(ProgramError::InvalidAccountData);
    }
    let bal_x = check_spl_token_account(
        vault_x,
        &pinocchio_token::ID,
        &p.token_x_mint(),
        Some(pool_addr),
    )?;
    let bal_y = check_spl_token_account(
        vault_y,
        &pinocchio_token::ID,
        &p.token_y_mint(),
        Some(pool_addr),
    )?;
    Ok((bal_x, bal_y))
}

#[inline(never)]
fn init_pda_vault(
    vault: &AccountView,
    mint: &AccountView,
    pool_addr: &Address,
    payer: &AccountView,
    seed_prefix: &[u8],
    bump: u8,
    rent_min: u64,
) -> ProgramResult {
    if !vault.owned_by(&pinocchio_system::ID) || !vault.is_data_empty() {
        return Err(ProgramError::AccountAlreadyInitialized);
    }
    let deficit = rent_min.saturating_sub(vault.lamports());
    let bump_arr = [bump];
    let seeds = [
        Seed::from(seed_prefix),
        Seed::from(pool_addr.as_ref()),
        Seed::from(&bump_arr),
    ];
    let funding = (deficit > 0).then_some(SysFunding {
        from: payer,
        lamports: deficit,
    });
    CreateAccountAllowPrefund {
        to: vault,
        owner: &pinocchio_token::ID,
        space: SPL_TOKEN_ACCOUNT_LEN as u64,
        funding,
    }
    .invoke_signed(&[Signer::from(&seeds)])?;
    SplInitAccount3::new(vault, mint, pool_addr).invoke()
}

#[inline(never)]
fn spl_transfer_user(
    from: &AccountView,
    to: &AccountView,
    authority: &AccountView,
    amount: u64,
) -> ProgramResult {
    if amount == 0 {
        return Ok(());
    }
    SplTransfer::new(from, to, authority, amount).invoke()
}

#[inline(never)]
fn spl_transfer_pool_signed(
    from: &AccountView,
    to: &AccountView,
    pool: &AccountView,
    seeds: &PoolSignerSeeds,
    amount: u64,
) -> ProgramResult {
    if amount == 0 {
        return Ok(());
    }
    let signer_seeds = seeds.as_seeds();
    SplTransfer::new(from, to, pool, amount).invoke_signed(&[Signer::from(&signer_seeds)])
}

#[inline(never)]
fn compute_swap_step(
    bin_step_bps: u16,
    bin_id: BinId,
    bin: BinState,
    x_for_y: bool,
    rem_in: u64,
    base_fee_bps: u16,
    protocol_share_bps: u16,
) -> Result<SwapStep, ProgramError> {
    let price_q64 = logic::bin_price_q64(bin_step_bps, bin_id.0)?;
    Ok(logic::plan_swap_bin(
        to_snapshot(bin),
        price_q64,
        x_for_y,
        rem_in,
        base_fee_bps,
        protocol_share_bps,
    )?)
}

/// Locate the first bin index in `bins` with available output liquidity for a
/// swap starting at `active_id` in direction `x_for_y` (`O(log N)`).
///
/// Skips a single-sided `active_id` bin whose output reserve is already `0`,
/// avoiding wasted iterations and unnecessary `bin_price_q64` evaluations.
pub fn find_first_swap_bin(
    bins: &MapRef<'_, BinId, BinState>,
    active_id: BinId,
    x_for_y: bool,
) -> Result<Option<u32>, blubber::Error> {
    let len = bins.len()?;
    if len == 0 {
        return Ok(None);
    }
    let mut lo = 0u32;
    let mut hi = len;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let (id, _) = bins
            .get_by_index(mid)?
            .ok_or_else(|| blubber::Error::new(ErrorKind::Truncated, 0))?;
        if id < active_id {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if x_for_y {
        if lo < len {
            let (id, b) = bins
                .get_by_index(lo)?
                .ok_or_else(|| blubber::Error::new(ErrorKind::Truncated, 0))?;
            if id == active_id && b.reserve_y > 0 {
                return Ok(Some(lo));
            }
        }
        Ok(lo.checked_sub(1))
    } else if lo < len {
        let (id, b) = bins
            .get_by_index(lo)?
            .ok_or_else(|| blubber::Error::new(ErrorKind::Truncated, 0))?;
        if id == active_id && b.reserve_x == 0 {
            return Ok((lo + 1 < len).then_some(lo + 1));
        }
        Ok(Some(lo))
    } else {
        Ok(None)
    }
}

/// Off-chain exact quote result matching on-chain `Swap` execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapQuote {
    pub used_in: u64,
    pub amount_out: u64,
    pub total_protocol_fee: u64,
    pub total_lp_fee: u64,
    /// Number of active bins in which liquidity was traded (`step.used_in > 0`).
    pub bins_crossed: usize,
    pub end_active_id: BinId,
}

/// Simulate an exact multi-bin swap over a read-only [`PoolRef`], mirroring
/// on-chain `Swap` across up to `MAX_SWAP_BINS = 32` active bins.
#[inline(never)]
pub fn quote_pool(
    p: &PoolRef<'_>,
    x_for_y: bool,
    amount_in: u64,
) -> Result<Option<SwapQuote>, blubber::Error> {
    if amount_in == 0 || p.paused()? {
        return Ok(None);
    }
    let bins = p.bins()?;
    let len = bins.len()?;
    let mut active_id = p.active_id();
    let mut cur = find_first_swap_bin(&bins, active_id, x_for_y)?;

    let mut rem_in = amount_in;
    let mut used_in = 0u64;
    let mut amount_out = 0u64;
    let mut total_protocol_fee = 0u64;
    let mut total_lp_fee = 0u64;
    let mut bins_crossed = 0usize;

    let mut steps = 0usize;
    while rem_in > 0 && steps < MAX_SWAP_BINS {
        let Some(idx) = cur else { break };
        steps += 1;
        let (bin_id, b) = bins
            .get_by_index(idx)?
            .ok_or_else(|| blubber::Error::new(ErrorKind::Truncated, 0))?;
        let Ok(price_q64) = logic::bin_price_q64(p.bin_step_bps(), bin_id.0) else {
            return Ok(None);
        };
        let Ok(step) = logic::plan_swap_bin(
            to_snapshot(b),
            price_q64,
            x_for_y,
            rem_in,
            p.base_fee_bps(),
            p.protocol_share_bps(),
        ) else {
            return Ok(None);
        };
        if step.used_in > 0 {
            rem_in -= step.used_in;
            let Some(next_in) = used_in.checked_add(step.used_in) else {
                return Ok(None);
            };
            let Some(next_out) = amount_out.checked_add(step.amount_out) else {
                return Ok(None);
            };
            let Some(next_proto) = total_protocol_fee.checked_add(step.protocol_fee) else {
                return Ok(None);
            };
            let Some(next_lp) = total_lp_fee.checked_add(step.lp_fee) else {
                return Ok(None);
            };
            used_in = next_in;
            amount_out = next_out;
            total_protocol_fee = next_proto;
            total_lp_fee = next_lp;
            bins_crossed += 1;
            active_id = bin_id;
        }
        if step.exhausted {
            cur = if x_for_y {
                idx.checked_sub(1)
            } else if idx + 1 < len {
                Some(idx + 1)
            } else {
                None
            };
        } else {
            break;
        }
    }

    if amount_out == 0 || used_in == 0 {
        return Ok(None);
    }
    if logic::apply_totals_swap(
        read_totals(p),
        x_for_y,
        used_in,
        amount_out,
        total_protocol_fee,
    )
    .is_err()
    {
        return Ok(None);
    }
    Ok(Some(SwapQuote {
        used_in,
        amount_out,
        total_protocol_fee,
        total_lp_fee,
        bins_crossed,
        end_active_id: active_id,
    }))
}

#[inline(always)]
fn take_i32(cursor: &mut IxCursor<'_>) -> Result<i32, ProgramError> {
    Ok(i32::from_le_bytes(cursor.take_array::<4>()?))
}

pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let mut cursor = IxCursor::new(data);
    let tag = cursor.take_u8()?;
    match tag {
        0 => handle_initialize_pool(program_id, accounts, cursor),
        1 => handle_open_position(program_id, accounts, cursor),
        2 => handle_add_liquidity(program_id, accounts, cursor),
        3 => handle_remove_liquidity(program_id, accounts, cursor),
        4 => handle_close_position(program_id, accounts, cursor),
        5 => handle_swap(program_id, accounts, cursor),
        6 => handle_set_paused(program_id, accounts, cursor),
        7 => handle_collect_protocol_fees(program_id, accounts, cursor),
        8 => handle_close_pool(program_id, accounts, cursor),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

/// Ix 0: InitializePool { bin_step_bps, base_fee_bps, protocol_share_bps, active_id }
///
/// Accounts: [pool, authority(s,w), token_x_mint, token_y_mint, vault_x(w),
///            vault_y(w), system_program, token_program]
#[inline(never)]
fn handle_initialize_pool(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let bin_step_bps = cursor.take_u16()?;
    let base_fee_bps = cursor.take_u16()?;
    let protocol_share_bps = cursor.take_u16()?;
    let active_id = take_i32(&mut cursor)?;
    cursor.finish()?;

    let [pool, authority, token_x_mint, token_y_mint, vault_x, vault_y, system_program, token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    require_signer_writable(authority)?;
    require_system_program(system_program)?;
    require_program(token_program, &pinocchio_token::ID)?;
    if address_eq(token_x_mint.address(), token_y_mint.address()) {
        return Err(ClmmError::SameMint.into());
    }
    require_all_distinct(&[
        pool,
        authority,
        token_x_mint,
        token_y_mint,
        vault_x,
        vault_y,
    ])?;
    check_spl_mint(token_x_mint)?;
    check_spl_mint(token_y_mint)?;
    logic::validate_pool_params(bin_step_bps, base_fee_bps, protocol_share_bps, active_id)?;

    let step_le = bin_step_bps.to_le_bytes();
    let pool_seeds = [
        POOL_SEED,
        authority.address().as_ref(),
        token_x_mint.address().as_ref(),
        token_y_mint.address().as_ref(),
        &step_le,
    ];
    let bump = require_canonical_pda(pool, program_id, &pool_seeds)?;
    let vault_x_bump = require_canonical_pda(
        vault_x,
        program_id,
        &[VAULT_X_SEED, pool.address().as_ref()],
    )?;
    let vault_y_bump = require_canonical_pda(
        vault_y,
        program_id,
        &[VAULT_Y_SEED, pool.address().as_ref()],
    )?;

    let rent_min = Rent::get()?.try_minimum_balance(SPL_TOKEN_ACCOUNT_LEN)?;
    init_pda_vault(
        vault_x,
        token_x_mint,
        pool.address(),
        authority,
        VAULT_X_SEED,
        vault_x_bump,
        rent_min,
    )?;
    init_pda_vault(
        vault_y,
        token_y_mint,
        pool.address(),
        authority,
        VAULT_Y_SEED,
        vault_y_bump,
        rent_min,
    )?;

    let bump_arr = [bump];
    let pool_seeds_with_bump = [
        POOL_SEED,
        authority.address().as_ref(),
        token_x_mint.address().as_ref(),
        token_y_mint.address().as_ref(),
        &step_le,
        &bump_arr,
    ];
    pinocchio::create::<Pool>(
        pool,
        program_id,
        Payer::Signer {
            payer: authority,
            system_program,
        },
        0,
        StateAuth::PdaWithBump {
            seeds_with_bump: &pool_seeds_with_bump,
        },
        PoolInit {
            authority: *authority.address(),
            token_x_mint: *token_x_mint.address(),
            token_y_mint: *token_y_mint.address(),
            vault_x: *vault_x.address(),
            vault_y: *vault_y.address(),
            bump,
            vault_x_bump,
            vault_y_bump,
            paused: false,
            bin_step_bps,
            base_fee_bps,
            protocol_share_bps,
            active_id: BinId(active_id),
            protocol_fee_x: 0,
            protocol_fee_y: 0,
            total_reserve_x: 0,
            total_reserve_y: 0,
            bins: &[],
        },
    )?;
    Ok(())
}

/// Ix 1: OpenPosition
///
/// Accounts: [pool, position(w), owner(s,w), system_program]
#[inline(never)]
fn handle_open_position(
    program_id: &Address,
    accounts: &mut [AccountView],
    cursor: IxCursor<'_>,
) -> ProgramResult {
    cursor.finish()?;
    let [pool, position, owner, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    require_signer_writable(owner)?;
    require_system_program(system_program)?;
    require_all_distinct(&[pool, position, owner])?;

    // Verify `pool` is an authentic, non-closed `Pool` owned by this program.
    pinocchio::account_readonly::<Pool>(pool, program_id).read(|_| Ok(()))?;

    let pos_seeds = [
        POSITION_SEED,
        pool.address().as_ref(),
        owner.address().as_ref(),
    ];
    let bump = require_canonical_pda(position, program_id, &pos_seeds)?;

    let bump_arr = [bump];
    let pos_seeds_with_bump = [
        POSITION_SEED,
        pool.address().as_ref(),
        owner.address().as_ref(),
        &bump_arr,
    ];
    pinocchio::create::<Position>(
        position,
        program_id,
        Payer::Signer {
            payer: owner,
            system_program,
        },
        0,
        StateAuth::PdaWithBump {
            seeds_with_bump: &pos_seeds_with_bump,
        },
        PositionInit {
            pool: *pool.address(),
            owner: *owner.address(),
            bump,
            shares: &[],
        },
    )?;
    Ok(())
}

#[derive(Clone, Copy, Default)]
struct AddReq {
    bin_id: BinId,
    amount_x: u64,
    amount_y: u64,
}

#[derive(Clone, Copy, Default)]
struct AddPlanBatch {
    count: usize,
    new_pool_bins: usize,
    new_pos_bins: usize,
    total_used_x: u64,
    total_used_y: u64,
    bin_ids: [BinId; MAX_ADD_BINS],
    pool_states: [BinState; MAX_ADD_BINS],
    pos_shares: [u128; MAX_ADD_BINS],
    pool_is_new: [bool; MAX_ADD_BINS],
    pos_is_new: [bool; MAX_ADD_BINS],
}

#[inline(never)]
fn plan_add_batch(
    program_id: &Address,
    accounts: &mut [AccountView],
    reqs: &[AddReq],
    out: &mut AddPlanBatch,
) -> ProgramResult {
    let [pool, position, owner, user_x, user_y, vault_x, vault_y, _system_program, _token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    // Authorize `Position` BEFORE touching or growing `Pool`.
    let mut existing_shares = [0u128; MAX_ADD_BINS];
    let mut new_pos_bins = 0usize;
    pinocchio::account::<Position>(position, program_id).read(|pos| {
        require_authority(pos.owner(), owner.address())?;
        if !address_eq(&pos.pool(), pool.address()) {
            return Err(blubber::Error::new(ErrorKind::WrongOwner, 0).into());
        }
        let shares = pos.shares()?;
        for (i, req) in reqs.iter().enumerate() {
            match shares.get(&req.bin_id)? {
                Some(s) => {
                    existing_shares[i] = s;
                    out.pos_is_new[i] = false;
                }
                None => {
                    out.pos_is_new[i] = true;
                    new_pos_bins += 1;
                }
            }
        }
        Ok(())
    })?;

    let mut new_pool_bins = 0usize;
    let mut total_used_x = 0u64;
    let mut total_used_y = 0u64;
    let pool_addr = *pool.address();
    pinocchio::account::<Pool>(pool, program_id).read(|p| {
        if p.paused()? {
            return Err(ClmmError::Paused.into());
        }
        check_pool_vaults(&p, &pool_addr, vault_x, vault_y)?;
        check_spl_token_account(
            user_x,
            &pinocchio_token::ID,
            &p.token_x_mint(),
            Some(owner.address()),
        )?;
        check_spl_token_account(
            user_y,
            &pinocchio_token::ID,
            &p.token_y_mint(),
            Some(owner.address()),
        )?;

        let bin_step_bps = p.bin_step_bps();
        let active_id = p.active_id().0;
        let bins = p.bins()?;
        for (i, req) in reqs.iter().enumerate() {
            let price_q64 = logic::bin_price_q64(bin_step_bps, req.bin_id.0)?;
            let existing_bin = match bins.get(&req.bin_id)? {
                Some(b) => {
                    out.pool_is_new[i] = false;
                    to_snapshot(b)
                }
                None => {
                    out.pool_is_new[i] = true;
                    new_pool_bins += 1;
                    BinSnapshot::default()
                }
            };
            let plan = logic::plan_add_liquidity(
                existing_bin,
                req.bin_id.0,
                active_id,
                price_q64,
                req.amount_x,
                req.amount_y,
            )?;
            let next_user_shares = existing_shares[i]
                .checked_add(plan.minted_shares)
                .ok_or(ClmmError::Overflow)?;
            total_used_x = total_used_x
                .checked_add(plan.used_x)
                .ok_or(ClmmError::Overflow)?;
            total_used_y = total_used_y
                .checked_add(plan.used_y)
                .ok_or(ClmmError::Overflow)?;
            out.bin_ids[i] = req.bin_id;
            out.pool_states[i] = from_snapshot(plan.next_bin);
            out.pos_shares[i] = next_user_shares;
        }
        logic::apply_totals_add(read_totals(&p), total_used_x, total_used_y)?;
        Ok(())
    })?;

    out.count = reqs.len();
    out.new_pool_bins = new_pool_bins;
    out.new_pos_bins = new_pos_bins;
    out.total_used_x = total_used_x;
    out.total_used_y = total_used_y;
    Ok(())
}

#[inline(never)]
fn apply_add_pool(
    program_id: &Address,
    pool: &mut AccountView,
    owner: &AccountView,
    system_program: &AccountView,
    plan: &AddPlanBatch,
) -> ProgramResult {
    let grow = if plan.new_pool_bins > 0 {
        Grow::Spare {
            bytes: Map::<BinId, BinState>::insert_bytes(plan.new_pool_bins as u32)?,
            payer: Payer::Signer {
                payer: owner,
                system_program,
            },
        }
    } else {
        Grow::None
    };
    let mut new_entries = [(BinId(0), BinState::default()); MAX_ADD_BINS];
    let mut new_len = 0usize;
    pinocchio::account::<Pool>(pool, program_id)
        .skip_auth()
        .grow(grow)?
        .edit(|mut p| {
            let totals = logic::apply_totals_add(
                read_totals_mut(&mut p),
                plan.total_used_x,
                plan.total_used_y,
            )?;
            write_totals(&mut p, totals);
            let mut bins = p.bins();
            for i in 0..plan.count {
                if plan.pool_is_new[i] {
                    new_entries[new_len] = (plan.bin_ids[i], plan.pool_states[i]);
                    new_len += 1;
                } else {
                    bins.upsert(&plan.bin_ids[i], plan.pool_states[i])?;
                }
            }
            if new_len > 0 {
                bins.extend_sorted(&new_entries[..new_len])?;
            }
            Ok(())
        })
}

#[inline(never)]
fn apply_add_position(
    program_id: &Address,
    position: &mut AccountView,
    owner: &AccountView,
    system_program: &AccountView,
    plan: &AddPlanBatch,
) -> ProgramResult {
    let grow = if plan.new_pos_bins > 0 {
        Grow::Spare {
            bytes: Map::<BinId, u128>::insert_bytes(plan.new_pos_bins as u32)?,
            payer: Payer::Signer {
                payer: owner,
                system_program,
            },
        }
    } else {
        Grow::None
    };
    let mut new_entries = [(BinId(0), 0u128); MAX_ADD_BINS];
    let mut new_len = 0usize;
    pinocchio::account::<Position>(position, program_id)
        .skip_auth()
        .grow(grow)?
        .edit(|mut pos| {
            let mut shares = pos.shares();
            for i in 0..plan.count {
                if plan.pos_is_new[i] {
                    new_entries[new_len] = (plan.bin_ids[i], plan.pos_shares[i]);
                    new_len += 1;
                } else {
                    shares.upsert(&plan.bin_ids[i], plan.pos_shares[i])?;
                }
            }
            if new_len > 0 {
                shares.extend_sorted(&new_entries[..new_len])?;
            }
            Ok(())
        })
}

/// Ix 2: AddLiquidity { count: u8, entries: [(bin_id: i32, amount_x: u64, amount_y: u64)] }
///
/// Accounts: [pool(w), position(w), owner(s,w), user_x(w), user_y(w),
///            vault_x(w), vault_y(w), system_program, token_program]
#[inline(never)]
fn handle_add_liquidity(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let count = cursor.take_u8()? as usize;
    if count == 0 || count > MAX_ADD_BINS {
        return Err(ClmmError::InvalidBatchSize.into());
    }
    let mut reqs = [AddReq::default(); MAX_ADD_BINS];
    let mut prev_bin: Option<BinId> = None;
    for slot in &mut reqs[..count] {
        let bin_id = BinId(take_i32(&mut cursor)?);
        let amount_x = cursor.take_u64()?;
        let amount_y = cursor.take_u64()?;
        if prev_bin.is_some_and(|prev| bin_id <= prev) {
            return Err(ClmmError::UnsortedBins.into());
        }
        prev_bin = Some(bin_id);
        *slot = AddReq {
            bin_id,
            amount_x,
            amount_y,
        };
    }
    cursor.finish()?;

    {
        let [pool, position, owner, user_x, user_y, vault_x, vault_y, system_program, token_program] =
            accounts
        else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(owner)?;
        require_system_program(system_program)?;
        require_program(token_program, &pinocchio_token::ID)?;
        require_all_distinct(&[pool, position, owner, user_x, user_y, vault_x, vault_y])?;
    }

    let mut plan = AddPlanBatch::default();
    plan_add_batch(program_id, accounts, &reqs[..count], &mut plan)?;

    let [pool, position, owner, user_x, user_y, vault_x, vault_y, system_program, _token_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    apply_add_pool(program_id, pool, owner, system_program, &plan)?;
    apply_add_position(program_id, position, owner, system_program, &plan)?;

    let used_x = plan.total_used_x;
    let used_y = plan.total_used_y;
    pinocchio::account::<Pool>(pool, program_id)
        .skip_auth()
        .cpi_locked(|_, _| {
            spl_transfer_user(user_x, vault_x, owner, used_x)?;
            spl_transfer_user(user_y, vault_y, owner, used_y)?;
            Ok(())
        })
}

#[derive(Clone, Copy, Default)]
struct RemoveReq {
    bin_id: BinId,
    burn_shares: u128,
}

/// Ix 3: RemoveLiquidity { count: u8, min_out_x: u64, min_out_y: u64, entries: [(bin_id, burn_shares)] }
///
/// Works even while `pool.paused` so LPs can always exit capital.
/// Trims `Pool` via `RefundPolicy::Keep` (anti-MEV lamport recycling) and
/// single-owner `Position` via `RefundPolicy::IfRentExempt(owner)`.
///
/// Accounts: [pool(w), position(w), owner(s,w), user_x(w), user_y(w),
///            vault_x(w), vault_y(w), token_program]
#[inline(never)]
fn handle_remove_liquidity(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let count = cursor.take_u8()? as usize;
    if count == 0 || count > MAX_REMOVE_BINS {
        return Err(ClmmError::InvalidBatchSize.into());
    }
    let min_out_x = cursor.take_u64()?;
    let min_out_y = cursor.take_u64()?;
    let mut reqs = [RemoveReq::default(); MAX_REMOVE_BINS];
    let mut prev_bin: Option<BinId> = None;
    for slot in &mut reqs[..count] {
        let bin_id = BinId(take_i32(&mut cursor)?);
        let burn_shares = cursor.take_u128()?;
        if prev_bin.is_some_and(|prev| bin_id <= prev) {
            return Err(ClmmError::UnsortedBins.into());
        }
        if burn_shares == 0 {
            return Err(ClmmError::ZeroAmount.into());
        }
        prev_bin = Some(bin_id);
        *slot = RemoveReq {
            bin_id,
            burn_shares,
        };
    }
    cursor.finish()?;

    let [pool, position, owner, user_x, user_y, vault_x, vault_y, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    require_signer_writable(owner)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_all_distinct(&[pool, position, owner, user_x, user_y, vault_x, vault_y])?;

    let mut user_shares = [0u128; MAX_REMOVE_BINS];
    pinocchio::account::<Position>(position, program_id).read(|pos| {
        require_authority(pos.owner(), owner.address())?;
        if !address_eq(&pos.pool(), pool.address()) {
            return Err(blubber::Error::new(ErrorKind::WrongOwner, 0).into());
        }
        let shares = pos.shares()?;
        for i in 0..count {
            let held = shares
                .get(&reqs[i].bin_id)?
                .ok_or(ClmmError::InsufficientShares)?;
            if reqs[i].burn_shares > held {
                return Err(ClmmError::InsufficientShares.into());
            }
            user_shares[i] = held;
        }
        Ok(())
    })?;

    let mut signer_seeds = None;
    let pool_addr = *pool.address();
    let (total_out_x, total_out_y) = pinocchio::account::<Pool>(pool, program_id)
        .authorize(|p| {
            check_pool_vaults(&p, &pool_addr, vault_x, vault_y)?;
            check_spl_token_account(
                user_x,
                &pinocchio_token::ID,
                &p.token_x_mint(),
                Some(owner.address()),
            )?;
            check_spl_token_account(
                user_y,
                &pinocchio_token::ID,
                &p.token_y_mint(),
                Some(owner.address()),
            )?;
            signer_seeds = Some(PoolSignerSeeds::from_ref(&p));
            Ok(())
        })?
        .edit(|mut p| {
            let mut total_x = 0u64;
            let mut total_y = 0u64;
            let mut remove_keys = [BinId(0); MAX_REMOVE_BINS];
            let mut remove_len = 0usize;
            {
                let mut bins = p.bins();
                for i in 0..count {
                    let existing = bins
                        .get(&reqs[i].bin_id)?
                        .ok_or(ClmmError::InsufficientShares)?;
                    let plan = logic::plan_remove_liquidity(
                        to_snapshot(existing),
                        user_shares[i],
                        reqs[i].burn_shares,
                    )?;
                    total_x = total_x.checked_add(plan.out_x).ok_or(ClmmError::Overflow)?;
                    total_y = total_y.checked_add(plan.out_y).ok_or(ClmmError::Overflow)?;
                    if plan.next_bin.total_shares == 0 {
                        remove_keys[remove_len] = reqs[i].bin_id;
                        remove_len += 1;
                    } else {
                        bins.upsert(&reqs[i].bin_id, from_snapshot(plan.next_bin))?;
                    }
                }
                if remove_len > 0 {
                    bins.remove_sorted(&remove_keys[..remove_len])?;
                }
            }
            if total_x < min_out_x || total_y < min_out_y {
                return Err(ClmmError::SlippageExceeded.into());
            }
            let totals = logic::apply_totals_remove(read_totals_mut(&mut p), total_x, total_y)?;
            write_totals(&mut p, totals);
            Ok((total_x, total_y))
        })?;

    pinocchio::account::<Position>(position, program_id)
        .skip_auth()
        .edit(|mut pos| {
            let mut remove_keys = [BinId(0); MAX_REMOVE_BINS];
            let mut remove_len = 0usize;
            let mut shares = pos.shares();
            for i in 0..count {
                let rem = user_shares[i] - reqs[i].burn_shares;
                if rem == 0 {
                    remove_keys[remove_len] = reqs[i].bin_id;
                    remove_len += 1;
                } else {
                    shares.upsert(&reqs[i].bin_id, rem)?;
                }
            }
            if remove_len > 0 {
                shares.remove_sorted(&remove_keys[..remove_len])?;
            }
            Ok(())
        })?;

    let seeds = signer_seeds.ok_or(ProgramError::InvalidAccountData)?;
    pinocchio::account::<Pool>(pool, program_id)
        .skip_auth()
        .cpi_locked(|pool_view, _| {
            spl_transfer_pool_signed(vault_x, user_x, pool_view, &seeds, total_out_x)?;
            spl_transfer_pool_signed(vault_y, user_y, pool_view, &seeds, total_out_y)?;
            Ok(())
        })?;

    // Trim AFTER SPL CPIs so Solana's pre-CPI lamport balance check never sees
    // a one-sided debit. Keep high-water-mark lamports on shared `Pool` (kills
    // atomic MEV rent-sniping sandwiches and recycles lamports on future adds)
    // while refunding single-owner `Position` rent live to `owner`.
    pinocchio::account::<Pool>(pool, program_id)
        .skip_auth()
        .trim(RefundPolicy::Keep)?;
    pinocchio::account::<Position>(position, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(owner))?;
    Ok(())
}

/// Ix 4: ClosePosition
///
/// Works even while `pool.paused`. Requires `shares.is_empty()` and writes the
/// permanent `[0xFF; 8]` tombstone before draining 100% of rent to `owner`.
///
/// Accounts: [position(w), owner(s,w)]
#[inline(never)]
fn handle_close_position(
    program_id: &Address,
    accounts: &mut [AccountView],
    cursor: IxCursor<'_>,
) -> ProgramResult {
    cursor.finish()?;
    let [position, owner] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    require_signer_writable(owner)?;
    require_distinct(position, owner)?;

    pinocchio::account::<Position>(position, program_id)
        .authorize(|pos| {
            require_authority(pos.owner(), owner.address())?;
            if pos.shares()?.len()? != 0 {
                return Err(ClmmError::PositionNotEmpty.into());
            }
            Ok(())
        })?
        .close(owner)
}

/// Ix 5: Swap { x_for_y: bool, amount_in: u64, min_amount_out: u64 }
///
/// Single-PDA sparse-teleport walk across up to `MAX_SWAP_BINS = 32` active bins
/// in 7 accounts total with `O(log N)` entry and `36 B` `O(1)`-stack iteration.
///
/// Accounts: [pool(w), trader(s), user_x(w), user_y(w), vault_x(w), vault_y(w), token_program]
#[inline(never)]
fn handle_swap(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let x_for_y = cursor.take_bool()?;
    let amount_in = cursor.take_u64()?;
    let min_amount_out = cursor.take_u64()?;
    cursor.finish()?;

    if amount_in == 0 {
        return Err(ClmmError::ZeroAmount.into());
    }

    let [pool, trader, user_x, user_y, vault_x, vault_y, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    require_signer(trader)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_all_distinct(&[pool, trader, user_x, user_y, vault_x, vault_y])?;

    let mut signer_seeds = None;
    let pool_addr = *pool.address();
    let (total_in, total_out) = pinocchio::account::<Pool>(pool, program_id)
        .authorize(|p| {
            if p.paused()? {
                return Err(ClmmError::Paused.into());
            }
            check_pool_vaults(&p, &pool_addr, vault_x, vault_y)?;
            check_spl_token_account(
                user_x,
                &pinocchio_token::ID,
                &p.token_x_mint(),
                Some(trader.address()),
            )?;
            check_spl_token_account(
                user_y,
                &pinocchio_token::ID,
                &p.token_y_mint(),
                Some(trader.address()),
            )?;
            signer_seeds = Some(PoolSignerSeeds::from_ref(&p));
            Ok(())
        })?
        .edit(|mut p| {
            let bin_step_bps = p.bin_step_bps();
            let base_fee_bps = p.base_fee_bps();
            let protocol_share_bps = p.protocol_share_bps();
            let mut active_id = p.active_id();

            let mut rem_in = amount_in;
            let mut total_in = 0u64;
            let mut total_out = 0u64;
            let mut total_proto_fee = 0u64;

            {
                let mut bins = p.bins();
                let len = bins.len()?;
                let mut cur = find_first_swap_bin(&bins.as_ref()?, active_id, x_for_y)?;

                let mut steps = 0usize;
                while rem_in > 0 && steps < MAX_SWAP_BINS {
                    let Some(idx) = cur else {
                        break;
                    };
                    steps += 1;
                    let (bin_id, bin_state) = bins
                        .get_by_index(idx)?
                        .ok_or(ProgramError::InvalidAccountData)?;
                    let step = compute_swap_step(
                        bin_step_bps,
                        bin_id,
                        bin_state,
                        x_for_y,
                        rem_in,
                        base_fee_bps,
                        protocol_share_bps,
                    )?;
                    if step.used_in > 0 {
                        bins.upsert(&bin_id, from_snapshot(step.next_bin))?;
                        rem_in -= step.used_in;
                        total_in = total_in
                            .checked_add(step.used_in)
                            .ok_or(ClmmError::Overflow)?;
                        total_out = total_out
                            .checked_add(step.amount_out)
                            .ok_or(ClmmError::Overflow)?;
                        total_proto_fee = total_proto_fee
                            .checked_add(step.protocol_fee)
                            .ok_or(ClmmError::Overflow)?;
                        active_id = bin_id;
                    }
                    if step.exhausted {
                        cur = if x_for_y {
                            idx.checked_sub(1)
                        } else if idx + 1 < len {
                            Some(idx + 1)
                        } else {
                            None
                        };
                    } else {
                        break;
                    }
                }
            }

            if total_out == 0 || total_in == 0 {
                return Err(ClmmError::InsufficientLiquidity.into());
            }
            if total_out < min_amount_out {
                return Err(ClmmError::SlippageExceeded.into());
            }

            p.set_active_id(active_id);
            let totals = logic::apply_totals_swap(
                read_totals_mut(&mut p),
                x_for_y,
                total_in,
                total_out,
                total_proto_fee,
            )?;
            write_totals(&mut p, totals);
            Ok((total_in, total_out))
        })?;

    let seeds = signer_seeds.ok_or(ProgramError::InvalidAccountData)?;
    pinocchio::account::<Pool>(pool, program_id)
        .skip_auth()
        .cpi_locked(|pool_view, _| {
            if x_for_y {
                spl_transfer_user(user_x, vault_x, trader, total_in)?;
                spl_transfer_pool_signed(vault_y, user_y, pool_view, &seeds, total_out)?;
            } else {
                spl_transfer_user(user_y, vault_y, trader, total_in)?;
                spl_transfer_pool_signed(vault_x, user_x, pool_view, &seeds, total_out)?;
            }
            Ok(())
        })
}

/// Ix 6: SetPaused { paused: bool }
///
/// Gates `AddLiquidity` and `Swap`; `RemoveLiquidity` and `ClosePosition` remain open.
///
/// Accounts: [pool(w), authority(s)]
#[inline(never)]
fn handle_set_paused(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cursor: IxCursor<'_>,
) -> ProgramResult {
    let paused = cursor.take_bool()?;
    cursor.finish()?;

    let [pool, authority] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    require_signer(authority)?;
    require_distinct(pool, authority)?;

    pinocchio::account::<Pool>(pool, program_id)
        .authorize(|p| require_authority(p.authority(), authority.address()))?
        .edit(|mut p| {
            p.set_paused(paused);
            Ok(())
        })
}

/// Ix 7: CollectProtocolFees
///
/// Accounts: [pool(w), authority(s), recipient_x(w), recipient_y(w), vault_x(w), vault_y(w), token_program]
#[inline(never)]
fn handle_collect_protocol_fees(
    program_id: &Address,
    accounts: &mut [AccountView],
    cursor: IxCursor<'_>,
) -> ProgramResult {
    cursor.finish()?;
    let [pool, authority, recipient_x, recipient_y, vault_x, vault_y, token_program] = accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    require_signer(authority)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_all_distinct(&[pool, authority, recipient_x, recipient_y, vault_x, vault_y])?;

    let mut signer_seeds = None;
    let mut vault_bals = (0u64, 0u64);
    let pool_addr = *pool.address();
    let (claim_x, claim_y) = pinocchio::account::<Pool>(pool, program_id)
        .authorize(|p| {
            require_authority(p.authority(), authority.address())?;
            vault_bals = check_pool_vaults(&p, &pool_addr, vault_x, vault_y)?;
            check_spl_token_account(recipient_x, &pinocchio_token::ID, &p.token_x_mint(), None)?;
            check_spl_token_account(recipient_y, &pinocchio_token::ID, &p.token_y_mint(), None)?;
            signer_seeds = Some(PoolSignerSeeds::from_ref(&p));
            Ok(())
        })?
        .edit(|mut p| {
            let (next_totals, cx, cy) =
                logic::apply_collect_fees(read_totals_mut(&mut p), vault_bals.0, vault_bals.1)
                    .map_err(|err| match err {
                        LogicError::ZeroAmount => ProgramError::from(ClmmError::NoFeesToCollect),
                        other => other.into(),
                    })?;
            write_totals(&mut p, next_totals);
            Ok((cx, cy))
        })?;

    let seeds = signer_seeds.ok_or(ProgramError::InvalidAccountData)?;
    pinocchio::account::<Pool>(pool, program_id)
        .skip_auth()
        .cpi_locked(|pool_view, _| {
            spl_transfer_pool_signed(vault_x, recipient_x, pool_view, &seeds, claim_x)?;
            spl_transfer_pool_signed(vault_y, recipient_y, pool_view, &seeds, claim_y)?;
            Ok(())
        })
}

/// Ix 8: ClosePool
///
/// Requires `bins.is_empty()` and zero uncollected protocol fees; closes both
/// PDA vaults and tombstones `Pool`, refunding 100% of rent to `authority`.
///
/// Accounts: [pool(w), authority(s,w), vault_x(w), vault_y(w), token_program]
#[inline(never)]
fn handle_close_pool(
    program_id: &Address,
    accounts: &mut [AccountView],
    cursor: IxCursor<'_>,
) -> ProgramResult {
    cursor.finish()?;
    let [pool, authority, vault_x, vault_y, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    require_signer_writable(authority)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_all_distinct(&[pool, authority, vault_x, vault_y])?;

    let mut signer_seeds = None;
    let pool_addr = *pool.address();
    pinocchio::account_readonly::<Pool>(pool, program_id).read(|p| {
        require_authority(p.authority(), authority.address())?;
        let (bal_x, bal_y) = check_pool_vaults(&p, &pool_addr, vault_x, vault_y)?;
        if p.bins()?.len()? != 0 || p.total_reserve_x() != 0 || p.total_reserve_y() != 0 {
            return Err(ClmmError::PoolNotEmpty.into());
        }
        if p.protocol_fee_x() != 0 || p.protocol_fee_y() != 0 || bal_x != 0 || bal_y != 0 {
            return Err(ClmmError::FeesRemaining.into());
        }
        signer_seeds = Some(PoolSignerSeeds::from_ref(&p));
        Ok(())
    })?;

    let seeds = signer_seeds.ok_or(ProgramError::InvalidAccountData)?;
    pinocchio::account::<Pool>(pool, program_id)
        .skip_auth()
        .cpi_locked(|pool_view, _| {
            let s = seeds.as_seeds();
            let signer = [Signer::from(&s)];
            SplCloseAccount::new(vault_x, authority, pool_view).invoke_signed(&signer)?;
            SplCloseAccount::new(vault_y, authority, pool_view).invoke_signed(&signer)?;
            Ok(())
        })?;

    pinocchio::account::<Pool>(pool, program_id)
        .skip_auth()
        .close(authority)
}
