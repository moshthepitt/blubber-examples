//! Composable `proptest` environment chaos perturbations for compiled-`.so` stateful fuzzing.

use proptest::prelude::*;

/// Environment perturbations that can be interleaved with randomized program instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chaos {
    /// Advance `Clock` by `slots` (and proportional `unix_timestamp`).
    WarpSlots(u16),
    /// Donate unsolicited SOL lamports to a live program PDA (probes rent-siphon bugs).
    DonateLamports { target: u8, lamports: u32 },
    /// Donate unsolicited SPL token dust atoms to a vault/user token account.
    DonateTokenDust { target: u8, atoms: u8 },
    /// Run the full 22-vector differential `audit()` on the very next instruction.
    AuditNext,
}

impl Chaos {
    /// Default `proptest` strategy producing realistic adversarial environment chaos.
    pub fn strategy() -> impl Strategy<Value = Self> {
        prop_oneof![
            3 => (1u16..=600).prop_map(Chaos::WarpSlots),
            2 => (any::<u8>(), 1u32..=5_000_000).prop_map(|(target, lamports)| Chaos::DonateLamports { target, lamports }),
            1 => (any::<u8>(), 1u8..=5).prop_map(|(target, atoms)| Chaos::DonateTokenDust { target, atoms }),
            1 => Just(Chaos::AuditNext),
        ]
    }
}
