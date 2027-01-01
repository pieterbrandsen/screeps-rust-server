// mirror: @screeps/engine/src/processor/intents/invader-core/stronghold/targeting.js
//! Whom strongholds of level 4 and 5 shoot at. An enemy that one round can kill gets all of it. When there is none,
//! every tower and defender picks a target of its own.

use super::Fort;
use crate::constants::*;
use crate::doc::Obj;
use crate::processor::creeps::damage_taken;
use crate::processor::npc::{lowest, Wishes};
use crate::processor::scope::*;
use crate::processor::structures::tower_power;

/// How far the estimate of a round's damage can be off, as a share of it.
const NOISE: f64 = 0.15;
/// With this many enemies in reach a ranger hits them all.
const CROWD: usize = 3;

/// Creeps that can fight, heal or take walls down, and power creeps that can weaken a tower.
pub(super) fn is_dangerous(o: &Thing) -> bool {
    if is(o, "powerCreep") {
        let power = o.get("powers").get(&PWR_DISRUPT_TOWER.to_string());
        return power.get("level").as_f64().is_some_and(|level| level > 0.0);
    }
    ["attack", "ranged_attack", "work", "heal"].iter().any(|kind| live_parts(o, kind) > 0.0)
}

pub(super) fn strike(s: &mut Scope, fort: &Fort, wishes: &mut Wishes) {
    let targets = &fort.hostiles;
    if targets.is_empty() {
        return;
    }
    let is_loaded = |t: &&Thing| stored(t, "energy") >= TOWER_ENERGY_COST.get();
    let towers: Vec<Thing> = fort.towers.iter().filter(is_loaded).cloned().collect();
    let (mut dies_anyway, mut dies_unhealed) = (Vec::new(), Vec::new());
    for target in targets {
        let noise = 1.0 + (2.0 * s.dice() - 1.0) * NOISE;
        let damage = damage_taken(target, round_of(s, target, &towers, &fort.defenders) * noise);
        if damage - healing(target, targets) >= num(target, "hits") {
            dies_anyway.push(target.clone());
        } else if damage >= num(target, "hits") {
            dies_unhealed.push(target.clone());
        }
    }
    let killable = if dies_anyway.is_empty() { dies_unhealed } else { dies_anyway };
    if killable.is_empty() {
        spread(s, fort, &towers, wishes);
    } else {
        let target = pick(s, &killable).clone();
        focus(fort, &target, &towers, wishes);
    }
}

fn pick<'a>(s: &mut Scope, from: &'a [Thing]) -> &'a Thing {
    &from[(s.dice() * from.len() as f64) as usize]
}

/// What all towers and defenders together do to this enemy in one tick.
fn round_of(s: &Scope, target: &Thing, towers: &[Thing], defenders: &[Thing]) -> f64 {
    let shots: f64 = towers.iter().map(|t| tower_power(s, t, target, TOWER_POWER_ATTACK.get())).sum();
    let blows = defenders.iter().map(|d| {
        let reaches = |reach: i32, part: &str, action: &str, power: f64| {
            if range(d, target) <= reach { strength(d, part, action, power) } else { 0.0 }
        };
        reaches(3, "ranged_attack", "rangedAttack", RANGED_ATTACK_POWER.get()) + reaches(1, "attack", "attack", ATTACK_POWER.get())
    });
    shots + blows.sum::<f64>()
}

/// What it and the creeps beside it can heal.
fn healing(target: &Thing, all: &[Thing]) -> f64 {
    let beside = all.iter().filter(|h| is(h, "creep") && range(h, target) <= 1);
    beside.map(|h| strength(h, "heal", "heal", HEAL_POWER.get())).sum()
}

fn shoot(ranger: &Thing, target: &Thing, wishes: &mut Wishes) {
    if range(ranger, target) <= 1 {
        wishes.set(ranger, "rangedMassAttack", Obj::new());
    } else {
        wishes.aim(ranger, "rangedAttack", target);
    }
}

fn within(all: &[Thing], of: &Thing, reach: i32) -> Vec<Thing> {
    all.iter().filter(|t| range(of, t) <= reach).cloned().collect()
}

/// Who cannot reach the target hits another.
fn focus(fort: &Fort, target: &Thing, towers: &[Thing], wishes: &mut Wishes) {
    for tower in towers {
        wishes.aim(tower, "attack", target);
    }
    for d in &fort.defenders {
        if has_part(d, "attack") {
            let beside = within(&fort.hostiles, d, 1);
            if let Some(near) = if range(d, target) <= 1 { Some(target) } else { beside.first() } {
                wishes.aim(d, "attack", near);
            }
        }
        if has_part(d, "ranged_attack") {
            let in_reach = within(&fort.hostiles, d, 3);
            let nearest = || lowest(&in_reach, |t| range(d, t) as f64);
            if let Some(near) = if range(d, target) <= 3 { Some(target) } else { nearest() } {
                shoot(d, near, wishes);
            }
        }
    }
}

fn spread(s: &mut Scope, fort: &Fort, towers: &[Thing], wishes: &mut Wishes) {
    for tower in towers {
        wishes.aim(tower, "attack", pick(s, &fort.hostiles));
    }
    for d in &fort.defenders {
        if has_part(d, "attack") {
            let beside = within(&fort.hostiles, d, 1);
            if !beside.is_empty() {
                wishes.aim(d, "attack", pick(s, &beside));
            }
        }
        if has_part(d, "ranged_attack") {
            let in_reach = within(&fort.hostiles, d, 3);
            if in_reach.len() >= CROWD {
                wishes.set(d, "rangedMassAttack", Obj::new());
            } else if !in_reach.is_empty() {
                shoot(d, pick(s, &in_reach), wishes);
            }
        }
    }
}
