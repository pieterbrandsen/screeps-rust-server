// mirror: @screeps/engine/src/processor/global.js
// parity: FAITHFUL
//! What reaches beyond one room, after every room has had its tick: creeps that cross into another
//! room, the power creeps of each player (`global_power`) and the market (`global_market`).

use crate::atom;
use crate::doc::{Doc, DocRef, Obj, Val};
use crate::intents::UserIntents;
use crate::processor::{global_market, global_power};
use crate::world::{RoomSnapshot, RoomStatus, World};
use std::collections::HashMap;
use std::sync::Arc;

/// One object that the global step changed: its room, its id, and what it is now, if it is still there.
pub type LateChange = (String, String, Option<DocRef>);

pub fn process_global(world: &mut World, orders: &[(String, UserIntents)], tick: u64) -> Vec<LateChange> {
    let mut rooms = RoomEdits::default();
    cross_rooms(world, &mut rooms);
    global_power::process(world, &mut rooms, orders, tick);
    global_market::process(world, &mut rooms, orders, tick);
    rooms.install(world)
}

fn cross_rooms(world: &mut World, rooms: &mut RoomEdits) {
    let mut waiting = Vec::new();
    for id in std::mem::take(&mut world.index.movers) {
        let Some(from) = world.index.object_room.get(&id).cloned() else { continue };
        let Some(creep) = rooms.find(world, &from, &id) else { continue };
        let Some(to) = creep.get("interRoom").and_then(Val::as_obj).cloned() else { continue };
        let room = text(&to, "room").to_string();
        if !text(&to, "shard").is_empty() {
            continue;
        }
        if !is_accessible(world, &room) {
            waiting.push(id);
            continue;
        }
        let mut moved = creep.obj.clone();
        moved.set(atom!("room"), Val::str(room.as_str()));
        moved.set(atom!("x"), Val::Num(num(&to, "x")));
        moved.set(atom!("y"), Val::Num(num(&to, "y")));
        moved.set(atom!("interRoom"), Val::Null);
        rooms.remove(world, &from, &id);
        rooms.put(world, &room, Doc::new(creep.seq, moved));
    }
    world.index.movers = waiting;
}

/// A room without objects has no entry in `rooms`, and is as open as any other.
fn is_accessible(world: &World, room: &str) -> bool {
    let Some(i) = world.meta.index_of(room) else { return false };
    world.meta.statuses[i] == RoomStatus::Normal
        && world.meta.open_times[i].is_none_or(|opens| opens < world.policy.vclock.now_ms())
}

/// The rooms this step changes, installed together at its end.
#[derive(Default)]
pub struct RoomEdits {
    rooms: HashMap<String, Vec<DocRef>>,
    changes: Vec<LateChange>,
}

impl RoomEdits {
    pub fn docs(&mut self, world: &mut World, room: &str) -> &mut Vec<DocRef> {
        if !self.rooms.contains_key(room) {
            world.flush_hot_room(room);
            let docs = world.rooms.get(room).map(|r| r.objects.clone()).unwrap_or_default();
            self.rooms.insert(room.to_string(), docs);
        }
        self.rooms.get_mut(room).expect("inserted above")
    }

    pub fn find(&mut self, world: &mut World, room: &str, id: &str) -> Option<DocRef> {
        self.docs(world, room).iter().find(|d| d.id() == Some(id)).cloned()
    }

    /// Replaces the object with this id, or adds it in the order of creation.
    pub fn put(&mut self, world: &mut World, room: &str, doc: DocRef) {
        let Some(id) = doc.id().map(String::from) else { return };
        let docs = self.docs(world, room);
        if let Some(slot) = docs.iter_mut().find(|d| d.id() == Some(id.as_str())) {
            *slot = doc.clone();
        } else {
            let at = docs.iter().position(|d| d.seq > doc.seq).unwrap_or(docs.len());
            docs.insert(at, doc.clone());
            world.index.object_room.insert(id.clone(), room.to_string());
        }
        self.changes.push((room.to_string(), id, Some(doc)));
    }

    pub fn remove(&mut self, world: &mut World, room: &str, id: &str) {
        self.docs(world, room).retain(|d| d.id() != Some(id));
        world.index.object_room.remove(id);
        self.changes.push((room.to_string(), id.to_string(), None));
    }

    pub fn install(self, world: &mut World) -> Vec<LateChange> {
        let changed: std::collections::HashSet<&String> = self.changes.iter().map(|(room, ..)| room).collect();
        for (room, docs) in self.rooms {
            if !changed.contains(&room) {
                continue;
            }
            world.remember_room(&room);
            let mut snap = RoomSnapshot::new(room.clone(), docs);
            if let Some(old) = world.rooms.get(&room) {
                (snap.last_active, snap.event_log) = (old.last_active, old.event_log.clone());
            }
            world.install_room(Arc::new(snap));
        }
        self.changes
    }
}

pub fn num(o: &Obj, key: &str) -> f64 {
    o.get(key).and_then(Val::as_f64).unwrap_or(0.0)
}

pub fn text<'o>(o: &'o Obj, key: &str) -> &'o str {
    o.get(key).and_then(Val::as_str).unwrap_or("")
}

/// The orders with this name that a player gave.
pub fn given<'i>(intents: &'i UserIntents, name: &str) -> &'i [Obj] {
    intents.global.get(name).map_or(&[], Vec::as_slice)
}
