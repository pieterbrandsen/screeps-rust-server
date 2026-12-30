// mirror: @screeps/engine/src/processor/intents/room/intents.js
// mirror: @screeps/engine/src/processor/intents/room/create-construction-site.js
// mirror: @screeps/engine/src/processor/intents/room/remove-construction-site.js
// mirror: @screeps/engine/src/processor/intents/room/destroy-structure.js
//! Orders a player gives a room rather than an object. Each order name holds a list, because a
//! bot may place several construction sites in one tick, and every order is checked against the
//! player who gave it. Flag orders are handled in `crate::flags`.

use crate::atom;
use crate::constants::*;
use crate::doc::{Obj, Val};
use crate::live::{truthy, V};
use crate::processor::scope::*;
use crate::world::RoomTerrain;
use std::collections::HashMap;

/// One player's orders for a room: `order name -> payloads`.
pub type PlayerOrders = HashMap<String, Vec<Obj>>;

pub fn process_room_orders(orders: &[(String, PlayerOrders)], s: &mut Scope) {
    for (user, by_name) in orders {
        let list = |name: &str| by_name.get(name).into_iter().flatten();
        for order in list("createConstructionSite") {
            create_site(s, user, order);
        }
        for order in list("removeConstructionSite") {
            remove_site(s, user, order);
        }
        for order in list("destroyStructure") {
            destroy_structure(s, user, order);
        }
    }
}

fn may_build(s: &Scope, user: &str) -> bool {
    let Some(controller) = &s.controller else { return true };
    let holds = |v: V| v.as_str().is_none_or(|u| u == user);
    holds(controller.get("user")) && holds(controller.get("reservation").get("user"))
}

fn create_site(s: &mut Scope, user: &str, order: &Obj) {
    let coord = |k: &str| order.get(k).and_then(Val::as_f64).unwrap_or(-1.0) as i32;
    let (x, y) = (coord("x"), coord("y"));
    let kind = order_text(order, "structureType");
    if !(1..49).contains(&x) || !(1..49).contains(&y) {
        return;
    }
    let Some(mut cost) = construction_cost(kind) else { return };
    if !may_build(s, user)
        || !within_level_limit(s, kind)
        || !site_fits(s, kind, x, y)
        || !terrain_allows(s.terrain, kind, x, y)
    {
        return;
    }
    if kind == "road" {
        cost *= crate::processor::structures::road_ground(s, x, y);
    }
    let site = object_from(vec![
        ("type", V::str("constructionSite")),
        ("room", V::str(s.room)),
        ("x", V::Num(x as f64)),
        ("y", V::Num(y as f64)),
        ("structureType", V::str(kind)),
        ("user", V::str(user)),
        ("progress", V::Num(0.0)),
        ("progressTotal", V::Num(cost)),
    ]);
    if kind == "spawn" {
        site.set(atom!("name"), V::str(order_text(order, "name")));
    }
    s.make_here(site);
}

fn within_level_limit(s: &Scope, kind: &str) -> bool {
    let counts = |o: &Thing| is(o, kind) || is(o, "constructionSite") && text(o, "structureType") == kind;
    let level = if s.room_owner().is_some() { s.level() } else { 0 };
    s.objects.iter().filter(|(_, o)| counts(o)).count() < controller_structures(kind, level)
}

/// Whether a structure of this kind may stand on the tile beside what is there already.
pub fn site_fits(s: &Scope, kind: &str, x: i32, y: i32) -> bool {
    let here: Vec<String> = s.objects.near(x, y).iter().map(|o| text(o, "type")).collect();
    if here.iter().any(|t| t == kind || t == "constructionSite") {
        return false;
    }
    match kind {
        "extractor" => here.iter().any(|t| t == "mineral"),
        "rampart" | "road" => true,
        _ => !here.iter().any(|t| t != "rampart" && t != "road" && construction_cost(t).is_some()),
    }
}

/// Beside an exit only roads and containers may stand, unless the exit tiles next to it are walls.
pub fn terrain_allows(terrain: &RoomTerrain, kind: &str, x: i32, y: i32) -> bool {
    let is_wall = |x: i32, y: i32| terrain.at(x as usize, y as usize) & TERRAIN_MASK_WALL != 0;
    if kind != "road" && kind != "container" {
        // The official check looks at one border only; in a corner the horizontal one wins.
        let border = match (x, y) {
            (_, 1) => Some((x, 0)),
            (_, 48) => Some((x, 49)),
            (1, _) => Some((0, y)),
            (48, _) => Some((49, y)),
            _ => None,
        };
        if let Some((bx, by)) = border {
            let along_y = y != 1 && y != 48;
            let open = (-1..=1).any(|d| if along_y { !is_wall(bx, by + d) } else { !is_wall(bx + d, by) });
            if open {
                return false;
            }
        }
    }
    kind == "extractor" || kind == "road" || !is_wall(x, y)
}

fn remove_site(s: &mut Scope, user: &str, order: &Obj) {
    let Some(site) = s.target(order).filter(|t| is(t, "constructionSite")) else { return };
    if owner_of(&site).as_deref() != Some(user) && s.room_owner().as_deref() != Some(user) {
        return;
    }
    s.remove(&site);
    if num(&site, "progress") > 1.0 {
        let (x, y) = pos(&site);
        s.drop_on_tile(x, y, (num(&site, "progress") / 2.0).floor(), "energy");
    }
}

fn destroy_structure(s: &mut Scope, user: &str, order: &Obj) {
    let Some(structure) = s.target(order) else { return };
    let is_newbie_wall = is(&structure, "constructedWall")
        && truthy(&structure.get("decayTime"))
        && owner_of(&structure).is_none();
    let is_stranger = |o: &Thing| is_any(o, &["creep", "powerCreep"]) && owner_of(o).as_deref() != Some(user);
    if construction_cost(&text(&structure, "type")).is_none()
        || s.room_owner().as_deref() != Some(user)
        || is_newbie_wall
        || s.objects.iter().any(|(_, o)| is_stranger(o))
    {
        return;
    }
    s.destroy(&structure, None);
}
