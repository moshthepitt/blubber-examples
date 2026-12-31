//! Verus-verified stateless `&mut [u8]` Percolator risk engine (`#![no_std]`,
//! `#![forbid(unsafe_code)]`, **zero mirror structs**).
//!
//! Directly proves all 5 Percolator theorems over raw [`TraderAccount`] and
//! [`Clearinghouse`] Blubber Wire Format v2 bytes under
//! `cargo verus verify -p blubber-example-percolator -- --no-cheating --rlimit 60`:
//! 1. **Global Waterfall Solvency & Source-Domain Isolation** (`C` / `P` / `I` / `Residual`, dead LP shares + epoch invalidation)
//! 2. **Linear Slot PnL Warmup Soundness & Monotonic Uniform Haircut** (`h_d' >= h_d`, zero-write atomicity)
//! 3. **`O(1)` Inventory-Free Opposing-Side `(A, K, epoch)` ADL + Lossless `wiped_epochs`** (exact mark+funding+haircut PnL)
//! 4. **Arbitrary-Subset & 2-Step Sequential Sybil Non-Extraction** (`#24` inductive `Seq<u64>` proof)
//! 5. **Strict Oracle Cap (`#36`/`#82`), Strictly Monotonic Slot (`#78`), Funding Cap, Waterfall & Flat-Exit Liveness (`#81`/`#250`)**

#![allow(
    clippy::manual_range_contains,
    clippy::assign_op_pattern,
    clippy::question_mark,
    clippy::too_many_arguments,
    clippy::manual_abs_diff,
    clippy::implicit_saturating_sub,
    clippy::manual_unwrap_or
)]

use crate::state::{DomainState, MarketId, PositionLeg, TraderAccount, WipedKey};
use vstd::prelude::*;

verus! {

/// Basis-point denominator (`100%`).
pub const BPS_DENOM: u128 = 10_000;
/// Price and USD-e6 fixed-point scale (`10^6`).
pub const PRICE_SCALE: u128 = 1_000_000;
/// Cumulative funding index scale (`10^9`).
pub const FUNDING_SCALE: i128 = 1_000_000_000;
/// Multiplicative ADL scale factor (`1.0 == 10^9`).
pub const ADL_SCALE: u64 = 1_000_000_000;
/// Mandatory ceiling on per-market oracle price jump cap (`25%` = `2_500 bps`, `#36`).
pub const MAX_ORACLE_PRICE_CAP_BPS: u16 = 2_500;
/// Upper sanity bound on oracle price (`$1,000,000` in e6) preventing notional overflows.
pub const MAX_ORACLE_PRICE_E6: u64 = 1_000_000_000_000;
/// Maximum oracle age in slots allowed for trading and open-position withdrawals (`150` slots).
pub const MAX_ORACLE_STALENESS_SLOTS: u64 = 150;
/// Maximum absolute funding delta per elapsed slot in basis points of `prev_price_e6` (`1%` = `100 bps`).
pub const MAX_FUNDING_BPS_PER_SLOT: u16 = 100;
/// Minimum non-zero leg size (`1_000` = `0.001` base units), guaranteeing no live partial-ADL leg truncates to `0`.
pub const MIN_LEG_SIZE_E6: u64 = 1_000;
/// Minimum surviving `adl_scale_e9` (`1_000_000` = `0.1%` of `ADL_SCALE`); below this, partial ADL promotes to 100% wipe.
pub const MIN_ADL_SCALE: u64 = 1_000_000;
/// Maximum trading fee (`5%` = `500 bps`).
pub const MAX_FEE_BPS: u16 = 500;
/// Maximum initial margin ratio (`50%` = `5_000 bps`).
pub const MAX_IMR_BPS: u16 = 5_000;
/// Liquidator reward rate (`1%` = `100 bps`), routed strictly into `warming_pnl_e6` (`#22`).
pub const LIQ_BONUS_BPS: u16 = 100;
/// Permanently locked dead LP shares on initial epoch deposit (blocks first-depositor inflation).
pub const DEAD_INSURANCE_SHARES: u64 = 1_000;
/// Minimum initial LP insurance deposit (`2 * DEAD_INSURANCE_SHARES`).
pub const MIN_INITIAL_LP_DEPOSIT: u64 = 2_000;

/// Errors returned by the verified Percolator risk engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineError {
    InvalidParams,
    Overflow,
    InsufficientCapital,
    InsufficientShares,
    StaleOracleSlot,
    PriceCapExceeded,
    MarginViolation,
    NotLiquidatable,
    DomainMismatch,
    Paused,
    PositionNotEmpty,
    ZeroAmount,
    AccountFrozen,
}

/// Outcome of an `O(1)` opposing-side ADL reduction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdlOutcome {
    pub next_oi: u64,
    pub next_scale: u64,
    pub next_k: i128,
    pub next_epoch: u32,
    pub wiped_final_k: Option<i128>,
}

/// Spec definition of canonical composite `WipedKey`.
pub open spec fn spec_wiped_key(market_id: MarketId, is_short: bool, epoch: u32) -> u64 {
    let sb: u64 = if is_short { 1u64 } else { 0u64 };
    ((market_id.0 as u64) << 33) | (sb << 32) | (epoch as u64)
}

/// Build the canonical composite `WipedKey` for a 100%-wiped ADL epoch.
pub fn make_wiped_key(market_id: MarketId, is_short: bool, epoch: u32) -> (k: WipedKey)
    ensures
        k.0 == spec_wiped_key(market_id, is_short, epoch),
{
    let sb: u64 = if is_short { 1u64 } else { 0u64 };
    let raw: u64 = ((market_id.0 as u64) << 33) | (sb << 32) | (epoch as u64);
    WipedKey(raw)
}

/// Proves `make_wiped_key` is strictly injective over `(market_id, is_short, epoch)`.
pub proof fn lemma_make_wiped_key_injective(
    m1: MarketId,
    s1: bool,
    e1: u32,
    m2: MarketId,
    s2: bool,
    e2: u32,
)
    requires
        spec_wiped_key(m1, s1, e1) == spec_wiped_key(m2, s2, e2),
    ensures
        m1 == m2 && s1 == s2 && e1 == e2,
{
    let m1v: u16 = m1.0;
    let m2v: u16 = m2.0;
    let s1b: u64 = if s1 { 1u64 } else { 0u64 };
    let s2b: u64 = if s2 { 1u64 } else { 0u64 };
    let sb1: u64 = s1b << 32;
    let sb2: u64 = s2b << 32;
    let a = ((m1v as u64) << 33) | sb1 | (e1 as u64);
    let b = ((m2v as u64) << 33) | sb2 | (e2 as u64);
    assert(a == b);
    assert((a as u32) == e1 && (b as u32) == e2) by (bit_vector)
        requires
            a == ((m1v as u64) << 33) | (s1b << 32) | (e1 as u64),
            b == ((m2v as u64) << 33) | (s2b << 32) | (e2 as u64),
            s1b <= 1u64,
            s2b <= 1u64;
    assert(((a >> 32) & 1u64) == s1b && ((b >> 32) & 1u64) == s2b) by (bit_vector)
        requires
            a == ((m1v as u64) << 33) | (s1b << 32) | (e1 as u64),
            b == ((m2v as u64) << 33) | (s2b << 32) | (e2 as u64),
            s1b <= 1u64,
            s2b <= 1u64;
    assert((a >> 33) == (m1v as u64) && (b >> 33) == (m2v as u64)) by (bit_vector)
        requires
            a == ((m1v as u64) << 33) | (s1b << 32) | (e1 as u64),
            b == ((m2v as u64) << 33) | (s2b << 32) | (e2 as u64),
            s1b <= 1u64,
            s2b <= 1u64;
    assert(m1v == m2v);
    assert(m1 == MarketId(m1v) && m2 == MarketId(m2v));
    assert(s1b == s2b);
    assert(s1 == s2);
    assert(e1 == e2);
}

proof fn lemma_u64_mul_fits_u128(a: u64, b: u64)
    ensures
        (a as int) * (b as int) <= u128::MAX as int,
{
    assert((a as int) * (b as int) <= u128::MAX as int) by (nonlinear_arith)
        requires
            0 <= a as int <= u64::MAX as int,
            0 <= b as int <= u64::MAX as int;
}

// ===========================================================================
// Theorem 1: Global Waterfall Solvency & Source-Domain Isolation
// ===========================================================================

/// Trading-fee waterfall split:
/// - When `insurance_shares == 0`: **100%** of `fee_e6` routes to `Residual_d` so unowned
///   protocol fees never sit in `insurance_e6` (closes first-LP fee-theft attack).
/// - When `insurance_shares > 0`: `50%` -> LP insurance (`I_d`), `50%` -> `Residual_d`
///   (odd 1-atom remainder goes to `Residual_d`).
pub fn credit_fee_waterfall(
    fee_e6: u64,
    insurance_e6: u64,
    insurance_shares: u64,
    residual_e6: u64,
) -> (res: Result<(u64, u64), EngineError>)
    ensures
        match res {
            Ok((next_ins, next_res)) => {
                &&& (next_ins as int) + (next_res as int)
                    == (insurance_e6 as int) + (residual_e6 as int) + (fee_e6 as int)
                &&& next_ins >= insurance_e6
                &&& next_res >= residual_e6
                &&& (insurance_shares == 0 ==> next_ins == insurance_e6)
            },
            Err(EngineError::Overflow) => true,
            Err(_) => false,
        },
{
    let to_ins = if insurance_shares == 0 { 0u64 } else { fee_e6 / 2 };
    let to_res = fee_e6 - to_ins;
    let next_ins = match insurance_e6.checked_add(to_ins) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let next_res = match residual_e6.checked_add(to_res) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    Ok((next_ins, next_res))
}

/// Verus-verified in-place senior capital deposit directly on [`TraderAccount`] bytes.
///
/// Proves exact `capital_e6` addition, untouched `ins_shares` (at offset `80..88`),
/// `ins_epoch`, `owner`, `domain_id`, `matured_pnl_e6`, `warming_pnl_e6`, header, and
/// variable `legs` tail, plus zero-write atomicity on any error.
pub fn deposit_capital_in_place(
    bytes: &mut [u8],
    received_e6: u64,
) -> (res: Result<u64, EngineError>)
    requires
        old(bytes)@.len() >= TraderAccount::spec_min_account_len() as int,
    ensures
        match res {
            Ok(new_cap) => {
                &&& received_e6 > 0
                &&& final(bytes)@.len() == old(bytes)@.len()
                &&& TraderAccount::spec_capital_e6(final(bytes)@) == new_cap
                &&& new_cap as int
                    == TraderAccount::spec_capital_e6(old(bytes)@) as int + received_e6 as int
                &&& TraderAccount::spec_ins_shares(final(bytes)@)
                    == TraderAccount::spec_ins_shares(old(bytes)@)
                &&& TraderAccount::spec_ins_epoch(final(bytes)@)
                    == TraderAccount::spec_ins_epoch(old(bytes)@)
                &&& TraderAccount::spec_owner(final(bytes)@)
                    == TraderAccount::spec_owner(old(bytes)@)
                &&& TraderAccount::spec_domain_id(final(bytes)@)
                    == TraderAccount::spec_domain_id(old(bytes)@)
                &&& TraderAccount::spec_matured_pnl_e6(final(bytes)@)
                    == TraderAccount::spec_matured_pnl_e6(old(bytes)@)
                &&& TraderAccount::spec_warming_pnl_e6(final(bytes)@)
                    == TraderAccount::spec_warming_pnl_e6(old(bytes)@)
                &&& forall|i: int| 0 <= i < 16 ==> final(bytes)@[i] == old(bytes)@[i]
                &&& final(bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    final(bytes)@.len() as int,
                ) =~= old(bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    old(bytes)@.len() as int,
                )
            },
            Err(_) => final(bytes)@ =~= old(bytes)@,
        },
{
    if received_e6 == 0 {
        return Err(EngineError::ZeroAmount);
    }
    let cur = match TraderAccount::get_capital_e6(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let next = match cur.checked_add(received_e6) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let _ = TraderAccount::set_capital_e6(bytes, next);
    Ok(next)
}

/// End-to-end verified `TraderAccount` deposit including Blubber envelope open + `commit_edit`.
pub fn deposit_capital_committed(
    bytes: &mut [u8],
    disc: &[u8; 8],
    received_e6: u64,
) -> (res: Result<u64, EngineError>)
    ensures
        match res {
            Ok(new_cap) => {
                &&& received_e6 > 0
                &&& TraderAccount::spec_header_ok(final(bytes)@, *disc)
                &&& final(bytes)@.len() == old(bytes)@.len()
                &&& TraderAccount::spec_capital_e6(final(bytes)@) == new_cap
                &&& new_cap as int
                    == TraderAccount::spec_capital_e6(old(bytes)@) as int + received_e6 as int
                &&& TraderAccount::spec_ins_shares(final(bytes)@)
                    == TraderAccount::spec_ins_shares(old(bytes)@)
                &&& TraderAccount::spec_ins_epoch(final(bytes)@)
                    == TraderAccount::spec_ins_epoch(old(bytes)@)
                &&& TraderAccount::spec_owner(final(bytes)@)
                    == TraderAccount::spec_owner(old(bytes)@)
                &&& TraderAccount::spec_domain_id(final(bytes)@)
                    == TraderAccount::spec_domain_id(old(bytes)@)
                &&& TraderAccount::spec_matured_pnl_e6(final(bytes)@)
                    == TraderAccount::spec_matured_pnl_e6(old(bytes)@)
                &&& TraderAccount::spec_warming_pnl_e6(final(bytes)@)
                    == TraderAccount::spec_warming_pnl_e6(old(bytes)@)
                &&& final(bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    final(bytes)@.len() as int,
                ) =~= old(bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    old(bytes)@.len() as int,
                )
            },
            Err(_) => final(bytes)@ =~= old(bytes)@,
        },
{
    let hdr = match TraderAccount::open_edit_with_disc(bytes, disc) {
        Ok(h) => h,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let next = deposit_capital_in_place(bytes, received_e6)?;
    match TraderAccount::commit_edit(bytes, disc, hdr.used_len) {
        Ok(_) => Ok(next),
        Err(_) => Err(EngineError::InvalidParams),
    }
}

/// Verus-verified in-place senior capital withdrawal directly on [`TraderAccount`] bytes.
pub fn withdraw_capital_in_place(
    bytes: &mut [u8],
    amount_e6: u64,
) -> (res: Result<u64, EngineError>)
    requires
        old(bytes)@.len() >= TraderAccount::spec_min_account_len() as int,
    ensures
        match res {
            Ok(new_cap) => {
                &&& amount_e6 > 0
                &&& amount_e6 <= TraderAccount::spec_capital_e6(old(bytes)@)
                &&& final(bytes)@.len() == old(bytes)@.len()
                &&& TraderAccount::spec_capital_e6(final(bytes)@) == new_cap
                &&& new_cap == TraderAccount::spec_capital_e6(old(bytes)@) - amount_e6
                &&& TraderAccount::spec_ins_shares(final(bytes)@)
                    == TraderAccount::spec_ins_shares(old(bytes)@)
                &&& TraderAccount::spec_ins_epoch(final(bytes)@)
                    == TraderAccount::spec_ins_epoch(old(bytes)@)
                &&& TraderAccount::spec_owner(final(bytes)@)
                    == TraderAccount::spec_owner(old(bytes)@)
                &&& TraderAccount::spec_domain_id(final(bytes)@)
                    == TraderAccount::spec_domain_id(old(bytes)@)
                &&& TraderAccount::spec_matured_pnl_e6(final(bytes)@)
                    == TraderAccount::spec_matured_pnl_e6(old(bytes)@)
                &&& TraderAccount::spec_warming_pnl_e6(final(bytes)@)
                    == TraderAccount::spec_warming_pnl_e6(old(bytes)@)
                &&& forall|i: int| 0 <= i < 16 ==> final(bytes)@[i] == old(bytes)@[i]
                &&& final(bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    final(bytes)@.len() as int,
                ) =~= old(bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    old(bytes)@.len() as int,
                )
            },
            Err(_) => final(bytes)@ =~= old(bytes)@,
        },
{
    if amount_e6 == 0 {
        return Err(EngineError::ZeroAmount);
    }
    let cur = match TraderAccount::get_capital_e6(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let next = match cur.checked_sub(amount_e6) {
        Some(v) => v,
        None => return Err(EngineError::InsufficientCapital),
    };
    let _ = TraderAccount::set_capital_e6(bytes, next);
    Ok(next)
}

/// Verus-verified LP insurance deposit directly mutating `TraderAccount::ins_shares`
/// (at exact Bug C-1 byte offset `80..88`), `TraderAccount::ins_epoch`, and `DomainState`.
///
/// Closes all 3 LP-insurance vulnerabilities:
/// 1. Requires `insurance_shares == 0 ==> insurance_e6 == 0` (no unowned fee pool theft).
/// 2. Locks `DEAD_INSURANCE_SHARES` (`1_000`) permanently on first deposit (`received_e6 >= 2_000`)
///    to neutralize first-depositor share inflation.
/// 3. Automatically zeroes stale `trader.ins_shares` from wiped epochs (`trader.ins_epoch != domain.insurance_epoch`).
pub fn lp_insurance_deposit_in_place(
    domain: DomainState,
    trader_bytes: &mut [u8],
    received_e6: u64,
) -> (res: Result<(DomainState, u64), EngineError>)
    requires
        old(trader_bytes)@.len() >= TraderAccount::spec_min_account_len() as int,
    ensures
        match res {
            Ok((next_dom, minted)) => {
                let eff_old_shares: u64 =
                    if TraderAccount::spec_ins_epoch(old(trader_bytes)@) == domain.insurance_epoch {
                        TraderAccount::spec_ins_shares(old(trader_bytes)@)
                    } else {
                        0u64
                    };
                &&& received_e6 > 0
                &&& minted > 0
                &&& final(trader_bytes)@.len() == old(trader_bytes)@.len()
                &&& next_dom.insurance_e6 as int
                    == (domain.insurance_e6 as int) + (received_e6 as int)
                &&& next_dom.insurance_shares >= DEAD_INSURANCE_SHARES
                &&& (if domain.insurance_shares == 0 {
                    &&& domain.insurance_e6 == 0
                    &&& received_e6 >= MIN_INITIAL_LP_DEPOSIT
                    &&& minted == received_e6 - DEAD_INSURANCE_SHARES
                    &&& next_dom.insurance_shares == received_e6
                } else {
                    &&& domain.insurance_e6 > 0
                    &&& minted as int
                        == ((received_e6 as int) * (domain.insurance_shares as int))
                            / (domain.insurance_e6 as int)
                    &&& next_dom.insurance_shares as int
                        == (domain.insurance_shares as int) + (minted as int)
                })
                &&& next_dom.insurance_epoch == domain.insurance_epoch
                &&& next_dom.residual_e6 == domain.residual_e6
                &&& next_dom.pnl_pos_tot_e6 == domain.pnl_pos_tot_e6
                &&& next_dom.total_capital_e6 == domain.total_capital_e6
                &&& TraderAccount::spec_ins_shares(final(trader_bytes)@) as int
                    == (eff_old_shares as int) + (minted as int)
                &&& TraderAccount::spec_ins_epoch(final(trader_bytes)@) == domain.insurance_epoch
                &&& TraderAccount::spec_capital_e6(final(trader_bytes)@)
                    == TraderAccount::spec_capital_e6(old(trader_bytes)@)
                &&& TraderAccount::spec_owner(final(trader_bytes)@)
                    == TraderAccount::spec_owner(old(trader_bytes)@)
                &&& TraderAccount::spec_domain_id(final(trader_bytes)@)
                    == TraderAccount::spec_domain_id(old(trader_bytes)@)
                &&& forall|i: int| 0 <= i < 16 ==> final(trader_bytes)@[i] == old(trader_bytes)@[i]
                &&& final(trader_bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    final(trader_bytes)@.len() as int,
                ) =~= old(trader_bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    old(trader_bytes)@.len() as int,
                )
            },
            Err(_) => final(trader_bytes)@ =~= old(trader_bytes)@,
        },
{
    if received_e6 == 0 {
        return Err(EngineError::ZeroAmount);
    }
    let raw_shares = match TraderAccount::get_ins_shares(trader_bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let trader_epoch = match TraderAccount::get_ins_epoch(trader_bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let cur_shares: u64 = if trader_epoch == domain.insurance_epoch {
        raw_shares
    } else {
        0u64
    };
    let (minted, total_shares_added): (u64, u64) = if domain.insurance_shares == 0 {
        if domain.insurance_e6 != 0 {
            return Err(EngineError::InvalidParams);
        }
        if received_e6 < MIN_INITIAL_LP_DEPOSIT {
            return Err(EngineError::InvalidParams);
        }
        (received_e6 - DEAD_INSURANCE_SHARES, received_e6)
    } else {
        if domain.insurance_e6 == 0 || domain.insurance_shares < DEAD_INSURANCE_SHARES {
            return Err(EngineError::InvalidParams);
        }
        proof {
            lemma_u64_mul_fits_u128(received_e6, domain.insurance_shares);
        }
        let num: u128 = (received_e6 as u128) * (domain.insurance_shares as u128);
        let q: u128 = num / (domain.insurance_e6 as u128);
        if q == 0 || q > (u64::MAX as u128) {
            return Err(EngineError::Overflow);
        }
        let m = q as u64;
        (m, m)
    };
    let next_ins = match domain.insurance_e6.checked_add(received_e6) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let next_tot_shares = match domain.insurance_shares.checked_add(total_shares_added) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let next_user_shares = match cur_shares.checked_add(minted) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let _ = TraderAccount::set_ins_shares(trader_bytes, next_user_shares);
    let _ = TraderAccount::set_ins_epoch(trader_bytes, domain.insurance_epoch);
    let mut next_dom = domain;
    next_dom.insurance_e6 = next_ins;
    next_dom.insurance_shares = next_tot_shares;
    Ok((next_dom, minted))
}

/// Verus-verified LP insurance redemption directly mutating `TraderAccount::ins_shares`
/// (at exact offset `80..88`) and `DomainState`, proving epoch matching, dead-share
/// preservation (`next_dom.insurance_shares >= DEAD_INSURANCE_SHARES`), and exact solvency.
pub fn lp_insurance_withdraw_in_place(
    domain: DomainState,
    trader_bytes: &mut [u8],
    burn_shares: u64,
) -> (res: Result<(DomainState, u64), EngineError>)
    requires
        old(trader_bytes)@.len() >= TraderAccount::spec_min_account_len() as int,
    ensures
        match res {
            Ok((next_dom, payout)) => {
                &&& burn_shares > 0
                &&& TraderAccount::spec_ins_epoch(old(trader_bytes)@) == domain.insurance_epoch
                &&& burn_shares <= TraderAccount::spec_ins_shares(old(trader_bytes)@)
                &&& domain.insurance_shares >= DEAD_INSURANCE_SHARES
                &&& burn_shares <= domain.insurance_shares - DEAD_INSURANCE_SHARES
                &&& payout as int
                    == ((burn_shares as int) * (domain.insurance_e6 as int))
                        / (domain.insurance_shares as int)
                &&& payout <= domain.insurance_e6
                &&& final(trader_bytes)@.len() == old(trader_bytes)@.len()
                &&& next_dom.insurance_e6 == domain.insurance_e6 - payout
                &&& next_dom.insurance_shares == domain.insurance_shares - burn_shares
                &&& next_dom.insurance_shares >= DEAD_INSURANCE_SHARES
                &&& next_dom.insurance_epoch == domain.insurance_epoch
                &&& next_dom.residual_e6 == domain.residual_e6
                &&& next_dom.pnl_pos_tot_e6 == domain.pnl_pos_tot_e6
                &&& next_dom.total_capital_e6 == domain.total_capital_e6
                &&& TraderAccount::spec_ins_shares(final(trader_bytes)@)
                    == TraderAccount::spec_ins_shares(old(trader_bytes)@) - burn_shares
                &&& TraderAccount::spec_ins_epoch(final(trader_bytes)@) == domain.insurance_epoch
                &&& TraderAccount::spec_capital_e6(final(trader_bytes)@)
                    == TraderAccount::spec_capital_e6(old(trader_bytes)@)
                &&& TraderAccount::spec_owner(final(trader_bytes)@)
                    == TraderAccount::spec_owner(old(trader_bytes)@)
                &&& TraderAccount::spec_domain_id(final(trader_bytes)@)
                    == TraderAccount::spec_domain_id(old(trader_bytes)@)
                &&& forall|i: int| 0 <= i < 16 ==> final(trader_bytes)@[i] == old(trader_bytes)@[i]
                &&& final(trader_bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    final(trader_bytes)@.len() as int,
                ) =~= old(trader_bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    old(trader_bytes)@.len() as int,
                )
            },
            Err(_) => final(trader_bytes)@ =~= old(trader_bytes)@,
        },
{
    if burn_shares == 0 {
        return Err(EngineError::ZeroAmount);
    }
    let trader_epoch = match TraderAccount::get_ins_epoch(trader_bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    if trader_epoch != domain.insurance_epoch {
        return Err(EngineError::InsufficientShares);
    }
    let cur_shares = match TraderAccount::get_ins_shares(trader_bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    if domain.insurance_shares < DEAD_INSURANCE_SHARES
        || burn_shares > cur_shares
        || burn_shares > domain.insurance_shares - DEAD_INSURANCE_SHARES
    {
        return Err(EngineError::InsufficientShares);
    }
    proof {
        lemma_u64_mul_fits_u128(burn_shares, domain.insurance_e6);
    }
    let payout_128: u128 = ((burn_shares as u128) * (domain.insurance_e6 as u128))
        / (domain.insurance_shares as u128);
    proof {
        assert(payout_128 as int <= domain.insurance_e6 as int) by (nonlinear_arith)
            requires
                burn_shares <= domain.insurance_shares,
                domain.insurance_shares > 0,
                payout_128 as int
                    == ((burn_shares as int) * (domain.insurance_e6 as int))
                        / (domain.insurance_shares as int);
    }
    let payout = payout_128 as u64;
    let _ = TraderAccount::set_ins_shares(trader_bytes, cur_shares - burn_shares);
    let mut next_dom = domain;
    next_dom.insurance_e6 = domain.insurance_e6 - payout;
    next_dom.insurance_shares = domain.insurance_shares - burn_shares;
    Ok((next_dom, payout))
}

// ===========================================================================
// Theorem 2: Linear Slot PnL Warmup Soundness & Monotonic Uniform Haircut
// ===========================================================================

/// Pure warmup calculation helper (no byte writes, enabling zero-write preflights).
pub fn compute_warmup_step(
    matured: u64,
    warming: u64,
    last_slot: u64,
    rem: u32,
    current_slot: u64,
) -> (res: Result<(u64, u64, u64, u32), EngineError>)
    ensures
        match res {
            Ok((next_matured, next_warming, next_slot, next_rem)) => {
                &&& (next_matured as int) + (next_warming as int)
                    == (matured as int) + (warming as int)
                &&& next_matured >= matured
                &&& next_warming <= warming
                &&& next_slot >= last_slot
                &&& next_rem <= rem
            },
            Err(EngineError::Overflow) => true,
            Err(_) => false,
        },
{
    if warming == 0 {
        let new_slot = if current_slot > last_slot { current_slot } else { last_slot };
        return Ok((matured, 0, new_slot, 0));
    }
    if current_slot <= last_slot {
        return Ok((matured, warming, last_slot, rem));
    }
    let dt = current_slot - last_slot;
    let delta: u64 = if rem == 0 || dt >= (rem as u64) {
        warming
    } else {
        proof {
            lemma_u64_mul_fits_u128(warming, dt);
        }
        let q: u128 = ((warming as u128) * (dt as u128)) / (rem as u128);
        proof {
            assert(q as int <= warming as int) by (nonlinear_arith)
                requires
                    dt < rem as u64,
                    rem > 0,
                    q as int == ((warming as int) * (dt as int)) / (rem as int);
        }
        q as u64
    };
    let next_matured = match matured.checked_add(delta) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let next_warming = warming - delta;
    let next_rem: u32 = if rem == 0 || dt >= (rem as u64) {
        0
    } else {
        rem - (dt as u32)
    };
    Ok((next_matured, next_warming, current_slot, next_rem))
}

/// Verus-verified linear slot PnL warmup directly on [`TraderAccount`] bytes.
///
/// Proves zero slope dust (`matured' + warming' == matured + warming`), monotonic
/// `matured_pnl_e6` and `last_warmup_slot`, and framing of `capital_e6`, `ins_shares`,
/// `ins_epoch`, `owner`, `domain_id`, header, and `legs` tail.
pub fn advance_warmup_in_place(
    bytes: &mut [u8],
    current_slot: u64,
) -> (res: Result<(u64, u64), EngineError>)
    requires
        old(bytes)@.len() >= TraderAccount::spec_min_account_len() as int,
    ensures
        match res {
            Ok((matured_now, warming_now)) => {
                &&& final(bytes)@.len() == old(bytes)@.len()
                &&& TraderAccount::spec_matured_pnl_e6(final(bytes)@) == matured_now
                &&& TraderAccount::spec_warming_pnl_e6(final(bytes)@) == warming_now
                &&& matured_now >= TraderAccount::spec_matured_pnl_e6(old(bytes)@)
                &&& warming_now <= TraderAccount::spec_warming_pnl_e6(old(bytes)@)
                &&& TraderAccount::spec_last_warmup_slot(final(bytes)@)
                    >= TraderAccount::spec_last_warmup_slot(old(bytes)@)
                &&& TraderAccount::spec_warmup_rem_slots(final(bytes)@)
                    <= TraderAccount::spec_warmup_rem_slots(old(bytes)@)
                &&& (matured_now as int) + (warming_now as int)
                    == TraderAccount::spec_matured_pnl_e6(old(bytes)@) as int
                        + TraderAccount::spec_warming_pnl_e6(old(bytes)@) as int
                &&& TraderAccount::spec_capital_e6(final(bytes)@)
                    == TraderAccount::spec_capital_e6(old(bytes)@)
                &&& TraderAccount::spec_ins_shares(final(bytes)@)
                    == TraderAccount::spec_ins_shares(old(bytes)@)
                &&& TraderAccount::spec_ins_epoch(final(bytes)@)
                    == TraderAccount::spec_ins_epoch(old(bytes)@)
                &&& TraderAccount::spec_owner(final(bytes)@)
                    == TraderAccount::spec_owner(old(bytes)@)
                &&& TraderAccount::spec_domain_id(final(bytes)@)
                    == TraderAccount::spec_domain_id(old(bytes)@)
                &&& forall|i: int| 0 <= i < 16 ==> final(bytes)@[i] == old(bytes)@[i]
                &&& final(bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    final(bytes)@.len() as int,
                ) =~= old(bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    old(bytes)@.len() as int,
                )
            },
            Err(_) => final(bytes)@ =~= old(bytes)@,
        },
{
    let matured = match TraderAccount::get_matured_pnl_e6(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let warming = match TraderAccount::get_warming_pnl_e6(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let last_slot = match TraderAccount::get_last_warmup_slot(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let rem = match TraderAccount::get_warmup_rem_slots(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let (next_matured, next_warming, next_slot, next_rem) =
        compute_warmup_step(matured, warming, last_slot, rem, current_slot)?;
    let _ = TraderAccount::set_matured_pnl_e6(bytes, next_matured);
    let _ = TraderAccount::set_warming_pnl_e6(bytes, next_warming);
    let _ = TraderAccount::set_last_warmup_slot(bytes, next_slot);
    let _ = TraderAccount::set_warmup_rem_slots(bytes, next_rem);
    Ok((next_matured, next_warming))
}

/// Route ANY positive realized profit (trades OR liquidation rewards, `#22`) into
/// `TraderAccount::warming_pnl_e6` after advancing any already-elapsed warmup progress
/// first, then resetting `warmup_rem_slots = warmup_slots` for the new warming balance.
///
/// Proves senior `capital_e6` and `ins_shares` are strictly UNCHANGED and total
/// `matured' + warming' == old_matured + old_warming + profit_e6`.
pub fn credit_warming_pnl_in_place(
    bytes: &mut [u8],
    profit_e6: u64,
    current_slot: u64,
    warmup_slots: u32,
) -> (res: Result<u64, EngineError>)
    requires
        old(bytes)@.len() >= TraderAccount::spec_min_account_len() as int,
    ensures
        match res {
            Ok(next_warming) => {
                &&& warmup_slots > 0
                &&& final(bytes)@.len() == old(bytes)@.len()
                &&& TraderAccount::spec_warming_pnl_e6(final(bytes)@) == next_warming
                &&& TraderAccount::spec_matured_pnl_e6(final(bytes)@) as int + next_warming as int
                    == TraderAccount::spec_matured_pnl_e6(old(bytes)@) as int
                        + TraderAccount::spec_warming_pnl_e6(old(bytes)@) as int
                        + profit_e6 as int
                &&& TraderAccount::spec_matured_pnl_e6(final(bytes)@)
                    >= TraderAccount::spec_matured_pnl_e6(old(bytes)@)
                &&& TraderAccount::spec_last_warmup_slot(final(bytes)@)
                    >= TraderAccount::spec_last_warmup_slot(old(bytes)@)
                &&& TraderAccount::spec_warmup_rem_slots(final(bytes)@) == warmup_slots
                &&& TraderAccount::spec_capital_e6(final(bytes)@)
                    == TraderAccount::spec_capital_e6(old(bytes)@)
                &&& TraderAccount::spec_ins_shares(final(bytes)@)
                    == TraderAccount::spec_ins_shares(old(bytes)@)
                &&& TraderAccount::spec_ins_epoch(final(bytes)@)
                    == TraderAccount::spec_ins_epoch(old(bytes)@)
                &&& TraderAccount::spec_owner(final(bytes)@)
                    == TraderAccount::spec_owner(old(bytes)@)
                &&& TraderAccount::spec_domain_id(final(bytes)@)
                    == TraderAccount::spec_domain_id(old(bytes)@)
                &&& forall|i: int| 0 <= i < 16 ==> final(bytes)@[i] == old(bytes)@[i]
                &&& final(bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    final(bytes)@.len() as int,
                ) =~= old(bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    old(bytes)@.len() as int,
                )
            },
            Err(_) => final(bytes)@ =~= old(bytes)@,
        },
{
    if warmup_slots == 0 {
        return Err(EngineError::InvalidParams);
    }
    let matured = match TraderAccount::get_matured_pnl_e6(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let warming = match TraderAccount::get_warming_pnl_e6(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let last_slot = match TraderAccount::get_last_warmup_slot(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let rem = match TraderAccount::get_warmup_rem_slots(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    // Preflight elapsed warmup + new profit addition BEFORE mutating any bytes (zero-write atomicity).
    let (step_matured, step_warming, step_slot, _) =
        compute_warmup_step(matured, warming, last_slot, rem, current_slot)?;
    let next_warming = match step_warming.checked_add(profit_e6) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let _ = TraderAccount::set_matured_pnl_e6(bytes, step_matured);
    let _ = TraderAccount::set_warming_pnl_e6(bytes, next_warming);
    let _ = TraderAccount::set_last_warmup_slot(bytes, step_slot);
    let _ = TraderAccount::set_warmup_rem_slots(bytes, warmup_slots);
    Ok(next_warming)
}

/// Core monotonicity lemma for the uniform haircut `h_d = min(R, T) / T`:
/// withdrawing `claim <= T` at `payout = floor(claim * min(R, T) / T)` NEVER
/// lowers the remaining ratio `h_d' = min(R - payout, T - claim) / (T - claim) >= h_d`.
pub proof fn lemma_haircut_monotonic(claim: int, residual: int, pnl_pos_tot: int, payout: int)
    requires
        0 < claim,
        claim <= pnl_pos_tot,
        0 <= residual,
        payout == if residual >= pnl_pos_tot {
            claim
        } else {
            (claim * residual) / pnl_pos_tot
        },
    ensures
        0 <= payout <= claim,
        payout <= residual,
        residual >= pnl_pos_tot ==> (residual - payout >= pnl_pos_tot - claim),
        residual < pnl_pos_tot ==> ((residual - payout) * pnl_pos_tot >= residual * (pnl_pos_tot - claim)),
{
    if residual >= pnl_pos_tot {
        assert(payout == claim);
        assert(residual - payout >= pnl_pos_tot - claim);
    } else {
        assert(payout * pnl_pos_tot <= claim * residual) by (nonlinear_arith)
            requires
                0 < claim <= pnl_pos_tot,
                0 <= residual < pnl_pos_tot,
                payout == (claim * residual) / pnl_pos_tot;
        assert(0 <= payout <= claim && payout <= residual) by (nonlinear_arith)
            requires
                0 < claim <= pnl_pos_tot,
                0 <= residual < pnl_pos_tot,
                payout == (claim * residual) / pnl_pos_tot;
        assert((residual - payout) * pnl_pos_tot >= residual * (pnl_pos_tot - claim))
            by (nonlinear_arith)
            requires
                payout * pnl_pos_tot <= claim * residual;
    }
}

/// Compute haircutted profit withdrawal `payout = floor(claim * min(Residual_d, PnlPosTot_d) / PnlPosTot_d)`.
///
/// Proves `payout <= claim`, `payout <= residual_e6`, and strict haircut monotonicity `h_d' >= h_d`.
pub fn haircut_payout(
    claim_e6: u64,
    residual_e6: u64,
    pnl_pos_tot_e6: u128,
) -> (res: Result<(u64, u64, u128), EngineError>)
    ensures
        match res {
            Ok((payout, next_res, next_tot)) => {
                &&& claim_e6 > 0
                &&& (claim_e6 as u128) <= pnl_pos_tot_e6
                &&& payout <= claim_e6
                &&& payout <= residual_e6
                &&& next_res == residual_e6 - payout
                &&& next_tot == pnl_pos_tot_e6 - (claim_e6 as u128)
                &&& ((residual_e6 as u128) >= pnl_pos_tot_e6 ==> (next_res as u128) >= next_tot)
                &&& ((residual_e6 as u128) < pnl_pos_tot_e6 ==> (
                    (next_res as int) * (pnl_pos_tot_e6 as int)
                        >= (residual_e6 as int) * (next_tot as int)
                ))
            },
            Err(_) => true,
        },
{
    if claim_e6 == 0 {
        return Err(EngineError::ZeroAmount);
    }
    let c128 = claim_e6 as u128;
    if c128 > pnl_pos_tot_e6 || pnl_pos_tot_e6 == 0 {
        return Err(EngineError::InsufficientCapital);
    }
    let r128 = residual_e6 as u128;
    let payout: u64 = if r128 >= pnl_pos_tot_e6 {
        claim_e6
    } else {
        let num = match c128.checked_mul(r128) {
            Some(v) => v,
            None => return Err(EngineError::Overflow),
        };
        let q = num / pnl_pos_tot_e6;
        proof {
            lemma_haircut_monotonic(
                claim_e6 as int,
                residual_e6 as int,
                pnl_pos_tot_e6 as int,
                q as int,
            );
        }
        q as u64
    };
    proof {
        lemma_haircut_monotonic(
            claim_e6 as int,
            residual_e6 as int,
            pnl_pos_tot_e6 as int,
            payout as int,
        );
    }
    Ok((payout, residual_e6 - payout, pnl_pos_tot_e6 - c128))
}

/// End-to-end verified warmup + haircutted profit withdrawal directly on [`TraderAccount`] bytes.
///
/// Preflights every check BEFORE mutating `bytes`, proving strict zero-write atomicity
/// (`Err(_) => final(bytes)@ =~= old(bytes)@`), haircut monotonicity, and full framing.
pub fn withdraw_matured_pnl_committed(
    bytes: &mut [u8],
    disc: &[u8; 8],
    domain: DomainState,
    claim_e6: u64,
    current_slot: u64,
) -> (res: Result<(DomainState, u64), EngineError>)
    ensures
        match res {
            Ok((next_dom, payout)) => {
                &&& TraderAccount::spec_header_ok(final(bytes)@, *disc)
                &&& final(bytes)@.len() == old(bytes)@.len()
                &&& claim_e6 > 0
                &&& payout <= claim_e6
                &&& payout <= domain.residual_e6
                &&& next_dom.residual_e6 == domain.residual_e6 - payout
                &&& next_dom.pnl_pos_tot_e6 == domain.pnl_pos_tot_e6 - (claim_e6 as u128)
                &&& ((domain.residual_e6 as u128) >= domain.pnl_pos_tot_e6
                    ==> (next_dom.residual_e6 as u128) >= next_dom.pnl_pos_tot_e6)
                &&& ((domain.residual_e6 as u128) < domain.pnl_pos_tot_e6 ==> (
                    (next_dom.residual_e6 as int) * (domain.pnl_pos_tot_e6 as int)
                        >= (domain.residual_e6 as int) * (next_dom.pnl_pos_tot_e6 as int)
                ))
                &&& next_dom.insurance_e6 == domain.insurance_e6
                &&& next_dom.insurance_shares == domain.insurance_shares
                &&& next_dom.total_capital_e6 == domain.total_capital_e6
                &&& TraderAccount::spec_capital_e6(final(bytes)@)
                    == TraderAccount::spec_capital_e6(old(bytes)@)
                &&& TraderAccount::spec_ins_shares(final(bytes)@)
                    == TraderAccount::spec_ins_shares(old(bytes)@)
                &&& TraderAccount::spec_ins_epoch(final(bytes)@)
                    == TraderAccount::spec_ins_epoch(old(bytes)@)
                &&& TraderAccount::spec_owner(final(bytes)@)
                    == TraderAccount::spec_owner(old(bytes)@)
                &&& TraderAccount::spec_domain_id(final(bytes)@)
                    == TraderAccount::spec_domain_id(old(bytes)@)
                &&& final(bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    final(bytes)@.len() as int,
                ) =~= old(bytes)@.subrange(
                    16 + TraderAccount::spec_fixed_prefix_len() as int,
                    old(bytes)@.len() as int,
                )
            },
            Err(_) => final(bytes)@ =~= old(bytes)@,
        },
{
    let hdr = match TraderAccount::open_edit_with_disc(bytes, disc) {
        Ok(h) => h,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let matured = match TraderAccount::get_matured_pnl_e6(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let warming = match TraderAccount::get_warming_pnl_e6(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let last_slot = match TraderAccount::get_last_warmup_slot(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let rem = match TraderAccount::get_warmup_rem_slots(bytes) {
        Ok(v) => v,
        Err(_) => return Err(EngineError::InvalidParams),
    };
    let (step_matured, step_warming, step_slot, step_rem) =
        compute_warmup_step(matured, warming, last_slot, rem, current_slot)?;
    if claim_e6 == 0 || claim_e6 > step_matured {
        return Err(EngineError::InsufficientCapital);
    }
    let (payout, next_res, next_tot) =
        haircut_payout(claim_e6, domain.residual_e6, domain.pnl_pos_tot_e6)?;

    // All fallible checks have succeeded; mutate bytes and commit header (cannot fail).
    let _ = TraderAccount::set_matured_pnl_e6(bytes, step_matured - claim_e6);
    let _ = TraderAccount::set_warming_pnl_e6(bytes, step_warming);
    let _ = TraderAccount::set_last_warmup_slot(bytes, step_slot);
    let _ = TraderAccount::set_warmup_rem_slots(bytes, step_rem);
    match TraderAccount::commit_edit(bytes, disc, hdr.used_len) {
        Ok(_) => {},
        Err(_) => return Err(EngineError::InvalidParams),
    }
    let mut next_dom = domain;
    next_dom.residual_e6 = next_res;
    next_dom.pnl_pos_tot_e6 = next_tot;
    Ok((next_dom, payout))
}

// ===========================================================================
// Theorem 3: O(1) Inventory-Free Opposing-Side (A, K, epoch) ADL
// ===========================================================================

/// Spec signed basis (`USD * 1e9 / base_unit`) combining mark price and funding index:
/// - Long (`is_short == false`):  `+(price_e6 * 1_000 - funding_e9)`
/// - Short (`is_short == true`):  `-(price_e6 * 1_000 - funding_e9)`
pub open spec fn spec_basis_e9(is_short: bool, price_e6: u64, funding_e9: i128) -> int {
    let raw = (price_e6 as int) * 1_000 - (funding_e9 as int);
    if is_short { -raw } else { raw }
}

/// Checked runtime computation of `spec_basis_e9`.
pub fn compute_basis_e9(is_short: bool, price_e6: u64, funding_e9: i128) -> (res: Result<i128, EngineError>)
    ensures
        match res {
            Ok(b) => b as int == spec_basis_e9(is_short, price_e6, funding_e9),
            Err(_) => true,
        },
{
    let p_e9: i128 = (price_e6 as i128) * 1_000i128;
    let raw = match p_e9.checked_sub(funding_e9) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    if is_short {
        if raw == i128::MIN {
            Err(EngineError::Overflow)
        } else {
            Ok(-raw)
        }
    } else {
        Ok(raw)
    }
}

/// Execute an `O(1)` opposing-side ADL reduction of `deficit_size` against aggregate
/// opposing open interest `cur_oi`, settling the reduced slice at exact
/// `exit_basis_e9 = spec_basis_e9(opp_is_short, oracle_price_e6, cum_funding_e9) - loss_per_unit_e6 * 1_000`.
///
/// - When `deficit_size >= cur_oi` OR partial `next_scale` would truncate to `0`
///   (100% / dust wipe, `#276` / `#449`): archives `final_k = cur_k + exit_basis_e9 * cur_scale`
///   in `wiped_final_k`, bumps `cur_epoch + 1`, and resets `(oi, scale, k) = (0, ADL_SCALE, 0)`.
/// - When `0 < next_scale <= cur_scale` (partial ADL): updates `next_scale > 0`,
///   `next_k = cur_k + exit_basis_e9 * (cur_scale - next_scale)`, and `next_oi = cur_oi - deficit_size`.
pub fn plan_adl_opposing(
    cur_oi: u64,
    cur_scale: u64,
    cur_k: i128,
    cur_epoch: u32,
    deficit_size: u64,
    oracle_price_e6: u64,
    cum_funding_e9: i128,
    loss_per_unit_e6: u64,
    opp_is_short: bool,
) -> (res: Result<AdlOutcome, EngineError>)
    ensures
        match res {
            Ok(out) => {
                let exit_basis: int =
                    spec_basis_e9(opp_is_short, oracle_price_e6, cum_funding_e9)
                        - (loss_per_unit_e6 as int) * 1_000;
                &&& cur_oi > 0
                &&& cur_scale > 0
                &&& cur_scale <= ADL_SCALE
                &&& deficit_size > 0
                &&& match out.wiped_final_k {
                    Some(fk) => {
                        &&& out.next_oi == 0
                        &&& out.next_scale == ADL_SCALE
                        &&& out.next_k == 0
                        &&& out.next_epoch == cur_epoch + 1
                        &&& fk as int == (cur_k as int) + exit_basis * (cur_scale as int)
                    },
                    None => {
                        &&& deficit_size < cur_oi
                        &&& out.next_oi == cur_oi - deficit_size
                        &&& MIN_ADL_SCALE <= out.next_scale
                        &&& out.next_scale <= cur_scale
                        &&& out.next_scale as int
                            == ((cur_scale as int) * ((cur_oi - deficit_size) as int))
                                / (cur_oi as int)
                        &&& out.next_k as int
                            == (cur_k as int)
                                + exit_basis * ((cur_scale - out.next_scale) as int)
                        &&& out.next_epoch == cur_epoch
                    },
                }
            },
            Err(_) => true,
        },
{
    if cur_oi == 0 || cur_scale == 0 || cur_scale > ADL_SCALE || deficit_size == 0 {
        return Err(EngineError::InvalidParams);
    }
    let mark_basis = compute_basis_e9(opp_is_short, oracle_price_e6, cum_funding_e9)?;
    let loss_e9: i128 = (loss_per_unit_e6 as i128) * 1_000i128;
    let exit_basis = match mark_basis.checked_sub(loss_e9) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let rem_oi: u64 = if deficit_size >= cur_oi { 0 } else { cur_oi - deficit_size };
    let scaled_num: u128 = if rem_oi == 0 {
        0u128
    } else {
        proof {
            lemma_u64_mul_fits_u128(cur_scale, rem_oi);
        }
        let q = ((cur_scale as u128) * (rem_oi as u128)) / (cur_oi as u128);
        proof {
            assert(q as int <= cur_scale as int) by (nonlinear_arith)
                requires
                    rem_oi < cur_oi,
                    cur_oi > 0,
                    q as int == ((cur_scale as int) * (rem_oi as int)) / (cur_oi as int);
        }
        q
    };
    // Full wipe OR sub-floor wipe (`scaled_num < MIN_ADL_SCALE`): prevents both `adl_scale_e9 == 0`
    // DoS AND dust truncation of `MIN_LEG_SIZE_E6` live legs!
    if rem_oi == 0 || scaled_num < (MIN_ADL_SCALE as u128) {
        let delta_k = match exit_basis.checked_mul(cur_scale as i128) {
            Some(v) => v,
            None => return Err(EngineError::Overflow),
        };
        let final_k = match cur_k.checked_add(delta_k) {
            Some(v) => v,
            None => return Err(EngineError::Overflow),
        };
        let next_epoch = match cur_epoch.checked_add(1) {
            Some(v) => v,
            None => return Err(EngineError::Overflow),
        };
        return Ok(AdlOutcome {
            next_oi: 0,
            next_scale: ADL_SCALE,
            next_k: 0,
            next_epoch,
            wiped_final_k: Some(final_k),
        });
    }
    let next_scale = scaled_num as u64;
    let d_scale = cur_scale - next_scale;
    let delta_k = match exit_basis.checked_mul(d_scale as i128) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let next_k = match cur_k.checked_add(delta_k) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    Ok(AdlOutcome {
        next_oi: rem_oi,
        next_scale,
        next_k,
        next_epoch: cur_epoch,
        wiped_final_k: None,
    })
}

/// Materialize any pending `O(1)` ADL reductions on `leg`, settling mark-to-market,
/// funding, and socialized bad-debt haircut on the exact ADL-closed slice (`closed_scale`),
/// including lossless settlement from `wiped_epochs` when `leg.side_epoch < cur_epoch` (`#276`, `#449`).
pub fn materialize_leg_adl(
    leg: PositionLeg,
    cur_scale: u64,
    cur_k: i128,
    cur_epoch: u32,
    wiped_final_k: Option<i128>,
) -> (res: Result<(i64, i128), EngineError>)
    ensures
        match res {
            Ok((eff_size, adl_pnl_e6)) => {
                &&& leg.size_e6 > 0 ==> (0 <= eff_size && eff_size <= leg.size_e6)
                &&& leg.size_e6 < 0 ==> (leg.size_e6 <= eff_size && eff_size <= 0)
                &&& leg.size_e6 == 0 ==> (eff_size == 0 && adl_pnl_e6 == 0)
                &&& (leg.side_epoch < cur_epoch ==> eff_size == 0)
                &&& (leg.side_epoch == cur_epoch
                    && cur_scale == leg.entry_adl_scale_e9
                    && cur_k == leg.entry_adl_k_e6
                    ==> (eff_size == leg.size_e6 && adl_pnl_e6 == 0))
            },
            Err(_) => true,
        },
{
    if leg.size_e6 == 0 {
        return Ok((0, 0));
    }
    if leg.entry_adl_scale_e9 == 0
        || (leg.side_epoch == cur_epoch && cur_scale > leg.entry_adl_scale_e9)
        || leg.side_epoch > cur_epoch
    {
        return Err(EngineError::InvalidParams);
    }
    let is_short = leg.size_e6 < 0;
    let abs_size: u64 = if leg.size_e6 == i64::MIN {
        0x8000_0000_0000_0000u64
    } else if is_short {
        (-leg.size_e6) as u64
    } else {
        leg.size_e6 as u64
    };
    let (eff_scale, target_k, eff_abs): (u64, i128, u64) = if leg.side_epoch < cur_epoch {
        let fk = match wiped_final_k {
            Some(v) => v,
            None => return Err(EngineError::InvalidParams),
        };
        (0u64, fk, 0u64)
    } else if cur_scale == leg.entry_adl_scale_e9 && cur_k == leg.entry_adl_k_e6 {
        return Ok((leg.size_e6, 0));
    } else {
        proof {
            lemma_u64_mul_fits_u128(abs_size, cur_scale);
        }
        let eff_abs_128: u128 =
            ((abs_size as u128) * (cur_scale as u128)) / (leg.entry_adl_scale_e9 as u128);
        proof {
            assert(eff_abs_128 as int <= abs_size as int) by (nonlinear_arith)
                requires
                    cur_scale <= leg.entry_adl_scale_e9,
                    leg.entry_adl_scale_e9 > 0,
                    eff_abs_128 as int == ((abs_size as int) * (cur_scale as int))
                        / (leg.entry_adl_scale_e9 as int);
        }
        (cur_scale, cur_k, eff_abs_128 as u64)
    };
    let closed_scale: u64 = leg.entry_adl_scale_e9 - eff_scale;
    let dk = match target_k.checked_sub(leg.entry_adl_k_e6) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let entry_basis = compute_basis_e9(is_short, leg.entry_price_e6, leg.entry_funding_e9)?;
    let entry_k = match entry_basis.checked_mul(closed_scale as i128) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let net_k = match dk.checked_sub(entry_k) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    // Exact quotient-remainder split with Euclidean floor (0 <= r < denom_a) prevents intermediate
    // `i128` overflow for large `abs_size` while rounding ADL PnL conservatively toward -infinity.
    let denom_a = leg.entry_adl_scale_e9 as i128;
    let q_raw = net_k / denom_a;
    let r_raw = net_k % denom_a;
    let (q, r) = if r_raw < 0 {
        let q_adj = match q_raw.checked_sub(1) {
            Some(v) => v,
            None => return Err(EngineError::Overflow),
        };
        (q_adj, r_raw + denom_a)
    } else {
        (q_raw, r_raw)
    };
    let quotient_term = match q.checked_mul(abs_size as i128) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let r_mul = match r.checked_mul(abs_size as i128) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let scaled_e9 = match quotient_term.checked_add(r_mul / denom_a) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let q_pnl = scaled_e9 / FUNDING_SCALE;
    let adl_pnl_e6 = if scaled_e9 % FUNDING_SCALE < 0 {
        match q_pnl.checked_sub(1) {
            Some(v) => v,
            None => return Err(EngineError::Overflow),
        }
    } else {
        q_pnl
    };
    let eff_size: i64 = if !is_short {
        eff_abs as i64
    } else if eff_abs == 0x8000_0000_0000_0000u64 {
        i64::MIN
    } else {
        -(eff_abs as i64)
    };
    Ok((eff_size, adl_pnl_e6))
}

// ===========================================================================
// Theorem 4: Arbitrary-Subset & Sequential Sybil Non-Extraction (#24)
// ===========================================================================

/// Spec sum of a sequence of `u64` claims.
pub open spec fn spec_sum_u64(xs: Seq<u64>) -> nat
    decreases xs.len(),
{
    if xs.len() == 0 {
        0nat
    } else {
        spec_sum_u64(xs.drop_last()) + xs.last() as nat
    }
}

/// Spec sum of floored pro-rata payouts across a sequence of Sybil sub-accounts.
pub open spec fn spec_sum_payouts(xs: Seq<u64>, num: nat, den: nat) -> nat
    decreases xs.len(),
{
    if xs.len() == 0 {
        0nat
    } else {
        spec_sum_payouts(xs.drop_last(), num, den) + ((xs.last() as nat) * num) / den
    }
}

/// **Theorem 4 (`#24`):** For ANY finite set of Sybil sub-accounts `claims: Seq<u64>`,
/// splitting a consolidated claim `sum(claims)` across Sybil accounts NEVER extracts
/// more total payout under `floor(x_i * num / den)` than a single consolidated account.
pub proof fn lemma_sybil_non_extraction(claims: Seq<u64>, num: nat, den: nat)
    requires
        den > 0,
    ensures
        spec_sum_payouts(claims, num, den) <= (spec_sum_u64(claims) * num) / den,
    decreases claims.len(),
{
    if claims.len() == 0 {
        assert(spec_sum_payouts(claims, num, den) == 0);
        assert((spec_sum_u64(claims) * num) / den == 0) by (nonlinear_arith)
            requires den > 0, spec_sum_u64(claims) == 0;
    } else {
        let prefix = claims.drop_last();
        let last = claims.last() as nat;
        lemma_sybil_non_extraction(prefix, num, den);
        let a = spec_sum_u64(prefix) * num;
        let b = last * num;
        assert(spec_sum_u64(claims) * num == a + b) by (nonlinear_arith)
            requires
                spec_sum_u64(claims) == spec_sum_u64(prefix) + last,
                a == spec_sum_u64(prefix) * num,
                b == last * num;
        assert(a / den + b / den <= (a + b) / den) by (nonlinear_arith)
            requires den > 0;
    }
}

/// **Theorem 4b (Dynamic Sequential Sybil Non-Extraction):**
/// Withdrawing `c1` followed by `c2` sequentially against dynamically updated
/// `(R, T) -> (R - p1, T - c1)` NEVER extracts more than a single withdrawal of `c1 + c2`
/// when `R < T`.
pub proof fn lemma_sybil_sequential_two_step(c1: int, c2: int, r: int, t: int)
    requires
        0 < c1,
        0 < c2,
        c1 + c2 <= t,
        0 <= r < t,
    ensures
        ({
            let p1 = (c1 * r) / t;
            let p2 = (c2 * (r - p1)) / (t - c1);
            let p_single = ((c1 + c2) * r) / t;
            p1 + p2 <= p_single
        }),
{
    let p1 = (c1 * r) / t;
    let p2 = (c2 * (r - p1)) / (t - c1);
    let p_single = ((c1 + c2) * r) / t;
    assert(p1 * t <= c1 * r && c1 * r < (p1 + 1) * t) by (nonlinear_arith)
        requires t > 0, p1 == (c1 * r) / t;
    assert(p2 * (t - c1) <= c2 * (r - p1)) by (nonlinear_arith)
        requires t - c1 > 0, p2 == (c2 * (r - p1)) / (t - c1);
    // Notice: (p1 + p2) * (t - c1) = p1 * t - p1 * c1 + p2 * (t - c1)
    //        <= p1 * t - p1 * c1 + c2 * r - c2 * p1
    //        = p1 * (t - c1 - c2) + c2 * r
    // Multiply by t:
    //   (p1 + p2) * t * (t - c1) <= (p1 * t) * (t - c1 - c2) + c2 * r * t
    //                            <= c1 * r * (t - c1 - c2) + c2 * r * t
    //                            = (c1 + c2) * r * (t - c1)
    // Divide by (t - c1) > 0 => (p1 + p2) * t <= (c1 + c2) * r => p1 + p2 <= floor((c1 + c2) * r / t)!
    assert((p1 + p2) * t <= (c1 + c2) * r) by (nonlinear_arith)
        requires
            0 < c1,
            0 < c2,
            c1 + c2 <= t,
            0 <= r < t,
            p1 * t <= c1 * r,
            p2 * (t - c1) <= c2 * (r - p1);
    assert(p1 + p2 <= p_single) by (nonlinear_arith)
        requires
            t > 0,
            (p1 + p2) * t <= (c1 + c2) * r,
            p_single == ((c1 + c2) * r) / t;
}

// ===========================================================================
// Theorem 5: Oracle Cap (#36/#82), Strict Monotonic Slot (#78), Waterfall & Flat-Exit
// ===========================================================================

/// Validate an oracle price + funding update against mandatory `0 < cap_bps <= 2_500`
/// (`#36`/`#82`), **strictly** monotonic `current_slot > prev_slot` (blocking same-slot
/// chaining of `cap_bps` updates!), upper sanity price bound, and bounded funding delta per slot.
pub fn validate_oracle_update(
    prev_price_e6: u64,
    prev_slot: u64,
    cap_bps: u16,
    new_price_e6: u64,
    funding_delta_e9: i64,
    current_slot: u64,
) -> (res: Result<u64, EngineError>)
    ensures
        match res {
            Ok(p) => {
                &&& p == new_price_e6
                &&& p > 0
                &&& p <= MAX_ORACLE_PRICE_E6
                &&& prev_price_e6 > 0
                &&& cap_bps > 0
                &&& cap_bps <= MAX_ORACLE_PRICE_CAP_BPS
                &&& current_slot > prev_slot
                &&& (if new_price_e6 >= prev_price_e6 {
                    ((new_price_e6 - prev_price_e6) as u128) * BPS_DENOM
                        <= (prev_price_e6 as u128) * (cap_bps as u128)
                } else {
                    ((prev_price_e6 - new_price_e6) as u128) * BPS_DENOM
                        <= (prev_price_e6 as u128) * (cap_bps as u128)
                })
            },
            Err(_) => true,
        },
{
    if prev_price_e6 == 0
        || new_price_e6 == 0
        || new_price_e6 > MAX_ORACLE_PRICE_E6
        || cap_bps == 0
        || cap_bps > MAX_ORACLE_PRICE_CAP_BPS
    {
        return Err(EngineError::InvalidParams);
    }
    if current_slot <= prev_slot {
        return Err(EngineError::StaleOracleSlot);
    }
    let dt = current_slot - prev_slot;
    let abs_fund: u64 = if funding_delta_e9 == i64::MIN {
        return Err(EngineError::InvalidParams);
    } else if funding_delta_e9 < 0 {
        (-funding_delta_e9) as u64
    } else {
        funding_delta_e9 as u64
    };
    // Relative funding cap: `|funding_delta_e9| <= prev_price_e6 * 1_000 * MAX_FUNDING_BPS_PER_SLOT / 10_000 * dt`
    // (`1%` of `prev_price_e6` per elapsed slot, price-scale invariant across sub-$1 and $1M markets!).
    let fund_factor: u64 = 1_000u64 * (MAX_FUNDING_BPS_PER_SLOT as u64);
    proof {
        lemma_u64_mul_fits_u128(prev_price_e6, fund_factor);
    }
    let max_per_slot_e9: u128 = ((prev_price_e6 as u128) * (fund_factor as u128)) / BPS_DENOM;
    let max_fund_e9: u128 = match max_per_slot_e9.checked_mul(dt as u128) {
        Some(v) => v,
        None => u128::MAX,
    };
    if (abs_fund as u128) > max_fund_e9 {
        return Err(EngineError::InvalidParams);
    }
    let diff: u64 = if new_price_e6 >= prev_price_e6 {
        new_price_e6 - prev_price_e6
    } else {
        prev_price_e6 - new_price_e6
    };
    proof {
        lemma_u64_mul_fits_u128(diff, 10_000);
        lemma_u64_mul_fits_u128(prev_price_e6, cap_bps as u64);
    }
    let lhs = (diff as u128) * BPS_DENOM;
    let rhs = (prev_price_e6 as u128) * (cap_bps as u128);
    if lhs > rhs {
        return Err(EngineError::PriceCapExceeded);
    }
    Ok(new_price_e6)
}

/// Absorb liquidation bad debt strictly through free `Residual_d` first, then `Insurance_d`,
/// returning `(next_free_residual, next_insurance, uncovered_for_adl)` with exact conservation.
pub fn absorb_bad_debt_waterfall(
    bad_debt_e6: u64,
    free_residual_e6: u64,
    insurance_e6: u64,
) -> (res: (u64, u64, u64))
    ensures
        ({
            let (next_res, next_ins, uncovered) = res;
            &&& next_res <= free_residual_e6
            &&& next_ins <= insurance_e6
            &&& ((free_residual_e6 - next_res) as int)
                + ((insurance_e6 - next_ins) as int)
                + (uncovered as int) == bad_debt_e6 as int
            &&& (uncovered > 0 ==> (next_res == 0 && next_ins == 0))
        }),
{
    let from_res = if bad_debt_e6 <= free_residual_e6 {
        bad_debt_e6
    } else {
        free_residual_e6
    };
    let rem_after_res = bad_debt_e6 - from_res;
    let from_ins = if rem_after_res <= insurance_e6 {
        rem_after_res
    } else {
        insurance_e6
    };
    let uncovered = rem_after_res - from_ins;
    (free_residual_e6 - from_res, insurance_e6 - from_ins, uncovered)
}

/// Compute exact notional and margin requirement (`ceil(notional * bps / 10_000)`).
pub fn margin_requirement_e6(
    abs_size_e6: u64,
    price_e6: u64,
    margin_bps: u16,
) -> (res: Result<u64, EngineError>)
    ensures
        match res {
            Ok(req) => {
                &&& margin_bps <= MAX_IMR_BPS
                &&& (req as u128) * PRICE_SCALE * BPS_DENOM
                    >= (abs_size_e6 as u128) * (price_e6 as u128) * (margin_bps as u128)
            },
            Err(_) => true,
        },
{
    if margin_bps > MAX_IMR_BPS {
        return Err(EngineError::InvalidParams);
    }
    let notional = match (abs_size_e6 as u128).checked_mul(price_e6 as u128) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let num = match notional.checked_mul(margin_bps as u128) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let denom: u128 = PRICE_SCALE * BPS_DENOM;
    let num_ceil = match num.checked_add(denom - 1) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let req = num_ceil / denom;
    if req > (u64::MAX as u128) {
        return Err(EngineError::Overflow);
    }
    proof {
        assert(req * denom >= num) by (nonlinear_arith)
            requires
                denom == PRICE_SCALE * BPS_DENOM,
                denom > 0,
                num_ceil == num + denom - 1,
                req == num_ceil / denom;
        assert(req * PRICE_SCALE * BPS_DENOM == req * denom) by (nonlinear_arith)
            requires denom == PRICE_SCALE * BPS_DENOM;
    }
    Ok(req as u64)
}

/// Compute fee (`ceil(abs_size * price * fee_bps / (1e6 * 10_000))`) favoring the clearinghouse.
pub fn compute_trade_fee_e6(
    abs_size_e6: u64,
    price_e6: u64,
    fee_bps: u16,
) -> (res: Result<u64, EngineError>)
    ensures
        match res {
            Ok(fee) => {
                &&& fee_bps <= MAX_FEE_BPS
                &&& (fee as u128) * PRICE_SCALE * BPS_DENOM
                    >= (abs_size_e6 as u128) * (price_e6 as u128) * (fee_bps as u128)
            },
            Err(_) => true,
        },
{
    if fee_bps > MAX_FEE_BPS {
        return Err(EngineError::InvalidParams);
    }
    if fee_bps == 0 || abs_size_e6 == 0 || price_e6 == 0 {
        proof {
            assert((abs_size_e6 as u128) * (price_e6 as u128) * (fee_bps as u128) == 0)
                by (nonlinear_arith)
                requires fee_bps == 0 || abs_size_e6 == 0 || price_e6 == 0;
        }
        return Ok(0);
    }
    let notional = match (abs_size_e6 as u128).checked_mul(price_e6 as u128) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let num = match notional.checked_mul(fee_bps as u128) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let denom: u128 = PRICE_SCALE * BPS_DENOM;
    let num_ceil = match num.checked_add(denom - 1) {
        Some(v) => v,
        None => return Err(EngineError::Overflow),
    };
    let fee = num_ceil / denom;
    if fee > (u64::MAX as u128) {
        return Err(EngineError::Overflow);
    }
    proof {
        assert(fee * denom >= num) by (nonlinear_arith)
            requires
                denom == PRICE_SCALE * BPS_DENOM,
                denom > 0,
                num_ceil == num + denom - 1,
                fee == num_ceil / denom;
        assert(fee * PRICE_SCALE * BPS_DENOM == fee * denom) by (nonlinear_arith)
            requires denom == PRICE_SCALE * BPS_DENOM;
    }
    Ok(fee as u64)
}

/// Flat-exit liveness rule (`#81`, `#250`): a flat trader (`active_legs == 0`) can
/// ALWAYS withdraw up to 100% of their senior `capital_e6` regardless of pause state.
pub fn check_flat_exit_allowed(
    active_legs: u32,
    amount_e6: u64,
    capital_e6: u64,
) -> (res: Result<u64, EngineError>)
    ensures
        match res {
            Ok(rem) => {
                &&& active_legs == 0
                &&& amount_e6 > 0
                &&& amount_e6 <= capital_e6
                &&& rem == capital_e6 - amount_e6
            },
            Err(_) => active_legs > 0 || amount_e6 == 0 || amount_e6 > capital_e6,
        },
{
    if active_legs > 0 {
        return Err(EngineError::PositionNotEmpty);
    }
    if amount_e6 == 0 {
        return Err(EngineError::ZeroAmount);
    }
    if amount_e6 > capital_e6 {
        return Err(EngineError::InsufficientCapital);
    }
    Ok(capital_e6 - amount_e6)
}

} // verus!
