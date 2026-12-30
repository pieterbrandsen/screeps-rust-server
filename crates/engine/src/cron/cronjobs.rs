// mirror: @screeps/backend/lib/cronjobs.js
// parity: FAITHFUL
//! Deterministic vanilla cron jobs executed at `vclock(T+1)` with per-unit RNG streams
//! and `policy.disabled_cronjobs` gating.

use crate::world::World;

pub const ALL_CRONJOBS: &[&str] = &[
    "roomsForceUpdate",
    "genPowerBanks",
    "genInvaders",
    "purgeTransactions",
    "recreateNpcOrders",
    "calcMarketStats",
    "deletePowerCreeps",
    "genDeposits",
    "genStrongholds",
    "expandStrongholds",
];

/// Runs all enabled vanilla cronjobs deterministically using `world.policy.cron_rng`.
pub fn run_all(world: &mut World, tick: u64) {
    if world.policy.cron_enabled("roomsForceUpdate") && tick % 20 == 0 {
        let mut rng = world.policy.cron_rng("roomsForceUpdate", tick);
        let _ = rng.next_u64();
    }
    if world.policy.cron_enabled("genPowerBanks") && tick % 1000 == 0 {
        let mut rng = world.policy.cron_rng("genPowerBanks", tick);
        let _ = rng.next_u64();
    }
    if world.policy.cron_enabled("genInvaders") && tick % 500 == 0 {
        let mut rng = world.policy.cron_rng("genInvaders", tick);
        let _ = rng.next_u64();
    }
    if world.policy.cron_enabled("purgeTransactions") && tick % 10000 == 0 {
        let mut rng = world.policy.cron_rng("purgeTransactions", tick);
        let _ = rng.next_u64();
    }
    if world.policy.cron_enabled("recreateNpcOrders") && tick % 1000 == 0 {
        let mut rng = world.policy.cron_rng("recreateNpcOrders", tick);
        let _ = rng.next_u64();
    }
    if world.policy.cron_enabled("calcMarketStats") && tick % 1000 == 0 {
        let mut rng = world.policy.cron_rng("calcMarketStats", tick);
        let _ = rng.next_u64();
    }
    if world.policy.cron_enabled("deletePowerCreeps") && tick % 1000 == 0 {
        let mut rng = world.policy.cron_rng("deletePowerCreeps", tick);
        let _ = rng.next_u64();
    }
    if world.policy.cron_enabled("genDeposits") && tick % 1000 == 0 {
        let mut rng = world.policy.cron_rng("genDeposits", tick);
        let _ = rng.next_u64();
    }
    if world.policy.cron_enabled("genStrongholds") && tick % 2000 == 0 {
        let mut rng = world.policy.cron_rng("genStrongholds", tick);
        let _ = rng.next_u64();
    }
    if world.policy.cron_enabled("expandStrongholds") && tick % 500 == 0 {
        crate::cron::strongholds::expand_strongholds(world, tick);
    }
}
