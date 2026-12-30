// mirror: @screeps/engine/src/processor/intents/controllers/*.js
//! The controller's own orders and its tick: safe mode, reservations and downgrading.

use crate::atom;
use crate::constants::*;
use crate::live::{truthy, V};
use crate::processor::scope::*;

/// A novice area has no pause between safe modes.
fn safe_mode_cooldown(s: &Scope) -> V {
    if s.around.novice { V::Null } else { V::Num((s.time + SAFE_MODE_COOLDOWN.get()) as f64) }
}

fn give_up(s: &Scope, controller: &Thing) {
    for (key, value) in [
        (atom!("user"), V::Null),
        (atom!("level"), V::Num(0.0)),
        (atom!("progress"), V::Num(0.0)),
        (atom!("downgradeTime"), V::Null),
        (atom!("safeMode"), V::Null),
        (atom!("safeModeAvailable"), V::Num(0.0)),
        (atom!("safeModeCooldown"), safe_mode_cooldown(s)),
        (atom!("isPowerEnabled"), V::Bool(false)),
    ] {
        controller.set(key, value);
    }
}

pub fn unclaim(s: &mut Scope, controller: &Thing) {
    if owner_of(controller).is_some() && num(controller, "level") > 0.0 {
        give_up(s, controller);
    }
}

pub fn activate_safe_mode(s: &mut Scope, controller: &Thing) {
    let level = num(controller, "level") as usize;
    if owner_of(controller).is_none() || level == 0 {
        return;
    }
    let kept_up = s.now() + CONTROLLER_DOWNGRADE.get()[level] as f64 / 2.0 - CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD;
    if num(controller, "safeModeAvailable") > 0.0
        && (num(controller, "safeModeCooldown") < s.now())
        && num(controller, "upgradeBlocked") <= s.now()
        && num(controller, "downgradeTime") >= kept_up
    {
        put(controller, atom!("_safeModeActivated"), 1.0);
    }
}

pub fn tick_controller(s: &mut Scope, controller: &Thing) {
    let is_owned = owner_of(controller).is_some();
    let reservation = controller.get("reservation");
    if let V::Obj(held) = &reservation {
        if is_owned || s.now() >= num(held, "endTime") - 1.0 {
            controller.set(atom!("reservation"), V::Null);
        }
    }
    if !is_owned || owner_of(controller).as_deref() == Some(INVADER) {
        return;
    }
    let level = num(controller, "level") as usize;
    if num(controller, "_upgradeBlocked") > 0.0 {
        put(controller, atom!("upgradeBlocked"), num(controller, "_upgradeBlocked"));
    }
    let is_blocked = num(controller, "upgradeBlocked") > s.now();
    if num(controller, "_safeModeActivated") > 0.0 && !is_blocked {
        put(controller, atom!("safeModeAvailable"), num(controller, "safeModeAvailable") - 1.0);
        put(controller, atom!("safeMode"), (s.time + SAFE_MODE_DURATION.get()) as f64);
        controller.set(atom!("safeModeCooldown"), safe_mode_cooldown(s));
    }
    let full = (s.time + CONTROLLER_DOWNGRADE.get()[level.min(8)] + 1) as f64;
    let downgrades = num(controller, "downgradeTime");
    if downgrades == 0.0 || truthy(&controller.get("tutorial")) {
        return put(controller, atom!("downgradeTime"), full);
    }
    if num(controller, "_upgraded") > 0.0 && !is_blocked {
        let restored = downgrades + CONTROLLER_DOWNGRADE_RESTORE + 1.0;
        return put(controller, atom!("downgradeTime"), restored.min(full));
    }
    while num(controller, "level") > 0.0 && s.now() >= num(controller, "downgradeTime") - 1.0 {
        let level = num(controller, "level") as usize - 1;
        if level == 0 {
            give_up(s, controller);
            controller.set(atom!("upgradeBlocked"), V::Null);
            return;
        }
        put(controller, atom!("level"), level as f64);
        let next = num(controller, "downgradeTime") + CONTROLLER_DOWNGRADE.get()[level] as f64 / 2.0 + 1.0;
        put(controller, atom!("downgradeTime"), next);
        let kept = num(controller, "progress") + (CONTROLLER_LEVELS.get()[level] * 0.9).round();
        put(controller, atom!("progress"), kept);
        put(controller, atom!("safeModeAvailable"), 0.0);
        controller.set(atom!("safeModeCooldown"), safe_mode_cooldown(s));
    }
}
