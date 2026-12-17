//! SPL Token allowlist and claim vault built with Pinocchio and Blubber v0.5.
//!
//! Shows:
//! - Storing all per-user quotas in one sorted `Map<Address, QuotaEntry>`
//! - Reserving spare bytes on creation and paying growth from a PDA (`Payer::Pda` + `Grow::Spare`)
//! - Creating the vault ATA with `CreateIdempotent` so pre-creating it cannot block setup
//! - Updating state before the SPL Token CPI, then re-checking the account with `pinocchio::read`
//! - Verifying the compiled accounting functions in `src/logic.rs` directly with Verus

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{QuotaEntry, VaultConfig, VaultConfigEdit, VaultConfigInit, VaultConfigView};

use blubber::pinocchio::{self, Grow, Payer};
use blubber::pinocchio_sdk::{
    cpi::{Seed, Signer},
    error::ProgramError,
    sysvars::{clock::Clock, Sysvar},
    AccountView, Address, ProgramResult,
};
use blubber::{ErrorKind, FixedOption};
use pinocchio_associated_token_account::instructions::CreateIdempotent;
use pinocchio_guard::{
    require_authority, require_canonical_pda, require_distinct, require_eof,
    require_pda_address_with_bump, require_program, require_signer, require_spl_token_account,
    require_spl_token_vault_ata, take_address, take_bool, take_i64, take_u64,
};
use pinocchio_system::instructions::Transfer as SystemTransfer;
use pinocchio_token::instructions::{CloseAccount, Transfer};

use logic::{AccountingError, QuotaState, VaultTotals};

/// PDA seed prefix for `VaultConfig` (`[VAULT_SEED, authority, mint]`).
pub const VAULT_SEED: &[u8] = b"vault";
/// PDA seed prefix for the System-owned rent payer (`[RENT_PAYER_SEED, vault]`).
pub const RENT_PAYER_SEED: &[u8] = b"rent_payer";
/// Initial spare capacity reserved at creation so initial quota inserts skip `resize`.
pub const INITIAL_SPARE_BYTES: u32 = 256;

#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::program_entrypoint!(process_instruction, 10);
#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::no_allocator!();
#[cfg(target_os = "solana")]
blubber::pinocchio_sdk::nostd_panic_handler!();

/// Program custom error codes (disjoint from Blubber's `0xB101..=0xB121`).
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

fn map_accounting_err(err: AccountingError) -> blubber::Error {
    match err {
        AccountingError::VaultPaused => ProgramError::from(VaultError::VaultPaused).into(),
        AccountingError::ZeroAmount => ProgramError::from(VaultError::ZeroAmount).into(),
        AccountingError::QuotaExpired => ProgramError::from(VaultError::QuotaExpired).into(),
        AccountingError::ExceedsQuota => ProgramError::from(VaultError::ExceedsQuota).into(),
        AccountingError::BelowClaimed => ProgramError::from(VaultError::BelowClaimed).into(),
        AccountingError::Overflow => ErrorKind::ArithmeticOverflow.into(),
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

/// Entrypoint handling seven instructions:
/// - `0`: `InitVault` (creates `VaultConfig` PDA and idempotent vault SPL Token ATA)
/// - `1`: `UpsertQuota { beneficiary, max_amount, expires_at }` (grows map using PDA rent payer)
/// - `2`: `Claim { amount }` (beneficiary signs, updates accounting, transfers SPL tokens, re-checks account)
/// - `3`: `RevokeQuota { beneficiary }` (removes entry, shrinks and refunds rent to rent payer PDA)
/// - `4`: `PurgeExpired` (removes expired quotas in place, shrinks and refunds rent)
/// - `5`: `SetPaused { paused }` (flips pause flag with no resize or CPI)
/// - `6`: `CloseVault` (requires zero quotas and zero tokens, returns rent to authority)
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let (&opcode, payload) = data
        .split_first()
        .ok_or(ProgramError::InvalidInstructionData)?;
    match opcode {
        0 => ix_init_vault(program_id, accounts, payload),
        1 => ix_upsert_quota(program_id, accounts, payload),
        2 => ix_claim(program_id, accounts, payload),
        3 => ix_revoke_quota(program_id, accounts, payload),
        4 => ix_purge_expired(program_id, accounts, payload),
        5 => ix_set_paused(program_id, accounts, payload),
        6 => ix_close_vault(program_id, accounts, payload),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

#[inline(never)]
fn ix_init_vault(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [vault, rent_payer, vault_ata, mint, authority, payer, system_program, token_program, ata_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    require_eof(payload)?;

    let authority_addr = *require_signer(authority)?;
    let mint_addr = *mint.address();
    let vault_addr = *vault.address();
    require_distinct(vault, authority)?;
    require_distinct(vault, rent_payer)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_program(ata_program, &pinocchio_associated_token_account::ID)?;
    if !mint.owned_by(&pinocchio_token::ID) {
        return Err(ProgramError::IllegalOwner);
    }

    let bump = require_canonical_pda(
        vault,
        &[VAULT_SEED, authority_addr.as_ref(), mint_addr.as_ref()],
        program_id,
    )?;
    let rent_payer_bump = require_canonical_pda(
        rent_payer,
        &[RENT_PAYER_SEED, vault_addr.as_ref()],
        program_id,
    )?;
    let vault_ata_bump = require_canonical_pda(
        vault_ata,
        &[
            vault_addr.as_ref(),
            pinocchio_token::ID.as_ref(),
            mint_addr.as_ref(),
        ],
        &pinocchio_associated_token_account::ID,
    )?;

    let bump_slice = [bump];
    let vault_seeds: [&[u8]; 4] = [
        VAULT_SEED,
        authority_addr.as_ref(),
        mint_addr.as_ref(),
        &bump_slice,
    ];

    pinocchio::create::<VaultConfig>(
        vault,
        program_id,
        Payer::Signer {
            payer,
            system_program,
        },
        INITIAL_SPARE_BYTES,
        Some(&vault_seeds),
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

    // Idempotent ATA creation: pre-creating this ATA cannot block vault setup.
    CreateIdempotent {
        funding_account: payer,
        account: vault_ata,
        wallet: vault,
        mint,
        system_program,
        token_program,
    }
    .invoke()?;

    // Confirm the resulting canonical ATA belongs to our vault PDA and mint with no delegate/close authority.
    let _ = require_spl_token_vault_ata(
        vault_ata,
        &mint_addr,
        &vault_addr,
        vault_ata_bump,
        &pinocchio_associated_token_account::ID,
    )?;
    Ok(())
}

#[inline(never)]
fn ix_upsert_quota(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [vault, authority, rent_payer, system_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (beneficiary, rest) = take_address(payload)?;
    let (max_amount, rest) = take_u64(rest)?;
    let (has_expiry, rest) = take_bool(rest)?;
    let (expires_at, rest) = if has_expiry {
        take_i64(rest)?
    } else {
        (0, rest)
    };
    require_eof(rest)?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    let rent_payer_addr = *rent_payer.address();
    require_distinct(vault, authority)?;
    require_distinct(vault, rent_payer)?;

    // Read canonical bumps and authorize BEFORE any resize or rent CPI.
    let (mint_addr, bump, rent_payer_bump) =
        pinocchio::read_unchecked_with::<VaultConfig, _>(vault, program_id, |v| {
            require_authority(v.authority(), &authority_addr)?;
            Ok((v.mint(), v.bump(), v.rent_payer_bump()))
        })?;
    let bump_slice = [bump];
    require_pda_address_with_bump(
        &vault_addr,
        &[
            VAULT_SEED,
            authority_addr.as_ref(),
            mint_addr.as_ref(),
            &bump_slice,
        ],
        program_id,
    )?;
    let rp_bump_slice = [rent_payer_bump];
    let rp_seeds: [&[u8]; 3] = [RENT_PAYER_SEED, vault_addr.as_ref(), &rp_bump_slice];
    require_pda_address_with_bump(&rent_payer_addr, &rp_seeds, program_id)?;

    // `Grow::Spare { bytes: 64, .. }` skips `resize` and `Rent::get()` completely
    // whenever existing spare bytes already cover a new 57-byte map entry.
    pinocchio::edit_unchecked::<VaultConfig>(
        vault,
        program_id,
        Grow::Spare {
            bytes: 64,
            payer: Payer::Pda {
                payer: rent_payer,
                system_program,
                seeds: &rp_seeds,
            },
        },
        |v| {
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
                .insert(beneficiary, from_quota_state(next_quota))?;
            Ok(())
        },
    )?;
    Ok(())
}

#[inline(never)]
fn ix_claim(program_id: &Address, accounts: &mut [AccountView], payload: &[u8]) -> ProgramResult {
    let [vault, beneficiary, vault_ata, beneficiary_ata, token_program] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (amount, rest) = take_u64(payload)?;
    require_eof(rest)?;

    let beneficiary_addr = *require_signer(beneficiary)?;
    let vault_addr = *vault.address();
    require_distinct(vault, beneficiary)?;
    require_distinct(vault_ata, beneficiary_ata)?;
    require_program(token_program, &pinocchio_token::ID)?;

    let now = Clock::get()?.unix_timestamp;

    // Commit updated Blubber state BEFORE calling SPL Token.
    let (authority_addr, mint_addr, bump, vault_ata_bump) =
        pinocchio::edit_unchecked_with::<VaultConfig, _>(vault, program_id, Grow::None, |v| {
            let authority_addr = v.authority();
            let mint_addr = v.mint();
            let bump = v.bump();
            let vault_ata_bump = v.vault_ata_bump();
            let bump_slice = [bump];
            require_pda_address_with_bump(
                &vault_addr,
                &[
                    VAULT_SEED,
                    authority_addr.as_ref(),
                    mint_addr.as_ref(),
                    &bump_slice,
                ],
                program_id,
            )?;

            let totals = VaultTotals {
                total_allocated: v.total_allocated(),
                total_claimed: v.total_claimed(),
            };
            let paused = v.paused()?;
            let next_totals = {
                let mut quotas = v.quotas().fixed_mut()?;
                let mut entry_mut = quotas
                    .get_mut(&beneficiary_addr)?
                    .ok_or(ProgramError::from(VaultError::QuotaNotFound))?;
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
    let vault_balance = require_spl_token_vault_ata(
        vault_ata,
        &mint_addr,
        &vault_addr,
        vault_ata_bump,
        &pinocchio_associated_token_account::ID,
    )?;
    let _ = require_spl_token_account(beneficiary_ata, &mint_addr, &beneficiary_addr)?;
    if vault_balance < amount {
        return Err(ProgramError::InsufficientFunds);
    }

    // Blubber's account borrow is dropped now; execute the signed SPL Token transfer.
    let bump_slice = [bump];
    let seeds = [
        Seed::from(VAULT_SEED),
        Seed::from(authority_addr.as_ref()),
        Seed::from(mint_addr.as_ref()),
        Seed::from(&bump_slice),
    ];
    let signer = Signer::from(&seeds);
    Transfer::new(vault_ata, beneficiary_ata, vault, amount).invoke_signed(&[signer])?;

    // Re-check the account after the external CPI returns.
    pinocchio::read::<VaultConfig>(vault, program_id, |_| Ok(()))?;
    Ok(())
}

#[inline(always)]
fn verify_vault_and_rent_payer(
    v: &VaultConfigEdit<'_>,
    authority_addr: &Address,
    vault_addr: &Address,
    rent_payer_addr: Option<&Address>,
    program_id: &Address,
) -> Result<(), blubber::Error> {
    require_authority(v.authority(), authority_addr)?;
    let mint_addr = v.mint();
    let bump_slice = [v.bump()];
    require_pda_address_with_bump(
        vault_addr,
        &[
            VAULT_SEED,
            authority_addr.as_ref(),
            mint_addr.as_ref(),
            &bump_slice,
        ],
        program_id,
    )?;
    if let Some(rp_addr) = rent_payer_addr {
        let rp_bump = [v.rent_payer_bump()];
        require_pda_address_with_bump(
            rp_addr,
            &[RENT_PAYER_SEED, vault_addr.as_ref(), &rp_bump],
            program_id,
        )?;
    }
    Ok(())
}

#[inline(never)]
fn ix_revoke_quota(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [vault, authority, rent_payer] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (beneficiary, rest) = take_address(payload)?;
    require_eof(rest)?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    let rent_payer_addr = *rent_payer.address();
    require_distinct(vault, authority)?;
    require_distinct(vault, rent_payer)?;

    pinocchio::edit_unchecked::<VaultConfig>(vault, program_id, Grow::None, |v| {
        verify_vault_and_rent_payer(
            v,
            &authority_addr,
            &vault_addr,
            Some(&rent_payer_addr),
            program_id,
        )?;
        let entry = v
            .quotas()
            .get(&beneficiary)?
            .ok_or(ProgramError::from(VaultError::QuotaNotFound))?;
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

    pinocchio_guard::trim_with_safe_refund::<VaultConfig>(vault, program_id, rent_payer)?;
    Ok(())
}

#[inline(never)]
fn ix_purge_expired(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [vault, authority, rent_payer] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    require_eof(payload)?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    let rent_payer_addr = *rent_payer.address();
    require_distinct(vault, authority)?;
    require_distinct(vault, rent_payer)?;
    let now = Clock::get()?.unix_timestamp;

    pinocchio::edit_unchecked::<VaultConfig>(vault, program_id, Grow::None, |v| {
        verify_vault_and_rent_payer(
            v,
            &authority_addr,
            &vault_addr,
            Some(&rent_payer_addr),
            program_id,
        )?;
        let mut totals = VaultTotals {
            total_allocated: v.total_allocated(),
            total_claimed: v.total_claimed(),
        };
        // Single-pass reverse cursor bounded by `upper` and capped per instruction so arbitrarily
        // large expired backlogs can always be drained across transactions within Solana CU limits.
        const MAX_PURGES_PER_IX: usize = 32;
        let mut upper: Option<Address> = None;
        let mut purged = 0usize;
        while purged < MAX_PURGES_PER_IX {
            let mut next_expired = None;
            {
                let quotas = v.quotas().as_ref()?;
                let iter = match upper.as_ref() {
                    Some(hi) => quotas.range(..hi)?,
                    None => quotas.iter(),
                };
                for item in iter.rev() {
                    let (key, entry) = item?;
                    if entry.expires_at.into_inner().is_some_and(|ts| now > ts) {
                        next_expired = Some((key, entry));
                        break;
                    }
                }
            }
            let Some((key, entry)) = next_expired else {
                break;
            };
            upper = Some(key);
            totals = logic::plan_revoke_quota(totals, to_quota_state(entry))
                .map_err(map_accounting_err)?;
            let _ = v.quotas().remove(&key)?;
            purged += 1;
        }
        v.set_total_allocated(totals.total_allocated);
        Ok(())
    })?;

    pinocchio_guard::trim_with_safe_refund::<VaultConfig>(vault, program_id, rent_payer)?;
    Ok(())
}

#[inline(never)]
fn ix_set_paused(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [vault, authority] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (paused, rest) = take_bool(payload)?;
    require_eof(rest)?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    require_distinct(vault, authority)?;

    pinocchio::edit_unchecked::<VaultConfig>(vault, program_id, Grow::None, |v| {
        verify_vault_and_rent_payer(v, &authority_addr, &vault_addr, None, program_id)?;
        v.set_paused(paused);
        Ok(())
    })?;
    Ok(())
}

#[inline(never)]
fn ix_close_vault(
    program_id: &Address,
    accounts: &mut [AccountView],
    payload: &[u8],
) -> ProgramResult {
    let [vault, vault_ata, rent_payer, authority, destination, token_program, system_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    require_eof(payload)?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    let rent_payer_addr = *rent_payer.address();
    let dest_addr = *destination.address();
    require_distinct(vault, authority)?;
    require_distinct(vault, destination)?;
    require_distinct(vault, rent_payer)?;
    require_distinct(rent_payer, destination)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_program(system_program, &pinocchio_system::ID)?;

    // Verify authority, canonical PDAs, canonical vault ATA balance, and close safety before any CPI.
    let (mint_addr, bump, rent_payer_bump) =
        pinocchio::read_unchecked_with::<VaultConfig, _>(vault, program_id, |v| {
            let stored_auth = v.authority();
            require_authority(stored_auth, &authority_addr)?;
            require_authority(stored_auth, &dest_addr)?;
            let mint_addr = v.mint();
            let bump = v.bump();
            let rent_payer_bump = v.rent_payer_bump();
            let vault_ata_bump = v.vault_ata_bump();

            let bump_slice = [bump];
            require_pda_address_with_bump(
                &vault_addr,
                &[
                    VAULT_SEED,
                    authority_addr.as_ref(),
                    mint_addr.as_ref(),
                    &bump_slice,
                ],
                program_id,
            )?;
            let rp_bump_slice = [rent_payer_bump];
            require_pda_address_with_bump(
                &rent_payer_addr,
                &[RENT_PAYER_SEED, vault_addr.as_ref(), &rp_bump_slice],
                program_id,
            )?;

            let vault_token_balance = require_spl_token_vault_ata(
                vault_ata,
                &mint_addr,
                &vault_addr,
                vault_ata_bump,
                &pinocchio_associated_token_account::ID,
            )?;
            let totals = VaultTotals {
                total_allocated: v.total_allocated(),
                total_claimed: v.total_claimed(),
            };
            let active_entries = u32::try_from(v.quotas()?.len()).unwrap_or(u32::MAX);
            if !logic::can_close_vault(totals, active_entries, vault_token_balance) {
                return Err(ProgramError::from(VaultError::VaultNotEmpty).into());
            }
            Ok((mint_addr, bump, rent_payer_bump))
        })?;

    // Close the canonical vault ATA so its rent returns to `destination`.
    let bump_slice = [bump];
    let vault_seeds = [
        Seed::from(VAULT_SEED),
        Seed::from(authority_addr.as_ref()),
        Seed::from(mint_addr.as_ref()),
        Seed::from(&bump_slice),
    ];
    let vault_signer = Signer::from(&vault_seeds);
    CloseAccount::new(vault_ata, destination, vault).invoke_signed(&[vault_signer])?;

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

    // Finally close the Blubber `VaultConfig` account itself.
    pinocchio::read_unchecked::<VaultConfig>(vault, program_id, |v| {
        require_authority(v.authority(), &authority_addr)?;
        Ok(())
    })?;
    pinocchio::close::<VaultConfig>(vault, program_id, destination)?;
    Ok(())
}
