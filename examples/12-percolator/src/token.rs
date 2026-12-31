//! Dual SPL Token (`pinocchio-token`) + Token-2022 (`pinocchio-token-2022`) custody
//! adapter for `12-percolator` (`#![forbid(unsafe_code)]`, `#![no_std]`).
//!
//! Security properties enforced:
//! - Classic SPL Token domains delegate directly to Anza's
//!   `pinocchio_token::{state::{Account, Mint}, instructions::{InitializeAccount3, TransferChecked}}`.
//! - Token-2022 domains delegate directly to Anza's
//!   `pinocchio_token_2022::{ID, state::{Account, Mint, ExtensionType}, instructions::{InitializeAccount3, TransferChecked}}`,
//!   enforcing initialized non-frozen state, `!has_freeze_authority()` on mints,
//!   `!has_delegate() && !has_close_authority()` on vaults, and strict fail-closed TLV
//!   allowlisting (`TransferFeeConfig` with immutable fee authority on mints;
//!   `TransferFeeAmount` and `ImmutableOwner` on token accounts; rejecting `TransferHook`,
//!   `CpiGuard`, `Pausable`, `PermanentDelegate`, `NonTransferable`, and unknown extensions).
//! - Deposits measure exact post-CPI `vault_balance_after - vault_balance_before`
//!   (`received`), eliminating `#183` fee-on-transfer phantom collateral bugs.

#![cfg(not(verus_only))]

use blubber::pinocchio_sdk::{
    address::address_eq, cpi::Signer, error::ProgramError, AccountView, Address, ProgramResult,
};
use pinocchio_token::instructions as spl_ix;
use pinocchio_token::state::{
    Account as SplTokenAccount, AccountState as SplAccountState, Mint as SplMint,
};
use pinocchio_token_2022::instructions as t22_ix;
use pinocchio_token_2022::state::{
    try_calculate_account_len, Account as T22Account, AccountState as T22AccountState,
    ExtensionType, Mint as T22Mint, TransferFeeAmountExtension,
};

/// Canonical SPL Token-2022 program ID from Anza's `pinocchio-token-2022`.
pub const TOKEN_2022_ID: Address = pinocchio_token_2022::ID;

/// Base SPL Token / Token-2022 account size (`165 B`).
pub const BASE_TOKEN_ACCOUNT_LEN: usize = T22Account::BASE_LEN;

const T22_TLV_START: usize = BASE_TOKEN_ACCOUNT_LEN + 1;
const T22_ACCOUNT_TYPE_MINT: u8 = 1;
const T22_ACCOUNT_TYPE_ACCOUNT: u8 = 2;
const T22_EXT_TRANSFER_FEE_CONFIG: u16 = ExtensionType::TransferFeeConfig as u16;
const T22_EXT_TRANSFER_FEE_AMOUNT: u16 = ExtensionType::TransferFeeAmount as u16;
const T22_EXT_IMMUTABLE_OWNER: u16 = ExtensionType::ImmutableOwner as u16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenFlavor {
    Spl,
    Token2022,
}

#[inline(always)]
fn classify_token_program(addr: &Address) -> Result<TokenFlavor, ProgramError> {
    if address_eq(addr, &pinocchio_token::ID) {
        Ok(TokenFlavor::Spl)
    } else if address_eq(addr, &TOKEN_2022_ID) {
        Ok(TokenFlavor::Token2022)
    } else {
        Err(ProgramError::IncorrectProgramId)
    }
}

#[inline(always)]
fn require_all_zero(bytes: &[u8]) -> ProgramResult {
    if bytes.iter().any(|&b| b != 0) {
        return Err(ProgramError::InvalidAccountData);
    }
    Ok(())
}

macro_rules! check_mint {
    ($ty:ty, $view:expr) => {{
        let parsed = <$ty>::from_account_view($view)?;
        if !parsed.is_initialized() || parsed.has_freeze_authority() {
            return Err(ProgramError::InvalidAccountData);
        }
        parsed.decimals()
    }};
}

macro_rules! check_token_account {
    ($ty:ty, $state:path, $view:expr, $expected_mint:expr, $expected_owner:expr, $strict_vault:expr) => {{
        let tok = <$ty>::from_account_view($view)?;
        if tok.state()? != $state || tok.mint().as_array() != $expected_mint {
            return Err(ProgramError::InvalidAccountData);
        }
        if let Some(expected) = $expected_owner {
            if !address_eq(tok.owner(), expected) {
                return Err(ProgramError::IllegalOwner);
            }
        }
        if $strict_vault && (tok.has_delegate() || tok.has_close_authority()) {
            return Err(ProgramError::InvalidAccountData);
        }
        tok.amount()
    }};
}

/// Validate that `token_program` is either classic SPL Token or Token-2022 and executable.
pub fn validate_token_program(token_program: &AccountView) -> ProgramResult {
    if !token_program.executable() {
        return Err(ProgramError::IncorrectProgramId);
    }
    classify_token_program(token_program.address())?;
    Ok(())
}

/// Validate a classic SPL Token or Token-2022 mint via Anza's parsers and return
/// `(decimals, vault_space)` (`165 B` for plain SPL / Token-2022, or `178 B` for a
/// Token-2022 mint carrying `TransferFeeConfig`).
///
/// Rejects uninitialized mints and mints with an active `freeze_authority`. For Token-2022
/// mints, only immutable `TransferFeeConfig` (tag 1, `108 B`) is allowlisted; `TransferHook`,
/// `PermanentDelegate`, `NonTransferable`, `Pausable`, `DefaultAccountState`, and unknown
/// extensions are rejected fail-closed.
pub fn validate_mint(
    mint: &AccountView,
    expected_token_program: &Address,
) -> Result<(u8, usize), ProgramError> {
    match classify_token_program(expected_token_program)? {
        TokenFlavor::Spl => Ok((check_mint!(SplMint, mint), BASE_TOKEN_ACCOUNT_LEN)),
        TokenFlavor::Token2022 => {
            let decimals = check_mint!(T22Mint, mint);
            let data = mint.try_borrow()?;
            let has_transfer_fee = if data.len() > T22Mint::BASE_LEN {
                if data.len() < T22_TLV_START
                    || data[BASE_TOKEN_ACCOUNT_LEN] != T22_ACCOUNT_TYPE_MINT
                {
                    return Err(ProgramError::InvalidAccountData);
                }
                require_all_zero(&data[T22Mint::BASE_LEN..BASE_TOKEN_ACCOUNT_LEN])?;
                validate_tlv_allowlist(&data[T22_TLV_START..], false)?
            } else {
                false
            };
            let vault_space = if has_transfer_fee {
                try_calculate_account_len::<T22Account>(&[ExtensionType::TransferFeeAmount])?
            } else {
                BASE_TOKEN_ACCOUNT_LEN
            };
            Ok((decimals, vault_space))
        }
    }
}

/// Strictly validate a classic SPL Token or Token-2022 token account via Anza's parsers
/// and return its `amount`.
pub fn validate_token_account(
    view: &AccountView,
    expected_token_program: &Address,
    expected_mint: &[u8; 32],
    expected_owner: Option<&Address>,
    strict_vault: bool,
) -> Result<u64, ProgramError> {
    match classify_token_program(expected_token_program)? {
        TokenFlavor::Spl => Ok(check_token_account!(
            SplTokenAccount,
            SplAccountState::Initialized,
            view,
            expected_mint,
            expected_owner,
            strict_vault
        )),
        TokenFlavor::Token2022 => {
            let amount = check_token_account!(
                T22Account,
                T22AccountState::Initialized,
                view,
                expected_mint,
                expected_owner,
                strict_vault
            );
            let data = view.try_borrow()?;
            if data.len() > BASE_TOKEN_ACCOUNT_LEN {
                if data.len() < T22_TLV_START
                    || data[BASE_TOKEN_ACCOUNT_LEN] != T22_ACCOUNT_TYPE_ACCOUNT
                {
                    return Err(ProgramError::InvalidAccountData);
                }
                validate_tlv_allowlist(&data[T22_TLV_START..], true)?;
            }
            Ok(amount)
        }
    }
}

fn validate_tlv_allowlist(tlv: &[u8], is_account: bool) -> Result<bool, ProgramError> {
    let mut off = 0usize;
    let mut saw_fee = false;
    let mut saw_immutable_owner = false;
    while off + 4 <= tlv.len() {
        let tag = u16::from_le_bytes([tlv[off], tlv[off + 1]]);
        let len = usize::from(u16::from_le_bytes([tlv[off + 2], tlv[off + 3]]));
        if tag == 0 {
            require_all_zero(&tlv[off..])?;
            return Ok(saw_fee);
        }
        off += 4;
        if off + len > tlv.len() {
            return Err(ProgramError::InvalidAccountData);
        }
        if !is_account && tag == T22_EXT_TRANSFER_FEE_CONFIG {
            // Exact SPL Token-2022 TransferFeeConfig layout = 108 B; require immutable
            // transfer_fee_config_authority (all-zero pubkey at entry[0..32]).
            if saw_fee || len != 108 || tlv[off..off + 32] != [0u8; 32] {
                return Err(ProgramError::InvalidAccountData);
            }
            saw_fee = true;
        } else if is_account && tag == T22_EXT_TRANSFER_FEE_AMOUNT {
            if saw_fee || len != TransferFeeAmountExtension::LEN {
                return Err(ProgramError::InvalidAccountData);
            }
            saw_fee = true;
        } else if is_account && tag == T22_EXT_IMMUTABLE_OWNER {
            // Every SPL Associated Token Account on Token-2022 carries zero-length ImmutableOwner.
            if saw_immutable_owner || len != 0 {
                return Err(ProgramError::InvalidAccountData);
            }
            saw_immutable_owner = true;
        } else {
            return Err(ProgramError::InvalidAccountData);
        }
        off += len;
    }
    require_all_zero(&tlv[off..])?;
    Ok(saw_fee)
}

/// Invoke `InitializeAccount3` via Anza's `pinocchio-token` or `pinocchio-token-2022`.
#[inline(never)]
pub fn invoke_initialize_account3(
    token_program: &Address,
    account: &AccountView,
    mint: &AccountView,
    owner: &Address,
) -> ProgramResult {
    match classify_token_program(token_program)? {
        TokenFlavor::Spl => spl_ix::InitializeAccount3::new(account, mint, owner).invoke(),
        TokenFlavor::Token2022 => t22_ix::InitializeAccount3::new(account, mint, owner).invoke(),
    }
}

/// Invoke `TransferChecked` via Anza's `pinocchio-token` or `pinocchio-token-2022`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub fn invoke_transfer_checked(
    token_program: &Address,
    source: &AccountView,
    mint: &AccountView,
    destination: &AccountView,
    authority: &AccountView,
    amount: u64,
    decimals: u8,
    signers: &[Signer],
) -> ProgramResult {
    if amount == 0 {
        return Ok(());
    }
    match classify_token_program(token_program)? {
        TokenFlavor::Spl => {
            spl_ix::TransferChecked::new(source, mint, destination, authority, amount, decimals)
                .invoke_signed(signers)
        }
        TokenFlavor::Token2022 => {
            t22_ix::TransferChecked::new(source, mint, destination, authority, amount, decimals)
                .invoke_signed(signers)
        }
    }
}
