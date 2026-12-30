//! The jobs that run once in a while between two ticks and put new things in the world.

pub mod cronjobs;
pub mod events;
pub mod strongholds;

use crate::atom;
use crate::doc::{Doc, DocRef, Obj, Val};
use crate::processor::global::{LateChange, RoomEdits};
use crate::world::{RoomStatus, World};
use util::rng::Rng;

/// One run of one job. What it changes in rooms is installed when it is done.
pub struct Job<'w> {
    pub world: &'w mut World,
    /// The tick that comes next.
    pub tick: u64,
    rng: Rng,
    rooms: RoomEdits,
}

impl<'w> Job<'w> {
    pub fn new(world: &'w mut World, name: &str, tick: u64) -> Self {
        world.flush_all_hot_rooms();
        let rng = world.policy.cron_rng(name, tick);
        Self { world, tick, rng, rooms: RoomEdits::default() }
    }

    pub fn finish(self) -> Vec<LateChange> {
        self.rooms.install(self.world)
    }

    /// From 0 up to 1.
    pub fn dice(&mut self) -> f64 {
        self.rng.next_f64()
    }

    /// A whole number from `low` up to `high`, which it never is.
    pub fn between(&mut self, low: i32, high: i32) -> i32 {
        low + (self.dice() * (high - low) as f64) as i32
    }

    pub fn pick<'a, T>(&mut self, all: &'a [T]) -> Option<&'a T> {
        all.get((self.dice() * all.len() as f64) as usize)
    }

    pub fn shuffle<T>(&mut self, all: &mut [T]) {
        self.rng.shuffle(all);
    }

    /// The rooms that players can be in.
    pub fn normal_rooms(&self) -> Vec<String> {
        let meta = &self.world.meta;
        let is_normal = |i: &usize| meta.statuses[*i] == RoomStatus::Normal;
        (0..meta.len()).filter(is_normal).map(|i| meta.names[i].clone()).collect()
    }

    pub fn docs(&mut self, room: &str) -> Vec<DocRef> {
        self.rooms.docs(self.world, room).clone()
    }

    pub fn add(&mut self, room: &str, mut o: Obj) {
        o.set(atom!("_id"), Val::str(self.world.ids.next_id().as_str()));
        o.set(atom!("room"), Val::str(room));
        let doc = Doc::new(self.world.ids.next_seq(), o);
        self.rooms.put(self.world, room, doc);
    }

    pub fn change(&mut self, room: &str, doc: &DocRef, change: impl FnOnce(&mut Obj)) {
        let mut o = doc.obj.clone();
        change(&mut o);
        self.rooms.put(self.world, room, Doc::new(doc.seq, o));
    }
}

pub fn is_type(o: &Obj, kind: &str) -> bool {
    o.get("type").and_then(Val::as_str) == Some(kind)
}

/// A room belongs to someone or is kept by someone.
pub fn is_taken(controller: &Obj) -> bool {
    let is_set = |key: &str| controller.get(key).is_some_and(|v| !v.is_null());
    is_set("user") || is_set("reservation")
}

/// Rooms of the same ten by ten share a sector.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sector(bool, i32, bool, i32);

impl Sector {
    pub fn of(x: i32, y: i32) -> Self {
        use crate::common::room_number as n;
        Self(x < 0, n(x) / 10, y < 0, n(y) / 10)
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::mapgen::{generate_world, MapGenOptions};
    use crate::policy::Policy;

    /// Two sectors wide and high, so with four centers.
    pub fn world() -> World {
        small_world(22)
    }

    pub fn small_world(size: u32) -> World {
        let mut world = World::new(Policy::default());
        let options = MapGenOptions { width: size, height: size, seed: 3, portals: false, threads: 4 };
        generate_world(&mut world, &options).unwrap();
        world
    }

    pub fn all(world: &World, kind: &str) -> Vec<DocRef> {
        let docs = world.meta.names.iter().flat_map(|n| world.rooms[n].objects.clone());
        docs.filter(|d| is_type(&d.obj, kind)).collect()
    }
}
