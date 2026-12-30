// mirror: @screeps/engine/src/processor/intents/power-creeps/*.js
//! Power creeps in a room: carrying, using powers, and staying alive.

use crate::atom;
use crate::constants::*;
use crate::doc::{Atom, Obj, Val};
use crate::live::{truthy, V};
use crate::processor::creeps::{self, Orders};
use crate::processor::room_orders::{site_fits, terrain_allows};
use crate::processor::rules;
use crate::processor::scope::*;

/// Power creep orders in the order they are carried out.
pub const POWER_CREEP_ORDERS: &[&str] =
    &["move", "usePower", "withdraw", "transfer", "say", "drop", "pickup", "enableRoom", "renew"];

pub fn power_creep_orders(s: &mut Scope, creep: &Thing, orders: &Orders) {
    for name in POWER_CREEP_ORDERS {
        let Some(order) = orders.get(*name) else { continue };
        match *name {
            "move" => creeps::move_order(s, creep, order),
            "usePower" => {
                use_power(s, creep, order);
            }
            "withdraw" => creeps::withdraw(s, creep, order),
            "transfer" => creeps::transfer(s, creep, order),
            "say" => creeps::say(s, creep, order),
            "drop" => creeps::drop(s, creep, order),
            "pickup" => creeps::pickup(s, creep, order),
            "enableRoom" => enable_room(s, creep, order),
            "renew" => renew(s, creep, order),
            _ => {}
        }
    }
}

fn enable_room(s: &mut Scope, creep: &Thing, order: &Obj) {
    let Some(controller) = s.target_within(creep, order, 1).filter(|t| is(t, "controller")) else { return };
    if !same_owner(&controller, creep) && num(&controller, "safeMode") > s.now() {
        return;
    }
    controller.set(atom!("isPowerEnabled"), V::Bool(true));
    s.log_at(creep, "attack", &controller);
}

fn renew(s: &mut Scope, creep: &Thing, order: &Obj) {
    let Some(target) = s.target_within(creep, order, 1) else { return };
    if is(&target, "powerBank") || is(&target, "powerSpawn") && s.is_active(&target) {
        put(creep, atom!("ageTime"), (s.time + POWER_CREEP_LIFE_TIME.get()) as f64);
        s.log_at(creep, "healed", creep);
    }
}

fn use_power(s: &mut Scope, creep: &Thing, order: &Obj) -> Option<()> {
    if let Some(controller) = &s.controller {
        if !truthy(&controller.get("isPowerEnabled")) || s.is_stopped_by_safe_mode(creep) {
            return None;
        }
    }
    let power = order_num(order, "power") as u32;
    if !rules::is_power(power) {
        return None;
    }
    let known = creep.get("powers").get(&power.to_string()).as_obj()?.clone();
    let level = num(&known, "level");
    let ops = rules::power(power, "ops", level).unwrap_or(0.0);
    if level == 0.0 || num(&known, "cooldownTime") > s.now() || stored(creep, "ops") < ops {
        return None;
    }
    let effect = rules::power(power, "effect", level).unwrap_or(0.0);
    let lasts = rules::power(power, "duration", level).unwrap_or(0.0);
    let target = match rules::power(power, "range", level) {
        Some(reach) if reach > 0.0 => {
            let target = s.target_within(creep, order, reach as i32)?;
            let stronger = |e: &Thing| num(e, "level") > level && num(e, "endTime") > s.now();
            if effects(&target).iter().find(|e| num(e, "power") == power as f64).is_some_and(stronger) {
                return None;
            }
            Some(target)
        }
        _ => None,
    };
    let kinds: &[&str] = match power {
        PWR_OPERATE_SPAWN | PWR_DISRUPT_SPAWN => &["spawn"],
        PWR_OPERATE_TOWER | PWR_DISRUPT_TOWER => &["tower"],
        PWR_OPERATE_STORAGE => &["storage"],
        PWR_OPERATE_LAB => &["lab"],
        PWR_OPERATE_OBSERVER => &["observer"],
        PWR_OPERATE_TERMINAL | PWR_DISRUPT_TERMINAL => &["terminal"],
        PWR_DISRUPT_SOURCE | PWR_REGEN_SOURCE => &["source"],
        PWR_REGEN_MINERAL => &["mineral"],
        PWR_OPERATE_CONTROLLER => &["controller"],
        PWR_OPERATE_POWER => &["powerSpawn"],
        PWR_FORTIFY => &["rampart", "constructedWall"],
        PWR_OPERATE_FACTORY => &["factory"],
        _ => &[],
    };
    if !kinds.is_empty() {
        let target = target.clone().filter(|t| is_any(t, kinds))?;
        if power == PWR_REGEN_MINERAL
            && (num(&target, "mineralAmount") == 0.0 || num(&target, "nextRegenerationTime") > 0.0)
        {
            return None;
        }
        if power == PWR_OPERATE_FACTORY {
            if num(&target, "level") == 0.0 {
                put(&target, atom!("level"), level);
            } else if num(&target, "level") != level {
                return None;
            }
        }
        let mut now: Vec<V> =
            effects(&target).into_iter().filter(|e| num(e, "power") != power as f64).map(V::Obj).collect();
        now.push(V::Obj(object_from(vec![
            ("effect", V::Num(power as f64)),
            ("power", V::Num(power as f64)),
            ("level", V::Num(level)),
            ("endTime", V::Num(s.now() + lasts)),
        ])));
        target.set(atom!("effects"), V::arr(now));
    }
    match power {
        PWR_GENERATE_OPS => {
            add_stored(creep, "ops", effect);
            s.drop_excess(creep, "ops");
        }
        PWR_OPERATE_EXTENSION => fill_extensions(s, target.as_ref()?, effect)?,
        PWR_SHIELD => raise_shield(s, creep, level, effect, lasts)?,
        _ => {}
    }
    let cooldown = rules::power(power, "cooldown", level).unwrap_or(0.0);
    put(&known, atom!("cooldownTime"), s.now() + cooldown);
    add_stored(creep, "ops", -ops);
    let aim = order.get("id").and_then(Val::as_str).map_or(V::Undef, V::str);
    s.event(EVENT_POWER, creep, &[("power", V::Num(power as f64)), ("targetId", aim)]);
    let at = target.as_ref().unwrap_or(creep);
    let used = object_from(vec![("id", V::Num(power as f64)), ("x", at.get("x")), ("y", at.get("y"))]);
    s.log(creep, "power", V::Obj(used));
    Some(())
}

/// Fills a share of the room's extensions out of one store, nearest first.
fn fill_extensions(s: &mut Scope, from: &Thing, share: f64) -> Option<()> {
    let owner = s.room_owner();
    if !is_any(from, &["storage", "terminal", "factory", "container"])
        || owner_of(from).is_some() && owner_of(from) != owner
        || power_level(from, PWR_DISRUPT_TERMINAL, s.time, false).is_some()
    {
        return None;
    }
    let mut extensions = s.all("extension");
    extensions.retain(|e| owner_of(e) == owner && !truthy(&e.get("off")));
    extensions.sort_by_key(|e| range(e, from));
    let capacity = |e: &Thing| capacity_for(e, "energy");
    let limit = stored(from, "energy").min(share * extensions.iter().map(capacity).sum::<f64>());
    let mut sent = 0.0;
    for extension in &extensions {
        if sent >= limit {
            break;
        }
        let energy = (limit - sent).min(capacity(extension) - stored(extension, "energy"));
        add_stored(extension, "energy", energy);
        sent += energy;
    }
    add_stored(from, "energy", -sent);
    (sent != 0.0).then_some(())
}

fn raise_shield(s: &mut Scope, creep: &Thing, level: f64, hits: f64, lasts: f64) -> Option<()> {
    let (x, y) = pos(creep);
    if let Some(site) = s.at(x, y, "constructionSite") {
        s.remove(&site);
    }
    if !site_fits(s, "rampart", x, y) || !terrain_allows(s.terrain, "rampart", x, y) {
        return None;
    }
    let ends = V::Num(s.now() + lasts);
    let effect = object_from(vec![
        ("power", V::Num(PWR_SHIELD as f64)),
        ("level", V::Num(level)),
        ("endTime", ends.clone()),
    ]);
    s.make(object_from(vec![
        ("type", V::str("rampart")),
        ("room", creep.get("room")),
        ("x", creep.get("x")),
        ("y", creep.get("y")),
        ("user", creep.get("user")),
        ("hits", V::Num(hits)),
        ("hitsMax", V::Num(0.0)),
        ("nextDecayTime", ends),
        ("effects", V::arr(vec![V::Obj(effect)])),
    ]));
    Some(())
}

/// Death by age or damage is settled by the world's own step, which also frees the creep to spawn again.
pub fn tick_power_creep(s: &mut Scope, creep: &Thing) {
    creeps::step(s, creep);
    let (x, y) = pos(creep);
    if let Some(portal) = s.at(x, y, "portal") {
        if !truthy(&portal.get("destination").get("shard")) {
            creep.set(atom!("interRoom"), portal.get("destination"));
        }
    }
    let now = num(creep, "hits");
    let hits = (now - num(creep, "_damage") + num(creep, "_heal")).min(num(creep, "hitsMax"));
    if hits != now {
        put(creep, Atom::new("hits"), hits);
    }
}
