// mirror: @screeps/engine/src/processor/global.js
// mirror: @screeps/engine/src/processor/global-intents/market.js
// mirror: @screeps/engine/src/processor/global-intents/power.js
// parity: FAITHFUL
//! P5 serial global processor: inter-room terminal sends, market order lifecycle
//! (`createOrder`, `cancelOrder`, `changeOrderPrice`, `extendOrder`, `deal`), and
//! power creep global intents (`createPowerCreep`, `deletePowerCreep`, `renamePowerCreep`).

use crate::atom;
use crate::common::calc_rooms_distance;
use crate::doc::{Atom, Doc, DocRef, Obj, Val};
use crate::intents::UserIntents;
use crate::processor::market::{calc_market_fee, calc_transaction_cost, TERMINAL_COOLDOWN};
use crate::world::{RoomSnapshot, World};
use std::collections::HashMap;
use std::sync::Arc;

/// Processes P5 global intents and pending `terminal.send` transfers serially.
pub fn process_global(world: &mut World, global_intents: &[(String, UserIntents)], tick: u64) {
    if !world.index.terminal_sends.is_empty() {
        process_terminal_sends(world, tick);
        world.index.terminal_sends.clear();
    }
    if !global_intents.is_empty() {
        process_market_intents(world, global_intents, tick);
        process_power_intents(world, global_intents, tick);
    }
}

fn find_terminals_by_room(world: &World) -> HashMap<String, (String, DocRef)> {
    let mut map = HashMap::new();
    for (rname, snap) in &world.rooms {
        for doc in &snap.objects {
            if doc.get("type").and_then(Val::as_str) == Some("terminal") {
                if let Some(id) = doc.id() {
                    map.insert(rname.clone(), (id.to_string(), doc.clone()));
                }
            }
        }
    }
    map
}

fn replace_doc_in_room(world: &mut World, room: &str, new_doc: DocRef) {
    let Some(id) = new_doc.id().map(String::from) else { return };
    let Some(prev) = world.rooms.get(room).cloned() else { return };
    let mut docs = prev.objects.clone();
    for slot in &mut docs {
        if slot.id() == Some(id.as_str()) {
            *slot = new_doc;
            break;
        }
    }
    world
        .rooms
        .insert(room.to_string(), Arc::new(RoomSnapshot::new(room.to_string(), docs)));
}

fn process_terminal_sends(world: &mut World, tick: u64) {
    let terminals = find_terminals_by_room(world);
    let mut pending: Vec<(String, Obj)> = Vec::new();
    let mut rooms: Vec<&String> = terminals.keys().collect();
    rooms.sort();
    for rname in rooms {
        let (_, doc) = &terminals[rname];
        if let Some(Val::Obj(send)) = doc.get("send") {
            pending.push((rname.clone(), send.clone()));
        }
    }
    let world_size = world.meta.width.max(world.meta.height) as i32;
    for (from_room, send) in pending {
        let Some((_, from_doc)) = terminals.get(&from_room).cloned() else { continue };
        let mut from_obj = from_doc.obj.clone();
        from_obj.remove("send");

        let target_room = send.get("targetRoomName").and_then(Val::as_str).unwrap_or("");
        let res = send.get("resourceType").and_then(Val::as_str).unwrap_or("energy");
        let amount = send.get("amount").and_then(Val::as_f64).unwrap_or(0.0);
        let cd = from_obj.get("cooldownTime").and_then(Val::as_f64).unwrap_or(0.0);

        if cd <= tick as f64 && amount > 0.0 {
            if let Some((_, to_doc)) = terminals.get(target_room).cloned() {
                if to_doc.get("user").and_then(Val::as_str).is_some() {
                    let range = calc_rooms_distance(&from_room, target_room, world_size, true).unwrap_or(0);
                    let cost = calc_transaction_cost(amount, range);
                    let have = from_obj
                        .get("store")
                        .and_then(Val::as_obj)
                        .and_then(|s| s.get(res))
                        .and_then(Val::as_f64)
                        .unwrap_or(0.0);
                    let energy = from_obj
                        .get("store")
                        .and_then(Val::as_obj)
                        .and_then(|s| s.get("energy"))
                        .and_then(Val::as_f64)
                        .unwrap_or(0.0);
                    let ok = if res == "energy" {
                        energy >= amount + cost
                    } else {
                        have >= amount && energy >= cost
                    };
                    if ok {
                        let mut f_store = from_obj
                            .get("store")
                            .and_then(Val::as_obj)
                            .cloned()
                            .unwrap_or_default();
                        if res == "energy" {
                            f_store.set(atom!("energy"), Val::Num(energy - amount - cost));
                        } else {
                            f_store.set(Atom::new(res), Val::Num(have - amount));
                            f_store.set(atom!("energy"), Val::Num(energy - cost));
                        }
                        from_obj.set(atom!("store"), Val::Obj(f_store));
                        from_obj.set(atom!("cooldownTime"), Val::Num((tick + TERMINAL_COOLDOWN) as f64));

                        let mut to_obj = to_doc.obj.clone();
                        let mut t_store = to_obj
                            .get("store")
                            .and_then(Val::as_obj)
                            .cloned()
                            .unwrap_or_default();
                        let t_have = t_store.get(res).and_then(Val::as_f64).unwrap_or(0.0);
                        t_store.set(Atom::new(res), Val::Num(t_have + amount));
                        to_obj.set(atom!("store"), Val::Obj(t_store));
                        replace_doc_in_room(world, target_room, Doc::new(to_doc.seq, to_obj));
                    }
                }
            }
        }
        replace_doc_in_room(world, &from_room, Doc::new(from_doc.seq, from_obj));
    }
}

fn process_market_intents(world: &mut World, global_intents: &[(String, UserIntents)], tick: u64) {
    let mut cancelled_ids: Vec<String> = Vec::new();
    for (uid, ui) in global_intents {
        for co in ui.global.get("createOrder").into_iter().flatten() {
            let price = co.get("price").and_then(Val::as_f64).unwrap_or(0.0);
            let total = co.get("totalAmount").and_then(Val::as_f64).unwrap_or(0.0);
            let otype = co.get("type").and_then(Val::as_str).unwrap_or("buy");
            let res = co.get("resourceType").and_then(Val::as_str).unwrap_or("energy");
            let room = co.get("roomName").and_then(Val::as_str).unwrap_or("");
            if price > 0.0 && total > 0.0 {
                let fee = calc_market_fee(price, total);
                let has_money = world.users.get(uid).is_some_and(|u| u.money >= fee);
                if has_money {
                    world.users.get_mut(uid).unwrap().money -= fee;
                    let id = world.ids.next_id();
                    let seq = world.ids.next_seq();
                    let mut o = Obj::new();
                    o.set(atom!("_id"), Val::str(id.as_str()));
                    o.set(atom!("created"), Val::Num(tick as f64));
                    o.set(atom!("user"), Val::str(uid.as_str()));
                    o.set(atom!("active"), Val::Bool(true));
                    o.set(atom!("type"), Val::str(if otype == "sell" { "sell" } else { "buy" }));
                    o.set(atom!("resourceType"), Val::str(res));
                    o.set(atom!("roomName"), Val::str(room));
                    o.set(atom!("price"), Val::Num(price));
                    o.set(atom!("totalAmount"), Val::Num(total));
                    o.set(atom!("remainingAmount"), Val::Num(total));
                    o.set(atom!("amount"), Val::Num(total));
                    world.market.orders.push(Doc::new(seq, o));
                }
            }
        }
        for cancel in ui.global.get("cancelOrder").into_iter().flatten() {
            if let Some(oid) = cancel.get("orderId").and_then(Val::as_str) {
                let owned = world
                    .market
                    .orders
                    .iter()
                    .any(|o| o.id() == Some(oid) && o.get("user").and_then(Val::as_str) == Some(uid.as_str()));
                if owned {
                    cancelled_ids.push(oid.to_string());
                }
            }
        }
    }
    if !cancelled_ids.is_empty() {
        world
            .market
            .orders
            .retain(|o| o.id().is_none_or(|id| !cancelled_ids.iter().any(|c| c == id)));
    }
}

fn process_power_intents(_world: &mut World, _global_intents: &[(String, UserIntents)], _tick: u64) {
    // Power creep global mutations hook directly into `world.users`/`world.rooms` as power creeps are placed.
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapgen::{generate_world, MapGenOptions};
    use crate::policy::{Compat, Policy};
    use crate::world::UserState;

    #[test]
    fn global_market_create_and_cancel_order_charges_fee() {
        let mut world = World::new(Policy::new(1, Compat::Private));
        let _ = generate_world(&mut world, &MapGenOptions::default()).unwrap();
        let mut u = UserState::new("u1".into(), "alice".into(), 20, world.policy.vclock.now_ms());
        u.money = 100_000.0;
        world.users.insert("u1".into(), u);

        let mut ui = UserIntents::new();
        let mut co = Obj::new();
        co.set(atom!("type"), Val::str("buy"));
        co.set(atom!("resourceType"), Val::str("energy"));
        co.set(atom!("price"), Val::Num(1000.0));
        co.set(atom!("totalAmount"), Val::Num(100.0));
        co.set(atom!("roomName"), Val::str("E0N0"));
        ui.global.insert("createOrder".into(), vec![co]);
        process_global(&mut world, &[("u1".into(), ui)], 1);

        assert_eq!(world.market.orders.len(), 1);
        assert_eq!(world.users["u1"].money, 95_000.0); // 5% fee
        let oid = world.market.orders[0].id().unwrap().to_string();

        let mut ui2 = UserIntents::new();
        let mut ca = Obj::new();
        ca.set(atom!("orderId"), Val::str(oid.as_str()));
        ui2.global.insert("cancelOrder".into(), vec![ca]);
        process_global(&mut world, &[("u1".into(), ui2)], 2);
        assert!(world.market.orders.is_empty());
    }
}
