// mirror: @screeps/engine/src/processor/intents/_damage.js
// mirror: @screeps/engine/src/processor/intents/_create-energy.js
// mirror: @screeps/engine/src/processor/intents/creeps/_die.js
// mirror: @screeps/engine/src/processor/intents/structures/_destroy.js
//! One room during one tick. The handlers change the live objects directly; what changed is read
//! off the objects when the tick is over, so no handler can forget to record a change.

use crate::atom;
use crate::constants::*;
use crate::doc::{Atom, Id, Obj, Val};
use crate::hooks::ProcessorHooks;
use crate::live::{seen_number, seen_truthy, to_number, truthy, Item, Node, RoomObjects, Seen, V};
use crate::processor::movement::Movement;
use crate::processor::rules;
use crate::world::{RoomSnapshot, RoomTerrain, UserState};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use util::json::write_json_string;
use util::num::format_json_number;

pub type Thing = Rc<Node>;

pub const INVADER: &str = "2";
pub const KEEPER: &str = "3";

/// What a room needs to know about the world around it.
#[derive(Clone, Copy)]
pub struct Around<'a> {
    pub rooms: &'a HashMap<String, Arc<RoomSnapshot>>,
    pub users: &'a HashMap<String, UserState>,
    pub now_ms: u64,
    pub world_size: i32,
    /// The room is a novice area now.
    pub novice: bool,
    /// The room is a novice or respawn area now, where no nuke may land or start.
    pub protected: bool,
}

/// What a room's tick does outside the room.
#[derive(Debug, Default)]
pub struct Effects {
    pub gcl: HashMap<String, f64>,
    pub power: HashMap<String, f64>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Attack {
    Melee,
    Ranged,
    RangedMass,
    Dismantle,
    Nuke,
}

pub struct Scope<'a> {
    pub objects: RoomObjects,
    pub terrain: &'a RoomTerrain,
    pub room: &'a str,
    pub time: u64,
    pub around: Around<'a>,
    pub controller: Option<Thing>,
    pub movement: Movement,
    pub hooks: &'a ProcessorHooks,
    pub effects: &'a mut Effects,
    /// Objects made this tick, by their place in `objects` (or a name of their own).
    pub made: Vec<(String, Thing)>,
    logs: util::hash::FxHashMap<String, Thing>,
    /// What happened this tick, as the inside of the JSON list that `Room.getEventLog` reads.
    pub events: String,
    next_key: u64,
    throws: u64,
    /// Energy in all working spawns and extensions once every order is done.
    pub energy_available: f64,
    /// One player hurt another here in this tick.
    pub is_pvp: bool,
}

// ---- reading and writing one object ----

pub fn num(o: &Node, key: &str) -> f64 {
    let v = o.look(key, seen_number).unwrap_or_else(|| to_number(&o.get(key)));
    if v.is_nan() { 0.0 } else { v }
}

pub fn put(o: &Node, key: Atom, value: f64) {
    o.set(key, V::Num(value));
}

pub fn is(o: &Node, kind: &str) -> bool {
    o.look("type", |v| v == Seen::Str(kind))
}

pub fn is_any(o: &Node, kinds: &[&str]) -> bool {
    o.look("type", |v| matches!(v, Seen::Str(t) if kinds.contains(&t)))
}

/// The object's type, or nothing for one that no rule knows.
pub fn kind_of(o: &Node) -> Id {
    o.look("type", |v| if let Seen::Str(kind) = v { Id::try_from_str(kind) } else { None }).unwrap_or(Id::EMPTY)
}

/// Whether there is something other than an empty, zero or false value.
pub fn has_set(o: &Node, key: &str) -> bool {
    o.look(key, seen_truthy)
}

pub fn text(o: &Node, key: &str) -> String {
    o.get(key).as_str().unwrap_or("").to_string()
}

pub fn id_of(o: &Node) -> String {
    text(o, "_id")
}

pub fn owner_of(o: &Node) -> Option<String> {
    o.get("user").as_str().map(String::from)
}

pub fn same_owner(a: &Node, b: &Node) -> bool {
    a.look("user", |a| {
        b.look("user", |b| match (a, b) {
            (Seen::Str(a), Seen::Str(b)) => a == b,
            (Seen::Str(_), _) | (_, Seen::Str(_)) => false,
            _ => true,
        })
    })
}

pub fn has_owner(o: &Node) -> bool {
    o.look("user", |v| matches!(v, Seen::Str(_)))
}

pub fn is_busy_spawning(o: &Node) -> bool {
    has_set(o, "spawning")
}

pub fn pos(o: &Node) -> (i32, i32) {
    (num(o, "x") as i32, num(o, "y") as i32)
}

pub fn range(a: &Node, b: &Node) -> i32 {
    let ((ax, ay), (bx, by)) = (pos(a), pos(b));
    (ax - bx).abs().max((ay - by).abs())
}

pub fn xy(o: &Node) -> V {
    let at = V::empty_obj();
    at.set(atom!("x"), o.get("x"));
    at.set(atom!("y"), o.get("y"));
    at
}

/// The object under `key`, made when it is missing.
pub fn child(o: &Node, key: &'static str) -> Thing {
    if let V::Obj(found) = o.get(key) {
        return found;
    }
    let made = Node::empty();
    o.set(Atom::new(key), V::Obj(made.clone()));
    made
}

pub fn stored(o: &Node, resource: &str) -> f64 {
    match o.look_inside("store", resource, seen_number) {
        Some(n) if !n.is_nan() => n,
        Some(_) => 0.0,
        None => num(&child(o, "store"), resource),
    }
}

pub fn set_stored(o: &Node, resource: &str, amount: f64) {
    put(&child(o, "store"), Atom::new(resource), amount);
}

pub fn add_stored(o: &Node, resource: &str, amount: f64) {
    set_stored(o, resource, stored(o, resource) + amount);
}

/// Everything a holder carries, as `(resource, amount)`.
pub fn contents(o: &Node) -> Vec<(Atom, f64)> {
    match o.get("store") {
        V::Obj(store) => store.keys().into_iter().map(|k| (k.clone(), num(&store, k.as_str()))).collect(),
        _ => Vec::new(),
    }
}

pub fn total_stored(o: &Node) -> f64 {
    contents(o).iter().map(|(_, n)| n).sum()
}

/// The first resource other than energy; a lab holds only one.
pub fn mineral_in(o: &Node) -> Option<String> {
    contents(o).into_iter().find(|(k, n)| k.as_str() != "energy" && *n > 0.0).map(|(k, _)| k.to_string())
}

pub fn capacity_for(o: &Node, resource: &str) -> f64 {
    let mut reserved = 0.0;
    if let V::Obj(per_resource) = o.get("storeCapacityResource") {
        let own = num(&per_resource, resource);
        if own > 0.0 {
            return own;
        }
        reserved = per_resource.keys().iter().map(|k| num(&per_resource, k.as_str())).sum();
    }
    (num(o, "storeCapacity") - reserved).max(0.0)
}

pub fn parts(o: &Node) -> Vec<Thing> {
    match o.get("body") {
        V::Arr(body) => body.borrow().iter().filter_map(|p| p.as_obj().cloned()).collect(),
        _ => Vec::new(),
    }
}

/// The parts of a body, for `take` to read in place.
fn look_at_parts<R>(o: &Node, take: impl FnOnce(&mut dyn DoubleEndedIterator<Item = Item>) -> R) -> R {
    o.look_at_list("body", take)
}

pub fn count_parts(o: &Node) -> usize {
    look_at_parts(o, |parts| parts.count())
}

pub fn has_part(o: &Node, kind: &str) -> bool {
    look_at_parts(o, |parts| parts.map(|p| p.is("type", kind)).any(|is| is))
}

pub fn live_parts(o: &Node, kind: &str) -> f64 {
    look_at_parts(o, |parts| parts.filter(|p| p.is("type", kind) && p.num("hits") > 0.0).count() as f64)
}

/// Strength of all live `kind` parts, boosts included. A part hit earlier in this tick still counts.
pub fn strength(o: &Node, kind: &str, action: &str, per_part: f64) -> f64 {
    let live = |p: &Item| p.num("hits") > 0.0 || p.num("_oldHits") > 0.0;
    look_at_parts(o, |parts| {
        parts.filter(|p| p.is("type", kind) && live(p)).map(|p| per_part * part_boost(p, kind, action)).sum()
    })
}

fn part_boost(part: Item, kind: &str, action: &str) -> f64 {
    part.look("boost", |v| if let Seen::Str(b) = v { rules::boost(kind, b, action) } else { None }).unwrap_or(1.0)
}

/// Work done with `energy_steps` of energy: every step may be done by one boosted part, which adds
/// its extra for free.
pub fn boosted_work(o: &Node, action: &str, per_part: f64, steps: f64) -> f64 {
    let mut extra: Vec<f64> = look_at_parts(o, |parts| {
        parts.filter(|p| p.is("type", "work")).map(|p| (part_boost(p, "work", action) - 1.0) * per_part).collect()
    });
    extra.sort_by(|a, b| b.total_cmp(a));
    (steps + extra.iter().take(steps.max(0.0) as usize).sum::<f64>()).floor()
}

/// Level of the power working on an object. A power stops one tick earlier for most uses, which is
/// what `last_tick` tells apart.
pub fn power_level(o: &Node, power: u32, now: u64, last_tick: bool) -> Option<f64> {
    let found = effects(o).into_iter().find(|e| num(e, "power") == power as f64)?;
    let ends = num(&found, "endTime");
    (ends > now as f64 || last_tick && ends == now as f64).then(|| num(&found, "level"))
}

pub fn effects(o: &Node) -> Vec<Thing> {
    if o.look("effects", |v| v != Seen::Nested) {
        return Vec::new();
    }
    match o.get("effects") {
        V::Arr(all) => all.borrow().iter().filter_map(|e| e.as_obj().cloned()).collect(),
        V::Obj(all) => all.keys().iter().filter_map(|k| all.get(k.as_str()).as_obj().cloned()).collect(),
        _ => Vec::new(),
    }
}

/// Whether the object is invulnerable or under one of `powers`.
pub fn is_shielded(o: &Node, powers: &[u32], now: u64, last_tick: bool) -> bool {
    effects(o).iter().any(|e| {
        let ends = num(e, "endTime");
        (ends > now as f64 || last_tick && ends == now as f64)
            && (num(e, "effect") == EFFECT_INVULNERABILITY || powers.iter().any(|p| num(e, "power") == *p as f64))
    })
}

pub fn order_num(order: &Obj, key: &str) -> f64 {
    order.get(key).and_then(Val::as_f64).unwrap_or(f64::NAN)
}

pub fn order_text<'o>(order: &'o Obj, key: &str) -> &'o str {
    order.get(key).and_then(Val::as_str).unwrap_or("")
}

pub fn object_from(fields: Vec<(&'static str, V)>) -> Thing {
    let o = Node::empty();
    for (k, v) in fields {
        o.set(Atom::new(k), v);
    }
    o
}

pub fn recalc_body(creep: &Node) {
    let mut hits = num(creep, "hits");
    for part in parts(creep).iter().rev() {
        if num(part, "_oldHits") == 0.0 {
            put(part, atom!("_oldHits"), num(part, "hits"));
        }
        put(part, atom!("hits"), hits.min(100.0));
        hits = (hits - 100.0).max(0.0);
    }
    if !truthy(&creep.get("noCapacityRecalc")) {
        let carry = parts(creep).into_iter().filter(|p| is(p, "carry") && num(p, "hits") > 0.0);
        let room = carry.map(|p| CARRY_CAPACITY.get() * part_boost(Item::Live(&p), "carry", "capacity")).sum();
        put(creep, atom!("storeCapacity"), room);
    }
}

impl<'a> Scope<'a> {
    pub fn new(
        objects: RoomObjects,
        terrain: &'a RoomTerrain,
        room: &'a str,
        time: u64,
        around: Around<'a>,
        hooks: &'a ProcessorHooks,
        effects: &'a mut Effects,
    ) -> Self {
        let controller = objects.iter().find(|(_, o)| is(o, "controller")).map(|(_, o)| o.clone());
        Self {
            objects,
            terrain,
            room,
            time,
            around,
            controller,
            movement: Movement::new(),
            hooks,
            effects,
            made: Vec::new(),
            logs: Default::default(),
            events: String::new(),
            next_key: 0,
            throws: 0,
            energy_available: 0.0,
            is_pvp: false,
        }
    }

    pub fn now(&self) -> f64 {
        self.time as f64
    }

    /// A number from 0 up to 1, of the room and tick's own, so that a run can be repeated.
    pub fn dice(&mut self) -> f64 {
        self.throws += 1;
        self.hooks.fixed_dice.unwrap_or_else(|| {
            let seed = util::hash::fx_hash_str(&format!("{}:{}:{}", self.room, self.time, self.throws));
            (seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 11) as f64 / (1u64 << 53) as f64
        })
    }

    pub fn shuffle<T>(&mut self, all: &mut [T]) {
        for i in 0..all.len() {
            all.swap(i, i + (self.dice() * (all.len() - i) as f64) as usize);
        }
    }

    // ---- the action log ----

    pub fn log(&mut self, o: &Node, action: &'static str, what: V) {
        self.logs.entry(id_of(o)).or_insert_with(Node::empty).set(Atom::new(action), what);
    }

    pub fn log_at(&mut self, o: &Node, action: &'static str, target: &Node) {
        self.log(o, action, xy(target));
    }

    /// Logs goods that a creep moved with how much and of what, which the reports of our lanes count. The
    /// official server logs none of these actions.
    pub fn log_goods(&mut self, o: &Node, action: &'static str, target: &Node, resource: &str, amount: f64) {
        let what = object_from(vec![
            ("x", target.get("x")),
            ("y", target.get("y")),
            ("amount", V::Num(amount)),
            ("resourceType", V::str(resource)),
        ]);
        if id_of(target) != id_of(o) {
            what.set(atom!("targetId"), V::str(id_of(target)));
        }
        self.log(o, action, V::Obj(what));
        self.report_amount(o, action, amount);
    }

    /// Writes this tick's actions onto the objects that are still there.
    pub fn flush_logs(&mut self) {
        for (id, log) in self.logs.drain() {
            if let Some(o) = self.objects.get(&id) {
                o.set(atom!("actionLog"), V::Obj(log));
            }
        }
    }

    /// Adds a line to the room's event log. A value that is not set is left out.
    pub fn event(&mut self, event: u32, o: &Node, data: &[(&str, V)]) {
        let out = &mut self.events;
        out.push_str(if out.is_empty() { "" } else { "," });
        out.push_str(&format!(r#"{{"event":{event},"objectId":"#));
        write_json_string(out, &id_of(o));
        if !data.is_empty() {
            out.push_str(r#","data":{"#);
            let mut is_first = true;
            for (key, value) in data {
                if !matches!(value, V::Bool(_) | V::Num(_) | V::Str(_)) {
                    continue;
                }
                out.push_str(if std::mem::take(&mut is_first) { "\"" } else { ",\"" });
                out.push_str(key);
                out.push_str("\":");
                match value {
                    V::Num(n) => out.push_str(&format_json_number(*n)),
                    V::Str(text) => write_json_string(out, text),
                    other => out.push_str(if truthy(other) { "true" } else { "false" }),
                }
            }
            out.push('}');
        }
        out.push('}');
    }

    pub fn moved_goods(&mut self, from: &Node, to: &Node, resource: &str, amount: f64) {
        let data = [("targetId", V::str(id_of(to))), ("resourceType", V::str(resource)), ("amount", V::Num(amount))];
        self.event(EVENT_TRANSFER, from, &data);
    }

    pub fn healed(&mut self, healer: &Node, target: &Node, amount: f64, kind: f64) {
        let data = [("targetId", V::str(id_of(target))), ("amount", V::Num(amount)), ("healType", V::Num(kind))];
        self.event(EVENT_HEAL, healer, &data);
    }

    pub fn repaired(&mut self, by: &Node, target: &Node, amount: f64, energy: f64) {
        let data = [("targetId", V::str(id_of(target))), ("amount", V::Num(amount)), ("energySpent", V::Num(energy))];
        self.event(EVENT_REPAIR, by, &data);
    }

    fn struck(&mut self, attacker: &Node, target: &Node, damage: f64, kind: f64) {
        let data = [("targetId", V::str(id_of(target))), ("damage", V::Num(damage)), ("attackType", V::Num(kind))];
        self.event(EVENT_ATTACK, attacker, &data);
    }

    fn report_amount(&self, o: &Node, action: &str, amount: f64) {
        if let Some(cb) = &self.hooks.actionlog_amounts {
            cb(self.room, &id_of(o), action, amount);
        }
    }

    // ---- finding things ----

    pub fn target(&self, order: &Obj) -> Option<Thing> {
        self.objects.get(order_text(order, "id"))
    }

    pub fn target_within(&self, o: &Node, order: &Obj, reach: i32) -> Option<Thing> {
        self.target(order).filter(|t| range(o, t) <= reach)
    }

    pub fn all(&self, kind: &str) -> Vec<Thing> {
        self.objects.iter().filter(|(_, o)| is(o, kind)).map(|(_, o)| o.clone()).collect()
    }

    pub fn at(&self, x: i32, y: i32, kind: &str) -> Option<Thing> {
        self.objects.near(x, y).into_iter().find(|o| is(o, kind))
    }

    pub fn is_terrain(&self, x: i32, y: i32, mask: u8) -> bool {
        (0..50).contains(&x) && (0..50).contains(&y) && self.terrain.at(x as usize, y as usize) & mask != 0
    }

    // ---- the controller ----

    pub fn room_owner(&self) -> Option<String> {
        self.controller.as_ref().and_then(|c| owner_of(c))
    }

    pub fn level(&self) -> u8 {
        self.controller.as_ref().map_or(0, |c| num(c, "level").max(0.0) as u8)
    }

    pub fn owns_room(&self, o: &Node) -> bool {
        self.controller.as_ref().is_some_and(|c| same_owner(c, o)) && has_owner(o)
    }

    pub fn in_safe_mode(&self) -> bool {
        self.controller.as_ref().is_some_and(|c| num(c, "safeMode") > self.now())
    }

    /// Another player's safe mode stops what this object wants to do.
    pub fn is_stopped_by_safe_mode(&self, o: &Node) -> bool {
        self.in_safe_mode() && !self.owns_room(o)
    }

    /// Whether the structure is one of those the controller's level keeps working: the closest ones.
    pub fn is_active(&self, structure: &Node) -> bool {
        if !has_owner(structure) {
            return true;
        }
        let Some(controller) = self.controller.clone().filter(|c| self.level() > 0 && same_owner(c, structure)) else {
            return false;
        };
        let kind = text(structure, "type");
        let allowed = controller_structures(&kind, self.level());
        if allowed == 0 || controller_structures(&kind, 8) == 1 {
            return allowed > 0;
        }
        let (own_id, own_range) = (id_of(structure), range(structure, &controller));
        let mut closer = 0;
        let mut seen_self = false;
        for key in self.objects.keys_snapshot() {
            let Some(other) = self.objects.get(key.as_str()) else { continue };
            if !is(&other, &kind) || !same_owner(&other, structure) {
                continue;
            }
            if id_of(&other) == own_id {
                seen_self = true;
                continue;
            }
            let other_range = range(&other, &controller);
            if other_range < own_range || other_range == own_range && !seen_self {
                closer += 1;
            }
        }
        closer < allowed
    }

    // ---- making and removing things ----

    /// A new object that nothing in this tick sees yet.
    pub fn make(&mut self, o: Thing) {
        self.next_key += 1;
        self.made.push((format!("made{}", self.next_key), o));
    }

    /// A new object that the rest of the tick works with.
    pub fn make_here(&mut self, o: Thing) {
        self.next_key += 1;
        let key = self.next_key.to_string();
        o.set(atom!("_id"), V::str(key.as_str()));
        self.objects.insert(Atom::new(&key), o.clone());
        self.made.push((key, o));
    }

    /// A new object that stands in the way during this tick, but does nothing itself before the next.
    pub fn make_standing(&mut self, o: Thing) {
        let shape = Node::from_obj(&o.to_obj());
        self.make(o);
        self.objects.insert(Atom::new(&format!("standing{}", self.next_key)), shape);
    }

    pub fn remove(&mut self, o: &Node) {
        let id = id_of(o);
        self.objects.remove(&id);
        self.made.retain(|(key, _)| *key != id);
    }

    pub fn drop_on_tile(&mut self, x: i32, y: i32, amount: f64, resource: &str) {
        let mut left = amount.round();
        if left.is_nan() || left <= 0.0 {
            return;
        }
        if let Some(container) = self.at(x, y, "container").filter(|c| num(c, "hits") > 0.0) {
            left -= fill(&container, resource, left);
        }
        if left <= 0.0 {
            return;
        }
        let same = |o: &Thing| is(o, "energy") && o.get("resourceType").as_str() == Some(resource);
        if let Some(pile) = self.objects.near(x, y).into_iter().find(same) {
            put(&pile, Atom::new(resource), num(&pile, resource) + left);
            return;
        }
        let pile = object_from(vec![
            ("type", V::str("energy")),
            ("x", V::Num(x as f64)),
            ("y", V::Num(y as f64)),
            ("room", V::str(self.room)),
            ("resourceType", V::str(resource)),
        ]);
        put(&pile, Atom::new(resource), left);
        self.make_here(pile);
    }

    pub fn spill(&mut self, o: &Node) {
        let (x, y) = pos(o);
        for (resource, amount) in contents(o) {
            self.drop_on_tile(x, y, amount, resource.as_str());
        }
    }

    /// Takes the amount out of the holder and leaves it on the tile.
    pub fn drop_from(&mut self, o: &Node, resource: &str, amount: f64) {
        if amount > 0.0 {
            add_stored(o, resource, -amount);
            let (x, y) = pos(o);
            self.drop_on_tile(x, y, amount, resource);
        }
    }

    /// Drops one resource down to what fits.
    pub fn drop_excess(&mut self, o: &Node, resource: &str) {
        let excess = total_stored(o) - num(o, "storeCapacity");
        self.drop_from(o, resource, excess.min(stored(o, resource)));
    }

    /// Drops whatever no longer fits, in the official order of resources.
    pub fn drop_overflow(&mut self, o: &Node) {
        for resource in rules::resources() {
            if total_stored(o) <= num(o, "storeCapacity") {
                return;
            }
            if stored(o, resource) > 0.0 {
                self.drop_excess(o, resource);
            }
        }
    }

    // ---- losing things ----

    /// The creep dies. `rate` is how much of its body comes back.
    pub fn die(&mut self, creep: &Node, rate: f64, attack: Option<Attack>) {
        self.remove(creep);
        if attack == Some(Attack::Nuke) {
            return self.event(EVENT_OBJECT_DESTROYED, creep, &[("type", V::str("creep"))]);
        }
        let body = parts(creep);
        let own_decay = num(creep, "tombstoneDecay");
        let decay = if own_decay > 0.0 { own_decay } else { (body.len() as u64 * TOMBSTONE_DECAY_PER_PART.get()) as f64 };
        let tombstone = object_from(vec![
            ("type", V::str("tombstone")),
            ("room", creep.get("room")),
            ("x", creep.get("x")),
            ("y", creep.get("y")),
            ("user", creep.get("user")),
            ("deathTime", V::Num(self.now())),
            ("decayTime", V::Num(self.now() + decay)),
            ("creepId", V::str(id_of(creep))),
            ("creepName", creep.get("name")),
            ("creepTicksToLive", V::Num(num(creep, "ageTime") - self.now())),
            ("creepBody", V::arr(body.iter().map(|p| p.get("type")).collect())),
        ]);
        let said = self.logs.get(&id_of(creep)).map(|log| log.get("say"));
        if let Some(said) = said.filter(|s| truthy(&s.get("isPublic"))) {
            tombstone.set(atom!("creepSaying"), said.get("message"));
        }
        let store = child(&tombstone, "store");
        let is_guest = truthy(&creep.get("userSummoned")) || truthy(&creep.get("strongholdId"));
        if rate > 0.0 && !is_guest {
            let life = if has_part(creep, "claim") { CREEP_CLAIM_LIFE_TIME.get() } else { CREEP_LIFE_TIME.get() } as f64;
            let share = rate * num(creep, "_ticksToLive") / life;
            let mut left: Vec<(String, f64)> = vec![("energy".into(), 0.0)];
            for part in &body {
                if let Some(boost) = part.get("boost").as_str() {
                    match left.iter_mut().find(|(r, _)| r == boost) {
                        Some((_, amount)) => *amount += LAB_BOOST_MINERAL * share,
                        None => left.push((boost.to_string(), LAB_BOOST_MINERAL * share)),
                    }
                    left[0].1 += LAB_BOOST_ENERGY * share;
                }
                let cost = bodypart_cost(&text(part, "type")).unwrap_or(0.0);
                left[0].1 += (cost * share).min(CREEP_PART_MAX_ENERGY);
            }
            for (_, amount) in &mut left {
                *amount = amount.floor();
            }
            left.extend(contents(creep).into_iter().map(|(r, amount)| (r.to_string(), amount)));
            let (x, y) = pos(creep);
            let container = self.at(x, y, "container").filter(|c| num(c, "hits") > 0.0);
            for (resource, mut amount) in left {
                if amount > 0.0 {
                    if let Some(container) = &container {
                        amount -= fill(container, &resource, amount);
                    }
                }
                if amount > 0.0 {
                    put(&store, Atom::new(&resource), num(&store, &resource) + amount);
                }
            }
        }
        self.make(tombstone);
        self.event(EVENT_OBJECT_DESTROYED, creep, &[("type", V::str("creep"))]);
    }

    /// The structure falls and leaves a ruin.
    pub fn destroy(&mut self, structure: &Node, attack: Option<Attack>) {
        self.remove(structure);
        if is(structure, "spawn") {
            if let Some(unborn) = self.creep_inside(structure) {
                self.remove(&unborn);
            }
        }
        if is(structure, "invaderCore") {
            super::stronghold::core_falls(self, structure);
        }
        if attack == Some(Attack::Nuke) {
            return;
        }
        let kind = text(structure, "type");
        let was = object_from(vec![
            ("id", V::str(id_of(structure))),
            ("type", V::str(kind.as_str())),
            ("hits", V::Num(0.0)),
            ("hitsMax", structure.get("hitsMax")),
        ]);
        let mut decays = self.now() + rules::ruin_decay(&kind).unwrap_or(RUIN_DECAY.get() as f64);
        for e in effects(structure) {
            if num(&e, "effect") == EFFECT_COLLAPSE_TIMER {
                decays = decays.max(num(&e, "endTime"));
            }
        }
        let ruin = object_from(vec![
            ("type", V::str("ruin")),
            ("room", structure.get("room")),
            ("x", structure.get("x")),
            ("y", structure.get("y")),
            ("structure", V::Obj(was.clone())),
            ("destroyTime", V::Num(self.now())),
            ("decayTime", V::Num(decays)),
        ]);
        if let Some(user) = owner_of(structure) {
            was.set(atom!("user"), V::str(user.as_str()));
            ruin.set(atom!("user"), V::str(user));
        }
        let store = structure.get("store");
        ruin.set(atom!("store"), if store.is_plain_obj() { store } else { V::empty_obj() });
        self.make(ruin);
    }

    /// The creep a spawn is working on.
    pub fn creep_inside(&self, spawn: &Node) -> Option<Thing> {
        let name = spawn.get("spawning").get("name").as_str()?.to_string();
        let (x, y) = pos(spawn);
        let here = self.objects.near(x, y).into_iter();
        here.filter(|o| is(o, "creep") && same_owner(o, spawn)).find(|o| text(o, "name") == name)
    }

    /// A rampart takes the hits for whatever stands under it.
    pub fn behind_rampart(&self, target: Thing) -> Thing {
        let (x, y) = pos(&target);
        self.at(x, y, "rampart").unwrap_or(target)
    }

    pub fn damage(&mut self, attacker: &Node, target: &Thing, amount: f64, attack: Attack) {
        if num(target, "hits") == 0.0 {
            return;
        }
        let player = |o: &Node| owner_of(o).filter(|u| u != "2" && u != "3");
        if let (false, Some(from), Some(to)) = (self.is_pvp, player(attacker), player(target)) {
            self.is_pvp = from != to;
        }
        let mut hit_back = 0.0;
        let is_creep = is_any(target, &["creep", "powerCreep"]);
        if is_creep {
            let (x, y) = pos(attacker);
            if is(target, "creep") && attack == Attack::Melee && self.at(x, y, "rampart").is_none() {
                hit_back = strength(target, "attack", "attack", ATTACK_POWER.get());
            }
            put(target, atom!("_damage"), num(target, "_damage") + amount);
        } else {
            let holds = attack != Attack::Nuke && is_any(target, &["constructedWall", "rampart"]);
            if holds && is_shielded(target, &[PWR_FORTIFY], self.time, false) {
                return;
            }
            put(target, atom!("hits"), num(target, "hits") - amount);
        }
        if is(target, "powerBank") {
            hit_back = amount * POWER_BANK_HIT_BACK;
        }
        if self.in_safe_mode() && self.owns_room(attacker) {
            hit_back = 0.0;
        }
        if is(target, "constructedWall") && truthy(&target.get("decayTime")) {
            self.clear_newbie_walls();
        } else if num(target, "hits") <= 0.0 {
            self.destroy(target, Some(attack));
            if !is_creep {
                self.event(EVENT_OBJECT_DESTROYED, target, &[("type", target.get("type"))]);
            }
        }
        if is(attacker, "creep") {
            match attack {
                Attack::Melee | Attack::Dismantle => self.log_at(attacker, "attack", target),
                Attack::Ranged => self.log_at(attacker, "rangedAttack", target),
                Attack::RangedMass | Attack::Nuke => {}
            }
        }
        if is_creep || is_any(target, &["link", "lab", "tower", "factory", "invaderCore"]) {
            self.log_at(target, "attacked", attacker);
        }
        if hit_back > 0.0 {
            put(attacker, atom!("_damage"), num(attacker, "_damage") + hit_back);
            self.log_at(attacker, "attacked", target);
            self.struck(target, attacker, hit_back, EVENT_ATTACK_TYPE_HIT_BACK);
        }
        let kind = match attack {
            Attack::Melee => EVENT_ATTACK_TYPE_MELEE,
            Attack::Ranged => EVENT_ATTACK_TYPE_RANGED,
            Attack::RangedMass => EVENT_ATTACK_TYPE_RANGED_MASS,
            Attack::Dismantle => EVENT_ATTACK_TYPE_DISMANTLE,
            Attack::Nuke => EVENT_ATTACK_TYPE_NUKE,
        };
        self.struck(attacker, target, amount, kind);
    }

    fn clear_newbie_walls(&mut self) {
        for wall in self.all("constructedWall") {
            if truthy(&wall.get("decayTime")) && owner_of(&wall).is_some() {
                self.remove(&wall);
            }
        }
    }
}

/// Puts what fits into the holder and returns how much that was.
fn fill(holder: &Node, resource: &str, amount: f64) -> f64 {
    let fits = amount.min(num(holder, "storeCapacity") - total_stored(holder)).max(0.0);
    if fits > 0.0 {
        add_stored(holder, resource, fits);
    }
    fits
}
