// mirror: @screeps/backend/lib/strongholds.js
//! Puts strongholds in the middle of sectors and lets them spread. What a core does once it stands
//! is in `processor::stronghold`.

use super::{is_taken, is_type, Job, Sector};
use crate::atom;
use crate::common::{chebyshev_dist, get_room_name_from_xy, is_center, room_name_to_xy, room_number};
use crate::constants::*;
use crate::doc::{DocRef, Obj, Val};
use crate::processor::global::{num, text};
use crate::processor::npc::fields;
use crate::processor::rules;
use crate::processor::scope::INVADER;
use std::collections::{HashSet, VecDeque};

/// How long a core stands before its stronghold unfolds.
const DEPLOY_TIME: u64 = 5000;

fn is_core(o: &Obj) -> bool {
    is_type(o, "invaderCore")
}

fn is_fallen_core(o: &Obj) -> bool {
    is_type(o, "ruin") && o.get("structure").and_then(Val::as_obj).is_some_and(is_core)
}

/// Every sector without a core, or the ruin of one, gets a new one in one of the eight rooms around
/// its middle.
pub fn generate(job: &mut Job) {
    let names = job.normal_rooms();
    let mut guarded = HashSet::new();
    for name in &names {
        let Some((x, y)) = room_name_to_xy(name) else { continue };
        if job.world.rooms.get(name).is_some_and(|r| r.objects.iter().any(|o| is_core(&o.obj) || is_fallen_core(&o.obj))) {
            guarded.insert(Sector::of(x, y));
        }
    }
    for name in &names {
        let Some((x, y)) = room_name_to_xy(name) else { continue };
        if room_number(x) % 10 != 5 || room_number(y) % 10 != 5 || guarded.contains(&Sector::of(x, y)) {
            continue;
        }
        let around = (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (x + dx, y + dy)));
        let around = around.filter(|at| *at != (x, y) && is_center(at.0, at.1));
        let mut free: Vec<String> = Vec::new();
        for (x, y) in around {
            let room = get_room_name_from_xy(x, y);
            if names.contains(&room) && is_free(&job.docs(&room)) {
                free.push(room);
            }
        }
        if let Some(room) = job.pick(&free) {
            // Nothing fits in some rooms, and then the sector goes without until the next time.
            let _ = place(job, room, &Wanted { deploy_in: DEPLOY_TIME, ..Default::default() });
        }
    }
}

fn is_free(docs: &[DocRef]) -> bool {
    let Some(controller) = docs.iter().find(|o| is_type(&o.obj, "controller")) else { return true };
    let claims = |o: &DocRef| {
        let body = o.get("body").and_then(Val::as_arr).unwrap_or(&[]);
        is_type(&o.obj, "creep") && body.iter().any(|p| p.as_obj().is_some_and(|p| is_type(p, "claim")))
    };
    !is_taken(&controller.obj) && !docs.iter().any(claims)
}

fn shield(ends: u64) -> Val {
    Val::Arr(vec![Val::Obj(fields(&[
        ("effect", Val::Num(EFFECT_INVULNERABILITY)),
        ("power", Val::Num(EFFECT_INVULNERABILITY)),
        ("endTime", Val::Num(ends as f64)),
        ("duration", Val::Num(DEPLOY_TIME as f64)),
    ]))])
}

/// Which stronghold is wanted; what is left out is thrown for.
#[derive(Default, Clone, Copy)]
pub struct Wanted<'a> {
    pub template: Option<&'a str>,
    pub x: Option<i32>,
    pub y: Option<i32>,
    /// Whose it is, or the Invader's.
    pub user: Option<&'a str>,
    pub deploy_in: u64,
}

/// Puts a core and the ramparts that show its plan in the room. The official server returns without a stronghold when
/// template, x and y are all given; here it comes at that place, as its own help says, or is refused.
pub fn place(job: &mut Job, room: &str, wanted: &Wanted) -> Result<(), String> {
    let (only, deploy_in, user) = (wanted.template, wanted.deploy_in, wanted.user.unwrap_or(INVADER));
    let terrain = job.world.terrain.get(room).cloned().ok_or("invalid room")?;
    if only.is_some_and(|name| rules::stronghold(name).is_none()) {
        return Err("invalid template".into());
    }
    let docs = job.docs(room);
    let is_occupied = |o: &DocRef| {
        let holder = o.get("reservation").and_then(Val::as_obj).map(|r| text(r, "user"));
        !text(&o.obj, "user").is_empty() || holder.is_some_and(|holder| holder != user)
    };
    if docs.iter().any(|o| is_type(&o.obj, "controller") && is_occupied(o)) {
        return Err("room occupied".into());
    }
    let mut is_blocked: Vec<bool> = (0..2500).map(|i| terrain.at(i % 50, i / 50) & 1 != 0).collect();
    for o in &docs {
        let kind = text(&o.obj, "type");
        let at = num(&o.obj, "y") as usize * 50 + num(&o.obj, "x") as usize;
        if (kind == "rampart" || is_obstacle_type(kind)) && at < 2500 {
            is_blocked[at] = true;
        }
    }
    let is_wanted = |at: &(i32, i32)| wanted.x.is_none_or(|x| x == at.0) && wanted.y.is_none_or(|y| y == at.1);
    let mut plans = Vec::new();
    for name in rules::stronghold_names().into_iter().filter(|name| only.is_none_or(|only| only == *name)) {
        let Some(plan) = rules::stronghold(name) else { continue };
        let fits = |at: &(i32, i32)| {
            plan.structures.iter().all(|p| !is_blocked[((at.1 + p.dy) * 50 + at.0 + p.dx) as usize])
        };
        let spots: Vec<(i32, i32)> = (4..45).flat_map(|x| (4..45).map(move |y| (x, y))).filter(is_wanted).filter(fits).collect();
        if !spots.is_empty() {
            plans.push((name, plan, spots));
        }
    }
    let (name, plan, spots) = job.pick(&plans).ok_or("No spots")?;
    let (x, y) = job.pick(spots).copied().ok_or("No spots")?;
    let deposit_type = job.pick(&rules::deposit_types()).copied().unwrap_or("");
    let deploy_time = job.tick + deploy_in;
    let id = Val::str(format!("{room}_{}", job.tick));
    for part in &plan.structures {
        let mut o = fields(&[
            ("type", Val::str(part.kind)),
            ("x", Val::Num((x + part.dx) as f64)),
            ("y", Val::Num((y + part.dy) as f64)),
            ("user", Val::str(user)),
            ("strongholdId", id.clone()),
        ]);
        let more = match part.kind {
            "invaderCore" => fields(&[
                ("level", Val::Num(plan.level as f64)),
                ("strongholdBehavior", Val::str(plan.behavior)),
                ("templateName", Val::str(*name)),
                ("hits", Val::Num(INVADER_CORE_HITS)),
                ("hitsMax", Val::Num(INVADER_CORE_HITS)),
                ("nextExpandTime", Val::Num((deploy_time + INVADER_CORE_EXPAND_TIME[plan.level]) as f64)),
                ("depositType", Val::str(deposit_type)),
                ("deployTime", Val::Num(deploy_time as f64)),
                ("effects", shield(deploy_time)),
            ]),
            "rampart" => fields(&[
                ("hits", Val::Num(1.0)),
                ("hitsMax", Val::Num(1.0)),
                ("isPublic", Val::Bool(true)),
                ("nextDecayTime", Val::Num(deploy_time as f64)),
            ]),
            _ => continue,
        };
        more.entries.iter().for_each(|(key, value)| o.set(key.clone(), value.clone()));
        job.add(room, o);
    }
    if let Some(controller) = docs.iter().find(|o| is_type(&o.obj, "controller")) {
        job.change(room, controller, |o| {
            o.set(atom!("user"), Val::str(user));
            o.set(atom!("level"), Val::Num(8.0));
            o.set(atom!("progress"), Val::Num(0.0));
            o.set(atom!("downgradeTime"), Val::Num(deploy_time as f64));
            o.set(atom!("effects"), shield(deploy_time));
        });
    }
    Ok(())
}

/// Lets the stronghold in this room spread now, whatever the time, and tells whether it did.
pub fn expand_now(job: &mut Job, room: &str) -> bool {
    let docs = job.docs(room);
    docs.iter().find(|o| is_core(&o.obj) && num(&o.obj, "level") > 0.0).is_some_and(|core| expand_core(job, room, core))
}

fn expand_core(job: &mut Job, room: &str, core: &DocRef) -> bool {
    if is_sheltered(job, room) {
        return false;
    }
    let next = job.tick + INVADER_CORE_EXPAND_TIME[(num(&core.obj, "level") as usize).min(5)];
    job.change(room, core, |o| o.set(atom!("nextExpandTime"), Val::Num(next as f64)));
    spread(job, room, core)
}

/// Every stronghold whose time has come puts a small core in the nearest room that is still free.
pub fn expand(job: &mut Job) {
    for name in job.normal_rooms() {
        let Some(room) = job.world.rooms.get(&name).cloned() else { continue };
        for core in room.objects.iter().filter(|o| is_core(&o.obj)) {
            let is_unfolded = num(&core.obj, "level") > 0.0 && num(&core.obj, "deployTime") == 0.0;
            if is_unfolded && num(&core.obj, "nextExpandTime") < job.tick as f64 {
                expand_core(job, &name, core);
            }
        }
    }
}

/// Novice and respawn areas are left alone while they last.
fn is_sheltered(job: &Job, room: &str) -> bool {
    let (meta, now) = (&job.world.meta, job.world.policy.vclock.now_ms());
    let lasts = |until: Option<u64>| until.is_some_and(|until| until > now);
    meta.index_of(room).is_none_or(|i| lasts(meta.novice[i]) || lasts(meta.respawn_area[i]))
}

fn spread(job: &mut Job, from: &str, core: &DocRef) -> bool {
    let names: HashSet<String> = job.normal_rooms().into_iter().collect();
    let mut seen = HashSet::from([from.to_string()]);
    let mut open = VecDeque::from([from.to_string()]);
    while let Some(room) = open.pop_front() {
        let Some((x, y)) = room_name_to_xy(&room) else { continue };
        let Some(exits) = job.world.terrain.get(&room).map(|t| t.exit_counts) else { continue };
        let mut sides = [(0, -1, exits[0]), (1, 0, exits[1]), (0, 1, exits[2]), (-1, 0, exits[3])];
        job.shuffle(&mut sides);
        for (dx, dy, _) in sides.into_iter().filter(|(.., exits)| *exits > 0) {
            let (nx, ny) = (x + dx, y + dy);
            let next = get_room_name_from_xy(nx, ny);
            let is_highway = room_number(nx) % 10 == 0 || room_number(ny) % 10 == 0;
            if is_highway || !names.contains(&next) || is_sheltered(job, &next) {
                continue;
            }
            let docs = job.docs(&next);
            let has_core = docs.iter().any(|o| is_core(&o.obj));
            match docs.iter().find(|o| is_type(&o.obj, "controller")) {
                Some(controller) if !has_core => {
                    if text(&controller.obj, "user").is_empty() {
                        return settle(job, &next, &docs, controller, core);
                    }
                }
                _ => {
                    if seen.insert(next.clone()) {
                        open.push_back(next);
                    }
                }
            }
        }
    }
    false
}

/// Puts a small core within five tiles of the controller, with nothing around it.
fn settle(job: &mut Job, room: &str, docs: &[DocRef], controller: &DocRef, parent: &DocRef) -> bool {
    let Some(terrain) = job.world.terrain.get(room).cloned() else { return false };
    let (cx, cy) = (num(&controller.obj, "x") as i32, num(&controller.obj, "y") as i32);
    let is_open = |x: i32, y: i32| {
        let is_ground = (-1..=1).all(|dx| (-1..=1).all(|dy| terrain.at((x + dx) as usize, (y + dy) as usize) & 1 == 0));
        let blocks = |o: &DocRef| {
            let kind = text(&o.obj, "type");
            chebyshev_dist(num(&o.obj, "x") as i32, num(&o.obj, "y") as i32, x, y) <= 1
                && (matches!(kind, "rampart" | "portal") || is_obstacle_type(kind))
        };
        is_ground && !docs.iter().any(blocks)
    };
    let found = (0..500).find_map(|_| {
        let x = job.between((cx - 5).max(1), (cx + 5).min(48));
        let y = job.between((cy - 5).max(1), (cy + 5).min(48));
        is_open(x, y).then_some((x, y))
    });
    let Some((x, y)) = found else { return false };
    let mut o = fields(&[
        ("type", Val::str("invaderCore")),
        ("level", Val::Num(0.0)),
        ("x", Val::Num(x as f64)),
        ("y", Val::Num(y as f64)),
        ("user", Val::str(INVADER)),
        ("hits", Val::Num(INVADER_CORE_HITS)),
        ("hitsMax", Val::Num(INVADER_CORE_HITS)),
    ]);
    for key in [atom!("strongholdId"), atom!("effects")] {
        o.set(key.clone(), parent.get(key.as_str()).cloned().unwrap_or(Val::Null));
    }
    job.add(room, o);
    true
}

#[cfg(test)]
mod tests {
    use super::super::testing::{all, small_world, world};
    use super::*;
    use crate::runner::RunOutput;
    use crate::tick::TickEngine;
    use crate::world::World;

    fn run(world: &mut World, tick: u64, job: fn(&mut Job)) {
        let mut run = Job::new(world, "test", tick);
        job(&mut run);
        run.finish();
    }

    #[test]
    fn every_sector_gets_one_stronghold_beside_its_middle() {
        let mut world = world();
        run(&mut world, 300, generate);
        run(&mut world, 600, generate);
        let cores = all(&world, "invaderCore");
        assert_eq!(cores.len(), 4);
        for core in &cores {
            let (x, y) = room_name_to_xy(text(&core.obj, "room")).unwrap();
            let (x, y) = (room_number(x) % 10, room_number(y) % 10);
            assert!((4..=6).contains(&x) && (4..=6).contains(&y) && (x, y) != (5, 5));
            assert_eq!(num(&core.obj, "deployTime"), 5300.0);
        }
    }

    #[test]
    fn a_stronghold_comes_where_and_for_whom_it_is_asked() {
        let mut world = small_world(12);
        let mut run = Job::new(&mut world, "test", 100);
        let any = Wanted { template: Some("bunker1"), deploy_in: 5, ..Default::default() };
        let held = |run: &mut Job, room: &str| run.docs(room).iter().any(|o| is_type(&o.obj, "controller"));
        let room = run.normal_rooms().into_iter().find(|room| held(&mut run, room) && place(&mut run, room, &any).is_ok());
        let room = room.expect("a room with a controller that has space for it");
        run.finish();
        let core = &all(&world, "invaderCore")[0];
        let (x, y) = (num(&core.obj, "x") as i32, num(&core.obj, "y") as i32);

        // The same room as it was, now kept by the Invader.
        let mut world = small_world(12);
        let mut run = Job::new(&mut world, "test", 100);
        let docs = run.docs(&room);
        let controller = docs.iter().find(|o| is_type(&o.obj, "controller")).unwrap();
        run.change(&room, controller, |o| {
            o.set(atom!("reservation"), Val::Obj(fields(&[("user", Val::str(INVADER)), ("endTime", Val::Num(900.0))])));
        });
        let there = |user| Wanted { x: Some(x), y: Some(y), user, ..any };
        assert_eq!(place(&mut run, &room, &there(Some("me"))), Err("room occupied".into()));
        assert_eq!(place(&mut run, &room, &Wanted { x: Some(0), ..any }), Err("No spots".into()));
        assert_eq!(place(&mut run, &room, &there(None)), Ok(()));
        run.finish();
        let core = &all(&world, "invaderCore")[0];
        assert_eq!((num(&core.obj, "x") as i32, num(&core.obj, "y") as i32), (x, y));
        assert_eq!((text(&core.obj, "user"), text(&core.obj, "templateName")), (INVADER, "bunker1"));
        assert_eq!(num(&core.obj, "deployTime"), 105.0);

        let mut other = small_world(12);
        let mut run = Job::new(&mut other, "test", 100);
        assert_eq!(place(&mut run, &room, &there(Some("me"))), Ok(()));
        run.finish();
        for kind in ["invaderCore", "rampart", "controller"] {
            let there = all(&other, kind).into_iter().filter(|o| text(&o.obj, "room") == room).collect::<Vec<_>>();
            assert!(!there.is_empty() && there.iter().all(|o| text(&o.obj, "user") == "me"), "{kind}");
        }

        let mut run = Job::new(&mut world, "test", 200);
        assert!(expand_now(&mut run, &room));
        run.finish();
        let cores = all(&world, "invaderCore");
        assert_eq!(cores.len(), 2);
        let parent = cores.iter().find(|c| num(&c.obj, "level") > 0.0).unwrap();
        assert_eq!(num(&parent.obj, "nextExpandTime"), (200 + INVADER_CORE_EXPAND_TIME[1]) as f64);
        let i = world.meta.index_of(&room).unwrap();
        world.meta.novice[i] = Some(u64::MAX);
        let mut run = Job::new(&mut world, "test", 300);
        assert!(!expand_now(&mut run, &room));
        run.finish();
        assert_eq!(all(&world, "invaderCore").len(), 2);
    }

    /// The jobs and the rooms together: a stronghold comes, unfolds, spreads and is gone in the end.
    #[test]
    fn a_stronghold_lives_its_whole_life() {
        let mut world = small_world(12);
        let (mut seen, mut awake) = (0, 0);
        let mut engine = TickEngine::new(1, None);
        let mut until = |world: &mut World, tick: u64| {
            while world.game_time() < tick {
                let summary = engine.step(world, Vec::new(), |_, job| RunOutput { user_id: job.user_id.clone(), ..Default::default() });
                assert!(summary.crashed_rooms.is_empty(), "{:?}", summary.crashed_rooms);
                let now = world.game_time();
                if now % 97 == 0 {
                    let ran = || world.rooms.values().filter(|r| r.last_active > 0);
                    seen += ran().count();
                    awake += ran().filter(|r| r.due(now) <= now).count();
                }
            }
        };
        until(&mut world, 300);
        let first = all(&world, "invaderCore");
        assert_eq!(first.len(), 4);
        assert!(all(&world, "rampart").iter().all(|r| num(&r.obj, "hits") == 1.0));
        until(&mut world, 5299);
        assert!(all(&world, "container").is_empty());
        until(&mut world, 5301);
        assert!(!all(&world, "container").is_empty() && !all(&world, "tower").is_empty());
        until(&mut world, 11_000);
        let cores = all(&world, "invaderCore");
        assert!(cores.len() > 4, "no stronghold spread");
        let reserved = all(&world, "controller").into_iter().filter(|c| {
            c.get("reservation").and_then(Val::as_obj).is_some_and(|r| text(r, "user") == INVADER)
        });
        assert!(reserved.count() > 0, "no small core holds its room");
        let ids: HashSet<&str> = first.iter().map(|c| c.id().unwrap()).collect();
        until(&mut world, 88_500);
        assert!(all(&world, "invaderCore").iter().all(|c| !ids.contains(c.id().unwrap())), "a stronghold never ends");
        assert!(awake * 2 < seen, "{awake} of {seen} rooms awake: they should sleep between two reservations");
    }
}
