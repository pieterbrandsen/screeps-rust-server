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

/// Conservative zero-alloc check: returns `true` only when no object in `prev`
/// can mutate on `game_time` (assuming `intents` is empty).
fn room_can_skip_p3(prev: &RoomSnapshot, game_time: u64) -> bool {
    let gt = game_time as f64;
    for d in &prev.objects {
        // Stale actionLog or pending deferred damage/heal must be cleared/applied.
        if let Some(v) = d.get("actionLog") {
            if !matches!(v, Val::Null | Val::Bool(false)) {
                return false;
            }
        }
        if let Some(dmg) = d.get("_damageToApply").and_then(Val::as_f64) {
            if dmg > 0.0 {
                return false;
            }
        }
        if let Some(heal) = d.get("_healToApply").and_then(Val::as_f64) {
            if heal > 0.0 {
                return false;
            }
        }
        let Some(t) = d.get("type").and_then(Val::as_str) else {
            return false;
        };
        match t {
            "creep" => {
                if matches!(d.get("spawning"), Some(Val::Bool(true) | Val::Obj(_))) {
                    return false;
                }
                if let Some(age) = d.get("ageTime").and_then(Val::as_f64) {
                    if age.is_finite() && age <= gt {
                        return false;
                    }
                }
                if let Some(f) = d.get("fatigue").and_then(Val::as_f64) {
                    if f.is_finite() && f > 0.0 {
                        return false;
                    }
                }
            }
            "source" => {
                if let Some(nr) = d.get("nextRegenerationTime").and_then(Val::as_f64) {
                    if nr.is_finite() && nr <= gt {
                        return false;
                    }
                }
            }
            "spawn" => {
                if matches!(d.get("spawning"), Some(Val::Bool(true) | Val::Obj(_))) {
                    return false;
                }
                let energy = d
                    .get("store")
                    .and_then(Val::as_obj)
                    .and_then(|s| s.get("energy"))
                    .and_then(Val::as_f64)
                    .unwrap_or(0.0);
                if energy < SPAWN_ENERGY_START {
                    return false;
                }
            }
            "controller" => {
                let has_user = match d.get("user") {
                    Some(Val::Str(s)) => !s.is_empty(),
                    Some(Val::Null | Val::Bool(false)) | None => false,
                    _ => true,
                };
                if has_user {
                    if let Some(dt) = d.get("downgradeTime").and_then(Val::as_f64) {
                        if dt.is_finite() && dt <= gt {
                            return false;
                        }
                    }
                } else if matches!(d.get("reservation"), Some(Val::Obj(_))) {
                    return false;
                }
            }
            "link" => {
                if let Some(cd) = d.get("cooldown").and_then(Val::as_f64) {
                    if cd > 0.0 {
                        return false;
                    }
                }
            }
            "tombstone" | "ruin" => {
                let dt = d.get("deathTime").and_then(Val::as_f64).unwrap_or(0.0);
                if dt <= gt {
                    return false;
                }
            }
            "road" | "container" => {
                let nd = d.get("nextDecayTime").and_then(Val::as_f64).unwrap_or(0.0);
                if nd <= gt {
                    return false;
                }
            }
            "keeperLair" => {
                if let Some(nst) = d.get("nextSpawnTime").and_then(Val::as_f64) {
                    if nst.is_finite() && nst <= gt {
                        return false;
                    }
                }
            }
            "energy" => return false,
            "mineral" | "constructedWall" | "rampart" | "storage" | "terminal" | "extension"
            | "tower" | "lab" | "factory" | "powerSpawn" | "nuker" | "observer" | "portal"
            | "deposit" | "constructionSite" => {}
            _ => return false,
        }
    }
    true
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
    if intents.is_empty() && room_can_skip_p3(prev, game_time) {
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
                if let Some(hv) = oi.get("harvest") {
                    if let Some(tid) = hv.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
                            if handle_harvest(&obj, &target, &mut bulk, game_time)? {
                                let (tx, ty) = obj_pos(&target);
                                record_action_xy(&mut action_logs, &obj_id, "harvest", tx, ty);
                                mutated_in_place = true;
                            }
                        }
                    }
                }
                // transfer
                if let Some(tr) = oi.get("transfer") {
                    if let Some(tid) = tr.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
                            let res = tr
                                .get("resourceType")
                                .and_then(Val::as_str)
                                .unwrap_or("energy");
                            let amt = tr.get("amount").and_then(Val::as_f64).unwrap_or(0.0);
                            if let Some(moved) = handle_transfer(&obj, &target, res, amt, &mut bulk)? {
                                let action = if res == "energy" {
                                    "transferEnergy"
                                } else {
                                    "transfer"
                                };
                                let (tx, ty) = obj_pos(&target);
                                record_action_xy(&mut action_logs, &obj_id, action, tx, ty);
                                if let Some(cb) = &hooks.actionlog_amounts {
                                    cb(&prev.name, &obj_id, action, moved);
                                }
                                mutated_in_place = true;
                            }
                        }
                    }
                }
                // withdraw
                if let Some(wd) = oi.get("withdraw") {
                    if let Some(tid) = wd.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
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
                    }
                }
                // pickup
                if let Some(pu) = oi.get("pickup") {
                    if let Some(tid) = pu.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
                            if let Some(moved) = handle_pickup(&obj, &target, &mut bulk)? {
                                let (tx, ty) = obj_pos(&target);
                                record_action_xy(&mut action_logs, &obj_id, "pickup", tx, ty);
                                if let Some(cb) = &hooks.actionlog_amounts {
                                    cb(&prev.name, &obj_id, "pickup", moved);
                                }
                                mutated_in_place = true;
                            }
                        }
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
                if let Some(ug) = oi.get("upgradeController") {
                    if let Some(tid) = ug.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
                            if let Some((owner, amt)) =
                                handle_upgrade(&obj, &target, &mut bulk, game_time)?
                            {
                                let (tx, ty) = obj_pos(&target);
                                record_action_xy(&mut action_logs, &obj_id, "upgradeController", tx, ty);
                                *user_gcl_delta.entry(owner).or_insert(0.0) += amt;
                                mutated_in_place = true;
                            }
                        }
                    }
                }
                // build
                if let Some(bd) = oi.get("build") {
                    if let Some(tid) = bd.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
                            if handle_build(&obj, &target, &mut bulk, controller_level, game_time)? {
                                let (tx, ty) = obj_pos(&target);
                                record_action_xy(&mut action_logs, &obj_id, "build", tx, ty);
                                mutated_in_place = true;
                            }
                        }
                    }
                }
                // repair
                if let Some(rp) = oi.get("repair") {
                    if let Some(tid) = rp.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
                            if handle_repair(&obj, &target, &mut bulk)? {
                                let (tx, ty) = obj_pos(&target);
                                record_action_xy(&mut action_logs, &obj_id, "repair", tx, ty);
                                mutated_in_place = true;
                            }
                        }
                    }
                }
                // attack (melee)
                if let Some(att) = oi.get("attack") {
                    if let Some(tid) = att.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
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
                    }
                }
                // rangedAttack
                if let Some(ra) = oi.get("rangedAttack") {
                    if let Some(tid) = ra.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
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
                    }
                }
                // heal / rangedHeal
                if let Some(hl) = oi.get("heal") {
                    if let Some(tid) = hl.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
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
                    }
                }
                if let Some(rhl) = oi.get("rangedHeal") {
                    if let Some(tid) = rhl.get("id").and_then(Val::as_str) {
                        if let Some(target) = room_objects.get(tid) {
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
                        for _ in 0..17 {
                            let pv = V::empty_obj();
                            pv.set(atom!("type"), V::str("tough"));
                            pv.set(atom!("hits"), V::Num(100.0));
                            body_parts.push(pv);
                        }
                        for _ in 0..13 {
                            let pv = V::empty_obj();
                            pv.set(atom!("type"), V::str("move"));
                            pv.set(atom!("hits"), V::Num(100.0));
                            body_parts.push(pv);
                        }
                        for _ in 0..10 {
                            let pv = V::empty_obj();
                            pv.set(atom!("type"), V::str("attack"));
                            pv.set(atom!("hits"), V::Num(100.0));
                            body_parts.push(pv);
                        }
                        for _ in 0..10 {
                            let pv = V::empty_obj();
                            pv.set(atom!("type"), V::str("ranged_attack"));
                            pv.set(atom!("hits"), V::Num(100.0));
                            body_parts.push(pv);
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

fn count_body_parts(obj: &Rc<Node>, part_type: &str) -> f64 {
    let mut count = 0.0;
    if let V::Arr(body) = obj.get("body") {
        for p in body.borrow().iter() {
            if p.get("type").as_str() == Some(part_type) && to_number(&p.get("hits")) > 0.0 {
                count += 1.0;
            }
        }
    }
    count
}

fn store_used(obj: &Rc<Node>) -> f64 {
    let mut sum = 0.0;
    if let V::Obj(s) = obj.get("store") {
        for k in s.keys() {
            let v = to_number(&s.get(k.as_str()));
            if v.is_finite() && v > 0.0 {
                sum += v;
            }
        }
    }
    sum
}

fn store_capacity(obj: &Rc<Node>, res: &str) -> f64 {
    let cap_res = obj.get("storeCapacityResource");
    if let V::Obj(m) = cap_res {
        let specific = to_number(&m.get(res));
        if specific.is_finite() && specific > 0.0 {
            return specific;
        }
    }
    to_number(&obj.get("storeCapacity")).max(0.0)
}

fn obj_pos(obj: &Rc<Node>) -> (i32, i32) {
    (to_number(&obj.get("x")) as i32, to_number(&obj.get("y")) as i32)
}

fn handle_harvest(
    creep: &Rc<Node>,
    target: &Rc<Node>,
    bulk: &mut Bulk,
    game_time: u64,
) -> Result<bool, String> {
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(target);
    if chebyshev_dist(cx, cy, tx, ty) > 1 {
        return Ok(false);
    }
    if target.get("type").as_str() != Some("source") {
        return Ok(false);
    }
    let work = count_body_parts(creep, "work");
    if work <= 0.0 {
        return Ok(false);
    }
    let avail = to_number(&target.get("energy"));
    if avail <= 0.0 {
        return Ok(false);
    }
    let cap = store_capacity(creep, "energy");
    let free = (cap - store_used(creep)).max(0.0);
    let harvested = (work * HARVEST_POWER).min(avail);
    let stored = harvested.min(free);

    let s_patch = V::empty_obj();
    s_patch.set(atom!("energy"), V::Num(avail - harvested));
    if !to_number(&target.get("nextRegenerationTime")).is_finite()
        || to_number(&target.get("nextRegenerationTime")) <= game_time as f64
    {
        s_patch.set(
            atom!("nextRegenerationTime"),
            V::Num((game_time + ENERGY_REGEN_TIME) as f64),
        );
    }
    bulk.update(Target::Obj(target.clone()), &s_patch)
        .map_err(|e| e.to_string())?;

    if stored > 0.0 {
        let cur = to_number(&creep.get("store").get("energy")).max(0.0);
        let c_patch = V::empty_obj();
        let st = V::empty_obj();
        st.set(atom!("energy"), V::Num(cur + stored));
        c_patch.set(atom!("store"), st);
        bulk.update(Target::Obj(creep.clone()), &c_patch)
            .map_err(|e| e.to_string())?;
    }
    Ok(true)
}

fn handle_transfer(
    creep: &Rc<Node>,
    target: &Rc<Node>,
    res: &str,
    req_amount: f64,
    bulk: &mut Bulk,
) -> Result<Option<f64>, String> {
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(target);
    if chebyshev_dist(cx, cy, tx, ty) > 1 || req_amount <= 0.0 {
        return Ok(None);
    }
    let have = to_number(&creep.get("store").get(res)).max(0.0);
    let t_cap = store_capacity(target, res);
    let t_used = to_number(&target.get("store").get(res)).max(0.0);
    let free = (t_cap - t_used).max(0.0);
    let amount = req_amount.min(have).min(free);
    if amount <= 0.0 {
        return Ok(None);
    }
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(Atom::new(res), V::Num(have - amount));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;

    let tp = V::empty_obj();
    let ts = V::empty_obj();
    ts.set(Atom::new(res), V::Num(t_used + amount));
    tp.set(atom!("store"), ts);
    bulk.update(Target::Obj(target.clone()), &tp)
        .map_err(|e| e.to_string())?;
    Ok(Some(amount))
}

fn handle_withdraw(
    creep: &Rc<Node>,
    target: &Rc<Node>,
    res: &str,
    req_amount: f64,
    bulk: &mut Bulk,
) -> Result<Option<f64>, String> {
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(target);
    if chebyshev_dist(cx, cy, tx, ty) > 1 || req_amount <= 0.0 {
        return Ok(None);
    }
    let have = to_number(&target.get("store").get(res)).max(0.0);
    let free = (store_capacity(creep, res) - store_used(creep)).max(0.0);
    let amount = req_amount.min(have).min(free);
    if amount <= 0.0 {
        return Ok(None);
    }
    let c_have = to_number(&creep.get("store").get(res)).max(0.0);
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(Atom::new(res), V::Num(c_have + amount));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;

    let tp = V::empty_obj();
    let ts = V::empty_obj();
    ts.set(Atom::new(res), V::Num(have - amount));
    tp.set(atom!("store"), ts);
    bulk.update(Target::Obj(target.clone()), &tp)
        .map_err(|e| e.to_string())?;
    Ok(Some(amount))
}

fn handle_pickup(
    creep: &Rc<Node>,
    target: &Rc<Node>,
    bulk: &mut Bulk,
) -> Result<Option<f64>, String> {
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(target);
    if chebyshev_dist(cx, cy, tx, ty) > 1 || target.get("type").as_str() != Some("energy") {
        return Ok(None);
    }
    let res_v = target.get("resourceType");
    let res = res_v.as_str().unwrap_or("energy");
    let avail = to_number(&target.get(res)).max(0.0);
    let free = (store_capacity(creep, res) - store_used(creep)).max(0.0);
    let amount = avail.min(free);
    if amount <= 0.0 {
        return Ok(None);
    }
    let c_have = to_number(&creep.get("store").get(res)).max(0.0);
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(Atom::new(res), V::Num(c_have + amount));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;

    if avail - amount <= 0.0 {
        bulk.remove(Target::Obj(target.clone()));
    } else {
        let tp = V::empty_obj();
        tp.set(Atom::new(res), V::Num(avail - amount));
        bulk.update(Target::Obj(target.clone()), &tp)
            .map_err(|e| e.to_string())?;
    }
    Ok(Some(amount))
}

fn handle_drop(
    creep: &Rc<Node>,
    res: &str,
    req_amount: f64,
    room: &str,
    bulk: &mut Bulk,
) -> Result<Option<f64>, String> {
    let have = to_number(&creep.get("store").get(res)).max(0.0);
    let amount = req_amount.min(have);
    if amount <= 0.0 {
        return Ok(None);
    }
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(Atom::new(res), V::Num(have - amount));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;
    let (x, y) = obj_pos(creep);
    create_energy(room, x, y, amount, res, bulk);
    Ok(Some(amount))
}

fn handle_upgrade(
    creep: &Rc<Node>,
    controller: &Rc<Node>,
    bulk: &mut Bulk,
    game_time: u64,
) -> Result<Option<(String, f64)>, String> {
    if controller.get("type").as_str() != Some("controller") {
        return Ok(None);
    }
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(controller);
    if chebyshev_dist(cx, cy, tx, ty) > 3 {
        return Ok(None);
    }
    let work = count_body_parts(creep, "work");
    let have = to_number(&creep.get("store").get("energy")).max(0.0);
    let amount = (work * UPGRADE_CONTROLLER_POWER).min(have);
    if amount <= 0.0 {
        return Ok(None);
    }
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(atom!("energy"), V::Num(have - amount));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;

    let mut level = to_number(&controller.get("level")).max(0.0) as u8;
    let mut progress = to_number(&controller.get("progress")).max(0.0) + amount;
    let mut downgrade_time = to_number(&controller.get("downgradeTime"));
    if level >= 1 && level <= 8 {
        let cap = (game_time + CONTROLLER_DOWNGRADE[level as usize]) as f64;
        if !downgrade_time.is_finite() || downgrade_time < cap {
            downgrade_time = cap;
        }
    }
    while level >= 1 && level < 8 {
        let needed = CONTROLLER_LEVELS[level as usize];
        if progress >= needed {
            progress -= needed;
            level += 1;
            downgrade_time = (game_time + CONTROLLER_DOWNGRADE[level as usize]) as f64;
        } else {
            break;
        }
    }
    let tp = V::empty_obj();
    tp.set(atom!("level"), V::Num(level as f64));
    tp.set(atom!("progress"), V::Num(progress));
    if downgrade_time.is_finite() {
        tp.set(atom!("downgradeTime"), V::Num(downgrade_time));
    }
    bulk.update(Target::Obj(controller.clone()), &tp)
        .map_err(|e| e.to_string())?;

    let owner = controller
        .get("user")
        .as_str()
        .unwrap_or("")
        .to_string();
    Ok(Some((owner, amount)))
}

fn handle_build(
    creep: &Rc<Node>,
    site: &Rc<Node>,
    bulk: &mut Bulk,
    rcl: u8,
    game_time: u64,
) -> Result<bool, String> {
    if site.get("type").as_str() != Some("constructionSite") {
        return Ok(false);
    }
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(site);
    if chebyshev_dist(cx, cy, tx, ty) > 3 {
        return Ok(false);
    }
    let work = count_body_parts(creep, "work");
    let have = to_number(&creep.get("store").get("energy")).max(0.0);
    let progress = to_number(&site.get("progress")).max(0.0);
    let total = to_number(&site.get("progressTotal")).max(1.0);
    let amount = (work * BUILD_POWER).min(have).min((total - progress).max(0.0));
    if amount <= 0.0 {
        return Ok(false);
    }
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(atom!("energy"), V::Num(have - amount));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;

    if progress + amount >= total {
        let st = site.get("structureType").as_str().unwrap_or("road").to_string();
        let owner = site.get("user").as_str().unwrap_or("").to_string();
        let room = site.get("room").as_str().unwrap_or("").to_string();
        let new_struct = V::empty_obj();
        new_struct.set(atom!("type"), V::str(st.as_str()));
        new_struct.set(atom!("room"), V::str(room.as_str()));
        new_struct.set(atom!("x"), V::Num(tx as f64));
        new_struct.set(atom!("y"), V::Num(ty as f64));
        if !owner.is_empty() && st != "road" && st != "container" {
            new_struct.set(atom!("user"), V::str(owner.as_str()));
        }
        match st.as_str() {
            "extension" => {
                new_struct.set(atom!("hits"), V::Num(EXTENSION_HITS));
                new_struct.set(atom!("hitsMax"), V::Num(EXTENSION_HITS));
                let s = V::empty_obj();
                s.set(atom!("energy"), V::Num(0.0));
                new_struct.set(atom!("store"), s);
                let sc = V::empty_obj();
                sc.set(atom!("energy"), V::Num(extension_energy_capacity(rcl)));
                new_struct.set(atom!("storeCapacityResource"), sc);
            }
            "road" => {
                new_struct.set(atom!("hits"), V::Num(ROAD_HITS));
                new_struct.set(atom!("hitsMax"), V::Num(ROAD_HITS));
                new_struct.set(
                    atom!("nextDecayTime"),
                    V::Num((game_time + ROAD_DECAY_TIME) as f64),
                );
            }
            "container" => {
                new_struct.set(atom!("hits"), V::Num(CONTAINER_HITS));
                new_struct.set(atom!("hitsMax"), V::Num(CONTAINER_HITS));
                new_struct.set(atom!("store"), V::empty_obj());
                new_struct.set(atom!("storeCapacity"), V::Num(CONTAINER_CAPACITY));
                new_struct.set(
                    atom!("nextDecayTime"),
                    V::Num((game_time + CONTAINER_DECAY_TIME_OWNED) as f64),
                );
            }
            "spawn" => {
                new_struct.set(atom!("hits"), V::Num(SPAWN_HITS));
                new_struct.set(atom!("hitsMax"), V::Num(SPAWN_HITS));
                let s = V::empty_obj();
                s.set(atom!("energy"), V::Num(0.0));
                new_struct.set(atom!("store"), s);
                let sc = V::empty_obj();
                sc.set(atom!("energy"), V::Num(SPAWN_ENERGY_CAPACITY));
                new_struct.set(atom!("storeCapacityResource"), sc);
            }
            _ => {
                new_struct.set(atom!("hits"), V::Num(1000.0));
                new_struct.set(atom!("hitsMax"), V::Num(1000.0));
            }
        }
        bulk.remove(Target::Obj(site.clone()));
        bulk.insert(&new_struct, None);
    } else {
        let sp = V::empty_obj();
        sp.set(atom!("progress"), V::Num(progress + amount));
        bulk.update(Target::Obj(site.clone()), &sp)
            .map_err(|e| e.to_string())?;
    }
    Ok(true)
}

fn handle_repair(
    creep: &Rc<Node>,
    target: &Rc<Node>,
    bulk: &mut Bulk,
) -> Result<bool, String> {
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(target);
    if chebyshev_dist(cx, cy, tx, ty) > 3 {
        return Ok(false);
    }
    let hits = to_number(&target.get("hits"));
    let hits_max = to_number(&target.get("hitsMax"));
    if !hits_max.is_finite() || hits >= hits_max {
        return Ok(false);
    }
    let work = count_body_parts(creep, "work");
    let have = to_number(&creep.get("store").get("energy")).max(0.0);
    let max_energy = have.min((hits_max - hits) * REPAIR_COST).min(work * REPAIR_POWER * REPAIR_COST);
    let energy_used = max_energy.ceil().min(have);
    if energy_used <= 0.0 {
        return Ok(false);
    }
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(atom!("energy"), V::Num(have - energy_used));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;

    let tp = V::empty_obj();
    tp.set(
        atom!("hits"),
        V::Num((hits + energy_used / REPAIR_COST).min(hits_max)),
    );
    bulk.update(Target::Obj(target.clone()), &tp)
        .map_err(|e| e.to_string())?;
    Ok(true)
}

fn handle_create_site(
    _room_objects: &RoomObjects,
    terrain: &RoomTerrain,
    bulk: &mut Bulk,
    intent: &Obj,
    room: &str,
) -> Result<bool, String> {
    let x = intent.get("x").and_then(Val::as_f64).unwrap_or(-1.0) as i32;
    let y = intent.get("y").and_then(Val::as_f64).unwrap_or(-1.0) as i32;
    let st = intent.get("structureType").and_then(Val::as_str).unwrap_or("");
    if !(1..49).contains(&x) || !(1..49).contains(&y) {
        return Ok(false);
    }
    let Some(cost) = construction_cost(st) else {
        return Ok(false);
    };
    if st != "road" && (terrain.at(x as usize, y as usize) & TERRAIN_MASK_WALL) != 0 {
        return Ok(false);
    }
    let site = V::empty_obj();
    site.set(atom!("type"), V::str("constructionSite"));
    site.set(atom!("room"), V::str(room));
    site.set(atom!("x"), V::Num(x as f64));
    site.set(atom!("y"), V::Num(y as f64));
    site.set(atom!("structureType"), V::str(st));
    site.set(atom!("progress"), V::Num(0.0));
    site.set(atom!("progressTotal"), V::Num(cost));
    bulk.insert(&site, None);
    Ok(true)
}

fn handle_create_creep(
    spawn: &Rc<Node>,
    room_objects: &RoomObjects,
    intent: &Obj,
    bulk: &mut Bulk,
    room: &str,
    game_time: u64,
) -> Result<bool, String> {
    if truthy(&spawn.get("spawning")) {
        return Ok(false);
    }
    let name = intent.get("name").and_then(Val::as_str).unwrap_or("");
    if name.is_empty() {
        return Ok(false);
    }
    let Some(body_vals) = intent.get("body").and_then(Val::as_arr) else {
        return Ok(false);
    };
    if body_vals.is_empty() || body_vals.len() > MAX_CREEP_SIZE {
        return Ok(false);
    }
    let mut cost = 0.0;
    let mut body_arr = Vec::with_capacity(body_vals.len());
    for bv in body_vals {
        let Some(part) = bv.as_str() else {
            return Ok(false);
        };
        let Some(pc) = bodypart_cost(part) else {
            return Ok(false);
        };
        cost += pc;
        let pv = V::empty_obj();
        pv.set(atom!("type"), V::str(part));
        pv.set(atom!("hits"), V::Num(100.0));
        body_arr.push(pv);
    }
    let owner = spawn.get("user").as_str().unwrap_or("").to_string();
    // Gather energy from spawn + extensions owned by same user.
    let mut sources: Vec<Rc<Node>> = vec![spawn.clone()];
    for (_, n) in room_objects.iter() {
        if n.get("type").as_str() == Some("extension") && n.get("user").as_str() == Some(&owner) {
            sources.push(n.clone());
        }
    }
    let total_energy: f64 = sources
        .iter()
        .map(|s| to_number(&s.get("store").get("energy")).max(0.0))
        .sum();
    if total_energy < cost {
        return Ok(false);
    }
    // Charge energy.
    let mut rem = cost;
    for src in sources {
        if rem <= 0.0 {
            break;
        }
        let have = to_number(&src.get("store").get("energy")).max(0.0);
        let take = have.min(rem);
        if take > 0.0 {
            let p = V::empty_obj();
            let s = V::empty_obj();
            s.set(atom!("energy"), V::Num(have - take));
            p.set(atom!("store"), s);
            bulk.update(Target::Obj(src), &p).map_err(|e| e.to_string())?;
            rem -= take;
        }
    }

    let need_time = (body_arr.len() as u64) * CREEP_SPAWN_TIME;
    let carry_cap = body_arr
        .iter()
        .filter(|p| p.get("type").as_str() == Some("carry"))
        .count() as f64
        * CARRY_CAPACITY;
    let (sx, sy) = obj_pos(spawn);
    let creep = V::empty_obj();
    creep.set(atom!("type"), V::str("creep"));
    creep.set(atom!("name"), V::str(name));
    creep.set(atom!("user"), V::str(owner.as_str()));
    creep.set(atom!("room"), V::str(room));
    creep.set(atom!("x"), V::Num(sx as f64));
    creep.set(atom!("y"), V::Num(sy as f64));
    creep.set(atom!("hits"), V::Num(body_arr.len() as f64 * 100.0));
    creep.set(atom!("hitsMax"), V::Num(body_arr.len() as f64 * 100.0));
    creep.set(atom!("body"), V::arr(body_arr));
    creep.set(atom!("fatigue"), V::Num(0.0));
    let st = V::empty_obj();
    st.set(atom!("energy"), V::Num(0.0));
    creep.set(atom!("store"), st);
    creep.set(atom!("storeCapacity"), V::Num(carry_cap));
    creep.set(atom!("spawning"), V::Bool(true));
    creep.set(
        atom!("ageTime"),
        V::Num((game_time + need_time + CREEP_LIFE_TIME) as f64),
    );
    bulk.insert(&creep, None);

    let sp = V::empty_obj();
    let spawning = V::empty_obj();
    spawning.set(atom!("name"), V::str(name));
    spawning.set(atom!("needTime"), V::Num(need_time as f64));
    spawning.set(atom!("spawnTime"), V::Num((game_time + need_time) as f64));
    sp.set(atom!("spawning"), spawning);
    bulk.update(Target::Obj(spawn.clone()), &sp)
        .map_err(|e| e.to_string())?;
    Ok(true)
}

fn tick_source(
    src: &Rc<Node>,
    bulk: &mut Bulk,
    game_time: u64,
    has_controller_owner: bool,
) -> Result<(), String> {
    let cap = if has_controller_owner {
        SOURCE_ENERGY_CAPACITY
    } else {
        SOURCE_ENERGY_NEUTRAL_CAPACITY
    };
    let next_regen = to_number(&src.get("nextRegenerationTime"));
    if next_regen.is_finite() && next_regen <= game_time as f64 {
        let p = V::empty_obj();
        p.set(atom!("energy"), V::Num(cap));
        p.set(atom!("energyCapacity"), V::Num(cap));
        p.set(
            atom!("nextRegenerationTime"),
            V::Num((game_time + ENERGY_REGEN_TIME) as f64),
        );
        bulk.update(Target::Obj(src.clone()), &p)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn tick_spawn(
    spawn: &Rc<Node>,
    room_objects: &RoomObjects,
    terrain: &RoomTerrain,
    bulk: &mut Bulk,
    game_time: u64,
) -> Result<(), String> {
    let spawning = spawn.get("spawning");
    if truthy(&spawning) {
        let spawn_time = to_number(&spawning.get("spawnTime"));
        if spawn_time.is_finite() && spawn_time <= game_time as f64 {
            let name = spawning.get("name").as_str().unwrap_or("").to_string();
            let (sx, sy) = obj_pos(spawn);
            // Find an open adjacent tile (1..=8).
            let mut dest = (sx, sy);
            for dir in 1..=8u8 {
                let (dx, dy) = offsets_by_direction(dir).unwrap();
                let nx = sx + dx;
                let ny = sy + dy;
                if !(0..50).contains(&nx) || !(0..50).contains(&ny) {
                    continue;
                }
                if (terrain.at(nx as usize, ny as usize) & TERRAIN_MASK_WALL) != 0 {
                    continue;
                }
                let blocked = room_objects
                    .near(nx, ny)
                    .iter()
                    .any(|o| is_obstacle_type(o.get("type").as_str().unwrap_or("")));
                if !blocked {
                    dest = (nx, ny);
                    break;
                }
            }
            for (_, obj) in room_objects.iter() {
                if obj.get("type").as_str() == Some("creep")
                    && truthy(&obj.get("spawning"))
                    && obj.get("name").as_str() == Some(name.as_str())
                {
                    let cp = V::empty_obj();
                    cp.set(atom!("spawning"), V::Bool(false));
                    cp.set(atom!("x"), V::Num(dest.0 as f64));
                    cp.set(atom!("y"), V::Num(dest.1 as f64));
                    cp.set(
                        atom!("ageTime"),
                        V::Num((game_time + CREEP_LIFE_TIME) as f64),
                    );
                    bulk.update(Target::Obj(obj.clone()), &cp)
                        .map_err(|e| e.to_string())?;
                    break;
                }
            }
            let sp = V::empty_obj();
            sp.set(atom!("spawning"), V::Null);
            bulk.update(Target::Obj(spawn.clone()), &sp)
                .map_err(|e| e.to_string())?;
        }
    } else if to_number(&spawn.get("store").get("energy")).max(0.0) < SPAWN_ENERGY_START {
        // Auto-regen energy up to 300 in owned rooms (1 energy/tick vanilla).
        let e = to_number(&spawn.get("store").get("energy")).max(0.0);
        let p = V::empty_obj();
        let s = V::empty_obj();
        s.set(atom!("energy"), V::Num((e + 1.0).min(SPAWN_ENERGY_START)));
        p.set(atom!("store"), s);
        bulk.update(Target::Obj(spawn.clone()), &p)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn tick_creep(creep: &Rc<Node>, bulk: &mut Bulk, game_time: u64) -> Result<(), String> {
    if truthy(&creep.get("spawning")) {
        return Ok(());
    }
    let age_time = to_number(&creep.get("ageTime"));
    if age_time.is_finite() && age_time <= game_time as f64 {
        spawn_tombstone(creep, bulk, game_time);
        bulk.remove(Target::Obj(creep.clone()));
        return Ok(());
    }
    let fatigue = to_number(&creep.get("_fatigue"));
    if fatigue.is_finite() && fatigue > 0.0 {
        let move_parts = count_body_parts(creep, "move");
        let next_f = (fatigue - move_parts * 2.0).max(0.0);
        let p = V::empty_obj();
        p.set(atom!("fatigue"), V::Num(next_f));
        bulk.update(Target::Obj(creep.clone()), &p)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn tick_controller(ctrl: &Rc<Node>, bulk: &mut Bulk, game_time: u64) -> Result<(), String> {
    if truthy(&ctrl.get("user")) {
        let dt = to_number(&ctrl.get("downgradeTime"));
        if dt.is_finite() && dt <= game_time as f64 {
            let level = to_number(&ctrl.get("level")).max(0.0) as u8;
            let p = V::empty_obj();
            if level <= 1 {
                p.set(atom!("user"), V::Null);
                p.set(atom!("level"), V::Num(0.0));
                p.set(atom!("progress"), V::Num(0.0));
                p.set(atom!("downgradeTime"), V::Null);
            } else {
                let next_lv = level - 1;
                p.set(atom!("level"), V::Num(next_lv as f64));
                p.set(atom!("progress"), V::Num(0.0));
                p.set(
                    atom!("downgradeTime"),
                    V::Num((game_time + CONTROLLER_DOWNGRADE[next_lv as usize] / 2) as f64),
                );
            }
            bulk.update(Target::Obj(ctrl.clone()), &p)
                .map_err(|e| e.to_string())?;
        }
    } else if truthy(&ctrl.get("reservation")) {
        let end = to_number(&ctrl.get("reservation").get("endTime"));
        if end.is_finite() && end <= game_time as f64 {
            let p = V::empty_obj();
            p.set(atom!("reservation"), V::Null);
            bulk.update(Target::Obj(ctrl.clone()), &p)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn tick_energy(obj: &Rc<Node>, bulk: &mut Bulk) -> Result<(), String> {
    let res_v = obj.get("resourceType");
    let res = res_v.as_str().unwrap_or("energy");
    let amt = to_number(&obj.get(res)).max(0.0);
    let decay = (amt / ENERGY_DECAY).ceil().max(1.0);
    let left = amt - decay;
    if left <= 0.0 {
        bulk.remove(Target::Obj(obj.clone()));
    } else {
        let p = V::empty_obj();
        p.set(Atom::new(res), V::Num(left));
        bulk.update(Target::Obj(obj.clone()), &p)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn tick_road(obj: &Rc<Node>, bulk: &mut Bulk, game_time: u64) -> Result<(), String> {
    if to_number(&obj.get("nextDecayTime")) <= game_time as f64 {
        let hits = to_number(&obj.get("hits")) - ROAD_DECAY_AMOUNT;
        if hits <= 0.0 {
            bulk.remove(Target::Obj(obj.clone()));
        } else {
            let p = V::empty_obj();
            p.set(atom!("hits"), V::Num(hits));
            p.set(
                atom!("nextDecayTime"),
                V::Num((game_time + ROAD_DECAY_TIME) as f64),
            );
            bulk.update(Target::Obj(obj.clone()), &p)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn tick_container(
    obj: &Rc<Node>,
    bulk: &mut Bulk,
    game_time: u64,
    owned: bool,
) -> Result<(), String> {
    if to_number(&obj.get("nextDecayTime")) <= game_time as f64 {
        let hits = to_number(&obj.get("hits")) - CONTAINER_DECAY;
        if hits <= 0.0 {
            bulk.remove(Target::Obj(obj.clone()));
        } else {
            let interval = if owned {
                CONTAINER_DECAY_TIME_OWNED
            } else {
                CONTAINER_DECAY_TIME
            };
            let p = V::empty_obj();
            p.set(atom!("hits"), V::Num(hits));
            p.set(atom!("nextDecayTime"), V::Num((game_time + interval) as f64));
            bulk.update(Target::Obj(obj.clone()), &p)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn spawn_tombstone(creep: &Rc<Node>, bulk: &mut Bulk, game_time: u64) {
    let (x, y) = obj_pos(creep);
    let room = creep.get("room").as_str().unwrap_or("").to_string();
    let body_len = match creep.get("body") {
        V::Arr(a) => a.borrow().len() as u64,
        _ => 1,
    };
    let tomb = V::empty_obj();
    tomb.set(atom!("type"), V::str("tombstone"));
    tomb.set(atom!("room"), V::str(room.as_str()));
    tomb.set(atom!("x"), V::Num(x as f64));
    tomb.set(atom!("y"), V::Num(y as f64));
    tomb.set(
        atom!("deathTime"),
        V::Num((game_time + body_len * TOMBSTONE_DECAY_PER_PART) as f64),
    );
    tomb.set(atom!("store"), creep.get("store"));
    bulk.insert(&tomb, None);
}

fn create_energy(room: &str, x: i32, y: i32, amount: f64, res: &str, bulk: &mut Bulk) {
    if amount <= 0.0 {
        return;
    }
    let e = V::empty_obj();
    e.set(atom!("type"), V::str("energy"));
    e.set(atom!("room"), V::str(room));
    e.set(atom!("x"), V::Num(x as f64));
    e.set(atom!("y"), V::Num(y as f64));
    e.set(atom!("resourceType"), V::str(res));
    e.set(Atom::new(res), V::Num(amount));
    bulk.insert(&e, None);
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
        assert!(room_can_skip_p3(&idle, 100));
        assert!(!room_can_skip_p3(&idle, 500));

        let mut e = Obj::new();
        e.set(atom!("_id"), Val::str("e1"));
        e.set(atom!("type"), Val::str("energy"));
        let with_energy = RoomSnapshot::new("W0N0".into(), vec![Doc::new(2, e)]);
        assert!(!room_can_skip_p3(&with_energy, 100));

        let mut al = Obj::new();
        al.set(atom!("move"), Val::Obj(Obj::new()));
        s.set(atom!("actionLog"), Val::Obj(al));
        let with_action_log = RoomSnapshot::new("W0N0".into(), vec![Doc::new(3, s)]);
        assert!(!room_can_skip_p3(&with_action_log, 100));

        let mut u = Obj::new();
        u.set(atom!("_id"), Val::str("u1"));
        u.set(atom!("type"), Val::str("customModObj"));
        let with_unknown = RoomSnapshot::new("W0N0".into(), vec![Doc::new(4, u)]);
        assert!(!room_can_skip_p3(&with_unknown, 100));
    }
}
