// mirror: @screeps/common/lib/system.js
// parity: FAITHFUL
//! Rust sanitizer port of `@screeps/common/lib/system.js`.

use crate::constants::BODYPARTS_ALL;
use crate::doc::{Atom, Obj, Val};
use crate::live::parse_int;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldType {
    Str,
    Num,
    Bool,
    Price,
    StrArr,
    NumArr,
    BodypartArr,
    UserString,
    UserText,
}

/// Every order that `intent_schema` knows.
pub fn intent_names() -> &'static [&'static str] {
    INTENT_NAMES
}

const INTENT_NAMES: &[&str] = &[
    "notify", "createConstructionSite", "createFlag", "destroyStructure", "removeConstructionSite",
    "removeFlag", "cancelOrder", "changeOrderPrice", "createOrder", "createPowerCreep", "deal",
    "deletePowerCreep", "extendOrder", "renamePowerCreep", "spawnPowerCreep", "suicidePowerCreep",
    "upgradePowerCreep", "activateSafeMode", "attack", "attackController", "boostCreep", "build",
    "cancelSpawning", "claimController", "createCreep", "destroy", "dismantle", "drop", "enableRoom",
    "generateSafeMode", "harvest", "heal", "launchNuke", "move", "notifyWhenAttacked", "observeRoom",
    "pickup", "processPower", "produce", "pull", "rangedAttack", "rangedHeal", "rangedMassAttack",
    "recycleCreep", "renew", "renewCreep", "reverseReaction", "runReaction", "remove", "repair",
    "reserveController", "say", "send", "setColor", "setPosition", "setPublic", "setSpawnDirections",
    "signController", "suicide", "transfer", "unboostCreep", "unclaim", "upgradeController", "usePower",
    "withdraw",
];

/// Orders the official engine once had and no part of its game API sends. Nothing carries them out,
/// so they are refused instead of accepted.
pub const UNSUPPORTED_INTENTS: &[&str] = &["destroy", "remove", "setColor", "setPosition"];

pub fn intent_schema(name: &str) -> Option<&'static [(&'static str, FieldType)]> {
    use FieldType::*;
    Some(match name {
        "notify" => &[("message", UserText), ("groupInterval", Num)],
        "createConstructionSite" => &[
            ("roomName", Str),
            ("x", Num),
            ("y", Num),
            ("structureType", Str),
            ("name", UserString),
        ],
        "createFlag" => &[
            ("roomName", Str),
            ("x", Num),
            ("y", Num),
            ("name", UserString),
            ("color", Num),
            ("secondaryColor", Num),
        ],
        "destroyStructure" => &[("roomName", Str), ("id", Str)],
        "removeConstructionSite" => &[("roomName", Str), ("id", Str)],
        "removeFlag" => &[("roomName", Str), ("name", UserString)],
        "cancelOrder" => &[("orderId", Str)],
        "changeOrderPrice" => &[("orderId", Str), ("newPrice", Price)],
        "createOrder" => &[
            ("type", Str),
            ("resourceType", Str),
            ("price", Price),
            ("totalAmount", Num),
            ("roomName", Str),
        ],
        "createPowerCreep" => &[("name", UserString), ("className", Str)],
        "deal" => &[("orderId", Str), ("amount", Num), ("targetRoomName", Str)],
        "deletePowerCreep" => &[("id", Str), ("cancel", Bool)],
        "extendOrder" => &[("orderId", Str), ("addAmount", Num)],
        "renamePowerCreep" => &[("id", Str), ("name", UserString)],
        "spawnPowerCreep" => &[("id", Str), ("name", UserString)],
        "suicidePowerCreep" => &[("id", Str)],
        "upgradePowerCreep" => &[("id", Str), ("power", Num)],
        "activateSafeMode" => &[],
        "attack" => &[("id", Str), ("x", Num), ("y", Num)],
        "attackController" => &[("id", Str)],
        "boostCreep" => &[("id", Str), ("bodyPartsCount", Num)],
        "build" => &[("id", Str), ("x", Num), ("y", Num)],
        "cancelSpawning" => &[],
        "claimController" => &[("id", Str)],
        "createCreep" => &[
            ("name", UserString),
            ("body", BodypartArr),
            ("energyStructures", StrArr),
            ("directions", NumArr),
        ],
        "destroy" => &[],
        "dismantle" => &[("id", Str)],
        "drop" => &[("amount", Num), ("resourceType", Str)],
        "enableRoom" => &[("id", Str)],
        "generateSafeMode" => &[("id", Str)],
        "harvest" => &[("id", Str)],
        "heal" => &[("id", Str), ("x", Num), ("y", Num)],
        "launchNuke" => &[("x", Num), ("y", Num), ("roomName", Str)],
        "move" => &[("id", Str), ("direction", Num)],
        "notifyWhenAttacked" => &[("enabled", Bool)],
        "observeRoom" => &[("roomName", Str)],
        "pickup" => &[("id", Str)],
        "processPower" => &[],
        "produce" => &[("resourceType", Str), ("amount", Num)],
        "pull" => &[("id", Str)],
        "rangedAttack" => &[("id", Str)],
        "rangedHeal" => &[("id", Str)],
        "rangedMassAttack" => &[],
        "recycleCreep" => &[("id", Str)],
        "renew" => &[("id", Str)],
        "renewCreep" => &[("id", Str)],
        "reverseReaction" => &[("lab1", Str), ("lab2", Str)],
        "runReaction" => &[("lab1", Str), ("lab2", Str)],
        "remove" => &[],
        "repair" => &[("id", Str), ("x", Num), ("y", Num)],
        "reserveController" => &[("id", Str)],
        "say" => &[("message", UserString), ("isPublic", Bool)],
        "send" => &[
            ("targetRoomName", Str),
            ("resourceType", Str),
            ("amount", Num),
            ("description", UserString),
        ],
        "setColor" => &[("color", Num), ("secondaryColor", Num)],
        "setPosition" => &[("x", Num), ("y", Num), ("roomName", Str)],
        "setPublic" => &[("isPublic", Bool)],
        "setSpawnDirections" => &[("directions", NumArr)],
        "signController" => &[("id", Str), ("sign", UserString)],
        "suicide" => &[],
        "transfer" => &[("id", Str), ("amount", Num), ("resourceType", Str)],
        "unboostCreep" => &[("id", Str)],
        "unclaim" => &[],
        "upgradeController" => &[("id", Str)],
        "usePower" => &[("power", Num), ("id", Str)],
        "withdraw" => &[("id", Str), ("amount", Num), ("resourceType", Str)],
        _ => return None,
    })
}

fn val_to_str(v: &Val) -> String {
    match v {
        Val::Undef => "undefined".to_string(),
        Val::Null => "null".to_string(),
        Val::Bool(true) => "true".to_string(),
        Val::Bool(false) => "false".to_string(),
        Val::Num(n) => util::num::format_js_number(*n),
        Val::Str(s) => s.to_string(),
        Val::Arr(_) => "[array]".to_string(),
        Val::Obj(_) => "[object Object]".to_string(),
    }
}

fn transform_field(ft: FieldType, val: &Val) -> Val {
    match ft {
        FieldType::Str => Val::str(val_to_str(val)),
        FieldType::Num => {
            let s = val_to_str(val);
            Val::Num(parse_int(&s, 0))
        }
        FieldType::Bool => Val::Bool(match val {
            Val::Undef | Val::Null => false,
            Val::Bool(b) => *b,
            Val::Num(n) => *n != 0.0 && !n.is_nan(),
            Val::Str(s) => !s.is_empty(),
            Val::Arr(_) | Val::Obj(_) => true,
        }),
        FieldType::Price => {
            let num = match val {
                Val::Num(n) => *n,
                Val::Str(s) => s.parse::<f64>().unwrap_or(f64::NAN),
                _ => f64::NAN,
            };
            if num.is_finite() {
                let scaled = (1000.0 * num).round();
                Val::Num(scaled)
            } else {
                Val::Num(f64::NAN)
            }
        }
        FieldType::StrArr => match val {
            Val::Arr(items) => Val::Arr(items.iter().map(|i| Val::str(val_to_str(i))).collect()),
            _ => Val::Undef,
        },
        FieldType::NumArr => match val {
            Val::Arr(items) => Val::Arr(
                items
                    .iter()
                    .map(|i| Val::Num(parse_int(&val_to_str(i), 0)))
                    .collect(),
            ),
            _ => Val::Undef,
        },
        FieldType::BodypartArr => match val {
            Val::Arr(items) => Val::Arr(
                items
                    .iter()
                    .filter(|i| {
                        i.as_str()
                            .is_some_and(|s| BODYPARTS_ALL.contains(&s))
                    })
                    .cloned()
                    .collect(),
            ),
            _ => Val::Arr(Vec::new()),
        },
        FieldType::UserString => {
            let s = match val {
                Val::Undef | Val::Null | Val::Bool(false) => String::new(),
                Val::Num(n) if *n == 0.0 || n.is_nan() => String::new(),
                other => val_to_str(other),
            };
            Val::str(s.chars().take(100).collect::<String>())
        }
        FieldType::UserText => {
            let s = match val {
                Val::Undef | Val::Null | Val::Bool(false) => String::new(),
                Val::Num(n) if *n == 0.0 || n.is_nan() => String::new(),
                other => val_to_str(other),
            };
            Val::str(s.chars().take(1000).collect::<String>())
        }
    }
}

pub fn sanitize_intent(name: &str, raw: &Obj, custom: &HashMap<String, Vec<(String, FieldType)>>) -> Obj {
    let mut out = Obj::new();
    if let Some(fields) = intent_schema(name) {
        for &(field, ft) in fields {
            let val = raw.get(field).unwrap_or(&Val::Undef);
            out.set(Atom::new(field), transform_field(ft, val));
        }
    } else if let Some(fields) = custom.get(name) {
        for (field, ft) in fields {
            let val = raw.get(field).unwrap_or(&Val::Undef);
            out.set(Atom::new(field), transform_field(*ft, val));
        }
    }
    out
}

pub fn sanitize_user_intents(raw: &Obj) -> Obj {
    let custom = HashMap::new();
    let mut out = Obj::new();
    for (k, v) in &raw.entries {
        if intent_schema(k.as_str()).is_none() {
            continue;
        }
        match v {
            Val::Obj(o) => out.set(k.clone(), Val::Obj(sanitize_intent(k.as_str(), o, &custom))),
            Val::Arr(arr) => {
                let sanitized = arr
                    .iter()
                    .filter_map(|el| el.as_obj().map(|o| Val::Obj(sanitize_intent(k.as_str(), o, &custom))))
                    .collect();
                out.set(k.clone(), Val::Arr(sanitized));
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_of_orders_is_the_schema() {
        assert!(intent_names().iter().all(|n| intent_schema(n).is_some()));
        let source = include_str!("system.rs");
        let arms = source.lines().filter(|l| l.starts_with("        \"") && l.contains("\" => &[")).count();
        assert_eq!(arms, intent_names().len());
    }
    use crate::atom;

    #[test]
    fn sanitizes_bodyparts_price_and_user_strings() {
        let mut raw = Obj::new();
        raw.set(
            atom!("body"),
            Val::Arr(vec![
                Val::str("work"),
                Val::str("invalid"),
                Val::str("move"),
            ]),
        );
        raw.set(atom!("name"), Val::str("a".repeat(200)));
        let custom = HashMap::new();
        let s = sanitize_intent("createCreep", &raw, &custom);
        assert_eq!(s.get("body").unwrap().as_arr().unwrap().len(), 2);
        assert_eq!(s.get("name").unwrap().as_str().unwrap().len(), 100);

        let mut order = Obj::new();
        order.set(atom!("newPrice"), Val::Num(1.2345));
        let so = sanitize_intent("changeOrderPrice", &order, &custom);
        assert_eq!(so.get("newPrice"), Some(&Val::Num(1235.0)));
    }
}
