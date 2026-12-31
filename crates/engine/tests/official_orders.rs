//! Every order does here what it does in the official engine.
//!
//! `tools/oracle/orders.js` runs small situations through the unmodified official processor and
//! writes what came out to `fixtures/orders.json`. These tests run the same situations through this
//! engine and compare every object, player, market order and power creep after every tick. Add a
//! situation to `tools/oracle/order-scenarios.js` and run that script to cover something new.

use engine::doc::{Atom, Doc, Id, Obj, Val};
use engine::intents::{TypedIntent, UserIntents};
use engine::policy::{Compat, Policy};
use engine::runner::RunOutput;
use engine::system::{intent_names, sanitize_intent, UNSUPPORTED_INTENTS};
use engine::tick::TickEngine;
use engine::world::{RoomSnapshot, RoomStatus, RoomTerrain, TerrainStore, UserState, World};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use util::json::{self, Json};

const FIXTURES: &str = include_str!("fixtures/orders.json");

/// Actions this engine also shows in the log, for the history viewer.
const EXTRA_ACTIONS: &[&str] = &[
    "move", "transfer", "transferEnergy", "withdraw", "pickup", "drop", "claimController", "signController",
    "processPower",
];

fn scenarios() -> Vec<Json> {
    json::parse(FIXTURES).unwrap().as_arr().unwrap().to_vec()
}

fn list<'j>(j: &'j Json, key: &str) -> &'j [Json] {
    j.get(key).and_then(Json::as_arr).unwrap_or(&[])
}

fn fields<'j>(j: Option<&'j Json>) -> &'j [(String, Json)] {
    j.and_then(Json::as_obj).unwrap_or(&[])
}

fn name(j: &Json) -> &str {
    j.get("name").and_then(Json::as_str).unwrap()
}

fn obj(j: &Json) -> Obj {
    match Val::from_json(j) {
        Val::Obj(o) => o,
        other => panic!("not an object: {other:?}"),
    }
}

fn world_of(scenario: &Json) -> World {
    let mut world = World::new(Policy::new(1, Compat::Private));
    world.policy.vclock.game_time = scenario.get("time").and_then(Json::as_f64).unwrap() as u64;
    let mut terrain = TerrainStore::new();
    let mut by_room: BTreeMap<String, Vec<_>> = BTreeMap::new();
    for (room, tiles) in fields(scenario.get("terrain")) {
        let (x, y) = engine::common::room_name_to_xy(room).unwrap();
        world.meta.insert(room.clone(), x, y, RoomStatus::Normal);
        let mut digits = vec![b'0'; 2500];
        for tile in tiles.as_arr().unwrap() {
            let at = |i: usize| tile.as_arr().unwrap()[i].as_f64().unwrap() as usize;
            digits[at(1) * 50 + at(0)] = b'0' + at(2) as u8;
        }
        terrain.insert(room.clone(), Arc::new(RoomTerrain::from_row_major_digits(&digits)));
        by_room.insert(room.clone(), Vec::new());
    }
    world.terrain = Arc::new(terrain);
    for user in list(scenario, "users") {
        let id = user.get("_id").and_then(Json::as_str).unwrap();
        let mut u = UserState::new(id.into(), id.into(), 20, 0);
        let n = |key: &str| user.get(key).and_then(Json::as_f64).unwrap_or(0.0);
        (u.gcl, u.power, u.money) = (n("gcl"), n("power"), n("money"));
        u.resources = fields(user.get("resources")).iter().map(|(k, v)| (k.clone(), v.as_f64().unwrap())).collect();
        let is_theirs = |c: &&Json| c.get("user").and_then(Json::as_str) == Some(id);
        u.power_creeps = list(scenario, "powerCreeps").iter().filter(is_theirs).map(obj).collect();
        Arc::make_mut(&mut u.code_modules).insert("main".into(), "".into());
        world.users.insert(id.into(), u);
    }
    for o in list(scenario, "objects") {
        let doc = Doc::new(world.ids.next_seq(), obj(o));
        let room = doc.get("room").and_then(Val::as_str).unwrap().to_string();
        world.index.object_room.insert(doc.id().unwrap().into(), room.clone());
        by_room.get_mut(&room).unwrap().push(doc);
    }
    for (room, docs) in by_room {
        for user in world.users.keys() {
            world.index.presence.entry(user.clone()).or_default().insert(room.clone());
        }
        world.rooms.insert(room.clone(), Arc::new(RoomSnapshot::new(room, docs)));
    }
    world.market.orders = list(scenario, "orders").iter().map(|o| Doc::new(world.ids.next_seq(), obj(o))).collect();
    world
}

fn orders_of(scenario: &Json) -> HashMap<String, UserIntents> {
    let custom = HashMap::new();
    let mut by_user = HashMap::new();
    for (user, given) in fields(scenario.get("intents")) {
        let mut intents = UserIntents::new();
        for (id, orders) in fields(given.get("objects")) {
            let by_name = intents.objects.of(id);
            by_name.extend(fields(Some(orders)).iter().map(|(n, o)| (n.clone(), sanitize_intent(n, &obj(o), &custom))));
        }
        for (room, orders) in fields(given.get("room")) {
            let by_name = intents.rooms.entry(room.clone()).or_default();
            by_name.extend(fields(Some(orders)).iter().map(|(n, l)| (n.clone(), l.as_arr().unwrap().iter().map(obj).collect())));
        }
        for (name, l) in fields(given.get("global")) {
            intents.global.insert(name.clone(), l.as_arr().unwrap().iter().map(obj).collect());
        }
        by_user.insert(user.clone(), intents);
    }
    by_user
}

/// The value without unset fields and private names, with its keys in order.
fn plain(v: &Val) -> Option<Json> {
    Some(match v {
        Val::Undef | Val::Null => return None,
        Val::Num(n) if n.is_nan() => return None,
        Val::Obj(o) => {
            let mut fields: Vec<(String, Json)> = Vec::new();
            for (key, v) in &o.entries {
                if key.as_str().starts_with('_') && key.as_str() != "_id" {
                    continue;
                }
                fields.extend(plain(v).map(|v| (key.as_str().to_string(), v)));
            }
            fields.retain(|(k, v)| k != "actionLog" || !fields_empty(v));
            fields.sort_by(|a, b| a.0.cmp(&b.0));
            // The official database merges a new list into nothing as `{"0": ...}`; bots read both alike.
            if !fields.is_empty() && fields.iter().enumerate().all(|(i, (k, _))| *k == i.to_string()) {
                return Some(Json::Arr(fields.into_iter().map(|(_, v)| v).collect()));
            }
            Json::Obj(fields)
        }
        Val::Arr(items) => Json::Arr(items.iter().map(|v| plain(v).unwrap_or(Json::Null)).collect()),
        other => json::parse(&other.to_json_string()).unwrap(),
    })
}

fn fields_empty(v: &Json) -> bool {
    v.as_obj().is_some_and(|f| f.is_empty())
}

/// Things by id; what was made during the test, whose id is a matter of chance, by its content.
fn by_id(things: Vec<Json>, given: &BTreeSet<String>) -> (BTreeMap<String, Json>, Vec<String>) {
    let (mut known, mut new) = (BTreeMap::new(), Vec::new());
    for mut thing in things {
        let id = thing.get("_id").and_then(Json::as_str).unwrap_or("*").to_string();
        if given.contains(&id) {
            known.insert(id, thing);
        } else {
            thing.set("_id", Json::Str("*".into()));
            new.push(thing.to_json_string());
        }
    }
    new.sort();
    (known, new)
}

fn compare(what: &str, ours: Vec<Json>, theirs: Vec<Json>, given: &BTreeSet<String>, out: &mut Vec<String>) {
    let (mut ours, our_new) = by_id(ours, given);
    let (theirs, their_new) = by_id(theirs, given);
    for (id, ours) in &mut ours {
        let official = theirs.get(id).and_then(|t| t.get("actionLog"));
        let is_known = |action: &str| official.is_some_and(|log| log.get(action).is_some());
        if let Json::Obj(fields) = ours {
            for (key, value) in fields.iter_mut().filter(|(k, _)| k == "actionLog") {
                if let Json::Obj(log) = value {
                    log.retain(|(action, _)| !EXTRA_ACTIONS.contains(&action.as_str()) || is_known(action));
                }
                let _ = key;
            }
            fields.retain(|(k, v)| k != "actionLog" || !fields_empty(v));
        }
    }
    for id in ours.keys().chain(theirs.keys()).collect::<BTreeSet<_>>() {
        match (ours.get(id), theirs.get(id)) {
            (Some(a), Some(b)) if a == b => {}
            (Some(a), Some(b)) => {
                let keys: BTreeSet<&String> = fields(Some(a)).iter().chain(fields(Some(b))).map(|(k, _)| k).collect();
                for key in keys.into_iter().filter(|k| a.get(k) != b.get(k)) {
                    let show = |v: Option<&Json>| v.map_or("-".into(), Json::to_json_string);
                    out.push(format!("{what} {id}.{key}: ours {} official {}", show(a.get(key)), show(b.get(key))));
                }
            }
            (Some(_), None) => out.push(format!("{what} {id}: only here")),
            _ => out.push(format!("{what} {id}: only in the official engine")),
        }
    }
    if our_new != their_new {
        out.push(format!("new {what}: ours {our_new:?}\n      official {their_new:?}"));
    }
}

/// The same orders as a native bot gives them, or nothing when it has no such order.
fn typed(intents: &UserIntents) -> Option<Vec<TypedIntent>> {
    if !intents.rooms.is_empty() || !intents.global.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for (id, by_name) in intents.objects.iter() {
        let actor = Id::try_from_str(id)?;
        for (name, o) in by_name {
            let target = || o.get("id").and_then(Val::as_str).and_then(Id::try_from_str);
            let resource = || o.get("resourceType").and_then(Val::as_str).map(Atom::new);
            let amount = || o.get("amount").and_then(Val::as_f64);
            out.push(match name.as_str() {
                "move" => TypedIntent::Move { actor, direction: o.get("direction")?.as_f64().filter(|d| *d > 0.0)? as u8 },
                "harvest" => TypedIntent::Harvest { actor, target: target()? },
                "transfer" => TypedIntent::Transfer { actor, target: target()?, resource: resource()?, amount: amount()? },
                "withdraw" => TypedIntent::Withdraw { actor, target: target()?, resource: resource()?, amount: amount()? },
                "pickup" => TypedIntent::Pickup { actor, target: target()? },
                "drop" => TypedIntent::Drop { actor, resource: resource()?, amount: amount()? },
                "upgradeController" => TypedIntent::UpgradeController { actor, target: target()? },
                "build" => TypedIntent::Build { actor, target: target()? },
                "repair" => TypedIntent::Repair { actor, target: target()? },
                "attack" => TypedIntent::Attack { actor, target: target()? },
                "rangedAttack" => TypedIntent::RangedAttack { actor, target: target()? },
                "heal" => TypedIntent::Heal { actor, target: target()? },
                "rangedHeal" => TypedIntent::RangedHeal { actor, target: target()? },
                _ => return None,
            });
        }
    }
    Some(out)
}

/// The event log with one name for every object that was made on the way, as the two engines number those differently.
fn events_of(log: Option<Json>, given: &BTreeSet<String>) -> Json {
    fn renamed(v: Json, given: &BTreeSet<String>) -> Json {
        match v {
            Json::Arr(all) => Json::Arr(all.into_iter().map(|v| renamed(v, given)).collect()),
            Json::Obj(fields) => Json::Obj(
                fields
                    .into_iter()
                    .map(|(key, v)| match &v {
                        Json::Str(id) if matches!(&*key, "objectId" | "targetId") && !given.contains(&**id) => {
                            (key, Json::Str("new".into()))
                        }
                        _ => (key, renamed(v, given)),
                    })
                    .collect(),
            ),
            other => other,
        }
    }
    renamed(log.and_then(|log| plain(&Val::from_json(&log))).unwrap_or(Json::Arr(Vec::new())), given)
}

fn without_log(things: Vec<Json>) -> Vec<Json> {
    let strip = |thing: Json| match thing {
        Json::Obj(fields) => Json::Obj(fields.into_iter().filter(|(k, _)| k != "actionLog").collect()),
        other => other,
    };
    things.into_iter().map(strip).collect()
}

/// `fast` gives the orders as a native bot, in a world where the fast path may run. It adds to
/// `hot_ticks` the ticks that did. That path keeps no action log.
fn differences(scenario: &Json, fast: bool, hot_ticks: &mut usize) -> Vec<String> {
    let mut world = world_of(scenario);
    let mut orders = orders_of(scenario);
    if fast {
        for given in orders.values_mut() {
            let Some(typed) = typed(given) else { return Vec::new() };
            *given = UserIntents { typed, ..Default::default() };
        }
    }
    let ids = |key: &str| list(scenario, key).iter().filter_map(|o| o.get("_id")?.as_str().map(String::from));
    let given: BTreeSet<String> =
        ["objects", "orders", "powerCreeps", "users"].into_iter().flat_map(ids).collect();
    let mut engine = TickEngine::new(1, None);
    engine.publish_view = !fast;
    engine.processor_hooks.fixed_dice = Some(0.5);
    let totals = |world: &World| -> Vec<(String, f64, f64)> { world.users.values().map(|u| (u.id.clone(), u.gcl, u.power)).collect() };
    let at_start = totals(&world);
    let repeat = scenario.get("repeat").and_then(|v| v.as_f64()).unwrap_or(1.0) as usize;
    let mut out = Vec::new();
    for (i, expected) in list(scenario, "expected").iter().enumerate() {
        let summary = engine.step(&mut world, Vec::new(), |_, job| RunOutput {
            user_id: job.user_id.clone(),
            intents: if i < repeat { orders.get(&job.user_id).cloned().unwrap_or_default() } else { Default::default() },
            ..Default::default()
        });
        *hot_ticks += world.hot_rooms.len();
        world.flush_all_hot_rooms();
        let mut found = Vec::new();
        if !summary.crashed_rooms.is_empty() {
            found.push(format!("crashed: {:?}", summary.crashed_rooms));
        }
        let objects = world.rooms.values().flat_map(|r| &r.objects).filter_map(|d| plain(&Val::Obj(d.obj.clone())));
        let theirs = |key: &str| {
            list(expected, key).iter().filter_map(|o| plain(&Val::from_json(o))).collect::<Vec<_>>()
        };
        let (ours, official) = (objects.collect(), theirs("objects"));
        if fast {
            compare("object", without_log(ours), without_log(official), &given, &mut found);
        } else {
            compare("object", ours, official, &given, &mut found);
            // The fast path keeps no event log either.
            for room in world.rooms.values() {
                let ours = room.event_log.as_deref().map(|log| json::parse(log).unwrap());
                let ours = events_of(ours, &given);
                let official = expected.get("events").and_then(|e| e.get(&room.name));
                let official = events_of(official.cloned(), &given);
                if ours != official {
                    let (ours, official) = (ours.to_json_string(), official.to_json_string());
                    found.push(format!("events of {}: ours {ours}\n      official {official}", room.name));
                }
            }
        }
        for (id, gcl, power) in &at_start {
            let u = &world.users[id];
            if (u.score.control, u.score.power) != (u.gcl - gcl, u.power - power) {
                found.push(format!("the score of {id} is {:?}, but the totals grew from {gcl} and {power} to {} and {}", u.score, u.gcl, u.power));
            }
        }
        let users = world.users.values().map(|u| {
            let resources = u.resources.iter().map(|(k, v)| (k.clone(), Json::Num(*v))).collect();
            Json::Obj(vec![
                ("_id".into(), Json::Str(u.id.clone())),
                ("gcl".into(), Json::Num(u.gcl)),
                ("money".into(), Json::Num(u.money)),
                ("power".into(), Json::Num(u.power)),
                ("resources".into(), Json::Obj(resources)),
            ])
        });
        compare("user", users.collect(), theirs("users"), &given, &mut found);
        let orders = world.market.orders.iter().filter_map(|d| plain(&Val::Obj(d.obj.clone())));
        compare("order", orders.collect(), theirs("orders"), &given, &mut found);
        let creeps = world.users.values().flat_map(|u| &u.power_creeps).filter_map(|c| plain(&Val::Obj(c.clone())));
        compare("power creep", creeps.collect(), theirs("powerCreeps"), &given, &mut found);
        let sent = world.market.transactions.iter().filter_map(|t| plain(&Val::Obj(t.clone())));
        compare("transaction", sent.collect(), theirs("transactions"), &given, &mut found);
        if !found.is_empty() {
            out.extend(found.into_iter().map(|f| format!("  tick {}: {f}", i + 1)));
            break;
        }
    }
    out
}

#[test]
fn every_order_does_what_it_does_in_the_official_engine() {
    check(false);
}

#[test]
fn the_fast_path_does_the_same() {
    assert!(check(true) >= 10, "too few situations reach the fast path to say anything about it");
}

/// Returns how many ticks ran on the fast path.
fn check(fast: bool) -> usize {
    let mut hot_ticks = 0;
    let mut failed = Vec::new();
    let all = scenarios();
    for scenario in &all {
        let found = differences(scenario, fast, &mut hot_ticks);
        if !found.is_empty() {
            failed.push(format!("{}\n{}", name(scenario), found.join("\n")));
        }
    }
    assert!(failed.is_empty(), "{} of {} situations differ:\n{}", failed.len(), all.len(), failed.join("\n"));
    hot_ticks
}

/// An order that is accepted and then ignored is the worst answer a bot can get: it sees success and
/// nothing happens. So every accepted order needs a situation here in which it changes something.
#[test]
fn every_accepted_order_is_covered() {
    let mut covered = BTreeSet::new();
    for scenario in scenarios().iter().filter(|s| s.get("acts").and_then(Json::as_bool) == Some(true)) {
        for (_, given) in fields(scenario.get("intents")) {
            for group in ["objects", "room"] {
                covered.extend(fields(given.get(group)).iter().flat_map(|(_, o)| fields(Some(o))).map(|(n, _)| n.clone()));
            }
            covered.extend(fields(given.get("global")).iter().map(|(n, _)| n.clone()));
        }
    }
    // These never reach the engine rooms: flags and messages belong to the player.
    let elsewhere = ["notify", "createFlag", "removeFlag"];
    let missing: Vec<&str> = intent_names()
        .iter()
        .copied()
        .filter(|n| !covered.contains(*n) && !elsewhere.contains(n) && !UNSUPPORTED_INTENTS.contains(n))
        .collect();
    assert!(missing.is_empty(), "accepted orders without a situation in which they do something: {missing:?}");
}
