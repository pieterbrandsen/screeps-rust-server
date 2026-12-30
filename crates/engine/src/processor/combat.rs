// mirror: @screeps/engine/src/processor/intents/_damage.js
// mirror: @screeps/engine/src/processor/intents/towers/attack.js
// mirror: @screeps/engine/src/processor/intents/creeps/attack.js
// mirror: @screeps/engine/src/processor/intents/creeps/rangedAttack.js
// mirror: @screeps/engine/src/processor/intents/creeps/heal.js
// parity: FAITHFUL
//! Combat, damage, attack-back, tower falloff, and healing mechanics.

use crate::atom;
use crate::bulk::{Bulk, Target};
use crate::common::chebyshev_dist;
use crate::constants::*;
use crate::live::{to_number, Node, RoomObjects, V};
use std::rc::Rc;

pub const POWER_BANK_HIT_BACK: f64 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttackType {
    Melee,
    Ranged,
    Dismantle,
    Nuke,
    HitBack,
}

/// Computes exact Screeps tower effectiveness with linear falloff between range 5 and 20.
pub fn calc_tower_power(base: f64, range: i32) -> f64 {
    let mut amount = base;
    if range > TOWER_OPTIMAL_RANGE {
        let clamped = range.min(TOWER_FALLOFF_RANGE);
        amount -= amount
            * TOWER_FALLOFF
            * ((clamped - TOWER_OPTIMAL_RANGE) as f64)
            / ((TOWER_FALLOFF_RANGE - TOWER_OPTIMAL_RANGE) as f64);
    }
    amount.floor()
}

/// Applies damage following vanilla `_damage.js` (rampart check, attack-back, powerBank hit-back).
pub fn apply_damage(
    attacker: &Rc<Node>,
    target: &Rc<Node>,
    damage: f64,
    attack_type: AttackType,
    room_objects: &RoomObjects,
    safe_mode_owner: Option<&str>,
    bulk: &mut Bulk,
) {
    let thits = to_number(&target.get("hits"));
    if !thits.is_finite() || thits <= 0.0 || damage <= 0.0 {
        return;
    }

    let target_type_v = target.get("type");
    let target_type = target_type_v.as_str().unwrap_or("");
    let ax = to_number(&attacker.get("x")) as i32;
    let ay = to_number(&attacker.get("y")) as i32;
    let mut attack_back = 0.0;

    if target_type == "creep" {
        if attack_type == AttackType::Melee {
            let under_rampart = room_objects
                .near(ax, ay)
                .iter()
                .any(|o| o.get("type").as_str() == Some("rampart"));
            if !under_rampart {
                attack_back = calc_body_effectiveness(target, "attack", ATTACK_POWER);
            }
        }
        let cur = to_number(&target.get("_damageToApply")).max(0.0);
        target.set(atom!("_damageToApply"), V::Num(cur + damage));
    } else if target_type == "powerCreep" {
        let cur = to_number(&target.get("_damageToApply")).max(0.0);
        target.set(atom!("_damageToApply"), V::Num(cur + damage));
    } else {
        let next = thits - damage;
        if next <= 0.0 {
            bulk.remove(Target::Obj(target.clone()));
        } else {
            let p = V::empty_obj();
            p.set(atom!("hits"), V::Num(next));
            let _ = bulk.update(Target::Obj(target.clone()), &p);
        }
    }

    if target_type == "powerBank" {
        attack_back = damage * POWER_BANK_HIT_BACK;
    }

    let att_user_v = attacker.get("user");
    if safe_mode_owner.is_some() && safe_mode_owner == att_user_v.as_str() {
        attack_back = 0.0;
    }

    if attack_back > 0.0 {
        let cur = to_number(&attacker.get("_damageToApply")).max(0.0);
        attacker.set(atom!("_damageToApply"), V::Num(cur + attack_back));
    }
}

/// Executes tower attack against `target` (redirecting to any rampart on the target's tile).
pub fn tower_attack(
    tower: &Rc<Node>,
    raw_target: &Rc<Node>,
    room_objects: &RoomObjects,
    safe_mode_owner: Option<&str>,
    bulk: &mut Bulk,
) -> bool {
    if tower.get("type").as_str() != Some("tower") {
        return false;
    }
    let energy = to_number(&tower.get("store").get("energy")).max(0.0);
    if energy < TOWER_ENERGY_COST {
        return false;
    }
    let tx = to_number(&raw_target.get("x")) as i32;
    let ty = to_number(&raw_target.get("y")) as i32;
    let target = room_objects
        .near(tx, ty)
        .into_iter()
        .find(|o| o.get("type").as_str() == Some("rampart"))
        .unwrap_or_else(|| raw_target.clone());

    let range = chebyshev_dist(
        to_number(&tower.get("x")) as i32,
        to_number(&tower.get("y")) as i32,
        to_number(&target.get("x")) as i32,
        to_number(&target.get("y")) as i32,
    );
    let dmg = calc_tower_power(TOWER_POWER_ATTACK, range);
    if dmg <= 0.0 {
        return false;
    }
    apply_damage(tower, &target, dmg, AttackType::Ranged, room_objects, safe_mode_owner, bulk);
    let p = V::empty_obj();
    let s = V::empty_obj();
    s.set(atom!("energy"), V::Num(energy - TOWER_ENERGY_COST));
    p.set(atom!("store"), s);
    let _ = bulk.update(Target::Obj(tower.clone()), &p);
    true
}

pub fn tower_heal(tower: &Rc<Node>, target: &Rc<Node>, bulk: &mut Bulk) -> bool {
    if tower.get("type").as_str() != Some("tower") {
        return false;
    }
    let energy = to_number(&tower.get("store").get("energy")).max(0.0);
    if energy < TOWER_ENERGY_COST {
        return false;
    }
    let range = chebyshev_dist(
        to_number(&tower.get("x")) as i32,
        to_number(&tower.get("y")) as i32,
        to_number(&target.get("x")) as i32,
        to_number(&target.get("y")) as i32,
    );
    let amt = calc_tower_power(TOWER_POWER_HEAL, range);
    let cur = to_number(&target.get("_healToApply")).max(0.0);
    target.set(atom!("_healToApply"), V::Num(cur + amt));
    let p = V::empty_obj();
    let s = V::empty_obj();
    s.set(atom!("energy"), V::Num(energy - TOWER_ENERGY_COST));
    p.set(atom!("store"), s);
    let _ = bulk.update(Target::Obj(tower.clone()), &p);
    true
}

pub fn calc_body_effectiveness(creep: &Rc<Node>, part_type: &str, base_power: f64) -> f64 {
    let mut total = 0.0;
    if let V::Arr(body) = creep.get("body") {
        for p in body.borrow().iter() {
            if p.get("type").as_str() == Some(part_type) && to_number(&p.get("hits")) > 0.0 {
                total += base_power;
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tower_falloff_matches_vanilla() {
        assert_eq!(calc_tower_power(TOWER_POWER_ATTACK, 1), 600.0);
        assert_eq!(calc_tower_power(TOWER_POWER_ATTACK, 5), 600.0);
        assert_eq!(calc_tower_power(TOWER_POWER_ATTACK, 20), 150.0);
        assert_eq!(calc_tower_power(TOWER_POWER_ATTACK, 30), 150.0);
        assert_eq!(calc_tower_power(TOWER_POWER_HEAL, 5), 400.0);
        assert_eq!(calc_tower_power(TOWER_POWER_HEAL, 20), 100.0);
    }
}
