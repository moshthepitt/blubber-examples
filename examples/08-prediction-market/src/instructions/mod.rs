mod setup;
pub(crate) use setup::{ix_add_outcomes, ix_create_market, ix_init_portfolio};

mod trading;
pub(crate) use trading::{ix_release_collateral, ix_trade};

mod resolution;
pub(crate) use resolution::{
    ix_close_market, ix_close_portfolio, ix_dispute_outcome, ix_propose_outcome, ix_redeem,
    ix_resolve_market, ix_update_evidence, ix_withdraw_lp_and_fees,
};
