//! Vanilla tick-barrier pipeline (P0–P7) with parallel P1/P3 and serial P2/P4/P5/P6.
//!
//! Zero V8 and zero networking dependencies; callers pass a runner closure for P1
//! and optionally a `snapshot-drop` sender so old `WorldView` snapshots drop off
//! the tick thread.

use crate::doc::{Doc, DocRef, Obj, Val};
use crate::hooks::{EngineHooks, HistoryChunk, ProcessorHooks};
use crate::intents::TypedIntent;
use crate::processor::hot_room::{HotRoomResult, HotRoomState};
use crate::processor::room_orders::PlayerOrders;
use crate::processor::global::LateChange;
use crate::processor::room_tick::{process_room_m1, RoomIntents};
use crate::processor::scope::{Around, Effects};
use crate::runner::{make, RunJob, RunOutput};
use crate::system::sanitize_intent;
use crate::world::{Command, RoomSnapshot, World, WorldView};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Instant;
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
    pub publish_view: bool,
    pub history_chunk_size: u64,
    /// The unfinished history: by room and first tick, as a room can already have some of the next.
    history_buffers: BTreeMap<(String, u64), HistoryChunk>,
    /// The first tick of which there is history.
    history_from: Option<u64>,
    /// The tick that follows the last one, unless somebody moves the clock.
    next_time: Option<u64>,
    /// How long each bot of the last tick usually takes, in milliseconds.
    bot_ms: HashMap<String, f64>,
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
            publish_view: true,
            history_chunk_size: 20,
            history_buffers: BTreeMap::new(),
            history_from: None,
            next_time: None,
            bot_ms: HashMap::new(),
        }
    }

    /// Runs the bots and gives their outputs in the order of `jobs`. The slowest bot starts first, because the tick
    /// waits for the last one to end and there can be more bots than workers. A bot that did not run in the last
    /// tick counts as the slowest, as it may have to compile its code.
    fn run_bots(&mut self, jobs: Vec<RunJob>, run_job: impl Fn(&RunJob) -> RunOutput + Sync) -> Vec<RunOutput> {
        let usual = |i: &usize| self.bot_ms.get(&jobs[*i].user_id).copied().unwrap_or(f64::INFINITY);
        let mut turns: Vec<usize> = (0..jobs.len()).collect();
        turns.sort_by(|a, b| usual(b).total_cmp(&usual(a)));
        let mut ran = self.pool.map_dyn(turns.len(), |turn| {
            let job = &jobs[turns[turn]];
            let start = Instant::now();
            // The pool waits forever for a worker that panicked.
            let run = AssertUnwindSafe(|| run_job(job));
            let out = catch_unwind(run).unwrap_or_else(|_| RunOutput {
                user_id: job.user_id.clone(),
                total_error: true,
                ..Default::default()
            });
            (turns[turn], out, start.elapsed().as_secs_f64() * 1e3)
        });
        ran.sort_by_key(|(i, ..)| *i);
        let before = std::mem::take(&mut self.bot_ms);
        ran.into_iter()
            .map(|(i, out, ms)| {
                let user = &jobs[i].user_id;
                if !out.is_resting {
                    // One slow tick, as when a bot cleans up its memory, says little about the next.
                    let ms = before.get(user).map_or(ms, |usual| usual + (ms - usual) / 4.0);
                    self.bot_ms.insert(user.clone(), ms);
                }
                out
            })
            .collect()
    }

    /// Hands all buffered room history to `engine_hooks.history_buffered`.
    pub fn flush_history(&mut self, world: &World) {
        let now = world.game_time();
        if self.history_from.is_some_and(|from| from < now) && now % self.history_chunk_size.max(1) != 0 {
            self.record_quiet_rooms(world, now - 1);
        }
        for (_, chunk) in std::mem::take(&mut self.history_buffers) {
            self.hand_over(world, chunk);
        }
    }

    fn hand_over(&self, world: &World, mut chunk: HistoryChunk) {
        if let Some(cb) = &self.engine_hooks.history_buffered {
            chunk.timestamp_ms = world.policy.vclock.now_ms();
            cb(chunk);
        }
    }

    /// The history of this room that `tick` belongs to. A new one starts with the room as it is.
    fn history_of(&mut self, world: &World, room: &str, tick: u64) -> &mut HistoryChunk {
        let size = self.history_chunk_size.max(1);
        let base = (tick / size) * size;
        let first = base.max(self.history_from.unwrap_or(base));
        self.history_buffers.entry((room.to_string(), base)).or_insert_with(|| HistoryChunk {
            room: room.to_string(),
            base,
            timestamp_ms: 0,
            first,
            start: match world.rooms_before.get(room) {
                Some(objects) => objects.clone(),
                None => world.rooms.get(room).map_or_else(Vec::new, |r| r.objects.clone()),
            },
            ticks: Vec::new(),
        })
    }

    /// A room that a player is in has history as well when nothing changed in it.
    fn record_quiet_rooms(&mut self, world: &World, tick: u64) {
        let rooms: BTreeSet<&String> = world.index.presence.values().flatten().collect();
        for room in rooms {
            self.history_of(world, room, tick);
        }
    }

    /// Makes sure that the history of this tick begins with the room as it is before something new comes in.
    fn start_history(&mut self, world: &World, room: &str, tick: u64) {
        if self.engine_hooks.history_buffered.is_some() {
            self.history_of(world, room, tick);
        }
    }

    /// Adds what a step changed in rooms that are already installed.
    fn record_late(&mut self, world: &mut World, tick: u64, changes: Vec<LateChange>) {
        for (room, id, object) in changes {
            self.record_history(world, &room, tick, vec![(id, object)]);
        }
        world.rooms_before.clear();
    }

    /// Adds what changed in a room to its history of this tick.
    fn record_history(&mut self, world: &World, room: &str, tick: u64, changes: Vec<(String, Option<DocRef>)>) {
        if self.engine_hooks.history_buffered.is_none() || changes.is_empty() {
            return;
        }
        let chunk = self.history_of(world, room, tick);
        match chunk.ticks.last_mut() {
            Some((last, of_tick)) if *last == tick => of_tick.extend(changes),
            _ => chunk.ticks.push((tick, changes)),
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

        // History that was under way ends where somebody moves the clock.
        if self.next_time.replace(game_time + 1).is_some_and(|expected| expected != game_time) {
            self.history_buffers.clear();
            self.history_from = None;
        }
        if self.engine_hooks.history_buffered.is_some() {
            self.history_from.get_or_insert(game_time);
        }
        let outside = std::mem::take(&mut world.outside_changes);
        self.record_late(world, game_time, outside);

        // P1: Parallel runner execution.
        let t_p1 = util::sys::thread_cpu_time_ns();
        let jobs = make::users_to_run(world);
        let jobs_run = jobs.len();
        let w_ref: &World = world;
        let outputs = self.run_bots(jobs, |job| run_job(w_ref, job));
        let p1_ns = util::sys::thread_cpu_time_ns().saturating_sub(t_p1);

        // If subscribers or history are active, materialize any resident hot rooms back to snapshots.
        // The hot path knows only the stock rules.
        let hot_enabled = !self.publish_view
            && self.engine_hooks.history_buffered.is_none()
            && crate::constants::changed_rules().is_none();
        if !hot_enabled && !world.hot_rooms.is_empty() {
            world.flush_all_hot_rooms();
        }

        // P2: Serial save, billing, and intent routing.
        let t_p2 = util::sys::thread_cpu_time_ns();
        let mut room_intents: HashMap<String, RoomIntents> = HashMap::new();
        let mut typed_room_intents: HashMap<String, Vec<TypedIntent>> = HashMap::new();
        let mut room_orders: HashMap<String, Vec<(String, PlayerOrders)>> = HashMap::new();
        let custom_intents = HashMap::new();
        let mut global_intents: Vec<(String, crate::intents::UserIntents)> = Vec::new();
        let manual = std::mem::take(&mut world.manual_orders);
        for out in &outputs {
            make::save_run(world, out);
        }
        let of_code = outputs.iter().filter(|o| !o.wall_reset && !o.total_error).map(|o| Given { user_id: &o.user_id, intents: &o.intents });
        // What a person ordered by hand comes last, so it wins over their code.
        let by_hand = manual.iter().map(|(user_id, intents)| Given { user_id, intents });
        for out in of_code.chain(by_hand) {
            if !out.intents.global.is_empty() {
                global_intents.push((out.user_id.to_string(), out.intents.clone()));
            }
            // Route typed intents (used by zero-alloc native runners).
            for ti in &out.intents.typed {
                if let Some(room_name) = world.index.object_room.get(ti.actor_id().as_str()) {
                    typed_room_intents
                        .entry(room_name.clone())
                        .or_default()
                        .push(ti.clone());
                    if let Some(ridx) = world.meta.index_of(room_name) {
                        world.active.insert(ridx);
                    }
                }
            }
            // Route object intents to their owning room. A player's code can hand in any order it
            // likes, so an order for another player's object is dropped here.
            let mut owners: HashMap<&str, HashMap<&str, &str>> = HashMap::new();
            for (obj_id, obj_map) in out.intents.objects.iter() {
                if let Some(room_name) = world.index.object_room.get(obj_id) {
                    let room_owners = owners.entry(room_name.as_str()).or_insert_with(|| {
                        let objects = world.rooms.get(room_name).map_or(&[][..], |s| &s.objects);
                        objects
                            .iter()
                            .filter_map(|d| Some((d.id()?, d.get("user").and_then(Val::as_str)?)))
                            .collect()
                    });
                    if room_owners.get(obj_id.as_str()).is_some_and(|owner| *owner != out.user_id.as_str()) {
                        continue;
                    }
                    let entry = room_intents
                        .entry(room_name.clone())
                        .or_default()
                        .of(obj_id);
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
                world.flags.apply(out.user_id, room_name, &orders);
                orders.retain(|name, _| name != "createFlag" && name != "removeFlag");
                // A room without objects can hold flags, but P3 has no snapshot of it to process.
                if orders.is_empty() || !world.rooms.contains_key(room_name) {
                    continue;
                }
                room_orders
                    .entry(room_name.clone())
                    .or_default()
                    .push((out.user_id.to_string(), orders));
                if let Some(ridx) = world.meta.index_of(room_name) {
                    world.active.insert(ridx);
                }
            }
        }

        // Mark rooms with player presence as active only when they have intents or a due timer (O(1)).
        for rooms_set in world.index.presence.values() {
            for name in rooms_set {
                if !room_intents.contains_key(name)
                    && !typed_room_intents.contains_key(name)
                    && !world.hot_rooms.contains_key(name)
                {
                    if let Some(snap) = world.rooms.get(name) {
                        if game_time < snap.due(game_time) {
                            continue;
                        }
                    }
                }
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

        // P3: Active room processing — typed SoA fast-path for eligible native-only rooms,
        // parallel vanilla `process_room_m1` for everything else.
        let t_p3 = util::sys::thread_cpu_time_ns();
        let mut fallback_rooms: Vec<String> = Vec::new();
        let empty_typed: Vec<TypedIntent> = Vec::new();
        let mut hot_gcl_deltas: Vec<(String, f64)> = Vec::new();
        for rname in &active_rooms {
            let has_dynamic = room_intents.contains_key(rname) || room_orders.contains_key(rname);
            let typed_slice = typed_room_intents.get(rname).map_or(empty_typed.as_slice(), Vec::as_slice);
            let try_hot = hot_enabled
                && !has_dynamic
                && (world.hot_rooms.contains_key(rname)
                    || (!typed_slice.is_empty()
                        && world.rooms.get(rname).is_some_and(|s| HotRoomState::is_eligible(s))));
            if try_hot {
                if !world.hot_rooms.contains_key(rname) {
                    if let Some(snap) = world.rooms.get(rname) {
                        let mut hot = HotRoomState::new();
                        hot.load_from_snapshot(snap);
                        world.hot_rooms.insert(rname.clone(), hot);
                    }
                }
                if let (Some(hot), Some(terrain)) =
                    (world.hot_rooms.get_mut(rname), world.terrain.get(rname))
                {
                    match hot.process_tick(terrain, typed_slice, game_time) {
                        HotRoomResult::Processed { gcl_delta, .. } => {
                            if let Some((owner_id, amt)) = gcl_delta {
                                hot_gcl_deltas.push((owner_id.as_str().to_string(), amt));
                            }
                            continue;
                        }
                        HotRoomResult::Fallback => {
                            world.flush_hot_room(rname);
                        }
                    }
                }
            } else if world.hot_rooms.contains_key(rname) {
                world.flush_hot_room(rname);
            }
            if !typed_slice.is_empty() {
                let ri = room_intents.entry(rname.clone()).or_default();
                for ti in typed_slice {
                    merge_typed_into_room_intents(ri, ti);
                }
            }
            fallback_rooms.push(rname.clone());
        }

        let world_ref: &World = world;
        let now_ms = world.policy.vclock.now_ms();
        let world_size = world.meta.width.max(world.meta.height) as i32;
        let rooms_ref = &world.rooms;
        let terrain_ref = &world.terrain;
        let intents_ref = &room_intents;
        let hooks_ref = &self.processor_hooks;
        let orders_ref = &room_orders;
        let empty_intents = RoomIntents::default();

        let run_p3_room = |rname: &String| {
            let snap = rooms_ref.get(rname).unwrap();
            let terrain = terrain_ref.get(rname).unwrap();
            let r_intents = intents_ref.get(rname).unwrap_or(&empty_intents);
            let mut effects = Effects::default();
            let is_ahead = |times: &[Option<u64>]| {
                let until = world_ref.meta.index_of(rname).and_then(|i| times.get(i)).copied().flatten().unwrap_or(0);
                until > now_ms
            };
            let novice = is_ahead(&world_ref.meta.novice);
            let around = Around {
                rooms: rooms_ref,
                users: &world_ref.users,
                now_ms,
                world_size,
                novice,
                protected: novice || is_ahead(&world_ref.meta.respawn_area),
            };
            let res = process_room_m1(
                snap,
                terrain,
                r_intents,
                orders_ref.get(rname).map_or(&[], Vec::as_slice),
                around,
                &mut effects,
                game_time,
                hooks_ref,
            );
            (res, effects)
        };
        let p3_results = if fallback_rooms.len() <= 2 {
            fallback_rooms.iter().map(run_p3_room).collect()
        } else {
            self.pool.map_dyn(fallback_rooms.len(), |i| run_p3_room(&fallback_rooms[i]))
        };

        let p3_ns = util::sys::thread_cpu_time_ns().saturating_sub(t_p3);

        // P4: Serial install, Feistel ID & global `seq` assignment, and index deltas.
        let t_p4 = util::sys::thread_cpu_time_ns();
        for (owner, amt) in hot_gcl_deltas {
            if let Some(u) = world.users.get_mut(&owner) {
                u.earn_control(amt);
            }
        }
        let mut crashed_rooms = Vec::new();
        let mut launched: Vec<(String, Vec<DocRef>)> = Vec::new();
        for (res, effects) in p3_results {
            if let Some(crash) = res.outcome.crash {
                crashed_rooms.push((crash.room, crash.message));
                continue;
            }
            for (owner, amt) in effects.gcl {
                if let Some(u) = world.users.get_mut(&owner) {
                    u.earn_control(amt);
                }
            }
            for (owner, amt) in effects.power {
                if let Some(u) = world.users.get_mut(&owner) {
                    u.earn_power(amt);
                }
            }
            if res.unchanged {
                if res.outcome.crash.is_none() {
                    world.settle_room(&res.outcome.room);
                }
                continue;
            }
            let room_name = res.outcome.room;
            let quiet_room = res.is_quiet.then(|| room_name.clone());
            for rid in &res.outcome.removed_ids {
                world.index.object_room.remove(rid);
            }
            let mut docs: Vec<DocRef> = res.surviving_docs;
            let mut elsewhere: HashMap<String, Vec<DocRef>> = HashMap::new();
            let mut changes: Vec<(String, Option<DocRef>)> = Vec::new();
            // The official server saves most new objects after it recorded the room, so the next tick shows them first.
            let mut late: Vec<LateChange> = Vec::new();
            let has_late = !res.pending_inserts.is_empty() || !res.shown_once_more.is_empty();
            let mut shown = has_late.then(|| docs.clone());
            for mut ins in res.pending_inserts {
                let id = world.ids.next_id();
                let seq = world.ids.next_seq();
                ins.data.set(crate::atom!("_id"), Val::str(id.as_str()));
                if ins.data.get("room").is_none() {
                    ins.data.set(crate::atom!("room"), Val::str(room_name.as_str()));
                }
                let room = ins.data.get("room").and_then(Val::as_str).unwrap_or(&room_name).to_string();
                let doc = Doc::new(seq, ins.data);
                if room != room_name {
                    elsewhere.entry(room).or_default().push(doc);
                    continue;
                }
                world.index.object_room.insert(id.to_string(), room);
                if ins.is_shown_now {
                    changes.push((id.to_string(), Some(doc.clone())));
                    shown.iter_mut().for_each(|docs| docs.push(doc.clone()));
                } else {
                    late.push((room_name.clone(), id.to_string(), Some(doc.clone())));
                }
                docs.push(doc);
            }
            for d in &res.outcome.updated_docs {
                let Some(id) = d.id() else { continue };
                if matches!(d.get("send"), Some(Val::Obj(_))) {
                    world.index.terminal_sends.push((room_name.clone(), id.to_string()));
                }
                if matches!(d.get("interRoom"), Some(Val::Obj(_))) && !world.index.movers.iter().any(|m| m == id) {
                    world.index.movers.push(id.to_string());
                }
                changes.push((id.to_string(), Some(d.clone())));
            }
            for id in &res.outcome.removed_ids {
                if res.shown_once_more.contains(id) {
                    late.push((room_name.clone(), id.clone(), None));
                } else {
                    changes.push((id.clone(), None));
                }
            }
            if shown.is_some() {
                self.start_history(world, &room_name, game_time);
            }
            self.record_history(world, &room_name, game_time, changes);
            if let Some(objects) = shown {
                world.rooms_before.insert(room_name.clone(), objects);
            }
            if res.is_pvp {
                crate::db::note_fight(world, &room_name);
            }
            let mut snap = RoomSnapshot::new(room_name, docs);
            snap.last_active = game_time;
            snap.event_log = res.event_log;
            world.install_room(Arc::new(snap));
            self.record_late(world, game_time + 1, late);
            if let Some(room) = quiet_room {
                world.settle_room(&room);
            }
            for (room, new) in elsewhere {
                launched.push((room, new));
            }
        }
        // What one room sent into another, such as a nuke, after every room has its own new state.
        for (room, new) in launched {
            world.flush_hot_room(&room);
            let Some(prev) = world.rooms.get(&room).cloned() else { continue };
            for doc in &new {
                world.index.object_room.insert(doc.id().unwrap_or_default().to_string(), room.clone());
            }
            let born = new.iter().map(|d| (room.clone(), d.id().unwrap_or_default().to_string(), Some(d.clone()))).collect();
            self.start_history(world, &room, game_time);
            world.remember_room(&room);
            let mut snap = RoomSnapshot::new(room, prev.objects.iter().cloned().chain(new).collect());
            snap.last_active = prev.last_active;
            snap.event_log = prev.event_log.clone();
            world.install_room(Arc::new(snap));
            self.record_late(world, game_time + 1, born);
        }

        let p4_ns = util::sys::thread_cpu_time_ns().saturating_sub(t_p4);

        // P5: Global phase (inter-room terminal sends, market, power).
        let t_p5 = util::sys::thread_cpu_time_ns();
        let has_history = self.engine_hooks.history_buffered.is_some();
        let ends_history = has_history && (game_time + 1) % self.history_chunk_size.max(1) == 0;
        if ends_history {
            self.record_quiet_rooms(world, game_time);
        }
        // The history shows these with the next tick, when players see them too.
        let late = crate::processor::global::process_global(world, &global_intents, game_time);
        self.record_late(world, game_time + 1, late);
        world.active.clear();
        let p5_ns = util::sys::thread_cpu_time_ns().saturating_sub(t_p5);

        // P6: Time++, 21-tick AccessSnapshot refresh, crons, publish WorldView -> snapshot-drop.
        let t_p6 = util::sys::thread_cpu_time_ns();
        world.policy.vclock.advance();
        let next_tick = world.game_time();
        let late = crate::cron::cronjobs::run_all(world, next_tick);
        self.record_late(world, next_tick, late);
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

        // Flush completed history chunks on chunk boundaries when history is enabled.
        if ends_history {
            for (key, chunk) in std::mem::take(&mut self.history_buffers) {
                if chunk.base < next_tick {
                    self.hand_over(world, chunk);
                } else {
                    self.history_buffers.insert(key, chunk);
                }
            }
        }

        // Only rebuild and publish immutable `WorldView` when consumers (snapshot-drop/broadcaster) are attached.
        if self.publish_view {
            if let Some(tx) = &self.drop_tx {
                let old_view = world.publish_view();
                let _ = tx.send(old_view);
            }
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

/// The orders of one player for one tick.
struct Given<'a> {
    user_id: &'a String,
    intents: &'a crate::intents::UserIntents,
}

fn merge_typed_into_room_intents(ri: &mut RoomIntents, ti: &TypedIntent) {
    let entry = ri.of(ti.actor_id().as_str());
    let mut payload = Obj::new();
    match ti {
        TypedIntent::Move { direction, .. } => {
            payload.set(crate::atom!("direction"), Val::Num(*direction as f64));
            entry.insert("move".to_string(), payload);
        }
        TypedIntent::Harvest { target, .. }
        | TypedIntent::UpgradeController { target, .. }
        | TypedIntent::Build { target, .. }
        | TypedIntent::Repair { target, .. }
        | TypedIntent::Pickup { target, .. }
        | TypedIntent::Attack { target, .. }
        | TypedIntent::RangedAttack { target, .. }
        | TypedIntent::Heal { target, .. }
        | TypedIntent::RangedHeal { target, .. } => {
            payload.set(crate::atom!("id"), Val::str(target.as_str()));
            entry.insert(ti.intent_name().to_string(), payload);
        }
        TypedIntent::Transfer { target, resource, amount, .. }
        | TypedIntent::Withdraw { target, resource, amount, .. } => {
            payload.set(crate::atom!("id"), Val::str(target.as_str()));
            payload.set(crate::atom!("resourceType"), Val::str(resource.as_str()));
            payload.set(crate::atom!("amount"), Val::Num(*amount));
            entry.insert(ti.intent_name().to_string(), payload);
        }
        TypedIntent::Drop { resource, amount, .. } => {
            payload.set(crate::atom!("resourceType"), Val::str(resource.as_str()));
            payload.set(crate::atom!("amount"), Val::Num(*amount));
            entry.insert("drop".to_string(), payload);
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
    fn the_slowest_bot_starts_first_and_outputs_keep_their_order() {
        let job = |user: &str| RunJob {
            user_id: user.into(),
            game_time: 1,
            cpu_limit: 20,
            cpu_bucket: 0,
            runner_mode: String::new(),
            code: Arc::new(crate::runner::CodeBundle { branch: String::new(), timestamp: 0, modules: Default::default() }),
            input: crate::runner::RunInput {
                memory: util::jsstr::JsStr::from_utf8("{}"),
                segments: HashMap::new(),
                inter_shard_memory: util::jsstr::JsStr::from_utf8(""),
            },
        };
        // One worker, so the bots start one after the other.
        let mut engine = TickEngine::new(1, None);
        let mut tick = |users: &[&str]| {
            let started = std::sync::Mutex::new(Vec::new());
            let outputs = engine.run_bots(users.iter().map(|u| job(u)).collect(), |job| {
                started.lock().unwrap().push(job.user_id.clone());
                std::thread::sleep(std::time::Duration::from_millis(match job.user_id.as_str() {
                    "slow" => 90,
                    _ => 0,
                }));
                assert_ne!(job.user_id, "broken");
                RunOutput { user_id: job.user_id.clone(), is_resting: job.user_id == "resting", ..Default::default() }
            });
            let of: Vec<String> = outputs.into_iter().map(|o| o.user_id).collect();
            assert_eq!(of, users, "the game takes the orders in the order of the players");
            started.into_inner().unwrap()
        };
        let users = ["broken", "fast", "resting", "slow"];
        assert_eq!(tick(&users), users, "nobody is known yet");
        assert_eq!(tick(&users)[..2], ["resting", "slow"], "who rested may have to start");
        assert_eq!(tick(&["broken", "fast", "new", "slow"])[..2], ["new", "slow"]);
    }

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
        Arc::make_mut(&mut user.code_modules).insert("main".into(), "// starter".into());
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
                    .of(&spawn_id)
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
                        intents.objects.of(&cid).insert("harvest".into(), h);
                    } else {
                        let dir = pf_step_dir(cx, cy, source_pos.0, source_pos.1, 1);
                        if dir > 0 {
                            let mut m = Obj::new();
                            m.set(atom!("direction"), Val::Num(dir as f64));
                            intents.objects.of(&cid).insert("move".into(), m);
                        }
                    }
                } else if d_ctrl <= 3 {
                    let mut u = Obj::new();
                    u.set(atom!("id"), Val::str(ctrl_id.as_str()));
                    intents
                        .objects
                        .of(&cid)
                        .insert("upgradeController".into(), u);
                } else {
                    let dir = pf_step_dir(cx, cy, c_pos.0, c_pos.1, 3);
                    if dir > 0 {
                        let mut m = Obj::new();
                        m.set(atom!("direction"), Val::Num(dir as f64));
                        intents.objects.of(&cid).insert("move".into(), m);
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

    #[test]
    fn history_records_move_withdraw_and_clears_stale_action_log() {
        let mut world = World::new(Policy::default());
        let room = "W0N0".to_string();
        world.meta.insert(room.clone(), 0, 0, crate::world::RoomStatus::Normal);
        let raw_terrain = vec![b'0'; 2500];
        let mut terrain = crate::world::TerrainStore::new();
        terrain.insert(
            room.clone(),
            Arc::new(crate::world::RoomTerrain::from_row_major_digits(&raw_terrain)),
        );
        world.terrain = Arc::new(terrain);

        let mut user = UserState::new("u1".into(), "alice".into(), 20, world.policy.vclock.now_ms());
        Arc::make_mut(&mut user.code_modules).insert("main".into(), "// test".into());
        world.users.insert("u1".into(), user);
        world.index.presence.entry("u1".into()).or_default().insert(room.clone());

        let mut docs = Vec::new();
        // Creep at (10, 10)
        let creep_id = "c1";
        let mut creep = Obj::new();
        creep.set(atom!("_id"), Val::str(creep_id));
        creep.set(atom!("type"), Val::str("creep"));
        creep.set(atom!("name"), Val::str("c1"));
        creep.set(atom!("user"), Val::str("u1"));
        creep.set(atom!("room"), Val::str(room.as_str()));
        creep.set(atom!("x"), Val::Num(10.0));
        creep.set(atom!("y"), Val::Num(10.0));
        creep.set(atom!("hits"), Val::Num(200.0));
        creep.set(atom!("hitsMax"), Val::Num(200.0));
        creep.set(atom!("fatigue"), Val::Num(0.0));
        creep.set(atom!("spawning"), Val::Bool(false));
        creep.set(atom!("ageTime"), Val::Num(10_000.0));
        let mut body = Vec::new();
        for p in ["move", "carry"] {
            let mut po = Obj::new();
            po.set(atom!("type"), Val::str(p));
            po.set(atom!("hits"), Val::Num(100.0));
            body.push(Val::Obj(po));
        }
        creep.set(atom!("body"), Val::Arr(body));
        let mut cstore = Obj::new();
        cstore.set(atom!("energy"), Val::Num(0.0));
        creep.set(atom!("store"), Val::Obj(cstore));
        creep.set(atom!("storeCapacity"), Val::Num(50.0));
        docs.push(Doc::new(world.ids.next_seq(), creep));
        world.index.object_room.insert(creep_id.into(), room.clone());

        // Container at (10, 11) with energy
        let cont_id = "k1";
        let mut cont = Obj::new();
        cont.set(atom!("_id"), Val::str(cont_id));
        cont.set(atom!("type"), Val::str("container"));
        cont.set(atom!("room"), Val::str(room.as_str()));
        cont.set(atom!("x"), Val::Num(10.0));
        cont.set(atom!("y"), Val::Num(11.0));
        cont.set(atom!("hits"), Val::Num(250_000.0));
        cont.set(atom!("hitsMax"), Val::Num(250_000.0));
        cont.set(atom!("nextDecayTime"), Val::Num(10_000.0));
        let mut kstore = Obj::new();
        kstore.set(atom!("energy"), Val::Num(100.0));
        cont.set(atom!("store"), Val::Obj(kstore));
        cont.set(atom!("storeCapacity"), Val::Num(2000.0));
        docs.push(Doc::new(world.ids.next_seq(), cont));
        world.index.object_room.insert(cont_id.into(), room.clone());

        world.rooms.insert(room.clone(), Arc::new(RoomSnapshot::new(room.clone(), docs)));

        let chunks: Arc<std::sync::Mutex<Vec<(String, u64, String)>>> = Default::default();
        let chunks_c = chunks.clone();
        let amounts: Arc<std::sync::Mutex<Vec<(String, String, f64)>>> = Default::default();
        let amounts_c = amounts.clone();

        let mut engine = TickEngine::new(1, None);
        engine.history_chunk_size = 5;
        engine.engine_hooks.history_buffered = Some(Arc::new(move |chunk| {
            chunks_c.lock().unwrap().push((chunk.room.clone(), chunk.base, chunk.to_json()));
        }));
        engine.processor_hooks.actionlog_amounts = Some(Arc::new(move |_r, id, act, amt| {
            amounts_c.lock().unwrap().push((id.to_string(), act.to_string(), amt));
        }));

        // Tick 0: withdraw + move east (direction 3 -> x+1)
        engine.step(&mut world, Vec::new(), |_w, job| {
            let mut intents = UserIntents::default();
            let mut wd = Obj::new();
            wd.set(atom!("id"), Val::str(cont_id));
            wd.set(atom!("resourceType"), Val::str("energy"));
            wd.set(atom!("amount"), Val::Num(50.0));
            let mut mv = Obj::new();
            mv.set(atom!("direction"), Val::Num(3.0));
            let cm = intents.objects.of(creep_id);
            cm.insert("withdraw".into(), wd);
            cm.insert("move".into(), mv);
            RunOutput {
                user_id: job.user_id.clone(),
                intents,
                ..Default::default()
            }
        });

        // Tick 1: idle — stale actionLog must be cleared to null.
        engine.step(&mut world, Vec::new(), |_w, job| RunOutput {
            user_id: job.user_id.clone(),
            ..Default::default()
        });

        engine.flush_history(&world);

        let recorded_amounts = amounts.lock().unwrap();
        assert_eq!(recorded_amounts.as_slice(), &[("c1".into(), "withdraw".into(), 50.0)]);

        let flushed = chunks.lock().unwrap();
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].0, "W0N0");
        assert_eq!(flushed[0].1, 0);
        let chunk_json = &flushed[0].2;
        assert!(chunk_json.contains(r#""withdraw":{"x":10,"y":11,"amount":50,"resourceType":"energy","targetId":"#), "chunk={chunk_json}");
        assert!(chunk_json.contains(r#""move":{"x":11,"y":10}"#), "chunk={chunk_json}");
        // The first tick shows the whole room and the next one only what changed.
        let ticks = util::json::parse(chunk_json).unwrap().get("ticks").unwrap().clone();
        assert!(ticks.get("1").unwrap().get(cont_id).unwrap().get("nextDecayTime").is_some(), "chunk={chunk_json}");
        assert_eq!(ticks.get("2").unwrap().to_json_string(), r#"{"c1":{"actionLog":null}}"#);

        let c_after = world
            .rooms
            .get(&room)
            .unwrap()
            .objects
            .iter()
            .find(|d| d.id() == Some(creep_id))
            .unwrap();
        assert!(
            matches!(c_after.get("actionLog"), Some(Val::Null)),
            "expected stale actionLog cleared on idle tick"
        );
    }
}
