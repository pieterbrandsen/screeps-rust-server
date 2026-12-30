//! `FormatToday/rustedscreep`'s decision core (`rustedscreep-core`) running natively in `krebs-rs`, in
//! the world `krebs bench --world 2x2` gives a JS bot. Needs that repository at `/rustedscreep`.
//!
//! Runs its movement, mining, hauling, upgrading, opening, spawning, base planner and placement jobs.
//! Not wired: scouting, remotes, claiming, defense, links, labs and everything later, and its CPU
//! scheduler (every job runs every tick).
//!
//! `rustedscreep-bench [--ticks 5000] [--seed 1] [--every 500] [--hot] [--digest]`
//! `--hot` lets the engine use `HotRoomState`; `--digest` hashes what the bot sees every tick, so two
//! runs that print the same digest played the same game. With `--digest`, `RSB_TRACE=1` also prints that
//! state every tick, to find where two runs part.

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use engine::atom;
use engine::doc::{Doc, DocRef, Id, Obj, Val};
use engine::intents::{TypedIntent, UserIntents};
use engine::mapgen::{generate_world, MapGenOptions};
use engine::policy::Policy;
use engine::processor::hot_room::HotRoomState;
use engine::runner::RunOutput;
use engine::tick::TickEngine;
use engine::world::{RoomSnapshot, UserState, World};
use rustedscreep_consts::{
    CONTAINER_CAPACITY, Direction, Part, Position, ResourceType, RoomCoordinate, RoomName, StructureType,
};
use rustedscreep_core::config::{
    CACHE_MMO, HAULING_MMO, LINK_MMO, MINING_MMO, MOVEMENT_MMO, OPENING_MMO, PLANNER_MMO, REPAIR_MMO, SPAWN_MMO,
    UPGRADING_MMO, UPKEEP_MMO,
};
use rustedscreep_core::economy::placement::{DestroyTarget, Placement, PlanView};
use rustedscreep_core::economy::{Crew, Hauling, Mining, Opening, Upgrading};
use rustedscreep_core::intents::{ActLog, CreepIntent, IntentBuffer, Outcome, Target};
use rustedscreep_core::movement::{Footprint, Movement, ShoveCaps, Tile, site_footprint, structure_footprint};
use rustedscreep_core::planner::flood::Params;
use rustedscreep_core::planner::job::{Planner, Status};
use rustedscreep_core::scheduler::{Commit, Fault};
use rustedscreep_core::snapshot::{
    Controller, ControllerState, CreepRow, CreepStore, ObjectKey, ObjectKind, ObjectRow, ObjectStatic, RoomEnergy,
    Snapshot, StructureHandle, StructureStatic, TickContext,
};
use rustedscreep_core::spawning::{CreepName, Spawner};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn parse_key(id: &str) -> ObjectKey {
    let mut v = 0u128;
    for b in id.bytes() {
        let d = match b {
            b'0'..=b'9' => (b - b'0') as u128,
            b'a'..=b'f' => (b - b'a' + 10) as u128,
            b'A'..=b'F' => (b - b'A' + 10) as u128,
            _ => continue,
        };
        v = (v << 4) | d;
    }
    ObjectKey(v)
}

fn dir_to_u8(d: Direction) -> u8 {
    match d {
        Direction::Top => 1,
        Direction::TopRight => 2,
        Direction::Right => 3,
        Direction::BottomRight => 4,
        Direction::Bottom => 5,
        Direction::BottomLeft => 6,
        Direction::Left => 7,
        Direction::TopLeft => 8,
    }
}

fn part_to_str(p: Part) -> &'static str {
    match p {
        Part::Move => "move",
        Part::Work => "work",
        Part::Carry => "carry",
        Part::Attack => "attack",
        Part::RangedAttack => "ranged_attack",
        Part::Tough => "tough",
        Part::Heal => "heal",
        Part::Claim => "claim",
        _ => "move",
    }
}

/// Screeps type names of the structures the bot reads or orders.
const STRUCTURES: [(StructureType, &str); 19] = [
    (StructureType::Spawn, "spawn"),
    (StructureType::Extension, "extension"),
    (StructureType::Road, "road"),
    (StructureType::Wall, "constructedWall"),
    (StructureType::Rampart, "rampart"),
    (StructureType::Controller, "controller"),
    (StructureType::Link, "link"),
    (StructureType::Storage, "storage"),
    (StructureType::Tower, "tower"),
    (StructureType::Observer, "observer"),
    (StructureType::PowerSpawn, "powerSpawn"),
    (StructureType::Extractor, "extractor"),
    (StructureType::Lab, "lab"),
    (StructureType::Terminal, "terminal"),
    (StructureType::Container, "container"),
    (StructureType::Nuker, "nuker"),
    (StructureType::Factory, "factory"),
    (StructureType::Portal, "portal"),
    (StructureType::KeeperLair, "keeperLair"),
];

fn structure_type(s: &str) -> Option<StructureType> {
    STRUCTURES.iter().find(|x| x.1 == s).map(|x| x.0)
}

fn structure_name(t: StructureType) -> Option<&'static str> {
    STRUCTURES.iter().find(|x| x.0 == t).map(|x| x.1)
}

const USER: &str = "u1";
/// Planner steps per tick. Fixed, not timed, so a run is the same on every machine.
const PLANNER_STEPS: u32 = 5;

fn num(d: &Doc, k: &str) -> f64 {
    d.get(k).and_then(Val::as_f64).unwrap_or(0.0)
}

fn text<'a>(d: &'a Doc, k: &str) -> &'a str {
    d.get(k).and_then(Val::as_str).unwrap_or("")
}

fn stored(d: &Doc) -> u32 {
    d.get("store")
        .and_then(Val::as_obj)
        .and_then(|s| s.get("energy"))
        .and_then(Val::as_f64)
        .unwrap_or(0.0) as u32
}

fn capacity(d: &Doc) -> u32 {
    d.get("storeCapacityResource")
        .and_then(Val::as_obj)
        .and_then(|s| s.get("energy"))
        .and_then(Val::as_f64)
        .or_else(|| d.get("storeCapacity").and_then(Val::as_f64))
        .unwrap_or(0.0) as u32
}

fn position(x: u8, y: u8, room: RoomName) -> Option<Position> {
    Some(Position::new(RoomCoordinate::new(x).ok()?, RoomCoordinate::new(y).ok()?, room))
}

fn doc_position(d: &Doc, room: RoomName) -> Option<Position> {
    position(num(d, "x") as u8, num(d, "y") as u8, room)
}

/// The jobs of rustedscreep-wasm's tick that a single room without neighbours uses, in its order.
#[derive(Default)]
struct Bot {
    snap: Snapshot,
    movement: Movement,
    spawner: Spawner,
    mining: Mining,
    hauling: Hauling,
    upgrading: Upgrading,
    opening: Opening,
    placement: Placement,
    planner: Planner,
    buffer: IntentBuffer,
    act_log: ActLog,
    ids: HashMap<ObjectKey, Id>,
    read_rooms: Vec<RoomName>,
    sites: Option<usize>,
    repair_roads: Vec<ObjectKey>,
    faults: BTreeMap<String, u64>,
    counts: BTreeMap<&'static str, u64>,
    events: Vec<String>,
    digest: Option<DefaultHasher>,
}

impl Bot {
    fn check(faults: &mut BTreeMap<String, u64>, job: &str, r: Result<(), Fault>) {
        if let Err(f) = r {
            *faults.entry(format!("{job}: {}", f.what)).or_default() += 1;
        }
    }

    fn key(&mut self, id: &str) -> Option<ObjectKey> {
        let key = parse_key(id);
        self.ids.insert(key, Id::try_from_str(id)?);
        Some(key)
    }

    fn push_structure(&mut self, id: &str, kind: StructureType, pos: Position) -> Option<(StructureHandle, usize)> {
        let key = self.key(id)?;
        let h = self.snap.structures.push(key, || Ok(StructureStatic { kind, pos })).ok()?;
        Some((h, self.snap.structures.len() - 1))
    }

    fn push_object(&mut self, id: &str, kind: ObjectKind, pos: Position, row: ObjectRow) {
        if let Some(key) = self.key(id) {
            let _ = self.snap.objects.push(key, || Ok(ObjectStatic { kind, pos }), row);
        }
    }

    fn push_creep(&mut self, d: &Doc, row: CreepRow, store: CreepStore, age_time: u64, gt: u32) {
        let Some(key) = d.id().and_then(|id| self.key(id)) else { return };
        let creeps = &mut self.snap.creeps;
        if creeps.push_named(key, row, || CreepName::parse(text(d, "name").as_bytes())).is_err() {
            return;
        }
        let i = creeps.len() - 1;
        if row.my && !row.spawning {
            creeps.set_store(i, store);
            // `ageTime` is set only once the creep has left the spawn.
            if age_time > 0 {
                creeps.set_death(i, (age_time as u32).max(gt));
            }
        }
    }

    fn read_hot(&mut self, hot: &HotRoomState, room: RoomName, gt: u32) {
        let mut energy = RoomEnergy::default();
        for i in 0..hot.spawns.len() {
            energy.available += hot.spawns.energy[i] as u32;
            energy.capacity += hot.spawns.energy_cap[i] as u32;
        }
        let (mut ctrl, mut state) = (Controller::Absent, ControllerState::default());
        if let Some(c) = &hot.controller {
            ctrl = if c.user.is_some() { Controller::Mine { level: c.level } } else { Controller::Neutral };
            state.progress = c.progress as u32;
            state.downgrade_ticks = c.downgrade_time.saturating_sub(u64::from(gt)) as u32;
            if let Some(p) = position(c.x, c.y, room) {
                self.push_structure(c.id.as_str(), StructureType::Controller, p);
            }
        }
        let r = self.snap.rooms.push(room, ctrl);
        self.snap.rooms.set_controller_state(r, state);
        self.snap.rooms.set_energy(r, energy);
        if gt % UPKEEP_MMO.read_ticks == 0 {
            self.snap.rooms.set_upkeep_read(r);
        }
        for i in 0..hot.sources.len() {
            if let Some(p) = position(hot.sources.x[i], hot.sources.y[i], room) {
                let row = ObjectRow {
                    amount: hot.sources.energy[i] as u32,
                    total: hot.sources.energy_cap[i] as u32,
                    hits: 0,
                };
                self.push_object(hot.sources.ids[i].as_str(), ObjectKind::Source, p, row);
            }
        }
        for i in 0..hot.spawns.len() {
            let Some(p) = position(hot.spawns.x[i], hot.spawns.y[i], room) else { continue };
            if let Some((h, row)) = self.push_structure(hot.spawns.ids[i].as_str(), StructureType::Spawn, p) {
                let free = (hot.spawns.energy_cap[i] - hot.spawns.energy[i]).max(0.0) as u32;
                self.snap.structures.set_free_energy(row, free);
                self.snap.spawns.push(h, row as u32, hot.spawns.spawning[i]);
            }
        }
        let c = &hot.creeps;
        for i in 0..c.len() {
            let Some(pos) = position(c.x[i], c.y[i], room) else { continue };
            let row = CreepRow {
                pos,
                my: c.user[i].as_str() == USER,
                spawning: c.spawning[i],
                fatigue: c.fatigue[i] as u32,
            };
            let store = CreepStore {
                energy: c.energy[i] as u32,
                capacity: c.energy_cap[i] as u32,
                ..Default::default()
            };
            self.push_creep(&c.raw_docs[i], row, store, c.age_time[i], gt);
        }
    }

    fn read_docs(&mut self, objects: &[DocRef], room: RoomName, gt: u32) {
        let mut energy = RoomEnergy::default();
        let (mut ctrl, mut state) = (Controller::Absent, ControllerState::default());
        for d in objects {
            match text(d, "type") {
                "controller" => {
                    ctrl = if text(d, "user") == USER {
                        Controller::Mine { level: num(d, "level") as u8 }
                    } else {
                        Controller::Neutral
                    };
                    state.progress = num(d, "progress") as u32;
                    state.downgrade_ticks = (num(d, "downgradeTime") as u64).saturating_sub(u64::from(gt)) as u32;
                }
                "spawn" | "extension" if text(d, "user") == USER => {
                    energy.available += stored(d);
                    energy.capacity += capacity(d);
                }
                _ => {}
            }
        }
        let upkeep = gt % UPKEEP_MMO.read_ticks == 0;
        let r = self.snap.rooms.push(room, ctrl);
        self.snap.rooms.set_controller_state(r, state);
        self.snap.rooms.set_energy(r, energy);
        if upkeep {
            self.snap.rooms.set_upkeep_read(r);
        }
        for d in objects {
            let (Some(id), Some(pos)) = (d.id(), doc_position(d, room)) else { continue };
            let kind = text(d, "type");
            let mine = text(d, "user") == USER;
            let whole = |amount: u32| ObjectRow { amount, ..Default::default() };
            let hits = num(d, "hits") as u32;
            match kind {
                "source" => {
                    let row = ObjectRow {
                        amount: num(d, "energy") as u32,
                        total: num(d, "energyCapacity") as u32,
                        hits: 0,
                    };
                    self.push_object(id, ObjectKind::Source, pos, row);
                }
                "constructionSite" if mine => {
                    if let Some(t) = structure_type(text(d, "structureType")) {
                        let row = ObjectRow {
                            amount: num(d, "progress") as u32,
                            total: num(d, "progressTotal") as u32,
                            hits: 0,
                        };
                        self.push_object(id, ObjectKind::Site(t), pos, row);
                    }
                }
                "energy" => {
                    let res = text(d, "resourceType");
                    if res.is_empty() || res == "energy" {
                        self.push_object(id, ObjectKind::Energy, pos, whole(num(d, "energy") as u32));
                    }
                }
                "tombstone" => self.push_object(id, ObjectKind::Tombstone, pos, whole(stored(d))),
                "ruin" => self.push_object(id, ObjectKind::Ruin, pos, whole(stored(d))),
                "container" => {
                    let row = ObjectRow { amount: stored(d), total: 0, hits };
                    self.push_object(id, ObjectKind::Container, pos, row);
                }
                "road" if upkeep || self.repair_roads.contains(&parse_key(id)) => {
                    let row = ObjectRow { amount: 0, total: num(d, "hitsMax") as u32, hits };
                    self.push_object(id, ObjectKind::Road, pos, row);
                }
                "creep" => {
                    let spawning = matches!(d.get("spawning"), Some(Val::Bool(true) | Val::Obj(_)));
                    let row = CreepRow { pos, my: mine, spawning, fatigue: num(d, "fatigue") as u32 };
                    let store = CreepStore { energy: stored(d), capacity: capacity(d), ..Default::default() };
                    self.push_creep(d, row, store, num(d, "ageTime") as u64, gt);
                }
                _ if mine => {
                    let Some(t) = structure_type(kind) else { continue };
                    let Some((h, row)) = self.push_structure(id, t, pos) else { continue };
                    let free = capacity(d).saturating_sub(stored(d));
                    match t {
                        StructureType::Spawn => {
                            self.snap.structures.set_free_energy(row, free);
                            let busy = matches!(d.get("spawning"), Some(Val::Obj(_)));
                            self.snap.spawns.push(h, row as u32, busy);
                        }
                        StructureType::Extension => self.snap.structures.set_free_energy(row, free),
                        StructureType::Tower => {
                            self.snap.structures.set_free_energy(row, free);
                            self.snap.towers.push(h, row as u32, stored(d));
                        }
                        StructureType::Rampart => self.snap.structures.set_hits(row, hits),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// The structures, own sites and deposits movement plans around. A hot room holds no object the
    /// stored snapshot lacks (else it would not be hot), so the snapshot is right in both modes.
    fn scan(movement: &mut Movement, w: &World, room: RoomName) {
        let Some(snap) = w.rooms.get(&room.to_string()) else { return };
        let found = snap.objects.iter().filter_map(|d| {
            let mine = text(d, "user") == USER;
            let foot = match text(d, "type") {
                "constructionSite" if mine => site_footprint(structure_type(text(d, "structureType"))?),
                "deposit" => Some(Footprint::Blocked),
                t => {
                    let public = matches!(d.get("isPublic"), Some(Val::Bool(true)));
                    structure_footprint(structure_type(t)?, mine, public)
                }
            }?;
            Some((Tile::of(doc_position(d, room)?), foot))
        });
        movement.set_objects(room, found);
    }

    /// Movement's first reads. A room is only tracked while an own creep is in it, so this has to
    /// run every tick: on the first tick there is no creep yet, and terrain given then is refused.
    fn read_first(&mut self, w: &World) {
        self.movement.first_reads(&MOVEMENT_MMO, &mut self.read_rooms);
        for &room in &self.read_rooms {
            let name = room.to_string();
            let Some(t) = w.terrain.get(&name) else { continue };
            let mut raw = [0u8; 2500];
            for (i, cell) in raw.iter_mut().enumerate() {
                *cell = t.at(i % 50, i / 50);
            }
            if !self.movement.set_terrain(room, &raw) {
                *self.faults.entry("terrain refused".into()).or_default() += 1;
                continue;
            }
            let statics = w.rooms.get(&name).map_or(&[][..], |s| &s.objects[..]).iter();
            let statics = statics.filter(|d| matches!(text(d, "type"), "source" | "mineral"));
            let tiles: Vec<Tile> = statics.filter_map(|d| doc_position(d, room)).map(Tile::of).collect();
            self.movement.set_statics(room, tiles);
            Self::scan(&mut self.movement, w, room);
        }
    }

    fn view(planner: &Planner, room: RoomName) -> PlanView<'_> {
        match planner.status(room) {
            Status::Ready(plan) => PlanView::Ready(plan),
            Status::Failed(_) => PlanView::Fallback,
            Status::None | Status::Planning(_) => PlanView::Waiting,
        }
    }

    fn decide(&mut self, w: &World, gt: u32) {
        let mut commit = Commit::default();
        let c = &mut commit;
        self.movement.begin(&self.snap, &MOVEMENT_MMO);
        self.movement.set_cache(&MOVEMENT_MMO, &CACHE_MMO);
        self.buffer.begin(&self.snap);
        self.act_log.begin(gt);
        self.spawner.begin(&self.snap, &SPAWN_MMO);
        self.opening.begin(&self.snap);
        self.mining.begin(&self.snap);
        self.hauling.begin(&self.snap);
        self.upgrading.begin(&self.snap);
        self.placement.begin(&self.snap);
        let sites = self.snap.objects.kinds().iter().filter(|k| matches!(k, ObjectKind::Site(_))).count();
        if self.sites.is_some_and(|n| n != sites) {
            for i in 0..self.opening.room_count() {
                if let Some(room) = self.opening.room_name(i) {
                    self.movement.invalidate(room);
                }
            }
        }
        self.sites = Some(sites);
        self.planner.no_record();
        self.planner.begin(&self.snap, &self.movement);

        // Critical.
        self.read_first(w);
        let Self {
            snap, movement, spawner, mining, hauling, upgrading, opening, placement, planner, buffer, faults, ..
        } = self;
        for unit in 0..mining.room_count() {
            let room = mining.room_name(unit);
            let cap = room.and_then(|r| opening.cap(r));
            let refused = room.map_or(&[][..], |r| placement.refused_tiles(r));
            let container = HAULING_MMO.place_container.then_some(HAULING_MMO.container_level);
            let r = mining.plan_room(
                unit, snap, movement, spawner, buffer, &MINING_MMO, &LINK_MMO, &MOVEMENT_MMO, &SPAWN_MMO, cap,
                refused, container, c,
            );
            Self::check(faults, "mining", r);
        }
        for unit in 0..hauling.room_count() {
            let room = hauling.room_name(unit);
            let cap = room.and_then(|r| opening.cap(r));
            let mined = room.map_or(&[][..], |r| mining.mined(r));
            let r = hauling.plan_room(
                unit, snap, movement, spawner, buffer, &HAULING_MMO, &MOVEMENT_MMO, &SPAWN_MMO,
                room.and_then(|r| mining.plan(r)), mined, cap, c,
            );
            Self::check(faults, "hauling", r);
        }
        upgrading.select(|r| mining.plan(r).is_some_and(|p| p.controller_store) || !mining.receivers(r).is_empty());
        for unit in 0..upgrading.unit_count() {
            let room = upgrading.unit_room(unit);
            let crew = room.map_or(Crew::default(), |r| Crew {
                miners: mining.stats(r).map_or(0, |s| s.miners),
                haulers: hauling.stats(r).map_or(0, |s| s.haulers),
            });
            let r = upgrading.plan_room(
                unit, snap, movement, spawner, &UPGRADING_MMO, &MOVEMENT_MMO, &SPAWN_MMO,
                room.and_then(|r| mining.plan(r)),
                room.map_or(&[][..], |r| mining.receivers(r)),
                room.and_then(|r| hauling.plan(r)),
                crew,
                room.and_then(|r| opening.plan(r)),
                room.and_then(|r| opening.cap(r)),
                c,
            );
            Self::check(faults, "upgrading", r);
        }
        for unit in 0..opening.room_count() {
            let room = opening.room_name(unit);
            let haul = room.map(|r| hauling.view(r)).unwrap_or_default();
            let upgrade = room.map(|r| upgrading.view(r)).unwrap_or_default();
            let r = opening.plan_room(
                unit, snap, movement, spawner, buffer, &OPENING_MMO, &REPAIR_MMO, &UPKEEP_MMO, &MOVEMENT_MMO,
                HAULING_MMO.tower_refill_min,
                room.map_or(&[][..], |r| mining.mined(r)),
                room.map_or(&[][..], |r| mining.mine_tiles(r)),
                room.map_or(&[][..], |r| mining.receivers(r)),
                &haul, &upgrade, c,
            );
            Self::check(faults, "opening", r);
        }
        spawner.close(snap, true);
        for unit in 0..spawner.rooms().len() as u32 {
            let r = spawner.plan_room(snap, unit, c);
            Self::check(faults, "spawn", r);
        }

        // Standard.
        for unit in 0..opening.room_count() {
            let r = opening.work_room(unit, snap, movement, buffer, &MOVEMENT_MMO, c);
            Self::check(faults, "opening work", r);
        }
        for unit in 0..hauling.work_count() {
            let r = hauling.work_room(unit, snap, movement, buffer, &MOVEMENT_MMO, c);
            Self::check(faults, "hauling work", r);
        }
        for unit in 0..upgrading.work_count() {
            let room = upgrading.work_room_name(unit);
            let taken = room.map_or(&[][..], |r| opening.taken(r));
            let hauled = room.map_or(&[][..], |r| hauling.view(r).taken);
            let r = upgrading.work_room(unit, snap, movement, buffer, &MOVEMENT_MMO, taken, hauled, c);
            Self::check(faults, "upgrading work", r);
        }
        movement.rescans(&MOVEMENT_MMO, &mut self.read_rooms);
        for &room in &self.read_rooms {
            Self::scan(movement, w, room);
        }

        // Optional.
        for _ in 0..PLANNER_STEPS {
            if !planner.busy() {
                break;
            }
            planner.step(Params::from_config(&PLANNER_MMO));
        }
        for unit in 0..placement.room_count() {
            let Some(room) = placement.room_name(unit) else { continue };
            let view = Self::view(planner, room);
            match view {
                PlanView::Ready(plan) => {
                    let walls = plan.layout.items.iter().filter(|i| i.kind == StructureType::Wall);
                    opening.set_plan_walls(room, walls.map(|i| i.tile));
                }
                PlanView::Off | PlanView::Fallback => opening.set_plan_walls(room, std::iter::empty()),
                PlanView::Waiting => {}
            }
            let r = placement.plan_room(
                unit, snap, movement, &MOVEMENT_MMO, OPENING_MMO.place_extensions, mining.container_needs(room),
                mining.link_needs(room), view, &PLANNER_MMO, c,
            );
            Self::check(faults, "placement", r);
        }
        let caps = ShoveCaps::from_cpu_left([f64::from(snap.tick.tick_limit); 3]);
        movement.resolve(snap, buffer, &MOVEMENT_MMO, caps, c);
        self.repair_roads.clear();
        self.repair_roads.extend_from_slice(opening.upkeep_reads().0);
        for (room, ev) in opening.drain_events() {
            self.events.push(format!("t={gt} {room} {ev:?}"));
        }
    }

    fn issue(&mut self) -> UserIntents {
        let mut out = UserIntents::default();
        for i in 0..self.spawner.orders().len() {
            let order = &self.spawner.orders()[i];
            let Some(id) = self.snap.structures.key_of(order.spawn).and_then(|k| self.ids.get(&k)) else { continue };
            let mut p = Obj::new();
            p.set(atom!("name"), Val::str(order.name.as_str()));
            let body = order.body.parts().iter().map(|&p| Val::str(part_to_str(p)));
            p.set(atom!("body"), Val::Arr(body.collect()));
            out.objects.entry(id.as_str().to_string()).or_default().insert("createCreep".into(), p);
            *self.counts.entry("createCreep").or_default() += 1;
            self.spawner.record(i, Outcome::Ok, &SPAWN_MMO);
        }
        for i in 0..self.placement.destroys().len() {
            let order = self.placement.destroys()[i];
            let key = match order.target {
                DestroyTarget::Structure(row) => {
                    self.snap.structures.handles().get(row).and_then(|&h| self.snap.structures.key_of(h))
                }
                DestroyTarget::Object(row) => {
                    self.snap.objects.handles().get(row).and_then(|&h| self.snap.objects.key_of(h))
                }
            };
            if let Some(id) = key.and_then(|k| self.ids.get(&k)) {
                let mut p = Obj::new();
                p.set(atom!("roomName"), Val::str(order.room.to_string().as_str()));
                p.set(atom!("id"), Val::str(id.as_str()));
                let room = out.rooms.entry(order.room.to_string()).or_default();
                room.entry("destroyStructure".into()).or_default().push(p);
                *self.counts.entry("destroyStructure").or_default() += 1;
            }
            self.placement.record_destroy(i, Outcome::Ok);
        }
        for i in 0..self.placement.orders().len() {
            let order = self.placement.orders()[i];
            let Some(kind) = structure_name(order.kind) else { continue };
            let mut p = Obj::new();
            p.set(atom!("roomName"), Val::str(order.room.to_string().as_str()));
            p.set(atom!("x"), Val::Num(f64::from(order.tile.x())));
            p.set(atom!("y"), Val::Num(f64::from(order.tile.y())));
            p.set(atom!("structureType"), Val::str(kind));
            if order.kind == StructureType::Spawn {
                p.set(atom!("name"), Val::str(format!("Spawn{}", self.snap.spawns.len() + 1).as_str()));
            }
            let room = out.rooms.entry(order.room.to_string()).or_default();
            room.entry("createConstructionSite".into()).or_default().push(p);
            *self.counts.entry("createConstructionSite").or_default() += 1;
            self.placement.record(i, Outcome::Ok);
        }

        let Self { snap, ids, counts, faults, buffer, act_log, .. } = self;
        let energy = atom!("energy");
        buffer.issue(act_log, |issue| {
            let row = issue.actor as usize;
            let creep = |h| snap.creeps.key_of(h).and_then(|k| ids.get(&k)).copied();
            let object = |h| snap.objects.key_of(h).and_then(|k| ids.get(&k)).copied();
            let structure = |h| snap.structures.key_of(h).and_then(|k| ids.get(&k)).copied();
            let actor = creep(*snap.creeps.handles().get(row)?)?;
            let store = snap.creeps.stores().get(row).copied().unwrap_or_default();
            let room_left = store.capacity.saturating_sub(store.energy);
            // The game API fills in a missing amount with the most that fits; the engine does not.
            let (name, intent) = match issue.intent {
                CreepIntent::Move { direction } => ("move", TypedIntent::Move { actor, direction: dir_to_u8(direction) }),
                CreepIntent::Harvest { target } => ("harvest", TypedIntent::Harvest { actor, target: object(target)? }),
                CreepIntent::Build { target } => ("build", TypedIntent::Build { actor, target: object(target)? }),
                CreepIntent::Pickup { target } => ("pickup", TypedIntent::Pickup { actor, target: object(target)? }),
                CreepIntent::Repair { target } => ("repair", TypedIntent::Repair { actor, target: structure(target)? }),
                CreepIntent::RepairObject { target } => ("repair", TypedIntent::Repair { actor, target: object(target)? }),
                CreepIntent::UpgradeController { target } => {
                    ("upgradeController", TypedIntent::UpgradeController { actor, target: structure(target)? })
                }
                CreepIntent::Transfer { target, resource: ResourceType::Energy, amount } => {
                    let (target, free) = match target {
                        Target::Structure(h) => {
                            let free = snap.structures.row_of(h).and_then(|r| snap.structures.free_energy().get(r));
                            (structure(h)?, free.copied().unwrap_or(0))
                        }
                        Target::Object(h) => {
                            let held = snap.objects.row_of(h).and_then(|r| snap.objects.amounts().get(r));
                            (object(h)?, CONTAINER_CAPACITY.saturating_sub(held.copied().unwrap_or(0)))
                        }
                        Target::Creep(h) => {
                            let s = snap.creeps.row_of(h).and_then(|r| snap.creeps.stores().get(r)).copied()?;
                            (creep(h)?, s.capacity.saturating_sub(s.energy))
                        }
                    };
                    let amount = f64::from(amount.unwrap_or(store.energy.min(free)));
                    ("transfer", TypedIntent::Transfer { actor, target, resource: energy.clone(), amount })
                }
                CreepIntent::WithdrawObject { target, resource: ResourceType::Energy, amount } => {
                    let held = snap.objects.row_of(target).and_then(|r| snap.objects.amounts().get(r)).copied()?;
                    let amount = f64::from(amount.unwrap_or(held.min(room_left)));
                    let target = object(target)?;
                    ("withdraw", TypedIntent::Withdraw { actor, target, resource: energy.clone(), amount })
                }
                CreepIntent::Drop { resource: ResourceType::Energy, amount } => {
                    let amount = f64::from(amount.unwrap_or(store.energy));
                    ("drop", TypedIntent::Drop { actor, resource: energy.clone(), amount })
                }
                // Reported, never dropped in silence.
                other => {
                    *faults.entry(format!("intent not wired: {other:?}")).or_default() += 1;
                    return None;
                }
            };
            out.typed.push(intent);
            *counts.entry(name).or_default() += 1;
            Some(Outcome::Ok)
        });
        out
    }

    fn hash_state(&mut self) {
        let Some(h) = self.digest.as_mut() else { return };
        let s = &self.snap;
        s.tick.time.hash(h);
        if std::env::var_os("RSB_TRACE").is_some() {
            let creeps: Vec<_> = s
                .creeps
                .positions()
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let key = s.creeps.key_of(s.creeps.handles()[i]).map_or(0, |k| k.0);
                    (key & 0xffff, p.x().u8(), p.y().u8(), s.creeps.fatigue()[i], s.creeps.stores()[i].energy)
                })
                .collect();
            eprintln!(
                "{} src/obj={:?} free={:?} ctrl={:?} creeps={creeps:?}",
                s.tick.time,
                s.objects.amounts(),
                s.structures.free_energy(),
                s.rooms.controller_states().iter().map(|c| (c.progress, c.downgrade_ticks)).collect::<Vec<_>>(),
            );
        }
        for (i, p) in s.creeps.positions().iter().enumerate() {
            (p.x().u8(), p.y().u8(), s.creeps.fatigue()[i], s.creeps.stores()[i].energy).hash(h);
        }
        s.objects.amounts().hash(h);
        s.structures.free_energy().hash(h);
        for c in s.rooms.controller_states() {
            (c.progress, c.downgrade_ticks).hash(h);
        }
    }

    fn tick(&mut self, w: &World, home: &str, room: RoomName) -> UserIntents {
        let gt = w.game_time() as u32;
        self.snap.begin(TickContext::from_raw(gt, 100, 500.0, 10_000));
        self.ids.clear();
        if let Some(hot) = w.hot_rooms.get(home) {
            *self.counts.entry("(ticks read from the hot room)").or_default() += 1;
            self.read_hot(hot, room, gt);
        } else if let Some(s) = w.rooms.get(home) {
            self.read_docs(&s.objects, room, gt);
        }
        self.snap.finish();
        self.hash_state();
        self.decide(w, gt);
        self.issue()
    }
}

struct SyncBot(Mutex<Bot>);
// The bench runs `TickEngine::new(1, ..)`: P1 calls the bot on this thread only.
unsafe impl Send for SyncBot {}
unsafe impl Sync for SyncBot {}

/// `krebs bench --world 2x2 --seed <seed>`'s world: same map, same room, same controller and spawn.
fn bench_world(seed: u64) -> (World, String) {
    let mut world = World::new(Policy::new(seed, engine::policy::Compat::Private));
    let options =
        MapGenOptions { width: 2, height: 2, seed, portals: false, threads: util::sys::physical_cores() };
    let rooms = generate_world(&mut world, &options).expect("mapgen");
    let has_controller = |r: &&String| {
        world.rooms.get(*r).is_some_and(|s| s.objects.iter().any(|d| text(d, "type") == "controller"))
    };
    let home = rooms.iter().find(has_controller).unwrap_or(&rooms[0]).clone();

    let mut user = UserState::new(USER.into(), "Bench0".into(), 100, world.policy.vclock.now_ms());
    Arc::make_mut(&mut user.code_modules).insert("main".into(), "// native".into());
    world.users.insert(USER.into(), user);
    world.index.presence.entry(USER.into()).or_default().insert(home.clone());

    let mut docs = world.rooms[&home].objects.clone();
    let mut at = (25.0, 25.0);
    for d in &mut docs {
        if text(d, "type") == "controller" {
            let mut o = d.obj.clone();
            o.set(atom!("user"), Val::str(USER));
            o.set(atom!("level"), Val::Num(1.0));
            o.set(atom!("progress"), Val::Num(0.0));
            o.set(atom!("downgradeTime"), Val::Num(20_000.0));
            at = (num(d, "x"), num(d, "y"));
            *d = Doc::new(d.seq, o);
        }
    }
    let sid = world.ids.next_id();
    let seq = world.ids.next_seq();
    let energy = || {
        let mut o = Obj::new();
        o.set(atom!("energy"), Val::Num(300.0));
        Val::Obj(o)
    };
    let mut sp = Obj::new();
    sp.set(atom!("_id"), Val::str(sid.as_str()));
    sp.set(atom!("type"), Val::str("spawn"));
    sp.set(atom!("name"), Val::str("Spawn1"));
    sp.set(atom!("user"), Val::str(USER));
    sp.set(atom!("room"), Val::str(home.as_str()));
    sp.set(atom!("x"), Val::Num((at.0 - 1.0).max(2.0)));
    sp.set(atom!("y"), Val::Num(at.1));
    sp.set(atom!("hits"), Val::Num(5000.0));
    sp.set(atom!("hitsMax"), Val::Num(5000.0));
    sp.set(atom!("store"), energy());
    sp.set(atom!("storeCapacityResource"), energy());
    docs.push(Doc::new(seq, sp));
    world.index.object_room.insert(sid.to_string(), home.clone());
    world.rooms.insert(home.clone(), Arc::new(RoomSnapshot::new(home.clone(), docs)));
    let _ = world.publish_view();
    (world, home)
}

fn run(hot: bool, seed: u64, ticks: u64, every: u64, digest: bool) {
    let (mut world, home) = bench_world(seed);
    let room: RoomName = home.parse().expect("room name");
    let mut engine = TickEngine::new(1, None);
    engine.publish_view = !hot;
    let bot = SyncBot(Mutex::new(Bot { digest: digest.then(DefaultHasher::new), ..Default::default() }));
    let mode = if hot { "hot" } else { "vanilla" };

    let mut phase = [0u64; 6];
    let mut step = |world: &mut World, phase: &mut [u64; 6]| {
        let shared = &bot;
        let s = engine.step(world, Vec::new(), |w, job| RunOutput {
            user_id: job.user_id.clone(),
            intents: shared.0.lock().unwrap().tick(w, &home, room),
            runner_mode: mode.into(),
            ..Default::default()
        });
        for (p, ns) in phase.iter_mut().zip([s.p1_ns, s.p2_ns, s.p3_ns, s.p4_ns, s.p5_ns, s.p6_ns]) {
            *p += ns;
        }
    };
    // As `krebs bench`: 20 ticks before the clock starts.
    for _ in 0..20u64.min(ticks) {
        step(&mut world, &mut phase);
    }
    phase = [0; 6];
    let mut measured = Duration::ZERO;
    let mut done = 0;
    while done < ticks {
        let n = every.min(ticks - done);
        let t0 = Instant::now();
        for _ in 0..n {
            step(&mut world, &mut phase);
        }
        let took = t0.elapsed();
        measured += took;
        done += n;
        let (level, progress, creeps) = match world.hot_rooms.get(&home) {
            Some(h) => {
                let c = h.controller.as_ref();
                (c.map_or(0, |c| c.level), c.map_or(0.0, |c| c.progress), h.creeps.len())
            }
            None => {
                let s = &world.rooms[&home];
                let count = s.objects.iter().filter(|d| text(d, "type") == "creep").count();
                let c = s.objects.iter().find(|d| text(d, "type") == "controller");
                (s.controller_level, c.map_or(0.0, |d| num(d, "progress")), count)
            }
        };
        println!(
            "  tick {done}/{ticks}: {:.0} tps ({:.1} us/t), RCL {level} prog={progress:.0}, creeps={creeps}",
            n as f64 / took.as_secs_f64(),
            took.as_secs_f64() * 1e6 / n as f64,
        );
    }
    drop(step);
    world.flush_all_hot_rooms();
    let bot = bot.0.into_inner().unwrap();
    let per = |i: usize| phase[i] as f64 / 1e3 / ticks as f64;
    println!(
        "measured {mode}: {ticks} ticks = {:.0} ticks/s ({:.1} us/tick); P1 {:.1} P2 {:.1} P3 {:.1} P4 {:.1} P5 {:.1} P6 {:.1} us",
        ticks as f64 / measured.as_secs_f64(),
        measured.as_secs_f64() * 1e6 / ticks as f64,
        per(0), per(1), per(2), per(3), per(4), per(5),
    );
    println!("  intents: {:?}", bot.counts);
    println!("  faults: {:?}", bot.faults);
    println!("  events: {:?}", bot.events);
    let mut kinds: BTreeMap<String, u32> = BTreeMap::new();
    for d in &world.rooms[&home].objects {
        *kinds.entry(text(d, "type").to_string()).or_default() += 1;
    }
    println!("  objects: {kinds:?}");
    if let Some(h) = bot.digest {
        println!("  digest: {:016x}", h.finish());
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let value = |name: &str, or: u64| {
        let i = args.iter().position(|a| a == name);
        i.and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(or)
    };
    let flag = |name: &str| args.iter().any(|a| a == name);
    let ticks = value("--ticks", 5000);
    run(flag("--hot"), value("--seed", 1), ticks, value("--every", 500).max(1), flag("--digest"));
}
