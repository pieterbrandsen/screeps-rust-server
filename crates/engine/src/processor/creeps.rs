// mirror: @screeps/engine/src/processor/intents/creeps/*.js
// mirror: @screeps/engine/src/processor/intents/movement.js (execute)
//! What a creep can be ordered to do, and what happens to it every tick.

use crate::atom;
use crate::common::{get_room_name_from_xy, offsets_by_direction, room_name_to_xy};
use crate::constants::*;
use crate::doc::{Atom, Obj, Val};
use crate::live::{truthy, Node, V};
use crate::processor::movement::{calc_non_carry_weight, calc_resources_weight};
use crate::processor::rules;
use crate::processor::scope::*;
use crate::processor::structures::finished_structure;
use std::collections::HashMap;

pub type Orders = HashMap<String, Obj>;

/// Creep orders in the order they are carried out.
pub const CREEP_ORDERS: &[&str] = &[
    "drop", "transfer", "withdraw", "pickup", "heal", "rangedHeal", "dismantle", "attack", "harvest", "move",
    "repair", "build", "rangedMassAttack", "rangedAttack", "say", "suicide", "claimController",
    "upgradeController", "reserveController", "attackController", "generateSafeMode", "signController", "pull",
];

/// Orders that keep a creep from carrying out `name` in the same tick.
fn overruled_by(name: &str) -> &'static [&'static str] {
    match name {
        "rangedHeal" => &["heal"],
        "attackController" => &["rangedHeal", "heal"],
        "dismantle" => &["attackController", "rangedHeal", "heal"],
        "repair" => &["dismantle", "attackController", "rangedHeal", "heal"],
        "build" => &["repair", "dismantle", "attackController", "rangedHeal", "heal"],
        "attack" => &["build", "repair", "dismantle", "attackController", "rangedHeal", "heal"],
        "harvest" => &["attack", "build", "repair", "dismantle", "attackController", "rangedHeal", "heal"],
        "rangedMassAttack" => &["build", "repair", "rangedHeal"],
        "rangedAttack" => &["rangedMassAttack", "build", "repair", "rangedHeal"],
        _ => &[],
    }
}

pub fn creep_orders(s: &mut Scope, creep: &Thing, orders: &Orders) {
    if is_busy_spawning(creep) {
        return;
    }
    for name in CREEP_ORDERS {
        let Some(order) = orders.get(*name) else { continue };
        if overruled_by(name).iter().any(|other| orders.contains_key(*other)) {
            continue;
        }
        match *name {
            "drop" => drop(s, creep, order),
            "transfer" => transfer(s, creep, order),
            "withdraw" => withdraw(s, creep, order),
            "pickup" => pickup(s, creep, order),
            "heal" => heal(s, creep, order, "heal", 1, HEAL_POWER.get()),
            "rangedHeal" => heal(s, creep, order, "rangedHeal", 3, RANGED_HEAL_POWER.get()),
            "dismantle" => dismantle(s, creep, order),
            "attack" => attack(s, creep, order),
            "harvest" => harvest(s, creep, order),
            "move" => move_order(s, creep, order),
            "repair" => repair(s, creep, order),
            "build" => build(s, creep, order),
            "rangedMassAttack" => ranged_mass_attack(s, creep),
            "rangedAttack" => ranged_attack(s, creep, order),
            "say" => say(s, creep, order),
            "suicide" => {
                let rate = if owner_of(creep).as_deref() == Some(INVADER) { 0.0 } else { CREEP_CORPSE_RATE.get() };
                // Nothing comes after it.
                return s.die(creep, rate, None);
            }
            "claimController" => claim_controller(s, creep, order),
            "upgradeController" => upgrade_controller(s, creep, order),
            "reserveController" => reserve_controller(s, creep, order),
            "attackController" => attack_controller(s, creep, order),
            "generateSafeMode" => generate_safe_mode(s, creep, order),
            "signController" => sign_controller(s, creep, order),
            "pull" => pull(s, creep, order),
            _ => {}
        }
    }
}

// ---- carrying ----

pub fn drop(s: &mut Scope, creep: &Thing, order: &Obj) {
    let (resource, amount) = (order_text(order, "resourceType"), order_num(order, "amount"));
    if !rules::is_resource(resource) || !(amount > 0.0 && stored(creep, resource) >= amount) {
        return;
    }
    s.drop_from(creep, resource, amount);
    s.log_goods(creep, "drop", creep, resource, amount);
}

pub fn transfer(s: &mut Scope, creep: &Thing, order: &Obj) {
    let (resource, amount) = (order_text(order, "resourceType"), order_num(order, "amount"));
    if !rules::is_resource(resource) || !(amount >= 0.0 && stored(creep, resource) >= amount) {
        return;
    }
    let Some(target) = s.target_within(creep, order, 1) else { return };
    if is(&target, "creep") && is_busy_spawning(&target) {
        return;
    }
    let capacity = capacity_for(&target, resource);
    let per_resource = target.get("storeCapacityResource");
    let holds = if per_resource.is_plain_obj() { stored(&target, resource) } else { total_stored(&target) };
    let amount = amount.min(capacity - holds);
    if capacity == 0.0 || amount <= 0.0 {
        return;
    }
    add_stored(&target, resource, amount);
    add_stored(creep, resource, -amount);
    if is(&target, "lab") && resource != "energy" && !truthy(&per_resource.get(resource)) {
        reserve_lab(&target, resource);
    }
    let action = if resource == "energy" { "transferEnergy" } else { "transfer" };
    s.log_goods(creep, action, &target, resource, amount);
    s.moved_goods(creep, &target, resource, amount);
}

/// The lab now holds this mineral and nothing else beside its energy.
pub fn reserve_lab(lab: &Node, mineral: &str) {
    put(&child(lab, "storeCapacityResource"), Atom::new(mineral), LAB_MINERAL_CAPACITY.get());
    lab.set(atom!("storeCapacity"), V::Null);
}

/// The lab gave its last mineral and takes any other again.
pub fn free_lab(lab: &Node, mineral: &str) {
    child(lab, "storeCapacityResource").set(Atom::new(mineral), V::Null);
    put(lab, atom!("storeCapacity"), LAB_ENERGY_CAPACITY.get() + LAB_MINERAL_CAPACITY.get());
}

pub fn withdraw(s: &mut Scope, creep: &Thing, order: &Obj) {
    let resource = order_text(order, "resourceType");
    let free = num(creep, "storeCapacity") - total_stored(creep);
    if num(creep, "storeCapacity") == 0.0 || !rules::is_resource(resource) || s.is_stopped_by_safe_mode(creep) {
        return;
    }
    let Some(target) = s.target_within(creep, order, 1) else { return };
    let (x, y) = pos(&target);
    let closed = |r: Thing| !same_owner(&r, creep) && !truthy(&r.get("isPublic"));
    if !same_owner(&target, creep) && s.at(x, y, "rampart").is_some_and(closed) {
        return;
    }
    if is_any(&target, &["nuker", "powerBank"])
        || is(&target, "terminal") && power_level(&target, PWR_DISRUPT_TERMINAL, s.time, false).is_some()
    {
        return;
    }
    let amount = order_num(order, "amount");
    if amount.is_nan() {
        return;
    }
    let amount = amount.min(free).min(stored(&target, resource));
    if amount <= 0.0 {
        return;
    }
    s.moved_goods(&target, creep, resource, amount);
    add_stored(creep, resource, amount);
    add_stored(&target, resource, -amount);
    if is(&target, "lab") && resource != "energy" && stored(&target, resource) == 0.0 {
        free_lab(&target, resource);
    }
    s.log_goods(creep, "withdraw", &target, resource, amount);
}

pub fn pickup(s: &mut Scope, creep: &Thing, order: &Obj) {
    let free = num(creep, "storeCapacity") - total_stored(creep);
    let Some(pile) = s.target_within(creep, order, 1).filter(|t| free > 0.0 && is(t, "energy")) else { return };
    let resource = Some(text(&pile, "resourceType")).filter(|r| !r.is_empty()).unwrap_or("energy".into());
    let amount = free.min(num(&pile, &resource));
    let left = num(&pile, &resource) - amount;
    put(&pile, Atom::new(&resource), left);
    add_stored(creep, &resource, amount);
    if left <= 0.0 {
        s.remove(&pile);
    }
    s.log_goods(creep, "pickup", &pile, &resource, amount);
}

// ---- fighting ----

/// What the creep may hit: not itself, not an unborn creep, nothing without hits.
fn victim(s: &Scope, creep: &Thing, order: &Obj, reach: i32) -> Option<Thing> {
    let target = s.target_within(creep, order, reach)?;
    let unborn = is(&target, "creep") && is_busy_spawning(&target);
    if id_of(&target) == id_of(creep) || unborn || num(&target, "hits") == 0.0 || s.is_stopped_by_safe_mode(creep) {
        return None;
    }
    Some(s.behind_rampart(target))
}

fn attack(s: &mut Scope, creep: &Thing, order: &Obj) {
    if let Some(target) = victim(s, creep, order, 1) {
        s.damage(creep, &target, strength(creep, "attack", "attack", ATTACK_POWER.get()), Attack::Melee);
    }
}

fn ranged_attack(s: &mut Scope, creep: &Thing, order: &Obj) {
    if let Some(target) = victim(s, creep, order, 3) {
        let power = strength(creep, "ranged_attack", "rangedAttack", RANGED_ATTACK_POWER.get());
        s.damage(creep, &target, power, Attack::Ranged);
    }
}

fn ranged_mass_attack(s: &mut Scope, creep: &Thing) {
    let power = strength(creep, "ranged_attack", "rangedMassAttack", RANGED_ATTACK_POWER.get());
    if power == 0.0 || s.is_stopped_by_safe_mode(creep) {
        return;
    }
    let mut targets = Vec::new();
    for key in s.objects.keys_snapshot() {
        let Some(o) = s.objects.get(key.as_str()) else { continue };
        let other_side = o.has("user") && !same_owner(&o, creep) || is(&o, "powerBank");
        if other_side && range(creep, &o) <= 3 {
            targets.push(o);
        }
    }
    for target in targets {
        let (x, y) = pos(&target);
        if !is(&target, "rampart") && s.at(x, y, "rampart").is_some()
            || num(&target, "hits") == 0.0
            || is(&target, "creep") && is_busy_spawning(&target)
            || is_shielded(&target, &[PWR_FORTIFY], s.time, true)
        {
            continue;
        }
        let rate = [1.0, 1.0, 0.4, 0.1][range(creep, &target) as usize];
        s.damage(creep, &target, (power * rate).round(), Attack::RangedMass);
    }
    s.log(creep, "rangedMassAttack", V::empty_obj());
}

fn heal(s: &mut Scope, creep: &Thing, order: &Obj, action: &'static str, reach: i32, per_part: f64) {
    let Some(target) = s.target_within(creep, order, reach) else { return };
    if !is_any(&target, &["creep", "powerCreep"]) || is_busy_spawning(&target) || s.is_stopped_by_safe_mode(creep) {
        return;
    }
    let amount = strength(creep, "heal", action, per_part);
    put(&target, atom!("_heal"), num(&target, "_heal") + amount);
    s.healed(creep, &target, amount, if reach > 1 { EVENT_HEAL_TYPE_RANGED } else { EVENT_HEAL_TYPE_MELEE });
    s.log_at(creep, action, &target);
    s.log_at(&target, "healed", creep);
}

fn dismantle(s: &mut Scope, creep: &Thing, order: &Obj) {
    let Some(target) = s.target_within(creep, order, 1) else { return };
    if construction_cost(&text(&target, "type")).is_none() || s.is_stopped_by_safe_mode(creep) {
        return;
    }
    let target = s.behind_rampart(target);
    let amount = strength(creep, "work", "dismantle", DISMANTLE_POWER.get()).min(num(&target, "hits"));
    if amount <= 0.0 {
        return;
    }
    let is_worthless = is_shielded(&target, &[PWR_SHIELD, PWR_FORTIFY], s.time, true);
    let gain = if is_worthless { 0.0 } else { (amount * DISMANTLE_COST).floor() };
    add_stored(creep, "energy", gain);
    s.drop_excess(creep, "energy");
    s.damage(creep, &target, amount, Attack::Dismantle);
}

// ---- harvesting ----

fn harvest(s: &mut Scope, creep: &Thing, order: &Obj) {
    let Some(target) = s.target_within(creep, order, 1) else { return };
    let power = |per_part| strength(creep, "work", "harvest", per_part);
    // The event log tells the strength of the blow on a mineral, also when less was left.
    let mut struck = f64::NAN;
    let (resource, amount) = match target.get("type").as_str() {
        Some("source") => {
            let mine = |holder: V| holder.as_str().is_none_or(|u| Some(u) == owner_of(creep).as_deref());
            let open = s.controller.as_ref().is_none_or(|c| {
                mine(c.get("user")) && mine(c.get("reservation").get("user"))
            });
            let amount = power(HARVEST_POWER.get()).min(num(&target, "energy"));
            if !open || amount <= 0.0 {
                return;
            }
            put(&target, atom!("energy"), num(&target, "energy") - amount);
            put(&target, atom!("invaderHarvested"), num(&target, "invaderHarvested") + amount);
            ("energy".to_string(), amount)
        }
        Some("mineral") => {
            let (x, y) = pos(&target);
            let Some(extractor) = s.at(x, y, "extractor") else { return };
            let is_foreign = owner_of(&extractor).is_some() && !same_owner(&extractor, creep);
            struck = power(HARVEST_MINERAL_POWER.get());
            let amount = struck.min(num(&target, "mineralAmount"));
            if is_foreign || !s.is_active(&extractor) || num(&extractor, "cooldown") > 0.0 || amount <= 0.0 {
                return;
            }
            put(&target, atom!("mineralAmount"), num(&target, "mineralAmount") - amount);
            put(&extractor, atom!("_cooldown"), EXTRACTOR_COOLDOWN.get());
            (text(&target, "mineralType"), amount)
        }
        Some("deposit") => {
            if num(&target, "cooldownTime") > s.now() {
                return;
            }
            let amount = power(HARVEST_DEPOSIT_POWER.get());
            let harvested = num(&target, "harvested") + amount;
            put(&target, atom!("harvested"), harvested);
            let cooldown = (DEPOSIT_EXHAUST_MULTIPLY * harvested.powf(DEPOSIT_EXHAUST_POW)).ceil();
            if cooldown > 1.0 {
                put(&target, atom!("_cooldown"), cooldown);
            }
            put(&target, atom!("decayTime"), (s.time + DEPOSIT_DECAY_TIME.get()) as f64);
            (text(&target, "depositType"), amount)
        }
        _ => return,
    };
    add_stored(creep, &resource, amount);
    s.drop_excess(creep, &resource);
    s.log_at(creep, "harvest", &target);
    if !is(&target, "deposit") {
        s.event(EVENT_HARVEST, creep, &[("targetId", V::str(id_of(&target))), ("amount", V::Num(struck.max(amount)))]);
    }
}

// ---- building ----

fn build(s: &mut Scope, creep: &Thing, order: &Obj) {
    let energy = stored(creep, "energy");
    let Some(site) = s.target_within(creep, order, 3).filter(|t| energy > 0.0 && is(t, "constructionSite")) else {
        return;
    };
    let kind = text(&site, "structureType");
    let (x, y) = pos(&site);
    if construction_cost(&kind).is_none() || s.at(x, y, &kind).is_some() {
        return;
    }
    if is_obstacle_type(&kind) {
        let is_safe = s.in_safe_mode() && s.owns_room(creep);
        let in_the_way = |o: &Thing| {
            if is(o, "creep") { !is_safe || same_owner(o, creep) } else { is_obstacle_type(&text(o, "type")) }
        };
        if s.objects.near(x, y).iter().any(in_the_way) {
            return;
        }
    }
    if kind != "extractor" && kind != "road" && s.is_terrain(x, y, TERRAIN_MASK_WALL) {
        return;
    }
    let total = num(&site, "progressTotal");
    let left = total - num(&site, "progress");
    let effect = strength(creep, "work", "", BUILD_POWER.get()).min(left).min(energy);
    let gained = boosted_work(creep, "build", BUILD_POWER.get(), effect).min(left);
    let progress = num(&site, "progress") + gained;
    put(&site, atom!("progress"), progress);
    add_stored(creep, "energy", -effect);
    s.log_at(creep, "build", &site);
    let data = [
        ("targetId", V::str(id_of(&site))),
        ("amount", V::Num(gained)),
        ("structureType", V::str(kind.as_str())),
        ("x", site.get("x")),
        ("y", site.get("y")),
        ("incomplete", V::Bool(progress < total)),
    ];
    s.event(EVENT_BUILD, creep, &data);
    if progress >= total {
        s.remove(&site);
        let built = finished_structure(s, &site, creep);
        s.make_standing(built);
    }
}

fn repair(s: &mut Scope, creep: &Thing, order: &Obj) {
    let energy = stored(creep, "energy");
    let Some(target) = s.target_within(creep, order, 3).filter(|_| energy > 0.0) else { return };
    let missing = num(&target, "hitsMax") - num(&target, "hits");
    if construction_cost(&text(&target, "type")).is_none() || missing <= 0.0 {
        return;
    }
    let effect = strength(creep, "work", "", REPAIR_POWER.get()).min(energy / REPAIR_COST).min(missing);
    let repaired = boosted_work(creep, "repair", REPAIR_POWER.get(), effect).min(missing);
    if repaired <= 0.0 {
        return;
    }
    put(&target, atom!("hits"), num(&target, "hits") + repaired);
    let cost = (effect * REPAIR_COST).ceil().min(energy);
    add_stored(creep, "energy", -cost);
    s.log_at(creep, "repair", &target);
    s.repaired(creep, &target, repaired, cost);
}

// ---- the controller ----

fn controller_within(s: &Scope, creep: &Thing, order: &Obj, reach: i32) -> Option<Thing> {
    s.target_within(creep, order, reach).filter(|t| is(t, "controller"))
}

fn upgrade_controller(s: &mut Scope, creep: &Thing, order: &Obj) {
    let energy = stored(creep, "energy");
    let Some(controller) = controller_within(s, creep, order, 3).filter(|_| energy > 0.0) else { return };
    let level = num(&controller, "level");
    if level == 0.0 || !same_owner(&controller, creep) || num(&controller, "upgradeBlocked") > s.now() {
        return;
    }
    let upgraded = num(&controller, "_upgraded");
    let mut effect = strength(creep, "work", "", UPGRADE_CONTROLLER_POWER.get()).min(energy);
    if level >= 8.0 {
        let extra = power_level(&controller, PWR_OPERATE_CONTROLLER, s.time, true)
            .and_then(|l| rules::power(PWR_OPERATE_CONTROLLER, "effect", l));
        let limit = CONTROLLER_MAX_UPGRADE_PER_TICK.get() + extra.unwrap_or(0.0);
        if upgraded >= limit {
            return;
        }
        effect = effect.min(limit - upgraded);
    }
    let gained = boosted_work(creep, "upgradeController", UPGRADE_CONTROLLER_POWER.get(), effect);
    if level < 8.0 {
        let progress = num(&controller, "progress") + gained;
        let needed = CONTROLLER_LEVELS.get()[level as usize];
        let kept_up = num(&controller, "downgradeTime") + CONTROLLER_DOWNGRADE_RESTORE
            >= (s.time + CONTROLLER_DOWNGRADE.get()[level as usize]) as f64;
        if progress >= needed && kept_up {
            let next = level + 1.0;
            put(&controller, atom!("level"), next);
            put(&controller, atom!("progress"), if next == 8.0 { 0.0 } else { progress - needed });
            put(&controller, atom!("downgradeTime"), (s.time + CONTROLLER_DOWNGRADE.get()[next as usize] / 2) as f64);
            put(&controller, atom!("safeModeAvailable"), num(&controller, "safeModeAvailable") + 1.0);
        } else {
            put(&controller, atom!("progress"), progress);
        }
    }
    if let Some(user) = owner_of(&controller) {
        *s.effects.gcl.entry(user).or_insert(0.0) += gained;
    }
    put(&controller, atom!("_upgraded"), upgraded + effect);
    add_stored(creep, "energy", -effect);
    s.log_at(creep, "upgradeController", &controller);
    s.event(EVENT_UPGRADE_CONTROLLER, creep, &[("amount", V::Num(gained)), ("energySpent", V::Num(effect))]);
}

fn claim_controller(s: &mut Scope, creep: &Thing, order: &Obj) {
    let Some(controller) = controller_within(s, creep, order, 1) else { return };
    let Some(user) = owner_of(creep) else { return };
    let holder = controller.get("reservation").get("user");
    let bound = controller.get("bindUser");
    if bound.as_str().is_some_and(|u| u != user)
        || num(&controller, "level") > 0.0
        || live_parts(creep, "claim") == 0.0
        || holder.as_str().is_some_and(|u| u != user)
    {
        return;
    }
    let claimed = s.around.rooms.values().filter(|r| r.controller_user.as_deref() == Some(user.as_str())).count();
    let gcl = s.around.users.get(&user).map_or(0.0, |u| u.gcl);
    if gcl < crate::common::calc_needed_gcl(claimed as u32 + 1) {
        return;
    }
    controller.set(atom!("user"), V::str(user));
    put(&controller, atom!("level"), 1.0);
    put(&controller, atom!("progress"), 0.0);
    controller.set(atom!("downgradeTime"), V::Null);
    controller.set(atom!("reservation"), V::Null);
    s.log_at(creep, "claimController", &controller);
}

fn reserve_controller(s: &mut Scope, creep: &Thing, order: &Obj) {
    let Some(controller) = controller_within(s, creep, order, 1) else { return };
    let holder = controller.get("reservation").get("user");
    let effect = live_parts(creep, "claim") * CONTROLLER_RESERVE.get();
    if owner_of(&controller).is_some()
        || holder.as_str().is_some_and(|u| Some(u) != owner_of(creep).as_deref())
        || effect == 0.0
    {
        return;
    }
    let reservation = child(&controller, "reservation");
    if holder.as_str().is_none() {
        reservation.set(atom!("user"), creep.get("user"));
        put(&reservation, atom!("endTime"), s.now() + 1.0);
    }
    let ends = num(&reservation, "endTime") + effect;
    if ends > s.now() + CONTROLLER_RESERVE_MAX.get() {
        return;
    }
    put(&reservation, atom!("endTime"), ends);
    s.log_at(creep, "reserveController", &controller);
    s.event(EVENT_RESERVE_CONTROLLER, creep, &[("amount", V::Num(effect))]);
}

fn attack_controller(s: &mut Scope, creep: &Thing, order: &Obj) {
    let Some(controller) = controller_within(s, creep, order, 1) else { return };
    let is_reserved = controller.get("reservation").is_plain_obj();
    let is_owned = owner_of(&controller).is_some();
    let claim = live_parts(creep, "claim");
    if !is_reserved && !is_owned
        || s.is_stopped_by_safe_mode(creep)
        || num(&controller, "upgradeBlocked") > s.now()
        || is_shielded(&controller, &[], s.time, false)
        || claim == 0.0
    {
        return;
    }
    if is_reserved {
        let reservation = child(&controller, "reservation");
        put(&reservation, atom!("endTime"), num(&reservation, "endTime") - claim * CONTROLLER_RESERVE.get());
    }
    if is_owned {
        let ends = num(&controller, "downgradeTime") - claim * CONTROLLER_CLAIM_DOWNGRADE;
        put(&controller, atom!("downgradeTime"), ends);
        put(&controller, atom!("_upgradeBlocked"), (s.time + CONTROLLER_ATTACK_BLOCKED_UPGRADE) as f64);
    }
    s.log_at(creep, "attack", &controller);
    s.event(EVENT_ATTACK_CONTROLLER, creep, &[]);
}

fn generate_safe_mode(s: &mut Scope, creep: &Thing, order: &Obj) {
    let Some(controller) = controller_within(s, creep, order, 1) else { return };
    if stored(creep, "G") >= SAFE_MODE_COST.get() {
        put(&controller, atom!("safeModeAvailable"), num(&controller, "safeModeAvailable") + 1.0);
        add_stored(creep, "G", -SAFE_MODE_COST.get());
    }
}

fn sign_controller(s: &mut Scope, creep: &Thing, order: &Obj) {
    let Some(controller) = controller_within(s, creep, order, 1) else { return };
    let words = order_text(order, "sign");
    let sign = if words.is_empty() {
        V::Null
    } else {
        V::Obj(object_from(vec![
            ("user", creep.get("user")),
            ("text", V::str(words)),
            ("time", V::Num(s.now())),
            ("datetime", V::Num(s.around.now_ms as f64)),
        ]))
    };
    controller.set(atom!("sign"), sign);
    s.log_at(creep, "signController", &controller);
}

// ---- moving ----

pub fn say(s: &mut Scope, creep: &Thing, order: &Obj) {
    let words: String = order_text(order, "message").chars().take(10).collect();
    let is_public = order.get("isPublic").and_then(Val::as_bool).unwrap_or(false);
    let said = object_from(vec![("message", V::str(words)), ("isPublic", V::Bool(is_public))]);
    s.log(creep, "say", V::Obj(said));
}

fn pull(s: &mut Scope, creep: &Thing, order: &Obj) {
    let Some(target) = s.target_within(creep, order, 1) else { return };
    if is(&target, "creep") && !is_busy_spawning(&target) {
        s.movement.add_pulling(creep, &target, &s.objects);
    }
}

pub fn move_order(s: &mut Scope, o: &Thing, order: &Obj) {
    put(o, atom!("_oldFatigue"), num(o, "fatigue"));
    let direction = order_num(order, "direction");
    let mut step = if (1.0..=8.0).contains(&direction) { offsets_by_direction(direction as u8) } else { None };
    if let Some(next) = s.target(order).filter(|t| is(t, "creep") && range(o, t) == 1) {
        let ((x, y), (nx, ny)) = (pos(o), pos(&next));
        step = Some((nx - x, ny - y));
    }
    let Some((dx, dy)) = step else { return };
    let (x, y) = (pos(o).0 + dx, pos(o).1 + dy);
    if !(0..50).contains(&x) || !(0..50).contains(&y) {
        return;
    }
    let blocks = |t: &Thing| {
        let kind = text(t, "type");
        is_obstacle_type(&kind) && kind != "creep" && kind != "powerCreep"
            || kind == "rampart" && !truthy(&t.get("isPublic")) && !same_owner(t, o)
            || kind == "portal" && is(o, "powerCreep") && truthy(&t.get("destination").get("shard"))
    };
    if !s.objects.near(x, y).iter().any(blocks) {
        s.movement.add(o, dx, dy);
    }
}

fn is_at_edge(x: i32, y: i32) -> bool {
    x == 0 || y == 0 || x == 49 || y == 49
}

/// Carries out the step the movement round granted, and marks who crosses into another room.
pub fn step(s: &mut Scope, o: &Thing) {
    if let Some((x, y)) = s.movement.destination(o) {
        let here = s.objects.near(x, y);
        let mut rate = if s.is_terrain(x, y, TERRAIN_MASK_SWAMP) { 10.0 } else { 2.0 };
        if let Some(road) = here.iter().find(|t| is(t, "road")) {
            rate = 1.0;
            let wear =
                if is(o, "powerCreep") { ROAD_WEAROUT_POWER_CREEP } else { ROAD_WEAROUT * count_parts(o) as f64 };
            put(road, atom!("nextDecayTime"), num(road, "nextDecayTime") - wear);
        }
        if !s.is_stopped_by_safe_mode(o) {
            if let Some(site) = here.iter().find(|t| is(t, "constructionSite") && !same_owner(t, o)) {
                s.remove(site);
                if num(site, "progress") > 1.0 {
                    s.drop_on_tile(x, y, (num(site, "progress") / 2.0).floor(), "energy");
                }
            }
        }
        let (old_x, old_y) = pos(o);
        put(o, atom!("x"), x as f64);
        put(o, atom!("y"), y as f64);
        s.objects.moved(&id_of(o));
        if o.has("portalArrived") {
            o.delete("portalArrived");
        }
        if is_at_edge(x, y) && !is_at_edge(old_x, old_y) {
            put(o, atom!("fatigue"), 0.0);
            o.delete("_fatigue");
        } else if is(o, "creep") {
            let weight = calc_non_carry_weight(o) + calc_resources_weight(o);
            add_fatigue(s, o, weight as f64 * rate);
        }
        s.log_at(o, "move", o);
    }
    let (x, y) = pos(o);
    if is_at_edge(x, y) && !matches!(owner_of(o).as_deref(), Some(INVADER | KEEPER)) {
        if let Some((rx, ry)) = room_name_to_xy(s.room) {
            let (rx, ry, x, y) = match (x, y) {
                (0, _) => (rx - 1, ry, 49, y),
                (_, 0) => (rx, ry - 1, x, 49),
                (49, _) => (rx + 1, ry, 0, y),
                _ => (rx, ry + 1, x, 0),
            };
            let to = [
                ("room", V::str(get_room_name_from_xy(rx, ry))),
                ("x", V::Num(x as f64)),
                ("y", V::Num(y as f64)),
            ];
            s.event(EVENT_EXIT, o, &to);
            o.set(atom!("interRoom"), V::Obj(object_from(to.into())));
        }
    }
}

/// Rest takes away the creep's own fatigue first; the remainder, and all new fatigue, goes to the
/// creep at the head of the train that pulls it.
fn add_fatigue(s: &Scope, creep: &Thing, change: f64) {
    let tired = |o: &Node| if o.has("_fatigue") { num(o, "_fatigue") } else { num(o, "fatigue") };
    let set = |o: &Node, value: f64| {
        put(o, atom!("_fatigue"), value);
        if num(o, "fatigue") != value.max(0.0) || !o.has("fatigue") {
            put(o, atom!("fatigue"), value.max(0.0));
        }
    };
    let mut change = change;
    let own = tired(creep);
    if own > 0.0 && change < 0.0 {
        let rested = own.min(-change);
        set(creep, own - rested);
        change += rested;
        if change == 0.0 {
            return;
        }
    }
    let mut head = creep.clone();
    for _ in 0..s.objects.len() {
        let Some(next) = head.get("_pulled").as_str().and_then(|id| s.objects.get(id)) else { break };
        head = next;
    }
    set(&head, tired(&head) + change);
}

// ---- every tick ----

pub fn tick_creep(s: &mut Scope, creep: &Thing) {
    if is_busy_spawning(creep) {
        let (x, y) = pos(creep);
        let nest = s.objects.near(x, y).into_iter().find(|o| is_any(o, &["spawn", "invaderCore"]));
        match nest {
            None => return s.remove(creep),
            Some(nest) => {
                if nest.get("spawning").get("name").as_str() != creep.get("name").as_str() {
                    super::spawns::give_birth(s, &nest, creep);
                }
            }
        }
    } else {
        step(s, creep);
        let (x, y) = pos(creep);
        if num(creep, "ageTime") > 0.0 {
            if let Some(portal) = s.at(x, y, "portal") {
                creep.set(atom!("interRoom"), portal.get("destination"));
            }
        }
        if !truthy(&creep.get("tutorial")) {
            if num(creep, "ageTime") == 0.0 {
                let life = if has_part(creep, "claim") { CREEP_CLAIM_LIFE_TIME.get() } else { CREEP_LIFE_TIME.get() };
                put(creep, atom!("ageTime"), (s.time + life) as f64);
            }
            if s.now() >= num(creep, "ageTime") - 1.0 {
                return s.die(creep, CREEP_CORPSE_RATE.get(), None);
            }
        }
    }
    let rest = strength(creep, "move", "fatigue", 1.0) * 2.0;
    if rest > 0.0 {
        add_fatigue(s, creep, -rest);
    }
    let hits_before = num(creep, "hits");
    if creep.has("hits") && hits_before <= 0.0 {
        return s.die(creep, CREEP_CORPSE_RATE.get(), None);
    }
    if truthy(&creep.get("userSummoned")) {
        let owner = s.room_owner();
        let is_guest = |o: &Thing| {
            let user = owner_of(o);
            is(o, "creep") && user.as_deref() != Some(INVADER) && user != owner
        };
        if s.objects.iter().any(|(_, o)| is_guest(o)) {
            return s.die(creep, 0.0, None);
        }
    }
    let mut hits = hits_before - damage_taken(creep, num(creep, "_damage"));
    hits = (hits + num(creep, "_heal")).min(num(creep, "hitsMax"));
    if hits == hits_before {
        return;
    }
    if hits <= 0.0 {
        return s.die(creep, CREEP_CORPSE_RATE.get(), None);
    }
    put(creep, atom!("hits"), hits);
    recalc_body(creep);
    if hits < hits_before {
        s.drop_overflow(creep);
    }
}

/// What is left of this much damage behind the boosted TOUGH parts.
pub(super) fn damage_taken(creep: &Node, damage: f64) -> f64 {
    damage - absorbed(creep, damage).round()
}

/// Damage that boosted TOUGH parts take away, counted from the front of the body.
fn absorbed(creep: &Node, damage: f64) -> f64 {
    if damage == 0.0 {
        return 0.0;
    }
    let (mut left, mut absorbed) = (damage, 0.0);
    let body = parts(creep);
    if !body.iter().any(|p| truthy(&p.get("boost"))) {
        return 0.0;
    }
    for part in body {
        if left <= 0.0 {
            break;
        }
        let kind = text(&part, "type");
        let ratio = part.get("boost").as_str().and_then(|b| rules::boost(&kind, b, "damage")).unwrap_or(1.0);
        let taken = left.min(num(&part, "hits") / ratio);
        absorbed += taken * (1.0 - ratio);
        left -= taken;
    }
    absorbed
}
