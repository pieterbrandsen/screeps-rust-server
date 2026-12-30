//! Struct-of-Arrays (SoA) hot-room state for cache-local P3 simulation on high-density
//! native worlds. Extracts compact typed columns for `creep`, `source`, `spawn`, and
//! `controller` without allocating `Rc<Node>` graphs or dynamic `Obj` maps.

use crate::doc::{Id, Val};
use crate::world::RoomSnapshot;

#[derive(Clone, Debug, Default)]
pub struct CreepColumns {
    pub ids: Vec<Id>,
    pub x: Vec<u8>,
    pub y: Vec<u8>,
    pub hits: Vec<f32>,
    pub hits_max: Vec<f32>,
    pub fatigue: Vec<f32>,
    pub energy: Vec<f32>,
    pub energy_cap: Vec<f32>,
    pub age_time: Vec<u64>,
    pub spawning: Vec<bool>,
}

impl CreepColumns {
    pub fn clear(&mut self) {
        self.ids.clear();
        self.x.clear();
        self.y.clear();
        self.hits.clear();
        self.hits_max.clear();
        self.fatigue.clear();
        self.energy.clear();
        self.energy_cap.clear();
        self.age_time.clear();
        self.spawning.clear();
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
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
}

impl SourceColumns {
    pub fn clear(&mut self) {
        self.ids.clear();
        self.x.clear();
        self.y.clear();
        self.energy.clear();
        self.energy_cap.clear();
        self.next_regen.clear();
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

#[derive(Clone, Debug, Default)]
pub struct SpawnColumns {
    pub ids: Vec<Id>,
    pub x: Vec<u8>,
    pub y: Vec<u8>,
    pub energy: Vec<f32>,
    pub spawning: Vec<bool>,
}

impl SpawnColumns {
    pub fn clear(&mut self) {
        self.ids.clear();
        self.x.clear();
        self.y.clear();
        self.energy.clear();
        self.spawning.clear();
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct ControllerState {
    pub id: Id,
    pub x: u8,
    pub y: u8,
    pub level: u8,
    pub progress: f64,
    pub downgrade_time: u64,
}

/// Reusable typed SoA representation of one room's hot simulation objects.
#[derive(Clone, Debug, Default)]
pub struct HotRoomState {
    pub creeps: CreepColumns,
    pub sources: SourceColumns,
    pub spawns: SpawnColumns,
    pub controller: Option<ControllerState>,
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
    }

    /// Populates typed columns from a `RoomSnapshot` in a single linear pass, reusing capacity.
    pub fn load_from_snapshot(&mut self, snap: &RoomSnapshot) {
        self.clear();
        for doc in &snap.objects {
            let Some(id) = doc.id().and_then(Id::try_from_str) else {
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
                    self.creeps.ids.push(id);
                    self.creeps.x.push(x);
                    self.creeps.y.push(y);
                    self.creeps.hits.push(doc.get("hits").and_then(Val::as_f64).unwrap_or(0.0) as f32);
                    self.creeps.hits_max.push(doc.get("hitsMax").and_then(Val::as_f64).unwrap_or(0.0) as f32);
                    self.creeps.fatigue.push(doc.get("fatigue").and_then(Val::as_f64).unwrap_or(0.0) as f32);
                    self.creeps.energy.push(energy);
                    self.creeps.energy_cap.push(doc.get("storeCapacity").and_then(Val::as_f64).unwrap_or(0.0) as f32);
                    self.creeps.age_time.push(doc.get("ageTime").and_then(Val::as_f64).unwrap_or(0.0) as u64);
                    self.creeps.spawning.push(matches!(doc.get("spawning"), Some(Val::Bool(true) | Val::Obj(_))));
                }
                Some("source") => {
                    self.sources.ids.push(id);
                    self.sources.x.push(x);
                    self.sources.y.push(y);
                    self.sources.energy.push(doc.get("energy").and_then(Val::as_f64).unwrap_or(0.0) as f32);
                    self.sources.energy_cap.push(doc.get("energyCapacity").and_then(Val::as_f64).unwrap_or(0.0) as f32);
                    self.sources.next_regen.push(doc.get("nextRegenerationTime").and_then(Val::as_f64).unwrap_or(0.0) as u64);
                }
                Some("spawn") => {
                    self.spawns.ids.push(id);
                    self.spawns.x.push(x);
                    self.spawns.y.push(y);
                    self.spawns.energy.push(energy);
                    self.spawns.spawning.push(matches!(doc.get("spawning"), Some(Val::Bool(true) | Val::Obj(_))));
                }
                Some("controller") => {
                    self.controller = Some(ControllerState {
                        id,
                        x,
                        y,
                        level: doc.get("level").and_then(Val::as_f64).unwrap_or(0.0) as u8,
                        progress: doc.get("progress").and_then(Val::as_f64).unwrap_or(0.0),
                        downgrade_time: doc.get("downgradeTime").and_then(Val::as_f64).unwrap_or(0.0) as u64,
                    });
                }
                _ => {}
            }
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
}
