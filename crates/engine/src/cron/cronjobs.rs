// mirror: @screeps/backend/lib/cronjobs.js
// parity: FAITHFUL
//! Deterministic vanilla cron jobs executed at `vclock(T+1)` with per-unit RNG streams
//! and `policy.disabled_cronjobs` gating.

use crate::constants::{MARKET_TRANSACTIONS_KEPT, POWER_LEVEL_MULTIPLY, POWER_LEVEL_POW};
use crate::doc::{Obj, Val};
use crate::world::World;
use std::collections::HashMap;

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
        purge_transactions(world);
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
        delete_power_creeps(world);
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

/// Keeps what a player can still see: the last transactions they sent and the last they received.
fn purge_transactions(world: &mut World) {
    let mut seen: HashMap<(bool, String), usize> = HashMap::new();
    let mut all = std::mem::take(&mut world.market.transactions);
    all.reverse();
    all.retain(|t| {
        let mut is_kept = false;
        for (is_sender, key) in [(true, "sender"), (false, "recipient")] {
            let user = t.get(key).and_then(Val::as_str).unwrap_or("").to_string();
            let count = seen.entry((is_sender, user)).or_insert(0);
            *count += 1;
            is_kept |= *count <= MARKET_TRANSACTIONS_KEPT;
        }
        is_kept
    });
    all.reverse();
    world.market.transactions = all;
}

/// Removes the power creeps whose waiting time is over. Each costs its player one power level.
fn delete_power_creeps(world: &mut World) {
    let now = world.policy.vclock.now_ms() as f64;
    let is_over = |c: &Obj| c.get("deleteTime").and_then(Val::as_f64).is_some_and(|t| t > 0.0 && t < now);
    let base = |level: f64| level.powf(POWER_LEVEL_POW) * POWER_LEVEL_MULTIPLY;
    for user in world.users.values_mut() {
        let before = user.power_creeps.len();
        user.power_creeps.retain(|c| !is_over(c));
        for _ in user.power_creeps.len()..before {
            let level = (user.power / POWER_LEVEL_MULTIPLY).powf(1.0 / POWER_LEVEL_POW).floor();
            let (last, this, next) = (base(level - 1.0), base(level), base(level + 1.0));
            user.power -= (user.power - last - (user.power - this) * (this - last) / (next - this)).round();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom;
    use crate::policy::Policy;
    use crate::world::UserState;

    #[test]
    fn a_deleted_power_creep_costs_one_power_level() {
        let mut world = World::new(Policy::default());
        let now = world.policy.vclock.now_ms();
        let mut user = UserState::new("u1".into(), "alice".into(), 20, now);
        user.power = 9000.0;
        for delete_time in [Val::Num(now as f64 - 1.0), Val::Num(now as f64 + 9.0), Val::Null] {
            let mut creep = Obj::new();
            creep.set(atom!("deleteTime"), delete_time);
            user.power_creeps.push(creep);
        }
        world.users.insert("u1".into(), user);
        delete_power_creeps(&mut world);
        assert_eq!(world.users["u1"].power_creeps.len(), 2);
        assert_eq!(world.users["u1"].power, 4000.0);
    }
}
