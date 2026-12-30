// mirror: @screeps/engine/src/processor/intents/spawns/*.js
// mirror: @screeps/engine/src/processor/intents/_calc_spawns.js
//! Spawns: making, renewing and recycling creeps, and the energy that pays for them.

use crate::atom;
use crate::common::offsets_by_direction;
use crate::constants::*;
use crate::doc::{Obj, Val};
use crate::live::{truthy, V};
use crate::processor::creeps::Orders;
use crate::processor::rules;
use crate::processor::scope::*;

pub fn spawn_orders(s: &mut Scope, spawn: &Thing, orders: &Orders) {
    if let Some(order) = orders.get("createCreep") {
        create_creep(s, spawn, order);
    }
    if let Some(order) = orders.get("renewCreep") {
        renew_creep(s, spawn, order);
    }
    if let Some(order) = orders.get("recycleCreep") {
        if let Some(creep) = own_creep_beside(s, spawn, order) {
            s.die(&creep, 1.0, None);
        }
    }
    if let Some(order) = orders.get("setSpawnDirections") {
        if let (true, Ok(Some(list))) = (is_busy_spawning(spawn), directions(order)) {
            if !list.is_empty() {
                child(spawn, "spawning").set(atom!("directions"), direction_list(&list));
            }
        }
    }
    if orders.contains_key("cancelSpawning") && is_busy_spawning(spawn) {
        if let Some(creep) = s.creep_inside(spawn) {
            s.remove(&creep);
        }
        spawn.set(atom!("spawning"), V::Null);
    }
}

fn own_creep_beside(s: &Scope, spawn: &Thing, order: &Obj) -> Option<Thing> {
    s.target_within(spawn, order, 1).filter(|t| is(t, "creep") && same_owner(t, spawn) && !is_busy_spawning(t))
}

/// The sides a creep may leave the spawn at: `None` when the order names none, `Err` when it names
/// one that does not exist.
fn directions(order: &Obj) -> Result<Option<Vec<u8>>, ()> {
    let named = match order.get("directions") {
        None | Some(Val::Undef) => return Ok(None),
        Some(Val::Arr(named)) => named,
        Some(_) => return Err(()),
    };
    let mut list: Vec<u8> = Vec::new();
    for d in named {
        let d = d.as_f64().filter(|d| (1.0..=8.0).contains(d) && d.fract() == 0.0).ok_or(())? as u8;
        if !list.contains(&d) {
            list.push(d);
        }
    }
    Ok(Some(list))
}

fn direction_list(list: &[u8]) -> V {
    V::arr(list.iter().map(|d| V::Num(*d as f64)).collect())
}

fn create_creep(s: &mut Scope, spawn: &Thing, order: &Obj) {
    if is_busy_spawning(spawn) || !s.is_active(spawn) {
        return;
    }
    let Ok(directions) = directions(order) else { return };
    let body: Vec<&str> = order
        .get("body")
        .and_then(Val::as_arr)
        .into_iter()
        .flatten()
        .filter_map(Val::as_str)
        .filter(|p| bodypart_cost(p).is_some())
        .take(MAX_CREEP_SIZE)
        .collect();
    let name = order_text(order, "name");
    let is_taken = |o: &Thing| is(o, "creep") && same_owner(o, spawn) && text(o, "name") == name;
    if body.is_empty() || name.is_empty() || s.objects.iter().any(|(_, o)| is_taken(o)) {
        return;
    }
    let cost = body.iter().filter_map(|p| bodypart_cost(p)).sum();
    let listed = match order.get("energyStructures") {
        Some(Val::Arr(ids)) => Some(ids.iter().filter_map(Val::as_str).collect::<Vec<_>>()),
        _ => None,
    };
    if !charge(s, spawn, cost, listed) {
        return;
    }
    let mut need = CREEP_SPAWN_TIME.get() as f64 * body.len() as f64;
    if let Some(level) = power_level(spawn, PWR_OPERATE_SPAWN, s.time, false) {
        need = (need * rules::power(PWR_OPERATE_SPAWN, "effect", level).unwrap_or(1.0)).ceil();
    }
    let spawning = object_from(vec![
        ("name", V::str(name)),
        ("needTime", V::Num(need)),
        ("spawnTime", V::Num(s.now() + need)),
    ]);
    if let Some(list) = directions {
        spawning.set(atom!("directions"), direction_list(&list));
    }
    spawn.set(atom!("spawning"), V::Obj(spawning));

    let hits = V::Num(body.len() as f64 * 100.0);
    let carry = body.iter().filter(|p| **p == "carry").count() as f64 * CARRY_CAPACITY.get();
    let part = |p: &&str| V::Obj(object_from(vec![("type", V::str(*p)), ("hits", V::Num(100.0))]));
    let creep = object_from(vec![
        ("name", V::str(name)),
        ("x", spawn.get("x")),
        ("y", spawn.get("y")),
        ("body", V::arr(body.iter().map(part).collect())),
        ("store", V::Obj(object_from(vec![("energy", V::Num(0.0))]))),
        ("storeCapacity", V::Num(carry)),
        ("type", V::str("creep")),
        ("room", spawn.get("room")),
        ("user", spawn.get("user")),
        ("hits", hits.clone()),
        ("hitsMax", hits),
        ("spawning", V::Bool(true)),
        ("fatigue", V::Num(0.0)),
        ("notifyWhenAttacked", V::Bool(true)),
    ]);
    if truthy(&spawn.get("tutorial")) {
        creep.set(atom!("tutorial"), V::Bool(true));
    }
    s.make(creep);
}

/// Pays from the listed stores, or from the spawns and then the extensions, nearest first.
fn charge(s: &Scope, spawn: &Thing, cost: f64, listed: Option<Vec<&str>>) -> bool {
    let usable = |o: &Thing| is_any(o, &["spawn", "extension"]) && same_owner(o, spawn) && !truthy(&o.get("off"));
    let payers: Vec<Thing> = match listed {
        Some(ids) => {
            let mut unique: Vec<&str> = Vec::new();
            for id in ids {
                if !unique.contains(&id) {
                    unique.push(id);
                }
            }
            unique.into_iter().filter_map(|id| s.objects.get(id)).filter(usable).collect()
        }
        None => {
            let mut all: Vec<Thing> = s.objects.iter().map(|(_, o)| o.clone()).filter(usable).collect();
            all.sort_by_key(|o| (is(o, "extension"), range(o, spawn)));
            all
        }
    };
    if payers.iter().map(|o| stored(o, "energy")).sum::<f64>() < cost {
        return false;
    }
    let mut left = cost;
    for payer in payers {
        let paid = left.min(stored(&payer, "energy"));
        add_stored(&payer, "energy", -paid);
        left -= paid;
        if left <= 0.0 {
            break;
        }
    }
    true
}

fn renew_creep(s: &mut Scope, spawn: &Thing, order: &Obj) {
    if is_busy_spawning(spawn) {
        return;
    }
    let Some(creep) = own_creep_beside(s, spawn, order) else { return };
    let body = parts(&creep);
    if has_part(&creep, "claim") || body.is_empty() {
        return;
    }
    let share = CREEP_SPAWN_TIME.get() as f64 * body.len() as f64;
    let gained = (SPAWN_RENEW_RATIO.get() * CREEP_LIFE_TIME.get() as f64 / share).floor();
    if num(&creep, "ageTime") + gained > (s.time + CREEP_LIFE_TIME.get()) as f64 {
        return;
    }
    let worth: f64 = body.iter().filter_map(|p| bodypart_cost(&text(p, "type"))).sum();
    if !charge(s, spawn, (SPAWN_RENEW_RATIO.get() * worth / share).ceil(), None) {
        return;
    }
    s.log_at(&creep, "healed", spawn);
    put(&creep, atom!("ageTime"), num(&creep, "ageTime") + gained);
    if remove_boosts(&creep) {
        recalc_body(&creep);
        s.drop_overflow(&creep);
    }
}

/// Returns whether there was a boost to remove.
pub fn remove_boosts(creep: &Thing) -> bool {
    let boosted = parts(creep).into_iter().filter(|p| truthy(&p.get("boost")));
    boosted.map(|p| p.set(atom!("boost"), V::Null)).count() > 0
}

/// Puts the creep on a free tile beside its spawn. When every side is blocked, one of the enemies
/// there is crushed.
pub fn give_birth(s: &mut Scope, spawn: &Thing, creep: &Thing) -> bool {
    let sides: Vec<u8> = match spawn.get("spawning").get("directions") {
        V::Arr(list) => list.borrow().iter().filter_map(V::as_f64).map(|d| d as u8).collect(),
        _ => (1..=8).collect(),
    };
    let (sx, sy) = pos(spawn);
    let tile = |d: u8| offsets_by_direction(d).map(|(dx, dy)| (sx + dx, sy + dy));
    let is_free = |s: &Scope, (x, y): (i32, i32), road_opens_wall: bool| {
        let here = s.objects.near(x, y);
        let blocks = |o: &Thing| {
            is_obstacle_type(&text(o, "type"))
                || is(o, "constructionSite") && is_obstacle_type(&text(o, "structureType"))
        };
        let is_wall = s.is_terrain(x, y, TERRAIN_MASK_WALL)
            && !(road_opens_wall && here.iter().any(|o| is(o, "road")));
        !here.iter().any(blocks) && !s.movement.is_tile_busy(x, y) && !is_wall
    };
    let mut enemy = None;
    let mut place = None;
    for at in sides.iter().filter_map(|d| tile(*d)) {
        if is_free(s, at, true) {
            place = Some(at);
            break;
        }
        if enemy.is_none() {
            let here = s.objects.near(at.0, at.1);
            enemy = here.into_iter().find(|o| is(o, "creep") && !same_owner(o, spawn));
        }
    }
    if let (None, Some(enemy)) = (place, enemy) {
        let others = (1..=8).filter(|d| !sides.contains(d)).filter_map(tile);
        if others.into_iter().any(|at| is_free(s, at, false)) {
            return false;
        }
        place = Some(pos(&enemy));
        s.die(&enemy, CREEP_CORPSE_RATE.get(), None);
    }
    let Some((x, y)) = place else { return false };
    put(creep, atom!("x"), x as f64);
    put(creep, atom!("y"), y as f64);
    s.objects.moved(&id_of(creep));
    creep.set(atom!("spawning"), V::Bool(false));
    true
}

pub fn tick_spawn(s: &mut Scope, spawn: &Thing) {
    if is_busy_spawning(spawn) {
        let spawning = child(spawn, "spawning");
        let due = num(&spawning, "spawnTime");
        if power_level(spawn, PWR_DISRUPT_SPAWN, s.time, false).is_some() {
            put(&spawning, atom!("spawnTime"), due + 1.0);
        } else if s.now() >= due - 1.0 {
            let is_born = match s.creep_inside(spawn) {
                Some(creep) => give_birth(s, spawn, &creep),
                None => true,
            };
            if is_born {
                spawn.set(atom!("spawning"), V::Null);
            } else {
                put(&spawning, atom!("spawnTime"), s.now() + 1.0);
            }
        }
    }
    if s.level() < 1 || !s.owns_room(spawn) || truthy(&spawn.get("tutorial")) {
        return;
    }
    if s.energy_available < SPAWN_ENERGY_CAPACITY.get() && stored(spawn, "energy") < SPAWN_ENERGY_CAPACITY.get() {
        let Some(controller) = s.controller.clone() else { return };
        if !beyond_limit(&s.all("spawn"), &controller, "spawn", s.level()).contains(&id_of(spawn)) {
            add_stored(spawn, "energy", 1.0);
        }
    }
}

/// Ids of the structures that the controller's level no longer keeps working: the farthest ones.
fn beyond_limit(all: &[Thing], controller: &Thing, kind: &str, level: u8) -> Vec<String> {
    let allowed = controller_structures(kind, level);
    if all.len() <= allowed {
        return Vec::new();
    }
    let mut sorted = all.to_vec();
    sorted.sort_by_key(|o| range(o, controller));
    sorted[allowed..].iter().map(|o| id_of(o)).collect()
}

/// Marks the spawns and extensions that are `off` at this controller level.
pub fn switch_spawns(s: &mut Scope) {
    let Some(controller) = s.controller.clone() else { return };
    for kind in ["spawn", "extension"] {
        let all = s.all(kind);
        let off = beyond_limit(&all, &controller, kind, s.level());
        for o in all {
            let is_off = off.contains(&id_of(&o));
            if !matches!(o.get("off"), V::Bool(now) if now == is_off) {
                o.set(atom!("off"), V::Bool(is_off));
            }
        }
    }
}
