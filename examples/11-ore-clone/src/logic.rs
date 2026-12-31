//! Pure `#![no_std]` ORE v4 math and solvency transitions for `11-ore-clone`.
//!
//! These exact Rust functions both compile into the SBF `.so` binary and are
//! verified directly by Verus (`verus --crate-type=lib --no-cheating`), with
//! zero `unsafe`, zero panics, and no separate proof model.

use vstd::prelude::*;

verus! {

/// 5x5 grid tile count.
pub const NUM_SQUARES: u8 = 25;
/// Bitmask with all 25 valid square bits (`0..25`) set.
pub const ALL_SQUARES_MASK: u32 = 0x01FF_FFFF;
/// Default 10-Solo / 15-Split tile layout (10 Solo tiles on indices `1,3,...,19`).
pub const DEFAULT_SOLO_MASK: u32 = 0x000A_AAAA;
/// ORE token decimals (`10^11` base units = `1.0 ORE`, matching ORE v4).
pub const TOKEN_DECIMALS: u8 = 11;
/// One whole ORE token in base units (`10^11`).
pub const ONE_ORE: u64 = 100_000_000_000;
/// Hard 5,000,000 ORE supply cap (`5 * 10^17` base units).
pub const MAX_ORE_SUPPLY: u64 = 500_000_000_000_000_000;
/// Base ORE reward minted per non-empty round with a winning square (`1.0 ORE`).
pub const BASE_ROUND_ORE: u64 = 100_000_000_000;
/// Motherlode ORE added per non-empty round (`0.2 ORE`).
pub const MOTHERLODE_ROUND_ORE: u64 = 20_000_000_000;
/// Motherlode jackpot trigger odds (`1` in `625`).
pub const MOTHERLODE_ODDS: u64 = 625;
/// Minimum gross deploy per square (`1,000` lamports so 1% admin fee is always >= 10 lamports).
pub const MIN_DEPLOY_SOL: u64 = 1_000;
/// Maximum pending bets allowed in one `MinerAccount`.
pub const MAX_PENDING_BETS: u32 = 512;
/// Maximum settled bets checkpointed in one `Checkpoint` instruction.
pub const MAX_CHECKPOINT_BATCH: u8 = 32;
/// Maximum rounds retained in `RoundArchive` (~2.75 MiB cap, well below Solana's 10 MiB limit).
pub const MAX_ARCHIVE_RETENTION: u32 = 65_536;
/// Q80.48 fixed-point unit (`2^48`).
pub const Q48_ONE: u128 = 281_474_976_710_656;
/// Q80.48 fractional mask (`2^48 - 1`).
pub const Q48_MASK: u128 = 281_474_976_710_655;

/// Pure logic error codes mapped to `OreError` in `lib.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OreLogicError {
    ZeroAmount,
    InvalidConfig,
    InsufficientBalance,
    ExceedsVaultedSol,
    Overflow,
}

/// Result of computing one square's deploy split and time-weighted mass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SquareDeployPlan {
    pub admin_fee: u64,
    pub net_sol: u64,
    pub mass: u64,
}

/// Multi-square deploy totals across `1..=25` tiles with exact SOL conservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeployTotalsPlan {
    pub net_per_square: u64,
    pub mass_per_square: u64,
    pub total_gross: u64,
    pub total_net: u64,
    pub total_admin_fee: u64,
}

/// Protocol solvency ledger slice for `SolVault`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SolLedger {
    pub round_total_sol: u64,
    pub total_claimable_sol: u64,
    pub vaulted_sol: u64,
    pub total_automation_sol: u64,
    pub admin_fees_sol: u64,
}

/// Result of settling one round in `Reset`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetPlan {
    pub vault_cut: u64,
    pub claimable_added: u64,
    pub ore_reward: u64,
    pub motherlode_added: u64,
    pub motherlode_reward: u64,
    pub next_motherlode_ore: u64,
    pub mint_amount: u64,
    pub next_total_minted_ore: u64,
    pub next_ledger: SolLedger,
}

/// Result of settling a single `SquareBet` in `Checkpoint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BetPayout {
    pub sol_return: u64,
    pub ore_return: u64,
}

/// Result of `ClaimOre` (subtract-before-divide refining tax).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaimOrePlan {
    pub payout: u64,
    pub tax: u64,
    pub next_total_unclaimed_ore: u64,
    pub next_total_refined_ore: u64,
    pub next_refined_ore_factor: u128,
    pub next_motherlode_ore: u64,
    pub next_miner_rewards_ore: u64,
    pub next_miner_refined_ore: u64,
}

/// Result of `ManageStake` (`Deposit | Withdraw | ClaimYield`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManageStakePlan {
    pub transfer_amount: u64,
    pub next_miner_staked: u64,
    pub next_miner_yield: u64,
    pub next_total_staked: u64,
    pub next_total_yield: u64,
}

/// Result of `Bury` (90/10 burn/yield, or 100% burn if `total_staked_ore == 0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuryPlan {
    pub burn_ore: u64,
    pub yield_ore: u64,
    pub fees_to_sweep: u64,
    pub next_total_burned_ore: u64,
    pub next_total_stake_yield_ore: u64,
    pub next_stake_yield_factor: u128,
    pub next_ledger: SolLedger,
}

/// Total SOL obligations tracked inside `SolVault`.
pub open spec fn sol_ledger_total(l: SolLedger) -> int {
    (l.round_total_sol as int)
        + (l.total_claimable_sol as int)
        + (l.vaulted_sol as int)
        + (l.total_automation_sol as int)
        + (l.admin_fees_sol as int)
}

proof fn lemma_u64_mul_fits_u128(a: u64, b: u64)
    ensures
        (a as int) * (b as int) <= u128::MAX as int,
{
    assert((a as int) * (b as int) <= (u64::MAX as int) * (u64::MAX as int)) by (nonlinear_arith)
        requires
            0 <= (a as int) <= u64::MAX as int,
            0 <= (b as int) <= u64::MAX as int;
}

/// Floor division `floor(a * b / denom)` for `u64` inputs using `u128` intermediates.
pub fn mul_div_floor_u64(a: u64, b: u64, denom: u64) -> (res: Result<u64, OreLogicError>)
    ensures
        match res {
            Ok(q) => {
                &&& denom > 0
                &&& (q as int) == ((a as int) * (b as int)) / (denom as int)
                &&& (q as int) * (denom as int) <= (a as int) * (b as int)
                &&& (b <= denom ==> q <= a)
            },
            Err(OreLogicError::InvalidConfig) => denom == 0,
            Err(OreLogicError::Overflow) => {
                denom > 0 && ((a as int) * (b as int)) / (denom as int) > u64::MAX as int
            },
            Err(_) => false,
        },
{
    if denom == 0 {
        return Err(OreLogicError::InvalidConfig);
    }
    proof { lemma_u64_mul_fits_u128(a, b); }
    let prod: u128 = (a as u128) * (b as u128);
    let q: u128 = prod / (denom as u128);
    proof {
        assert((q as int) * (denom as int) <= (a as int) * (b as int)) by (nonlinear_arith)
            requires
                denom > 0,
                (q as int) == ((a as int) * (b as int)) / (denom as int);
        if b <= denom {
            assert((q as int) <= (a as int)) by (nonlinear_arith)
                requires
                    denom > 0,
                    b <= denom,
                    (q as int) == ((a as int) * (b as int)) / (denom as int);
        }
    }
    if q > u64::MAX as u128 {
        return Err(OreLogicError::Overflow);
    }
    Ok(q as u64)
}

/// Exact overflow-free Q80.48 multiply-shift: `floor(amount * factor_delta / 2^48)`.
///
/// Splits `factor_delta = int_part * 2^48 + frac_part` so `amount * frac_part < 2^112 < 2^128`
/// never overflows `u128` and never panics.
pub fn mul_shr48(amount: u64, factor_delta: u128) -> (res: Result<u64, OreLogicError>)
    ensures
        match res {
            Ok(v) => (v as int) == ((amount as int) * (factor_delta as int)) / (Q48_ONE as int),
            Err(OreLogicError::Overflow) => {
                ((amount as int) * (factor_delta as int)) / (Q48_ONE as int) > u64::MAX as int
            },
            Err(_) => false,
        },
{
    let int_part: u128 = factor_delta >> 48;
    let frac_part: u128 = factor_delta & Q48_MASK;
    proof {
        assert(factor_delta >> 48 == factor_delta / 281_474_976_710_656u128) by (bit_vector);
        assert(factor_delta & 281_474_976_710_655u128 == factor_delta % 281_474_976_710_656u128)
            by (bit_vector);
        assert((int_part as int) * (Q48_ONE as int) + (frac_part as int) == (factor_delta as int));
        assert((amount as int) * (frac_part as int) <= (u64::MAX as int) * (Q48_MASK as int))
            by (nonlinear_arith)
            requires
                0 <= (amount as int) <= u64::MAX as int,
                0 <= (frac_part as int) <= Q48_MASK as int;
    }
    let frac_prod: u128 = (amount as u128) * frac_part;
    let lo: u128 = frac_prod >> 48;
    proof {
        assert(frac_prod >> 48 == frac_prod / 281_474_976_710_656u128) by (bit_vector);
    }
    let hi: u128 = match (amount as u128).checked_mul(int_part) {
        Some(v) => v,
        None => {
            proof {
                assert(
                    ((amount as int) * (factor_delta as int)) / (Q48_ONE as int)
                        == (amount as int) * (int_part as int)
                            + ((amount as int) * (frac_part as int)) / (Q48_ONE as int)
                ) by (nonlinear_arith)
                    requires
                        (factor_delta as int)
                            == (int_part as int) * (Q48_ONE as int) + (frac_part as int),
                        0 <= (frac_part as int) < (Q48_ONE as int);
            }
            return Err(OreLogicError::Overflow);
        },
    };
    let sum: u128 = match hi.checked_add(lo) {
        Some(v) => v,
        None => {
            proof {
                assert(
                    ((amount as int) * (factor_delta as int)) / (Q48_ONE as int)
                        == (hi as int) + (lo as int)
                ) by (nonlinear_arith)
                    requires
                        (factor_delta as int)
                            == (int_part as int) * (Q48_ONE as int) + (frac_part as int),
                        (hi as int) == (amount as int) * (int_part as int),
                        (lo as int) == ((amount as int) * (frac_part as int)) / (Q48_ONE as int),
                        0 <= (frac_part as int) < (Q48_ONE as int);
            }
            return Err(OreLogicError::Overflow);
        },
    };
    proof {
        assert(
            ((amount as int) * (factor_delta as int)) / (Q48_ONE as int)
                == (hi as int) + (lo as int)
        ) by (nonlinear_arith)
            requires
                (factor_delta as int)
                    == (int_part as int) * (Q48_ONE as int) + (frac_part as int),
                (hi as int) == (amount as int) * (int_part as int),
                (lo as int) == ((amount as int) * (frac_part as int)) / (Q48_ONE as int),
                0 <= (frac_part as int) < (Q48_ONE as int);
    }
    if sum > u64::MAX as u128 {
        return Err(OreLogicError::Overflow);
    }
    Ok(sum as u64)
}

/// Compute Q80.48 per-unit delta `floor((reward << 48) / total_weight)` with zero overflow.
pub fn compute_q48_delta(reward: u64, total_weight: u64) -> (res: Result<u128, OreLogicError>)
    ensures
        match res {
            Ok(d) => {
                &&& total_weight > 0
                &&& (d as int) == ((reward as int) * (Q48_ONE as int)) / (total_weight as int)
                &&& (d as int) * (total_weight as int) <= (reward as int) * (Q48_ONE as int)
            },
            Err(OreLogicError::InvalidConfig) => total_weight == 0,
            Err(_) => false,
        },
{
    if total_weight == 0 {
        return Err(OreLogicError::InvalidConfig);
    }
    let scaled: u128 = (reward as u128) << 48;
    let d: u128 = scaled / (total_weight as u128);
    proof {
        assert(((reward as u128) << 48) == (reward as u128) * 281_474_976_710_656u128)
            by (bit_vector)
            requires (reward as u128) <= u64::MAX as u128;
        assert((d as int) * (total_weight as int) <= (reward as int) * (Q48_ONE as int))
            by (nonlinear_arith)
            requires
                total_weight > 0,
                (d as int) == ((reward as int) * (Q48_ONE as int)) / (total_weight as int);
    }
    Ok(d)
}

/// Normalized `1.0x..2.0x` time-weighted mass:
/// `mass = net_sol + floor(net_sol * slots_remaining / round_duration_slots)`.
pub fn compute_time_weighted_mass(
    net_sol: u64,
    slots_remaining: u64,
    round_duration_slots: u64,
) -> (res: Result<u64, OreLogicError>)
    requires
        round_duration_slots > 0,
        slots_remaining <= round_duration_slots,
    ensures
        match res {
            Ok(mass) => {
                &&& mass >= net_sol
                &&& (mass as int) <= 2 * (net_sol as int)
                &&& (mass as int)
                    == (net_sol as int)
                        + ((net_sol as int) * (slots_remaining as int))
                            / (round_duration_slots as int)
            },
            Err(OreLogicError::Overflow) => {
                (net_sol as int)
                    + ((net_sol as int) * (slots_remaining as int))
                        / (round_duration_slots as int)
                    > u64::MAX as int
            },
            Err(_) => false,
        },
{
    let bonus = match mul_div_floor_u64(net_sol, slots_remaining, round_duration_slots) {
        Ok(b) => b,
        Err(e) => {
            proof {
                assert(((net_sol as int) * (slots_remaining as int)) / (round_duration_slots as int)
                    <= (net_sol as int)) by (nonlinear_arith)
                    requires
                        round_duration_slots > 0,
                        slots_remaining <= round_duration_slots;
            }
            return Err(e);
        },
    };
    let mass = net_sol.checked_add(bonus).ok_or(OreLogicError::Overflow)?;
    Ok(mass)
}

/// Plan one square's `Deploy`: 1% admin fee + normalized `1.0x..2.0x` mass.
pub fn plan_deploy_square(
    gross_sol: u64,
    slots_remaining: u64,
    round_duration_slots: u64,
) -> (res: Result<SquareDeployPlan, OreLogicError>)
    requires
        round_duration_slots > 0,
        slots_remaining <= round_duration_slots,
    ensures
        match res {
            Ok(p) => {
                &&& gross_sol >= MIN_DEPLOY_SOL
                &&& p.admin_fee == gross_sol / 100
                &&& p.net_sol == gross_sol - p.admin_fee
                &&& (p.admin_fee as int) + (p.net_sol as int) == (gross_sol as int)
                &&& p.net_sol > 0
                &&& p.mass >= p.net_sol
                &&& (p.mass as int) <= 2 * (p.net_sol as int)
            },
            Err(OreLogicError::ZeroAmount) => gross_sol < MIN_DEPLOY_SOL,
            Err(OreLogicError::Overflow) => {
                gross_sol >= MIN_DEPLOY_SOL
                    && 2 * ((gross_sol - gross_sol / 100) as int) > u64::MAX as int
            },
            Err(_) => false,
        },
{
    if gross_sol < MIN_DEPLOY_SOL {
        return Err(OreLogicError::ZeroAmount);
    }
    let admin_fee = gross_sol / 100;
    let net_sol = gross_sol - admin_fee;
    let mass = match compute_time_weighted_mass(net_sol, slots_remaining, round_duration_slots) {
        Ok(m) => m,
        Err(e) => {
            proof {
                assert(((net_sol as int) * (slots_remaining as int)) / (round_duration_slots as int)
                    <= (net_sol as int)) by (nonlinear_arith)
                    requires
                        round_duration_slots > 0,
                        slots_remaining <= round_duration_slots;
            }
            return Err(e);
        },
    };
    Ok(SquareDeployPlan {
        admin_fee,
        net_sol,
        mass,
    })
}

/// Plan a multi-square `Deploy` across `num_squares` (`1..=25`) tiles, proving
/// exact multi-square conservation `total_net + total_admin_fee == total_gross == gross * n`.
pub fn plan_deploy(
    gross_per_square: u64,
    num_squares: u32,
    slots_remaining: u64,
    round_duration_slots: u64,
) -> (res: Result<DeployTotalsPlan, OreLogicError>)
    requires
        round_duration_slots > 0,
        slots_remaining <= round_duration_slots,
    ensures
        match res {
            Ok(p) => {
                &&& 1 <= num_squares && num_squares <= NUM_SQUARES as u32
                &&& gross_per_square >= MIN_DEPLOY_SOL
                &&& p.net_per_square > 0
                &&& p.mass_per_square >= p.net_per_square
                &&& (p.mass_per_square as int) <= 2 * (p.net_per_square as int)
                &&& (p.total_gross as int) == (gross_per_square as int) * (num_squares as int)
                &&& (p.total_net as int) == (p.net_per_square as int) * (num_squares as int)
                &&& (p.total_net as int) + (p.total_admin_fee as int) == (p.total_gross as int)
            },
            Err(OreLogicError::InvalidConfig) => {
                num_squares == 0 || num_squares > NUM_SQUARES as u32
            },
            Err(OreLogicError::ZeroAmount) => {
                1 <= num_squares && num_squares <= NUM_SQUARES as u32
                    && gross_per_square < MIN_DEPLOY_SOL
            },
            Err(OreLogicError::Overflow) => {
                1 <= num_squares && num_squares <= NUM_SQUARES as u32
                    && gross_per_square >= MIN_DEPLOY_SOL
                    && ((gross_per_square as int) * (num_squares as int) > u64::MAX as int
                        || 2 * ((gross_per_square - gross_per_square / 100) as int)
                            > u64::MAX as int)
            },
            Err(_) => false,
        },
{
    if num_squares == 0 || num_squares > NUM_SQUARES as u32 {
        return Err(OreLogicError::InvalidConfig);
    }
    let sq = plan_deploy_square(gross_per_square, slots_remaining, round_duration_slots)?;
    let n = num_squares as u64;
    let total_gross = gross_per_square
        .checked_mul(n)
        .ok_or(OreLogicError::Overflow)?;
    proof {
        assert((sq.net_sol as int) * (n as int) <= (gross_per_square as int) * (n as int))
            by (nonlinear_arith)
            requires sq.net_sol <= gross_per_square;
        assert((sq.admin_fee as int) * (n as int) <= (gross_per_square as int) * (n as int))
            by (nonlinear_arith)
            requires sq.admin_fee <= gross_per_square;
    }
    let total_net = sq.net_sol.checked_mul(n).ok_or(OreLogicError::Overflow)?;
    let total_admin_fee = sq
        .admin_fee
        .checked_mul(n)
        .ok_or(OreLogicError::Overflow)?;
    proof {
        assert(
            (total_net as int) + (total_admin_fee as int) == (total_gross as int)
        ) by (nonlinear_arith)
            requires
                (sq.net_sol as int) + (sq.admin_fee as int) == (gross_per_square as int),
                (total_gross as int) == (gross_per_square as int) * (n as int),
                (total_net as int) == (sq.net_sol as int) * (n as int),
                (total_admin_fee as int) == (sq.admin_fee as int) * (n as int);
    }
    Ok(DeployTotalsPlan {
        net_per_square: sq.net_sol,
        mass_per_square: sq.mass,
        total_gross,
        total_net,
        total_admin_fee,
    })
}

/// Update `SolLedger` when a manual deploy deposits `total_gross` across `n` squares.
pub fn apply_manual_deploy_ledger(
    ledger: SolLedger,
    total_net: u64,
    total_admin_fee: u64,
) -> (res: Result<SolLedger, OreLogicError>)
    ensures
        match res {
            Ok(next) => {
                &&& sol_ledger_total(next)
                    == sol_ledger_total(ledger) + (total_net as int) + (total_admin_fee as int)
                &&& next.round_total_sol == ledger.round_total_sol + total_net
                &&& next.total_claimable_sol == ledger.total_claimable_sol
                &&& next.vaulted_sol == ledger.vaulted_sol
                &&& next.total_automation_sol == ledger.total_automation_sol
                &&& next.admin_fees_sol == ledger.admin_fees_sol + total_admin_fee
            },
            Err(OreLogicError::Overflow) => {
                (ledger.round_total_sol as int) + (total_net as int) > u64::MAX as int
                    || (ledger.admin_fees_sol as int) + (total_admin_fee as int) > u64::MAX as int
            },
            Err(_) => false,
        },
{
    let round_total_sol = ledger
        .round_total_sol
        .checked_add(total_net)
        .ok_or(OreLogicError::Overflow)?;
    let admin_fees_sol = ledger
        .admin_fees_sol
        .checked_add(total_admin_fee)
        .ok_or(OreLogicError::Overflow)?;
    Ok(SolLedger {
        round_total_sol,
        total_claimable_sol: ledger.total_claimable_sol,
        vaulted_sol: ledger.vaulted_sol,
        total_automation_sol: ledger.total_automation_sol,
        admin_fees_sol,
    })
}

/// Update `SolLedger` when an automated deploy optionally reloads `reload_amt` from
/// `total_claimable_sol`, spends `total_net + total_admin_fee` inside `SolVault`,
/// funds `rent_deficit` for `MinerAccount` growth via `Payer::Pda`, and pays
/// `executor_fee` out of `SolVault` to the executor.
pub fn apply_automated_deploy_ledger(
    ledger: SolLedger,
    reload_amt: u64,
    total_net: u64,
    total_admin_fee: u64,
    executor_fee: u64,
    rent_deficit: u64,
) -> (res: Result<SolLedger, OreLogicError>)
    ensures
        match res {
            Ok(next) => {
                &&& sol_ledger_total(next)
                    == sol_ledger_total(ledger) - (executor_fee as int) - (rent_deficit as int)
                &&& next.round_total_sol == ledger.round_total_sol + total_net
                &&& next.total_claimable_sol == ledger.total_claimable_sol - reload_amt
                &&& next.vaulted_sol == ledger.vaulted_sol
                &&& (next.total_automation_sol as int)
                    == (ledger.total_automation_sol as int) + (reload_amt as int)
                        - (total_net as int) - (total_admin_fee as int)
                        - (executor_fee as int) - (rent_deficit as int)
                &&& next.admin_fees_sol == ledger.admin_fees_sol + total_admin_fee
            },
            Err(OreLogicError::InsufficientBalance) | Err(OreLogicError::Overflow) => true,
            Err(_) => false,
        },
{
    let claimable = ledger
        .total_claimable_sol
        .checked_sub(reload_amt)
        .ok_or(OreLogicError::InsufficientBalance)?;
    let auto_reloaded = ledger
        .total_automation_sol
        .checked_add(reload_amt)
        .ok_or(OreLogicError::Overflow)?;
    let total_gross = total_net
        .checked_add(total_admin_fee)
        .ok_or(OreLogicError::Overflow)?;
    let fee_and_rent = executor_fee
        .checked_add(rent_deficit)
        .ok_or(OreLogicError::Overflow)?;
    let total_spend = total_gross
        .checked_add(fee_and_rent)
        .ok_or(OreLogicError::Overflow)?;
    let total_automation_sol = auto_reloaded
        .checked_sub(total_spend)
        .ok_or(OreLogicError::InsufficientBalance)?;
    let round_total_sol = ledger
        .round_total_sol
        .checked_add(total_net)
        .ok_or(OreLogicError::Overflow)?;
    let admin_fees_sol = ledger
        .admin_fees_sol
        .checked_add(total_admin_fee)
        .ok_or(OreLogicError::Overflow)?;
    Ok(SolLedger {
        round_total_sol,
        total_claimable_sol: claimable,
        vaulted_sol: ledger.vaulted_sol,
        total_automation_sol,
        admin_fees_sol,
    })
}

/// Plan round settlement in `Reset`:
/// - On `use_fallback == true`: clean void/push refund round (`vault_cut == 0`,
///   `claimable_added == round_total_sol`, `mint_amount == 0`, `ore_reward == 0`,
///   `motherlode_reward == 0`), preventing last-slot grinding and selective withholding.
/// - On normal reveal: 2026 ORE v4 Independent Return (`100%` net win / `floor(9 * net / 10)` lose
///   + `floor(losing_sol / 10)` vaulted) with hard `5,000,000 ORE` supply cap (`1.0 ORE` base +
///   `0.2 ORE` motherlode, 1-in-625 trigger).
/// - Zero-bet rounds mint `0` ORE, move `0` SOL, and skip archive insertion.
pub fn plan_reset(
    ledger: SolLedger,
    winning_sol: u64,
    winning_mass: u64,
    motherlode_ore: u64,
    total_minted_ore: u64,
    motherlode_hit: bool,
    use_fallback: bool,
) -> (res: Result<ResetPlan, OreLogicError>)
    requires
        winning_sol <= ledger.round_total_sol,
        total_minted_ore <= MAX_ORE_SUPPLY,
        motherlode_ore <= total_minted_ore,
    ensures
        match res {
            Ok(p) => {
                &&& p.next_ledger.round_total_sol == 0
                &&& sol_ledger_total(p.next_ledger) == sol_ledger_total(ledger)
                &&& (p.vault_cut as int) + (p.claimable_added as int)
                    == (ledger.round_total_sol as int)
                &&& (!use_fallback ==> p.vault_cut == (ledger.round_total_sol - winning_sol) / 10)
                &&& (use_fallback ==> (p.vault_cut == 0
                    && p.claimable_added == ledger.round_total_sol
                    && p.mint_amount == 0
                    && p.ore_reward == 0
                    && p.motherlode_added == 0
                    && p.motherlode_reward == 0
                    && p.next_motherlode_ore == motherlode_ore))
                &&& p.next_ledger.vaulted_sol == ledger.vaulted_sol + p.vault_cut
                &&& p.next_ledger.total_claimable_sol
                    == ledger.total_claimable_sol + p.claimable_added
                &&& p.next_ledger.total_automation_sol == ledger.total_automation_sol
                &&& p.next_ledger.admin_fees_sol == ledger.admin_fees_sol
                &&& p.next_total_minted_ore <= MAX_ORE_SUPPLY
                &&& (p.next_total_minted_ore as int)
                    == (total_minted_ore as int) + (p.mint_amount as int)
                &&& (p.ore_reward as int) + (p.motherlode_reward as int)
                    + (p.next_motherlode_ore as int)
                    == (motherlode_ore as int) + (p.mint_amount as int)
                &&& (ledger.round_total_sol == 0 ==> (p.mint_amount == 0 && p.vault_cut == 0
                    && p.claimable_added == 0 && p.ore_reward == 0 && p.motherlode_reward == 0))
                &&& (winning_mass == 0 ==> (p.ore_reward == 0 && p.motherlode_reward == 0))
                &&& p.ore_reward <= MAX_ORE_SUPPLY
                &&& p.motherlode_reward <= MAX_ORE_SUPPLY
            },
            Err(OreLogicError::Overflow) => {
                (ledger.vaulted_sol as int) + (ledger.round_total_sol as int) > u64::MAX as int
                    || (ledger.total_claimable_sol as int) + (ledger.round_total_sol as int)
                        > u64::MAX as int
            },
            Err(_) => false,
        },
{
    if ledger.round_total_sol == 0 {
        return Ok(ResetPlan {
            vault_cut: 0,
            claimable_added: 0,
            ore_reward: 0,
            motherlode_added: 0,
            motherlode_reward: 0,
            next_motherlode_ore: motherlode_ore,
            mint_amount: 0,
            next_total_minted_ore: total_minted_ore,
            next_ledger: ledger,
        });
    }

    if use_fallback {
        let total_claimable_sol = ledger
            .total_claimable_sol
            .checked_add(ledger.round_total_sol)
            .ok_or(OreLogicError::Overflow)?;
        return Ok(ResetPlan {
            vault_cut: 0,
            claimable_added: ledger.round_total_sol,
            ore_reward: 0,
            motherlode_added: 0,
            motherlode_reward: 0,
            next_motherlode_ore: motherlode_ore,
            mint_amount: 0,
            next_total_minted_ore: total_minted_ore,
            next_ledger: SolLedger {
                round_total_sol: 0,
                total_claimable_sol,
                vaulted_sol: ledger.vaulted_sol,
                total_automation_sol: ledger.total_automation_sol,
                admin_fees_sol: ledger.admin_fees_sol,
            },
        });
    }

    let losing_sol = ledger.round_total_sol - winning_sol;
    let vault_cut = losing_sol / 10;
    let claimable_added = ledger.round_total_sol - vault_cut;

    let vaulted_sol = ledger
        .vaulted_sol
        .checked_add(vault_cut)
        .ok_or(OreLogicError::Overflow)?;
    let total_claimable_sol = ledger
        .total_claimable_sol
        .checked_add(claimable_added)
        .ok_or(OreLogicError::Overflow)?;

    let supply_rem = MAX_ORE_SUPPLY - total_minted_ore;
    let motherlode_added = if supply_rem < MOTHERLODE_ROUND_ORE {
        supply_rem
    } else {
        MOTHERLODE_ROUND_ORE
    };
    let rem_after_ml = supply_rem - motherlode_added;
    let ore_reward = if winning_mass == 0 {
        0
    } else if rem_after_ml < BASE_ROUND_ORE {
        rem_after_ml
    } else {
        BASE_ROUND_ORE
    };
    let mint_amount = ore_reward + motherlode_added;
    let next_total_minted_ore = total_minted_ore + mint_amount;

    let ml_pool = motherlode_ore + motherlode_added;
    let (motherlode_reward, next_motherlode_ore) = if winning_mass > 0 && motherlode_hit {
        (ml_pool, 0)
    } else {
        (0, ml_pool)
    };

    Ok(ResetPlan {
        vault_cut,
        claimable_added,
        ore_reward,
        motherlode_added,
        motherlode_reward,
        next_motherlode_ore,
        mint_amount,
        next_total_minted_ore,
        next_ledger: SolLedger {
            round_total_sol: 0,
            total_claimable_sol,
            vaulted_sol,
            total_automation_sol: ledger.total_automation_sol,
            admin_fees_sol: ledger.admin_fees_sol,
        },
    })
}

/// Settle one `SquareBet` against its `RoundResult` during `Checkpoint`.
/// On fallback void rounds (`is_fallback == true`), refunds 100% of `deployed_sol` and `0` ORE.
#[allow(clippy::too_many_arguments)]
pub fn settle_bet(
    bet_square: u8,
    deployed_sol: u64,
    bet_mass: u64,
    cumulative_mass: u64,
    winning_square: u8,
    is_solo: bool,
    is_fallback: bool,
    winning_mass: u64,
    ore_reward: u64,
    motherlode_reward: u64,
    top_miner_sample: u64,
) -> (res: Result<BetPayout, OreLogicError>)
    requires
        (!is_fallback && bet_square == winning_square) ==> (bet_mass <= winning_mass),
        ore_reward <= MAX_ORE_SUPPLY,
        motherlode_reward <= MAX_ORE_SUPPLY,
    ensures
        match res {
            Ok(p) => {
                &&& (is_fallback ==> (p.sol_return == deployed_sol && p.ore_return == 0))
                &&& (!is_fallback && bet_square == winning_square ==> p.sol_return == deployed_sol)
                &&& (!is_fallback && bet_square != winning_square ==> (p.sol_return as int)
                    == ((deployed_sol as int) * 9) / 10 && p.ore_return == 0)
                &&& (!is_fallback && bet_square == winning_square ==> (p.ore_return as int)
                    <= (ore_reward as int) + (motherlode_reward as int))
            },
            Err(OreLogicError::Overflow) => {
                !is_fallback && bet_square == winning_square && winning_mass > 0 && is_solo
                    && (cumulative_mass as int) + (bet_mass as int) > u64::MAX as int
            },
            Err(_) => false,
        },
{
    if is_fallback {
        return Ok(BetPayout {
            sol_return: deployed_sol,
            ore_return: 0,
        });
    }

    if bet_square != winning_square {
        let sol_return = match mul_div_floor_u64(deployed_sol, 9, 10) {
            Ok(v) => v,
            Err(e) => {
                proof {
                    assert(((deployed_sol as int) * 9) / 10 <= (deployed_sol as int))
                        by (nonlinear_arith);
                }
                return Err(e);
            },
        };
        return Ok(BetPayout {
            sol_return,
            ore_return: 0,
        });
    }

    if winning_mass == 0 {
        return Ok(BetPayout {
            sol_return: deployed_sol,
            ore_return: 0,
        });
    }

    let base_share = if is_solo {
        let end_mass = cumulative_mass
            .checked_add(bet_mass)
            .ok_or(OreLogicError::Overflow)?;
        if top_miner_sample >= cumulative_mass && top_miner_sample < end_mass {
            ore_reward
        } else {
            0
        }
    } else {
        match mul_div_floor_u64(ore_reward, bet_mass, winning_mass) {
            Ok(v) => v,
            Err(e) => {
                proof {
                    assert(((ore_reward as int) * (bet_mass as int)) / (winning_mass as int)
                        <= (ore_reward as int)) by (nonlinear_arith)
                        requires bet_mass <= winning_mass, winning_mass > 0;
                }
                return Err(e);
            },
        }
    };

    let ml_share = match mul_div_floor_u64(motherlode_reward, bet_mass, winning_mass) {
        Ok(v) => v,
        Err(e) => {
            proof {
                assert(((motherlode_reward as int) * (bet_mass as int)) / (winning_mass as int)
                    <= (motherlode_reward as int)) by (nonlinear_arith)
                    requires bet_mass <= winning_mass, winning_mass > 0;
            }
            return Err(e);
        },
    };
    let ore_return = base_share + ml_share;
    Ok(BetPayout {
        sol_return: deployed_sol,
        ore_return,
    })
}

/// Settle a miner's accrued Q80.48 rewards (`refined_ore` or `stake_yield_ore`).
pub fn settle_q48_accrual(
    principal: u64,
    accrued: u64,
    miner_factor: u128,
    global_factor: u128,
) -> (res: Result<u64, OreLogicError>)
    requires
        miner_factor <= global_factor,
    ensures
        match res {
            Ok(next_accrued) => {
                &&& next_accrued >= accrued
                &&& (next_accrued as int)
                    == (accrued as int)
                        + ((principal as int) * ((global_factor - miner_factor) as int))
                            / (Q48_ONE as int)
            },
            Err(OreLogicError::Overflow) => {
                (accrued as int)
                    + ((principal as int) * ((global_factor - miner_factor) as int))
                        / (Q48_ONE as int)
                    > u64::MAX as int
            },
            Err(_) => false,
        },
{
    let delta_factor = global_factor - miner_factor;
    if principal == 0 || delta_factor == 0 {
        proof {
            assert(((principal as int) * (delta_factor as int)) / (Q48_ONE as int) == 0)
                by (nonlinear_arith)
                requires principal == 0 || delta_factor == 0;
        }
        return Ok(accrued);
    }
    let added = mul_shr48(principal, delta_factor)?;
    accrued.checked_add(added).ok_or(OreLogicError::Overflow)
}

/// Plan `ClaimOre`:
/// - `claim_unrefined`: claims miner's FULL `rewards_ore` with 10% refining tax,
///   subtracting `rewards_ore` from `total_unclaimed_ore` BEFORE dividing `(tax << 48) / remaining`.
///   When `remaining == 0` (last claimer), routes `tax` directly to `motherlode_ore`.
/// - `claim_refined`: claims miner's FULL settled `refined_ore` with 0% tax.
#[allow(clippy::too_many_arguments)]
pub fn plan_claim_ore(
    miner_rewards_ore: u64,
    miner_refined_ore: u64,
    total_unclaimed_ore: u64,
    total_refined_ore: u64,
    refined_ore_factor: u128,
    motherlode_ore: u64,
    claim_unrefined: bool,
    claim_refined: bool,
) -> (res: Result<ClaimOrePlan, OreLogicError>)
    requires
        miner_rewards_ore <= total_unclaimed_ore,
        miner_refined_ore <= total_refined_ore,
    ensures
        match res {
            Ok(p) => {
                &&& p.payout > 0
                &&& (p.payout as int)
                    + (p.next_total_unclaimed_ore as int)
                    + (p.next_total_refined_ore as int)
                    + (p.next_motherlode_ore as int)
                    == (total_unclaimed_ore as int)
                        + (total_refined_ore as int)
                        + (motherlode_ore as int)
                &&& p.next_refined_ore_factor >= refined_ore_factor
                &&& p.next_total_unclaimed_ore
                    == total_unclaimed_ore - (if claim_unrefined { miner_rewards_ore } else { 0 })
                &&& (claim_unrefined ==> p.tax == miner_rewards_ore / 10)
                &&& (claim_unrefined && p.next_total_unclaimed_ore == 0
                    ==> p.next_motherlode_ore == motherlode_ore + p.tax)
                &&& (claim_unrefined && p.next_total_unclaimed_ore > 0 && p.tax > 0
                    ==> (p.next_motherlode_ore == motherlode_ore
                        && p.next_total_refined_ore
                        == total_refined_ore - (if claim_refined { miner_refined_ore } else { 0 }) + p.tax
                        && (p.next_refined_ore_factor as int)
                            == (refined_ore_factor as int)
                                + ((p.tax as int) * (Q48_ONE as int))
                                    / (p.next_total_unclaimed_ore as int)))
            },
            Err(OreLogicError::ZeroAmount) => {
                let g = if claim_unrefined { miner_rewards_ore } else { 0 };
                let r = if claim_refined { miner_refined_ore } else { 0 };
                (g - g / 10) + r == 0
            },
            Err(OreLogicError::Overflow) => {
                (total_unclaimed_ore as int) + (total_refined_ore as int) + (motherlode_ore as int)
                    > u64::MAX as int
                    || refined_ore_factor > u128::MAX - ((u64::MAX as u128) * Q48_ONE)
            },
            Err(_) => false,
        },
{
    let gross_unrefined = if claim_unrefined { miner_rewards_ore } else { 0 };
    let paid_refined = if claim_refined { miner_refined_ore } else { 0 };
    let tax = gross_unrefined / 10;
    let net_unrefined = gross_unrefined - tax;
    let payout = net_unrefined
        .checked_add(paid_refined)
        .ok_or(OreLogicError::Overflow)?;
    if payout == 0 {
        return Err(OreLogicError::ZeroAmount);
    }

    // Subtract claimed unrefined ORE BEFORE dividing tax across remaining unclaimed ORE.
    let next_total_unclaimed_ore = total_unclaimed_ore - gross_unrefined;
    let refined_after_payout = total_refined_ore - paid_refined;

    let (next_total_refined_ore, next_refined_ore_factor, next_motherlode_ore) = if tax == 0 {
        (refined_after_payout, refined_ore_factor, motherlode_ore)
    } else if next_total_unclaimed_ore == 0 {
        let next_ml = motherlode_ore
            .checked_add(tax)
            .ok_or(OreLogicError::Overflow)?;
        (refined_after_payout, refined_ore_factor, next_ml)
    } else {
        let delta = compute_q48_delta(tax, next_total_unclaimed_ore)?;
        proof {
            assert((delta as int) <= (tax as int) * (Q48_ONE as int)) by (nonlinear_arith)
                requires
                    next_total_unclaimed_ore >= 1,
                    (delta as int) == ((tax as int) * (Q48_ONE as int)) / (next_total_unclaimed_ore as int);
            assert((tax as int) * (Q48_ONE as int) <= (u64::MAX as int) * (Q48_ONE as int))
                by (nonlinear_arith)
                requires 0 <= (tax as int) <= u64::MAX as int;
        }
        let next_factor = refined_ore_factor
            .checked_add(delta)
            .ok_or(OreLogicError::Overflow)?;
        let next_refined = refined_after_payout
            .checked_add(tax)
            .ok_or(OreLogicError::Overflow)?;
        (next_refined, next_factor, motherlode_ore)
    };

    Ok(ClaimOrePlan {
        payout,
        tax,
        next_total_unclaimed_ore,
        next_total_refined_ore,
        next_refined_ore_factor,
        next_motherlode_ore,
        next_miner_rewards_ore: miner_rewards_ore - gross_unrefined,
        next_miner_refined_ore: miner_refined_ore - paid_refined,
    })
}

/// Plan `ManageStake` (`action`: `0 = Deposit`, `1 = Withdraw`, `2 = ClaimYield`)
/// after settling the miner's pending Q80.48 stake yield.
pub fn plan_manage_stake(
    action: u8,
    amount: u64,
    miner_staked: u64,
    miner_yield: u64,
    total_staked: u64,
    total_yield: u64,
) -> (res: Result<ManageStakePlan, OreLogicError>)
    requires
        miner_staked <= total_staked,
        miner_yield <= total_yield,
    ensures
        match res {
            Ok(p) => {
                &&& p.transfer_amount > 0
                &&& p.next_miner_staked <= p.next_total_staked
                &&& p.next_miner_yield <= p.next_total_yield
                &&& (action == 0 ==> (p.next_total_staked == total_staked + p.transfer_amount
                    && p.next_miner_staked == miner_staked + p.transfer_amount
                    && p.next_total_yield == total_yield))
                &&& (action == 1 ==> (p.next_total_staked == total_staked - p.transfer_amount
                    && p.next_miner_staked == miner_staked - p.transfer_amount
                    && p.next_total_yield == total_yield))
                &&& (action == 2 ==> (p.next_total_yield == total_yield - p.transfer_amount
                    && p.next_miner_yield == miner_yield - p.transfer_amount
                    && p.next_total_staked == total_staked))
            },
            Err(OreLogicError::InvalidConfig)
            | Err(OreLogicError::ZeroAmount)
            | Err(OreLogicError::InsufficientBalance)
            | Err(OreLogicError::Overflow) => true,
            Err(_) => false,
        },
{
    if action == 0 {
        if amount == 0 {
            return Err(OreLogicError::ZeroAmount);
        }
        let next_miner_staked = miner_staked
            .checked_add(amount)
            .ok_or(OreLogicError::Overflow)?;
        let next_total_staked = total_staked
            .checked_add(amount)
            .ok_or(OreLogicError::Overflow)?;
        Ok(ManageStakePlan {
            transfer_amount: amount,
            next_miner_staked,
            next_miner_yield: miner_yield,
            next_total_staked,
            next_total_yield: total_yield,
        })
    } else if action == 1 {
        if amount == 0 {
            return Err(OreLogicError::ZeroAmount);
        }
        if amount > miner_staked {
            return Err(OreLogicError::InsufficientBalance);
        }
        Ok(ManageStakePlan {
            transfer_amount: amount,
            next_miner_staked: miner_staked - amount,
            next_miner_yield: miner_yield,
            next_total_staked: total_staked - amount,
            next_total_yield: total_yield,
        })
    } else if action == 2 {
        let payout = if amount == 0 { miner_yield } else { amount };
        if payout == 0 {
            return Err(OreLogicError::ZeroAmount);
        }
        if payout > miner_yield {
            return Err(OreLogicError::InsufficientBalance);
        }
        Ok(ManageStakePlan {
            transfer_amount: payout,
            next_miner_staked: miner_staked,
            next_miner_yield: miner_yield - payout,
            next_total_staked: total_staked,
            next_total_yield: total_yield - payout,
        })
    } else {
        Err(OreLogicError::InvalidConfig)
    }
}

/// Plan `Bury` (admin buyback-and-bury):
/// - Spends `sol_spent <= ledger.vaulted_sol` for `ore_bought` ORE.
/// - Burns 90% and distributes 10% to stakers via `stake_yield_factor`
///   (burns 100% if `total_staked_ore == 0` so zero ORE is stranded).
/// - Optionally sweeps `admin_fees_sol`.
#[allow(clippy::too_many_arguments)]
pub fn plan_bury(
    ledger: SolLedger,
    sol_spent: u64,
    ore_bought: u64,
    sweep_admin_fees: bool,
    total_staked_ore: u64,
    total_burned_ore: u64,
    total_stake_yield_ore: u64,
    stake_yield_factor: u128,
) -> (res: Result<BuryPlan, OreLogicError>)
    ensures
        match res {
            Ok(p) => {
                &&& sol_spent <= ledger.vaulted_sol
                &&& (p.burn_ore as int) + (p.yield_ore as int) == (ore_bought as int)
                &&& (total_staked_ore == 0 ==> (p.yield_ore == 0 && p.burn_ore == ore_bought))
                &&& (p.next_total_burned_ore as int) == (total_burned_ore as int) + (p.burn_ore as int)
                &&& (p.next_total_stake_yield_ore as int)
                    == (total_stake_yield_ore as int) + (p.yield_ore as int)
                &&& sol_ledger_total(p.next_ledger)
                    == sol_ledger_total(ledger) - (sol_spent as int) - (p.fees_to_sweep as int)
                &&& p.next_ledger.round_total_sol == ledger.round_total_sol
                &&& p.next_ledger.total_claimable_sol == ledger.total_claimable_sol
                &&& p.next_ledger.vaulted_sol == ledger.vaulted_sol - sol_spent
                &&& p.next_ledger.total_automation_sol == ledger.total_automation_sol
                &&& p.next_ledger.admin_fees_sol == ledger.admin_fees_sol - p.fees_to_sweep
                &&& p.next_stake_yield_factor >= stake_yield_factor
            },
            Err(OreLogicError::ZeroAmount) => {
                (sol_spent == 0 && ore_bought == 0 && (!sweep_admin_fees || ledger.admin_fees_sol == 0))
                    || (sol_spent > 0 && ore_bought == 0)
            },
            Err(OreLogicError::ExceedsVaultedSol) => sol_spent > ledger.vaulted_sol,
            Err(OreLogicError::Overflow) => {
                (total_burned_ore as int) + (ore_bought as int) > u64::MAX as int
                    || (total_stake_yield_ore as int) + (ore_bought as int) > u64::MAX as int
                    || stake_yield_factor > u128::MAX - ((u64::MAX as u128) * Q48_ONE)
            },
            Err(_) => false,
        },
{
    if sol_spent == 0 && ore_bought == 0 && !sweep_admin_fees {
        return Err(OreLogicError::ZeroAmount);
    }
    if sol_spent > 0 && ore_bought == 0 {
        return Err(OreLogicError::ZeroAmount);
    }
    if sol_spent > ledger.vaulted_sol {
        return Err(OreLogicError::ExceedsVaultedSol);
    }

    let fees_to_sweep = if sweep_admin_fees {
        ledger.admin_fees_sol
    } else {
        0
    };
    if sol_spent == 0 && ore_bought == 0 && fees_to_sweep == 0 {
        return Err(OreLogicError::ZeroAmount);
    }

    let yield_ore = if total_staked_ore == 0 {
        0
    } else {
        ore_bought / 10
    };
    let burn_ore = ore_bought - yield_ore;

    let next_stake_yield_factor = if yield_ore > 0 {
        let delta = compute_q48_delta(yield_ore, total_staked_ore)?;
        proof {
            assert((delta as int) <= (yield_ore as int) * (Q48_ONE as int)) by (nonlinear_arith)
                requires
                    total_staked_ore >= 1,
                    (delta as int) == ((yield_ore as int) * (Q48_ONE as int)) / (total_staked_ore as int);
            assert((yield_ore as int) * (Q48_ONE as int) <= (u64::MAX as int) * (Q48_ONE as int))
                by (nonlinear_arith)
                requires 0 <= (yield_ore as int) <= u64::MAX as int;
        }
        stake_yield_factor
            .checked_add(delta)
            .ok_or(OreLogicError::Overflow)?
    } else {
        stake_yield_factor
    };

    let next_total_burned_ore = total_burned_ore
        .checked_add(burn_ore)
        .ok_or(OreLogicError::Overflow)?;
    let next_total_stake_yield_ore = total_stake_yield_ore
        .checked_add(yield_ore)
        .ok_or(OreLogicError::Overflow)?;

    Ok(BuryPlan {
        burn_ore,
        yield_ore,
        fees_to_sweep,
        next_total_burned_ore,
        next_total_stake_yield_ore,
        next_stake_yield_factor,
        next_ledger: SolLedger {
            round_total_sol: ledger.round_total_sol,
            total_claimable_sol: ledger.total_claimable_sol,
            vaulted_sol: ledger.vaulted_sol - sol_spent,
            total_automation_sol: ledger.total_automation_sol,
            admin_fees_sol: ledger.admin_fees_sol - fees_to_sweep,
        },
    })
}

/// Update `SolLedger` on `ClaimSol` (`amount == 0` claims full `miner_rewards_sol`,
/// returning `(next_ledger, payout, next_miner_rewards_sol)`).
pub fn apply_claim_sol_ledger(
    ledger: SolLedger,
    miner_rewards_sol: u64,
    amount: u64,
) -> (res: Result<(SolLedger, u64, u64), OreLogicError>)
    requires
        miner_rewards_sol <= ledger.total_claimable_sol,
    ensures
        match res {
            Ok((next, payout, next_miner_sol)) => {
                &&& payout > 0
                &&& payout == (if amount == 0 { miner_rewards_sol } else { amount })
                &&& next_miner_sol == miner_rewards_sol - payout
                &&& sol_ledger_total(next) == sol_ledger_total(ledger) - (payout as int)
                &&& next.round_total_sol == ledger.round_total_sol
                &&& next.total_claimable_sol == ledger.total_claimable_sol - payout
                &&& next.vaulted_sol == ledger.vaulted_sol
                &&& next.total_automation_sol == ledger.total_automation_sol
                &&& next.admin_fees_sol == ledger.admin_fees_sol
            },
            Err(OreLogicError::ZeroAmount) => amount == 0 && miner_rewards_sol == 0,
            Err(OreLogicError::InsufficientBalance) => amount > miner_rewards_sol,
            Err(_) => false,
        },
{
    let payout = if amount == 0 { miner_rewards_sol } else { amount };
    if payout == 0 {
        return Err(OreLogicError::ZeroAmount);
    }
    if payout > miner_rewards_sol {
        return Err(OreLogicError::InsufficientBalance);
    }
    Ok((
        SolLedger {
            round_total_sol: ledger.round_total_sol,
            total_claimable_sol: ledger.total_claimable_sol - payout,
            vaulted_sol: ledger.vaulted_sol,
            total_automation_sol: ledger.total_automation_sol,
            admin_fees_sol: ledger.admin_fees_sol,
        },
        payout,
        miner_rewards_sol - payout,
    ))
}

/// Update `SolLedger` and miner's `automation.balance` on `ConfigureAutomation`.
pub fn apply_automation_balance_delta(
    ledger: SolLedger,
    current_balance: u64,
    deposit_sol: u64,
    withdraw_sol: u64,
) -> (res: Result<(SolLedger, u64), OreLogicError>)
    requires
        current_balance <= ledger.total_automation_sol,
    ensures
        match res {
            Ok((next, next_bal)) => {
                &&& (next_bal as int)
                    == (current_balance as int) + (deposit_sol as int) - (withdraw_sol as int)
                &&& sol_ledger_total(next)
                    == sol_ledger_total(ledger) + (deposit_sol as int) - (withdraw_sol as int)
                &&& next.round_total_sol == ledger.round_total_sol
                &&& next.total_claimable_sol == ledger.total_claimable_sol
                &&& next.vaulted_sol == ledger.vaulted_sol
                &&& (next.total_automation_sol as int)
                    == (ledger.total_automation_sol as int)
                        + (deposit_sol as int) - (withdraw_sol as int)
                &&& next.admin_fees_sol == ledger.admin_fees_sol
            },
            Err(OreLogicError::InsufficientBalance) | Err(OreLogicError::Overflow) => true,
            Err(_) => false,
        },
{
    let after_dep_bal = current_balance
        .checked_add(deposit_sol)
        .ok_or(OreLogicError::Overflow)?;
    let after_dep_tot = ledger
        .total_automation_sol
        .checked_add(deposit_sol)
        .ok_or(OreLogicError::Overflow)?;
    if withdraw_sol > after_dep_bal {
        return Err(OreLogicError::InsufficientBalance);
    }
    Ok((
        SolLedger {
            round_total_sol: ledger.round_total_sol,
            total_claimable_sol: ledger.total_claimable_sol,
            vaulted_sol: ledger.vaulted_sol,
            total_automation_sol: after_dep_tot - withdraw_sol,
            admin_fees_sol: ledger.admin_fees_sol,
        },
        after_dep_bal - withdraw_sol,
    ))
}

/// Check if a miner account has zero balances, no automation, and no pending bets.
pub fn can_close_miner(
    pending_bets_len: u32,
    has_automation: bool,
    rewards_sol: u64,
    rewards_ore: u64,
    refined_ore: u64,
    staked_ore: u64,
    stake_yield_ore: u64,
) -> (ok: bool)
    ensures
        ok <==> (pending_bets_len == 0
            && !has_automation
            && rewards_sol == 0
            && rewards_ore == 0
            && refined_ore == 0
            && staked_ore == 0
            && stake_yield_ore == 0),
{
    pending_bets_len == 0
        && !has_automation
        && rewards_sol == 0
        && rewards_ore == 0
        && refined_ore == 0
        && staked_ore == 0
        && stake_yield_ore == 0
}

// ---------------------------------------------------------------------------
// Verus mathematical theorems (checked directly with `--no-cheating`)
// ---------------------------------------------------------------------------

/// Theorem 1: Normalized `1.0x..2.0x` mass is monotonically non-decreasing in `slots_remaining`.
#[cfg(verus_only)]
proof fn lemma_mass_monotonic(
    net_sol: u64,
    s1: u64,
    s2: u64,
    duration: u64,
)
    requires
        duration > 0,
        s1 <= s2,
        s2 <= duration,
    ensures
        ((net_sol as int) * (s1 as int)) / (duration as int)
            <= ((net_sol as int) * (s2 as int)) / (duration as int),
{
    assert((net_sol as int) * (s1 as int) <= (net_sol as int) * (s2 as int)) by (nonlinear_arith)
        requires s1 <= s2;
    assert(((net_sol as int) * (s1 as int)) / (duration as int)
        <= ((net_sol as int) * (s2 as int)) / (duration as int)) by (nonlinear_arith)
        requires
            (net_sol as int) * (s1 as int) <= (net_sol as int) * (s2 as int),
            duration > 0;
}

/// Theorem 2: Disjoint Solo intervals `[c1, c1 + m1)` and `[c2, c2 + m2)` with `c1 + m1 <= c2`
/// can never BOTH contain `top_miner_sample` (uniqueness of Solo winner).
#[cfg(verus_only)]
proof fn lemma_solo_interval_uniqueness(
    c1: u64,
    m1: u64,
    c2: u64,
    m2: u64,
    sample: u64,
)
    requires
        (c1 as int) + (m1 as int) <= (c2 as int),
    ensures
        !((sample >= c1 && (sample as int) < (c1 as int) + (m1 as int))
            && (sample >= c2 && (sample as int) < (c2 as int) + (m2 as int))),
{
}

/// Theorem 3: Independent Return floor-solvency: for any two losing bets summing to `d1 + d2`,
/// `floor(9*d1/10) + floor(9*d2/10) <= floor(9*(d1 + d2)/10) <= (d1 + d2) - floor((d1 + d2)/10)`.
#[cfg(verus_only)]
proof fn lemma_independent_return_floor_solvency(d1: int, d2: int)
    requires
        d1 >= 0,
        d2 >= 0,
    ensures
        (9 * d1) / 10 + (9 * d2) / 10 <= (9 * (d1 + d2)) / 10,
        (9 * (d1 + d2)) / 10 + (d1 + d2) / 10 <= d1 + d2,
{
    assert((9 * d1) / 10 + (9 * d2) / 10 <= (9 * (d1 + d2)) / 10) by (nonlinear_arith)
        requires d1 >= 0, d2 >= 0;
    assert((9 * (d1 + d2)) / 10 + (d1 + d2) / 10 <= d1 + d2) by (nonlinear_arith)
        requires d1 >= 0, d2 >= 0;
}

/// Theorem 4: Split pro-rata ORE floor conservation: two winners with masses `m1, m2` (`m1 + m2 <= W`)
/// never claim more than `reward`.
#[cfg(verus_only)]
proof fn lemma_split_ore_conservation(reward: int, m1: int, m2: int, winning_mass: int)
    requires
        reward >= 0,
        m1 >= 0,
        m2 >= 0,
        winning_mass > 0,
        m1 + m2 <= winning_mass,
    ensures
        (reward * m1) / winning_mass + (reward * m2) / winning_mass <= reward,
{
    assert((reward * m1) / winning_mass + (reward * m2) / winning_mass
        <= (reward * (m1 + m2)) / winning_mass) by (nonlinear_arith)
        requires reward >= 0, m1 >= 0, m2 >= 0, winning_mass > 0;
    assert((reward * (m1 + m2)) / winning_mass <= reward) by (nonlinear_arith)
        requires reward >= 0, m1 >= 0, m2 >= 0, winning_mass > 0, m1 + m2 <= winning_mass;
}

/// Theorem 5: Q80.48 factor distribution conservation: for any two holders with weights `w1 + w2 <= W`,
/// their Q80.48 accrued shares from `delta = floor((reward * 2^48) / W)` sum to at most `reward`.
#[cfg(verus_only)]
proof fn lemma_q48_distribution_conservation(reward: int, w1: int, w2: int, total_w: int)
    requires
        reward >= 0,
        w1 >= 0,
        w2 >= 0,
        total_w > 0,
        w1 + w2 <= total_w,
    ensures
        ({
            let delta = (reward * (Q48_ONE as int)) / total_w;
            (w1 * delta) / (Q48_ONE as int) + (w2 * delta) / (Q48_ONE as int) <= reward
        }),
{
    let q: int = Q48_ONE as int;
    assert(q == 281_474_976_710_656);
    let delta: int = (reward * q) / total_w;
    assert(delta >= 0) by (nonlinear_arith)
        requires reward >= 0, q > 0, total_w > 0, delta == (reward * q) / total_w;
    assert(delta * total_w <= reward * q) by (nonlinear_arith)
        requires reward >= 0, q > 0, total_w > 0, delta == (reward * q) / total_w;
    assert((w1 * delta) / q + (w2 * delta) / q <= ((w1 + w2) * delta) / q) by (nonlinear_arith)
        requires w1 >= 0, w2 >= 0, delta >= 0, q > 0;
    assert(((w1 + w2) * delta) <= total_w * delta) by (nonlinear_arith)
        requires w1 + w2 <= total_w, delta >= 0;
    assert(((w1 + w2) * delta) / q <= reward) by (nonlinear_arith)
        requires
            ((w1 + w2) * delta) <= total_w * delta,
            delta * total_w <= reward * q,
            q > 0;
}

/// Theorem 6: Executable end-to-end SolVault & ORE lifecycle proof (Deploy -> Reset -> Settle -> Bury).
#[cfg(verus_only)]
pub fn verify_round_lifecycle_solvency(
    gross_win: u64,
    gross_lose: u64,
    slots_rem: u64,
    duration: u64,
    ore_bought: u64,
)
    requires
        duration > 0,
        slots_rem <= duration,
        MIN_DEPLOY_SOL <= gross_win && gross_win <= 1_000_000_000_000,
        MIN_DEPLOY_SOL <= gross_lose && gross_lose <= 1_000_000_000_000,
        10 <= ore_bought && ore_bought <= 1_000_000_000_000,
{
    let l0 = SolLedger {
        round_total_sol: 0,
        total_claimable_sol: 0,
        vaulted_sol: 0,
        total_automation_sol: 0,
        admin_fees_sol: 0,
    };
    let d_win = match plan_deploy_square(gross_win, slots_rem, duration) {
        Ok(p) => p,
        Err(_) => { assert(false); return; },
    };
    let d_lose = match plan_deploy_square(gross_lose, slots_rem, duration) {
        Ok(p) => p,
        Err(_) => { assert(false); return; },
    };
    let l1 = match apply_manual_deploy_ledger(l0, d_win.net_sol, d_win.admin_fee) {
        Ok(l) => l,
        Err(_) => { assert(false); return; },
    };
    let l2 = match apply_manual_deploy_ledger(l1, d_lose.net_sol, d_lose.admin_fee) {
        Ok(l) => l,
        Err(_) => { assert(false); return; },
    };
    assert(sol_ledger_total(l2) == (gross_win as int) + (gross_lose as int));

    let rp = match plan_reset(l2, d_win.net_sol, d_win.mass, 0, 0, false, false) {
        Ok(p) => p,
        Err(_) => { assert(false); return; },
    };
    assert(sol_ledger_total(rp.next_ledger) == (gross_win as int) + (gross_lose as int));
    assert(rp.next_total_minted_ore <= MAX_ORE_SUPPLY);

    let win_pay = match settle_bet(
        0, d_win.net_sol, d_win.mass, 0, 0, false, false, d_win.mass, rp.ore_reward, rp.motherlode_reward, 0
    ) {
        Ok(p) => p,
        Err(_) => { assert(false); return; },
    };
    let lose_pay = match settle_bet(
        1, d_lose.net_sol, d_lose.mass, 0, 0, false, false, d_win.mass, rp.ore_reward, rp.motherlode_reward, 0
    ) {
        Ok(p) => p,
        Err(_) => { assert(false); return; },
    };
    assert(win_pay.sol_return == d_win.net_sol);
    proof {
        lemma_independent_return_floor_solvency(d_lose.net_sol as int, 0);
    }
    assert((win_pay.sol_return as int) + (lose_pay.sol_return as int)
        <= (rp.next_ledger.total_claimable_sol as int));

    let bury = match plan_bury(rp.next_ledger, rp.vault_cut, ore_bought, true, 0, 0, 0, 0) {
        Ok(b) => b,
        Err(_) => { assert(false); return; },
    };
    assert(bury.yield_ore == 0 && bury.burn_ore == ore_bought);
    assert(sol_ledger_total(bury.next_ledger)
        == (gross_win as int) + (gross_lose as int)
            - (rp.vault_cut as int) - (bury.fees_to_sweep as int));
}

/// Theorem 7: Two-miner refining-tax conservation: Alice claims unrefined ORE while Bob holds
/// unclaimed ORE; Bob's settled refined accrual never exceeds Alice's tax, and when Bob then
/// claims as the last claimer, Bob's tax routes cleanly to `motherlode_ore` with zero loss.
#[cfg(verus_only)]
pub fn verify_refining_tax_two_miners(alice_ore: u64, bob_ore: u64)
    requires
        10 <= alice_ore && alice_ore <= 1_000_000_000_000,
        10 <= bob_ore && bob_ore <= 1_000_000_000_000,
{
    let initial_total = alice_ore + bob_ore;
    let c1 = match plan_claim_ore(alice_ore, 0, initial_total, 0, 0, 0, true, true) {
        Ok(c) => c,
        Err(_) => { assert(false); return; },
    };
    assert(c1.next_total_unclaimed_ore == bob_ore);
    assert(c1.next_total_refined_ore == c1.tax);

    proof {
        lemma_q48_distribution_conservation(c1.tax as int, bob_ore as int, 0, bob_ore as int);
    }
    let bob_refined = match settle_q48_accrual(bob_ore, 0, 0, c1.next_refined_ore_factor) {
        Ok(r) => r,
        Err(_) => { assert(false); return; },
    };
    assert(bob_refined <= c1.next_total_refined_ore);

    let c2 = match plan_claim_ore(
        bob_ore,
        bob_refined,
        c1.next_total_unclaimed_ore,
        c1.next_total_refined_ore,
        c1.next_refined_ore_factor,
        c1.next_motherlode_ore,
        true,
        true,
    ) {
        Ok(c) => c,
        Err(_) => { assert(false); return; },
    };
    assert(c2.next_total_unclaimed_ore == 0);
    assert(c2.next_motherlode_ore == c2.tax);
    assert(
        (c1.payout as int)
            + (c2.payout as int)
            + (c2.next_total_refined_ore as int)
            + (c2.next_motherlode_ore as int)
            == (initial_total as int)
    );
}

/// Theorem 8: Hard 5M ORE supply cap holds even when `total_minted_ore` is right next to `MAX_ORE_SUPPLY`.
#[cfg(verus_only)]
pub fn verify_supply_cap_near_limit(total_minted: u64, motherlode: u64, hit: bool)
    requires
        total_minted <= MAX_ORE_SUPPLY,
        motherlode <= total_minted,
{
    let l = SolLedger {
        round_total_sol: 100_000,
        total_claimable_sol: 0,
        vaulted_sol: 0,
        total_automation_sol: 0,
        admin_fees_sol: 0,
    };
    let rp = match plan_reset(l, 50_000, 100_000, motherlode, total_minted, hit, false) {
        Ok(p) => p,
        Err(_) => { assert(false); return; },
    };
    assert(rp.next_total_minted_ore <= MAX_ORE_SUPPLY);
    assert(rp.mint_amount <= MAX_ORE_SUPPLY - total_minted);
}

/// Theorem 9: Fallback void/push round refunds 100% of every square's net SOL, takes 0 vault cut,
/// and mints 0 ORE regardless of motherlode flag.
#[cfg(verus_only)]
pub fn verify_fallback_void_round_refund(
    gross_a: u64,
    gross_b: u64,
    motherlode: u64,
    total_minted: u64,
)
    requires
        MIN_DEPLOY_SOL <= gross_a && gross_a <= 1_000_000_000_000,
        MIN_DEPLOY_SOL <= gross_b && gross_b <= 1_000_000_000_000,
        total_minted <= MAX_ORE_SUPPLY,
        motherlode <= total_minted,
{
    let da = match plan_deploy(gross_a, 1, 5, 10) {
        Ok(p) => p,
        Err(_) => { assert(false); return; },
    };
    let db = match plan_deploy(gross_b, 1, 5, 10) {
        Ok(p) => p,
        Err(_) => { assert(false); return; },
    };
    let l0 = SolLedger {
        round_total_sol: da.total_net + db.total_net,
        total_claimable_sol: 0,
        vaulted_sol: 0,
        total_automation_sol: 0,
        admin_fees_sol: da.total_admin_fee + db.total_admin_fee,
    };
    let rp = match plan_reset(l0, 0, 0, motherlode, total_minted, true, true) {
        Ok(p) => p,
        Err(_) => { assert(false); return; },
    };
    assert(rp.vault_cut == 0);
    assert(rp.mint_amount == 0);
    assert(rp.claimable_added == da.total_net + db.total_net);
    assert(rp.next_motherlode_ore == motherlode);

    let pa = match settle_bet(0, da.total_net, da.mass_per_square, 0, 0, false, true, 0, 0, 0, 0) {
        Ok(p) => p,
        Err(_) => { assert(false); return; },
    };
    let pb = match settle_bet(7, db.total_net, db.mass_per_square, 0, 0, false, true, 0, 0, 0, 0) {
        Ok(p) => p,
        Err(_) => { assert(false); return; },
    };
    assert(pa.sol_return == da.total_net && pa.ore_return == 0);
    assert(pb.sol_return == db.total_net && pb.ore_return == 0);
    assert((pa.sol_return as int) + (pb.sol_return as int) == (rp.claimable_added as int));
}

} // verus!
