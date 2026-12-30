// mirror: @screeps/backend/lib/cronjobs.js
//! Raids, power banks and deposits.

use super::{is_taken, is_type, Job, Sector};
use crate::atom;
use crate::common::{chebyshev_dist, get_room_name_from_xy, is_center, room_name_to_xy, room_number};
use crate::constants::*;
use crate::doc::{Obj, Val};
use crate::processor::global::{num, text};
use crate::processor::npc::fields;
use crate::processor::scope::INVADER;
use std::collections::HashSet;

type Body = &'static [(&'static str, usize)];

const BIG_MELEE: Body = &[("tough", 16), ("move", 24), ("ranged_attack", 3), ("work", 4), ("attack", 2), ("move", 1)];
const BIG_RANGED: Body = &[("tough", 6), ("move", 24), ("ranged_attack", 18), ("work", 1), ("move", 1)];
const BIG_HEALER: Body = &[("move", 24), ("heal", 25), ("move", 1)];
const SMALL_MELEE: Body = &[("tough", 2), ("move", 4), ("ranged_attack", 1), ("work", 1), ("attack", 1), ("move", 1)];
const SMALL_RANGED: Body = &[("tough", 2), ("move", 4), ("ranged_attack", 3), ("move", 1)];
const SMALL_HEALER: Body = &[("move", 4), ("heal", 5), ("move", 1)];

/// Sends a raid to every room where enough was harvested, as long as a stronghold stands in its
/// sector. The official job passes over rooms that are being processed at that very moment; here no
/// room ever is.
pub fn send_raids(job: &mut Job) {
    let rooms = job.normal_rooms();
    let mut raiding = HashSet::new();
    for name in &rooms {
        let Some((x, y)) = room_name_to_xy(name) else { continue };
        let Some(room) = job.world.rooms.get(name) else { continue };
        if room.objects.iter().any(|o| is_type(&o.obj, "invaderCore") && num(&o.obj, "level") > 0.0) {
            raiding.insert(Sector::of(x, y));
        }
    }
    for name in rooms {
        let Some((x, y)) = room_name_to_xy(&name) else { continue };
        let Some(room) = job.world.rooms.get(&name).cloned().filter(|_| raiding.contains(&Sector::of(x, y))) else {
            continue;
        };
        let of_type = |kind: &'static str| room.objects.iter().filter(move |o| is_type(&o.obj, kind));
        if of_type("creep").any(|c| text(&c.obj, "user") == INVADER) {
            continue;
        }
        let plans = &job.world.meta.plans[job.world.meta.index_of(&name).unwrap_or(0)];
        // A goal of 0 is one that was never set, also when the dice made it 0.
        let goal = plans.invader_goal.filter(|goal| *goal > 0.0).unwrap_or(INVADERS_ENERGY_GOAL.get());
        let harvested: f64 = of_type("source").map(|s| num(&s.obj, "invaderHarvested")).sum();
        if goal != 1.0 && harvested < goal {
            continue;
        }
        let mut sides = open_sides(job, &name, (x, y));
        if sides.is_empty() {
            continue;
        }
        let side = job.between(0, sides.len() as i32) as usize;
        let owned = of_type("controller").next().filter(|c| !text(&c.obj, "user").is_empty());
        raid(job, &name, (x, y), owned.map_or(0.0, |c| num(&c.obj, "level")), sides.swap_remove(side));

        let mut goal = (INVADERS_ENERGY_GOAL.get() * (job.dice() * 0.6 + 0.7)).floor();
        if job.dice() < 0.1 {
            goal *= if job.dice() > 0.5 { 2.0 } else { 0.0 };
        }
        if let Some(i) = job.world.meta.index_of(&name) {
            job.world.meta.plans[i].invader_goal = Some(goal);
        }
        for source in of_type("source") {
            job.change(&name, source, |o| o.set(atom!("invaderHarvested"), Val::Num(0.0)));
        }
    }
}

/// The open border tiles per side of the room, without the sides where someone lives next door.
fn open_sides(job: &Job, name: &str, (x, y): (i32, i32)) -> Vec<Vec<(i32, i32)>> {
    let Some(terrain) = job.world.terrain.get(name) else { return Vec::new() };
    let is_quiet = |dx: i32, dy: i32| {
        let next = job.world.rooms.get(&get_room_name_from_xy(x + dx, y + dy));
        let controller = next.and_then(|r| r.objects.iter().find(|o| is_type(&o.obj, "controller")));
        !controller.is_some_and(|c| is_taken(&c.obj))
    };
    let tiles = |at: fn(i32) -> (i32, i32)| {
        let is_open = |(x, y): &(i32, i32)| terrain.at(*x as usize, *y as usize) & 1 == 0;
        (0..49).map(at).filter(is_open).collect::<Vec<_>>()
    };
    let sides = [
        (is_quiet(0, -1), tiles(|i| (i, 0))),
        (is_quiet(0, 1), tiles(|i| (i, 49))),
        (is_quiet(-1, 0), tiles(|i| (0, i))),
        (is_quiet(1, 0), tiles(|i| (49, i))),
    ];
    sides.into_iter().filter(|(quiet, tiles)| *quiet && !tiles.is_empty()).map(|(_, tiles)| tiles).collect()
}

fn raid(job: &mut Job, room: &str, (x, y): (i32, i32), level: f64, mut tiles: Vec<(i32, i32)>) {
    let is_big = level >= 4.0;
    let in_center = is_center(x, y);
    let (mut count, mut boost_chance) = (1, 0.5);
    if job.dice() > 0.9 || in_center {
        let mut max = 2;
        boost_chance = if is_big { 0.0 } else { 0.5 };
        if job.dice() > 0.8 || in_center {
            (max, boost_chance) = match level as i32 {
                ..=3 => (5, 0.5),
                4 | 5 => (2, 0.0),
                6 => (3, 0.0),
                7 => (3, 0.4),
                _ => (5, 0.4),
            };
        }
        count = job.between(2, max + 1).min(tiles.len() as i32);
    }
    let mut last: Option<(i32, i32)> = None;
    for i in 0..count {
        let shoots = i == 0 || (i == 1 || i == 2 && count == 5) && job.dice() > 0.5;
        let body = match (i == 0 && !in_center, shoots, is_big) {
            (true, _, true) => BIG_MELEE,
            (true, _, false) => SMALL_MELEE,
            (_, true, true) => BIG_RANGED,
            (_, true, false) => SMALL_RANGED,
            (_, _, true) => BIG_HEALER,
            (_, _, false) => SMALL_HEALER,
        };
        let nearest = |to: (i32, i32)| (0..tiles.len()).min_by_key(|i| chebyshev_dist(tiles[*i].0, tiles[*i].1, to.0, to.1));
        let at = match last {
            Some(to) => nearest(to),
            None => Some(job.between(0, tiles.len() as i32) as usize),
        };
        let Some(at) = at.filter(|at| *at < tiles.len()).map(|at| tiles.remove(at)) else { break };
        let is_boosted = job.dice() < boost_chance;
        let name = format!("invader_{room}_{}", job.between(0, 1000));
        job.add(room, invader(name, body, at, is_boosted, in_center));
        last = Some(at);
    }
}

fn invader(name: String, body: Body, (x, y): (i32, i32), is_boosted: bool, in_center: bool) -> Obj {
    let boost = |part: &str| match (part, in_center) {
        ("heal", true) => Some("XLHO2"),
        ("heal", false) => Some("LO"),
        ("ranged_attack", true) => Some("XKHO2"),
        ("ranged_attack", false) => Some("KO"),
        ("work", true) => Some("XZH2O"),
        ("work", false) => Some("ZH"),
        ("attack", true) => Some("XUH2O"),
        ("attack", false) => Some("UH"),
        ("tough", true) => Some("XGHO2"),
        ("tough", false) => Some("GO"),
        _ => None,
    };
    let part = |kind: &str| {
        let mut part = fields(&[("type", Val::str(kind)), ("hits", Val::Num(100.0))]);
        if let Some(boost) = boost(kind).filter(|_| is_boosted) {
            part.set(atom!("boost"), Val::str(boost));
        }
        Val::Obj(part)
    };
    let parts: Vec<Val> = body.iter().flat_map(|(kind, n)| std::iter::repeat_n(part(kind), *n)).collect();
    let hits = Val::Num(100.0 * parts.len() as f64);
    fields(&[
        ("type", Val::str("creep")),
        ("user", Val::str(INVADER)),
        ("body", Val::Arr(parts)),
        ("hits", hits.clone()),
        ("hitsMax", hits),
        ("x", Val::Num(x as f64)),
        ("y", Val::Num(y as f64)),
        ("fatigue", Val::Num(0.0)),
        ("store", Val::Obj(Obj::new())),
        ("storeCapacity", Val::Num(0.0)),
        ("name", Val::str(name)),
    ])
}

/// Every highway room gets a power bank, one to one and a half times in fifty thousand ticks.
pub fn place_power_banks(job: &mut Job) {
    for name in job.normal_rooms() {
        let Some(i) = job.world.meta.index_of(&name).filter(|i| job.world.meta.plans[*i].is_highway) else { continue };
        let wait = (POWER_BANK_RESPAWN_TIME.get() * (job.dice() / 2.0 + 0.75)).round() as u64;
        let due = job.world.meta.plans[i].power_bank_time;
        if due.is_some_and(|due| job.tick < due) {
            continue;
        }
        job.world.meta.plans[i].power_bank_time = Some(job.tick + wait);
        let Some((x, y)) = due.and_then(|_| niche(job, &name, 0, |_, _| true)) else { continue };
        let mut power = (job.dice() * (POWER_BANK_CAPACITY_MAX - POWER_BANK_CAPACITY_MIN) + POWER_BANK_CAPACITY_MIN).floor();
        if job.dice() < POWER_BANK_CAPACITY_CRIT {
            power += POWER_BANK_CAPACITY_MAX;
        }
        let bank = fields(&[
            ("type", Val::str("powerBank")),
            ("x", Val::Num(x as f64)),
            ("y", Val::Num(y as f64)),
            ("store", Val::Obj(fields(&[("power", Val::Num(power))]))),
            ("hits", Val::Num(POWER_BANK_HITS.get())),
            ("hitsMax", Val::Num(POWER_BANK_HITS.get())),
            ("decayTime", Val::Num((job.tick + POWER_BANK_DECAY.get()) as f64)),
        ]);
        job.add(&name, bank);
    }
}

/// A wall tile beside open ground, with nothing within `room_around` tiles of it when that is not 0.
fn niche(job: &mut Job, name: &str, room_around: i32, fits: impl Fn(i32, i32) -> bool) -> Option<(i32, i32)> {
    let terrain = job.world.terrain.get(name)?.clone();
    let docs = if room_around > 0 { job.docs(name) } else { Vec::new() };
    let is_wall = |x: i32, y: i32| terrain.at(x as usize, y as usize) & 1 != 0;
    (0..1000).find_map(|_| {
        let (x, y) = (job.between(5, 45), job.between(5, 45));
        let is_open_beside = || (-1..=1).any(|dx| (-1..=1).any(|dy| !is_wall(x + dx, y + dy)));
        let is_near = |o: &Obj| chebyshev_dist(num(o, "x") as i32, num(o, "y") as i32, x, y) <= room_around;
        (fits(x, y) && is_wall(x, y) && is_open_beside() && !docs.iter().any(|o| is_near(&o.obj))).then_some((x, y))
    })
}

/// Half of a highway room belongs to one sector and half to the next: whether this tile of the room
/// this many rooms from the middle of a sector is in that sector.
fn is_within(rooms: (i32, i32), x: i32, y: i32) -> bool {
    (50 * rooms.0 + x - 24).abs() < 250 && (50 * rooms.1 + y - 24).abs() < 250
}

/// Keeps something to harvest on the highways around every sector. The official pattern for the
/// middle of a sector never matches because of a missing backslash; this does what it was meant to, which
/// includes that the new deposit lies in the sector itself.
pub fn place_deposits(job: &mut Job) {
    let names = job.normal_rooms();
    for name in &names {
        let Some((x, y)) = room_name_to_xy(name).filter(|(x, y)| room_number(*x) % 10 == 5 && room_number(*y) % 10 == 5)
        else {
            continue;
        };
        let around = (-5..=5).flat_map(|dx: i32| (-5..=5).map(move |dy: i32| (dx, dy)));
        let edges: Vec<(i32, i32)> = around.filter(|(dx, dy)| dx.abs() == 5 || dy.abs() == 5).collect();
        let (mut flow, mut free) = (0.0, Vec::new());
        for (dx, dy) in edges {
            let edge = get_room_name_from_xy(x + dx, y + dy);
            let Some(i) = job.world.meta.index_of(&edge).filter(|_| names.contains(&edge)) else { continue };
            let is_ours = |o: &Obj| {
                is_type(o, "deposit") && is_within((dx, dy), num(o, "x") as i32, num(o, "y") as i32)
            };
            let deposits: Vec<_> = job.docs(&edge).into_iter().filter(|o| is_ours(&o.obj)).collect();
            let worn = |o: &Obj| DEPOSIT_EXHAUST_MULTIPLY * num(o, "harvested").powf(DEPOSIT_EXHAUST_POW);
            flow += deposits.iter().map(|d| 20.0 / worn(&d.obj).max(1.0)).sum::<f64>();
            let plans = &job.world.meta.plans[i];
            if deposits.is_empty() && plans.is_highway {
                free.extend(plans.deposit_type.clone().map(|kind| (edge, kind, (dx, dy))));
            }
        }
        if flow >= 2.5 {
            continue;
        }
        let Some((room, kind, side)) = job.pick(&free).cloned() else { continue };
        let Some((x, y)) = niche(job, &room, 2, |x, y| is_within(side, x, y)) else { continue };
        let deposit = fields(&[
            ("type", Val::str("deposit")),
            ("depositType", Val::str(kind)),
            ("x", Val::Num(x as f64)),
            ("y", Val::Num(y as f64)),
            ("harvested", Val::Num(0.0)),
            ("decayTime", Val::Num((job.tick + DEPOSIT_DECAY_TIME.get()) as f64)),
        ]);
        job.add(&room, deposit);
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{all, world};
    use super::*;
    use crate::world::World;

    fn run(world: &mut World, tick: u64, job: fn(&mut Job)) {
        let mut run = Job::new(world, "test", tick);
        job(&mut run);
        run.finish();
    }

    fn harvest(world: &mut World, room: &str, amount: f64) {
        let mut job = Job::new(world, "test", 1);
        let source = job.docs(room).into_iter().find(|o| is_type(&o.obj, "source")).unwrap();
        job.change(room, &source, |o| o.set(atom!("invaderHarvested"), Val::Num(amount)));
        job.finish();
    }

    fn put(world: &mut World, room: &str, o: Obj) {
        let mut job = Job::new(world, "test", 1);
        job.add(room, o);
        job.finish();
    }

    #[test]
    fn a_raid_comes_where_enough_was_harvested_near_a_stronghold() {
        let mut world = world();
        harvest(&mut world, "E2N3", 100_000.0);
        run(&mut world, 300, send_raids);
        assert!(all(&world, "creep").is_empty(), "a raid without a stronghold in the sector");

        let core = |level: f64| fields(&[("type", Val::str("invaderCore")), ("level", Val::Num(level))]);
        put(&mut world, "E4N4", core(0.0));
        put(&mut world, "W4N4", core(3.0));
        run(&mut world, 300, send_raids);
        assert!(all(&world, "creep").is_empty(), "a raid for another sector's stronghold");

        put(&mut world, "E4N4", core(3.0));
        harvest(&mut world, "E3N3", 99_999.0);
        run(&mut world, 300, send_raids);
        let raid = all(&world, "creep");
        assert!((1..=5).contains(&raid.len()));
        for creep in &raid {
            assert_eq!((text(&creep.obj, "room"), text(&creep.obj, "user")), ("E2N3", "2"));
            let (x, y) = (num(&creep.obj, "x") as usize, num(&creep.obj, "y") as usize);
            assert!(x == 0 || y == 0 || x == 49 || y == 49);
            assert_eq!(world.terrain.get("E2N3").unwrap().at(x, y) & 1, 0);
        }
        let sources = all(&world, "source");
        let left: f64 = sources.iter().filter(|s| text(&s.obj, "room") == "E2N3").map(|s| num(&s.obj, "invaderHarvested")).sum();
        assert_eq!(left, 0.0);
        let goal = world.meta.plans[world.meta.index_of("E2N3").unwrap()].invader_goal.unwrap();
        assert!(goal == 0.0 || (70_000.0..260_000.0).contains(&goal));

        harvest(&mut world, "E2N3", 1e9);
        run(&mut world, 600, send_raids);
        assert_eq!(all(&world, "creep").len(), raid.len(), "a second raid while the first is there");
    }

    #[test]
    fn a_raid_does_not_come_through_a_room_where_someone_lives() {
        let mut world = world();
        let own = |world: &mut World, room: &str| {
            let mut job = Job::new(world, "test", 1);
            let controller = job.docs(room).into_iter().find(|o| is_type(&o.obj, "controller")).unwrap();
            job.change(room, &controller, |o| o.set(atom!("user"), Val::str("u1")));
            job.finish();
        };
        for room in ["E2N4", "E2N2", "E1N3", "E3N3"] {
            own(&mut world, room);
        }
        put(&mut world, "E4N4", fields(&[("type", Val::str("invaderCore")), ("level", Val::Num(1.0))]));
        harvest(&mut world, "E2N3", 1e6);
        run(&mut world, 300, send_raids);
        assert!(all(&world, "creep").is_empty());
    }

    #[test]
    fn raids_grow_with_the_level_of_the_room() {
        let mut world = world();
        let mut biggest = [0; 9];
        for level in 0..=8 {
            for tick in 0..300 {
                let mut job = Job::new(&mut world, "test", tick * 10 + level);
                let before = job.docs("E2N3").len();
                raid(&mut job, "E2N3", (2, -4), level as f64, (0..20).map(|i| (i, 0)).collect());
                let creeps = job.docs("E2N3").split_off(before);
                let parts = creeps[0].get("body").unwrap().as_arr().unwrap().len();
                assert_eq!(parts, if level >= 4 { 50 } else { 10 });
                biggest[level as usize] = creeps.len().max(biggest[level as usize]);
            }
        }
        assert_eq!(biggest, [5, 5, 5, 5, 2, 2, 3, 3, 5]);
    }

    #[test]
    fn power_banks_stand_in_highway_walls() {
        let mut world = world();
        run(&mut world, 300, place_power_banks);
        assert!(all(&world, "powerBank").is_empty(), "the first run only sets the time");
        let times: Vec<u64> = world.meta.plans.iter().filter_map(|p| p.power_bank_time).collect();
        assert!(!times.is_empty() && times.iter().all(|t| (37_800..=62_800).contains(t)));
        run(&mut world, 62_800, place_power_banks);
        let banks = all(&world, "powerBank");
        assert!(banks.len() * 10 >= times.len() * 9 && banks.len() <= times.len());
        for bank in &banks {
            let (x, y) = room_name_to_xy(text(&bank.obj, "room")).unwrap();
            assert!(room_number(x) % 10 == 0 || room_number(y) % 10 == 0);
            let power = num(bank.get("store").unwrap().as_obj().unwrap(), "power");
            assert!((500.0..10_000.0).contains(&power));
            assert_eq!(num(&bank.obj, "decayTime"), 67_800.0);
        }
    }

    #[test]
    fn a_sector_gets_a_deposit_until_it_has_enough() {
        let mut world = world();
        run(&mut world, 300, place_deposits);
        let first = all(&world, "deposit");
        assert_eq!(first.len(), 4, "one for each of the four sectors");
        assert!(first.iter().all(|d| !text(&d.obj, "depositType").is_empty()));
        for tick in 2..9 {
            run(&mut world, tick * 300, place_deposits);
        }
        let fresh = all(&world, "deposit").len();
        assert_eq!(fresh, 4, "a fresh deposit is enough for its sector");
        let mut job = Job::new(&mut world, "test", 1);
        for deposit in all(job.world, "deposit") {
            let room = text(&deposit.obj, "room").to_string();
            job.change(&room, &deposit, |o| o.set(atom!("harvested"), Val::Num(5000.0)));
        }
        job.finish();
        run(&mut world, 3000, place_deposits);
        assert!(all(&world, "deposit").len() > fresh);
    }
}
