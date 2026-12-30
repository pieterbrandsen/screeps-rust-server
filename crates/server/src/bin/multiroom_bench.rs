//! Apples-to-apples benchmark of `overtick`'s `MultiRoomBot` logic running on `krebs-rs`.

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use engine::atom;
use engine::doc::{Doc, Id, Obj, Val};
use engine::intents::{TypedIntent, UserIntents};
use engine::mapgen::{generate_world, MapGenOptions};
use engine::policy::Policy;
use engine::runner::RunOutput;
use engine::tick::{spawn_snapshot_drop_thread, TickEngine};
use engine::world::{RoomSnapshot, UserState, World};
use modlist::builtins::{HistoryConfig, HistoryMod, HistoryStore};
use pathfinder::{Goal, MapPos, PathFinder, PfTerrain, RoomCbResult, SearchOptions, WorldPos};
use runtime::IntentEmitter;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

struct BotState {
    delivering: HashMap<Id, bool>,
    pf: PathFinder,
    spawn_seq: u32,
}

fn step_dir(
    pf: &mut PathFinder,
    terrain: &PfTerrain,
    rname: &str,
    fx: i32,
    fy: i32,
    tx: i32,
    ty: i32,
    range: u32,
) -> u8 {
    let Ok(mp) = pathfinder::parse_room_name(rname) else {
        return 0;
    };
    let origin = WorldPos::new(mp.xx as u32 * 50 + fx as u32, mp.yy as u32 * 50 + fy as u32);
    let goal = Goal {
        pos: WorldPos::new(mp.xx as u32 * 50 + tx as u32, mp.yy as u32 * 50 + ty as u32),
        range,
    };
    let opts = SearchOptions {
        plain_cost: 2,
        swamp_cost: 10,
        heuristic_weight: 1.2,
        max_ops: 2000,
        max_cost: u32::MAX,
        max_rooms: 1,
        flee: false,
    };
    let mut none_cb: Option<&mut fn(MapPos) -> Result<RoomCbResult, String>> = None;
    let Ok(res) = pf.search(terrain, origin, &[goal], opts, none_cb.take(), || false) else {
        return 0;
    };
    let Some(first) = res.path.first() else {
        return 0;
    };
    let dx = (first.xx as i32) - (origin.xx as i32);
    let dy = (first.yy as i32) - (origin.yy as i32);
    match (dx.signum(), dy.signum()) {
        (0, -1) => 1, (1, -1) => 2, (1, 0) => 3, (1, 1) => 4,
        (0, 1) => 5, (-1, 1) => 6, (-1, 0) => 7, (-1, -1) => 8, _ => 0,
    }
}

/// What a run keeps besides the game itself.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Nothing, so eligible rooms take the fast path.
    Fast,
    /// Nothing, with every room on the normal path.
    Normal,
    /// What `krebs serve` keeps: a published view and the room history.
    Served,
}

fn run_bench(rooms_n: usize, ticks: u64, mode: Mode) {
    let side = ((rooms_n as f64).sqrt().ceil() as u32).max(1);
    let mut world = World::new(Policy::new(1, engine::policy::Compat::Private));
    let all_rooms = generate_world(
        &mut world,
        &MapGenOptions {
            width: side,
            height: side,
            seed: 1,
            portals: false,
            threads: util::sys::physical_cores(),
        },
    )
    .expect("mapgen");
    let chosen: Vec<String> = all_rooms.into_iter().take(rooms_n).collect();
    let mut user = UserState::new("u1".into(), "multi".into(), 300, world.policy.vclock.now_ms());
    Arc::make_mut(&mut user.code_modules).insert("main".into(), "// multiroom".into());
    world.users.insert("u1".into(), user);

    for rname in &chosen {
        let prev = world.rooms.get(rname).unwrap().clone();
        let mut docs = prev.objects.clone();
        let mut cpos = (25.0, 25.0);
        for d in &mut docs {
            if d.get("type").and_then(Val::as_str) == Some("controller") {
                let mut o = d.obj.clone();
                o.set(atom!("user"), Val::str("u1"));
                o.set(atom!("level"), Val::Num(1.0));
                o.set(atom!("progress"), Val::Num(0.0));
                o.set(atom!("downgradeTime"), Val::Num(20_000.0));
                cpos = (
                    o.get("x").and_then(Val::as_f64).unwrap_or(25.0),
                    o.get("y").and_then(Val::as_f64).unwrap_or(25.0),
                );
                *d = Doc::new(d.seq, o);
            }
        }
        let sid = world.ids.next_id();
        let mut sp = Obj::new();
        sp.set(atom!("_id"), Val::str(sid.as_str()));
        sp.set(atom!("type"), Val::str("spawn"));
        sp.set(atom!("name"), Val::str(format!("Sp_{rname}")));
        sp.set(atom!("user"), Val::str("u1"));
        sp.set(atom!("room"), Val::str(rname.as_str()));
        sp.set(atom!("x"), Val::Num((cpos.0 - 1.0).max(2.0)));
        sp.set(atom!("y"), Val::Num(cpos.1));
        sp.set(atom!("hits"), Val::Num(5000.0));
        sp.set(atom!("hitsMax"), Val::Num(5000.0));
        let mut st = Obj::new();
        st.set(atom!("energy"), Val::Num(300.0));
        sp.set(atom!("store"), Val::Obj(st));
        let mut cap = Obj::new();
        cap.set(atom!("energy"), Val::Num(300.0));
        sp.set(atom!("storeCapacityResource"), Val::Obj(cap));
        docs.push(Doc::new(world.ids.next_seq(), sp));
        world.index.object_room.insert(sid.to_string(), rname.clone());
        world.index.presence.entry("u1".into()).or_default().insert(rname.clone());
        world.rooms.insert(rname.clone(), Arc::new(RoomSnapshot::new(rname.clone(), docs)));
    }

    let pf_terrain = world.terrain.to_pf_terrain();
    let mut engine = TickEngine::new(util::sys::physical_cores(), None);
    // Without a thread to free old views none is published, but the fast path stays off.
    engine.publish_view = mode != Mode::Fast;
    if mode == Mode::Served {
        let (drop_tx, _) = spawn_snapshot_drop_thread();
        engine = TickEngine::new(util::sys::physical_cores(), Some(drop_tx));
        let store = Arc::new(HistoryStore::new(HistoryConfig::default()));
        modlist::Mod::register(&HistoryMod { store }, &mut engine.engine_hooks, &mut engine.processor_hooks);
    }
    let bot = Mutex::new(BotState {
        delivering: HashMap::new(),
        pf: PathFinder::new(),
        spawn_seq: 0,
    });
    let energy_atom = atom!("energy");

    let mut phases = [0u64; 6];
    let t0 = Instant::now();
    for _ in 0..ticks {
        let summary = engine.step(&mut world, Vec::new(), |w, job| {
            let mut bs = bot.lock().unwrap();
            let mut intents = UserIntents::new();
            for rname in &chosen {
                if let Some(hot) = w.hot_rooms.get(rname) {
                    let src = if !hot.sources.is_empty() {
                        Some((hot.sources.ids[0], hot.sources.x[0] as i32, hot.sources.y[0] as i32))
                    } else {
                        None
                    };
                    let ctrl = hot.controller.as_ref().map(|c| (c.id, c.x as i32, c.y as i32));
                    let spawn = if !hot.spawns.is_empty() {
                        Some((
                            hot.spawns.ids[0],
                            hot.spawns.x[0] as i32,
                            hot.spawns.y[0] as i32,
                            hot.spawns.spawning[0],
                            hot.spawns.energy[0] as f64,
                        ))
                    } else {
                        None
                    };
                    if let Some((sid, _, _, busy, e)) = spawn {
                        if !busy && hot.creeps.len() < 2 && e >= 200.0 {
                            bs.spawn_seq += 1;
                            let name = format!("r{}_{}", rname, bs.spawn_seq);
                            let mut em = IntentEmitter::new(&mut intents);
                            em.create_creep(sid.as_str(), &name, &["work", "carry", "move"]);
                        }
                    }
                    for ci in 0..hot.creeps.len() {
                        if hot.creeps.spawning[ci] {
                            continue;
                        }
                        let cid = hot.creeps.ids[ci];
                        let cx = hot.creeps.x[ci] as i32;
                        let cy = hot.creeps.y[ci] as i32;
                        let e = hot.creeps.energy[ci] as f64;
                        let mode = bs.delivering.entry(cid).or_insert(false);
                        if *mode && e <= 0.0 {
                            *mode = false;
                        } else if !*mode && e >= 50.0 {
                            *mode = true;
                        }
                        let is_deliv = *mode;
                        if !is_deliv {
                            if let Some((sid, sx, sy)) = src {
                                if (cx - sx).abs().max((cy - sy).abs()) <= 1 {
                                    intents.typed.push(TypedIntent::Harvest { actor: cid, target: sid });
                                } else {
                                    let d = step_dir(&mut bs.pf, &pf_terrain, rname, cx, cy, sx, sy, 1);
                                    if d > 0 { intents.typed.push(TypedIntent::Move { actor: cid, direction: d }); }
                                }
                            }
                        } else if let Some((sid, sx, sy, _, _)) = spawn.filter(|s| s.4 < 300.0) {
                            if (cx - sx).abs().max((cy - sy).abs()) <= 1 {
                                intents.typed.push(TypedIntent::Transfer {
                                    actor: cid,
                                    target: sid,
                                    resource: energy_atom.clone(),
                                    amount: e,
                                });
                            } else {
                                let d = step_dir(&mut bs.pf, &pf_terrain, rname, cx, cy, sx, sy, 1);
                                if d > 0 { intents.typed.push(TypedIntent::Move { actor: cid, direction: d }); }
                            }
                        } else if let Some((cid2, tx, ty)) = ctrl {
                            if (cx - tx).abs().max((cy - ty).abs()) <= 3 {
                                intents.typed.push(TypedIntent::UpgradeController { actor: cid, target: cid2 });
                            } else {
                                let d = step_dir(&mut bs.pf, &pf_terrain, rname, cx, cy, tx, ty, 3);
                                if d > 0 { intents.typed.push(TypedIntent::Move { actor: cid, direction: d }); }
                            }
                        }
                    }
                    continue;
                }
                let Some(snap) = w.rooms.get(rname) else { continue };
                let mut src: Option<(Id, i32, i32)> = None;
                let mut ctrl: Option<(Id, i32, i32)> = None;
                let mut spawn: Option<(Id, i32, i32, bool, f64)> = None;
                let mut creeps = Vec::new();
                for d in &snap.objects {
                    match d.get("type").and_then(Val::as_str) {
                        Some("source") if src.is_none() => {
                            if let Some(id) = d.id().and_then(Id::try_from_str) {
                                src = Some((
                                    id,
                                    d.get("x").and_then(Val::as_f64).unwrap_or(0.0) as i32,
                                    d.get("y").and_then(Val::as_f64).unwrap_or(0.0) as i32,
                                ));
                            }
                        }
                        Some("controller") => {
                            if let Some(id) = d.id().and_then(Id::try_from_str) {
                                ctrl = Some((
                                    id,
                                    d.get("x").and_then(Val::as_f64).unwrap_or(0.0) as i32,
                                    d.get("y").and_then(Val::as_f64).unwrap_or(0.0) as i32,
                                ));
                            }
                        }
                        Some("spawn") => {
                            if let Some(id) = d.id().and_then(Id::try_from_str) {
                                let busy = matches!(d.get("spawning"), Some(Val::Obj(_)));
                                let e = d.get("store").and_then(Val::as_obj).and_then(|s| s.get("energy")).and_then(Val::as_f64).unwrap_or(0.0);
                                spawn = Some((
                                    id,
                                    d.get("x").and_then(Val::as_f64).unwrap_or(0.0) as i32,
                                    d.get("y").and_then(Val::as_f64).unwrap_or(0.0) as i32,
                                    busy,
                                    e,
                                ));
                            }
                        }
                        Some("creep") => creeps.push(d),
                        _ => {}
                    }
                }
                if let Some((sid, _, _, busy, e)) = spawn {
                    if !busy && creeps.len() < 2 && e >= 200.0 {
                        bs.spawn_seq += 1;
                        let name = format!("r{}_{}", rname, bs.spawn_seq);
                        let mut em = IntentEmitter::new(&mut intents);
                        em.create_creep(sid.as_str(), &name, &["work", "carry", "move"]);
                    }
                }
                for c in creeps {
                    if matches!(c.get("spawning"), Some(Val::Bool(true) | Val::Obj(_))) {
                        continue;
                    }
                    let Some(cid) = c.id().and_then(Id::try_from_str) else { continue };
                    let cx = c.get("x").and_then(Val::as_f64).unwrap_or(0.0) as i32;
                    let cy = c.get("y").and_then(Val::as_f64).unwrap_or(0.0) as i32;
                    let e = c.get("store").and_then(Val::as_obj).and_then(|s| s.get("energy")).and_then(Val::as_f64).unwrap_or(0.0);
                    let mode = bs.delivering.entry(cid).or_insert(false);
                    if *mode && e <= 0.0 {
                        *mode = false;
                    } else if !*mode && e >= 50.0 {
                        *mode = true;
                    }
                    let is_deliv = *mode;
                    if !is_deliv {
                        if let Some((sid, sx, sy)) = src {
                            if (cx - sx).abs().max((cy - sy).abs()) <= 1 {
                                intents.typed.push(TypedIntent::Harvest { actor: cid, target: sid });
                            } else {
                                let d = step_dir(&mut bs.pf, &pf_terrain, rname, cx, cy, sx, sy, 1);
                                if d > 0 { intents.typed.push(TypedIntent::Move { actor: cid, direction: d }); }
                            }
                        }
                    } else if let Some((sid, sx, sy, _, _)) = spawn.filter(|s| s.4 < 300.0) {
                        if (cx - sx).abs().max((cy - sy).abs()) <= 1 {
                            intents.typed.push(TypedIntent::Transfer {
                                actor: cid,
                                target: sid,
                                resource: energy_atom.clone(),
                                amount: e,
                            });
                        } else {
                            let d = step_dir(&mut bs.pf, &pf_terrain, rname, cx, cy, sx, sy, 1);
                            if d > 0 { intents.typed.push(TypedIntent::Move { actor: cid, direction: d }); }
                        }
                    } else if let Some((cid2, tx, ty)) = ctrl {
                        if (cx - tx).abs().max((cy - ty).abs()) <= 3 {
                            intents.typed.push(TypedIntent::UpgradeController { actor: cid, target: cid2 });
                        } else {
                            let d = step_dir(&mut bs.pf, &pf_terrain, rname, cx, cy, tx, ty, 3);
                            if d > 0 { intents.typed.push(TypedIntent::Move { actor: cid, direction: d }); }
                        }
                    }
                }
            }
            RunOutput {
                user_id: job.user_id.clone(),
                intents,
                runner_mode: "native:multiroom".into(),
                ..Default::default()
            }
        });
        let spent = [summary.p1_ns, summary.p2_ns, summary.p3_ns, summary.p4_ns, summary.p5_ns, summary.p6_ns];
        phases.iter_mut().zip(spent).for_each(|(sum, ns)| *sum += ns);
        if std::env::var_os("KREBS_BENCH_TRACE").is_some() {
            trace(&world, &chosen);
        }
    }
    let elapsed = t0.elapsed();
    world.flush_all_hot_rooms();
    let us_per_tick = elapsed.as_secs_f64() * 1_000_000.0 / ticks as f64;
    let tps = ticks as f64 / elapsed.as_secs_f64().max(1e-9);
    let mut total_creeps = 0usize;
    let mut max_rcl = 0u8;
    for rname in &chosen {
        if let Some(s) = world.rooms.get(rname) {
            max_rcl = max_rcl.max(s.controller_level);
            total_creeps += s.objects.iter().filter(|d| d.get("type").and_then(Val::as_str) == Some("creep")).count();
        }
    }
    let gcl = world.users.get("u1").map(|u| u.gcl).unwrap_or(0.0) as u64;
    println!(
        "mode={} rooms={rooms_n} ticks={ticks} elapsed={:.2}ms ({us_per_tick:.1} us/tick, {tps:.0} ticks/s) creeps={total_creeps} max_rcl={max_rcl} gcl={gcl} main thread us/tick P1..P6: {}",
        match mode {
            Mode::Fast => "fast",
            Mode::Normal => "normal",
            Mode::Served => "served",
        },
        elapsed.as_secs_f64() * 1000.0,
        phases.map(|ns| format!("{:.1}", ns as f64 / 1000.0 / ticks as f64)).join(" ")
    );
}

/// Prints where every creep is and what every room holds, to find the first tick two modes differ.
fn trace(world: &World, rooms: &[String]) {
    for name in rooms {
        let mut world_room = world.rooms[name].clone();
        if let Some(hot) = world.hot_rooms.get(name) {
            world_room = Arc::new(hot.clone().flush_to_snapshot(name));
        }
        for doc in &world_room.objects {
            let energy = doc.get("store").and_then(Val::as_obj).and_then(|s| s.get("energy")).or(doc.get("energy"));
            let shown = ["type", "x", "y", "fatigue", "progress", "name"].map(|k| doc.get(k).map(Val::to_json_string));
            println!("T {} {name} {shown:?} {:?}", world.game_time(), energy.map(Val::to_json_string));
        }
    }
}

fn main() {
    // Optionally one mode and one number of rooms: `multiroom_bench served 50 5000`.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let is_asked = |mode: &str| args.first().is_none_or(|asked| asked == mode);
    let rooms: Option<usize> = args.get(1).and_then(|n| n.parse().ok());
    let ticks: Option<u64> = args.get(2).and_then(|n| n.parse().ok());
    for (name, mode) in [("fast", Mode::Fast), ("normal", Mode::Normal), ("served", Mode::Served)] {
        for (n, default) in [(1, 1000), (4, 1000), (10, 1000), (50, 500)] {
            if is_asked(name) && rooms.is_none_or(|asked| asked == n) {
                run_bench(n, ticks.unwrap_or(default), mode);
            }
        }
    }
}
