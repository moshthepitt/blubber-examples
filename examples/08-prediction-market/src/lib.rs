//! Multi-outcome (`2–128`) categorical prediction market built with Pinocchio and Blubber.
//!
//! - Single-PDA `Market` with hot `reserves: List<u64>` first (`1,001 B < 1 KiB` `dataSlice` at `N = 100`)
//!   and `resolution: ResolutionState` last (`0 B` shifted on in-place `UpdateEvidence`).
//! - Global 1-PDA-per-user `UserPortfolio` with algebraic NegRisk `(base_shares, deltas)`
//!   sparse accounting (`deltas.len() < outcome_count` always, `O(1)` `BuyNo` and `ReleaseCollateral`),
//!   incarnation-bound via `(created_slot, close_ts)`.
//! - Streaming `O(N)` Complete-Set FPMM in pure `u128` (`0 B` heap, zero `[u64; 128]` stack arrays).
//! - Verus (`--no-cheating`) formal verification directly on `src/logic.rs`.

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

mod instructions;
pub mod logic;
pub mod state;
use instructions::*;

pub use state::{
    Market, MarketInit, MarketMut, MarketPosition, MarketPositionInit, MarketPositionMut,
    MarketPositionRef, MarketRef, ResolutionState, ResolutionStateInit, ResolutionStateMut,
    ResolutionStateRef, UserPortfolio, UserPortfolioInit, UserPortfolioMut, UserPortfolioRef,
};

pub(crate) use blubber::collections::ListRef;
pub(crate) use blubber::guard::{
    require_authority, require_canonical_pda, require_distinct, require_pda, require_program,
    require_signer, IxCursor,
};
pub(crate) use blubber::pinocchio::{self, Payer};
pub(crate) use blubber::pinocchio_sdk::{
    address::address_eq,
    cpi::{Seed, Signer},
    error::ProgramError,
    sysvars::{clock::Clock, Sysvar},
    AccountView, Address, ProgramResult,
};
pub(crate) use blubber::{ErrorKind, FixedOption, Str};
pub(crate) use pinocchio_associated_token_account::instructions::CreateIdempotent;
pub(crate) use pinocchio_token::instructions::{CloseAccount, Transfer};

pub(crate) use logic::{
    LogicError, MAX_LABEL_BYTES, MAX_OUTCOMES, MAX_RESERVE, MAX_TEXT_BYTES, MAX_TOTAL_SETS, SCALE,
};

pub const MARKET_SEED: &[u8] = b"market";
pub const PORTFOLIO_SEED: &[u8] = b"portfolio";

pinocchio::entrypoint!(process_instruction, 10);

/// Custom error codes (`0x8001..`, disjoint from Blubber `0xB101..` and sibling examples).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarketError {
    InvalidOutcomeCount = 0x8001,
    InvalidFeeBps = 0x8002,
    InvalidLiveness = 0x8003,
    InvalidCloseTs = 0x8004,
    InvalidOutcome = 0x8005,
    ZeroAmount = 0x8006,
    MarketNotOpen = 0x8007,
    MarketNotSeeded = 0x8008,
    MarketAlreadySeeded = 0x8009,
    MarketClosed = 0x800A,
    MarketNotClosed = 0x800B,
    InvalidResolutionState = 0x800C,
    LivenessNotElapsed = 0x800D,
    DisputeWindowClosed = 0x800E,
    SelfDispute = 0x800F,
    OutcomeMismatch = 0x8010,
    ReserveBelowMin = 0x8011,
    ReserveOverflow = 0x8012,
    SlippageExceeded = 0x8013,
    InsufficientShares = 0x8014,
    PositionNotFound = 0x8015,
    LpAlreadyWithdrawn = 0x8016,
    MarketNotClosable = 0x8017,
    PortfolioNotEmpty = 0x8018,
    InvalidStringLen = 0x8019,
    VaultHasAuthority = 0x801A,
}

impl From<MarketError> for ProgramError {
    fn from(err: MarketError) -> Self {
        ProgramError::Custom(err as u32)
    }
}

impl From<LogicError> for ProgramError {
    fn from(err: LogicError) -> Self {
        match err {
            LogicError::InvalidOutcomeCount => MarketError::InvalidOutcomeCount.into(),
            LogicError::InvalidFeeBps => MarketError::InvalidFeeBps.into(),
            LogicError::InvalidLiveness => MarketError::InvalidLiveness.into(),
            LogicError::InvalidCloseTs => MarketError::InvalidCloseTs.into(),
            LogicError::InvalidOutcome => MarketError::InvalidOutcome.into(),
            LogicError::ZeroAmount => MarketError::ZeroAmount.into(),
            LogicError::MarketNotOpen => MarketError::MarketNotOpen.into(),
            LogicError::MarketNotSeeded => MarketError::MarketNotSeeded.into(),
            LogicError::MarketAlreadySeeded => MarketError::MarketAlreadySeeded.into(),
            LogicError::MarketNotClosed => MarketError::MarketNotClosed.into(),
            LogicError::InvalidResolutionState => MarketError::InvalidResolutionState.into(),
            LogicError::LivenessNotElapsed => MarketError::LivenessNotElapsed.into(),
            LogicError::DisputeWindowClosed => MarketError::DisputeWindowClosed.into(),
            LogicError::SelfDispute => MarketError::SelfDispute.into(),
            LogicError::OutcomeMismatch => MarketError::OutcomeMismatch.into(),
            LogicError::ReserveBelowMin => MarketError::ReserveBelowMin.into(),
            LogicError::ReserveOverflow => MarketError::ReserveOverflow.into(),
            LogicError::SlippageExceeded => MarketError::SlippageExceeded.into(),
            LogicError::InsufficientShares => MarketError::InsufficientShares.into(),
            LogicError::Unauthorized => blubber::Error::from(ErrorKind::Unauthorized).into(),
            LogicError::Overflow => blubber::Error::from(ErrorKind::ArithmeticOverflow).into(),
        }
    }
}

#[inline(always)]
pub(crate) fn overflow() -> ProgramError {
    blubber::Error::from(ErrorKind::ArithmeticOverflow).into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum TradeSide {
    BuyYes = 0,
    SellYes = 1,
    BuyNo = 2,
}

impl TradeSide {
    fn from_u8(v: u8) -> Result<Self, ProgramError> {
        match v {
            0 => Ok(Self::BuyYes),
            1 => Ok(Self::SellYes),
            2 => Ok(Self::BuyNo),
            _ => Err(ProgramError::InvalidInstructionData),
        }
    }
}

pub(crate) struct VaultMeta {
    authority: Address,
    mint: Address,
    id_le: [u8; 8],
    bump: [u8; 1],
}

impl VaultMeta {
    fn from_ref(m: &MarketRef<'_>) -> Self {
        Self {
            authority: m.authority(),
            mint: m.collateral_mint(),
            id_le: m.market_id().to_le_bytes(),
            bump: [m.bump()],
        }
    }

    fn verify(
        m: &MarketRef<'_>,
        market_addr: &Address,
        program_id: &Address,
    ) -> Result<Self, ProgramError> {
        let meta = Self::from_ref(m);
        require_pda(
            market_addr,
            program_id,
            &[MARKET_SEED, meta.authority.as_ref(), &meta.id_le],
            meta.bump[0],
        )?;
        Ok(meta)
    }

    fn seeds(&self) -> [Seed<'_>; 4] {
        [
            Seed::from(MARKET_SEED),
            Seed::from(self.authority.as_ref()),
            Seed::from(&self.id_le),
            Seed::from(&self.bump),
        ]
    }
}

pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let mut cur = IxCursor::new(data);
    match cur.take::<u8>()? {
        0 => ix_create_market(program_id, accounts, cur),
        1 => ix_add_outcomes(program_id, accounts, cur),
        2 => ix_init_portfolio(program_id, accounts, cur),
        3 => ix_trade(program_id, accounts, cur),
        4 => ix_release_collateral(program_id, accounts, cur),
        5 => ix_propose_outcome(program_id, accounts, cur),
        6 => ix_update_evidence(program_id, accounts, cur),
        7 => ix_dispute_outcome(program_id, accounts, cur),
        8 => ix_resolve_market(program_id, accounts, cur),
        9 => ix_redeem(program_id, accounts, cur),
        10 => ix_withdraw_lp_and_fees(program_id, accounts, cur),
        11 => ix_close_market(program_id, accounts, cur),
        12 => ix_close_portfolio(program_id, accounts, cur),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(always)]
pub(crate) fn verify_market_pda(
    m: &MarketRef<'_>,
    market_addr: &Address,
    program_id: &Address,
) -> ProgramResult {
    VaultMeta::verify(m, market_addr, program_id).map(|_| ())
}

#[inline(always)]
pub(crate) fn take_bounded_str<'a>(
    cur: &mut IxCursor<'a>,
    max_len: usize,
) -> Result<&'a str, ProgramError> {
    let s = cur.take_str_u16()?;
    if s.is_empty() || s.len() > max_len {
        return Err(MarketError::InvalidStringLen.into());
    }
    Ok(s)
}

#[inline(always)]
pub(crate) fn verify_portfolio_pda(
    p: &UserPortfolioRef<'_>,
    portfolio_addr: &Address,
    owner_addr: &Address,
    program_id: &Address,
) -> ProgramResult {
    require_authority(p.owner(), owner_addr)?;
    require_pda(
        portfolio_addr,
        program_id,
        &[PORTFOLIO_SEED, owner_addr.as_ref()],
        p.bump(),
    )
}

#[inline(always)]
pub(crate) fn take_opt_u8(cur: &mut IxCursor<'_>) -> Result<FixedOption<u8>, ProgramError> {
    Ok(if cur.take::<bool>()? {
        FixedOption::some(cur.take::<u8>()?)
    } else {
        FixedOption::none()
    })
}

#[inline(always)]
pub(crate) fn unpack_opt_u8(opt: FixedOption<u8>) -> (bool, u8) {
    opt.into_inner().map_or((false, 0), |v| (true, v))
}

/// Strictly validate an SPL Token account via `pinocchio_token::state::Account::from_account_view`.
///
/// Rejects non-SPL-Token accounts, Token-2022 accounts/TLVs (`len != 165`), uninitialized or
/// frozen accounts, wrong mint/owner, and (when `forbid_authorities` is set) any delegate or
/// close authority.
#[inline(never)]
pub(crate) fn validate_spl_token_account(
    account: &AccountView,
    expected_mint: &Address,
    expected_owner: &Address,
    forbid_authorities: bool,
) -> Result<u64, ProgramError> {
    let tok = pinocchio_token::state::Account::from_account_view(account)?;
    if tok.state()? != pinocchio_token::state::AccountState::Initialized {
        return Err(ProgramError::InvalidAccountData);
    }
    if !address_eq(tok.mint(), expected_mint) {
        return Err(ProgramError::InvalidAccountData);
    }
    if !address_eq(tok.owner(), expected_owner) {
        return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
    }
    if forbid_authorities && (tok.has_delegate() || tok.has_close_authority()) {
        return Err(MarketError::VaultHasAuthority.into());
    }
    Ok(tok.amount())
}

/// Validate canonical vault ATA: SPL Token owner, exact 165 B layout, initialized & unfrozen,
/// matching mint & market PDA owner, and zero delegate or close authority.
#[inline(never)]
pub(crate) fn require_vault_ata(
    vault_ata: &AccountView,
    mint: &Address,
    market_addr: &Address,
) -> Result<u64, ProgramError> {
    let _ = require_canonical_pda(
        vault_ata.address(),
        &pinocchio_associated_token_account::ID,
        &[
            market_addr.as_ref(),
            pinocchio_token::ID.as_ref(),
            mint.as_ref(),
        ],
    )?;
    validate_spl_token_account(vault_ata, mint, market_addr, true)
}

#[inline(never)]
pub(crate) fn transfer_into_vault(
    src_ata: &AccountView,
    vault_ata: &AccountView,
    signer: &AccountView,
    mint: &Address,
    market_addr: &Address,
    amount: u64,
) -> ProgramResult {
    let _ = require_vault_ata(vault_ata, mint, market_addr)?;
    if amount == 0 {
        return Ok(());
    }
    let _ = validate_spl_token_account(src_ata, mint, signer.address(), false)?;
    Transfer::new(src_ata, vault_ata, signer, amount).invoke()
}

#[inline(never)]
pub(crate) fn transfer_out_of_vault(
    vault_ata: &AccountView,
    dst_ata: &AccountView,
    dst_owner: &Address,
    market: &AccountView,
    meta: &VaultMeta,
    amount: u64,
) -> ProgramResult {
    let _ = require_vault_ata(vault_ata, &meta.mint, market.address())?;
    if amount == 0 {
        return Ok(());
    }
    let _ = validate_spl_token_account(dst_ata, &meta.mint, dst_owner, false)?;
    let seeds = meta.seeds();
    Transfer::new(vault_ata, dst_ata, market, amount).invoke_signed(&[Signer::from(&seeds)])
}

#[inline(never)]
pub(crate) fn parse_labels_batch<'a>(
    cur: &mut IxCursor<'a>,
    max_count: u8,
) -> Result<(u8, &'a [u8], u32), ProgramError> {
    let count = cur.take::<u8>()?;
    if count > max_count {
        return Err(MarketError::InvalidOutcomeCount.into());
    }
    let start = cur.remaining();
    let mut spare: u32 = if count == 0 { 0 } else { 96 };
    for _ in 0..count {
        let s = take_bounded_str(cur, MAX_LABEL_BYTES)?;
        spare = spare
            .checked_add(s.len() as u32 + 10)
            .ok_or_else(overflow)?;
    }
    Ok((count, &start[..start.len() - cur.remaining().len()], spare))
}

#[inline(always)]
pub(crate) fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ (bytes.len() as u64);
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Checks intra-batch and cross-tx label uniqueness BEFORE `create` / `grow` (0 inner ixs on fail).
/// Uses a `1,024 B` FNV-1a hash table in its own `#[inline(never)]` frame, confirming exact byte
/// equality only on hash match (zero false positives, zero false negatives).
#[inline(never)]
pub(crate) fn check_labels_unique(
    existing: Option<ListRef<'_, Str>>,
    incoming: &[u8],
    incoming_count: u8,
) -> ProgramResult {
    let mut hashes = [0u64; MAX_OUTCOMES as usize];
    let mut existing_len = 0usize;
    if let Some(ref list) = existing {
        for item in list.iter()? {
            if existing_len >= hashes.len() {
                return Err(MarketError::InvalidOutcomeCount.into());
            }
            hashes[existing_len] = fnv1a_64(item?.as_bytes());
            existing_len += 1;
        }
    }
    let mut cur = IxCursor::new(incoming);
    for n in existing_len..(existing_len + usize::from(incoming_count)) {
        if n >= hashes.len() {
            return Err(MarketError::InvalidOutcomeCount.into());
        }
        let s = cur.take_str_u16()?;
        let h = fnv1a_64(s.as_bytes());
        for (j, &prev_h) in hashes[..n].iter().enumerate() {
            if prev_h == h {
                let matched = if j < existing_len {
                    match existing.as_ref() {
                        Some(list) => list.get(j as u32)? == Some(s),
                        None => false,
                    }
                } else {
                    let mut scan = IxCursor::new(incoming);
                    for _ in 0..(j - existing_len) {
                        let _ = scan.take_str_u16()?;
                    }
                    scan.take_str_u16()? == s
                };
                if matched {
                    return Err(MarketError::InvalidOutcome.into());
                }
            }
        }
        hashes[n] = h;
    }
    cur.finish()
}

#[inline(never)]
pub(crate) fn append_labels_and_reserves(
    m: &mut MarketMut<'_>,
    count: u8,
    raw_labels: &[u8],
    fill_value: u64,
) -> ProgramResult {
    let mut rem = usize::from(count);
    let batch = [fill_value; 16];
    {
        let mut res = m.reserves();
        while rem > 0 {
            let n = rem.min(batch.len());
            res.extend(&batch[..n])?;
            rem -= n;
        }
    }
    let mut cur = IxCursor::new(raw_labels);
    let mut labels = m.outcome_labels();
    for _ in 0..count {
        labels.push(cur.take_str_u16()?)?;
    }
    cur.finish()
}

/// Unified streaming `O(N)` FPMM quote over `reserves` with scalar `ending: u128` (zero stack array).
#[inline(never)]
pub(crate) fn stream_fpmm_quote(
    m: &mut MarketMut<'_>,
    outcome: u8,
    step_amount: u64,
    is_buy_yes: bool,
) -> Result<(u64, u128), ProgramError> {
    let r_i = m
        .reserves()
        .get(u32::from(outcome))?
        .ok_or(MarketError::InvalidOutcome)?;
    let mut ending = u128::from(r_i) * SCALE;
    let res = m.reserves();
    for (idx, item) in res.as_ref()?.iter()?.enumerate() {
        let r_j = item?;
        if idx != usize::from(outcome) {
            ending = if is_buy_yes {
                logic::fpmm_buy_step(ending, r_j, step_amount)?.0
            } else {
                logic::fpmm_drain_step(ending, r_j, step_amount)?.0
            };
        }
    }
    Ok((r_i, ending))
}

#[inline(always)]
pub(crate) fn set_or_remove_delta(
    pos: &mut MarketPositionMut<'_>,
    outcome: u8,
    next: i64,
) -> ProgramResult {
    if next == 0 {
        let _ = pos.rb().deltas()?.remove(&outcome)?;
    } else {
        let _ = pos.rb().deltas()?.upsert(&outcome, next)?;
    }
    Ok(())
}

/// 2-pass canonical normalization keeping `deltas.len() < outcome_count` always (`[u8; 128]` stack).
#[inline(never)]
pub(crate) fn normalize_position(
    pos: &mut MarketPositionMut<'_>,
    outcome_count: u8,
) -> ProgramResult {
    let len = pos.rb().deltas()?.len()?;
    if len < u32::from(outcome_count) {
        return Ok(());
    }
    let base = pos.rb().base_shares();
    let (mut min_d, mut min_cnt, mut max_d, mut max_cnt) = (i64::MAX, 0u8, i64::MIN, 0u8);
    {
        let dm = pos.rb().deltas()?;
        for item in dm.as_ref()?.iter()? {
            let (_, d) = item?;
            if d < min_d {
                (min_d, min_cnt) = (d, 1);
            } else if d == min_d {
                min_cnt = min_cnt.saturating_add(1);
            }
            if d > max_d {
                (max_d, max_cnt) = (d, 1);
            } else if d == max_d {
                max_cnt = max_cnt.saturating_add(1);
            }
        }
    }
    let shift = if max_cnt > min_cnt { max_d } else { min_d };
    let (new_base, _) = logic::normalize_shift_pair(base, shift, shift)?;
    let mut zeros = [0u8; MAX_OUTCOMES as usize];
    let mut zlen = 0usize;
    for idx in 0..len {
        let (k, d) = pos
            .rb()
            .deltas()?
            .get_by_index(idx)?
            .ok_or(MarketError::InvalidOutcome)?;
        if d == shift {
            if zlen < zeros.len() {
                zeros[zlen] = k;
                zlen += 1;
            }
        } else {
            let (_, new_d) = logic::normalize_shift_pair(base, d, shift)?;
            pos.rb().deltas()?.upsert(&k, new_d)?;
        }
    }
    pos.set_base_shares(new_base);
    if zlen > 0 {
        pos.rb().deltas()?.remove_sorted(&zeros[..zlen])?;
    }
    Ok(())
}
