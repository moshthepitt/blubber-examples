//! Single-PDA AI-agent smart account + guardian multisig built with Pinocchio
//! and Blubber v0.5.
//!
//! Shows:
//! - True 3-level recursive nesting inside one PDA:
//!   `AgentWallet` -> `sessions: Map<Address, AgentSession>` -> `AgentSession` ->
//!   `mint_limits: Map<Address, SpendWindow>` + `allowed_programs: List<Address>` + `label: Str`
//! - Guardian-multisig escalation queue (`Map<u64, Proposal>`) with `calldata: List<u8>`
//!   (`b.byteList()` -> `Uint8Array` in TypeScript) and epoch-based stale proposal invalidation
//! - In-place `SpendWindow` updates on `AgentSpend` with zero resize and zero heap allocation
//! - Pre-resize auth checks (`pinocchio::read_unchecked` before `Grow::Spare`) and post-CPI
//!   full validation (`pinocchio::read`) after SPL Token transfers
//! - Verus (`--no-cheating`) formal verification directly on `src/logic.rs`

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{
    AgentSession, AgentSessionEdit, AgentSessionInit, AgentSessionRef, AgentWallet,
    AgentWalletEdit, AgentWalletInit, AgentWalletView, Proposal, ProposalEdit, ProposalInit,
    ProposalRef, ProposalStatus, SessionStatus, SpendWindow,
};

use blubber::pinocchio::{self, Grow, Payer};
use blubber::pinocchio_sdk::{
    address::address_eq,
    cpi::{Seed, Signer},
    error::ProgramError,
    sysvars::{clock::Clock, Sysvar},
    AccountView, Address, ProgramResult,
};
use blubber::{ErrorKind, FixedOption, ListRef};
use pinocchio_guard::{
    require_authority, require_canonical_pda, require_distinct, require_eof,
    require_pda_address_with_bump, require_program, require_signer, require_spl_token_account,
    take_address, take_bool, take_i64, take_str, take_u16, take_u64, take_u8,
    trim_with_safe_refund,
};
use pinocchio_token::instructions::Transfer;

use logic::{
    PolicyError, SpendWindowState, MAX_ALLOWED_PROGRAMS, MAX_CALLDATA_BYTES, MAX_GUARDIANS,
    MAX_LABEL_BYTES, MAX_MEMO_BYTES, MAX_MINT_LIMITS, MAX_PRUNE_PER_IX,
};

/// PDA seed prefix for every `AgentWallet` account (`[WALLET_SEED, owner, salt_le]`).
pub const WALLET_SEED: &[u8] = b"agent_wallet";
/// Initial spare bytes reserved on wallet creation to absorb early session/proposal writes.
pub const INITIAL_SPARE_BYTES: u32 = 512;

#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::program_entrypoint!(process_instruction, 6);
#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::no_allocator!();
#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::nostd_panic_handler!();

/// Program custom error codes (disjoint from Blubber's `0xB101..=0xB122` and examples 01..04).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentError {
    WalletPaused = 0x5001,
    InvalidGuardianConfig = 0x5002,
    DuplicateEntry = 0x5003,
    InvalidSpendWindow = 0x5004,
    SessionNotFound = 0x5005,
    SessionInactive = 0x5006,
    SessionExpired = 0x5007,
    ProgramNotAllowed = 0x5008,
    MintNotAllowed = 0x5009,
    ZeroAmount = 0x500A,
    ExceedsPerTxCap = 0x500B,
    ExceedsWindowCap = 0x500C,
    ProposalNotFound = 0x500D,
    ProposalNotPending = 0x500E,
    ProposalExpired = 0x500F,
    StaleProposalEpoch = 0x5010,
    AlreadyApproved = 0x5011,
    InsufficientApprovals = 0x5012,
    DestinationMismatch = 0x5013,
    WalletNotEmpty = 0x5014,
    TooManyEscalations = 0x5015,
}

impl From<AgentError> for ProgramError {
    fn from(err: AgentError) -> Self {
        ProgramError::Custom(err as u32)
    }
}

fn map_policy_err(err: PolicyError) -> blubber::Error {
    match err {
        PolicyError::WalletPaused => ProgramError::from(AgentError::WalletPaused).into(),
        PolicyError::InvalidGuardianConfig => {
            ProgramError::from(AgentError::InvalidGuardianConfig).into()
        }
        PolicyError::InvalidSpendWindow => {
            ProgramError::from(AgentError::InvalidSpendWindow).into()
        }
        PolicyError::SessionInactive => ProgramError::from(AgentError::SessionInactive).into(),
        PolicyError::SessionExpired => ProgramError::from(AgentError::SessionExpired).into(),
        PolicyError::ProgramNotAllowed => ProgramError::from(AgentError::ProgramNotAllowed).into(),
        PolicyError::ZeroAmount => ProgramError::from(AgentError::ZeroAmount).into(),
        PolicyError::ExceedsPerTxCap => ProgramError::from(AgentError::ExceedsPerTxCap).into(),
        PolicyError::ExceedsWindowCap => ProgramError::from(AgentError::ExceedsWindowCap).into(),
        PolicyError::Unauthorized => ErrorKind::Unauthorized.into(),
        PolicyError::ProposalNotPending => {
            ProgramError::from(AgentError::ProposalNotPending).into()
        }
        PolicyError::ProposalExpired => ProgramError::from(AgentError::ProposalExpired).into(),
        PolicyError::StaleProposalEpoch => {
            ProgramError::from(AgentError::StaleProposalEpoch).into()
        }
        PolicyError::AlreadyApproved => ProgramError::from(AgentError::AlreadyApproved).into(),
        PolicyError::InsufficientApprovals => {
            ProgramError::from(AgentError::InsufficientApprovals).into()
        }
        PolicyError::TooManyEscalations => {
            ProgramError::from(AgentError::TooManyEscalations).into()
        }
        PolicyError::Overflow => ErrorKind::ArithmeticOverflow.into(),
    }
}

fn to_window_state(w: SpendWindow) -> SpendWindowState {
    SpendWindowState {
        per_tx_cap: w.per_tx_cap,
        window_cap: w.window_cap,
        window_secs: w.window_secs,
        window_start: w.window_start,
        window_spent: w.window_spent,
    }
}

fn from_window_state(w: SpendWindowState) -> SpendWindow {
    SpendWindow {
        per_tx_cap: w.per_tx_cap,
        window_cap: w.window_cap,
        window_secs: w.window_secs,
        window_start: w.window_start,
        window_spent: w.window_spent,
    }
}

/// Entrypoint handling twelve instructions:
/// - `0`: `InitWallet { salt, threshold, guardians }`
/// - `1`: `RegisterSession { agent, expires_at, active, label, allowed_programs, mint_limits }`
/// - `2`: `RevokeSession { agent }`
/// - `3`: `AgentSpend { mint, amount }`
/// - `4`: `ProposeEscalation { mint, destination, amount, expires_at, memo, calldata }`
/// - `5`: `ApproveEscalation { proposal_id }`
/// - `6`: `ExecuteEscalation { proposal_id }`
/// - `7`: `UpdateGuardians { new_threshold, guardians }`
/// - `8`: `PruneProposals`
/// - `9`: `SetPaused { paused }`
/// - `10`: `CloseWallet`
/// - `11`: `RejectEscalation { proposal_id }`
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let (&opcode, payload) = data
        .split_first()
        .ok_or(ProgramError::InvalidInstructionData)?;
    match opcode {
        0 => ix_init_wallet(program_id, accounts, payload),
        1 => ix_register_session(program_id, accounts, payload),
        2 => ix_revoke_session(program_id, accounts, payload),
        3 => ix_agent_spend(program_id, accounts, payload),
        4 => ix_propose_escalation(program_id, accounts, payload),
        5 => ix_approve_escalation(program_id, accounts, payload),
        6 => ix_execute_escalation(program_id, accounts, payload),
        7 => ix_update_guardians(program_id, accounts, payload),
        8 => ix_prune_proposals(program_id, accounts, payload),
        9 => ix_set_paused(program_id, accounts, payload),
        10 => ix_close_wallet(program_id, accounts, payload),
        11 => ix_reject_escalation(program_id, accounts, payload),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(always)]
fn verify_wallet_pda(
    wallet_addr: &Address,
    owner: &Address,
    salt: u64,
    vault_bump: u8,
    program_id: &Address,
) -> Result<(), blubber::Error> {
    let salt_bytes = salt.to_le_bytes();
    let bump = [vault_bump];
    require_pda_address_with_bump(
        wallet_addr,
        &[WALLET_SEED, owner.as_ref(), &salt_bytes, &bump],
        program_id,
    )?;
    Ok(())
}

#[inline(always)]
fn list_contains_address(
    list: ListRef<'_, Address>,
    target: &Address,
) -> Result<bool, blubber::Error> {
    for item in list.iter() {
        let addr = item?;
        if address_eq(&addr, target) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[inline(always)]
fn is_owner_or_guardian(
    owner: &Address,
    guardians: ListRef<'_, Address>,
    signer: &Address,
) -> Result<bool, blubber::Error> {
    if address_eq(owner, signer) {
        return Ok(true);
    }
    list_contains_address(guardians, signer)
}

#[inline(always)]
fn take_bytes(input: &[u8], max_bytes: usize) -> Result<(&[u8], &[u8]), ProgramError> {
    let (len, rest) = take_u16(input)?;
    let len = usize::from(len);
    if len > max_bytes || rest.len() < len {
        return Err(ProgramError::InvalidInstructionData);
    }
    Ok(rest.split_at(len))
}

/// Parse a count-prefixed array of unique 32-byte addresses directly from raw bytes
/// without allocating a stack array (keeping SBF stack frames small).
#[inline(never)]
fn take_unique_addresses(input: &[u8], max_count: u8) -> Result<(u8, &[u8], &[u8]), ProgramError> {
    let (count, rest) = take_u8(input)?;
    if count > max_count {
        return Err(ProgramError::InvalidInstructionData);
    }
    let byte_len = usize::from(count) * 32;
    if rest.len() < byte_len {
        return Err(ProgramError::InvalidInstructionData);
    }
    let (raw, tail) = rest.split_at(byte_len);
    for i in 0..usize::from(count) {
        let a = &raw[i * 32..(i + 1) * 32];
        for j in (i + 1)..usize::from(count) {
            let b = &raw[j * 32..(j + 1) * 32];
            if a == b {
                return Err(AgentError::DuplicateEntry.into());
            }
        }
    }
    Ok((count, raw, tail))
}

/// Parse and validate `limits_count` entries of `(mint: Address, per_tx_cap: u64, window_cap: u64, window_secs: i64)`
/// directly from raw payload bytes (56 bytes each), verifying uniqueness and `SpendWindow` invariants.
#[inline(never)]
fn take_unique_spend_limits(input: &[u8]) -> Result<(u8, &[u8], &[u8]), ProgramError> {
    const ENTRY_BYTES: usize = 32 + 8 + 8 + 8;
    let (count, rest) = take_u8(input)?;
    if count > MAX_MINT_LIMITS {
        return Err(ProgramError::InvalidInstructionData);
    }
    let byte_len = usize::from(count) * ENTRY_BYTES;
    if rest.len() < byte_len {
        return Err(ProgramError::InvalidInstructionData);
    }
    let (raw, tail) = rest.split_at(byte_len);
    for i in 0..usize::from(count) {
        let entry = &raw[i * ENTRY_BYTES..(i + 1) * ENTRY_BYTES];
        let (_, r) = take_address(entry)?;
        let (per_tx_cap, r) = take_u64(r)?;
        let (window_cap, r) = take_u64(r)?;
        let (window_secs, _) = take_i64(r)?;
        logic::validate_spend_window(per_tx_cap, window_cap, window_secs)
            .map_err(|_| ProgramError::from(AgentError::InvalidSpendWindow))?;
        for j in (i + 1)..usize::from(count) {
            let other = &raw[j * ENTRY_BYTES..j * ENTRY_BYTES + 32];
            if &entry[..32] == other {
                return Err(AgentError::DuplicateEntry.into());
            }
        }
    }
    Ok((count, raw, tail))
}

/// Validate destination SPL Token account: owned by SPL Token, initialized, not frozen, matching `mint`.
#[inline(never)]
fn require_spl_token_destination(
    account: &AccountView,
    expected_mint: &Address,
) -> Result<(), ProgramError> {
    if !account.owned_by(&pinocchio_token::ID) {
        return Err(ProgramError::IllegalOwner);
    }
    let state = pinocchio_token::state::Account::from_account_view(account)?;
    if !state.is_initialized() || state.is_frozen() {
        return Err(ProgramError::InvalidAccountData);
    }
    if !address_eq(state.mint(), expected_mint) {
        return Err(ProgramError::InvalidAccountData);
    }
    Ok(())
}

struct WalletPdaAuth {
    owner: Address,
    salt: u64,
    vault_bump: u8,
}

/// Signed SPL Token transfer from `wallet_token` (owned by `AgentWallet` PDA) to `destination_token`,
/// followed by a full checked `pinocchio::read::<AgentWallet>` post-CPI verification.
#[inline(never)]
fn execute_wallet_token_transfer(
    program_id: &Address,
    wallet: &AccountView,
    wallet_token: &AccountView,
    destination_token: &AccountView,
    auth: WalletPdaAuth,
    mint: &Address,
    amount: u64,
) -> ProgramResult {
    let wallet_addr = *wallet.address();
    let balance = require_spl_token_account(wallet_token, mint, &wallet_addr)?;
    require_spl_token_destination(destination_token, mint)?;
    if balance < amount {
        return Err(ProgramError::InsufficientFunds);
    }

    let salt_bytes = auth.salt.to_le_bytes();
    let bump_slice = [auth.vault_bump];
    let seeds = [
        Seed::from(WALLET_SEED),
        Seed::from(auth.owner.as_ref()),
        Seed::from(salt_bytes.as_slice()),
        Seed::from(&bump_slice),
    ];
    let signer = Signer::from(&seeds);
    Transfer::new(wallet_token, destination_token, wallet, amount).invoke_signed(&[signer])?;

    // Re-check the full Blubber encoding after the external CPI returns.
    pinocchio::read::<AgentWallet>(wallet, program_id, |_| Ok(()))?;
    Ok(())
}

#[inline(never)]
fn ix_init_wallet(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [wallet, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (salt, rest) = take_u64(payload)?;
    let (threshold, rest) = take_u8(rest)?;
    let (guardians_count, guardians_raw, rest) = take_unique_addresses(rest, MAX_GUARDIANS)?;
    require_eof(rest)?;
    logic::validate_guardian_config(threshold, guardians_count)
        .map_err(|_| ProgramError::from(AgentError::InvalidGuardianConfig))?;

    let owner_addr = *require_signer(owner)?;
    require_distinct(wallet, owner)?;
    require_distinct(wallet, payer)?;
    require_program(system_program, &pinocchio_system::ID)?;
    let salt_bytes = salt.to_le_bytes();
    let vault_bump = require_canonical_pda(
        wallet,
        &[WALLET_SEED, owner_addr.as_ref(), &salt_bytes],
        program_id,
    )?;
    let bump_slice = [vault_bump];
    let wallet_seeds: [&[u8]; 4] = [WALLET_SEED, owner_addr.as_ref(), &salt_bytes, &bump_slice];
    let spare = INITIAL_SPARE_BYTES + u32::from(guardians_count) * 32;

    pinocchio::create::<AgentWallet>(
        wallet,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        spare,
        Some(&wallet_seeds),
        AgentWalletInit {
            owner: owner_addr,
            salt,
            vault_bump,
            threshold,
            guardian_epoch: 1,
            next_proposal_id: 1,
            paused: false,
            active_sessions: 0,
            active_escalations: 0,
            guardians: &[],
            sessions: &[],
            escalations: &[],
        },
    )?;

    // Populate guardians in place using the pre-reserved spare capacity (zero stack array).
    pinocchio::edit_unchecked::<AgentWallet>(wallet, program_id, Grow::None, |w| {
        let mut cursor = guardians_raw;
        for _ in 0..usize::from(guardians_count) {
            let (addr, next) = take_address(cursor)?;
            cursor = next;
            w.guardians().push(addr)?;
        }
        Ok(())
    })?;
    Ok(())
}

#[inline(never)]
fn ix_register_session(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [wallet, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (agent, rest) = take_address(payload)?;
    let (has_expiry, rest) = take_bool(rest)?;
    let (expires_at, rest) = if has_expiry {
        let (ts, rest) = take_i64(rest)?;
        (FixedOption::some(ts), rest)
    } else {
        (FixedOption::none(), rest)
    };
    let (active, rest) = take_bool(rest)?;
    let (label, rest) = take_str(rest, MAX_LABEL_BYTES)?;
    let (programs_count, programs_raw, rest) = take_unique_addresses(rest, MAX_ALLOWED_PROGRAMS)?;
    let (limits_count, limits_raw, rest) = take_unique_spend_limits(rest)?;
    require_eof(rest)?;

    let owner_addr = *require_signer(owner)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, owner)?;
    require_distinct(wallet, payer)?;
    require_program(system_program, &pinocchio_system::ID)?;
    let now = Clock::get()?.unix_timestamp;
    let status = if active {
        SessionStatus::Active
    } else {
        SessionStatus::Suspended { suspended_at: now }
    };

    // Authorize owner, verify PDA, and check pause state BEFORE `Grow::Spare` resize/CPI.
    pinocchio::read_unchecked::<AgentWallet>(wallet, program_id, |w| {
        require_authority(w.owner(), &owner_addr)?;
        verify_wallet_pda(
            &wallet_addr,
            &owner_addr,
            w.salt(),
            w.vault_bump(),
            program_id,
        )?;
        if w.paused()? {
            return Err(ProgramError::from(AgentError::WalletPaused).into());
        }
        Ok(())
    })?;

    let headroom = logic::register_session_headroom(label.len(), programs_count, limits_count);

    pinocchio::edit_unchecked::<AgentWallet>(
        wallet,
        program_id,
        Grow::Spare {
            bytes: headroom,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        },
        |w| {
            let _ = w.sessions().insert(
                agent,
                AgentSessionInit {
                    expires_at,
                    status,
                    label,
                    allowed_programs: &[],
                    mint_limits: &[],
                },
            )?;
            if programs_count > 0 {
                let mut progs = w.sessions().at_mut(&agent)?.into_allowed_programs()?;
                let mut cursor = programs_raw;
                for _ in 0..usize::from(programs_count) {
                    let (prog, next) = take_address(cursor)?;
                    cursor = next;
                    progs.push(prog)?;
                }
            }
            if limits_count > 0 {
                let mut limits = w.sessions().at_mut(&agent)?.into_mint_limits()?;
                let mut cursor = limits_raw;
                for _ in 0..usize::from(limits_count) {
                    let (mint, r) = take_address(cursor)?;
                    let (per_tx_cap, r) = take_u64(r)?;
                    let (window_cap, r) = take_u64(r)?;
                    let (window_secs, next) = take_i64(r)?;
                    cursor = next;
                    let win = logic::validate_spend_window(per_tx_cap, window_cap, window_secs)
                        .map_err(map_policy_err)?;
                    let _ = limits.insert(mint, from_window_state(win))?;
                }
            }
            let session_count = w.sessions().len()?;
            w.set_active_sessions(session_count);
            Ok(())
        },
    )?;
    Ok(())
}

#[inline(never)]
fn ix_revoke_session(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [wallet, authority, recipient] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (agent, rest) = take_address(payload)?;
    require_eof(rest)?;

    let auth_addr = *require_signer(authority)?;
    let wallet_addr = *wallet.address();
    let recipient_addr = *recipient.address();
    require_distinct(wallet, authority)?;
    require_distinct(wallet, recipient)?;

    pinocchio::edit_unchecked::<AgentWallet>(wallet, program_id, Grow::None, |w| {
        let owner = w.owner();
        verify_wallet_pda(&wallet_addr, &owner, w.salt(), w.vault_bump(), program_id)?;
        // Owner or any guardian may immediately revoke a session; freed rent always returns to owner.
        if !is_owner_or_guardian(&owner, w.guardians().as_ref()?, &auth_addr)? {
            return Err(ErrorKind::Unauthorized.into());
        }
        require_authority(owner, &recipient_addr)?;
        if w.sessions().remove(&agent)?.is_none() {
            return Err(ProgramError::from(AgentError::SessionNotFound).into());
        }
        let session_count = w.sessions().len()?;
        w.set_active_sessions(session_count);
        Ok(())
    })?;

    trim_with_safe_refund::<AgentWallet>(wallet, program_id, recipient)?;
    Ok(())
}

#[inline(never)]
fn ix_agent_spend(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [wallet, agent, wallet_token, destination_token, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (mint, rest) = take_address(payload)?;
    let (amount, rest) = take_u64(rest)?;
    require_eof(rest)?;

    let agent_addr = *require_signer(agent)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, agent)?;
    require_distinct(wallet_token, destination_token)?;
    require_program(token_program, &pinocchio_token::ID)?;

    let now = Clock::get()?.unix_timestamp;

    // Commit updated rolling SpendWindow state BEFORE the SPL Token CPI (`Grow::None`).
    let (owner, salt, vault_bump) =
        pinocchio::edit_unchecked_with::<AgentWallet, _>(wallet, program_id, Grow::None, |w| {
            let owner = w.owner();
            let salt = w.salt();
            let vault_bump = w.vault_bump();
            verify_wallet_pda(&wallet_addr, &owner, salt, vault_bump, program_id)?;
            let paused = w.paused()?;

            let mut session = w.sessions().at_mut(&agent_addr).map_err(|e| match e {
                blubber::Error::Fault {
                    kind: ErrorKind::MissingKey,
                    ..
                } => ProgramError::from(AgentError::SessionNotFound).into(),
                _ => e,
            })?;
            let is_active = matches!(session.status()?, SessionStatus::Active);
            let (has_expiry, expires_at) = match session.expires_at()?.into_inner() {
                Some(ts) => (true, ts),
                None => (false, 0),
            };
            let program_allowed =
                list_contains_address(session.allowed_programs()?.as_ref()?, &pinocchio_token::ID)?;

            let mut limits = session.into_mint_limits()?.fixed_mut()?;
            let mut win_cell = limits
                .get_mut(&mint)?
                .ok_or(ProgramError::from(AgentError::MintNotAllowed))?;
            let current = win_cell.get()?;
            let next = logic::plan_agent_spend(
                paused,
                is_active,
                has_expiry,
                expires_at,
                program_allowed,
                to_window_state(current),
                amount,
                now,
            )
            .map_err(map_policy_err)?;
            win_cell.set(from_window_state(next));

            Ok((owner, salt, vault_bump))
        })?;

    execute_wallet_token_transfer(
        program_id,
        wallet,
        wallet_token,
        destination_token,
        WalletPdaAuth {
            owner,
            salt,
            vault_bump,
        },
        &mint,
        amount,
    )
}

#[inline(never)]
fn ix_propose_escalation(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [wallet, proposer, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (mint, rest) = take_address(payload)?;
    let (destination, rest) = take_address(rest)?;
    let (amount, rest) = take_u64(rest)?;
    let (expires_at, rest) = take_i64(rest)?;
    let (memo, rest) = take_str(rest, MAX_MEMO_BYTES)?;
    let (calldata, rest) = take_bytes(rest, MAX_CALLDATA_BYTES)?;
    require_eof(rest)?;

    let proposer_addr = *require_signer(proposer)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, proposer)?;
    require_distinct(wallet, payer)?;
    require_program(system_program, &pinocchio_system::ID)?;
    let now = Clock::get()?.unix_timestamp;

    // Authorize proposer, check pause, queue cap (`MAX_ESCALATIONS`), amount, and expiry BEFORE `Grow::Spare`.
    pinocchio::read_unchecked::<AgentWallet>(wallet, program_id, |w| {
        let owner = w.owner();
        verify_wallet_pda(&wallet_addr, &owner, w.salt(), w.vault_bump(), program_id)?;
        let paused = w.paused()?;
        let is_authorized = if is_owner_or_guardian(&owner, w.guardians()?, &proposer_addr)? {
            true
        } else if let Some(sess) = w.sessions()?.get(&proposer_addr)? {
            let active = matches!(sess.status()?, SessionStatus::Active);
            let not_expired = sess.expires_at()?.into_inner().is_none_or(|ts| now <= ts);
            active && not_expired
        } else {
            false
        };
        let escalations_len = u32::try_from(w.escalations()?.len()).unwrap_or(u32::MAX);
        logic::check_can_propose(
            paused,
            is_authorized,
            escalations_len,
            amount,
            now,
            expires_at,
        )
        .map_err(map_policy_err)?;
        let _ = logic::next_proposal_id(w.next_proposal_id()).map_err(map_policy_err)?;
        Ok(())
    })?;

    let headroom = logic::propose_escalation_headroom(memo.len(), calldata.len());

    pinocchio::edit_unchecked::<AgentWallet>(
        wallet,
        program_id,
        Grow::Spare {
            bytes: headroom,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        },
        |w| {
            let proposal_id = w.next_proposal_id();
            let next_id = logic::next_proposal_id(proposal_id).map_err(map_policy_err)?;
            let epoch = w.guardian_epoch();
            w.set_next_proposal_id(next_id);
            let _ = w.escalations().insert(
                proposal_id,
                ProposalInit {
                    proposer: proposer_addr,
                    epoch,
                    expires_at,
                    amount,
                    mint,
                    destination,
                    status: ProposalStatus::Pending,
                    memo,
                    approvals: &[],
                    calldata,
                },
            )?;
            let count = w.escalations().len()?;
            w.set_active_escalations(count);
            Ok(())
        },
    )?;
    Ok(())
}

#[inline(never)]
fn ix_approve_escalation(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [wallet, guardian, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (proposal_id, rest) = take_u64(payload)?;
    require_eof(rest)?;

    let guardian_addr = *require_signer(guardian)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, guardian)?;
    require_distinct(wallet, payer)?;
    require_program(system_program, &pinocchio_system::ID)?;
    let now = Clock::get()?.unix_timestamp;

    // Authorize guardian and validate proposal state BEFORE `Grow::Spare`.
    pinocchio::read_unchecked::<AgentWallet>(wallet, program_id, |w| {
        verify_wallet_pda(
            &wallet_addr,
            &w.owner(),
            w.salt(),
            w.vault_bump(),
            program_id,
        )?;
        let paused = w.paused()?;
        let is_guardian = list_contains_address(w.guardians()?, &guardian_addr)?;
        let proposal = w
            .escalations()?
            .get(&proposal_id)?
            .ok_or(ProgramError::from(AgentError::ProposalNotFound))?;
        let is_pending = matches!(proposal.status()?, ProposalStatus::Pending);
        let already_approved = list_contains_address(proposal.approvals()?, &guardian_addr)?;
        logic::check_can_approve(
            paused,
            is_guardian,
            is_pending,
            proposal.epoch()?,
            w.guardian_epoch(),
            now,
            proposal.expires_at()?,
            already_approved,
        )
        .map_err(map_policy_err)?;
        Ok(())
    })?;

    pinocchio::edit_unchecked::<AgentWallet>(
        wallet,
        program_id,
        Grow::Spare {
            bytes: 32,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        },
        |w| {
            let mut approvals = w.escalations().at_mut(&proposal_id)?.into_approvals()?;
            approvals.push(guardian_addr)?;
            Ok(())
        },
    )?;
    Ok(())
}

#[inline(never)]
fn ix_execute_escalation(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [wallet, executor, wallet_token, destination_token, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (proposal_id, rest) = take_u64(payload)?;
    require_eof(rest)?;

    let executor_addr = *require_signer(executor)?;
    let wallet_addr = *wallet.address();
    let dest_token_addr = *destination_token.address();
    require_distinct(wallet, executor)?;
    require_distinct(wallet_token, destination_token)?;
    require_program(token_program, &pinocchio_token::ID)?;
    let now = Clock::get()?.unix_timestamp;

    // Verify quorum, mark Executed BEFORE CPI (`Grow::None`).
    let (owner, salt, vault_bump, mint, amount) =
        pinocchio::edit_unchecked_with::<AgentWallet, _>(wallet, program_id, Grow::None, |w| {
            let owner = w.owner();
            let salt = w.salt();
            let vault_bump = w.vault_bump();
            verify_wallet_pda(&wallet_addr, &owner, salt, vault_bump, program_id)?;
            let paused = w.paused()?;
            let wallet_epoch = w.guardian_epoch();
            let threshold = w.threshold();

            let is_authorized =
                is_owner_or_guardian(&owner, w.guardians().as_ref()?, &executor_addr)?;

            let mut proposal = w.escalations().at_mut(&proposal_id).map_err(|e| match e {
                blubber::Error::Fault {
                    kind: ErrorKind::MissingKey,
                    ..
                } => ProgramError::from(AgentError::ProposalNotFound).into(),
                _ => e,
            })?;
            let is_pending = matches!(proposal.status()?, ProposalStatus::Pending);
            let proposal_epoch = proposal.epoch()?;
            let expires_at = proposal.expires_at()?;
            let approvals_len = proposal.approvals()?.len()?;
            let mint = proposal.mint()?;
            let destination = proposal.destination()?;
            let amount = proposal.amount()?;

            logic::check_can_execute(
                paused,
                is_authorized,
                is_pending,
                proposal_epoch,
                wallet_epoch,
                now,
                expires_at,
                approvals_len,
                threshold,
            )
            .map_err(map_policy_err)?;
            if !address_eq(&destination, &dest_token_addr) {
                return Err(ProgramError::from(AgentError::DestinationMismatch).into());
            }

            proposal.set_status(ProposalStatus::Executed { executed_at: now })?;
            Ok((owner, salt, vault_bump, mint, amount))
        })?;

    execute_wallet_token_transfer(
        program_id,
        wallet,
        wallet_token,
        destination_token,
        WalletPdaAuth {
            owner,
            salt,
            vault_bump,
        },
        &mint,
        amount,
    )
}

#[inline(never)]
fn ix_update_guardians(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [wallet, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (new_threshold, rest) = take_u8(payload)?;
    let (guardians_count, guardians_raw, rest) = take_unique_addresses(rest, MAX_GUARDIANS)?;
    require_eof(rest)?;
    logic::validate_guardian_config(new_threshold, guardians_count)
        .map_err(|_| ProgramError::from(AgentError::InvalidGuardianConfig))?;

    let owner_addr = *require_signer(owner)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, owner)?;
    require_distinct(wallet, payer)?;
    require_program(system_program, &pinocchio_system::ID)?;

    // Authorize owner, check epoch overflow, and capture current guardian count BEFORE growth.
    let old_len = pinocchio::read_unchecked_with::<AgentWallet, _>(wallet, program_id, |w| {
        require_authority(w.owner(), &owner_addr)?;
        verify_wallet_pda(
            &wallet_addr,
            &owner_addr,
            w.salt(),
            w.vault_bump(),
            program_id,
        )?;
        let _ = logic::next_guardian_epoch(w.guardian_epoch()).map_err(map_policy_err)?;
        Ok(u32::try_from(w.guardians()?.len()).unwrap_or(u32::MAX))
    })?;

    let new_len = u32::from(guardians_count);
    let grow = if new_len <= old_len {
        Grow::None
    } else {
        Grow::Spare {
            bytes: (new_len - old_len) * 32,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        }
    };
    pinocchio::edit_unchecked::<AgentWallet>(wallet, program_id, grow, |w| {
        let next_epoch = logic::next_guardian_epoch(w.guardian_epoch()).map_err(map_policy_err)?;
        w.set_guardian_epoch(next_epoch);
        w.set_threshold(new_threshold);
        w.guardians().clear()?;
        let mut cursor = guardians_raw;
        for _ in 0..usize::from(guardians_count) {
            let (addr, next) = take_address(cursor)?;
            cursor = next;
            w.guardians().push(addr)?;
        }
        Ok(())
    })?;
    Ok(())
}

#[inline(never)]
fn ix_prune_proposals(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [wallet, authority, recipient] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    require_eof(payload)?;

    let auth_addr = *require_signer(authority)?;
    let wallet_addr = *wallet.address();
    let recipient_addr = *recipient.address();
    require_distinct(wallet, authority)?;
    require_distinct(wallet, recipient)?;
    let now = Clock::get()?.unix_timestamp;

    pinocchio::edit_unchecked::<AgentWallet>(wallet, program_id, Grow::None, |w| {
        let owner = w.owner();
        let wallet_epoch = w.guardian_epoch();
        verify_wallet_pda(&wallet_addr, &owner, w.salt(), w.vault_bump(), program_id)?;
        if !is_owner_or_guardian(&owner, w.guardians().as_ref()?, &auth_addr)? {
            return Err(ErrorKind::Unauthorized.into());
        }
        require_authority(owner, &recipient_addr)?;

        // Bounded reverse cursor drains expired, executed, rejected, and stale-epoch proposals.
        let mut upper: Option<u64> = None;
        let mut pruned = 0usize;
        while pruned < MAX_PRUNE_PER_IX {
            let mut next_target = None;
            {
                let escalations = w.escalations().as_ref()?;
                let iter = match upper.as_ref() {
                    Some(hi) => escalations.range(..hi)?,
                    None => escalations.iter(),
                };
                for item in iter.rev() {
                    let (id, prop) = item?;
                    let is_pending = matches!(prop.status()?, ProposalStatus::Pending);
                    if logic::should_prune_proposal(
                        is_pending,
                        prop.epoch()?,
                        wallet_epoch,
                        now,
                        prop.expires_at()?,
                    ) {
                        next_target = Some(id);
                        break;
                    }
                }
            }
            let Some(id) = next_target else {
                break;
            };
            upper = Some(id);
            let _ = w.escalations().remove(&id)?;
            pruned += 1;
        }
        let count = w.escalations().len()?;
        w.set_active_escalations(count);
        Ok(())
    })?;

    trim_with_safe_refund::<AgentWallet>(wallet, program_id, recipient)?;
    Ok(())
}

#[inline(never)]
fn ix_set_paused(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [wallet, authority] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (paused, rest) = take_bool(payload)?;
    require_eof(rest)?;

    let auth_addr = *require_signer(authority)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, authority)?;

    pinocchio::edit_unchecked::<AgentWallet>(wallet, program_id, Grow::None, |w| {
        let owner = w.owner();
        verify_wallet_pda(&wallet_addr, &owner, w.salt(), w.vault_bump(), program_id)?;
        let is_owner = address_eq(&owner, &auth_addr);
        let is_guardian = if is_owner {
            false
        } else {
            list_contains_address(w.guardians().as_ref()?, &auth_addr)?
        };
        if !logic::can_set_paused(is_owner, is_guardian, paused) {
            return Err(ErrorKind::Unauthorized.into());
        }
        w.set_paused(paused);
        Ok(())
    })?;
    Ok(())
}

#[inline(never)]
fn ix_close_wallet(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [wallet, owner, destination] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    require_eof(payload)?;

    let owner_addr = *require_signer(owner)?;
    let wallet_addr = *wallet.address();
    let dest_addr = *destination.address();
    require_distinct(wallet, owner)?;
    require_distinct(wallet, destination)?;

    pinocchio::read_unchecked::<AgentWallet>(wallet, program_id, |w| {
        let stored_owner = w.owner();
        require_authority(stored_owner, &owner_addr)?;
        require_authority(stored_owner, &dest_addr)?;
        verify_wallet_pda(
            &wallet_addr,
            &stored_owner,
            w.salt(),
            w.vault_bump(),
            program_id,
        )?;
        let sessions_len = u32::try_from(w.sessions()?.len()).unwrap_or(u32::MAX);
        let escalations_len = u32::try_from(w.escalations()?.len()).unwrap_or(u32::MAX);
        if !logic::can_close_wallet(sessions_len, escalations_len) {
            return Err(ProgramError::from(AgentError::WalletNotEmpty).into());
        }
        Ok(())
    })?;
    pinocchio::close::<AgentWallet>(wallet, program_id, destination)?;
    Ok(())
}

#[inline(never)]
fn ix_reject_escalation(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [wallet, authority] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (proposal_id, rest) = take_u64(payload)?;
    require_eof(rest)?;

    let auth_addr = *require_signer(authority)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, authority)?;
    let now = Clock::get()?.unix_timestamp;

    pinocchio::edit_unchecked::<AgentWallet>(wallet, program_id, Grow::None, |w| {
        let owner = w.owner();
        verify_wallet_pda(&wallet_addr, &owner, w.salt(), w.vault_bump(), program_id)?;
        let is_auth = is_owner_or_guardian(&owner, w.guardians().as_ref()?, &auth_addr)?;
        let mut proposal = w.escalations().at_mut(&proposal_id).map_err(|e| match e {
            blubber::Error::Fault {
                kind: ErrorKind::MissingKey,
                ..
            } => ProgramError::from(AgentError::ProposalNotFound).into(),
            _ => e,
        })?;
        let is_pending = matches!(proposal.status()?, ProposalStatus::Pending);
        logic::check_can_reject(is_auth, is_pending).map_err(map_policy_err)?;
        proposal.set_status(ProposalStatus::Rejected { rejected_at: now })?;
        Ok(())
    })?;
    Ok(())
}
