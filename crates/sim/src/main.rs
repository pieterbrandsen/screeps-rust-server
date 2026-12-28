mod fast;

use engine::doc::{Obj, Val};
use engine::hooks::ProcessorHooks;
use engine::intents::{RoomIntents, UserRoomIntents};
use engine::loki::{self, ImportOpts};
use engine::persist;
use engine::policy::Profile;
use engine::processor::{self, TickCtx};
use engine::world::{AccessSnapshot, RoomIdx, UserIdx, World};
use fast::{FastWorld, Scratch};
use std::env;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

fn make_ctx<'w>(w: &'w World, time: u64, access: &'w AccessSnapshot, hooks: &'w ProcessorHooks) -> TickCtx<'w> {
    TickCtx {
        time,
        vnow: w.clock.at(time),
        seed: w.seed,
        compat: &w.compat,
        config: &w.config,
        meta: &w.meta,
        terrain: &w.terrain,
        access,
        users: &w.users,
        user_ids: &w.user_ids,
        hooks,
        order_override: None,
    }
}

fn find_room(w: &World, name: &str) -> RoomIdx {
    w.meta
        .rooms
        .iter()
        .position(|r| &*r.name == name)
        .unwrap_or_else(|| panic!("room {name} not found")) as RoomIdx
}

fn load_world(path_str: &str) -> World {
    let p = Path::new(path_str);
    let opts = ImportOpts {
        seed: 0x1234_5678,
        profile: Profile::Private,
        now_ms: 1_700_000_000_000,
        nominal_tick_ms: 1000,
    };
    if p.is_dir() {
        persist::load(p, &opts)
            .expect("no world.bin in dir")
            .expect("persist::load failed")
            .0
    } else {
        let text = fs::read_to_string(p).unwrap_or_else(|e| panic!("cannot read {path_str}: {e}"));
        loki::import(&text, &opts).expect("loki import failed").0
    }
}

fn run_engine(target: &str, room_names: &[&str], ticks: u64, with_moves: bool, headless: bool) -> f64 {
    let mut w = load_world(target);
    let rooms: Vec<RoomIdx> = room_names.iter().map(|n| find_room(&w, n)).collect();
    let (user_idx, user_id_str) = w
        .users
        .iter()
        .enumerate()
        .find(|(_, u)| u.doc.get(engine::atom!("username")).and_then(Val::as_str) == Some("W7N3"))
        .map(|(i, u)| (i as UserIdx, u.doc.get(engine::atom!("_id")).and_then(Val::as_str).unwrap_or("").to_string()))
        .unwrap_or((0, String::new()));

    let mut room_creeps: Vec<(RoomIdx, Vec<String>)> = Vec::new();
    for &ri in &rooms {
        let mut ids = Vec::new();
        if with_moves {
            for o in w.rooms[ri as usize].objects.iter() {
                if o.obj.get(engine::atom!("type")).and_then(Val::as_str) == Some("creep")
                    && o.obj.get(engine::atom!("user")).and_then(Val::as_str) == Some(&user_id_str)
                {
                    if let Some(s) = o.obj.get(engine::atom!("_id")).and_then(Val::as_str) {
                        ids.push(s.to_string());
                    }
                }
            }
        }
        room_creeps.push((ri, ids));
    }

    let hooks = ProcessorHooks::default();
    let start_time = w.clock.base_tick;
    let t0 = Instant::now();
    for i in 0..ticks {
        let t = start_time + i;
        let access = Arc::clone(&w.access);
        let results = {
            let ctx = make_ctx(&w, t, &access, &hooks);
            room_creeps
                .iter()
                .map(|(ri, ids)| {
                    let intents = if ids.is_empty() {
                        RoomIntents { users: Vec::new() }
                    } else {
                        let mut objects = Vec::with_capacity(ids.len());
                        for (k, id) in ids.iter().enumerate() {
                            let dir = ((i as usize + k) % 8) as f64 + 1.0;
                            let mut inner = Obj::new();
                            inner.set(engine::atom!("direction"), Val::Num(dir));
                            let mut mv = Obj::new();
                            mv.set(engine::atom!("move"), Val::Obj(inner));
                            objects.push((id.clone().into_boxed_str(), mv));
                        }
                        RoomIntents {
                            users: vec![UserRoomIntents { user: user_idx, objects, manual: Vec::new() }],
                        }
                    };
                    let prev = Arc::clone(&w.rooms[*ri as usize]);
                    if headless {
                        processor::process_room_headless(&ctx, *ri, &prev, intents)
                    } else {
                        processor::process_room(&ctx, *ri, &prev, intents)
                    }
                })
                .collect::<Vec<_>>()
        };
        processor::install(&mut w, results);
    }
    let dt = t0.elapsed();
    dt.as_secs_f64() * 1e6 / ticks as f64
}

fn run_fast(base: &FastWorld, ticks: u64, with_moves: bool) -> (f64, u64, u64, u64) {
    let mut fw = base.clone();
    let mut sc = Scratch::default();
    fw.prepare_scratch(&mut sc);
    let t0 = Instant::now();
    for _ in 0..ticks {
        fw.step(&mut sc, with_moves);
    }
    let dt = t0.elapsed();
    (dt.as_secs_f64() * 1e6 / ticks as f64, fw.total_moves, fw.total_decay, fw.total_bounces)
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let target = args.get(1).map(String::as_str).unwrap_or("/real");
    let engine_ticks: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(500);
    let fast_ticks: u64 = 11_500;
    let active: &[&str] = &["W7N3", "W7N4", "W6N3", "W8N4", "W8N3"];

    let world = load_world(target);
    let user_id = world
        .users
        .iter()
        .find(|u| u.doc.get(engine::atom!("username")).and_then(Val::as_str) == Some("W7N3"))
        .and_then(|u| u.doc.get(engine::atom!("_id")).and_then(Val::as_str))
        .unwrap_or("")
        .to_string();
    let fast_home = FastWorld::from_world(&world, &["W7N3"], &user_id);
    let fast_active = FastWorld::from_world(&world, active, &user_id);

    println!(
        "Loaded real W7N3 world: home={}c/{}s/{}p, 5-active={}c/{}s/{}p\n",
        fast_home.creeps.len(), fast_home.sources.len(), fast_home.piles.len(),
        fast_active.creeps.len(), fast_active.sources.len(), fast_active.piles.len()
    );

    println!("=== HEAD-TO-HEAD: crates/engine (live::O) vs FastWorld (typed structs + all 8 opts) ===");
    for (label, rooms, fw, mv) in [
        ("W7N3 home (119c, idle)", &["W7N3"][..], &fast_home, false),
        ("W7N3 home (119c, +move)", &["W7N3"][..], &fast_home, true),
        ("5 active rooms (149c, idle)", active, &fast_active, false),
        ("5 active rooms (149c, +move)", active, &fast_active, true),
    ] {
        let eng_us = run_engine(target, rooms, engine_ticks, mv, true);
        let (fast_us, moves, decay, bounces) = run_fast(fw, fast_ticks, mv);
        println!(
            "  {label:<28} | engine={:>7.1} us/t ({:>5.2}s/11.5k) | FAST={:>5.2} us/t ({:>5.3}s/11.5k) | {:>5.1}x FASTER | moves={moves} dec={decay} bnc={bounces}",
            eng_us,
            11_500.0 * eng_us / 1e6,
            fast_us,
            11_500.0 * fast_us / 1e6,
            eng_us / fast_us
        );
    }

    // Parallel FastWorld across 16 threads
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(16);
    let runs_per_thread = 100usize;
    let t0 = Instant::now();
    let mut total_moves = 0u64;
    let handles: Vec<_> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads)
            .map(|_| {
                let fw_ref = &fast_active;
                s.spawn(move || {
                    let mut m = 0u64;
                    let mut sc = Scratch::default();
                    for _ in 0..runs_per_thread {
                        let mut fw = fw_ref.clone();
                        fw.prepare_scratch(&mut sc);
                        for _ in 0..fast_ticks {
                            fw.step(&mut sc, true);
                        }
                        m += fw.total_moves;
                    }
                    m
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for m in handles {
        total_moves += m;
    }
    let wall = t0.elapsed().as_secs_f64();
    let total_runs = (threads * runs_per_thread) as f64;
    let total_ticks = total_runs * fast_ticks as f64;
    println!("\n=== PARALLEL FastWorld ({threads} threads x {runs_per_thread} FULL 11,500t runs = {total_runs:.0} real 5-room 149c runs) ===");
    println!(
        "  {total_ticks:.0} ticks in {wall:.2}s -> {:.0} agg ticks/s -> {:.0} FULL 11.5k runs/s ({:.4}s/run effective) | checksum moves={total_moves}",
        total_ticks / wall,
        total_runs / wall,
        wall / total_runs
    );
}
