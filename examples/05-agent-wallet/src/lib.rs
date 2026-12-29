//! Single-PDA AI-agent smart account + guardian multisig built with Pinocchio and Blubber.
//!
//! Shows:
//! - True 3-level recursive nesting inside one PDA:
//!   `AgentWallet` -> `sessions: FlatMap<Address, AgentSession>` -> `AgentSession` ->
//!   `mint_limits: FlatMap<Address, SpendWindow>` + `allowed_programs: FlatSet<Address>` + `label: Str`
//! - Sorted unique `FlatSet<Address>` for `guardians`, `allowed_programs`, and `approvals`
//! - Guardian-multisig escalation queue (`FlatMap<u64, Proposal>`) with `calldata: FlatList<u8>`
//!   and epoch-based stale proposal invalidation
//! - In-place `SpendWindow` updates on `AgentSpend` with zero resize and zero heap allocation
//! - Authorise-before-grow (`pinocchio::account().authorize().grow().edit()`) and `cpi_locked`
//!   around SPL Token transfers
//! - Verus (`--no-cheating`) formal verification directly on `src/logic.rs`

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{
    AgentSession, AgentSessionInit, AgentSessionMut, AgentSessionRef, AgentWallet, AgentWalletInit,
    AgentWalletMut, AgentWalletRef, Proposal, ProposalInit, ProposalMut, ProposalRef,
    ProposalStatus, SessionStatus, SpendWindow,
};

use blubber::collections::FlatSetRef;
use blubber::guard::{
    check_spl_token_account, require_authority, require_canonical_pda, require_distinct,
    require_pda_address_with_bump, require_program, require_signer, require_system_program,
    IxCursor,
};
use blubber::pinocchio::{self, Grow, Payer, RefundPolicy, StateAuth};
use blubber::pinocchio_sdk::{
    address::address_eq,
    cpi::{Seed, Signer},
    error::ProgramError,
    sysvars::{clock::Clock, Sysvar},
    AccountView, Address, ProgramResult,
};
use blubber::{ErrorKind, FixedOption};
use pinocchio_token::instructions::Transfer;

use logic::{
    PolicyError, SpendWindowState, MAX_ALLOWED_PROGRAMS, MAX_CALLDATA_BYTES, MAX_GUARDIANS,
    MAX_LABEL_BYTES, MAX_MEMO_BYTES, MAX_MINT_LIMITS, MAX_PRUNE_PER_IX,
};

/// PDA seed prefix for every `AgentWallet` account (`[WALLET_SEED, owner, salt_le]`).
pub const WALLET_SEED: &[u8] = b"agent_wallet";
/// Initial spare bytes reserved on wallet creation to absorb early session/proposal writes.
pub const INITIAL_SPARE_BYTES: u32 = 512;

blubber::entrypoint!(process_instruction, 6);

/// Program custom error codes (disjoint from Blubber's `0xB101..=0xB126` and examples 01..04).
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

fn map_policy_err(err: PolicyError) -> ProgramError {
    match err {
        PolicyError::WalletPaused => AgentError::WalletPaused.into(),
        PolicyError::InvalidGuardianConfig => AgentError::InvalidGuardianConfig.into(),
        PolicyError::InvalidSpendWindow => AgentError::InvalidSpendWindow.into(),
        PolicyError::SessionInactive => AgentError::SessionInactive.into(),
        PolicyError::SessionExpired => AgentError::SessionExpired.into(),
        PolicyError::ProgramNotAllowed => AgentError::ProgramNotAllowed.into(),
        PolicyError::ZeroAmount => AgentError::ZeroAmount.into(),
        PolicyError::ExceedsPerTxCap => AgentError::ExceedsPerTxCap.into(),
        PolicyError::ExceedsWindowCap => AgentError::ExceedsWindowCap.into(),
        PolicyError::Unauthorized => blubber::Error::from(ErrorKind::Unauthorized).into(),
        PolicyError::ProposalNotPending => AgentError::ProposalNotPending.into(),
        PolicyError::ProposalExpired => AgentError::ProposalExpired.into(),
        PolicyError::StaleProposalEpoch => AgentError::StaleProposalEpoch.into(),
        PolicyError::AlreadyApproved => AgentError::AlreadyApproved.into(),
        PolicyError::InsufficientApprovals => AgentError::InsufficientApprovals.into(),
        PolicyError::TooManyEscalations => AgentError::TooManyEscalations.into(),
        PolicyError::Overflow => blubber::Error::from(ErrorKind::ArithmeticOverflow).into(),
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
    let mut cur = IxCursor::new(data);
    match cur.take_u8()? {
        0 => ix_init_wallet(program_id, accounts, cur),
        1 => ix_register_session(program_id, accounts, cur),
        2 => ix_revoke_session(program_id, accounts, cur),
        3 => ix_agent_spend(program_id, accounts, cur),
        4 => ix_propose_escalation(program_id, accounts, cur),
        5 => ix_approve_escalation(program_id, accounts, cur),
        6 => ix_execute_escalation(program_id, accounts, cur),
        7 => ix_update_guardians(program_id, accounts, cur),
        8 => ix_prune_proposals(program_id, accounts, cur),
        9 => ix_set_paused(program_id, accounts, cur),
        10 => ix_close_wallet(program_id, accounts, cur),
        11 => ix_reject_escalation(program_id, accounts, cur),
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
) -> ProgramResult {
    let salt_bytes = salt.to_le_bytes();
    require_pda_address_with_bump(
        wallet_addr,
        program_id,
        &[WALLET_SEED, owner.as_ref(), &salt_bytes],
        vault_bump,
    )
}

#[inline(always)]
fn is_owner_or_guardian(
    owner: &Address,
    guardians: FlatSetRef<'_, Address>,
    signer: &Address,
) -> Result<bool, ProgramError> {
    if address_eq(owner, signer) {
        return Ok(true);
    }
    Ok(guardians.contains(signer)?)
}

#[inline(always)]
fn take_str_max<'a>(cur: &mut IxCursor<'a>, max_bytes: usize) -> Result<&'a str, ProgramError> {
    let s = cur.take_str_u16()?;
    if s.len() > max_bytes {
        return Err(ProgramError::InvalidInstructionData);
    }
    Ok(s)
}

#[inline(always)]
fn take_bytes_max<'a>(cur: &mut IxCursor<'a>, max_bytes: usize) -> Result<&'a [u8], ProgramError> {
    let b = cur.take_bytes_u16()?;
    if b.len() > max_bytes {
        return Err(ProgramError::InvalidInstructionData);
    }
    Ok(b)
}

/// Parse a count-prefixed array of unique 32-byte addresses directly from raw bytes
/// without allocating a stack array (keeping SBF stack frames small).
#[inline(never)]
fn take_unique_addresses<'a>(
    cur: &mut IxCursor<'a>,
    max_count: u8,
) -> Result<(u8, &'a [u8]), ProgramError> {
    let count = cur.take_u8()?;
    if count > max_count {
        return Err(ProgramError::InvalidInstructionData);
    }
    let raw = cur.take_bytes(usize::from(count) * 32)?;
    for i in 0..usize::from(count) {
        let a = &raw[i * 32..(i + 1) * 32];
        for j in (i + 1)..usize::from(count) {
            let b = &raw[j * 32..(j + 1) * 32];
            if a == b {
                return Err(AgentError::DuplicateEntry.into());
            }
        }
    }
    Ok((count, raw))
}

/// Parse and validate `limits_count` entries of `(mint: Address, per_tx_cap: u64, window_cap: u64, window_secs: i64)`
/// directly from raw payload bytes (56 bytes each), verifying uniqueness and `SpendWindow` invariants.
#[inline(never)]
fn take_unique_spend_limits<'a>(cur: &mut IxCursor<'a>) -> Result<(u8, &'a [u8]), ProgramError> {
    const ENTRY_BYTES: usize = 32 + 8 + 8 + 8;
    let count = cur.take_u8()?;
    if count > MAX_MINT_LIMITS {
        return Err(ProgramError::InvalidInstructionData);
    }
    let raw = cur.take_bytes(usize::from(count) * ENTRY_BYTES)?;
    for i in 0..usize::from(count) {
        let entry = &raw[i * ENTRY_BYTES..(i + 1) * ENTRY_BYTES];
        let mut ec = IxCursor::new(entry);
        let _ = ec.take_address()?;
        let per_tx_cap = ec.take_u64()?;
        let window_cap = ec.take_u64()?;
        let window_secs = ec.take_i64()?;
        logic::validate_spend_window(per_tx_cap, window_cap, window_secs)
            .map_err(|_| ProgramError::from(AgentError::InvalidSpendWindow))?;
        for j in (i + 1)..usize::from(count) {
            let other = &raw[j * ENTRY_BYTES..j * ENTRY_BYTES + 32];
            if &entry[..32] == other {
                return Err(AgentError::DuplicateEntry.into());
            }
        }
    }
    Ok((count, raw))
}

struct WalletPdaAuth {
    owner: Address,
    salt: u64,
    vault_bump: u8,
}

/// Signed SPL Token transfer from `wallet_token` (owned by `AgentWallet` PDA) to `destination_token`,
/// wrapped in `cpi_locked` so the account header is locked during the CPI and fully verified on return.
#[inline(never)]
fn execute_wallet_token_transfer(
    program_id: &Address,
    wallet: &mut AccountView,
    wallet_token: &AccountView,
    destination_token: &AccountView,
    auth: WalletPdaAuth,
    mint: &Address,
    amount: u64,
) -> ProgramResult {
    let wallet_addr = *wallet.address();
    let balance =
        check_spl_token_account(wallet_token, &pinocchio_token::ID, mint, Some(&wallet_addr))?;
    let _ = check_spl_token_account(destination_token, &pinocchio_token::ID, mint, None)?;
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
    pinocchio::account::<AgentWallet>(wallet, program_id)
        .skip_auth()
        .cpi_locked(|wallet_view, _lock| {
            Transfer::new(wallet_token, destination_token, wallet_view, amount)
                .invoke_signed(&[signer])
        })
}

#[inline(never)]
fn ix_init_wallet(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [wallet, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let salt = cur.take_u64()?;
    let threshold = cur.take_u8()?;
    let (guardians_count, guardians_raw) = take_unique_addresses(&mut cur, MAX_GUARDIANS)?;
    cur.finish()?;
    logic::validate_guardian_config(threshold, guardians_count)
        .map_err(|_| ProgramError::from(AgentError::InvalidGuardianConfig))?;

    let owner_addr = *require_signer(owner)?;
    require_distinct(wallet, owner)?;
    require_distinct(wallet, payer)?;
    require_system_program(system_program)?;
    let salt_bytes = salt.to_le_bytes();
    let vault_bump = require_canonical_pda(
        wallet,
        program_id,
        &[WALLET_SEED, owner_addr.as_ref(), &salt_bytes],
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
        StateAuth::PdaWithBump {
            seeds_with_bump: &wallet_seeds,
        },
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

    // Populate sorted unique `FlatSet<Address>` guardians using the pre-reserved spare capacity.
    pinocchio::account::<AgentWallet>(wallet, program_id)
        .skip_auth()
        .edit(|mut w| -> ProgramResult {
            let mut gc = IxCursor::new(guardians_raw);
            for _ in 0..usize::from(guardians_count) {
                let addr = gc.take_address()?;
                let _ = w.guardians().insert(addr)?;
            }
            Ok(())
        })
}

#[inline(never)]
fn ix_register_session(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [wallet, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let agent = cur.take_address()?;
    let expires_at = if cur.take_bool()? {
        FixedOption::some(cur.take_i64()?)
    } else {
        FixedOption::none()
    };
    let active = cur.take_bool()?;
    let label = take_str_max(&mut cur, MAX_LABEL_BYTES)?;
    let (programs_count, programs_raw) = take_unique_addresses(&mut cur, MAX_ALLOWED_PROGRAMS)?;
    let (limits_count, limits_raw) = take_unique_spend_limits(&mut cur)?;
    cur.finish()?;

    let owner_addr = *require_signer(owner)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, owner)?;
    require_distinct(wallet, payer)?;
    require_system_program(system_program)?;
    let now = Clock::get()?.unix_timestamp;
    let status = if active {
        SessionStatus::Active
    } else {
        SessionStatus::Suspended { suspended_at: now }
    };
    let headroom = logic::register_session_headroom(label.len(), programs_count, limits_count);

    // Authorise owner, verify PDA, and check pause state before growing.
    pinocchio::account::<AgentWallet>(wallet, program_id)
        .authorize(|w| -> ProgramResult {
            require_authority(w.owner(), &owner_addr)?;
            verify_wallet_pda(
                &wallet_addr,
                &owner_addr,
                w.salt(),
                w.vault_bump(),
                program_id,
            )?;
            if w.paused()? {
                return Err(AgentError::WalletPaused.into());
            }
            Ok(())
        })?
        .grow(Grow::Spare {
            bytes: headroom,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        })?
        .edit(|mut w| -> ProgramResult {
            let _ = w.sessions().upsert(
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
                let mut progs = w.sessions().at_mut(&agent)?.allowed_programs()?;
                let mut pc = IxCursor::new(programs_raw);
                for _ in 0..usize::from(programs_count) {
                    let prog = pc.take_address()?;
                    let _ = progs.insert(prog)?;
                }
            }
            if limits_count > 0 {
                let mut limits = w.sessions().at_mut(&agent)?.mint_limits()?;
                let mut lc = IxCursor::new(limits_raw);
                for _ in 0..usize::from(limits_count) {
                    let mint = lc.take_address()?;
                    let per_tx_cap = lc.take_u64()?;
                    let window_cap = lc.take_u64()?;
                    let window_secs = lc.take_i64()?;
                    let win = logic::validate_spend_window(per_tx_cap, window_cap, window_secs)
                        .map_err(map_policy_err)?;
                    let _ = limits.upsert(mint, from_window_state(win))?;
                }
            }
            let session_count = w.sessions().len()?;
            w.set_active_sessions(session_count);
            Ok(())
        })
}

#[inline(never)]
fn ix_revoke_session(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [wallet, authority, recipient] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let agent = cur.take_address()?;
    cur.finish()?;

    let auth_addr = *require_signer(authority)?;
    let wallet_addr = *wallet.address();
    let recipient_addr = *recipient.address();
    require_distinct(wallet, authority)?;
    require_distinct(wallet, recipient)?;

    pinocchio::account::<AgentWallet>(wallet, program_id)
        .authorize(|w| -> ProgramResult {
            let owner = w.owner();
            verify_wallet_pda(&wallet_addr, &owner, w.salt(), w.vault_bump(), program_id)?;
            // Owner or any guardian may immediately revoke a session; freed rent always returns to owner.
            if !is_owner_or_guardian(&owner, w.guardians()?, &auth_addr)? {
                return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
            }
            require_authority(owner, &recipient_addr)
        })?
        .edit(|mut w| -> ProgramResult {
            if !w.sessions().remove(&agent)? {
                return Err(AgentError::SessionNotFound.into());
            }
            let session_count = w.sessions().len()?;
            w.set_active_sessions(session_count);
            Ok(())
        })?;

    pinocchio::account::<AgentWallet>(wallet, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(recipient))?;
    Ok(())
}

#[inline(never)]
fn ix_agent_spend(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [wallet, agent, wallet_token, destination_token, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let mint = cur.take_address()?;
    let amount = cur.take_u64()?;
    cur.finish()?;

    let agent_addr = *require_signer(agent)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, agent)?;
    require_distinct(wallet_token, destination_token)?;
    require_program(token_program, &pinocchio_token::ID)?;

    let now = Clock::get()?.unix_timestamp;

    // Commit updated rolling SpendWindow state before the SPL Token CPI (no resize).
    let (owner, salt, vault_bump) = pinocchio::account::<AgentWallet>(wallet, program_id)
        .authorize(|w| {
            verify_wallet_pda(
                &wallet_addr,
                &w.owner(),
                w.salt(),
                w.vault_bump(),
                program_id,
            )
        })?
        .edit(|mut w| -> Result<(Address, u64, u8), ProgramError> {
            let owner = w.owner();
            let salt = w.salt();
            let vault_bump = w.vault_bump();
            let paused = w.paused()?;

            let mut session = w.sessions().at_mut(&agent_addr).map_err(|e| match e {
                blubber::Error::Fault {
                    kind: ErrorKind::MissingKey,
                    ..
                } => ProgramError::from(AgentError::SessionNotFound),
                other => other.into(),
            })?;
            let is_active = matches!(session.rb().status()?, SessionStatus::Active);
            let (has_expiry, expires_at) = match session.rb().expires_at()?.into_inner() {
                Some(ts) => (true, ts),
                None => (false, 0),
            };
            let program_allowed = session
                .rb()
                .allowed_programs()?
                .contains(&pinocchio_token::ID)?;

            let mut win_cell = session.mint_limits()?.at_mut(&mint).map_err(|e| match e {
                blubber::Error::Fault {
                    kind: ErrorKind::MissingKey,
                    ..
                } => ProgramError::from(AgentError::MintNotAllowed),
                other => other.into(),
            })?;
            let current = win_cell.get();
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
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [wallet, proposer, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let mint = cur.take_address()?;
    let destination = cur.take_address()?;
    let amount = cur.take_u64()?;
    let expires_at = cur.take_i64()?;
    let memo = take_str_max(&mut cur, MAX_MEMO_BYTES)?;
    let calldata = take_bytes_max(&mut cur, MAX_CALLDATA_BYTES)?;
    cur.finish()?;

    let proposer_addr = *require_signer(proposer)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, proposer)?;
    require_distinct(wallet, payer)?;
    require_system_program(system_program)?;
    let now = Clock::get()?.unix_timestamp;
    let headroom = logic::propose_escalation_headroom(memo.len(), calldata.len());

    // Authorise proposer, check pause, queue cap (`MAX_ESCALATIONS`), amount, and expiry before growing.
    pinocchio::account::<AgentWallet>(wallet, program_id)
        .authorize(|w| -> ProgramResult {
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
            let escalations_len = w.escalations()?.len()?;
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
        })?
        .grow(Grow::Spare {
            bytes: headroom,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        })?
        .edit(|mut w| -> ProgramResult {
            let proposal_id = w.next_proposal_id();
            let next_id = logic::next_proposal_id(proposal_id).map_err(map_policy_err)?;
            let epoch = w.guardian_epoch();
            w.set_next_proposal_id(next_id);
            w.escalations().insert(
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
        })
}

#[inline(never)]
fn ix_approve_escalation(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [wallet, guardian, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let proposal_id = cur.take_u64()?;
    cur.finish()?;

    let guardian_addr = *require_signer(guardian)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, guardian)?;
    require_distinct(wallet, payer)?;
    require_system_program(system_program)?;
    let now = Clock::get()?.unix_timestamp;

    // Authorise guardian and validate proposal state before growing.
    pinocchio::account::<AgentWallet>(wallet, program_id)
        .authorize(|w| -> ProgramResult {
            verify_wallet_pda(
                &wallet_addr,
                &w.owner(),
                w.salt(),
                w.vault_bump(),
                program_id,
            )?;
            let paused = w.paused()?;
            let is_guardian = w.guardians()?.contains(&guardian_addr)?;
            let proposal = w
                .escalations()?
                .get(&proposal_id)?
                .ok_or(AgentError::ProposalNotFound)?;
            let is_pending = matches!(proposal.status()?, ProposalStatus::Pending);
            let already_approved = proposal.approvals()?.contains(&guardian_addr)?;
            logic::check_can_approve(
                paused,
                is_guardian,
                is_pending,
                proposal.epoch(),
                w.guardian_epoch(),
                now,
                proposal.expires_at(),
                already_approved,
            )
            .map_err(map_policy_err)
        })?
        .grow(Grow::Spare {
            bytes: 32,
            payer: Payer::Signer {
                payer,
                system_program,
            },
        })?
        .edit(|mut w| -> ProgramResult {
            let mut approvals = w.escalations().at_mut(&proposal_id)?.approvals()?;
            let _ = approvals.insert(guardian_addr)?;
            Ok(())
        })
}

#[inline(never)]
fn ix_execute_escalation(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [wallet, executor, wallet_token, destination_token, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let proposal_id = cur.take_u64()?;
    cur.finish()?;

    let executor_addr = *require_signer(executor)?;
    let wallet_addr = *wallet.address();
    let dest_token_addr = *destination_token.address();
    require_distinct(wallet, executor)?;
    require_distinct(wallet_token, destination_token)?;
    require_program(token_program, &pinocchio_token::ID)?;
    let now = Clock::get()?.unix_timestamp;

    // Verify quorum and mark Executed before the SPL Token CPI (no resize).
    let (owner, salt, vault_bump, mint, amount) =
        pinocchio::account::<AgentWallet>(wallet, program_id)
            .authorize(|w| {
                verify_wallet_pda(
                    &wallet_addr,
                    &w.owner(),
                    w.salt(),
                    w.vault_bump(),
                    program_id,
                )
            })?
            .edit(
                |mut w| -> Result<(Address, u64, u8, Address, u64), ProgramError> {
                    let owner = w.owner();
                    let salt = w.salt();
                    let vault_bump = w.vault_bump();
                    let paused = w.paused()?;
                    let wallet_epoch = w.guardian_epoch();
                    let threshold = w.threshold();

                    let is_authorized =
                        is_owner_or_guardian(&owner, w.guardians().as_ref()?, &executor_addr)?;

                    let mut proposal =
                        w.escalations().at_mut(&proposal_id).map_err(|e| match e {
                            blubber::Error::Fault {
                                kind: ErrorKind::MissingKey,
                                ..
                            } => ProgramError::from(AgentError::ProposalNotFound),
                            other => other.into(),
                        })?;
                    let is_pending = matches!(proposal.rb().status()?, ProposalStatus::Pending);
                    let proposal_epoch = proposal.rb().epoch();
                    let expires_at = proposal.rb().expires_at();
                    let approvals_len = proposal.rb().approvals()?.len()?;
                    let mint = proposal.rb().mint();
                    let destination = proposal.rb().destination();
                    let amount = proposal.rb().amount();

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
                        return Err(AgentError::DestinationMismatch.into());
                    }

                    proposal.set_status(ProposalStatus::Executed { executed_at: now });
                    Ok((owner, salt, vault_bump, mint, amount))
                },
            )?;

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
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [wallet, owner, payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let new_threshold = cur.take_u8()?;
    let (guardians_count, guardians_raw) = take_unique_addresses(&mut cur, MAX_GUARDIANS)?;
    cur.finish()?;
    logic::validate_guardian_config(new_threshold, guardians_count)
        .map_err(|_| ProgramError::from(AgentError::InvalidGuardianConfig))?;

    let owner_addr = *require_signer(owner)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, owner)?;
    require_distinct(wallet, payer)?;
    require_system_program(system_program)?;

    // Authorise owner, check epoch overflow, and capture current guardian count before growth.
    let old_len = pinocchio::account_readonly::<AgentWallet>(wallet, program_id).read(
        |w| -> Result<u32, ProgramError> {
            require_authority(w.owner(), &owner_addr)?;
            verify_wallet_pda(
                &wallet_addr,
                &owner_addr,
                w.salt(),
                w.vault_bump(),
                program_id,
            )?;
            let _ = logic::next_guardian_epoch(w.guardian_epoch()).map_err(map_policy_err)?;
            Ok(w.guardians()?.len()?)
        },
    )?;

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
    pinocchio::account::<AgentWallet>(wallet, program_id)
        .skip_auth()
        .grow(grow)?
        .edit(|mut w| -> ProgramResult {
            let next_epoch =
                logic::next_guardian_epoch(w.guardian_epoch()).map_err(map_policy_err)?;
            w.set_guardian_epoch(next_epoch);
            w.set_threshold(new_threshold);
            w.guardians().clear()?;
            let mut gc = IxCursor::new(guardians_raw);
            for _ in 0..usize::from(guardians_count) {
                let addr = gc.take_address()?;
                let _ = w.guardians().insert(addr)?;
            }
            Ok(())
        })
}

#[inline(never)]
fn ix_prune_proposals(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [wallet, authority, recipient] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let auth_addr = *require_signer(authority)?;
    let wallet_addr = *wallet.address();
    let recipient_addr = *recipient.address();
    require_distinct(wallet, authority)?;
    require_distinct(wallet, recipient)?;
    let now = Clock::get()?.unix_timestamp;

    pinocchio::account::<AgentWallet>(wallet, program_id)
        .authorize(|w| -> ProgramResult {
            let owner = w.owner();
            verify_wallet_pda(&wallet_addr, &owner, w.salt(), w.vault_bump(), program_id)?;
            if !is_owner_or_guardian(&owner, w.guardians()?, &auth_addr)? {
                return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
            }
            require_authority(owner, &recipient_addr)
        })?
        .edit(|mut w| -> ProgramResult {
            let wallet_epoch = w.guardian_epoch();
            // Bounded scan drains expired, executed, rejected, and stale-epoch proposals in batches.
            const BATCH: usize = 16;
            let mut ids = [0u64; BATCH];
            let mut pruned = 0usize;
            while pruned < MAX_PRUNE_PER_IX {
                let mut found = 0usize;
                let limit = (MAX_PRUNE_PER_IX - pruned).min(BATCH);
                {
                    let escalations = w.escalations();
                    let escalations = escalations.as_ref()?;
                    for item in escalations.iter()? {
                        let (id, prop) = item?;
                        let is_pending = matches!(prop.status()?, ProposalStatus::Pending);
                        if logic::should_prune_proposal(
                            is_pending,
                            prop.epoch(),
                            wallet_epoch,
                            now,
                            prop.expires_at(),
                        ) {
                            ids[found] = id;
                            found += 1;
                            if found == limit {
                                break;
                            }
                        }
                    }
                }
                if found == 0 {
                    break;
                }
                for &id in &ids[..found] {
                    let _ = w.escalations().remove(&id)?;
                }
                pruned += found;
            }
            let count = w.escalations().len()?;
            w.set_active_escalations(count);
            Ok(())
        })?;

    pinocchio::account::<AgentWallet>(wallet, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(recipient))?;
    Ok(())
}

#[inline(never)]
fn ix_set_paused(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [wallet, authority] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let paused = cur.take_bool()?;
    cur.finish()?;

    let auth_addr = *require_signer(authority)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, authority)?;

    pinocchio::account::<AgentWallet>(wallet, program_id)
        .authorize(|w| -> ProgramResult {
            let owner = w.owner();
            verify_wallet_pda(&wallet_addr, &owner, w.salt(), w.vault_bump(), program_id)?;
            let is_owner = address_eq(&owner, &auth_addr);
            let is_guardian = if is_owner {
                false
            } else {
                w.guardians()?.contains(&auth_addr)?
            };
            if !logic::can_set_paused(is_owner, is_guardian, paused) {
                return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
            }
            Ok(())
        })?
        .edit(|mut w| -> ProgramResult {
            w.set_paused(paused);
            Ok(())
        })
}

#[inline(never)]
fn ix_close_wallet(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [wallet, owner, destination] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let owner_addr = *require_signer(owner)?;
    let wallet_addr = *wallet.address();
    let dest_addr = *destination.address();
    require_distinct(wallet, owner)?;
    require_distinct(wallet, destination)?;

    pinocchio::account::<AgentWallet>(wallet, program_id)
        .authorize(|w| -> ProgramResult {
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
            let sessions_len = w.sessions()?.len()?;
            let escalations_len = w.escalations()?.len()?;
            if !logic::can_close_wallet(sessions_len, escalations_len) {
                return Err(AgentError::WalletNotEmpty.into());
            }
            Ok(())
        })?
        .close(destination)
}

#[inline(never)]
fn ix_reject_escalation(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [wallet, authority] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let proposal_id = cur.take_u64()?;
    cur.finish()?;

    let auth_addr = *require_signer(authority)?;
    let wallet_addr = *wallet.address();
    require_distinct(wallet, authority)?;
    let now = Clock::get()?.unix_timestamp;

    pinocchio::account::<AgentWallet>(wallet, program_id)
        .authorize(|w| -> ProgramResult {
            let owner = w.owner();
            verify_wallet_pda(&wallet_addr, &owner, w.salt(), w.vault_bump(), program_id)?;
            if !is_owner_or_guardian(&owner, w.guardians()?, &auth_addr)? {
                return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
            }
            Ok(())
        })?
        .edit(|mut w| -> ProgramResult {
            let mut proposal = w.escalations().at_mut(&proposal_id).map_err(|e| match e {
                blubber::Error::Fault {
                    kind: ErrorKind::MissingKey,
                    ..
                } => ProgramError::from(AgentError::ProposalNotFound),
                other => other.into(),
            })?;
            let is_pending = matches!(proposal.rb().status()?, ProposalStatus::Pending);
            logic::check_can_reject(true, is_pending).map_err(map_policy_err)?;
            proposal.set_status(ProposalStatus::Rejected { rejected_at: now });
            Ok(())
        })
}
