mod setup;
pub(crate) use setup::{ix_close_miner, ix_create_miner, ix_initialize};

mod mining;
pub(crate) use mining::{ix_configure_automation, ix_deploy};

mod round;
pub(crate) use round::{ix_checkpoint, ix_reset};

mod rewards;
pub(crate) use rewards::{ix_bury, ix_claim_ore, ix_claim_sol, ix_manage_stake};
