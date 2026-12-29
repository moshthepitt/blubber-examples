//! SPL Token allowlist and claim vault built with Pinocchio and Blubber.
//!
//! Shows:
//! - Storing all per-user quotas in one sorted `FlatMap<Address, QuotaEntry>`
//! - Reserving spare bytes on creation and paying growth from a PDA (`Payer::Pda` + `Grow::Spare`)
//! - Creating the vault ATA with `CreateIdempotent` so pre-creating it cannot block setup
//! - Updating state before the SPL Token CPI and wrapping the CPI in `cpi_locked`
//! - Verifying the compiled accounting functions in `src/logic.rs` directly with Verus

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{QuotaEntry, VaultConfig, VaultConfigInit, VaultConfigMut, VaultConfigRef};

use blubber::guard::{
    check_spl_token_account, require_authority, require_canonical_pda, require_distinct,
    require_pda_address_with_bump, require_pda_with_bump, require_program, require_signer,
    IxCursor,
};
use blubber::pinocchio::{self, Grow, Payer, RefundPolicy, StateAuth};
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

use logic::{AccountingError, QuotaState, VaultTotals};

/// PDA seed prefix for `VaultConfig` (`[VAULT_SEED, authority, mint]`).
pub const VAULT_SEED: &[u8] = b"vault";
/// PDA seed prefix for the System-owned rent payer (`[RENT_PAYER_SEED, vault]`).
pub const RENT_PAYER_SEED: &[u8] = b"rent_payer";
/// Initial spare capacity reserved at creation so initial quota inserts skip `resize`.
pub const INITIAL_SPARE_BYTES: u32 = 256;

blubber::entrypoint!(process_instruction, 10);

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

/// Verify the canonical vault ATA: checks ATA PDA derivation, SPL Token ownership,
/// initialisation, non-frozen state, mint, owner, and rejects any delegate or close authority.
#[inline(never)]
fn require_vault_ata(
    account: &AccountView,
    expected_mint: &Address,
    expected_owner: &Address,
    ata_bump: u8,
) -> Result<u64, ProgramError> {
    require_pda_with_bump(
        account,
        &pinocchio_associated_token_account::ID,
        &[
            expected_owner.as_ref(),
            pinocchio_token::ID.as_ref(),
            expected_mint.as_ref(),
        ],
        ata_bump,
    )?;
    let amount = check_spl_token_account(
        account,
        &pinocchio_token::ID,
        expected_mint,
        Some(expected_owner),
    )?;
    let state = pinocchio_token::state::Account::from_account_view(account)?;
    if state.has_delegate() || state.has_close_authority() {
        return Err(blubber::Error::from(ErrorKind::Unauthorized).into());
    }
    Ok(amount)
}

/// Entrypoint handling seven instructions:
/// - `0`: `InitVault` (creates `VaultConfig` PDA and idempotent vault SPL Token ATA)
/// - `1`: `UpsertQuota { beneficiary, max_amount, expires_at }` (grows map using PDA rent payer)
/// - `2`: `Claim { amount }` (beneficiary signs, updates accounting, transfers SPL tokens under `cpi_locked`)
/// - `3`: `RevokeQuota { beneficiary }` (removes entry, shrinks and refunds rent to rent payer PDA)
/// - `4`: `PurgeExpired` (removes expired quotas in place, shrinks and refunds rent)
/// - `5`: `SetPaused { paused }` (flips pause flag with no resize or CPI)
/// - `6`: `CloseVault` (requires zero quotas and zero tokens, returns rent to authority)
pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let mut cur = IxCursor::new(data);
    match cur.take_u8()? {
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
    require_distinct(vault, authority)?;
    require_distinct(vault, rent_payer)?;
    require_program(token_program, &pinocchio_token::ID)?;
    require_program(ata_program, &pinocchio_associated_token_account::ID)?;
    if !mint.owned_by(&pinocchio_token::ID) {
        return Err(ProgramError::IllegalOwner);
    }

    let bump = require_canonical_pda(
        vault,
        program_id,
        &[VAULT_SEED, authority_addr.as_ref(), mint_addr.as_ref()],
    )?;
    let rent_payer_bump = require_canonical_pda(
        rent_payer,
        program_id,
        &[RENT_PAYER_SEED, vault_addr.as_ref()],
    )?;
    let vault_ata_bump = require_canonical_pda(
        vault_ata,
        &pinocchio_associated_token_account::ID,
        &[
            vault_addr.as_ref(),
            pinocchio_token::ID.as_ref(),
            mint_addr.as_ref(),
        ],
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
        StateAuth::PdaWithBump {
            seeds_with_bump: &vault_seeds,
        },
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
    require_pda_address_with_bump(
        vault_addr,
        program_id,
        &[VAULT_SEED, authority_addr.as_ref(), mint_addr.as_ref()],
        v.bump(),
    )?;
    if let Some(rp_addr) = rent_payer_addr {
        require_pda_address_with_bump(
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
    let beneficiary = cur.take_address()?;
    let max_amount = cur.take_u64()?;
    let has_expiry = cur.take_bool()?;
    let expires_at = if has_expiry { cur.take_i64()? } else { 0 };
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    let rent_payer_addr = *rent_payer.address();
    require_distinct(vault, authority)?;
    require_distinct(vault, rent_payer)?;

    // Read canonical bumps and authorise before any resize or rent CPI.
    let rent_payer_bump = pinocchio::account_readonly::<VaultConfig>(vault, program_id).read(
        |v| -> Result<u8, ProgramError> {
            verify_vault_and_rent_payer(
                &v,
                &authority_addr,
                &vault_addr,
                Some(&rent_payer_addr),
                program_id,
            )?;
            Ok(v.rent_payer_bump())
        },
    )?;

    let rp_bump_slice = [rent_payer_bump];
    let rp_seeds: [&[u8]; 3] = [RENT_PAYER_SEED, vault_addr.as_ref(), &rp_bump_slice];

    // `Grow::Spare { bytes: 64, .. }` skips `resize` and `Rent::get()` completely
    // whenever existing spare bytes already cover a new 57-byte map entry.
    pinocchio::account::<VaultConfig>(vault, program_id)
        .skip_auth()
        .grow(Grow::Spare {
            bytes: 64,
            payer: Payer::Pda {
                payer: rent_payer,
                system_program,
                seeds: &rp_seeds,
            },
        })?
        .edit(|mut v| -> ProgramResult {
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
                .upsert(beneficiary, from_quota_state(next_quota))?;
            Ok(())
        })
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
    let amount = cur.take_u64()?;
    cur.finish()?;

    let beneficiary_addr = *require_signer(beneficiary)?;
    let vault_addr = *vault.address();
    require_distinct(vault, beneficiary)?;
    require_distinct(vault_ata, beneficiary_ata)?;
    require_program(token_program, &pinocchio_token::ID)?;

    let now = Clock::get()?.unix_timestamp;

    // Commit updated Blubber state before calling SPL Token.
    let (authority_addr, mint_addr, bump, vault_ata_bump) =
        pinocchio::account::<VaultConfig>(vault, program_id)
            .authorize(|v| -> ProgramResult {
                let auth = v.authority();
                let mint = v.mint();
                require_pda_address_with_bump(
                    &vault_addr,
                    program_id,
                    &[VAULT_SEED, auth.as_ref(), mint.as_ref()],
                    v.bump(),
                )
            })?
            .edit(
                |mut v| -> Result<(Address, Address, u8, u8), ProgramError> {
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
                        let mut entry_mut =
                            v.quotas().at_mut(&beneficiary_addr).map_err(|e| match e {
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
                },
            )?;

    // Validate canonical vault ATA (owner, mint, no delegate/close authority) and beneficiary token account.
    let vault_balance = require_vault_ata(vault_ata, &mint_addr, &vault_addr, vault_ata_bump)?;
    let _ = check_spl_token_account(
        beneficiary_ata,
        &pinocchio_token::ID,
        &mint_addr,
        Some(&beneficiary_addr),
    )?;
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
    pinocchio::account::<VaultConfig>(vault, program_id)
        .skip_auth()
        .cpi_locked(|vault_view, _lock| {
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
    let beneficiary = cur.take_address()?;
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    let rent_payer_addr = *rent_payer.address();
    require_distinct(vault, authority)?;
    require_distinct(vault, rent_payer)?;

    pinocchio::account::<VaultConfig>(vault, program_id)
        .authorize(|v| {
            verify_vault_and_rent_payer(
                &v,
                &authority_addr,
                &vault_addr,
                Some(&rent_payer_addr),
                program_id,
            )
        })?
        .edit(|mut v| -> ProgramResult {
            let entry = v
                .quotas()
                .get(&beneficiary)?
                .ok_or(VaultError::QuotaNotFound)?;
            let totals = VaultTotals {
                total_allocated: v.total_allocated(),
                total_claimed: v.total_claimed(),
            };
            let next_totals = logic::plan_revoke_quota(totals, to_quota_state(entry))
                .map_err(map_accounting_err)?;
            v.set_total_allocated(next_totals.total_allocated);
            let _ = v.quotas().remove(&beneficiary)?;
            Ok(())
        })?;

    pinocchio::account::<VaultConfig>(vault, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(rent_payer))?;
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
    require_distinct(vault, authority)?;
    require_distinct(vault, rent_payer)?;
    let now = Clock::get()?.unix_timestamp;

    pinocchio::account::<VaultConfig>(vault, program_id)
        .authorize(|v| {
            verify_vault_and_rent_payer(
                &v,
                &authority_addr,
                &vault_addr,
                Some(&rent_payer_addr),
                program_id,
            )
        })?
        .edit(|mut v| -> ProgramResult {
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

    pinocchio::account::<VaultConfig>(vault, program_id)
        .skip_auth()
        .trim(RefundPolicy::IfRentExempt(rent_payer))?;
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
    let paused = cur.take_bool()?;
    cur.finish()?;

    let authority_addr = *require_signer(authority)?;
    let vault_addr = *vault.address();
    require_distinct(vault, authority)?;

    pinocchio::account::<VaultConfig>(vault, program_id)
        .authorize(|v| {
            verify_vault_and_rent_payer(&v, &authority_addr, &vault_addr, None, program_id)
        })?
        .edit(|mut v| -> ProgramResult {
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
    let [vault, vault_ata, rent_payer, authority, destination, token_program, system_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    cur.finish()?;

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
    let (mint_addr, bump, rent_payer_bump) = pinocchio::account_readonly::<VaultConfig>(
        vault, program_id,
    )
    .read(|v| -> Result<(Address, u8, u8), ProgramError> {
        verify_vault_and_rent_payer(
            &v,
            &authority_addr,
            &vault_addr,
            Some(&rent_payer_addr),
            program_id,
        )?;
        require_authority(v.authority(), &dest_addr)?;
        let mint_addr = v.mint();
        let bump = v.bump();
        let rent_payer_bump = v.rent_payer_bump();
        let vault_ata_bump = v.vault_ata_bump();

        let vault_token_balance =
            require_vault_ata(vault_ata, &mint_addr, &vault_addr, vault_ata_bump)?;
        let totals = VaultTotals {
            total_allocated: v.total_allocated(),
            total_claimed: v.total_claimed(),
        };
        let active_entries = v.quotas()?.len()?;
        if !logic::can_close_vault(totals, active_entries, vault_token_balance) {
            return Err(VaultError::VaultNotEmpty.into());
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
    pinocchio::account::<VaultConfig>(vault, program_id)
        .authorize(|v| require_authority(v.authority(), &authority_addr))?
        .close(destination)
}
