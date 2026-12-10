//! Pure `#![no_std]` checked `u128` constant-product bonding-curve math.
//!
//! Every rounding step favours the bonding curve so `k = virtual_sol * virtual_tokens`
//! never decreases across any sequence of buys or sells.

pub const BPS_DENOM: u128 = 10_000;
pub const MAX_FEE_BPS: u16 = 2_000; // 20% hard cap
pub const MAX_NAME_BYTES: usize = 64;
pub const MAX_SYMBOL_BYTES: usize = 16;
pub const MAX_URI_BYTES: usize = 200;
pub const MAX_TAG_BYTES: usize = 32;
pub const MAX_LABEL_BYTES: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurveMathError {
    ZeroAmount,
    InvalidFeeBps,
    InsufficientLiquidity,
    SlippageExceeded,
    Overflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuyQuote {
    pub fee_lamports: u64,
    pub net_sol_in: u64,
    pub tokens_out: u64,
    pub next_virtual_sol: u64,
    pub next_virtual_tokens: u64,
    pub next_real_sol: u64,
    pub next_real_tokens: u64,
}

/// Compute a constant-product buy quote (`sol_in -> tokens_out`).
///
/// Rounds `fee_lamports` up and `tokens_out` down so the curve invariant
/// `next_virtual_sol * next_virtual_tokens >= virtual_sol * virtual_tokens`
/// holds for all valid inputs.
pub fn quote_buy(
    virtual_sol: u64,
    virtual_tokens: u64,
    real_sol: u64,
    real_tokens: u64,
    sol_in: u64,
    fee_bps: u16,
    min_tokens_out: u64,
) -> Result<BuyQuote, CurveMathError> {
    if sol_in == 0 {
        return Err(CurveMathError::ZeroAmount);
    }
    if fee_bps > MAX_FEE_BPS {
        return Err(CurveMathError::InvalidFeeBps);
    }
    if virtual_sol == 0 || virtual_tokens == 0 || real_tokens == 0 {
        return Err(CurveMathError::InsufficientLiquidity);
    }

    let sol_in_128 = u128::from(sol_in);
    // Ceiling fee: (sol_in * fee_bps + 9_999) / 10_000.
    let fee_128 = sol_in_128
        .checked_mul(u128::from(fee_bps))
        .and_then(|v| v.checked_add(BPS_DENOM - 1))
        .map(|v| v / BPS_DENOM)
        .ok_or(CurveMathError::Overflow)?;
    let net_sol_128 = sol_in_128
        .checked_sub(fee_128)
        .ok_or(CurveMathError::ZeroAmount)?;
    if net_sol_128 == 0 {
        return Err(CurveMathError::ZeroAmount);
    }

    let v_sol = u128::from(virtual_sol);
    let v_tok = u128::from(virtual_tokens);
    let next_v_sol_128 = v_sol
        .checked_add(net_sol_128)
        .ok_or(CurveMathError::Overflow)?;

    // tokens_out = floor((v_tok * net_sol) / next_v_sol)
    // => next_v_tok = v_tok - tokens_out >= ceil(k / next_v_sol) => next_k >= k.
    let tokens_out_128 = v_tok
        .checked_mul(net_sol_128)
        .map(|num| num / next_v_sol_128)
        .ok_or(CurveMathError::Overflow)?;
    let tokens_out = u64::try_from(tokens_out_128).map_err(|_| CurveMathError::Overflow)?;
    if tokens_out == 0 || tokens_out > real_tokens || tokens_out >= virtual_tokens {
        return Err(CurveMathError::InsufficientLiquidity);
    }
    if tokens_out < min_tokens_out {
        return Err(CurveMathError::SlippageExceeded);
    }

    let fee_lamports = u64::try_from(fee_128).map_err(|_| CurveMathError::Overflow)?;
    let net_sol_in = u64::try_from(net_sol_128).map_err(|_| CurveMathError::Overflow)?;
    let next_virtual_sol = u64::try_from(next_v_sol_128).map_err(|_| CurveMathError::Overflow)?;
    let next_virtual_tokens = virtual_tokens
        .checked_sub(tokens_out)
        .ok_or(CurveMathError::InsufficientLiquidity)?;
    let next_real_sol = real_sol
        .checked_add(net_sol_in)
        .ok_or(CurveMathError::Overflow)?;
    let next_real_tokens = real_tokens
        .checked_sub(tokens_out)
        .ok_or(CurveMathError::InsufficientLiquidity)?;

    Ok(BuyQuote {
        fee_lamports,
        net_sol_in,
        tokens_out,
        next_virtual_sol,
        next_virtual_tokens,
        next_real_sol,
        next_real_tokens,
    })
}

/// Validate collaborator fee shares sum to at most 10,000 bps (100%).
pub fn validate_fee_split_sum(shares_bps: &[u16]) -> Result<u16, CurveMathError> {
    let mut sum = 0u32;
    for &bps in shares_bps {
        sum = sum
            .checked_add(u32::from(bps))
            .ok_or(CurveMathError::Overflow)?;
        if sum > 10_000 {
            return Err(CurveMathError::InvalidFeeBps);
        }
    }
    Ok(sum as u16)
}
