// mirror: @screeps/engine/src/processor/global-intents/power.js
// parity: FAITHFUL
//! Power creeps as a player owns them: creating, growing, spawning and dying.

use crate::atom;
use crate::constants::*;
use crate::doc::{Atom, Doc, Obj, Val};
use crate::intents::UserIntents;
use crate::processor::global::{given, num, text, RoomEdits};
use crate::processor::rules;
use crate::world::{UserState, World};

type Step = fn(&mut World, &mut RoomEdits, &str, &Obj, u64) -> Option<()>;

const STEPS: &[(&str, Step)] = &[
    ("spawnPowerCreep", spawn),
    ("suicidePowerCreep", suicide),
    ("deletePowerCreep", delete),
    ("upgradePowerCreep", upgrade),
    ("createPowerCreep", create),
    ("renamePowerCreep", rename),
];

pub fn process(world: &mut World, rooms: &mut RoomEdits, orders: &[(String, UserIntents)], tick: u64) {
    // Whoever spawns in this step is not looked at again before the next tick.
    let alive: Vec<String> = world
        .users
        .values()
        .flat_map(|u| &u.power_creeps)
        .map(|c| text(c, "_id").to_string())
        .filter(|id| world.index.object_room.contains_key(id))
        .collect();
    for (user, intents) in orders {
        for (name, step) in STEPS {
            for order in given(intents, name) {
                let _ = step(world, rooms, user, order, tick);
            }
        }
        for creep in world.users.get_mut(user).into_iter().flat_map(|u| &mut u.power_creeps) {
            creep.remove("_new");
        }
    }
    for id in alive {
        let Some(room) = world.index.object_room.get(&id).cloned() else { continue };
        let Some(creep) = rooms.find(world, &room, &id) else { continue };
        if tick as f64 >= num(&creep.obj, "ageTime") - 1.0 || num(&creep.obj, "hits") <= 0.0 || is_nuked(&creep.obj) {
            die(world, rooms, &room, &creep.obj, tick);
        }
    }
}

/// How many creeps and levels together the player's power allows.
fn has_free_level(user: &UserState) -> bool {
    let level = (user.power / POWER_LEVEL_MULTIPLY).powf(1.0 / POWER_LEVEL_POW).floor();
    let used: f64 = user.power_creeps.iter().map(|c| 1.0 + num(c, "level")).sum();
    used < level
}

fn owned<'w>(world: &'w mut World, user: &str, key: &str, value: &str) -> Option<&'w mut Obj> {
    world.users.get_mut(user)?.power_creeps.iter_mut().find(|c| text(c, key) == value)
}

/// A creep that lives in a room has no spawn time at all.
fn is_alive(creep: &Obj) -> bool {
    matches!(creep.get("spawnCooldownTime"), Some(Val::Null))
}

fn free_name(user: &UserState, order: &Obj) -> Option<String> {
    let name: String = text(order, "name").chars().take(50).collect();
    // Those made earlier in this tick do not count yet; the official engine lets both exist.
    let is_known = |c: &&Obj| c.get("_new").is_none();
    (!user.power_creeps.iter().filter(is_known).any(|c| text(c, "name") == name)).then_some(name)
}

fn create(world: &mut World, _: &mut RoomEdits, user: &str, order: &Obj, _: u64) -> Option<()> {
    let player = world.users.get_mut(user)?;
    if !has_free_level(player) || text(order, "className") != "operator" {
        return None;
    }
    let name = free_name(player, order)?;
    let mut creep = Obj::new();
    creep.set(atom!("_id"), Val::str(world.ids.next_id().as_str()));
    creep.set(atom!("_new"), Val::Bool(true));
    creep.set(atom!("name"), Val::str(name.as_str()));
    creep.set(atom!("className"), Val::str("operator"));
    creep.set(atom!("user"), Val::str(user));
    creep.set(atom!("level"), Val::Num(0.0));
    creep.set(atom!("hitsMax"), Val::Num(1000.0));
    creep.set(atom!("store"), Val::Obj(Obj::new()));
    creep.set(atom!("storeCapacity"), Val::Num(100.0));
    creep.set(atom!("spawnCooldownTime"), Val::Num(0.0));
    creep.set(atom!("powers"), Val::Obj(Obj::new()));
    player.power_creeps.push(creep);
    Some(())
}

fn rename(world: &mut World, _: &mut RoomEdits, user: &str, order: &Obj, _: u64) -> Option<()> {
    let name = free_name(world.users.get(user)?, order)?;
    let creep = owned(world, user, "_id", text(order, "id")).filter(|c| !is_alive(c))?;
    creep.set(atom!("name"), Val::str(name.as_str()));
    Some(())
}

fn delete(world: &mut World, _: &mut RoomEdits, user: &str, order: &Obj, _: u64) -> Option<()> {
    let due = world.policy.vclock.now_ms() + POWER_CREEP_DELETE_COOLDOWN_MS;
    let creep = owned(world, user, "_id", text(order, "id")).filter(|c| !is_alive(c))?;
    if order.get("cancel").and_then(Val::as_bool).unwrap_or(false) {
        creep.set(atom!("deleteTime"), Val::Null);
    } else if num(creep, "deleteTime") == 0.0 {
        creep.set(atom!("deleteTime"), Val::Num(due as f64));
    }
    Some(())
}

fn upgrade(world: &mut World, rooms: &mut RoomEdits, user: &str, order: &Obj, _: u64) -> Option<()> {
    if !has_free_level(world.users.get(user)?) {
        return None;
    }
    let power = num(order, "power") as u32;
    let id = text(order, "id");
    let creep = owned(world, user, "_id", id)?;
    let level = num(creep, "level");
    if level >= POWER_CREEP_MAX_LEVEL || rules::power_class(power)? != text(creep, "className") {
        return None;
    }
    let mut powers = creep.get("powers").and_then(Val::as_obj).cloned().unwrap_or_default();
    let key = Atom::new(&power.to_string());
    let mut known = powers.get(key.as_str()).and_then(Val::as_obj).cloned().unwrap_or_default();
    let next = num(&known, "level") + 1.0;
    if next > 5.0 || level < rules::power(power, "level", next)? {
        return None;
    }
    known.set(atom!("level"), Val::Num(next));
    powers.set(key, Val::Obj(known));
    let grown = [
        (atom!("level"), Val::Num(level + 1.0)),
        (atom!("hitsMax"), Val::Num(num(creep, "hitsMax") + 1000.0)),
        (atom!("storeCapacity"), Val::Num(num(creep, "storeCapacity") + 100.0)),
        (atom!("powers"), Val::Obj(powers.clone())),
    ];
    for (key, value) in &grown {
        creep.set(key.clone(), value.clone());
    }
    if let Some(room) = world.index.object_room.get(id).cloned() {
        let there = rooms.find(world, &room, id)?;
        let mut obj = there.obj.clone();
        // The one in the room knows when each of its powers is ready again.
        let mut in_room = obj.get("powers").and_then(Val::as_obj).cloned().unwrap_or_default();
        for (key, value) in &powers.entries {
            let mut merged = in_room.get(key.as_str()).and_then(Val::as_obj).cloned().unwrap_or_default();
            merged.set(atom!("level"), Val::Num(value.as_obj().map_or(0.0, |p| num(p, "level"))));
            in_room.set(key.clone(), Val::Obj(merged));
        }
        for (key, value) in grown {
            obj.set(key, value);
        }
        obj.set(atom!("powers"), Val::Obj(in_room));
        rooms.put(world, &room, Doc::new(there.seq, obj));
    }
    Some(())
}

fn spawn(world: &mut World, rooms: &mut RoomEdits, user: &str, order: &Obj, tick: u64) -> Option<()> {
    let nest_id = text(order, "id");
    let room = world.index.object_room.get(nest_id).cloned()?;
    let nest = rooms.find(world, &room, nest_id)?;
    if text(&nest.obj, "type") != "powerSpawn" || text(&nest.obj, "user") != user {
        return None;
    }
    let (x, y) = (num(&nest.obj, "x"), num(&nest.obj, "y"));
    let is_there = |o: &Obj| text(o, "type") == "powerCreep" && num(o, "x") == x && num(o, "y") == y;
    if rooms.docs(world, &room).iter().any(|d| is_there(&d.obj)) {
        return None;
    }
    let now = world.policy.vclock.now_ms() as f64;
    let creep = owned(world, user, "name", text(order, "name"))
        .filter(|c| !is_alive(c) && num(c, "spawnCooldownTime") <= now)?;
    creep.set(atom!("shard"), Val::str(""));
    creep.set(atom!("spawnCooldownTime"), Val::Null);
    creep.set(atom!("deleteTime"), Val::Null);
    let mut obj = creep.clone();
    let mut log = Obj::new();
    log.set(atom!("spawned"), Val::Bool(true));
    for (key, value) in [
        (atom!("type"), Val::str("powerCreep")),
        (atom!("room"), Val::str(room.as_str())),
        (atom!("x"), Val::Num(x)),
        (atom!("y"), Val::Num(y)),
        (atom!("hits"), Val::Num(num(&obj, "hitsMax"))),
        (atom!("ageTime"), Val::Num((tick + POWER_CREEP_LIFE_TIME.get()) as f64)),
        (atom!("actionLog"), Val::Obj(log)),
        (atom!("notifyWhenAttacked"), Val::Bool(true)),
    ] {
        obj.set(key, value);
    }
    let seq = world.ids.next_seq();
    rooms.put(world, &room, Doc::new(seq, obj));
    Some(())
}

fn suicide(world: &mut World, rooms: &mut RoomEdits, user: &str, order: &Obj, tick: u64) -> Option<()> {
    let id = text(order, "id");
    let room = world.index.object_room.get(id).cloned()?;
    let creep = rooms.find(world, &room, id)?;
    if text(&creep.obj, "type") != "powerCreep" || text(&creep.obj, "user") != user {
        return None;
    }
    die(world, rooms, &room, &creep.obj, tick);
    Some(())
}

fn is_nuked(creep: &Obj) -> bool {
    creep.get("killedByNuke").and_then(Val::as_bool) == Some(true)
}

/// It leaves what it carried in a tombstone, unless a nuke killed it.
fn die(world: &mut World, rooms: &mut RoomEdits, room: &str, creep: &Obj, tick: u64) {
    let id = text(creep, "_id").to_string();
    if !is_nuked(creep) {
        leave_tombstone(world, rooms, room, creep, tick);
    }
    rooms.remove(world, room, &id);

    let ready = world.policy.vclock.now_ms() + POWER_CREEP_SPAWN_COOLDOWN_MS;
    if let Some(own) = owned(world, text(creep, "user"), "_id", &id) {
        own.set(atom!("shard"), Val::Null);
        own.set(atom!("spawnCooldownTime"), Val::Num(ready as f64));
    }
}

fn leave_tombstone(world: &mut World, rooms: &mut RoomEdits, room: &str, creep: &Obj, tick: u64) {
    let id = text(creep, "_id").to_string();
    let (x, y) = (num(creep, "x"), num(creep, "y"));
    let mut left: Vec<(Atom, f64)> = Vec::new();
    for (resource, amount) in creep.get("store").and_then(Val::as_obj).into_iter().flat_map(|s| &s.entries) {
        left.extend(amount.as_f64().filter(|a| *a > 0.0).map(|a| (resource.clone(), a)));
    }
    let is_box = |o: &Obj| {
        text(o, "type") == "container" && num(o, "x") == x && num(o, "y") == y && num(o, "hits") > 0.0
    };
    if let Some(container) = rooms.docs(world, room).iter().find(|d| is_box(&d.obj)).cloned() {
        let mut obj = container.obj.clone();
        let mut store = obj.get("store").and_then(Val::as_obj).cloned().unwrap_or_default();
        let held: f64 = store.entries.iter().filter_map(|(_, v)| v.as_f64()).sum();
        let mut free = (num(&obj, "storeCapacity") - held).max(0.0);
        for (resource, amount) in &mut left {
            let taken = amount.min(free);
            if taken > 0.0 {
                store.set(resource.clone(), Val::Num(num(&store, resource.as_str()) + taken));
                free -= taken;
                *amount -= taken;
            }
        }
        obj.set(atom!("store"), Val::Obj(store));
        rooms.put(world, room, Doc::new(container.seq, obj));
    }
    let mut store = Obj::new();
    for (resource, amount) in left.into_iter().filter(|(_, a)| *a > 0.0) {
        store.set(resource, Val::Num(amount));
    }
    let mut powers = Obj::new();
    for (power, known) in creep.get("powers").and_then(Val::as_obj).into_iter().flat_map(|p| &p.entries) {
        let mut level = Obj::new();
        level.set(atom!("level"), Val::Num(known.as_obj().map_or(0.0, |k| num(k, "level"))));
        powers.set(power.clone(), Val::Obj(level));
    }
    let mut tomb = Obj::new();
    let new_id = world.ids.next_id();
    for (key, value) in [
        (atom!("_id"), Val::str(new_id.as_str())),
        (atom!("type"), Val::str("tombstone")),
        (atom!("room"), Val::str(room)),
        (atom!("x"), Val::Num(x)),
        (atom!("y"), Val::Num(y)),
        (atom!("user"), Val::str(text(creep, "user"))),
        (atom!("deathTime"), Val::Num(tick as f64)),
        (atom!("decayTime"), Val::Num((tick + TOMBSTONE_DECAY_POWER_CREEP) as f64)),
        (atom!("store"), Val::Obj(store)),
        (atom!("powerCreepId"), Val::str(id.as_str())),
        (atom!("powerCreepName"), Val::str(text(creep, "name"))),
        (atom!("powerCreepTicksToLive"), Val::Num(num(creep, "ageTime") - tick as f64)),
        (atom!("powerCreepClassName"), Val::str(text(creep, "className"))),
        (atom!("powerCreepLevel"), Val::Num(num(creep, "level"))),
        (atom!("powerCreepPowers"), Val::Obj(powers)),
    ] {
        tomb.set(key, value);
    }
    let said = creep.get("actionLog").and_then(Val::as_obj).and_then(|l| l.get("say")).and_then(Val::as_obj);
    if let Some(said) = said.filter(|s| s.get("isPublic").and_then(Val::as_bool) == Some(true)) {
        tomb.set(atom!("powerCreepSaying"), Val::str(text(said, "message")));
    }
    let seq = world.ids.next_seq();
    rooms.put(world, room, Doc::new(seq, tomb));
}
