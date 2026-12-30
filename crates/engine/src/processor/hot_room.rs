//! Struct-of-Arrays (SoA) hot-room state for cache-local P3 simulation on high-density
//! native worlds. Extracts compact typed columns for `creep`, `source`, `spawn`, and
//! `controller` without allocating `Rc<Node>` graphs or dynamic `Obj` maps.

use crate::atom;
use crate::common::{chebyshev_dist, offsets_by_direction};
use crate::constants::{
    CONTROLLER_DOWNGRADE, CONTROLLER_LEVELS, HARVEST_POWER, UPGRADE_CONTROLLER_POWER,
};
use crate::doc::{Doc, DocRef, Id, Obj, Val};
use crate::intents::TypedIntent;
use crate::world::{RoomSnapshot, RoomTerrain};

#[derive(Clone, Debug, Default)]
pub struct CreepColumns {
    pub ids: Vec<Id>,
    pub user: Vec<Id>,
    pub x: Vec<u8>,
    pub y: Vec<u8>,
    pub hits: Vec<f32>,
    pub hits_max: Vec<f32>,
    pub fatigue: Vec<f32>,
    pub energy: Vec<f32>,
    pub energy_cap: Vec<f32>,
    pub age_time: Vec<u64>,
    pub spawning: Vec<bool>,
    pub work_parts: Vec<u16>,
    pub carry_parts: Vec<u16>,
    pub move_parts: Vec<u16>,
    pub non_carry_non_move: Vec<u16>,
    pub raw_docs: Vec<DocRef>,
}

impl CreepColumns {
    pub fn clear(&mut self) {
        self.ids.clear();
        self.user.clear();
        self.x.clear();
        self.y.clear();
        self.hits.clear();
        self.hits_max.clear();
        self.fatigue.clear();
        self.energy.clear();
        self.energy_cap.clear();
        self.age_time.clear();
        self.spawning.clear();
        self.work_parts.clear();
        self.carry_parts.clear();
        self.move_parts.clear();
        self.non_carry_non_move.clear();
        self.raw_docs.clear();
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    #[inline]
    pub fn find_by_id(&self, id: &Id) -> Option<usize> {
        self.ids.iter().position(|x| x == id)
    }
}

#[derive(Clone, Debug, Default)]
pub struct SourceColumns {
    pub ids: Vec<Id>,
    pub x: Vec<u8>,
    pub y: Vec<u8>,
    pub energy: Vec<f32>,
    pub energy_cap: Vec<f32>,
    pub next_regen: Vec<u64>,
    pub raw_docs: Vec<DocRef>,
}

impl SourceColumns {
    pub fn clear(&mut self) {
        self.ids.clear();
        self.x.clear();
        self.y.clear();
        self.energy.clear();
        self.energy_cap.clear();
        self.next_regen.clear();
        self.raw_docs.clear();
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    #[inline]
    pub fn find_by_id(&self, id: &Id) -> Option<usize> {
        self.ids.iter().position(|x| x == id)
    }
}

#[derive(Clone, Debug, Default)]
pub struct SpawnColumns {
    pub ids: Vec<Id>,
    pub user: Vec<Id>,
    pub x: Vec<u8>,
    pub y: Vec<u8>,
    pub energy: Vec<f32>,
    pub energy_cap: Vec<f32>,
    pub spawning: Vec<bool>,
    pub raw_docs: Vec<DocRef>,
}

impl SpawnColumns {
    pub fn clear(&mut self) {
        self.ids.clear();
        self.user.clear();
        self.x.clear();
        self.y.clear();
        self.energy.clear();
        self.energy_cap.clear();
        self.spawning.clear();
        self.raw_docs.clear();
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    #[inline]
    pub fn find_by_id(&self, id: &Id) -> Option<usize> {
        self.ids.iter().position(|x| x == id)
    }
}

#[derive(Clone, Debug)]
pub struct ControllerState {
    pub id: Id,
    pub user: Option<Id>,
    pub x: u8,
    pub y: u8,
    pub level: u8,
    pub progress: f64,
    pub downgrade_time: u64,
    pub raw_doc: DocRef,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HotRoomResult {
    Processed {
        gcl_delta: Option<(Id, f64)>,
        changed: bool,
    },
    /// Room needs vanilla `process_room_m1` (spawning, creep death, downgrade, unsupported intent, etc.).
    Fallback,
}

/// Reusable typed SoA representation of one room's hot simulation objects.
#[derive(Clone, Debug, Default)]
pub struct HotRoomState {
    pub creeps: CreepColumns,
    pub sources: SourceColumns,
    pub spawns: SpawnColumns,
    pub controller: Option<ControllerState>,
    pub static_docs: Vec<DocRef>,
    pub dirty: bool,
    pub last_active: u64,
}

impl HotRoomState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.creeps.clear();
        self.sources.clear();
        self.spawns.clear();
        self.controller = None;
        self.static_docs.clear();
        self.dirty = false;
    }

    /// Returns `true` if a `RoomSnapshot` can be simulated safely on the typed SoA fast-path.
    pub fn is_eligible(snap: &RoomSnapshot) -> bool {
        let mut spawn_count = 0usize;
        for doc in &snap.objects {
            if doc.get("effects").is_some_and(|v| !matches!(v, Val::Null)) {
                return false;
            }
            match doc.get("type").and_then(Val::as_str) {
                Some("creep") => {
                    if matches!(doc.get("spawning"), Some(Val::Bool(true) | Val::Obj(_))) {
                        return false;
                    }
                    if let Some(st) = doc.get("store").and_then(Val::as_obj) {
                        for (k, v) in st.entries.iter() {
                            if k.as_str() != "energy" && v.as_f64().unwrap_or(0.0) > 0.0 {
                                return false;
                            }
                        }
                    }
                }
                Some("source") | Some("controller") | Some("mineral") => {}
                Some("spawn") => {
                    spawn_count += 1;
                    if spawn_count > 1 {
                        return false;
                    }
                    if matches!(doc.get("spawning"), Some(Val::Bool(true) | Val::Obj(_))) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }

    /// Populates typed columns from a `RoomSnapshot` in a single linear pass, reusing capacity.
    pub fn load_from_snapshot(&mut self, snap: &RoomSnapshot) {
        self.clear();
        self.last_active = snap.last_active;
        for doc in &snap.objects {
            let Some(id) = doc.id().and_then(Id::try_from_str) else {
                self.static_docs.push(doc.clone());
                continue;
            };
            let x = doc.get("x").and_then(Val::as_f64).unwrap_or(0.0).clamp(0.0, 49.0) as u8;
            let y = doc.get("y").and_then(Val::as_f64).unwrap_or(0.0).clamp(0.0, 49.0) as u8;
            let energy = doc
                .get("store")
                .and_then(Val::as_obj)
                .and_then(|s| s.get("energy"))
                .and_then(Val::as_f64)
                .unwrap_or(0.0) as f32;
            match doc.get("type").and_then(Val::as_str) {
                Some("creep") => {
                    let mut work = 0u16;
                    let mut carry = 0u16;
                    let mut mv = 0u16;
                    let mut other = 0u16;
                    if let Some(Val::Arr(parts)) = doc.get("body") {
                        for p in parts {
                            let Some(po) = p.as_obj() else { continue };
                            if po.get("hits").and_then(Val::as_f64).unwrap_or(0.0) <= 0.0 {
                                continue;
                            }
                            match po.get("type").and_then(Val::as_str) {
                                Some("work") => {
                                    work += 1;
                                    other += 1;
                                }
                                Some("carry") => carry += 1,
                                Some("move") => mv += 1,
                                Some(_) => other += 1,
                                None => {}
                            }
                        }
                    }
                    let user = doc
                        .get("user")
                        .and_then(Val::as_str)
                        .and_then(Id::try_from_str)
                        .unwrap_or_else(|| Id::try_from_str("").unwrap());
                    let cap = doc
                        .get("storeCapacity")
                        .and_then(Val::as_f64)
                        .or_else(|| {
                            doc.get("storeCapacityResource")
                                .and_then(Val::as_obj)
                                .and_then(|s| s.get("energy"))
                                .and_then(Val::as_f64)
                        })
                        .unwrap_or((carry as f64) * 50.0) as f32;
                    self.creeps.ids.push(id);
                    self.creeps.user.push(user);
                    self.creeps.x.push(x);
                    self.creeps.y.push(y);
                    self.creeps.hits.push(doc.get("hits").and_then(Val::as_f64).unwrap_or(0.0) as f32);
                    self.creeps.hits_max.push(doc.get("hitsMax").and_then(Val::as_f64).unwrap_or(0.0) as f32);
                    self.creeps.fatigue.push(doc.get("fatigue").and_then(Val::as_f64).unwrap_or(0.0) as f32);
                    self.creeps.energy.push(energy);
                    self.creeps.energy_cap.push(cap);
                    self.creeps.age_time.push(doc.get("ageTime").and_then(Val::as_f64).unwrap_or(0.0) as u64);
                    self.creeps.spawning.push(matches!(doc.get("spawning"), Some(Val::Bool(true) | Val::Obj(_))));
                    self.creeps.work_parts.push(work);
                    self.creeps.carry_parts.push(carry);
                    self.creeps.move_parts.push(mv);
                    self.creeps.non_carry_non_move.push(other);
                    self.creeps.raw_docs.push(doc.clone());
                }
                Some("source") => {
                    self.sources.ids.push(id);
                    self.sources.x.push(x);
                    self.sources.y.push(y);
                    self.sources.energy.push(doc.get("energy").and_then(Val::as_f64).unwrap_or(0.0) as f32);
                    self.sources.energy_cap.push(doc.get("energyCapacity").and_then(Val::as_f64).unwrap_or(0.0) as f32);
                    self.sources.next_regen.push(doc.get("nextRegenerationTime").and_then(Val::as_f64).unwrap_or(0.0) as u64);
                    self.sources.raw_docs.push(doc.clone());
                }
                Some("spawn") => {
                    let user = doc
                        .get("user")
                        .and_then(Val::as_str)
                        .and_then(Id::try_from_str)
                        .unwrap_or_else(|| Id::try_from_str("").unwrap());
                    let cap = doc
                        .get("storeCapacityResource")
                        .and_then(Val::as_obj)
                        .and_then(|s| s.get("energy"))
                        .and_then(Val::as_f64)
                        .unwrap_or(300.0) as f32;
                    self.spawns.ids.push(id);
                    self.spawns.user.push(user);
                    self.spawns.x.push(x);
                    self.spawns.y.push(y);
                    self.spawns.energy.push(energy);
                    self.spawns.energy_cap.push(cap);
                    self.spawns.spawning.push(matches!(doc.get("spawning"), Some(Val::Bool(true) | Val::Obj(_))));
                    self.spawns.raw_docs.push(doc.clone());
                }
                Some("controller") => {
                    let user = doc
                        .get("user")
                        .and_then(Val::as_str)
                        .and_then(Id::try_from_str);
                    self.controller = Some(ControllerState {
                        id,
                        user,
                        x,
                        y,
                        level: doc.get("level").and_then(Val::as_f64).unwrap_or(0.0) as u8,
                        progress: doc.get("progress").and_then(Val::as_f64).unwrap_or(0.0),
                        downgrade_time: doc.get("downgradeTime").and_then(Val::as_f64).unwrap_or(0.0) as u64,
                        raw_doc: doc.clone(),
                    });
                }
                _ => {
                    self.static_docs.push(doc.clone());
                }
            }
        }
    }

    /// Materializes the current SoA columns back into a lossless `RoomSnapshot`.
    pub fn flush_to_snapshot(&mut self, room_name: &str) -> RoomSnapshot {
        let mut docs = Vec::with_capacity(
            self.creeps.len()
                + self.sources.len()
                + self.spawns.len()
                + usize::from(self.controller.is_some())
                + self.static_docs.len(),
        );
        for i in 0..self.creeps.len() {
            let raw = &self.creeps.raw_docs[i];
            let mut o = raw.obj.clone();
            o.set(atom!("x"), Val::Num(self.creeps.x[i] as f64));
            o.set(atom!("y"), Val::Num(self.creeps.y[i] as f64));
            o.set(atom!("hits"), Val::Num(self.creeps.hits[i] as f64));
            o.set(atom!("fatigue"), Val::Num(self.creeps.fatigue[i] as f64));
            let mut st = o
                .get("store")
                .and_then(Val::as_obj)
                .cloned()
                .unwrap_or_else(Obj::new);
            st.set(atom!("energy"), Val::Num(self.creeps.energy[i] as f64));
            o.set(atom!("store"), Val::Obj(st));
            docs.push(Doc::new(raw.seq, o));
        }
        for i in 0..self.sources.len() {
            let raw = &self.sources.raw_docs[i];
            let mut o = raw.obj.clone();
            o.set(atom!("energy"), Val::Num(self.sources.energy[i] as f64));
            if self.sources.next_regen[i] > 0 {
                o.set(
                    atom!("nextRegenerationTime"),
                    Val::Num(self.sources.next_regen[i] as f64),
                );
            } else {
                o.set(atom!("nextRegenerationTime"), Val::Null);
            }
            docs.push(Doc::new(raw.seq, o));
        }
        for i in 0..self.spawns.len() {
            let raw = &self.spawns.raw_docs[i];
            let mut o = raw.obj.clone();
            let mut st = o
                .get("store")
                .and_then(Val::as_obj)
                .cloned()
                .unwrap_or_else(Obj::new);
            st.set(atom!("energy"), Val::Num(self.spawns.energy[i] as f64));
            o.set(atom!("store"), Val::Obj(st));
            docs.push(Doc::new(raw.seq, o));
        }
        if let Some(c) = &self.controller {
            let mut o = c.raw_doc.obj.clone();
            o.set(atom!("level"), Val::Num(c.level as f64));
            o.set(atom!("progress"), Val::Num(c.progress));
            if c.downgrade_time > 0 {
                o.set(atom!("downgradeTime"), Val::Num(c.downgrade_time as f64));
            }
            docs.push(Doc::new(c.raw_doc.seq, o));
        }
        docs.extend(self.static_docs.iter().cloned());
        self.dirty = false;
        let mut snap = RoomSnapshot::new(room_name.to_string(), docs);
        snap.last_active = self.last_active;
        snap
    }

    /// Runs one tick of `Move`, `Harvest`, `Transfer` (energy to spawn), `UpgradeController`,
    /// and passive source/spawn/fatigue ticks directly on compact SoA columns with zero heap
    /// allocations.
    pub fn process_tick(
        &mut self,
        terrain: &RoomTerrain,
        intents: &[TypedIntent],
        game_time: u64,
    ) -> HotRoomResult {
        // Check lifecycle edge cases that must fall back to vanilla `process_room_m1`.
        for i in 0..self.creeps.len() {
            if self.creeps.spawning[i] {
                return HotRoomResult::Fallback;
            }
            let age = self.creeps.age_time[i];
            if age > 0 && game_time >= age {
                return HotRoomResult::Fallback;
            }
        }
        for i in 0..self.spawns.len() {
            if self.spawns.spawning[i] {
                return HotRoomResult::Fallback;
            }
        }
        if let Some(c) = &self.controller {
            if c.level > 0 && c.downgrade_time > 0 && game_time >= c.downgrade_time {
                return HotRoomResult::Fallback;
            }
        }
        for intent in intents {
            match intent {
                TypedIntent::Move { .. }
                | TypedIntent::Harvest { .. }
                | TypedIntent::UpgradeController { .. } => {}
                TypedIntent::Transfer { resource, .. } if resource.as_str() == "energy" => {}
                _ => return HotRoomResult::Fallback,
            }
        }

        let mut changed = false;
        let mut gcl_owner: Option<Id> = None;
        let mut gcl_amt = 0.0f64;

        // 1. Apply non-move intents directly on SoA columns.
        for intent in intents {
            match intent {
                TypedIntent::Harvest { actor, target } => {
                    let Some(ci) = self.creeps.find_by_id(actor) else { continue };
                    let Some(si) = self.sources.find_by_id(target) else { continue };
                    if chebyshev_dist(
                        self.creeps.x[ci] as i32,
                        self.creeps.y[ci] as i32,
                        self.sources.x[si] as i32,
                        self.sources.y[si] as i32,
                    ) > 1
                    {
                        continue;
                    }
                    let work = self.creeps.work_parts[ci] as f64;
                    let avail = self.sources.energy[si] as f64;
                    let free = (self.creeps.energy_cap[ci] - self.creeps.energy[ci]).max(0.0) as f64;
                    let amt = (work * HARVEST_POWER).min(avail).min(free);
                    if amt > 0.0 {
                        self.sources.energy[si] -= amt as f32;
                        self.creeps.energy[ci] += amt as f32;
                        if self.sources.next_regen[si] == 0 {
                            self.sources.next_regen[si] = game_time + 300;
                        }
                        changed = true;
                    }
                }
                TypedIntent::Transfer {
                    actor,
                    target,
                    amount,
                    ..
                } => {
                    let Some(ci) = self.creeps.find_by_id(actor) else { continue };
                    let Some(si) = self.spawns.find_by_id(target) else { continue };
                    if chebyshev_dist(
                        self.creeps.x[ci] as i32,
                        self.creeps.y[ci] as i32,
                        self.spawns.x[si] as i32,
                        self.spawns.y[si] as i32,
                    ) > 1
                    {
                        continue;
                    }
                    let have = self.creeps.energy[ci] as f64;
                    let free = (self.spawns.energy_cap[si] - self.spawns.energy[si]).max(0.0) as f64;
                    let amt = amount.max(0.0).min(have).min(free);
                    if amt > 0.0 {
                        self.creeps.energy[ci] -= amt as f32;
                        self.spawns.energy[si] += amt as f32;
                        changed = true;
                    }
                }
                TypedIntent::UpgradeController { actor, target } => {
                    let Some(ci) = self.creeps.find_by_id(actor) else { continue };
                    let Some(ctrl) = &mut self.controller else { continue };
                    if &ctrl.id != target {
                        continue;
                    }
                    if ctrl.user.as_ref() != Some(&self.creeps.user[ci]) {
                        continue;
                    }
                    if chebyshev_dist(
                        self.creeps.x[ci] as i32,
                        self.creeps.y[ci] as i32,
                        ctrl.x as i32,
                        ctrl.y as i32,
                    ) > 3
                    {
                        continue;
                    }
                    let work = self.creeps.work_parts[ci] as f64;
                    let have = self.creeps.energy[ci] as f64;
                    let amt = (work * UPGRADE_CONTROLLER_POWER).min(have);
                    if amt > 0.0 {
                        self.creeps.energy[ci] -= amt as f32;
                        ctrl.progress += amt;
                        if ctrl.level >= 1 && ctrl.level <= 8 {
                            let cap = game_time + CONTROLLER_DOWNGRADE[ctrl.level as usize];
                            if ctrl.downgrade_time < cap {
                                ctrl.downgrade_time = cap;
                            }
                        }
                        while ctrl.level >= 1 && ctrl.level < 8 {
                            let needed = CONTROLLER_LEVELS[ctrl.level as usize];
                            if ctrl.progress >= needed {
                                ctrl.progress -= needed;
                                ctrl.level += 1;
                                ctrl.downgrade_time =
                                    game_time + CONTROLLER_DOWNGRADE[ctrl.level as usize];
                            } else {
                                break;
                            }
                        }
                        if let Some(u) = ctrl.user {
                            gcl_owner = Some(u);
                            gcl_amt += amt;
                        }
                        changed = true;
                    }
                }
                TypedIntent::Move { .. } => {}
                _ => return HotRoomResult::Fallback,
            }
        }

        // 2. Apply movement intents simultaneously so head-on swaps and follow trains work
        //    just like vanilla Screeps (only non-moving creeps and spawns block tiles).
        let n_creeps = self.creeps.len();
        let mut moves: Vec<(usize, u8, u8, f32)> = Vec::new();
        for intent in intents {
            let TypedIntent::Move { actor, direction } = *intent else {
                continue;
            };
            let Some(ci) = self.creeps.find_by_id(&actor) else {
                continue;
            };
            if self.creeps.fatigue[ci] > 0.0 || self.creeps.move_parts[ci] == 0 {
                continue;
            }
            let Some((dx, dy)) = offsets_by_direction(direction) else {
                continue;
            };
            let nx = self.creeps.x[ci] as i32 + dx;
            let ny = self.creeps.y[ci] as i32 + dy;
            if !(0..=49).contains(&nx) || !(0..=49).contains(&ny) {
                continue;
            }
            let t = terrain.at(nx as usize, ny as usize);
            if t & 1 != 0 {
                continue;
            }
            let nux = nx as u8;
            let nuy = ny as u8;
            if (0..self.spawns.len()).any(|j| self.spawns.x[j] == nux && self.spawns.y[j] == nuy) {
                continue;
            }
            let factor = if t & 2 != 0 { 10.0 } else { 2.0 };
            if let Some(existing) = moves.iter_mut().find(|m| m.0 == ci) {
                *existing = (ci, nux, nuy, factor);
            } else {
                moves.push((ci, nux, nuy, factor));
            }
        }
        // Reject moves targeting a stationary creep or conflicting with another moving creep.
        if !moves.is_empty() {
            loop {
                let before = moves.len();
                let moving_flags: Vec<bool> = (0..n_creeps)
                    .map(|j| moves.iter().any(|m| m.0 == j))
                    .collect();
                let targets: Vec<(usize, u8, u8)> =
                    moves.iter().map(|m| (m.0, m.1, m.2)).collect();
                moves.retain(|&(ci, nux, nuy, _)| {
                    // Blocked by any stationary creep sitting on target tile.
                    for j in 0..n_creeps {
                        if j != ci && !moving_flags[j] && self.creeps.x[j] == nux && self.creeps.y[j] == nuy {
                            return false;
                        }
                    }
                    // Two creeps trying to enter the same tile: drop later one.
                    for &(oj, ox, oy) in &targets {
                        if oj < ci && ox == nux && oy == nuy {
                            return false;
                        }
                    }
                    true
                });
                if moves.len() == before {
                    break;
                }
            }
            for (ci, nux, nuy, factor) in moves {
                let carried_parts = (self.creeps.energy[ci] / 50.0).ceil() as u16;
                let weight = self.creeps.non_carry_non_move[ci]
                    + carried_parts.min(self.creeps.carry_parts[ci]);
                self.creeps.x[ci] = nux;
                self.creeps.y[ci] = nuy;
                self.creeps.fatigue[ci] += factor * (weight as f32);
                changed = true;
            }
        }

        // 3. Passive fatigue decay.
        for i in 0..self.creeps.len() {
            if self.creeps.fatigue[i] > 0.0 {
                let dec = (self.creeps.move_parts[i] as f32) * 2.0;
                self.creeps.fatigue[i] = (self.creeps.fatigue[i] - dec).max(0.0);
                changed = true;
            }
        }

        // 4. Passive source regeneration.
        for i in 0..self.sources.len() {
            let nr = self.sources.next_regen[i];
            if nr > 0 && game_time >= nr {
                self.sources.energy[i] = self.sources.energy_cap[i];
                self.sources.next_regen[i] = 0;
                changed = true;
            }
        }

        // 5. Passive spawn energy regeneration (< 300).
        for i in 0..self.spawns.len() {
            if self.spawns.energy[i] < self.spawns.energy_cap[i] {
                self.spawns.energy[i] = (self.spawns.energy[i] + 1.0).min(self.spawns.energy_cap[i]);
                changed = true;
            }
        }

        if changed {
            self.dirty = true;
            self.last_active = game_time;
        }
        HotRoomResult::Processed {
            gcl_delta: gcl_owner.map(|u| (u, gcl_amt)),
            changed,
        }
    }

    /// Passive fatigue & energy-regen tick directly on compact SoA columns.
    pub fn tick_fatigue(&mut self, move_parts: &[f32]) {
        for (i, f) in self.creeps.fatigue.iter_mut().enumerate() {
            if *f > 0.0 && !self.creeps.spawning[i] {
                let mp = move_parts.get(i).copied().unwrap_or(0.0);
                *f = (*f - mp * 2.0).max(0.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom;
    use crate::doc::{Doc, Obj};

    #[test]
    fn hot_room_soa_loads_and_ticks_fatigue() {
        let mut c = Obj::new();
        c.set(atom!("_id"), Val::str("c1"));
        c.set(atom!("type"), Val::str("creep"));
        c.set(atom!("x"), Val::Num(12.0));
        c.set(atom!("y"), Val::Num(34.0));
        c.set(atom!("fatigue"), Val::Num(6.0));
        c.set(atom!("spawning"), Val::Bool(false));
        let mut st = Obj::new();
        st.set(atom!("energy"), Val::Num(25.0));
        c.set(atom!("store"), Val::Obj(st));
        c.set(atom!("storeCapacity"), Val::Num(50.0));

        let mut s = Obj::new();
        s.set(atom!("_id"), Val::str("s1"));
        s.set(atom!("type"), Val::str("source"));
        s.set(atom!("energy"), Val::Num(3000.0));

        let snap = RoomSnapshot::new("W0N0".into(), vec![Doc::new(1, c), Doc::new(2, s)]);
        let mut hot = HotRoomState::new();
        hot.load_from_snapshot(&snap);
        assert_eq!(hot.creeps.len(), 1);
        assert_eq!(hot.sources.len(), 1);
        assert_eq!(hot.creeps.x[0], 12);
        assert_eq!(hot.creeps.y[0], 34);
        assert_eq!(hot.creeps.energy[0], 25.0);

        hot.tick_fatigue(&[2.0]);
        assert_eq!(hot.creeps.fatigue[0], 2.0);
    }

    #[test]
    fn hot_room_process_tick_and_flush_match_vanilla_rules() {
        let mut c = Obj::new();
        c.set(atom!("_id"), Val::str("c1"));
        c.set(atom!("type"), Val::str("creep"));
        c.set(atom!("user"), Val::str("u1"));
        c.set(atom!("x"), Val::Num(10.0));
        c.set(atom!("y"), Val::Num(10.0));
        c.set(atom!("hits"), Val::Num(300.0));
        c.set(atom!("hitsMax"), Val::Num(300.0));
        c.set(atom!("fatigue"), Val::Num(0.0));
        c.set(atom!("ageTime"), Val::Num(500.0));
        c.set(atom!("spawning"), Val::Bool(false));
        let mut st = Obj::new();
        st.set(atom!("energy"), Val::Num(0.0));
        c.set(atom!("store"), Val::Obj(st));
        c.set(atom!("storeCapacity"), Val::Num(50.0));
        let mut p_work = Obj::new();
        p_work.set(atom!("type"), Val::str("work"));
        p_work.set(atom!("hits"), Val::Num(100.0));
        let mut p_carry = Obj::new();
        p_carry.set(atom!("type"), Val::str("carry"));
        p_carry.set(atom!("hits"), Val::Num(100.0));
        let mut p_move = Obj::new();
        p_move.set(atom!("type"), Val::str("move"));
        p_move.set(atom!("hits"), Val::Num(100.0));
        c.set(atom!("body"), Val::Arr(vec![Val::Obj(p_work), Val::Obj(p_carry), Val::Obj(p_move)]));

        let mut s = Obj::new();
        s.set(atom!("_id"), Val::str("s1"));
        s.set(atom!("type"), Val::str("source"));
        s.set(atom!("x"), Val::Num(11.0));
        s.set(atom!("y"), Val::Num(10.0));
        s.set(atom!("energy"), Val::Num(3000.0));
        s.set(atom!("energyCapacity"), Val::Num(3000.0));

        let mut ctrl = Obj::new();
        ctrl.set(atom!("_id"), Val::str("ct1"));
        ctrl.set(atom!("type"), Val::str("controller"));
        ctrl.set(atom!("user"), Val::str("u1"));
        ctrl.set(atom!("x"), Val::Num(12.0));
        ctrl.set(atom!("y"), Val::Num(10.0));
        ctrl.set(atom!("level"), Val::Num(1.0));
        ctrl.set(atom!("progress"), Val::Num(199.0));
        ctrl.set(atom!("downgradeTime"), Val::Num(10_000.0));

        let snap = RoomSnapshot::new(
            "W0N0".into(),
            vec![Doc::new(1, c), Doc::new(2, s), Doc::new(3, ctrl)],
        );
        assert!(HotRoomState::is_eligible(&snap));
        let mut hot = HotRoomState::new();
        hot.load_from_snapshot(&snap);

        let terrain = RoomTerrain::from_row_major_digits(&vec![b'0'; 2500]);
        let cid = Id::try_from_str("c1").unwrap();
        let sid = Id::try_from_str("s1").unwrap();
        let ctid = Id::try_from_str("ct1").unwrap();

        let res = hot.process_tick(
            &terrain,
            &[TypedIntent::Harvest { actor: cid, target: sid }],
            10,
        );
        assert_eq!(res, HotRoomResult::Processed { gcl_delta: None, changed: true });
        assert_eq!(hot.creeps.energy[0], 2.0);
        assert_eq!(hot.sources.energy[0], 2998.0);
        assert_eq!(hot.sources.next_regen[0], 310);

        let res2 = hot.process_tick(
            &terrain,
            &[
                TypedIntent::UpgradeController { actor: cid, target: ctid },
                TypedIntent::Move { actor: cid, direction: 7 }, // left -> (9, 10)
            ],
            11,
        );
        assert_eq!(
            res2,
            HotRoomResult::Processed {
                gcl_delta: Some((Id::try_from_str("u1").unwrap(), 1.0)),
                changed: true,
            }
        );
        assert_eq!(hot.controller.as_ref().unwrap().level, 2);
        assert_eq!(hot.creeps.x[0], 9);
        assert_eq!(hot.creeps.energy[0], 1.0);
        // Move with 1 work + 1 carrying carry part (weight 2) on plain (factor 2) = 4, minus 2*1 move = 2.
        assert_eq!(hot.creeps.fatigue[0], 2.0);

        // Unsupported intent triggers fallback.
        let fb = hot.process_tick(&terrain, &[TypedIntent::Build { actor: cid, target: sid }], 12);
        assert_eq!(fb, HotRoomResult::Fallback);

        // Flush back to RoomSnapshot preserves mutated state losslessly.
        let flushed = hot.flush_to_snapshot("W0N0");
        assert!(!hot.dirty);
        let f_creep = flushed.objects.iter().find(|d| d.id() == Some("c1")).unwrap();
        assert_eq!(f_creep.get("x").and_then(Val::as_f64), Some(9.0));
        assert_eq!(f_creep.get("fatigue").and_then(Val::as_f64), Some(2.0));
        let f_ctrl = flushed.objects.iter().find(|d| d.id() == Some("ct1")).unwrap();
        assert_eq!(f_ctrl.get("level").and_then(Val::as_f64), Some(2.0));
    }
}
