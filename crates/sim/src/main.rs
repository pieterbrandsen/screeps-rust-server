use engine::doc::{Obj, Val};
use engine::hooks::ProcessorHooks;
use engine::intents::{RoomIntents, UserRoomIntents};
use engine::loki::{self, ImportOpts};
use engine::persist;
use engine::policy::Profile;
use engine::processor::{self, TickCtx};
use engine::world::{AccessSnapshot, RoomIdx, UserIdx, World};
use std::env;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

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

fn run_ab(label: &str, target: &str, room_names: &[&str], ticks: u64, with_moves: bool, headless: bool) -> f64 {
    let mut w = load_world(target);
    let rooms: Vec<RoomIdx> = if room_names.is_empty() {
        (0..w.rooms.len() as RoomIdx).collect()
    } else {
        room_names.iter().map(|n| find_room(&w, n)).collect()
    };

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
    let mut proc_dur = Duration::ZERO;
    let mut inst_dur = Duration::ZERO;
    let t0 = Instant::now();
    for i in 0..ticks {
        let t = start_time + i;
        let access = Arc::clone(&w.access);
        let tp = Instant::now();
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
        proc_dur += tp.elapsed();
        let ti = Instant::now();
        processor::install(&mut w, results);
        inst_dur += ti.elapsed();
    }
    let dt = t0.elapsed();
    let us = dt.as_secs_f64() * 1e6 / ticks as f64;
    let us_p = proc_dur.as_secs_f64() * 1e6 / ticks as f64;
    let us_i = inst_dur.as_secs_f64() * 1e6 / ticks as f64;
    let tag = if headless { "headless" } else { "baseline" };
    println!(
        "  [{tag}] {label:<28} | {:>6.1} us/t (proc {:>6.1} + inst {:>5.1}) | {:>7.0} t/s | {:>5.2}s/11.5k",
        us,
        us_p,
        us_i,
        ticks as f64 / dt.as_secs_f64(),
        11_500.0 * us / 1e6
    );
    us
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let target = args.get(1).map(String::as_str).unwrap_or("/real");
    let ticks: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(500);

    let cases: Vec<(&str, &[&str], bool, u64)> = vec![
        ("W7N3 home (119c, idle)", &["W7N3"], false, ticks),
        ("W7N3 home (119c, +move)", &["W7N3"], true, ticks),
        ("5 active rooms (149c, idle)", &["W7N3", "W7N4", "W6N3", "W8N4", "W8N3"], false, ticks),
        ("5 active rooms (149c, +move)", &["W7N3", "W7N4", "W6N3", "W8N4", "W8N3"], true, ticks),
        ("ALL 121 rooms", &[], false, (ticks / 2).max(100)),
    ];

    println!("=== EXACT A/B: process_room (baseline) vs process_room_headless (fresh world.bin per arm) ===");
    for (label, rooms, mv, n) in cases {
        let base = run_ab(label, target, rooms, n, mv, false);
        let head = run_ab(label, target, rooms, n, mv, true);
        let speedup = base / head;
        let saved_pct = (1.0 - head / base) * 100.0;
        println!("    -> speedup: {speedup:.2}x ({saved_pct:.1}% faster)\n");
    }
}
