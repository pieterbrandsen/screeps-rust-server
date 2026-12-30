// mirror: @screeps/backend/lib/cronjobs.js
// parity: FAITHFUL
//! Which job runs when, and the jobs about the market and power creeps. The same seed and tick give
//! the same throws, and `policy.disabled_cronjobs` turns a job off.

use super::{events, is_type, strongholds, Job};
use crate::constants::{MARKET_TRANSACTIONS_KEPT, POWER_LEVEL_MULTIPLY, POWER_LEVEL_POW};
use crate::doc::{Doc, Obj, Val};
use crate::processor::global::{num, text, LateChange};
use crate::processor::npc::fields;
use crate::world::World;
use std::collections::{BTreeMap, HashMap};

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

type JobFn = fn(&mut Job);

/// How often a job runs, and what it does. "roomsForceUpdate" does nothing: every room knows when it changes
/// next (`RoomSnapshot::due`).
fn job_of(name: &str) -> Option<(u64, JobFn)> {
    Some(match name {
        "genPowerBanks" => (300, events::place_power_banks),
        "genInvaders" => (300, events::send_raids),
        "purgeTransactions" => (3600, |job| purge_transactions(job.world)),
        "recreateNpcOrders" => (300, renew_npc_orders),
        "calcMarketStats" => (3600, |job| calc_market_stats(job.world)),
        "deletePowerCreeps" => (600, |job| delete_power_creeps(job.world)),
        "genDeposits" => (300, events::place_deposits),
        "genStrongholds" => (300, strongholds::generate),
        "expandStrongholds" => (900, strongholds::expand),
        _ => return None,
    })
}

/// Runs the jobs whose turn it is and returns what they changed in rooms. One second of the official
/// schedule is one tick here, so that a world runs the same at any speed.
pub fn run_all(world: &mut World, tick: u64) -> Vec<LateChange> {
    let mut changes = Vec::new();
    for name in ALL_CRONJOBS {
        let Some((every, job)) = job_of(name) else { continue };
        if tick % every == 0 && world.policy.cron_enabled(name) {
            let mut run = Job::new(world, name, tick);
            job(&mut run);
            changes.extend(run.finish());
        }
    }
    changes
}

/// Runs a job at the word of the console, and answers whether it changed any room.
pub fn run_now<R>(world: &mut World, name: &str, job: impl FnOnce(&mut Job) -> R) -> (R, bool) {
    let tick = world.game_time();
    let mut run = Job::new(world, name, tick);
    let answer = job(&mut run);
    let changes = run.finish();
    let is_changed = !changes.is_empty();
    world.outside_changes.extend(changes);
    (answer, is_changed)
}

pub fn run_by_name(world: &mut World, name: &str) {
    if let Some((_, job)) = job_of(name) {
        run_now(world, name, job);
    }
}

/// Terminals that belong to nobody trade: always a mineral for sale, at times energy too, and at
/// times they buy a mineral.
fn renew_npc_orders(job: &mut Job) {
    const MINERALS: [&str; 17] =
        ["X", "Z", "K", "L", "U", "O", "O", "H", "H", "Z", "K", "L", "U", "O", "O", "H", "H"];
    const PERIOD: f64 = 5000.0;
    for name in job.normal_rooms() {
        let is_npc = |o: &Obj| is_type(o, "terminal") && text(o, "user").is_empty();
        let has_terminal = job.world.rooms.get(&name).is_some_and(|r| r.objects.iter().any(|o| is_npc(&o.obj)));
        let Some(i) = job.world.meta.index_of(&name).filter(|_| has_terminal) else { continue };
        if job.world.meta.plans[i].next_npc_order.is_some_and(|next| next > job.tick) {
            continue;
        }
        let sold = job.pick(&MINERALS).copied().unwrap_or("H");
        let bought = job.pick(&MINERALS).copied().unwrap_or("H");
        let price = match sold {
            "X" => 18_000.0,
            "H" | "O" => 3000.0,
            _ => 6000.0,
        };
        let mut orders = vec![("sell", sold, 40.0 * PERIOD, price)];
        if job.dice() < 0.5 {
            orders.push(("sell", "energy", 40.0 * PERIOD, 1000.0));
        }
        if job.dice() < 0.25 {
            orders.push(("buy", bought, 20.0 * PERIOD, 1000.0));
        }
        job.world.market.orders.retain(|o| text(&o.obj, "roomName") != name);
        for (kind, resource, amount, price) in orders {
            let amount = Val::Num(amount);
            let order = fields(&[
                ("_id", Val::str(job.world.ids.next_id().as_str())),
                ("created", Val::Num(job.tick as f64)),
                ("createdTimestamp", Val::Num(job.world.policy.vclock.now_ms() as f64)),
                ("active", Val::Bool(true)),
                ("type", Val::str(kind)),
                ("amount", amount.clone()),
                ("remainingAmount", amount.clone()),
                ("totalAmount", amount),
                ("resourceType", Val::str(resource)),
                ("price", Val::Num(price)),
                ("roomName", Val::str(name.as_str())),
            ]);
            let doc = Doc::new(job.world.ids.next_seq(), order);
            job.world.market.orders.push(doc);
        }
        let wait = (PERIOD * (0.8 + 0.4 * job.dice())).round() as u64;
        job.world.meta.plans[i].next_npc_order = Some(job.tick + wait);
    }
}

/// What was sold per good and day in the last two weeks, from what players can still see of it.
fn calc_market_stats(world: &mut World) {
    const TWO_WEEKS_MS: f64 = 14.0 * 24.0 * 3600.0 * 1000.0;
    let since = world.policy.vclock.now_ms() as f64 - TWO_WEEKS_MS;
    let mut days: BTreeMap<(String, String), Vec<(f64, f64, f64)>> = BTreeMap::new();
    for record in world.market.money_history.values().flatten() {
        let Some(about) = record.get("market").and_then(Val::as_obj) else { continue };
        if text(record, "type") == "market.sell" && num(record, "date") > since {
            let day = util::date::day_of_ms(num(record, "date") as u64);
            let sale = (num(about, "amount"), num(about, "price"), num(record, "change"));
            days.entry((text(about, "resourceType").to_string(), day)).or_default().push(sale);
        }
    }
    let rounded = |v: f64| Val::Num((v * 1000.0).round() / 1000.0);
    world.market.stats.clear();
    for ((resource, day), sales) in days {
        let volume: f64 = sales.iter().map(|(amount, ..)| amount).sum();
        let average = sales.iter().map(|(.., change)| change).sum::<f64>() / volume;
        let spread: f64 = sales.iter().map(|(amount, price, _)| amount * (price - average).powi(2) / volume).sum();
        let stats = fields(&[
            ("resourceType", Val::str(resource.as_str())),
            ("date", Val::str(day)),
            ("transactions", Val::Num(sales.len() as f64)),
            ("volume", Val::Num(volume)),
            ("avgPrice", rounded(average)),
            ("stddevPrice", rounded(spread.sqrt())),
        ]);
        world.market.stats.entry(resource).or_default().push(stats);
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

    #[test]
    fn terminals_of_nobody_trade() {
        let mut world = crate::cron::testing::world();
        run_all(&mut world, 300);
        let terminals = crate::cron::testing::all(&world, "terminal").len();
        let orders = |world: &World| world.market.orders.iter().map(|o| o.obj.clone()).collect::<Vec<_>>();
        let first = orders(&world);
        assert!(terminals > 0 && (terminals..=3 * terminals).contains(&first.len()));
        assert!(first.iter().all(|o| num(o, "amount") >= 100_000.0 && num(o, "price") >= 1000.0));
        run_all(&mut world, 600);
        assert_eq!(orders(&world), first);
        run_all(&mut world, 6600);
        let renewed = orders(&world);
        assert!((terminals..=3 * terminals).contains(&renewed.len()));
        assert!(renewed.iter().all(|o| num(o, "created") == 6600.0));
    }

    #[test]
    fn the_market_history_counts_sales_per_day() {
        let mut world = World::new(Policy::default());
        let now = world.policy.vclock.now_ms() as f64;
        let sale = |kind: &str, date: f64, amount: f64, price: f64| {
            let about = [("resourceType", Val::str("H")), ("amount", Val::Num(amount)), ("price", Val::Num(price))];
            let change = Val::Num(amount * price);
            let date = Val::Num(date);
            fields(&[("date", date), ("type", Val::str(kind)), ("change", change), ("market", Val::Obj(fields(&about)))])
        };
        let records = vec![
            sale("market.sell", now - 15.0 * 86_400_000.0, 9.0, 9.0),
            sale("market.sell", now, 100.0, 1.0),
            sale("market.sell", now, 300.0, 2.0),
            sale("market.buy", now, 300.0, 2.0),
        ];
        world.market.money_history.insert("u1".into(), records);
        calc_market_stats(&mut world);
        let stats = &world.market.stats["H"];
        assert_eq!(stats.len(), 1);
        let of = |key: &str| num(&stats[0], key);
        assert_eq!((of("transactions"), of("volume"), of("avgPrice"), of("stddevPrice")), (2.0, 400.0, 1.75, 0.433));
    }

    #[test]
    fn a_job_that_is_turned_off_does_nothing() {
        let mut world = crate::cron::testing::world();
        world.policy.disabled_cronjobs = ALL_CRONJOBS.iter().map(|name| name.to_string()).collect();
        assert!(run_all(&mut world, 3600).is_empty() && world.market.orders.is_empty());
        world.policy.disabled_cronjobs.clear();
        assert!(!run_all(&mut world, 3600).is_empty());
    }
}
