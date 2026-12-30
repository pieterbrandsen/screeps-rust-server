//! Vanilla tick-barrier pipeline (P0–P7) with parallel P1/P3 and serial P2/P4/P5/P6.
//!
//! Zero V8 and zero networking dependencies; callers pass a runner closure for P1
//! and optionally a `snapshot-drop` sender so old `WorldView` snapshots drop off
//! the tick thread.

use crate::doc::{Doc, DocRef, Val};
use crate::hooks::{EngineHooks, ProcessorHooks};
use crate::processor::room_orders::PlayerOrders;
use crate::processor::room_tick::{process_room_m1, RoomIntents};
use crate::runner::{make, RunJob, RunOutput};
use crate::system::sanitize_intent;
use crate::world::{vision_owner, Command, RoomSnapshot, World, WorldView};
use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use util::pool::Pool;

#[derive(Clone, Debug, Default)]
pub struct TickSummary {
    pub game_time: u64,
    pub active_rooms: Vec<String>,
    pub crashed_rooms: Vec<(String, String)>,
    pub jobs_run: usize,
    pub paused: bool,
    pub p1_ns: u64,
    pub p2_ns: u64,
    pub p3_ns: u64,
    pub p4_ns: u64,
    pub p5_ns: u64,
    pub p6_ns: u64,
}

pub struct TickEngine {
    pub pool: Pool,
    pub processor_hooks: ProcessorHooks,
    pub engine_hooks: EngineHooks,
    pub paused: bool,
    pub tick_rate_ms: u64,
    pub drop_tx: Option<Sender<Arc<WorldView>>>,
}

impl TickEngine {
    pub fn new(threads: usize, drop_tx: Option<Sender<Arc<WorldView>>>) -> Self {
        Self {
            pool: Pool::new(threads.max(1)),
            processor_hooks: ProcessorHooks::default(),
            engine_hooks: EngineHooks::default(),
            paused: false,
            tick_rate_ms: 0,
            drop_tx,
        }
    }

    /// Executes one full barriered tick: P0 -> P1 -> P2 -> P3 -> P4 -> P5 -> P6.
    pub fn step<R>(
        &mut self,
        world: &mut World,
        commands: Vec<Command>,
        run_job: R,
    ) -> TickSummary
    where
        R: Fn(&World, &RunJob) -> RunOutput + Sync,
    {
        let game_time = world.game_time();

        // P0: Drain external commands.
        for cmd in commands {
            match cmd {
                Command::Pause => self.paused = true,
                Command::Resume => self.paused = false,
                Command::SetTickRateMs(ms) => self.tick_rate_ms = ms,
                Command::RunTicks(_) | Command::Save | Command::ResetUserRuntime(_) | Command::Custom { .. } => {}
            }
        }
        if self.paused {
            return TickSummary {
                game_time,
                active_rooms: Vec::new(),
                crashed_rooms: Vec::new(),
                jobs_run: 0,
                paused: true,
                ..Default::default()
            };
        }

        // P1: Parallel runner execution.
        let t_p1 = util::sys::thread_cpu_time_ns();
        let jobs = make::users_to_run(world);
        let jobs_run = jobs.len();
        let w_ref: &World = world;
        let outputs: Vec<RunOutput> = self
            .pool
            .map_dyn(jobs.len(), |i| run_job(w_ref, &jobs[i]));
        let p1_ns = util::sys::thread_cpu_time_ns().saturating_sub(t_p1);

        // P2: Serial save, billing, and intent routing.
        let t_p2 = util::sys::thread_cpu_time_ns();
        let mut room_intents: HashMap<String, RoomIntents> = HashMap::new();
        let mut room_orders: HashMap<String, Vec<(String, PlayerOrders)>> = HashMap::new();
        let custom_intents = HashMap::new();
        let mut global_intents: Vec<(String, crate::intents::UserIntents)> = Vec::new();
        for out in &outputs {
            make::save_run(world, out);
            if out.wall_reset || out.total_error {
                continue;
            }
            if !out.intents.global.is_empty() {
                global_intents.push((out.user_id.clone(), out.intents.clone()));
            }
            // Route object intents to their owning room.
            for (obj_id, obj_map) in &out.intents.objects {
                if let Some(room_name) = world.index.object_room.get(obj_id) {
                    let entry = room_intents
                        .entry(room_name.clone())
                        .or_default()
                        .entry(obj_id.clone())
                        .or_default();
                    for (k, v) in obj_map {
                        entry.insert(k.clone(), v.clone());
                    }
                    if let Some(ridx) = world.meta.index_of(room_name) {
                        world.active.insert(ridx);
                    }
                }
            }
            // Route room-level orders, each with the player who gave it.
            for (room_name, by_name) in &out.intents.rooms {
                if world.meta.index_of(room_name).is_none() {
                    continue;
                }
                let mut orders: PlayerOrders = by_name
                    .iter()
                    .map(|(name, list)| {
                        let clean = list.iter().map(|o| sanitize_intent(name, o, &custom_intents)).collect();
                        (name.clone(), clean)
                    })
                    .collect();
                world.flags.apply(&out.user_id, room_name, &orders);
                orders.retain(|name, _| name != "createFlag" && name != "removeFlag");
                // A room without objects can hold flags, but P3 has no snapshot of it to process.
                if orders.is_empty() || !world.rooms.contains_key(room_name) {
                    continue;
                }
                room_orders
                    .entry(room_name.clone())
                    .or_default()
                    .push((out.user_id.clone(), orders));
                if let Some(ridx) = world.meta.index_of(room_name) {
                    world.active.insert(ridx);
                }
            }
        }

        // Mark rooms with player presence as active (avoids O(total_rooms) scan every tick).
        for rooms_set in world.index.presence.values() {
            for name in rooms_set {
                if let Some(ridx) = world.meta.index_of(name) {
                    world.active.insert(ridx);
                }
            }
        }
        // Also ensure any room queued via `force_update` by P4/crons is marked active.
        while let Some(std::cmp::Reverse((t, rname))) = world.index.force_update.peek() {
            if *t > game_time {
                break;
            }
            let rname = rname.clone();
            world.index.force_update.pop();
            if let Some(ridx) = world.meta.index_of(&rname) {
                world.active.insert(ridx);
            }
        }

        // Collect sorted active room list.
        let mut active_rooms: Vec<String> = world
            .active
            .list
            .iter()
            .filter_map(|&idx| world.meta.names.get(idx).cloned())
            .collect();
        world.policy.order_rooms(&mut active_rooms);

        let p2_ns = util::sys::thread_cpu_time_ns().saturating_sub(t_p2);

        // P3: Parallel active room processing.
        let t_p3 = util::sys::thread_cpu_time_ns();
        let rooms_ref = &world.rooms;
        let terrain_ref = &world.terrain;
        let intents_ref = &room_intents;
        let hooks_ref = &self.processor_hooks;
        let orders_ref = &room_orders;
        let empty_intents = RoomIntents::new();

        let p3_results = self.pool.map_dyn(active_rooms.len(), |i| {
            let rname = &active_rooms[i];
            let snap = rooms_ref.get(rname).unwrap();
            let terrain = terrain_ref.get(rname).unwrap();
            let r_intents = intents_ref.get(rname).unwrap_or(&empty_intents);
            let mut gcl_delta: HashMap<String, f64> = HashMap::new();
            let res = process_room_m1(
                snap,
                terrain,
                r_intents,
                orders_ref.get(rname).map_or(&[], Vec::as_slice),
                &mut gcl_delta,
                game_time,
                hooks_ref,
            );
            (res, gcl_delta)
        });

        let p3_ns = util::sys::thread_cpu_time_ns().saturating_sub(t_p3);

        // P4: Serial install, Feistel ID & global `seq` assignment, and index deltas.
        let t_p4 = util::sys::thread_cpu_time_ns();
        let mut crashed_rooms = Vec::new();
        for (res, gcl_delta) in p3_results {
            if let Some(crash) = res.outcome.crash {
                crashed_rooms.push((crash.room, crash.message));
                continue;
            }
            for (owner, amt) in gcl_delta {
                if let Some(u) = world.users.get_mut(&owner) {
                    u.gcl += amt;
                }
            }
            if res.unchanged {
                continue;
            }
            let room_name = res.outcome.room;
            for rid in &res.outcome.removed_ids {
                world.index.object_room.remove(rid);
            }
            let mut docs: Vec<DocRef> = res.surviving_docs;
            let mut new_presence: Vec<(String, String)> = Vec::new();
            for mut ins in res.pending_inserts {
                let id = world.ids.next_id();
                let seq = world.ids.next_seq();
                ins.data.set(crate::atom!("_id"), Val::str(id.as_str()));
                if ins.data.get("room").is_none() {
                    ins.data.set(crate::atom!("room"), Val::str(room_name.as_str()));
                }
                if let Some(u) = vision_owner(&ins.data) {
                    new_presence.push((u.to_string(), room_name.clone()));
                }
                world
                    .index
                    .object_room
                    .insert(id.to_string(), room_name.clone());
                docs.push(Doc::new(seq, ins.data));
            }
            for (u, r) in new_presence {
                world.index.presence.entry(u).or_default().insert(r);
            }
            for d in &res.outcome.updated_docs {
                if d.get("type").and_then(Val::as_str) == Some("terminal")
                    && matches!(d.get("send"), Some(Val::Obj(_)))
                {
                    if let Some(id) = d.id() {
                        world.index.terminal_sends.push((room_name.clone(), id.to_string()));
                    }
                }
            }
            let mut snap = RoomSnapshot::new(room_name.clone(), docs);
            snap.last_active = game_time;
            world.rooms.insert(room_name, Arc::new(snap));
            world.access.dirty = true;
        }

        let p4_ns = util::sys::thread_cpu_time_ns().saturating_sub(t_p4);

        // P5: Global phase (inter-room terminal sends, market, power).
        let t_p5 = util::sys::thread_cpu_time_ns();
        crate::processor::global::process_global(world, &global_intents, game_time);
        world.active.clear();
        let p5_ns = util::sys::thread_cpu_time_ns().saturating_sub(t_p5);

        // P6: Time++, 21-tick AccessSnapshot refresh, crons, publish WorldView -> snapshot-drop.
        let t_p6 = util::sys::thread_cpu_time_ns();
        world.policy.vclock.advance();
        let next_tick = world.game_time();
        crate::cron::cronjobs::run_all(world, next_tick);
        if world.access.dirty || next_tick.saturating_sub(world.access.built_at) >= 21 {
            world.access.accessible_rooms.clear();
            for (rname, snap) in &world.rooms {
                if let Some(u) = &snap.controller_user {
                    world
                        .access
                        .accessible_rooms
                        .entry(rname.clone())
                        .or_default()
                        .push(u.clone());
                }
            }
            world.access.built_at = next_tick;
            world.access.dirty = false;
        }

        let crons = self.engine_hooks.crons.clone();
        for (name, f) in crons {
            if world.policy.cron_enabled(&name) {
                f(world, next_tick);
            }
        }

        // Only rebuild and publish immutable `WorldView` when consumers (snapshot-drop/broadcaster) are attached.
        if let Some(tx) = &self.drop_tx {
            let old_view = world.publish_view();
            let _ = tx.send(old_view);
        }
        let p6_ns = util::sys::thread_cpu_time_ns().saturating_sub(t_p6);

        TickSummary {
            game_time: next_tick,
            active_rooms,
            crashed_rooms,
            jobs_run,
            paused: false,
            p1_ns,
            p2_ns,
            p3_ns,
            p4_ns,
            p5_ns,
            p6_ns,
        }
    }
}

/// Spawns the dedicated `snapshot-drop` background thread so replaced `WorldView`
/// snapshots are freed off the tick thread.
pub fn spawn_snapshot_drop_thread() -> (Sender<Arc<WorldView>>, std::thread::JoinHandle<()>) {
    let (tx, rx) = std::sync::mpsc::channel::<Arc<WorldView>>();
    let handle = std::thread::Builder::new()
        .name("snapshot-drop".to_string())
        .spawn(move || {
            while let Ok(view) = rx.recv() {
                drop(view);
            }
        })
        .expect("spawn snapshot-drop thread");
    (tx, handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom;
    use crate::doc::Obj;
    use crate::intents::UserIntents;
    use crate::mapgen::{generate_world, MapGenOptions};
    use crate::policy::Policy;
    use crate::world::UserState;

    #[test]
    fn tick_pipeline_reaches_rcl2_with_four_creeps() {
        let mut world = World::new(Policy::default());
        let rooms = generate_world(
            &mut world,
            &MapGenOptions {
                width: 2,
                height: 2,
                seed: 1,
                portals: false,
                threads: 2,
            },
        )
        .unwrap();
        let home = rooms[0].clone();

        // Register a player and claim controller + place spawn.
        let mut user = UserState::new("u1".into(), "alice".into(), 20, world.policy.vclock.now_ms());
        user.code_modules.insert("main".into(), "// starter".into());
        world.users.insert("u1".into(), user);
        world.index.presence.entry("u1".into()).or_default().insert(home.clone());

        let snap = world.rooms.get(&home).unwrap().clone();
        let mut docs = snap.objects.clone();
        let mut ctrl_pos = (25, 25);
        for d in &mut docs {
            if d.get("type").and_then(Val::as_str) == Some("controller") {
                let mut o = d.obj.clone();
                o.set(atom!("user"), Val::str("u1"));
                o.set(atom!("level"), Val::Num(1.0));
                o.set(atom!("progress"), Val::Num(0.0));
                o.set(atom!("downgradeTime"), Val::Num(20_000.0));
                ctrl_pos = (
                    o.get("x").and_then(Val::as_f64).unwrap() as i32,
                    o.get("y").and_then(Val::as_f64).unwrap() as i32,
                );
                *d = Doc::new(d.seq, o);
            }
        }
        // Place spawn adjacent to a source or controller.
        let sp_id = world.ids.next_id();
        let sp_seq = world.ids.next_seq();
        let mut sp = Obj::new();
        sp.set(atom!("_id"), Val::str(sp_id.as_str()));
        sp.set(atom!("type"), Val::str("spawn"));
        sp.set(atom!("name"), Val::str("Spawn1"));
        sp.set(atom!("user"), Val::str("u1"));
        sp.set(atom!("room"), Val::str(home.as_str()));
        sp.set(atom!("x"), Val::Num((ctrl_pos.0 - 1).max(2) as f64));
        sp.set(atom!("y"), Val::Num(ctrl_pos.1 as f64));
        sp.set(atom!("hits"), Val::Num(5000.0));
        sp.set(atom!("hitsMax"), Val::Num(5000.0));
        let mut store = Obj::new();
        store.set(atom!("energy"), Val::Num(300.0));
        sp.set(atom!("store"), Val::Obj(store));
        let mut cap = Obj::new();
        cap.set(atom!("energy"), Val::Num(300.0));
        sp.set(atom!("storeCapacityResource"), Val::Obj(cap));
        docs.push(Doc::new(sp_seq, sp));
        world.index.object_room.insert(sp_id.to_string(), home.clone());
        world.rooms.insert(home.clone(), Arc::new(RoomSnapshot::new(home.clone(), docs)));

        let (drop_tx, drop_h) = spawn_snapshot_drop_thread();
        let mut engine = TickEngine::new(2, Some(drop_tx));

        // Precompute terrain for pathfinding inside the test bot.
        let pf_terrain = world.terrain.to_pf_terrain();
        let mp = pathfinder::parse_room_name(&home).unwrap();
        let ox_base = mp.xx as u32 * 50;
        let oy_base = mp.yy as u32 * 50;
        let pf_cache = std::sync::Mutex::new(pathfinder::PathFinder::new());
        let creep_state = std::sync::Mutex::new(HashMap::<String, bool>::new());

        // Run a simple deterministic harvester/upgrader/spawner bot for 3,000 ticks.
        let runner = |w: &World, job: &RunJob| -> RunOutput {
            let mut intents = UserIntents::new();
            let snap = w.rooms.get(&home).unwrap();
            let mut source_pos = (0, 0);
            let mut source_id = String::new();
            let mut ctrl_id = String::new();
            let mut c_pos = (0, 0);
            let mut spawn_id = String::new();
            let mut spawn_busy = false;
            let mut spawn_energy = 0.0;
            let mut creeps = Vec::new();
            for d in &snap.objects {
                match d.get("type").and_then(Val::as_str) {
                    Some("source") if source_id.is_empty() => {
                        source_id = d.id().unwrap().to_string();
                        source_pos = (
                            d.get("x").and_then(Val::as_f64).unwrap() as i32,
                            d.get("y").and_then(Val::as_f64).unwrap() as i32,
                        );
                    }
                    Some("controller") => {
                        ctrl_id = d.id().unwrap().to_string();
                        c_pos = (
                            d.get("x").and_then(Val::as_f64).unwrap() as i32,
                            d.get("y").and_then(Val::as_f64).unwrap() as i32,
                        );
                    }
                    Some("spawn") => {
                        spawn_id = d.id().unwrap().to_string();
                        spawn_busy = matches!(d.get("spawning"), Some(Val::Obj(_)));
                        spawn_energy = d
                            .get("store")
                            .and_then(Val::as_obj)
                            .and_then(|s| s.get("energy"))
                            .and_then(Val::as_f64)
                            .unwrap_or(0.0);
                    }
                    Some("creep") => {
                        creeps.push(d.clone());
                    }
                    _ => {}
                }
            }

            if !spawn_busy && creeps.len() < 4 && spawn_energy >= 200.0 {
                let mut cc = Obj::new();
                cc.set(atom!("name"), Val::str(format!("w{}", job.game_time)));
                cc.set(
                    atom!("body"),
                    Val::Arr(vec![Val::str("work"), Val::str("carry"), Val::str("move")]),
                );
                intents
                    .objects
                    .entry(spawn_id)
                    .or_default()
                    .insert("createCreep".into(), cc);
            }

            let pf_step_dir = |fx: i32, fy: i32, tx: i32, ty: i32, range: u32| -> u8 {
                let origin = pathfinder::WorldPos::new(ox_base + fx as u32, oy_base + fy as u32);
                let goal = pathfinder::Goal {
                    pos: pathfinder::WorldPos::new(ox_base + tx as u32, oy_base + ty as u32),
                    range,
                };
                let mut pf = pf_cache.lock().unwrap();
                let mut no_cb: Option<&mut fn(pathfinder::MapPos) -> Result<pathfinder::RoomCbResult, String>> = None;
                let res = pf.search(
                    &pf_terrain,
                    origin,
                    &[goal],
                    pathfinder::SearchOptions { max_rooms: 1, ..Default::default() },
                    no_cb.take(),
                    || false,
                );
                let Some(next) = res.ok().and_then(|r| r.path.into_iter().next()) else {
                    return 0;
                };
                let dx = next.xx as i32 - origin.xx as i32;
                let dy = next.yy as i32 - origin.yy as i32;
                match (dx, dy) {
                    (0, -1) => 1,
                    (1, -1) => 2,
                    (1, 0) => 3,
                    (1, 1) => 4,
                    (0, 1) => 5,
                    (-1, 1) => 6,
                    (-1, 0) => 7,
                    (-1, -1) => 8,
                    _ => 0,
                }
            };

            for c in creeps {
                let cid = c.id().unwrap().to_string();
                let cx = c.get("x").and_then(Val::as_f64).unwrap() as i32;
                let cy = c.get("y").and_then(Val::as_f64).unwrap() as i32;
                let energy = c
                    .get("store")
                    .and_then(Val::as_obj)
                    .and_then(|s| s.get("energy"))
                    .and_then(Val::as_f64)
                    .unwrap_or(0.0);
                let d_src = (cx - source_pos.0).abs().max((cy - source_pos.1).abs());
                let d_ctrl = (cx - c_pos.0).abs().max((cy - c_pos.1).abs());
                let mut st = creep_state.lock().unwrap();
                let upgrading = st.entry(cid.clone()).or_insert(false);
                if *upgrading && energy <= 0.0 {
                    *upgrading = false;
                } else if !*upgrading && energy >= 50.0 {
                    *upgrading = true;
                }
                let is_upgrading = *upgrading;
                drop(st);
                if !is_upgrading {
                    if d_src <= 1 {
                        let mut h = Obj::new();
                        h.set(atom!("id"), Val::str(source_id.as_str()));
                        intents.objects.entry(cid).or_default().insert("harvest".into(), h);
                    } else {
                        let dir = pf_step_dir(cx, cy, source_pos.0, source_pos.1, 1);
                        if dir > 0 {
                            let mut m = Obj::new();
                            m.set(atom!("direction"), Val::Num(dir as f64));
                            intents.objects.entry(cid).or_default().insert("move".into(), m);
                        }
                    }
                } else if d_ctrl <= 3 {
                    let mut u = Obj::new();
                    u.set(atom!("id"), Val::str(ctrl_id.as_str()));
                    intents
                        .objects
                        .entry(cid)
                        .or_default()
                        .insert("upgradeController".into(), u);
                } else {
                    let dir = pf_step_dir(cx, cy, c_pos.0, c_pos.1, 3);
                    if dir > 0 {
                        let mut m = Obj::new();
                        m.set(atom!("direction"), Val::Num(dir as f64));
                        intents.objects.entry(cid).or_default().insert("move".into(), m);
                    }
                }
            }

            RunOutput {
                user_id: job.user_id.clone(),
                intents,
                runner_mode: "native:starter".into(),
                ..Default::default()
            }
        };

        let mut crashes = 0usize;
        for _ in 0..3000 {
            let sum = engine.step(&mut world, Vec::new(), runner);
            crashes += sum.crashed_rooms.len();
        }
        drop(engine);
        let _ = drop_h.join();

        assert_eq!(crashes, 0, "expected zero room crashes over 3,000 ticks");
        let final_snap = world.rooms.get(&home).unwrap();
        let creep_count = final_snap
            .objects
            .iter()
            .filter(|d| d.get("type").and_then(Val::as_str) == Some("creep"))
            .count();
        assert!(
            creep_count >= 4,
            "expected >= 4 creeps after 3,000 ticks, got {creep_count}"
        );
        assert!(
            final_snap.controller_level >= 2,
            "expected RCL >= 2 after 3,000 ticks, got RCL {} (objects: {})",
            final_snap.controller_level,
            final_snap.objects.len()
        );
    }
}
