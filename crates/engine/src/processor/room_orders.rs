// mirror: @screeps/engine/src/processor/intents/room/intents.js
// mirror: @screeps/engine/src/processor/intents/room/create-construction-site.js
// mirror: @screeps/engine/src/processor/intents/room/remove-construction-site.js
// mirror: @screeps/engine/src/processor/intents/room/destroy-structure.js
//! Orders a player gives a room rather than an object. Each order name holds a list, because a
//! bot may place several construction sites in one tick, and every order is checked against the
//! player who gave it. Flag orders are handled in `crate::flags`.

use crate::atom;
use crate::bulk::{Bulk, Target};
use crate::constants::*;
use crate::doc::{Atom, Obj, Val};
use crate::live::{to_number, Node, RoomObjects, V};
use crate::processor::room_tick::{create_energy, store_used};
use crate::world::RoomTerrain;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// One player's orders for a room: `order name -> payloads`.
pub type PlayerOrders = HashMap<String, Vec<Obj>>;

struct RoomFacts<'a> {
    objects: &'a RoomObjects,
    terrain: &'a RoomTerrain,
    controller: Option<Rc<Node>>,
    room: &'a str,
    game_time: u64,
}

impl RoomFacts<'_> {
    fn owner(&self) -> Option<String> {
        self.controller.as_ref()?.get("user").as_str().map(String::from)
    }

    fn may_build(&self, user: &str) -> bool {
        let Some(controller) = &self.controller else { return true };
        let holds = |v: V| v.as_str().is_none_or(|u| u == user);
        holds(controller.get("user")) && holds(controller.get("reservation").get("user"))
    }

    fn level(&self) -> u8 {
        match (&self.controller, self.owner()) {
            (Some(c), Some(_)) => to_number(&c.get("level")).max(0.0) as u8,
            _ => 0,
        }
    }
}

/// Construction sites placed earlier in the same tick, which `RoomObjects` does not hold yet.
type NewSites = Vec<(i32, i32, String)>;

/// Applies every player's orders for the room. Returns the ids of the objects that were destroyed,
/// which must not take part in the rest of the tick.
pub fn process_room_orders(
    orders: &[(String, PlayerOrders)],
    objects: &RoomObjects,
    terrain: &RoomTerrain,
    controller: Option<Rc<Node>>,
    room: &str,
    game_time: u64,
    bulk: &mut Bulk,
) -> Result<HashSet<String>, String> {
    let facts = RoomFacts { objects, terrain, controller, room, game_time };
    let mut new_sites = NewSites::new();
    let mut removed_sites: HashSet<String> = HashSet::new();
    let mut destroyed: HashSet<String> = HashSet::new();
    for (user, by_name) in orders {
        let list = |name: &str| by_name.get(name).into_iter().flatten();
        for order in list("createConstructionSite") {
            create_site(&facts, user, order, &mut new_sites, bulk);
        }
        for order in list("removeConstructionSite") {
            remove_site(&facts, user, order, &mut removed_sites, bulk)?;
        }
        for order in list("destroyStructure") {
            destroy_structure(&facts, user, order, &mut destroyed, bulk);
        }
    }
    Ok(destroyed)
}

fn position(n: &Node) -> (i32, i32) {
    (to_number(&n.get("x")) as i32, to_number(&n.get("y")) as i32)
}

fn create_site(facts: &RoomFacts, user: &str, order: &Obj, new_sites: &mut NewSites, bulk: &mut Bulk) {
    let coord = |k: &str| order.get(k).and_then(Val::as_f64).unwrap_or(-1.0) as i32;
    let (x, y) = (coord("x"), coord("y"));
    let kind = order.get("structureType").and_then(Val::as_str).unwrap_or("");
    if !(1..49).contains(&x) || !(1..49).contains(&y) {
        return;
    }
    let Some(mut cost) = construction_cost(kind) else { return };
    if !facts.may_build(user)
        || !within_level_limit(facts, kind, new_sites)
        || !tile_is_free(facts, kind, x, y, new_sites)
        || !terrain_allows(facts.terrain, kind, x, y)
    {
        return;
    }
    if kind == "road" {
        let tile = facts.terrain.at(x as usize, y as usize);
        if tile & TERRAIN_MASK_SWAMP != 0 {
            cost *= CONSTRUCTION_COST_ROAD_SWAMP_RATIO;
        }
        if tile & TERRAIN_MASK_WALL != 0 {
            cost *= CONSTRUCTION_COST_ROAD_WALL_RATIO;
        }
    }
    let site = V::empty_obj();
    site.set(atom!("type"), V::str("constructionSite"));
    site.set(atom!("room"), V::str(facts.room));
    site.set(atom!("x"), V::Num(x as f64));
    site.set(atom!("y"), V::Num(y as f64));
    site.set(atom!("structureType"), V::str(kind));
    site.set(atom!("user"), V::str(user));
    site.set(atom!("progress"), V::Num(0.0));
    site.set(atom!("progressTotal"), V::Num(cost));
    if kind == "spawn" {
        site.set(atom!("name"), V::str(order.get("name").and_then(Val::as_str).unwrap_or("")));
    }
    bulk.insert(&site, None);
    new_sites.push((x, y, kind.to_string()));
}

fn within_level_limit(facts: &RoomFacts, kind: &str, new_sites: &NewSites) -> bool {
    let standing = facts
        .objects
        .iter()
        .filter(|(_, o)| {
            let t = o.get("type");
            t.as_str() == Some(kind)
                || t.as_str() == Some("constructionSite") && o.get("structureType").as_str() == Some(kind)
        })
        .count();
    let placed = new_sites.iter().filter(|(_, _, k)| k == kind).count();
    standing + placed < controller_structures(kind, facts.level())
}

fn tile_is_free(facts: &RoomFacts, kind: &str, x: i32, y: i32, new_sites: &NewSites) -> bool {
    if new_sites.iter().any(|(sx, sy, _)| (*sx, *sy) == (x, y)) {
        return false;
    }
    let here: Vec<String> = facts
        .objects
        .iter()
        .filter(|(_, o)| position(o) == (x, y))
        .filter_map(|(_, o)| o.get("type").as_str().map(String::from))
        .collect();
    if here.iter().any(|t| t == kind || t == "constructionSite") {
        return false;
    }
    match kind {
        "extractor" => here.iter().any(|t| t == "mineral"),
        "rampart" | "road" => true,
        _ => !here
            .iter()
            .any(|t| t != "rampart" && t != "road" && construction_cost(t).is_some()),
    }
}

/// Beside an exit only roads and containers may stand, unless the exit tiles next to it are walls.
fn terrain_allows(terrain: &RoomTerrain, kind: &str, x: i32, y: i32) -> bool {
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

fn target(facts: &RoomFacts, order: &Obj, removed: &HashSet<String>) -> Option<(String, Rc<Node>)> {
    let id = order.get("id").and_then(Val::as_str)?;
    if removed.contains(id) {
        return None;
    }
    Some((id.to_string(), facts.objects.get(id)?))
}

fn remove_site(
    facts: &RoomFacts,
    user: &str,
    order: &Obj,
    removed: &mut HashSet<String>,
    bulk: &mut Bulk,
) -> Result<(), String> {
    let Some((id, site)) = target(facts, order, removed) else { return Ok(()) };
    if site.get("type").as_str() != Some("constructionSite") {
        return Ok(());
    }
    if site.get("user").as_str() != Some(user) && facts.owner().as_deref() != Some(user) {
        return Ok(());
    }
    let progress = to_number(&site.get("progress"));
    if progress > 1.0 {
        let (x, y) = position(&site);
        add_energy(facts.objects, facts.room, x, y, (progress / 2.0).floor(), "energy", bulk)?;
    }
    bulk.remove(Target::Obj(site));
    removed.insert(id);
    Ok(())
}

/// Leaves a resource on a tile: into a container there first, then onto a pile of the same kind.
pub(crate) fn add_energy(
    objects: &RoomObjects,
    room: &str,
    x: i32,
    y: i32,
    amount: f64,
    resource: &str,
    bulk: &mut Bulk,
) -> Result<(), String> {
    let mut left = amount.round();
    if left.is_nan() || left <= 0.0 {
        return Ok(());
    }
    let find = |kind: &str| {
        let here = |o: &Node| position(o) == (x, y) && o.get("type").as_str() == Some(kind);
        objects.iter().find(|(_, o)| here(o)).map(|(_, o)| o.clone())
    };
    let set = |bulk: &mut Bulk, node: Rc<Node>, change: V| {
        bulk.update(Target::Obj(node), &change).map_err(|e| e.to_string())
    };
    if let Some(container) = find("container").filter(|c| to_number(&c.get("hits")) > 0.0) {
        let room_left = to_number(&container.get("storeCapacity")) - store_used(&container);
        let put = left.min(room_left);
        if put > 0.0 {
            let store = V::empty_obj();
            let have = to_number(&container.get("store").get(resource)).max(0.0);
            store.set(Atom::new(resource), V::Num(have + put));
            let change = V::empty_obj();
            change.set(atom!("store"), store);
            set(bulk, container, change)?;
            left -= put;
        }
    }
    if left <= 0.0 {
        return Ok(());
    }
    match find("energy").filter(|e| e.get("resourceType").as_str() == Some(resource)) {
        Some(pile) => {
            let change = V::empty_obj();
            change.set(Atom::new(resource), V::Num(to_number(&pile.get(resource)).max(0.0) + left));
            set(bulk, pile, change)?;
        }
        None => create_energy(room, x, y, left, resource, bulk),
    }
    Ok(())
}

fn destroy_structure(facts: &RoomFacts, user: &str, order: &Obj, removed: &mut HashSet<String>, bulk: &mut Bulk) {
    let Some((id, structure)) = target(facts, order, removed) else { return };
    let kind = structure.get("type").as_str().unwrap_or("").to_string();
    if construction_cost(&kind).is_none() || facts.owner().as_deref() != Some(user) {
        return;
    }
    let owner = structure.get("user");
    if kind == "constructedWall" && to_number(&structure.get("decayTime")) > 0.0 && owner.as_str().is_none() {
        return;
    }
    let stranger = |o: &Node| {
        matches!(o.get("type").as_str(), Some("creep" | "powerCreep")) && o.get("user").as_str() != Some(user)
    };
    if facts.objects.iter().any(|(_, o)| stranger(o)) {
        return;
    }
    // A creep still inside the spawn goes with it.
    if let Some(name) = structure.get("spawning").get("name").as_str() {
        let unborn = facts.objects.iter().find(|(_, o)| {
            o.get("type").as_str() == Some("creep")
                && o.get("name").as_str() == Some(name)
                && o.get("user").as_str() == owner.as_str()
        });
        if let Some((_, creep)) = unborn {
            bulk.remove(Target::Obj(creep.clone()));
            removed.extend(creep.get("_id").as_str().map(String::from));
        }
    }
    bulk.insert(&ruin_of(facts, &id, &kind, &structure), None);
    bulk.remove(Target::Obj(structure));
    removed.insert(id);
}

fn ruin_of(facts: &RoomFacts, id: &str, kind: &str, structure: &Rc<Node>) -> V {
    let was = V::empty_obj();
    was.set(atom!("id"), V::str(id));
    was.set(atom!("type"), V::str(kind));
    was.set(atom!("hits"), V::Num(0.0));
    was.set(atom!("hitsMax"), structure.get("hitsMax"));
    let ruin = V::empty_obj();
    ruin.set(atom!("type"), V::str("ruin"));
    ruin.set(atom!("room"), V::str(facts.room));
    ruin.set(atom!("x"), structure.get("x"));
    ruin.set(atom!("y"), structure.get("y"));
    if let Some(owner) = structure.get("user").as_str() {
        was.set(atom!("user"), V::str(owner));
        ruin.set(atom!("user"), V::str(owner));
    }
    ruin.set(atom!("structure"), was);
    ruin.set(atom!("destroyTime"), V::Num(facts.game_time as f64));
    ruin.set(atom!("decayTime"), V::Num((facts.game_time + RUIN_DECAY) as f64));
    let store = structure.get("store");
    ruin.set(atom!("store"), if store.is_plain_obj() { store } else { V::empty_obj() });
    ruin
}
