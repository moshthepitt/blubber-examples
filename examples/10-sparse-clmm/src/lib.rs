//! Single-PDA sparse dynamic bin AMM (`10-sparse-clmm`) built with Pinocchio
//! and Blubber `0.8.0` (`#![forbid(unsafe_code)]`, `#![no_std]`, zero heap).
//!
//! Architecture:
//! - [`Pool`]: single PDA (`#[blubber::account(verus)]`, **zero mirror structs**)
//!   storing config, custody totals, and a sparse sorted `Map<BinId, BinState>`
//!   (`36 B/bin`, `0 B` variable directory, `222 B` fixed `dataSlice` prefix).
//! - [`Position`]: per-owner PDA (`#[blubber::account(verus)]`) storing
//!   `Map<BinId, u128>` (`20 B/bin`, no 70-bin cap) with live rent refunds on
//!   `RemoveLiquidity`.
//! - Every fixed-point pricing, exact-pull share accounting, constant-sum swap,
//!   and byte-level [`Pool`] mutation delegates to [`logic`], verified directly
//!   by Verus (`--no-cheating --rlimit 60`).

#![cfg_attr(target_os = "solana", no_std)]
#![forbid(unsafe_code)]

pub mod logic;
pub mod state;

pub use state::{BinId, BinState, Pool, Position};

#[cfg(not(verus_only))]
pub use state::{PoolInit, PoolMut, PoolRef, PositionInit, PositionMut, PositionRef};

#[cfg(not(verus_only))]
mod runtime {
    use blubber::collections::MapRef;
    use blubber::guard::{
        require_authority, require_canonical_pda, require_distinct, require_program,
        require_signer, require_writable, IxCursor,
    };
    use blubber::pinocchio::{self, Handle, Payer};
    use blubber::pinocchio_sdk::{
        address::address_eq,
        cpi::{Seed, Signer},
        error::ProgramError,
        sysvars::{rent::Rent, Sysvar},
        AccountView, Address, ProgramResult,
    };
    use blubber::{ErrorKind, WireAddress};
    use pinocchio_system::instructions::{CreateAccountAllowPrefund, Funding as SysFunding};
    use pinocchio_token::instructions::{
        CloseAccount as SplCloseAccount, InitializeAccount3 as SplInitAccount3,
        Transfer as SplTransfer,
    };
    use pinocchio_token::state::{Account as TokenAccount, AccountState, Mint as TokenMint};

    use crate::logic::{self, LogicError, SwapStep, MAX_ADD_BINS, MAX_REMOVE_BINS, MAX_SWAP_BINS};
    use crate::state::{BinId, BinState, Pool, PoolInit, PoolMut, PoolRef, Position, PositionInit};

    pub const POOL_SEED: &[u8] = b"pool";
    pub const VAULT_X_SEED: &[u8] = b"vault_x";
    pub const VAULT_Y_SEED: &[u8] = b"vault_y";
    pub const POSITION_SEED: &[u8] = b"position";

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
    fn to_wire(addr: &Address) -> WireAddress {
        WireAddress::new(addr.to_bytes())
    }

    #[inline(always)]
    fn wire_eq_addr(wire: WireAddress, addr: &Address) -> bool {
        wire.to_bytes() == addr.to_bytes()
    }

    #[derive(Clone, Copy)]
    struct PoolSignerSeeds {
        authority: WireAddress,
        token_x_mint: WireAddress,
        token_y_mint: WireAddress,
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
                Seed::from(self.authority.as_bytes().as_slice()),
                Seed::from(self.token_x_mint.as_bytes().as_slice()),
                Seed::from(self.token_y_mint.as_bytes().as_slice()),
                Seed::from(&self.bin_step_le),
                Seed::from(&self.bump),
            ]
        }
    }

    fn check_spl_mint(mint: &AccountView) -> ProgramResult {
        let parsed = TokenMint::from_account_view(mint).map_err(|_| ClmmError::InvalidMint)?;
        if !parsed.is_initialized() {
            return Err(ClmmError::InvalidMint.into());
        }
        Ok(())
    }

    /// Strict Anza `pinocchio-token` validation (rejects Token-2022/TLVs,
    /// uninitialized/frozen accounts, active delegates, and close authorities).
    fn check_spl_token(
        view: &AccountView,
        expected_mint: WireAddress,
        expected_owner: Option<&Address>,
        strict_vault: bool,
    ) -> Result<u64, ProgramError> {
        let tok = TokenAccount::from_account_view(view)?;
        if tok.state()? != AccountState::Initialized {
            return Err(ProgramError::InvalidAccountData);
        }
        if tok.mint().to_bytes() != expected_mint.to_bytes() {
            return Err(ProgramError::InvalidAccountData);
        }
        if let Some(owner) = expected_owner {
            if !address_eq(tok.owner(), owner) {
                return Err(ProgramError::IllegalOwner);
            }
        }
        if strict_vault && (tok.has_delegate() || tok.has_close_authority()) {
            return Err(ProgramError::InvalidAccountData);
        }
        Ok(tok.amount())
    }

    fn check_pool_vaults(
        p: &PoolRef<'_>,
        pool_addr: &Address,
        vault_x: &AccountView,
        vault_y: &AccountView,
    ) -> Result<(u64, u64), ProgramError> {
        if !wire_eq_addr(p.vault_x(), vault_x.address())
            || !wire_eq_addr(p.vault_y(), vault_y.address())
        {
            return Err(ProgramError::InvalidAccountData);
        }
        let bal_x = check_spl_token(vault_x, p.token_x_mint(), Some(pool_addr), true)?;
        let bal_y = check_spl_token(vault_y, p.token_y_mint(), Some(pool_addr), true)?;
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
            space: TokenAccount::LEN as u64,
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
            bin,
            price_q64,
            x_for_y,
            rem_in,
            base_fee_bps,
            protocol_share_bps,
        )?)
    }

    /// Locate the first bin index in `bins` with available output liquidity for a
    /// swap starting at `active_id` in direction `x_for_y` (`O(log N)`).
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
                b,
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
        if logic::check_totals_swap(
            p.total_reserve_x(),
            p.total_reserve_y(),
            p.protocol_fee_x(),
            p.protocol_fee_y(),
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

    pub fn process_instruction(
        program_id: &Address,
        accounts: &mut [AccountView],
        data: &[u8],
    ) -> ProgramResult {
        let mut cursor = IxCursor::new(data);
        let tag = cursor.take::<u8>()?;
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
    #[inline(never)]
    fn handle_initialize_pool(
        program_id: &Address,
        accounts: &mut [AccountView],
        mut cursor: IxCursor<'_>,
    ) -> ProgramResult {
        let bin_step_bps = cursor.take::<u16>()?;
        let base_fee_bps = cursor.take::<u16>()?;
        let protocol_share_bps = cursor.take::<u16>()?;
        let active_id = cursor.take::<i32>()?;
        cursor.finish()?;

        let [pool, authority, token_x_mint, token_y_mint, vault_x, vault_y, system_program, token_program] =
            accounts
        else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };

        require_signer(authority)?;
        require_writable(authority)?;
        require_program(system_program, &pinocchio_system::ID)?;
        require_program(token_program, &pinocchio_token::ID)?;
        if address_eq(token_x_mint.address(), token_y_mint.address()) {
            return Err(ClmmError::SameMint.into());
        }
        require_distinct(&[
            pool.address(),
            authority.address(),
            token_x_mint.address(),
            token_y_mint.address(),
            vault_x.address(),
            vault_y.address(),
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
        let bump = require_canonical_pda(pool.address(), program_id, &pool_seeds)?;
        let vault_x_bump = require_canonical_pda(
            vault_x.address(),
            program_id,
            &[VAULT_X_SEED, pool.address().as_ref()],
        )?;
        let vault_y_bump = require_canonical_pda(
            vault_y.address(),
            program_id,
            &[VAULT_Y_SEED, pool.address().as_ref()],
        )?;

        let rent_min = Rent::get()?.try_minimum_balance(TokenAccount::LEN)?;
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

        pinocchio::create::<Pool>(
            pool,
            program_id,
            Payer::Signer {
                payer: authority,
                system_program,
            },
            0,
            Some(&pool_seeds),
            PoolInit {
                authority: to_wire(authority.address()),
                token_x_mint: to_wire(token_x_mint.address()),
                token_y_mint: to_wire(token_y_mint.address()),
                vault_x: to_wire(vault_x.address()),
                vault_y: to_wire(vault_y.address()),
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

        require_signer(owner)?;
        require_writable(owner)?;
        require_program(system_program, &pinocchio_system::ID)?;
        require_distinct(&[pool.address(), position.address(), owner.address()])?;

        pinocchio::read::<Pool, _>(pool, program_id, |_| Ok(()))?;

        let pos_seeds = [
            POSITION_SEED,
            pool.address().as_ref(),
            owner.address().as_ref(),
        ];
        let bump = require_canonical_pda(position.address(), program_id, &pos_seeds)?;

        pinocchio::create::<Position>(
            position,
            program_id,
            Payer::Signer {
                payer: owner,
                system_program,
            },
            0,
            Some(&pos_seeds),
            PositionInit {
                pool: to_wire(pool.address()),
                owner: to_wire(owner.address()),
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
        total_used_x: u64,
        total_used_y: u64,
        bin_ids: [BinId; MAX_ADD_BINS],
        pool_states: [BinState; MAX_ADD_BINS],
        pos_shares: [u128; MAX_ADD_BINS],
        pool_is_new: [bool; MAX_ADD_BINS],
        pos_is_new: [bool; MAX_ADD_BINS],
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn plan_add_batch(
        pool_h: &Handle<'_, Pool>,
        pos_h: &Handle<'_, Position>,
        owner: &AccountView,
        user_x: &AccountView,
        user_y: &AccountView,
        vault_x: &AccountView,
        vault_y: &AccountView,
        reqs: &[AddReq],
        out: &mut AddPlanBatch,
    ) -> ProgramResult {
        let mut existing_shares = [0u128; MAX_ADD_BINS];
        pos_h.read(|pos| {
            let shares = pos.shares()?;
            for (i, req) in reqs.iter().enumerate() {
                match shares.get(&req.bin_id)? {
                    Some(s) => {
                        existing_shares[i] = s;
                        out.pos_is_new[i] = false;
                    }
                    None => {
                        out.pos_is_new[i] = true;
                    }
                }
            }
            Ok(())
        })?;

        let mut total_used_x = 0u64;
        let mut total_used_y = 0u64;
        let pool_addr = *pool_h.address();
        pool_h.read(|p| {
            if p.paused()? {
                return Err(ClmmError::Paused.into());
            }
            check_pool_vaults(&p, &pool_addr, vault_x, vault_y)?;
            check_spl_token(user_x, p.token_x_mint(), Some(owner.address()), false)?;
            check_spl_token(user_y, p.token_y_mint(), Some(owner.address()), false)?;

            let bin_step_bps = p.bin_step_bps();
            let active_id = p.active_id().0;
            let bins = p.bins()?;
            for (i, req) in reqs.iter().enumerate() {
                let price_q64 = logic::bin_price_q64(bin_step_bps, req.bin_id.0)?;
                let existing_bin = match bins.get(&req.bin_id)? {
                    Some(b) => {
                        out.pool_is_new[i] = false;
                        b
                    }
                    None => {
                        out.pool_is_new[i] = true;
                        BinState::default()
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
                out.pool_states[i] = plan.next_bin;
                out.pos_shares[i] = next_user_shares;
            }
            logic::check_totals_add(
                p.total_reserve_x(),
                p.total_reserve_y(),
                p.protocol_fee_x(),
                p.protocol_fee_y(),
                total_used_x,
                total_used_y,
            )?;
            Ok(())
        })?;

        out.count = reqs.len();
        out.total_used_x = total_used_x;
        out.total_used_y = total_used_y;
        Ok(())
    }

    #[inline(never)]
    fn apply_add_pool(
        pool_h: &mut Handle<'_, Pool>,
        payer: Payer<'_>,
        plan: &AddPlanBatch,
    ) -> ProgramResult {
        let mut new_entries = [(BinId(0), BinState::default()); MAX_ADD_BINS];
        let mut new_len = 0usize;
        pool_h.edit_grow(payer, |mut p: PoolMut<'_>| {
            let (rx, ry) = logic::check_totals_add(
                p.total_reserve_x(),
                p.total_reserve_y(),
                p.protocol_fee_x(),
                p.protocol_fee_y(),
                plan.total_used_x,
                plan.total_used_y,
            )?;
            p.set_total_reserve_x(rx);
            p.set_total_reserve_y(ry);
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
        pos_h: &mut Handle<'_, Position>,
        payer: Payer<'_>,
        plan: &AddPlanBatch,
    ) -> ProgramResult {
        let mut new_entries = [(BinId(0), 0u128); MAX_ADD_BINS];
        let mut new_len = 0usize;
        pos_h.edit_grow(payer, |mut pos| {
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
    #[inline(never)]
    fn handle_add_liquidity(
        program_id: &Address,
        accounts: &mut [AccountView],
        mut cursor: IxCursor<'_>,
    ) -> ProgramResult {
        let count = cursor.take::<u8>()? as usize;
        if count == 0 || count > MAX_ADD_BINS {
            return Err(ClmmError::InvalidBatchSize.into());
        }
        let mut reqs = [AddReq::default(); MAX_ADD_BINS];
        let mut prev_bin: Option<BinId> = None;
        for slot in &mut reqs[..count] {
            let bin_id = BinId(cursor.take::<i32>()?);
            let amount_x = cursor.take::<u64>()?;
            let amount_y = cursor.take::<u64>()?;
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

        let [pool, position, owner, user_x, user_y, vault_x, vault_y, system_program, token_program] =
            accounts
        else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(owner)?;
        require_program(system_program, &pinocchio_system::ID)?;
        require_program(token_program, &pinocchio_token::ID)?;
        require_distinct(&[
            pool.address(),
            position.address(),
            owner.address(),
            user_x.address(),
            user_y.address(),
            vault_x.address(),
            vault_y.address(),
        ])?;

        let pool_addr = *pool.address();
        let mut pos_h = pinocchio::open::<Position>(position, program_id, |pos| {
            require_authority(pos.owner().as_bytes(), owner.address())?;
            if !wire_eq_addr(pos.pool(), &pool_addr) {
                return Err(blubber::Error::new(ErrorKind::WrongOwner, 0).into());
            }
            Ok(())
        })?;
        let mut pool_h = pinocchio::open::<Pool>(pool, program_id, |p| {
            if p.paused()? {
                return Err(ClmmError::Paused.into());
            }
            Ok(())
        })?;

        let mut plan = AddPlanBatch::default();
        plan_add_batch(
            &pool_h,
            &pos_h,
            owner,
            user_x,
            user_y,
            vault_x,
            vault_y,
            &reqs[..count],
            &mut plan,
        )?;

        let payer = Payer::Signer {
            payer: owner,
            system_program,
        };
        pinocchio::cpi_locked(&mut pos_h, |_| apply_add_pool(&mut pool_h, payer, &plan))?;
        pinocchio::cpi_locked(&mut pool_h, |_| {
            apply_add_position(&mut pos_h, payer, &plan)
        })?;

        let used_x = plan.total_used_x;
        let used_y = plan.total_used_y;
        pinocchio::cpi_locked((&mut pool_h, &mut pos_h), |_| {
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
    #[inline(never)]
    fn handle_remove_liquidity(
        program_id: &Address,
        accounts: &mut [AccountView],
        mut cursor: IxCursor<'_>,
    ) -> ProgramResult {
        let count = cursor.take::<u8>()? as usize;
        if count == 0 || count > MAX_REMOVE_BINS {
            return Err(ClmmError::InvalidBatchSize.into());
        }
        let min_out_x = cursor.take::<u64>()?;
        let min_out_y = cursor.take::<u64>()?;
        let mut reqs = [RemoveReq::default(); MAX_REMOVE_BINS];
        let mut prev_bin: Option<BinId> = None;
        for slot in &mut reqs[..count] {
            let bin_id = BinId(cursor.take::<i32>()?);
            let burn_shares = cursor.take::<u128>()?;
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

        let [pool, position, owner, user_x, user_y, vault_x, vault_y, token_program] = accounts
        else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };

        require_signer(owner)?;
        require_writable(owner)?;
        require_program(token_program, &pinocchio_token::ID)?;
        require_distinct(&[
            pool.address(),
            position.address(),
            owner.address(),
            user_x.address(),
            user_y.address(),
            vault_x.address(),
            vault_y.address(),
        ])?;

        let pool_addr = *pool.address();
        let mut user_shares = [0u128; MAX_REMOVE_BINS];
        let mut pos_h = pinocchio::open::<Position>(position, program_id, |pos| {
            require_authority(pos.owner().as_bytes(), owner.address())?;
            if !wire_eq_addr(pos.pool(), &pool_addr) {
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
        let mut pool_h = pinocchio::open::<Pool>(pool, program_id, |p| {
            check_pool_vaults(&p, &pool_addr, vault_x, vault_y)?;
            check_spl_token(user_x, p.token_x_mint(), Some(owner.address()), false)?;
            check_spl_token(user_y, p.token_y_mint(), Some(owner.address()), false)?;
            signer_seeds = Some(PoolSignerSeeds::from_ref(&p));
            Ok(())
        })?;

        let (total_out_x, total_out_y) = pool_h.edit(|mut p| {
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
                        existing,
                        user_shares[i],
                        reqs[i].burn_shares,
                    )?;
                    total_x = total_x.checked_add(plan.out_x).ok_or(ClmmError::Overflow)?;
                    total_y = total_y.checked_add(plan.out_y).ok_or(ClmmError::Overflow)?;
                    if plan.next_bin.total_shares == 0 {
                        remove_keys[remove_len] = reqs[i].bin_id;
                        remove_len += 1;
                    } else {
                        bins.upsert(&reqs[i].bin_id, plan.next_bin)?;
                    }
                }
                if remove_len > 0 {
                    bins.remove_sorted(&remove_keys[..remove_len])?;
                }
            }
            if total_x < min_out_x || total_y < min_out_y {
                return Err(ClmmError::SlippageExceeded.into());
            }
            let (rx, ry) = logic::check_totals_remove(
                p.total_reserve_x(),
                p.total_reserve_y(),
                total_x,
                total_y,
            )?;
            p.set_total_reserve_x(rx);
            p.set_total_reserve_y(ry);
            Ok((total_x, total_y))
        })?;

        pos_h.edit(|mut pos| {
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
        pinocchio::cpi_locked((&mut pool_h, &mut pos_h), |[pool_view, _]| {
            spl_transfer_pool_signed(vault_x, user_x, pool_view, &seeds, total_out_x)?;
            spl_transfer_pool_signed(vault_y, user_y, pool_view, &seeds, total_out_y)?;
            Ok(())
        })?;

        // Trim AFTER SPL CPIs: keep high-water-mark lamports on shared `Pool` (anti-MEV
        // lamport recycling) while refunding single-owner `Position` rent live to `owner`.
        pool_h.trim(None)?;
        pos_h.trim(Some(owner))?;
        Ok(())
    }

    /// Ix 4: ClosePosition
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

        require_signer(owner)?;
        require_writable(owner)?;
        require_distinct(&[position.address(), owner.address()])?;

        let pos_h = pinocchio::open::<Position>(position, program_id, |pos| {
            require_authority(pos.owner().as_bytes(), owner.address())?;
            if pos.shares()?.len()? != 0 {
                return Err(ClmmError::PositionNotEmpty.into());
            }
            Ok(())
        })?;
        pos_h.close(owner)
    }

    /// Ix 5: Swap { x_for_y: bool, amount_in: u64, min_amount_out: u64 }
    #[inline(never)]
    fn handle_swap(
        program_id: &Address,
        accounts: &mut [AccountView],
        mut cursor: IxCursor<'_>,
    ) -> ProgramResult {
        let x_for_y = cursor.take::<bool>()?;
        let amount_in = cursor.take::<u64>()?;
        let min_amount_out = cursor.take::<u64>()?;
        cursor.finish()?;

        if amount_in == 0 {
            return Err(ClmmError::ZeroAmount.into());
        }

        let [pool, trader, user_x, user_y, vault_x, vault_y, token_program] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };

        require_signer(trader)?;
        require_program(token_program, &pinocchio_token::ID)?;
        require_distinct(&[
            pool.address(),
            trader.address(),
            user_x.address(),
            user_y.address(),
            vault_x.address(),
            vault_y.address(),
        ])?;

        let mut signer_seeds = None;
        let pool_addr = *pool.address();
        let mut pool_h = pinocchio::open::<Pool>(pool, program_id, |p| {
            if p.paused()? {
                return Err(ClmmError::Paused.into());
            }
            check_pool_vaults(&p, &pool_addr, vault_x, vault_y)?;
            check_spl_token(user_x, p.token_x_mint(), Some(trader.address()), false)?;
            check_spl_token(user_y, p.token_y_mint(), Some(trader.address()), false)?;
            signer_seeds = Some(PoolSignerSeeds::from_ref(&p));
            Ok(())
        })?;

        let (total_in, total_out) = pool_h.edit(|mut p| {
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
                        bins.upsert(&bin_id, step.next_bin)?;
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
            let (rx, ry, px, py) = logic::check_totals_swap(
                p.total_reserve_x(),
                p.total_reserve_y(),
                p.protocol_fee_x(),
                p.protocol_fee_y(),
                x_for_y,
                total_in,
                total_out,
                total_proto_fee,
            )?;
            p.set_total_reserve_x(rx);
            p.set_total_reserve_y(ry);
            p.set_protocol_fee_x(px);
            p.set_protocol_fee_y(py);
            Ok((total_in, total_out))
        })?;

        let seeds = signer_seeds.ok_or(ProgramError::InvalidAccountData)?;
        pinocchio::cpi_locked(&mut pool_h, |[pool_view]| {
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
    /// Executes the Verus-verified stateless `&mut [u8]` kernel directly on
    /// `Pool` account bytes via `Handle::edit_bytes`.
    #[inline(never)]
    fn handle_set_paused(
        program_id: &Address,
        accounts: &mut [AccountView],
        mut cursor: IxCursor<'_>,
    ) -> ProgramResult {
        let paused = cursor.take::<bool>()?;
        cursor.finish()?;

        let [pool, authority] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        require_signer(authority)?;
        require_distinct(&[pool.address(), authority.address()])?;

        let mut pool_h = pinocchio::open::<Pool>(pool, program_id, |p| {
            require_authority(p.authority().as_bytes(), authority.address())
        })?;
        pool_h.edit_bytes(|buf, _used| {
            logic::pool_set_paused_in_place(buf, paused).map_err(ProgramError::from)
        })
    }

    /// Ix 7: CollectProtocolFees
    ///
    /// Executes the Verus-verified stateless `&mut [u8]` fee-collection kernel
    /// directly on `Pool` account bytes via `Handle::edit_bytes`.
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
        require_distinct(&[
            pool.address(),
            authority.address(),
            recipient_x.address(),
            recipient_y.address(),
            vault_x.address(),
            vault_y.address(),
        ])?;

        let mut signer_seeds = None;
        let mut vault_bals = (0u64, 0u64);
        let pool_addr = *pool.address();
        let mut pool_h = pinocchio::open::<Pool>(pool, program_id, |p| {
            require_authority(p.authority().as_bytes(), authority.address())?;
            vault_bals = check_pool_vaults(&p, &pool_addr, vault_x, vault_y)?;
            check_spl_token(recipient_x, p.token_x_mint(), None, false)?;
            check_spl_token(recipient_y, p.token_y_mint(), None, false)?;
            signer_seeds = Some(PoolSignerSeeds::from_ref(&p));
            Ok(())
        })?;

        let (claim_x, claim_y) = pool_h.edit_bytes(|buf, _used| {
            logic::pool_collect_fees_in_place(buf, vault_bals.0, vault_bals.1).map_err(|err| {
                match err {
                    LogicError::ZeroAmount => ProgramError::from(ClmmError::NoFeesToCollect),
                    other => other.into(),
                }
            })
        })?;

        let seeds = signer_seeds.ok_or(ProgramError::InvalidAccountData)?;
        pinocchio::cpi_locked(&mut pool_h, |[pool_view]| {
            spl_transfer_pool_signed(vault_x, recipient_x, pool_view, &seeds, claim_x)?;
            spl_transfer_pool_signed(vault_y, recipient_y, pool_view, &seeds, claim_y)?;
            Ok(())
        })
    }

    /// Ix 8: ClosePool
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

        require_signer(authority)?;
        require_writable(authority)?;
        require_program(token_program, &pinocchio_token::ID)?;
        require_distinct(&[
            pool.address(),
            authority.address(),
            vault_x.address(),
            vault_y.address(),
        ])?;

        let mut signer_seeds = None;
        let pool_addr = *pool.address();
        let mut pool_h = pinocchio::open::<Pool>(pool, program_id, |p| {
            require_authority(p.authority().as_bytes(), authority.address())?;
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
        pinocchio::cpi_locked(&mut pool_h, |[pool_view]| {
            let s = seeds.as_seeds();
            let signer = [Signer::from(&s)];
            SplCloseAccount::new(vault_x, authority, pool_view).invoke_signed(&signer)?;
            SplCloseAccount::new(vault_y, authority, pool_view).invoke_signed(&signer)?;
            Ok(())
        })?;

        pool_h.close(authority)
    }
}

#[cfg(not(verus_only))]
pub use runtime::{
    find_first_swap_bin, process_instruction, quote_pool, ClmmError, SwapQuote, POOL_SEED,
    POSITION_SEED, VAULT_X_SEED, VAULT_Y_SEED,
};
