// mirror: @screeps/engine/src/processor.js
// parity: FAITHFUL
//! One room's tick: what the game's own creatures want (`npc`, `stronghold`), the orders of every object, then the movement round, then what each object does
//! by itself. The orders live in `creeps`, `power_creeps`, `structures`, `spawns` and `controllers`;
//! the rest in `upkeep`. Everything works on `Scope`, and this module reads off what changed.

use crate::atom;
use crate::constants::construction_cost;
use crate::doc::{Atom, Doc, DocRef, Obj, Val};
use crate::hooks::ProcessorHooks;
use crate::live::{truthy, Node, RoomObjects, V};
use crate::processor::room_orders::{process_room_orders, PlayerOrders};
use crate::processor::creeps::Orders;
use crate::processor::npc::{self, Sides, Wishes};
use crate::processor::scope::{is, is_any, num, put, stored, text, Around, Effects, Scope, Thing, INVADER, KEEPER};
use crate::processor::{creeps, power_creeps, spawns, stronghold, structures, upkeep, RoomCrash, RoomOutcome};
use crate::world::{RoomSnapshot, RoomTerrain};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

/// What the players ordered in one room.
pub type RoomIntents = crate::intents::ObjectOrders;

#[derive(Debug)]
pub struct PendingInsert {
    pub temp_id: u64,
    pub data: Obj,
    /// A pile that was there when the objects had their own turn: the official history shows it in this tick.
    pub is_shown_now: bool,
}

#[derive(Debug)]
pub struct P3RoomResult {
    pub outcome: RoomOutcome,
    /// Newly inserted docs requiring serial Feistel ID + global `seq` assignment in P4.
    pub pending_inserts: Vec<PendingInsert>,
    /// Finalized docs for existing objects (excluding `pending_inserts`) ready to install in P4.
    pub surviving_docs: Vec<DocRef>,
    /// The removed objects that were still there for their own turn, so that the official history shows them once more.
    pub shown_once_more: Vec<String>,
    /// `true` if nothing in the room mutated (so P4 keeps `prev` `Arc<RoomSnapshot>` pointer-equal).
    pub unchanged: bool,
    /// The room's event log of this tick, or nothing when nothing happened that belongs in it.
    pub event_log: Option<Arc<str>>,
    /// Nothing happened: at most the action logs of the tick before were wiped.
    pub is_quiet: bool,
    /// One player hurt another here.
    pub is_pvp: bool,
}

fn untouched(prev: &RoomSnapshot, crash: Option<String>) -> P3RoomResult {
    P3RoomResult {
        outcome: RoomOutcome {
            room: prev.name.clone(),
            next: None,
            added_ids: Vec::new(),
            removed_ids: Vec::new(),
            notifications: Vec::new(),
            crash: crash.map(|message| RoomCrash { room: prev.name.clone(), message }),
            updated_docs: Vec::new(),
        },
        pending_inserts: Vec::new(),
        surviving_docs: Vec::new(),
        shown_once_more: Vec::new(),
        unchanged: true,
        event_log: None,
        is_quiet: true,
        is_pvp: false,
    }
}

/// Processes a single active room inside P3 (thread-safe; `!Send` live heap stays local).
#[allow(clippy::too_many_arguments)]
pub fn process_room_m1(
    prev: &Arc<RoomSnapshot>,
    terrain: &RoomTerrain,
    intents: &RoomIntents,
    orders: &[(String, PlayerOrders)],
    around: Around,
    effects: &mut Effects,
    game_time: u64,
    hooks: &ProcessorHooks,
) -> P3RoomResult {
    if intents.is_empty() && orders.is_empty() && game_time < prev.due(game_time) {
        return untouched(prev, None);
    }
    // A room that fails keeps its last state; it must not take the other rooms down with it.
    let run = AssertUnwindSafe(|| process(prev, terrain, intents, orders, around, effects, game_time, hooks));
    catch_unwind(run).unwrap_or_else(|panic| {
        let message = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|m| m.to_string()))
            .unwrap_or_else(|| "room processor panicked".to_string());
        untouched(prev, Some(message))
    })
}

#[allow(clippy::too_many_arguments)]
fn process(
    prev: &Arc<RoomSnapshot>,
    terrain: &RoomTerrain,
    intents: &RoomIntents,
    orders: &[(String, PlayerOrders)],
    around: Around,
    effects: &mut Effects,
    game_time: u64,
    hooks: &ProcessorHooks,
) -> P3RoomResult {
    let objects = RoomObjects::from_docs(prev.objects.iter().cloned());
    let mut s = Scope::new(objects, terrain, &prev.name, game_time, around, hooks, effects);

    let mut nuke_lands = false;
    let (mut keepers, mut invaders, mut core) = (Vec::new(), Vec::new(), None);
    for (_, o) in s.objects.iter() {
        if truthy(&o.get("actionLog")) {
            o.set(atom!("actionLog"), V::Null);
        }
        if is(o, "creep") {
            put(o, atom!("_ticksToLive"), num(o, "ageTime") - game_time as f64);
            match o.get("user").as_str() {
                Some(KEEPER) => keepers.push(o.clone()),
                Some(INVADER) if !truthy(&o.get("strongholdId")) => invaders.push(o.clone()),
                _ => {}
            }
        }
        if is(o, "invaderCore") && truthy(&o.get("user")) {
            core = Some(o.clone());
        }
        if is(o, "observer") && truthy(&o.get("observeRoom")) {
            o.set(atom!("observeRoom"), V::Null);
        }
        nuke_lands |= is(o, "nuke") && num(o, "landTime") == game_time as f64 + 1.0;
    }

    let mut wishes = Wishes::default();
    if !invaders.is_empty() {
        let sides = Sides::of(&s, Some(INVADER.to_string()));
        invaders.iter().for_each(|i| npc::invader(&s, i, &sides, &mut wishes));
    }
    if let Some(core) = core {
        stronghold::decide(&mut s, &core, &mut wishes);
    }
    keepers.iter().for_each(|k| npc::keeper(&s, k, &mut wishes));
    spawns::switch_spawns(&mut s);

    process_room_orders(orders, &mut s);
    // The game's own creatures come first, as in the official engine.
    for (o, given) in &wishes.0 {
        carry_out(&mut s, o, given);
    }
    if !intents.is_empty() {
        for (id, given) in intents.iter() {
            let Some(o) = s.objects.get(id) else { continue };
            // Nothing may start to grow in a spawn that a nuke is about to empty.
            if nuke_lands && given.contains_key("createCreep") {
                let mut rest = given.clone();
                rest.remove("createCreep");
                carry_out(&mut s, &o, &rest);
            } else {
                carry_out(&mut s, &o, given);
            }
        }
    }

    let protected = if s.in_safe_mode() { s.room_owner() } else { None };
    s.movement.check(&s.objects, terrain, protected.as_deref());
    s.energy_available = s
        .objects
        .iter()
        .filter(|(_, o)| is_any(o, &["spawn", "extension"]) && !truthy(&o.get("off")))
        .map(|(_, o)| stored(o, "energy"))
        .sum();
    let had_a_turn = s.objects.keys_snapshot();
    for key in &had_a_turn {
        if let Some(o) = s.objects.get(key.as_str()) {
            upkeep::tick_object(&mut s, &o);
        }
    }
    s.flush_logs();
    let mut res = result(prev, &s);
    let had_a_turn = |id: &str| had_a_turn.iter().any(|key| key.as_str() == id);
    res.shown_once_more = res.outcome.removed_ids.iter().filter(|id| had_a_turn(id)).cloned().collect();
    for (made, (key, node)) in res.pending_inserts.iter_mut().zip(&s.made) {
        made.is_shown_now = is(node, "energy") && had_a_turn(key);
    }
    res
}

fn carry_out(s: &mut Scope, o: &Thing, given: &Orders) {
    if is(o, "creep") {
        creeps::creep_orders(s, o, given);
    } else if is(o, "powerCreep") {
        power_creeps::power_creep_orders(s, o, given);
    } else {
        structures::structure_orders(s, o, given);
    }
    if let Some(order) = given.get("notifyWhenAttacked") {
        if is_any(o, &["creep", "powerCreep"]) || construction_cost(&text(o, "type")).is_some() {
            let wants = order.get("enabled").and_then(Val::as_bool).unwrap_or(false);
            o.set(atom!("notifyWhenAttacked"), V::Bool(wants));
        }
    }
}

/// The two differ in nothing but an action log that is gone.
fn is_wiped(was: &Obj, now: &Obj) -> bool {
    let (was, now) = (&was.entries, &now.entries);
    let is_same = |((key, was), (other, now)): (&(Atom, Val), &(Atom, Val))| {
        key == other && (was == now || key.as_str() == "actionLog" && now.is_null())
    };
    was.len() == now.len() && was.iter().zip(now.iter()).all(is_same)
}

fn has_actions(o: &Obj) -> bool {
    let actions = o.get("actionLog").and_then(Val::as_obj);
    actions.is_some_and(|all| all.entries.iter().any(|(_, action)| !action.is_null()))
}

/// Compares every object with what it was. Untouched objects keep their document.
fn result(prev: &RoomSnapshot, s: &Scope) -> P3RoomResult {
    let mut res = untouched(prev, None);
    res.surviving_docs.reserve(prev.objects.len());
    for doc in &prev.objects {
        let Some(id) = doc.id() else { continue };
        let Some(node) = s.objects.get(id) else {
            res.outcome.removed_ids.push(id.to_string());
            continue;
        };
        let now = match node.untouched_doc() {
            Some(_) => None,
            None => Some(visible(&node)).filter(|now| *now != doc.obj),
        };
        match now {
            Some(now) => {
                res.is_quiet &= is_wiped(&doc.obj, &now);
                let new_doc = Doc::new(doc.seq, now);
                res.outcome.updated_docs.push(new_doc.clone());
                res.surviving_docs.push(new_doc);
            }
            None => res.surviving_docs.push(doc.clone()),
        }
    }
    for (i, (_, node)) in s.made.iter().enumerate() {
        let mut data = visible(node);
        data.remove("_id");
        res.pending_inserts.push(PendingInsert { temp_id: i as u64 + 1, data, is_shown_now: false });
    }
    res.is_pvp = s.is_pvp;
    res.event_log = (!s.events.is_empty()).then(|| format!("[{}]", s.events).into());
    // What happened is told for one tick, so the room may not rest before that is wiped.
    let is_told = res.event_log.is_some() || res.surviving_docs.iter().any(|doc| has_actions(&doc.obj));
    res.is_quiet &= !is_told && res.outcome.removed_ids.is_empty() && res.pending_inserts.is_empty();
    res.unchanged = !is_told
        && prev.event_log.is_none()
        && res.outcome.updated_docs.is_empty() && res.outcome.removed_ids.is_empty() && res.pending_inserts.is_empty();
    res
}

/// The object without what only this tick needed: names that start with `_`, and unset values.
fn visible(node: &Node) -> Obj {
    fn clean(obj: &mut Obj, is_top: bool) {
        let is_kept = |k: &Atom| !k.as_str().starts_with('_') || is_top && k.as_str() == "_id";
        obj.entries.retain(|(k, v)| is_kept(k) && !v.is_undef());
        for (_, v) in &mut obj.entries {
            clean_value(v);
        }
    }
    fn clean_value(v: &mut Val) {
        match v {
            Val::Obj(o) => clean(o, false),
            Val::Arr(items) => items.iter_mut().for_each(clean_value),
            _ => {}
        }
    }
    let mut obj = node.to_obj();
    clean(&mut obj, true);
    obj
}
