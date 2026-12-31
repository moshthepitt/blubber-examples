//! SPL Token allowlist and claim vault built with Pinocchio and Blubber.
//!
//! Shows:
//! - Storing all per-user quotas in one sorted `Map<Address, QuotaEntry>`
//! - Reserving spare bytes on creation and paying elastic growth from a PDA (`Payer::Pda` + `Handle::edit_grow`)
//! - Creating the vault ATA with `CreateIdempotent` inside `cpi_locked` so pre-creating it cannot block setup
//! - Updating state before SPL Token CPIs and wrapping every CPI in `cpi_locked`
//! - Sweeping any unsolicited dust tokens on close so 1-atom dust cannot brick vault closure
//! - Verifying the compiled accounting functions in `src/logic.rs` directly with Verus

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{QuotaEntry, VaultConfig, VaultConfigInit, VaultConfigMut, VaultConfigRef};

use blubber::guard::{
    require_authority, require_canonical_pda, require_distinct, require_pda, require_program,
    require_signer, require_writable, IxCursor,
};
use blubber::pinocchio::{self, Payer};
use blubber::pinocchio_sdk::{
    cpi::{Seed, Signer},
    error::ProgramError,
    sysvars::{clock::Clock, Sysvar},
    AccountView, Address, ProgramResult,
};
use blubber::{ErrorKind, FixedOption};
use pinocchio_associated_token_account::instructions::CreateIdempotent;
use pinocchio_system::instructions::Transfer as SystemTransfer;
use pinocchio_token::instructions::{CloseAccount, Transfer};
use pinocchio_token::state::{Account as TokenAccount, AccountState};

use logic::{AccountingError, QuotaState, VaultTotals};

/// PDA seed prefix for `VaultConfig` (`[VAULT_SEED, authority, mint]`).
pub const VAULT_SEED: &[u8] = b"vault";
/// PDA seed prefix for the System-owned rent payer (`[RENT_PAYER_SEED, vault]`).
pub const RENT_PAYER_SEED: &[u8] = b"rent_payer";
/// Initial spare capacity reserved at creation so initial quota inserts skip `resize`.
pub const INITIAL_SPARE_BYTES: u32 = 256;

blubber::pinocchio::entrypoint!(process_instruction, 10);

/// Program custom error codes (disjoint from Blubber's `0xB101..=0xB126`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultError {
    VaultPaused = 0x2001,
    ZeroAmount = 0x2002,
    QuotaExpired = 0x2003,
    ExceedsQuota = 0x2004,
    BelowClaimed = 0x2005,
    QuotaNotFound = 0x2006,
    VaultNotEmpty = 0x2007,
}

impl From<VaultError> for ProgramError {
    fn from(err: VaultError) -> Self {
        ProgramError::Custom(err as u32)
    }
}

fn map_accounting_err(err: AccountingError) -> ProgramError {
    match err {
        AccountingError::VaultPaused => VaultError::VaultPaused.into(),
        AccountingError::ZeroAmount => VaultError::ZeroAmount.into(),
        AccountingError::QuotaExpired => VaultError::QuotaExpired.into(),
        AccountingError::ExceedsQuota => VaultError::ExceedsQuota.into(),
        AccountingError::BelowClaimed => VaultError::BelowClaimed.into(),
        AccountingError::Overflow => blubber::Error::from(ErrorKind::ArithmeticOverflow).into(),
    }
}

fn to_quota_state(entry: QuotaEntry) -> QuotaState {
    match entry.expires_at.into_inner() {
        Some(ts) => QuotaState {
            max_amount: entry.max_amount,
            claimed: entry.claimed,
            has_expiry: true,
            expires_at: ts,
        },
        None => QuotaState {
            max_amount: entry.max_amount,
            claimed: entry.claimed,
            has_expiry: false,
            expires_at: 0,
        },
    }
}

fn from_quota_state(q: QuotaState) -> QuotaEntry {
    QuotaEntry {
        max_amount: q.max_amount,
        claimed: q.claimed,
        expires_at: if q.has_expiry {
            FixedOption::some(q.expires_at)
        } else {
            FixedOption::none()
        },
    }
}

/// Validate a classic SPL Token account's ownership, initialization, non-frozen state,
/// mint, and owner. When `strict_vault` is true, also rejects any delegate or close authority.
#[inline(never)]
fn require_spl_token_account(
    account: &AccountView,
    expected_mint: &Address,
    expected_owner: &Address,
    strict_vault: bool,
) -> Result<u64, ProgramError> {
    let state = TokenAccount::from_account_view(account)?;
    if state.state()? != AccountState::Initialized {
        return Err(ProgramError::InvalidAccountData);
    }
    if state.mint() != expected_mint {
        return Err(ProgramError::InvalidAccountData);
    }
    if state.owner() != expected_owner {
        return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
    }
    if strict_vault && (state.has_delegate() || state.has_close_authority()) {
        return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
    }
    Ok(state.amount())
}

/// Verify the canonical vault ATA: checks ATA PDA derivation, SPL Token ownership,
/// initialisation, non-frozen state, mint, owner, and rejects any delegate or close authority.
#[inline(never)]
fn require_vault_ata(
    account: &AccountView,
    expected_mint: &Address,
    expected_owner: &Address,
    ata_bump: u8,
) -> Result<u64, ProgramError> {
    require_pda(
        account.address(),
        &pinocchio_associated_token_account::ID,
        &[
            expected_owner.as_ref(),
            pinocchio_token::ID.as_ref(),
            expected_mint.as_ref(),
        ],
        ata_bump,
    )?;
    require_spl_token_account(account, expected_mint, expected_owner, true)
}

/// Entrypoint handling seven instructions:
/// - `0`: `InitVault` (creates `VaultConfig` PDA and idempotent vault SPL Token ATA)
/// - `1`: `UpsertQuota { beneficiary, max_amount, expires_at }` (grows map using PDA rent payer)
/// - `2`: `Claim { amount }` (beneficiary signs, updates accounting, transfers SPL tokens under `cpi_locked`)
/// - `3`: `RevokeQuota { beneficiary }` (removes entry, shrinks and refunds rent to rent payer PDA)
/// - `4`: `PurgeExpired` (removes expired quotas in place, shrinks and refunds rent)
/// - `5`: `SetPaused { paused }` (flips pause flag with no resize or CPI)
/// - `6`: `CloseVault` (requires zero quotas, sweeps any remaining dust to `destination_ata`, closes ATA + vault, returns rent to authority)
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let mut cur = IxCursor::new(data);
    match cur.take::<u8>()? {
        0 => ix_init_vault(program_id, accounts, cur),
        1 => ix_upsert_quota(program_id, accounts, cur),
        2 => ix_claim(program_id, accounts, cur),
        3 => ix_revoke_quota(program_id, accounts, cur),
        4 => ix_purge_expired(program_id, accounts, cur),
        5 => ix_set_paused(program_id, accounts, cur),
        6 => ix_close_vault(program_id, accounts, cur),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn ix_init_vault(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [vault, rent_payer, vault_ata, mint, authority, payer, system_program, token_program, ata_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let mint_addr = *mint.address();
    let vault_addr = *vault.address();
    require_distinct(&[&vault_addr, &authority_addr])?;
    require_distinct(&[&vault_addr, rent_payer.address()])?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_program(ata_program, &pinocchio_associated_token_account::ID)?;
    if !mint.owned_by(&pinocchio_token::ID) {
        return Err(ProgramError::IllegalOwner);
    }

    let vault_pda_seeds: [&[u8]; 3] = [VAULT_SEED, authority_addr.as_ref(), mint_addr.as_ref()];
    let bump = require_canonical_pda(&vault_addr, program_id, &vault_pda_seeds)?;
    let rent_payer_bump = require_canonical_pda(
        rent_payer.address(),
        program_id,
        &[RENT_PAYER_SEED, vault_addr.as_ref()],
    )?;
    let vault_ata_bump = require_canonical_pda(
        vault_ata.address(),
        &pinocchio_associated_token_account::ID,
        &[
            vault_addr.as_ref(),
            pinocchio_token::ID.as_ref(),
            mint_addr.as_ref(),
        ],
    )?;

    let mut vault_h = pinocchio::create::<VaultConfig>(
        vault,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        INITIAL_SPARE_BYTES,
        Some(&vault_pda_seeds),
        VaultConfigInit {
            authority: authority_addr,
            mint: mint_addr,
            bump,
            rent_payer_bump,
            vault_ata_bump,
            paused: false,
            total_allocated: 0,
            total_claimed: 0,
            quotas: &[],
        },
    )?;

    // Idempotent ATA creation inside `cpi_locked`: pre-creating this ATA cannot block vault setup.
    pinocchio::cpi_locked(&mut vault_h, |[vault_view]| {
        CreateIdempotent {
            funding_account: payer,
            account: vault_ata,
            wallet: vault_view,
            mint,
            system_program,
            token_program,
        }
        .invoke()
    })?;

    // Confirm the resulting canonical ATA belongs to our vault PDA and mint with no delegate/close authority.
    let _ = require_vault_ata(vault_ata, &mint_addr, &vault_addr, vault_ata_bump)?;
    Ok(())
}

#[inline(always)]
fn verify_vault_and_rent_payer(
    v: &VaultConfigRef<'_>,
    authority_addr: &Address,
    vault_addr: &Address,
    rent_payer_addr: Option<&Address>,
    program_id: &Address,
) -> ProgramResult {
    require_authority(v.authority(), authority_addr)?;
    let mint_addr = v.mint();
    require_pda(
        vault_addr,
        program_id,
        &[VAULT_SEED, authority_addr.as_ref(), mint_addr.as_ref()],
        v.bump(),
    )?;
    if let Some(rp_addr) = rent_payer_addr {
        require_pda(
            rp_addr,
            program_id,
            &[RENT_PAYER_SEED, vault_addr.as_ref()],
            v.rent_payer_bump(),
        )?;
    }
    Ok(())
}

#[inline(never)]
fn ix_upsert_quota(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [vault, authority, rent_payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let beneficiary = cur.take::<Address>()?;
    let max_amount = cur.take::<u64>()?;
    let has_expiry = cur.take::<bool>()?;
    let expires_at = if has_expiry { cur.take::<i64>()? } else { 0 };
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    let rent_payer_addr = *rent_payer.address();
    require_distinct(&[&vault_addr, &authority_addr])?;
    require_distinct(&[&vault_addr, &rent_payer_addr])?;

    // Open persistent handle, verifying authority and canonical PDAs before any resize or rent CPI.
    let mut rent_payer_bump = 0u8;
    let mut h = pinocchio::open::<VaultConfig>(vault, program_id, |v| {
        verify_vault_and_rent_payer(
            &v,
            &authority_addr,
            &vault_addr,
            Some(&rent_payer_addr),
            program_id,
        )?;
        rent_payer_bump = v.rent_payer_bump();
        Ok(())
    })?;

    let rp_bump_slice = [rent_payer_bump];
    let rp_seeds: [&[u8]; 3] = [RENT_PAYER_SEED, vault_addr.as_ref(), &rp_bump_slice];

    // `edit_grow` preserves the pre-reserved 256 B spare buffer (0 funding CPIs for the
    // first 4 quotas) and funds growth from `rent_payer` via `Payer::Pda` once exceeded.
    h.edit_grow(
        Payer::Pda {
            payer: rent_payer,
            system_program,
            seeds: &rp_seeds,
        },
        |mut v| {
            let totals = VaultTotals {
                total_allocated: v.total_allocated(),
                total_claimed: v.total_claimed(),
            };
            let existing = v.quotas().get(&beneficiary)?.map(to_quota_state);
            let (next_totals, next_quota) =
                logic::plan_upsert_quota(totals, existing, max_amount, has_expiry, expires_at)
                    .map_err(map_accounting_err)?;
            v.set_total_allocated(next_totals.total_allocated);
            v.set_total_claimed(next_totals.total_claimed);
            let _ = v
                .quotas()
                .upsert(&beneficiary, from_quota_state(next_quota))?;
            Ok(())
        },
    )
}

#[inline(never)]
fn ix_claim(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [vault, beneficiary, vault_ata, beneficiary_ata, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let amount = cur.take::<u64>()?;
    cur.finish()?;

    let beneficiary_addr = *require_signer(beneficiary)?;
    let vault_addr = *vault.address();
    require_distinct(&[&vault_addr, &beneficiary_addr])?;
    require_distinct(&[vault_ata.address(), beneficiary_ata.address()])?;
    require_program(token_program, &pinocchio_token::ID)?;

    let now = Clock::get()?.unix_timestamp;

    // Open persistent handle and commit updated Blubber state before calling SPL Token.
    let mut h = pinocchio::open::<VaultConfig>(vault, program_id, |v| {
        let auth = v.authority();
        let mint = v.mint();
        require_pda(
            &vault_addr,
            program_id,
            &[VAULT_SEED, auth.as_ref(), mint.as_ref()],
            v.bump(),
        )
    })?;
    let (authority_addr, mint_addr, bump, vault_ata_bump) = h.edit(|mut v| {
        let authority_addr = v.authority();
        let mint_addr = v.mint();
        let bump = v.bump();
        let vault_ata_bump = v.vault_ata_bump();
        let totals = VaultTotals {
            total_allocated: v.total_allocated(),
            total_claimed: v.total_claimed(),
        };
        let paused = v.paused()?;
        let next_totals = {
            let mut entry_mut = v.quotas().at_mut(&beneficiary_addr).map_err(|e| match e {
                blubber::Error::Fault {
                    kind: ErrorKind::MissingKey,
                    ..
                } => ProgramError::from(VaultError::QuotaNotFound),
                _ => e.into(),
            })?;
            let entry = entry_mut.get()?;
            let (next_totals, next_quota) =
                logic::plan_claim(totals, to_quota_state(entry), amount, now, paused)
                    .map_err(map_accounting_err)?;
            entry_mut.set(from_quota_state(next_quota));
            next_totals
        };
        v.set_total_allocated(next_totals.total_allocated);
        v.set_total_claimed(next_totals.total_claimed);
        Ok((authority_addr, mint_addr, bump, vault_ata_bump))
    })?;

    // Validate canonical vault ATA (owner, mint, no delegate/close authority) and beneficiary token account.
    let vault_balance = require_vault_ata(vault_ata, &mint_addr, &vault_addr, vault_ata_bump)?;
    let _ = require_spl_token_account(beneficiary_ata, &mint_addr, &beneficiary_addr, false)?;
    if vault_balance < amount {
        return Err(ProgramError::InsufficientFunds);
    }

    // Lock the account header across the external SPL Token CPI and verify it on return.
    let bump_slice = [bump];
    let seeds = [
        Seed::from(VAULT_SEED),
        Seed::from(authority_addr.as_ref()),
        Seed::from(mint_addr.as_ref()),
        Seed::from(&bump_slice),
    ];
    let signer = Signer::from(&seeds);
    pinocchio::cpi_locked(&mut h, |[vault_view]| {
        Transfer::new(vault_ata, beneficiary_ata, vault_view, amount).invoke_signed(&[signer])
    })
}

#[inline(never)]
fn ix_revoke_quota(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [vault, authority, rent_payer] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let beneficiary = cur.take::<Address>()?;
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    let rent_payer_addr = *rent_payer.address();
    require_distinct(&[&vault_addr, &authority_addr])?;
    require_distinct(&[&vault_addr, &rent_payer_addr])?;

    let mut h = pinocchio::open::<VaultConfig>(vault, program_id, |v| {
        verify_vault_and_rent_payer(
            &v,
            &authority_addr,
            &vault_addr,
            Some(&rent_payer_addr),
            program_id,
        )
    })?;
    h.edit(|mut v| {
        let entry = v
            .quotas()
            .get(&beneficiary)?
            .ok_or(VaultError::QuotaNotFound)?;
        let totals = VaultTotals {
            total_allocated: v.total_allocated(),
            total_claimed: v.total_claimed(),
        };
        let next_totals =
            logic::plan_revoke_quota(totals, to_quota_state(entry)).map_err(map_accounting_err)?;
        v.set_total_allocated(next_totals.total_allocated);
        let _ = v.quotas().remove(&beneficiary)?;
        Ok(())
    })?;
    let _ = h.trim(Some(rent_payer))?;
    Ok(())
}

#[inline(never)]
fn ix_purge_expired(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [vault, authority, rent_payer] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    let rent_payer_addr = *rent_payer.address();
    require_distinct(&[&vault_addr, &authority_addr])?;
    require_distinct(&[&vault_addr, &rent_payer_addr])?;
    let now = Clock::get()?.unix_timestamp;

    let mut h = pinocchio::open::<VaultConfig>(vault, program_id, |v| {
        verify_vault_and_rent_payer(
            &v,
            &authority_addr,
            &vault_addr,
            Some(&rent_payer_addr),
            program_id,
        )
    })?;
    h.edit(|mut v| {
        let mut totals = VaultTotals {
            total_allocated: v.total_allocated(),
            total_claimed: v.total_claimed(),
        };
        // Remove up to 32 expired quotas in two 16-key sorted batches to keep the SBF
        // stack frame tiny while staying well inside Solana CU limits.
        const BATCH: usize = 16;
        const MAX_PASSES: usize = 2;
        let mut keys = [Address::new_from_array([0; 32]); BATCH];
        for _ in 0..MAX_PASSES {
            let mut found = 0usize;
            {
                let quotas = v.quotas();
                let quotas = quotas.as_ref()?;
                for item in quotas.iter()? {
                    let (key, entry) = item?;
                    if entry.expires_at.into_inner().is_some_and(|ts| now > ts) {
                        totals = logic::plan_revoke_quota(totals, to_quota_state(entry))
                            .map_err(map_accounting_err)?;
                        keys[found] = key;
                        found += 1;
                        if found == BATCH {
                            break;
                        }
                    }
                }
            }
            if found == 0 {
                break;
            }
            v.quotas().remove_sorted(&keys[..found])?;
        }
        v.set_total_allocated(totals.total_allocated);
        Ok(())
    })?;
    let _ = h.trim(Some(rent_payer))?;
    Ok(())
}

#[inline(never)]
fn ix_set_paused(
    program_id: &Address,
    accounts: &mut [AccountView],
    mut cur: IxCursor<'_>,
) -> ProgramResult {
    let [vault, authority] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let paused = cur.take::<bool>()?;
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    require_distinct(&[&vault_addr, &authority_addr])?;

    let mut h = pinocchio::open::<VaultConfig>(vault, program_id, |v| {
        verify_vault_and_rent_payer(&v, &authority_addr, &vault_addr, None, program_id)
    })?;
    h.edit(|mut v| {
        v.set_paused(paused);
        Ok(())
    })
}

#[inline(never)]
fn ix_close_vault(
    program_id: &Address,
    accounts: &mut [AccountView],
    cur: IxCursor<'_>,
) -> ProgramResult {
    let [vault, vault_ata, rent_payer, authority, destination, destination_ata, token_program, system_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    let rent_payer_addr = *rent_payer.address();
    let dest_addr = *destination.address();
    require_distinct(&[&vault_addr, &authority_addr])?;
    require_distinct(&[&vault_addr, &dest_addr])?;
    require_distinct(&[&vault_addr, &rent_payer_addr])?;
    require_distinct(&[&rent_payer_addr, &dest_addr])?;
    require_distinct(&[vault_ata.address(), destination_ata.address()])?;
    require_writable(destination_ata)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_program(system_program, &pinocchio_system::ID)?;

    // Open persistent handle and verify authority, canonical PDAs, canonical vault ATA,
    // destination token account, and zero outstanding quotas before any CPI.
    let mut mint_addr = Address::new_from_array([0; 32]);
    let mut bump = 0u8;
    let mut rent_payer_bump = 0u8;
    let mut vault_token_balance = 0u64;
    let mut vault_h = pinocchio::open::<VaultConfig>(vault, program_id, |v| {
        verify_vault_and_rent_payer(
            &v,
            &authority_addr,
            &vault_addr,
            Some(&rent_payer_addr),
            program_id,
        )?;
        require_authority(v.authority(), &dest_addr)?;
        mint_addr = v.mint();
        bump = v.bump();
        rent_payer_bump = v.rent_payer_bump();
        let vault_ata_bump = v.vault_ata_bump();

        vault_token_balance =
            require_vault_ata(vault_ata, &mint_addr, &vault_addr, vault_ata_bump)?;
        let _ = require_spl_token_account(destination_ata, &mint_addr, &dest_addr, false)?;
        let totals = VaultTotals {
            total_allocated: v.total_allocated(),
            total_claimed: v.total_claimed(),
        };
        let active_entries = v.quotas()?.len()?;
        // Any remaining tokens when no active quotas or unclaimed allowance exist are
        // unallocated surplus / unsolicited dust and are swept to `destination_ata` below.
        if !logic::can_close_vault(totals, active_entries, 0) {
            return Err(VaultError::VaultNotEmpty.into());
        }
        Ok(())
    })?;

    // Wrap all SPL Token and System CPIs in `cpi_locked` so `vault` cannot be re-entered.
    let bump_slice = [bump];
    let vault_seeds = [
        Seed::from(VAULT_SEED),
        Seed::from(authority_addr.as_ref()),
        Seed::from(mint_addr.as_ref()),
        Seed::from(&bump_slice),
    ];
    pinocchio::cpi_locked(&mut vault_h, |[vault_view]| {
        // Sweep any remaining dust/unallocated tokens to `destination_ata` so 1-atom dust
        // cannot DoS closing the vault ATA.
        if vault_token_balance > 0 {
            let vault_signer = Signer::from(&vault_seeds);
            Transfer::new(vault_ata, destination_ata, vault_view, vault_token_balance)
                .invoke_signed(&[vault_signer])?;
        }
        let vault_signer = Signer::from(&vault_seeds);
        CloseAccount::new(vault_ata, destination, vault_view).invoke_signed(&[vault_signer])?;

        // Sweep any remaining SOL in the System-owned `rent_payer` PDA back to `destination`.
        let remaining_rent_sol = rent_payer.lamports();
        if remaining_rent_sol > 0 {
            let rp_bump_slice = [rent_payer_bump];
            let rp_seeds = [
                Seed::from(RENT_PAYER_SEED),
                Seed::from(vault_addr.as_ref()),
                Seed::from(&rp_bump_slice),
            ];
            let rp_signer = Signer::from(&rp_seeds);
            SystemTransfer {
                from: rent_payer,
                to: destination,
                lamports: remaining_rent_sol,
            }
            .invoke_signed(&[rp_signer])?;
        }
        Ok(())
    })?;

    // Finally close the Blubber `VaultConfig` account itself.
    vault_h.close(destination)
}
