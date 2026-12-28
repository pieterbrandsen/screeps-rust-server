//! mirror: reference/engine/src/processor/intents/creeps/intents.js
//! parity: FAITHFUL
//! Verified against the official processor by the fixtures in crates/engine/tests/fixtures/creeps (generate.js).

use super::{
    attack, attack_controller, build, claim_controller, dismantle, drop, generate_safe_mode, harvest, heal, pickup, pull,
    r#move, ranged_attack, ranged_heal, ranged_mass_attack, repair, reserve_controller, say, sign_controller, suicide,
    transfer, upgrade_controller, withdraw,
};
use crate::doc::Atom;
use crate::live::{truthy, Crash, O, V};
use crate::processor::{prop, IntentFn, RoomScope};
use std::sync::OnceLock;

/// `creepActions` (intents.js:15-17, CREEP-INTENT-ORDER): one creep's intents run in this order.
pub const CREEP_ACTIONS: &[(&str, IntentFn)] = &[
    ("drop", drop::run),
    ("transfer", transfer::run),
    ("withdraw", withdraw::run),
    ("pickup", pickup::run),
    ("heal", heal::run),
    ("rangedHeal", ranged_heal::run),
    ("dismantle", dismantle::run),
    ("attack", attack::run),
    ("harvest", harvest::run),
    ("move", r#move::run),
    ("repair", repair::run),
    ("build", build::run),
    ("rangedMassAttack", ranged_mass_attack::run),
    ("rangedAttack", ranged_attack::run),
    ("say", say::run),
    ("suicide", suicide::run),
    ("claimController", claim_controller::run),
    ("upgradeController", upgrade_controller::run),
    ("reserveController", reserve_controller::run),
    ("attackController", attack_controller::run),
    ("generateSafeMode", generate_safe_mode::run),
    ("signController", sign_controller::run),
    ("pull", pull::run),
];

/// `priorities` (intents.js:3-13, CREEP-INTENT-PRIORITY): an intent is skipped when any of these is present.
pub const PRIORITIES: &[(&str, &[&str])] = &[
    ("rangedHeal", &["heal"]),
    ("attackController", &["rangedHeal", "heal"]),
    ("dismantle", &["attackController", "rangedHeal", "heal"]),
    ("repair", &["dismantle", "attackController", "rangedHeal", "heal"]),
    ("build", &["repair", "dismantle", "attackController", "rangedHeal", "heal"]),
    ("attack", &["build", "repair", "dismantle", "attackController", "rangedHeal", "heal"]),
    ("harvest", &["attack", "build", "repair", "dismantle", "attackController", "rangedHeal", "heal"]),
    ("rangedMassAttack", &["build", "repair", "rangedHeal"]),
    ("rangedAttack", &["rangedMassAttack", "build", "repair", "rangedHeal"]),
];

/// `CREEP_ACTIONS` as atoms, each with its `PRIORITIES` entry.
struct Action {
    name: Atom,
    run: IntentFn,
    blockers: Vec<Atom>,
}

fn actions() -> &'static [Action] {
    static TABLE: OnceLock<Vec<Action>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let blockers = |name: &str| PRIORITIES.iter().find(|(n, _)| *n == name).map_or(Vec::new(), |(_, b)| b.iter().map(|b| Atom::intern(b)).collect());
        CREEP_ACTIONS.iter().map(|&(name, run)| Action { name: Atom::intern(name), run, blockers: blockers(name) }).collect()
    })
}

/// intents.js:21 checkPriorities; returns the truthy intent value once instead of looking it up twice.
fn matching_intent(intents: &V, action: &Action) -> Result<Option<V>, Crash> {
    let val = prop(intents, action.name)?;
    if !truthy(&val) {
        return Ok(None);
    }
    for &b in &action.blockers {
        if truthy(&prop(intents, b)?) {
            return Ok(None);
        }
    }
    Ok(Some(val))
}

fn dispatch_single(name: Atom, object: &O, val: &V, scope: &mut RoomScope) -> Result<bool, Crash> {
    if !truthy(val) {
        return Ok(true);
    }
    let f: IntentFn = if name == crate::atom!("move") {
        r#move::run
    } else if name == crate::atom!("harvest") {
        harvest::run
    } else if name == crate::atom!("transfer") {
        transfer::run
    } else if name == crate::atom!("withdraw") {
        withdraw::run
    } else if name == crate::atom!("pickup") {
        pickup::run
    } else if name == crate::atom!("upgradeController") {
        upgrade_controller::run
    } else if name == crate::atom!("repair") {
        repair::run
    } else if name == crate::atom!("build") {
        build::run
    } else if name == crate::atom!("drop") {
        drop::run
    } else if name == crate::atom!("reserveController") {
        reserve_controller::run
    } else if name == crate::atom!("say") {
        say::run
    } else if name == crate::atom!("pull") {
        pull::run
    } else if name == crate::atom!("heal") {
        heal::run
    } else if name == crate::atom!("rangedHeal") {
        ranged_heal::run
    } else if name == crate::atom!("attack") {
        attack::run
    } else if name == crate::atom!("rangedAttack") {
        ranged_attack::run
    } else if name == crate::atom!("rangedMassAttack") {
        ranged_mass_attack::run
    } else if name == crate::atom!("dismantle") {
        dismantle::run
    } else if name == crate::atom!("claimController") {
        claim_controller::run
    } else if name == crate::atom!("attackController") {
        attack_controller::run
    } else if name == crate::atom!("generateSafeMode") {
        generate_safe_mode::run
    } else if name == crate::atom!("signController") {
        sign_controller::run
    } else if name == crate::atom!("suicide") {
        suicide::run
    } else {
        return Ok(false);
    };
    f(object, val, scope)?;
    Ok(true)
}

pub fn run(object: &O, object_intents: &V, scope: &mut RoomScope) -> Result<(), Crash> {
    if let V::Obj(o) = object_intents {
        if o.is_empty() {
            return Ok(());
        }
        // Fast path: a creep with 1 intent cannot be blocked by another intent, and is guaranteed alive on entry.
        if let Some((name, val)) = o.single() {
            let _ = dispatch_single(name, object, &val, scope)?;
            return Ok(());
        }
    }
    let mut ran_any = false;
    let mut id_str: Option<std::sync::Arc<str>> = None;
    for action in actions() {
        if let Some(val) = matching_intent(object_intents, action)? {
            // intents.js:40: after an action ran, check the creep wasn't removed (e.g. suicide).
            if ran_any {
                let id = id_str.get_or_insert_with(|| crate::live::to_js_string(&object.get(crate::atom!("_id"))));
                if scope.room_objects.get(id).is_none() {
                    return Ok(());
                }
            }
            (action.run)(object, &val, scope)?;
            ran_any = true;
        }
    }
    Ok(())
}
