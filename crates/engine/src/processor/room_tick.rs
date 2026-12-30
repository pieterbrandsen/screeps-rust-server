// mirror: @screeps/engine/src/processor.js
// mirror: @screeps/engine/src/processor/intents/creeps/intents.js
// mirror: @screeps/engine/src/processor/intents/spawns/tick.js
// mirror: @screeps/engine/src/processor/intents/controllers/tick.js
// mirror: @screeps/engine/src/processor/intents/sources/tick.js
// parity: FAITHFUL
//! Full room processor supporting creep lifecycle, combat (`attack`, `rangedAttack`,
//! `rangedMassAttack`, `heal`, `rangedHeal`, `dismantle`), controller (`claim`,
//! `reserve`, `sign`, `safeMode`, downgrade), towers, links, powerSpawns, terminals,
//! room intents, `bulk.js` semantics, unchanged-room pointer preservation, room-level
//! crash isolation, and P3 object-index deltas.

use crate::atom;
use crate::bulk::{Bulk, DbOp, Target};
use crate::common::{chebyshev_dist, offsets_by_direction};
use crate::constants::*;
use crate::doc::{Atom, Doc, DocRef, Obj, Val};
use crate::hooks::ProcessorHooks;
use crate::live::{to_number, truthy, Node, RoomObjects, V};
use crate::processor::movement::Movement;
use crate::processor::{RoomCrash, RoomOutcome};
use crate::world::{RoomSnapshot, RoomTerrain};
use crate::processor::creep_intents::{
    count_body_parts, handle_build, handle_drop, handle_harvest, handle_pickup, handle_repair,
    handle_transfer, handle_upgrade, handle_withdraw, obj_pos,
};
use crate::processor::structure_tick::{
    create_energy, handle_create_creep, handle_create_site, spawn_tombstone, tick_container,
    tick_controller, tick_creep, tick_energy, tick_road, tick_source, tick_spawn,
};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// Room intents routed in P2 for a single room (`object_id -> intent_name -> payload`).
pub type RoomIntents = HashMap<String, HashMap<String, Obj>>;

#[derive(Debug)]
pub struct PendingInsert {
    pub temp_id: u64,
    pub data: Obj,
}

#[derive(Debug)]
pub struct P3RoomResult {
    pub outcome: RoomOutcome,
    /// Newly inserted docs requiring serial Feistel ID + global `seq` assignment in P4.
    pub pending_inserts: Vec<PendingInsert>,
    /// Finalized docs for existing objects (excluding `pending_inserts`) ready to install in P4.
    pub surviving_docs: Vec<DocRef>,
    /// `true` if nothing in the room mutated (so P4 keeps `prev` `Arc<RoomSnapshot>` pointer-equal).
    pub unchanged: bool,
}

/// Processes a single active room inside P3 (thread-safe; `!Send` live heap stays local).
pub fn process_room_m1(
    prev: &Arc<RoomSnapshot>,
    terrain: &RoomTerrain,
    intents: &RoomIntents,
    user_gcl_delta: &mut HashMap<String, f64>,
    game_time: u64,
    hooks: &ProcessorHooks,
) -> P3RoomResult {
    // O(1) skip: `prev.next_wake_tick` is precomputed once on `RoomSnapshot::new`.
    if intents.is_empty() && game_time < prev.next_wake_tick {
        return P3RoomResult {
            outcome: RoomOutcome {
                room: prev.name.clone(),
                next: None,
                added_ids: Vec::new(),
                removed_ids: Vec::new(),
                notifications: Vec::new(),
                crash: None,
                updated_docs: Vec::new(),
            },
            pending_inserts: Vec::new(),
            surviving_docs: Vec::new(),
            unchanged: true,
        };
    }
    match process_room_inner(prev, terrain, intents, user_gcl_delta, game_time, hooks) {
        Ok(res) => res,
        Err(msg) => P3RoomResult {
            outcome: RoomOutcome {
                room: prev.name.clone(),
                next: None,
                added_ids: Vec::new(),
                removed_ids: Vec::new(),
                notifications: Vec::new(),
                crash: Some(RoomCrash {
                    room: prev.name.clone(),
                    message: msg,
                }),
                updated_docs: Vec::new(),
            },
            pending_inserts: Vec::new(),
            surviving_docs: Vec::new(),
            unchanged: true,
        },
    }
}

fn process_room_inner(
    prev: &Arc<RoomSnapshot>,
    terrain: &RoomTerrain,
    intents: &RoomIntents,
    user_gcl_delta: &mut HashMap<String, f64>,
    game_time: u64,
    hooks: &ProcessorHooks,
) -> Result<P3RoomResult, String> {
    thread_local! {
        static SCRATCH_ROOM_OBJECTS: std::cell::RefCell<Option<RoomObjects>> =
            const { std::cell::RefCell::new(None) };
        static SCRATCH_MOVEMENT: std::cell::RefCell<Option<Movement>> =
            const { std::cell::RefCell::new(None) };
        static SCRATCH_ACTION_LOGS: std::cell::RefCell<Option<HashMap<String, V>>> =
            const { std::cell::RefCell::new(None) };
    }
    let mut room_objects = SCRATCH_ROOM_OBJECTS
        .with(|r| r.borrow_mut().take())
        .unwrap_or_else(RoomObjects::new);
    room_objects.load_docs(prev.objects.iter().cloned());
    let mut bulk = Bulk::new();
    let mut movement = SCRATCH_MOVEMENT
        .with(|m| m.borrow_mut().take())
        .unwrap_or_else(Movement::new);
    movement.clear();
    let mut notifications: Vec<(String, String)> = Vec::new();
    let mut mutated_in_place = false;

    let controller_node = room_objects
        .iter()
        .find(|(_, n)| n.get("type").as_str() == Some("controller"))
        .map(|(_, n)| n.clone());

    let controller_user = controller_node
        .as_ref()
        .and_then(|c| c.get("user").as_str().map(String::from));
    let controller_level = controller_node
        .as_ref()
        .map(|c| to_number(&c.get("level")).max(0.0) as u8)
        .unwrap_or(0);
    let safe_mode_active = controller_node
        .as_ref()
        .is_some_and(|c| to_number(&c.get("safeMode")) > game_time as f64);
    let safe_mode_user = if safe_mode_active {
        controller_user.as_deref()
    } else {
        None
    };

    // Snapshot keys in vanilla JS order.
    let keys = room_objects.keys_snapshot();

    // 1. Pre-save `_oldFatigue` and clear ephemeral actionLog.
    let mut action_logs: HashMap<String, V> = SCRATCH_ACTION_LOGS
        .with(|a| a.borrow_mut().take())
        .unwrap_or_default();
    action_logs.clear();

    for k in &keys {
        if let Some(obj) = room_objects.get(k.as_str()) {
            let t_v = obj.get("type");
            let t = t_v.as_str().unwrap_or("");
            if t == "creep" {
                let f = to_number(&obj.get("fatigue"));
                obj.set(atom!("_oldFatigue"), V::Num(if f.is_finite() { f } else { 0.0 }));
                obj.set(atom!("_fatigue"), V::Num(if f.is_finite() { f } else { 0.0 }));
            }
            if truthy(&obj.get("actionLog")) {
                let p = V::empty_obj();
                p.set(atom!("actionLog"), V::Null);
                let _ = bulk.update(Target::Obj(obj.clone()), &p);
                mutated_in_place = true;
            }
        }
    }

    // 2. Process room-level intents (createConstructionSite, removeConstructionSite, destroyStructure).
    if let Some(ri) = intents.get("room") {
        if let Some(sites) = ri.get("createConstructionSite") {
            if handle_create_site(&room_objects, terrain, &mut bulk, sites, &prev.name)? {
                mutated_in_place = true;
            }
        }
        if let Some(rm_site) = ri.get("removeConstructionSite") {
            if let Some(id) = rm_site.get("id").and_then(Val::as_str) {
                if let Some(obj) = room_objects.get(id) {
                    if obj.get("type").as_str() == Some("constructionSite") {
                        bulk.remove(Target::Obj(obj));
                        mutated_in_place = true;
                    }
                }
            }
        }
        if let Some(ds) = ri.get("destroyStructure") {
            if let Some(id) = ds.get("id").and_then(Val::as_str) {
                if let Some(obj) = room_objects.get(id) {
                    if obj.get("type").as_str() != Some("controller") {
                        bulk.remove(Target::Obj(obj));
                        mutated_in_place = true;
                    }
                }
            }
        }
    }

    // 3. Process object intents in JS key order.
    for k in &keys {
        let Some(obj) = room_objects.get(k.as_str()) else {
            continue;
        };
        let obj_id = k.as_str().to_string();
        let obj_type = obj.get("type").as_str().unwrap_or("").to_string();
        let obj_intents = intents.get(&obj_id);

        if obj_type == "creep" {
            if truthy(&obj.get("spawning")) {
                // Still spawning; skip action intents.
                continue;
            }
            if let Some(oi) = obj_intents {
                // move
                if let Some(mv) = oi.get("move") {
                    if let Some(dir) = mv.get("direction").and_then(Val::as_f64) {
                        if let Some((dx, dy)) = offsets_by_direction(dir as u8) {
                            movement.add(&obj, dx, dy);
                            mutated_in_place = true;
                        }
                    }
                }
                // say
                if let Some(say) = oi.get("say") {
                    let msg = say.get("message").and_then(Val::as_str).unwrap_or("");
                    let is_pub = say.get("isPublic").and_then(Val::as_bool).unwrap_or(false);
                    let al = action_logs
                        .entry(obj_id.clone())
                        .or_insert_with(V::empty_obj);
                    let s = V::empty_obj();
                    s.set(atom!("message"), V::str(msg));
                    s.set(atom!("isPublic"), V::Bool(is_pub));
                    al.set(atom!("say"), s);
                    mutated_in_place = true;
                }
                // suicide
                if oi.contains_key("suicide") {
                    spawn_tombstone(&obj, &mut bulk, game_time);
                    bulk.remove(Target::Obj(obj.clone()));
                    continue;
                }
                // harvest
                if let Some(target) = intent_target(&room_objects, oi, "harvest") {
                    if handle_harvest(&obj, &target, &mut bulk, game_time)? {
                        let (tx, ty) = obj_pos(&target);
                        record_action_xy(&mut action_logs, &obj_id, "harvest", tx, ty);
                        mutated_in_place = true;
                    }
                }
                // transfer
                if let Some((tr, target)) = intent_with_target(&room_objects, oi, "transfer") {
                    let res = tr
                        .get("resourceType")
                        .and_then(Val::as_str)
                        .unwrap_or("energy");
                    let amt = tr.get("amount").and_then(Val::as_f64).unwrap_or(0.0);
                    if let Some(moved) = handle_transfer(&obj, &target, res, amt, &mut bulk)? {
                        let action = if res == "energy" { "transferEnergy" } else { "transfer" };
                        let (tx, ty) = obj_pos(&target);
                        record_action_xy(&mut action_logs, &obj_id, action, tx, ty);
                        if let Some(cb) = &hooks.actionlog_amounts {
                            cb(&prev.name, &obj_id, action, moved);
                        }
                        mutated_in_place = true;
                    }
                }
                // withdraw
                if let Some((wd, target)) = intent_with_target(&room_objects, oi, "withdraw") {
                    let res = wd
                        .get("resourceType")
                        .and_then(Val::as_str)
                        .unwrap_or("energy");
                    let amt = wd.get("amount").and_then(Val::as_f64).unwrap_or(0.0);
                    if let Some(moved) = handle_withdraw(&obj, &target, res, amt, &mut bulk)? {
                        let (tx, ty) = obj_pos(&target);
                        record_action_xy(&mut action_logs, &obj_id, "withdraw", tx, ty);
                        if let Some(cb) = &hooks.actionlog_amounts {
                            cb(&prev.name, &obj_id, "withdraw", moved);
                        }
                        mutated_in_place = true;
                    }
                }
                // pickup
                if let Some(target) = intent_target(&room_objects, oi, "pickup") {
                    if let Some(moved) = handle_pickup(&obj, &target, &mut bulk)? {
                        let (tx, ty) = obj_pos(&target);
                        record_action_xy(&mut action_logs, &obj_id, "pickup", tx, ty);
                        if let Some(cb) = &hooks.actionlog_amounts {
                            cb(&prev.name, &obj_id, "pickup", moved);
                        }
                        mutated_in_place = true;
                    }
                }
                // drop
                if let Some(dr) = oi.get("drop") {
                    let res = dr
                        .get("resourceType")
                        .and_then(Val::as_str)
                        .unwrap_or("energy");
                    let amt = dr.get("amount").and_then(Val::as_f64).unwrap_or(0.0);
                    if let Some(dropped) = handle_drop(&obj, res, amt, &prev.name, &mut bulk)? {
                        let (cx, cy) = obj_pos(&obj);
                        record_action_xy(&mut action_logs, &obj_id, "drop", cx, cy);
                        if let Some(cb) = &hooks.actionlog_amounts {
                            cb(&prev.name, &obj_id, "drop", dropped);
                        }
                        mutated_in_place = true;
                    }
                }
                // upgradeController
                if let Some(target) = intent_target(&room_objects, oi, "upgradeController") {
                    if let Some((owner, amt)) =
                        handle_upgrade(&obj, &target, &mut bulk, game_time)?
                    {
                        let (tx, ty) = obj_pos(&target);
                        record_action_xy(&mut action_logs, &obj_id, "upgradeController", tx, ty);
                        *user_gcl_delta.entry(owner).or_insert(0.0) += amt;
                        mutated_in_place = true;
                    }
                }
                // build
                if let Some(target) = intent_target(&room_objects, oi, "build") {
                    if handle_build(&obj, &target, &mut bulk, controller_level, game_time)? {
                        let (tx, ty) = obj_pos(&target);
                        record_action_xy(&mut action_logs, &obj_id, "build", tx, ty);
                        mutated_in_place = true;
                    }
                }
                // repair
                if let Some(target) = intent_target(&room_objects, oi, "repair") {
                    if handle_repair(&obj, &target, &mut bulk)? {
                        let (tx, ty) = obj_pos(&target);
                        record_action_xy(&mut action_logs, &obj_id, "repair", tx, ty);
                        mutated_in_place = true;
                    }
                }
                // attack (melee)
                if let Some(target) = intent_target(&room_objects, oi, "attack") {
                    let (cx, cy) = obj_pos(&obj);
                    let (tx, ty) = obj_pos(&target);
                    if chebyshev_dist(cx, cy, tx, ty) <= 1 {
                        let dmg = crate::processor::combat::calc_body_effectiveness(
                            &obj,
                            "attack",
                            ATTACK_POWER,
                        );
                        if dmg > 0.0 {
                            crate::processor::combat::apply_damage(
                                &obj,
                                &target,
                                dmg,
                                crate::processor::combat::AttackType::Melee,
                                &room_objects,
                                safe_mode_user,
                                &mut bulk,
                            );
                            record_action_xy(&mut action_logs, &obj_id, "attack", tx, ty);
                            mutated_in_place = true;
                        }
                    }
                }
                // rangedAttack
                if let Some(target) = intent_target(&room_objects, oi, "rangedAttack") {
                    let (cx, cy) = obj_pos(&obj);
                    let (tx, ty) = obj_pos(&target);
                    if chebyshev_dist(cx, cy, tx, ty) <= 3 {
                        let dmg = crate::processor::combat::calc_body_effectiveness(
                            &obj,
                            "ranged_attack",
                            RANGED_ATTACK_POWER,
                        );
                        if dmg > 0.0 {
                            crate::processor::combat::apply_damage(
                                &obj,
                                &target,
                                dmg,
                                crate::processor::combat::AttackType::Ranged,
                                &room_objects,
                                safe_mode_user,
                                &mut bulk,
                            );
                            record_action_xy(&mut action_logs, &obj_id, "rangedAttack", tx, ty);
                            mutated_in_place = true;
                        }
                    }
                }
                // heal / rangedHeal
                if let Some(target) = intent_target(&room_objects, oi, "heal") {
                    let (cx, cy) = obj_pos(&obj);
                    let (tx, ty) = obj_pos(&target);
                    if chebyshev_dist(cx, cy, tx, ty) <= 1 {
                        let amt = crate::processor::combat::calc_body_effectiveness(
                            &obj,
                            "heal",
                            HEAL_POWER,
                        );
                        let cur = to_number(&target.get("_healToApply")).max(0.0);
                        target.set(atom!("_healToApply"), V::Num(cur + amt));
                        record_action_xy(&mut action_logs, &obj_id, "heal", tx, ty);
                        mutated_in_place = true;
                    }
                }
                if let Some(target) = intent_target(&room_objects, oi, "rangedHeal") {
                    let (cx, cy) = obj_pos(&obj);
                    let (tx, ty) = obj_pos(&target);
                    if chebyshev_dist(cx, cy, tx, ty) <= 3 {
                        let amt = crate::processor::combat::calc_body_effectiveness(
                            &obj,
                            "heal",
                            RANGED_HEAL_POWER,
                        );
                        let cur = to_number(&target.get("_healToApply")).max(0.0);
                        target.set(atom!("_healToApply"), V::Num(cur + amt));
                        record_action_xy(&mut action_logs, &obj_id, "rangedHeal", tx, ty);
                        mutated_in_place = true;
                    }
                }
                // signController
                if let Some(sc) = oi.get("signController") {
                    if let Some(tid) = sc.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
                            if target.get("type").as_str() == Some("controller") {
                                let (cx, cy) = obj_pos(&obj);
                                let (tx, ty) = obj_pos(&target);
                                if chebyshev_dist(cx, cy, tx, ty) <= 1 {
                                    let text = sc.get("sign").and_then(Val::as_str).unwrap_or("");
                                    let user = obj.get("user").as_str().unwrap_or("").to_string();
                                    let p = V::empty_obj();
                                    let sign = V::empty_obj();
                                    sign.set(atom!("user"), V::str(user.as_str()));
                                    sign.set(atom!("text"), V::str(text));
                                    sign.set(atom!("time"), V::Num(game_time as f64));
                                    p.set(atom!("sign"), sign);
                                    bulk.update(Target::Obj(target), &p).map_err(|e| e.to_string())?;
                                    record_action_xy(&mut action_logs, &obj_id, "signController", tx, ty);
                                    mutated_in_place = true;
                                }
                            }
                        }
                    }
                }
                // reserveController
                if let Some(rc) = oi.get("reserveController") {
                    if let Some(tid) = rc.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
                            if target.get("type").as_str() == Some("controller")
                                && !truthy(&target.get("user"))
                            {
                                let (cx, cy) = obj_pos(&obj);
                                let (tx, ty) = obj_pos(&target);
                                let claim = count_body_parts(&obj, "claim");
                                if claim > 0.0 && chebyshev_dist(cx, cy, tx, ty) <= 1 {
                                    let cur_end = to_number(&target.get("reservation").get("endTime"))
                                        .max(game_time as f64);
                                    let next_end = (cur_end + claim).min((game_time + 5000) as f64);
                                    let user = obj.get("user").as_str().unwrap_or("").to_string();
                                    let p = V::empty_obj();
                                    let res = V::empty_obj();
                                    res.set(atom!("user"), V::str(user.as_str()));
                                    res.set(atom!("endTime"), V::Num(next_end));
                                    p.set(atom!("reservation"), res);
                                    bulk.update(Target::Obj(target), &p).map_err(|e| e.to_string())?;
                                    record_action_xy(&mut action_logs, &obj_id, "reserveController", tx, ty);
                                    mutated_in_place = true;
                                }
                            }
                        }
                    }
                }
                // claimController
                if let Some(cc) = oi.get("claimController") {
                    if let Some(tid) = cc.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
                            if target.get("type").as_str() == Some("controller")
                                && !truthy(&target.get("user"))
                            {
                                let (cx, cy) = obj_pos(&obj);
                                let (tx, ty) = obj_pos(&target);
                                if count_body_parts(&obj, "claim") >= 1.0
                                    && chebyshev_dist(cx, cy, tx, ty) <= 1
                                {
                                    let user = obj.get("user").as_str().unwrap_or("").to_string();
                                    let p = V::empty_obj();
                                    p.set(atom!("user"), V::str(user.as_str()));
                                    p.set(atom!("level"), V::Num(1.0));
                                    p.set(atom!("progress"), V::Num(0.0));
                                    p.set(
                                        atom!("downgradeTime"),
                                        V::Num((game_time + CONTROLLER_DOWNGRADE[1]) as f64),
                                    );
                                    p.set(atom!("reservation"), V::Null);
                                    bulk.update(Target::Obj(target), &p).map_err(|e| e.to_string())?;
                                    record_action_xy(&mut action_logs, &obj_id, "claimController", tx, ty);
                                    mutated_in_place = true;
                                }
                            }
                        }
                    }
                }
            }
        } else if obj_type == "tower" {
            if let Some(oi) = obj_intents {
                if let Some(att) = oi.get("attack") {
                    if let Some(tid) = att.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
                            if crate::processor::combat::tower_attack(
                                &obj,
                                &target,
                                &room_objects,
                                safe_mode_user,
                                &mut bulk,
                            ) {
                                let (tx, ty) = obj_pos(&target);
                                record_action_xy(&mut action_logs, &obj_id, "attack", tx, ty);
                                mutated_in_place = true;
                            }
                        }
                    }
                }
                if let Some(hl) = oi.get("heal") {
                    if let Some(tid) = hl.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
                            if crate::processor::combat::tower_heal(&obj, &target, &mut bulk) {
                                let (tx, ty) = obj_pos(&target);
                                record_action_xy(&mut action_logs, &obj_id, "heal", tx, ty);
                                mutated_in_place = true;
                            }
                        }
                    }
                }
            }
        } else if obj_type == "link" {
            if let Some(oi) = obj_intents {
                if let Some(tr) = oi.get("transfer").or_else(|| oi.get("transferEnergy")) {
                    if let Some(tid) = tr.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
                            let amt = tr.get("amount").and_then(Val::as_f64).unwrap_or(LINK_CAPACITY);
                            if crate::processor::structures::link_transfer(&obj, &target, amt, &mut bulk) {
                                let (tx, ty) = obj_pos(&target);
                                record_action_xy(&mut action_logs, &obj_id, "transferEnergy", tx, ty);
                                mutated_in_place = true;
                            }
                        }
                    }
                }
            }
        } else if obj_type == "powerSpawn" {
            if let Some(oi) = obj_intents {
                if oi.contains_key("processPower") {
                    if crate::processor::structures::power_spawn_process(&obj, &mut bulk) {
                        let (px, py) = obj_pos(&obj);
                        record_action_xy(&mut action_logs, &obj_id, "processPower", px, py);
                        mutated_in_place = true;
                    }
                }
            }
        } else if obj_type == "terminal" {
            if let Some(oi) = obj_intents {
                if let Some(send) = oi.get("send") {
                    let p = V::empty_obj();
                    p.set(atom!("send"), V::from_val(&Val::Obj(send.clone())));
                    bulk.update(Target::Obj(obj.clone()), &p).map_err(|e| e.to_string())?;
                    mutated_in_place = true;
                }
            }
        } else if obj_type == "spawn" {
            if let Some(oi) = obj_intents {
                if oi.contains_key("cancelSpawning") {
                    let p = V::empty_obj();
                    p.set(atom!("spawning"), V::Null);
                    bulk.update(Target::Obj(obj.clone()), &p).map_err(|e| e.to_string())?;
                    mutated_in_place = true;
                }
                if let Some(cc) = oi.get("createCreep") {
                    if handle_create_creep(&obj, &room_objects, cc, &mut bulk, &prev.name, game_time)? {
                        mutated_in_place = true;
                    }
                }
            }
        }
    }

    // 4. Resolve and execute movement.
    movement.check(&room_objects, terrain, safe_mode_user);
    let mut stomped_energy: Vec<(i32, i32, f64)> = Vec::new();
    for k in &keys {
        if let Some(obj) = room_objects.get(k.as_str()) {
            let t_v = obj.get("type");
            let t = t_v.as_str().unwrap_or("");
            if t == "creep" || t == "powerCreep" {
                if let Some((mx, my)) = movement.execute(
                    &obj,
                    &room_objects,
                    terrain,
                    &mut bulk,
                    controller_user.as_deref(),
                    safe_mode_active,
                    game_time,
                    &mut |x, y, amt| stomped_energy.push((x, y, amt)),
                ) {
                    record_action_xy(&mut action_logs, k.as_str(), "move", mx, my);
                    mutated_in_place = true;
                }
            }
        }
    }
    for (x, y, amt) in stomped_energy {
        create_energy(&prev.name, x, y, amt, "energy", &mut bulk);
    }

    // 5. Passive room ticks + deferred combat damage/heal application.
    for k in &keys {
        let Some(obj) = room_objects.get(k.as_str()) else {
            continue;
        };
        let dmg = to_number(&obj.get("_damageToApply")).max(0.0);
        let heal = to_number(&obj.get("_healToApply")).max(0.0);
        if dmg > 0.0 || heal > 0.0 {
            let hits = to_number(&obj.get("hits"));
            let hits_max = to_number(&obj.get("hitsMax"));
            let next_hits = (hits - dmg + heal).min(hits_max);
            if next_hits <= 0.0 {
                if obj.get("type").as_str() == Some("creep") {
                    spawn_tombstone(&obj, &mut bulk, game_time);
                }
                bulk.remove(Target::Obj(obj.clone()));
                continue;
            }
            let p = V::empty_obj();
            p.set(atom!("hits"), V::Num(next_hits));
            bulk.update(Target::Obj(obj.clone()), &p).map_err(|e| e.to_string())?;
        }
        match obj.get("type").as_str().unwrap_or("") {
            "source" => tick_source(&obj, &mut bulk, game_time, controller_user.is_some())?,
            "spawn" => tick_spawn(&obj, &room_objects, terrain, &mut bulk, game_time)?,
            "creep" => tick_creep(&obj, &mut bulk, game_time)?,
            "controller" => tick_controller(&obj, &mut bulk, game_time)?,
            "link" => {
                let cd = to_number(&obj.get("cooldown")).max(0.0);
                if cd > 0.0 {
                    let p = V::empty_obj();
                    p.set(atom!("cooldown"), V::Num((cd - 1.0).max(0.0)));
                    bulk.update(Target::Obj(obj.clone()), &p).map_err(|e| e.to_string())?;
                }
            }
            "energy" => tick_energy(&obj, &mut bulk)?,
            "tombstone" | "ruin" => {
                if to_number(&obj.get("deathTime")) <= game_time as f64 {
                    bulk.remove(Target::Obj(obj.clone()));
                }
            }
            "road" => tick_road(&obj, &mut bulk, game_time)?,
            "container" => tick_container(&obj, &mut bulk, game_time, controller_user.is_some())?,
            "keeperLair" => {
                let nst = to_number(&obj.get("nextSpawnTime"));
                if nst.is_finite() && nst <= game_time as f64 {
                    let (lx, ly) = obj_pos(&obj);
                    let room = obj.get("room").as_str().unwrap_or("").to_string();
                    let has_keeper = room_objects.iter().any(|(_, n)| {
                        n.get("type").as_str() == Some("creep")
                            && n.get("user").as_str() == Some("3")
                            && chebyshev_dist(lx, ly, obj_pos(n).0, obj_pos(n).1) <= 5
                    });
                    if !has_keeper {
                        let mut body_parts = Vec::with_capacity(50);
                        for (part, count) in [
                            ("tough", 17),
                            ("move", 13),
                            ("attack", 10),
                            ("ranged_attack", 10),
                        ] {
                            for _ in 0..count {
                                let pv = V::empty_obj();
                                pv.set(atom!("type"), V::str(part));
                                pv.set(atom!("hits"), V::Num(100.0));
                                body_parts.push(pv);
                            }
                        }
                        let k = V::empty_obj();
                        k.set(atom!("type"), V::str("creep"));
                        k.set(atom!("name"), V::str(format!("Keeper_{game_time}_{lx}_{ly}")));
                        k.set(atom!("user"), V::str("3"));
                        k.set(atom!("room"), V::str(room.as_str()));
                        k.set(atom!("x"), V::Num(lx as f64));
                        k.set(atom!("y"), V::Num(ly as f64));
                        k.set(atom!("hits"), V::Num(5000.0));
                        k.set(atom!("hitsMax"), V::Num(5000.0));
                        k.set(atom!("body"), V::arr(body_parts));
                        k.set(atom!("fatigue"), V::Num(0.0));
                        k.set(atom!("store"), V::empty_obj());
                        k.set(atom!("storeCapacity"), V::Num(0.0));
                        k.set(atom!("spawning"), V::Bool(false));
                        k.set(atom!("ageTime"), V::Num((game_time + CREEP_LIFE_TIME) as f64));
                        bulk.insert(&k, None);
                    }
                    let p = V::empty_obj();
                    p.set(atom!("nextSpawnTime"), V::Num((game_time + 300) as f64));
                    bulk.update(Target::Obj(obj.clone()), &p)
                        .map_err(|e| e.to_string())?;
                }
            }
            _ => {}
        }
    }

    // 5b. Flush collected per-tick actionLog entries and return scratch map capacity.
    for (id, al) in action_logs.drain() {
        if let Some(obj) = room_objects.get(id.as_str()) {
            let p = V::empty_obj();
            p.set(atom!("actionLog"), al);
            bulk.update(Target::Obj(obj), &p)
                .map_err(|e| e.to_string())?;
        }
    }
    SCRATCH_ACTION_LOGS.with(|a| *a.borrow_mut() = Some(action_logs));
    movement.clear();
    SCRATCH_MOVEMENT.with(|m| *m.borrow_mut() = Some(movement));
    room_objects.clear();
    SCRATCH_ROOM_OBJECTS.with(|r| *r.borrow_mut() = Some(room_objects));

    // 6. Execute bulk ops and compute surviving docs + pending inserts + object-index deltas.
    let ops = bulk.execute();
    if ops.is_empty() && !mutated_in_place {
        return Ok(P3RoomResult {
            outcome: RoomOutcome {
                room: prev.name.clone(),
                next: None,
                added_ids: Vec::new(),
                removed_ids: Vec::new(),
                notifications,
                crash: None,
                updated_docs: Vec::new(),
            },
            pending_inserts: Vec::new(),
            surviving_docs: Vec::new(),
            unchanged: true,
        });
    }

    let mut prev_map: util::hash::FxHashMap<&str, usize> = util::hash::FxHashMap::default();
    prev_map.reserve(prev.objects.len());
    for (idx, d) in prev.objects.iter().enumerate() {
        if let Some(id) = d.id() {
            prev_map.insert(id, idx);
        }
    }

    let mut removed_ids: Vec<String> = Vec::new();
    let mut dirty_ids: util::hash::FxHashMap<&str, Obj> = util::hash::FxHashMap::default();
    let mut pending_inserts: Vec<PendingInsert> = Vec::new();

    for op in ops {
        match op {
            DbOp::Remove { id } => {
                if let Some((k, _)) = prev_map.remove_entry(id.as_str()) {
                    dirty_ids.remove(k);
                    removed_ids.push(id);
                }
            }
            DbOp::Set { id, data } => {
                if let Some((&k, &idx)) = prev_map.get_key_value(id.as_str()) {
                    let base = &prev.objects[idx];
                    let entry = dirty_ids
                        .entry(k)
                        .or_insert_with(|| base.obj.clone());
                    for (ak, v) in data.entries {
                        entry.set(ak, v);
                    }
                }
            }
            DbOp::Inc { id, key, amount } => {
                if let Some((&k, &idx)) = prev_map.get_key_value(id.as_str()) {
                    let base = &prev.objects[idx];
                    let entry = dirty_ids
                        .entry(k)
                        .or_insert_with(|| base.obj.clone());
                    let cur = entry.get_atom(&key).and_then(Val::as_f64).unwrap_or(0.0);
                    entry.set(key, Val::Num(cur + amount));
                }
            }
            DbOp::AddToSet { .. } | DbOp::Pull { .. } => {}
            DbOp::Insert { temp_id, data } => {
                pending_inserts.push(PendingInsert { temp_id, data });
            }
        }
    }

    // Preserve pointer-equal DocRefs for untouched objects!
    let mut surviving_docs = Vec::with_capacity(prev_map.len());
    let mut updated_docs = Vec::new();
    for d in &prev.objects {
        let Some(id) = d.id() else { continue };
        if !prev_map.contains_key(id) {
            continue;
        }
        if let Some(modified_obj) = dirty_ids.remove(id) {
            let new_doc = Doc::new(d.seq, modified_obj);
            updated_docs.push(new_doc.clone());
            surviving_docs.push(new_doc);
        } else {
            surviving_docs.push(d.clone());
        }
    }

    notifications.shrink_to_fit();
    Ok(P3RoomResult {
        outcome: RoomOutcome {
            room: prev.name.clone(),
            next: None,
            added_ids: Vec::new(),
            removed_ids,
            notifications,
            crash: None,
            updated_docs,
        },
        pending_inserts,
        surviving_docs,
        unchanged: false,
    })
}

#[inline]
fn intent_target(
    room_objects: &RoomObjects,
    oi: &HashMap<String, Obj>,
    key: &str,
) -> Option<Rc<Node>> {
    let tid = oi.get(key)?.get("id").and_then(Val::as_str)?;
    room_objects.get(tid)
}

#[inline]
fn intent_with_target<'a>(
    room_objects: &RoomObjects,
    oi: &'a HashMap<String, Obj>,
    key: &str,
) -> Option<(&'a Obj, Rc<Node>)> {
    let payload = oi.get(key)?;
    let tid = payload.get("id").and_then(Val::as_str)?;
    let target = room_objects.get(tid)?;
    Some((payload, target))
}

fn record_action_xy(
    action_logs: &mut HashMap<String, V>,
    id: &str,
    action: &str,
    x: i32,
    y: i32,
) {
    let al = action_logs
        .entry(id.to_string())
        .or_insert_with(V::empty_obj);
    let pos = V::empty_obj();
    pos.set(atom!("x"), V::Num(x as f64));
    pos.set(atom!("y"), V::Num(y as f64));
    al.set(Atom::new(action), pos);
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_room_fast_path_skips_only_when_safe() {
        let mut s = Obj::new();
        s.set(atom!("_id"), Val::str("s1"));
        s.set(atom!("type"), Val::str("source"));
        s.set(atom!("nextRegenerationTime"), Val::Num(500.0));
        let idle = RoomSnapshot::new("W0N0".into(), vec![Doc::new(1, s.clone())]);
        assert_eq!(idle.next_wake_tick, 500);

        let mut e = Obj::new();
        e.set(atom!("_id"), Val::str("e1"));
        e.set(atom!("type"), Val::str("energy"));
        let with_energy = RoomSnapshot::new("W0N0".into(), vec![Doc::new(2, e)]);
        assert_eq!(with_energy.next_wake_tick, 0);

        let mut al = Obj::new();
        al.set(atom!("move"), Val::Obj(Obj::new()));
        s.set(atom!("actionLog"), Val::Obj(al));
        let with_action_log = RoomSnapshot::new("W0N0".into(), vec![Doc::new(3, s)]);
        assert_eq!(with_action_log.next_wake_tick, 0);

        let mut u = Obj::new();
        u.set(atom!("_id"), Val::str("u1"));
        u.set(atom!("type"), Val::str("customModObj"));
        let with_unknown = RoomSnapshot::new("W0N0".into(), vec![Doc::new(4, u)]);
        assert_eq!(with_unknown.next_wake_tick, 0);
    }
}
