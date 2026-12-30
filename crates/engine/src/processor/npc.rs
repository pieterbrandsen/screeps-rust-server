// mirror: @screeps/engine/src/processor/common/fake-runtime.js
// mirror: @screeps/engine/src/processor/intents/creeps/keepers/pretick.js
// mirror: @screeps/engine/src/processor/intents/creeps/invaders/*.js
//! What the creatures of the game itself decide: source keepers and raiding invaders. They have no
//! code of their own that runs with the players' code; each tick starts by asking them, and what
//! they want is carried out like any player's orders. `stronghold` decides for invader cores.

use crate::atom;
use crate::constants::*;
use crate::doc::{Atom, Obj, Val};
use crate::live::{truthy, V};
use crate::processor::creeps::Orders;
use crate::processor::scope::*;
use pathfinder::{Goal, MapPos, PathFinder, PfTerrain, RoomCbResult, SearchOptions, WorldPos};
use std::cell::RefCell;
use std::rc::Rc;

pub type Tile = (i32, i32);

/// The orders of the game's own creatures, in the order in which they came up with them.
#[derive(Default)]
pub struct Wishes(pub Vec<(Thing, Orders)>);

impl Wishes {
    pub fn set(&mut self, o: &Thing, order: &str, what: Obj) {
        let at = self.0.iter().position(|(who, _)| Rc::ptr_eq(who, o)).unwrap_or_else(|| {
            self.0.push((o.clone(), Orders::new()));
            self.0.len() - 1
        });
        self.0[at].1.insert(order.to_string(), what);
    }

    pub fn aim(&mut self, o: &Thing, order: &str, target: &Thing) {
        self.set(o, order, fields(&[("id", Val::str(id_of(target)))]));
    }

    pub fn walk(&mut self, o: &Thing, direction: u8) {
        self.set(o, "move", fields(&[("direction", Val::Num(direction as f64))]));
    }
}

pub fn fields(all: &[(&'static str, Val)]) -> Obj {
    let mut o = Obj::new();
    for (key, value) in all {
        o.set(Atom::new(key), value.clone());
    }
    o
}

// ---- finding a way ----

thread_local! {
    static FINDER: RefCell<(PathFinder, PfTerrain)> = RefCell::new((PathFinder::new(), PfTerrain::new()));
}

/// How a creature looks for its way. A cost matrix holds a cost per tile at `x * 50 + y`.
#[derive(Clone, Copy, Default)]
pub struct Way<'w> {
    pub ignores_roads: bool,
    pub ignores_creeps: bool,
    pub ignores_destructible: bool,
    /// These objects' tiles count as open ground.
    pub open: &'w [Thing],
    /// Replaces the costs that follow from the objects in the room.
    pub costs: Option<&'w [u8]>,
    pub range: i32,
    /// How many ticks a path is kept; 5 when it is not set.
    pub keeps: Option<f64>,
}

const DESTRUCTIBLE: &[&str] = &[
    "constructedWall", "rampart", "spawn", "extension", "link", "storage", "observer", "tower", "powerBank",
    "powerSpawn", "lab", "terminal",
];

fn costs(s: &Scope, creep: &Thing, way: &Way) -> Vec<u8> {
    let mut costs = vec![0u8; 2500];
    let mut set = |o: &Thing, cost: u8| {
        let (x, y) = pos(o);
        if let Some(tile) = costs.get_mut((x * 50 + y).max(0) as usize) {
            *tile = cost;
        }
    };
    for (_, o) in s.objects.iter() {
        let kind = o.get("type");
        let kind = kind.as_str().unwrap_or("");
        let is_ignored = way.ignores_destructible && DESTRUCTIBLE.contains(&kind) || way.ignores_creeps && kind == "creep";
        let blocks = (is_obstacle_type(kind) || kind == "portal") && !is_ignored;
        let shuts_out = || kind == "rampart" && !truthy(&o.get("isPublic")) && !same_owner(o, creep);
        let is_own_site =
            || kind == "constructionSite" && same_owner(o, creep) && is_obstacle_type(&text(o, "structureType"));
        if blocks || !way.ignores_destructible && (shuts_out() || is_own_site()) {
            set(o, 255);
        }
        // Also on a tile that something blocks: that is what the official matrix does.
        if !way.ignores_roads && kind == "road" {
            set(o, 1);
        }
    }
    way.open.iter().for_each(|o| set(o, 0));
    costs
}

/// The steps from the creep to within range of one of the goals, or away from all of them.
fn find_path(s: &Scope, creep: &Thing, goals: &[(Tile, i32)], way: &Way, flees: bool) -> Vec<Tile> {
    let Ok(here) = pathfinder::parse_room_name(s.room) else { return Vec::new() };
    let world = |(x, y): Tile| WorldPos::new(here.xx as u32 * 50 + x as u32, here.yy as u32 * 50 + y as u32);
    let goals: Vec<Goal> = goals.iter().map(|(at, range)| Goal { pos: world(*at), range: *range as u32 }).collect();
    let (plain_cost, swamp_cost) = if way.ignores_roads { (1, 5) } else { (2, 10) };
    let options = SearchOptions { plain_cost, swamp_cost, max_rooms: 1, flee: flees, ..Default::default() };
    let matrix = way.costs.map_or_else(|| costs(s, creep, way), <[u8]>::to_vec);
    let mut look = |room: MapPos| {
        Ok(if room == here { RoomCbResult::CostMatrix(matrix.clone()) } else { RoomCbResult::Blocked })
    };
    FINDER.with(|finder| {
        let (finder, terrain) = &mut *finder.borrow_mut();
        terrain.set_room(here, s.terrain.packed.clone());
        let found = finder.search(terrain, world(pos(creep)), &goals, options, Some(&mut look), || false);
        let steps = found.map(|f| f.path).unwrap_or_default();
        steps.iter().map(|at| ((at.xx % 50) as i32, (at.yy % 50) as i32)).collect()
    })
}

fn direction(dx: i32, dy: i32) -> Option<u8> {
    let (far_x, far_y) = (dx.abs() > dy.abs() * 2, dy.abs() > dx.abs() * 2);
    Some(match (far_x, far_y, dx > 0, dy > 0) {
        (true, _, true, _) => 3,
        (true, _, false, _) => 7,
        (_, true, _, true) => 5,
        (_, true, _, false) => 1,
        _ if dx == 0 || dy == 0 => return None,
        (_, _, true, true) => 4,
        (_, _, true, false) => 2,
        (_, _, false, true) => 6,
        (_, _, false, false) => 8,
    })
}

pub fn distance(a: Tile, b: Tile) -> i32 {
    (a.0 - b.0).abs().max((a.1 - b.1).abs())
}

fn pack((x, y): Tile) -> char {
    char::from_u32(32 + ((x as u32) << 6 | y as u32)).unwrap_or(' ')
}

fn unpack(packed: char) -> Tile {
    let n = (packed as u32).saturating_sub(32);
    ((n >> 6 & 0x3f) as i32, (n & 0x3f) as i32)
}

/// The step away from everyone closer than `reach`.
pub fn flee(s: &Scope, creep: &Thing, from: &[Thing], reach: i32) -> Option<u8> {
    let danger: Vec<(Tile, i32)> = from.iter().map(|o| (pos(o), reach)).collect();
    let (x, y) = pos(creep);
    let next = *find_path(s, creep, &danger, &Way::default(), true).first()?;
    direction(next.0 - x, next.1 - y)
}

/// The next step towards the target. The path is kept on the creep, in `memory_move`.
pub fn move_to(s: &Scope, creep: &Thing, target: Tile, way: &Way) -> Option<u8> {
    if distance(pos(creep), target) <= way.range {
        return None;
    }
    let dest = pack(target).to_string();
    let kept = creep.get("memory_move");
    let since = kept.get("time");
    let is_fresh = truthy(&since)
        && kept.get("dest").as_str() == Some(dest.as_str())
        && s.now() <= crate::live::to_number(&since) + way.keeps.unwrap_or(5.0);
    let memory = child(creep, "memory_move");
    if !is_fresh {
        let path: String = find_path(s, creep, &[(target, way.range)], way, false).into_iter().map(pack).collect();
        memory.set(atom!("dest"), V::str(dest));
        memory.set(atom!("path"), V::str(path));
        put(&memory, atom!("time"), s.now());
    }
    let step = next_step(creep, &text(&memory, "path"))?;
    put(&memory, atom!("lastMove"), s.now());
    Some(step)
}

fn next_step(creep: &Thing, path: &str) -> Option<u8> {
    let here = pos(creep);
    let tiles: Vec<Tile> = path.chars().map(unpack).collect();
    let next = match tiles.iter().position(|t| *t == here) {
        Some(i) => *tiles.get(i + 1)?,
        None => *tiles.first().filter(|first| distance(here, **first) <= 1)?,
    };
    direction(next.0 - here.0, next.1 - here.1)
}

/// Moves, and asks a creep of the same side that rests in the way to change places.
pub fn walk_to(s: &Scope, creep: &Thing, target: Tile, way: &Way, wishes: &mut Wishes) {
    let Some(step) = move_to(s, creep, target, way) else { return };
    let Some((dx, dy)) = crate::common::offsets_by_direction(step) else { return };
    let (x, y) = pos(creep);
    let ahead = s.objects.near(x + dx, y + dy).into_iter().find(|o| is(o, "creep") && same_owner(o, creep));
    if let Some(ahead) = ahead {
        let last = num(&child_or_none(&ahead), "lastMove");
        if !truthy(&ahead.get("memory_move")) || last > 0.0 && last + 1.0 < s.now() {
            if let Some(back) = direction(-dx, -dy) {
                wishes.walk(&ahead, back);
            }
            let memory = child(&ahead, "memory_move");
            for key in [atom!("dest"), atom!("time"), atom!("path")] {
                memory.set(key, V::Null);
            }
            put(&memory, atom!("lastMove"), s.now());
        }
    }
    wishes.walk(creep, step);
}

fn child_or_none(o: &Thing) -> Thing {
    match o.get("memory_move") {
        V::Obj(memory) => memory,
        _ => crate::live::Node::empty(),
    }
}

/// The one of `objects` that the creep reaches first. Of several around the end of the path the
/// last one counts.
pub fn closest(s: &Scope, creep: &Thing, objects: &[Thing], way: &Way) -> Option<Thing> {
    if let Some(here) = objects.iter().find(|o| range(o, creep) == 0) {
        return Some(here.clone());
    }
    if objects.is_empty() {
        return None;
    }
    let goals: Vec<(Tile, i32)> = objects.iter().map(|o| (pos(o), 1)).collect();
    let end = find_path(s, creep, &goals, way, false).last().copied().unwrap_or(pos(creep));
    objects.iter().rfind(|o| distance(pos(o), end) <= 1).cloned()
}

/// The first of the things with the lowest value.
pub fn lowest(all: &[Thing], value: impl Fn(&Thing) -> f64) -> Option<&Thing> {
    all.iter().min_by(|a, b| value(a).total_cmp(&value(b)))
}

// ---- source keepers ----

pub fn keeper(s: &Scope, creep: &Thing, wishes: &mut Wishes) {
    let known = creep.get("memory_sourceId").as_str().and_then(|id| s.objects.get(id));
    let guarded = known.or_else(|| {
        let all = s.objects.iter().map(|(_, o)| o);
        let found = all.filter(|o| is_any(o, &["source", "mineral"])).find(|o| range(creep, o) <= 5)?.clone();
        creep.set(atom!("memory_sourceId"), V::str(id_of(&found)));
        Some(found)
    });
    if let Some(guarded) = guarded.filter(|o| range(creep, o) > 1) {
        match move_to(s, creep, pos(&guarded), &Way { range: 1, keeps: Some(50.0), ..Default::default() }) {
            Some(step) => wishes.walk(creep, step),
            None => creep.set(atom!("memory_move"), V::Null),
        }
    }
    let is_prey = |o: &Thing| {
        is_any(o, &["creep", "powerCreep"]) && !matches!(owner_of(o).as_deref(), Some(INVADER | KEEPER))
    };
    let near: Vec<Thing> =
        s.objects.iter().map(|(_, o)| o).filter(|o| is_prey(o) && range(creep, o) <= 3).cloned().collect();
    let beside: Vec<Thing> = near.iter().filter(|o| range(creep, o) <= 1).cloned().collect();
    if let Some(target) = lowest(&beside, |o| num(o, "hits")) {
        wishes.aim(creep, "attack", target);
    }
    if let Some(target) = lowest(&near, |o| num(o, "hits")) {
        let mass: f64 = near.iter().map(|o| [10.0, 10.0, 4.0, 1.0][range(creep, o) as usize]).sum();
        if mass > 13.0 {
            wishes.set(creep, "rangedMassAttack", Obj::new());
        } else {
            wishes.aim(creep, "rangedAttack", target);
        }
    }
}

// ---- invaders ----

/// The room as one side sees it.
pub struct Sides {
    pub own: Vec<Thing>,
    pub hostile: Vec<Thing>,
    pub walls: Vec<Thing>,
}

impl Sides {
    pub fn of(s: &Scope, user: Option<String>) -> Self {
        let mut sides = Self { own: Vec::new(), hostile: Vec::new(), walls: Vec::new() };
        for (_, o) in s.objects.iter() {
            if is(o, "creep") && !is_busy_spawning(o) || is(o, "powerCreep") {
                let owner = owner_of(o);
                if owner == user {
                    sides.own.push(o.clone());
                } else if owner.as_deref() != Some(KEEPER) {
                    sides.hostile.push(o.clone());
                }
            } else if is_any(o, &["rampart", "constructedWall"]) {
                sides.walls.push(o.clone());
            }
        }
        sides
    }
}

fn can(creep: &Thing, part: &str) -> bool {
    live_parts(creep, part) > 0.0
}

pub fn invader(s: &Scope, creep: &Thing, sides: &Sides, wishes: &mut Wishes) {
    if has_part(creep, "heal") {
        heal(s, creep, sides, wishes);
    } else {
        raid(s, creep, sides, wishes);
    }
    if can(creep, "ranged_attack") {
        let near: Vec<Thing> = sides.hostile.iter().filter(|o| range(creep, o) <= 3).cloned().collect();
        if let Some(target) = lowest(&near, |o| num(o, "hits")) {
            wishes.aim(creep, "rangedAttack", target);
        }
    }
}

fn keep_away(s: &Scope, creep: &Thing, reach: i32, sides: &Sides, wishes: &mut Wishes) -> bool {
    let near: Vec<Thing> = sides.hostile.iter().filter(|o| range(creep, o) < reach).cloned().collect();
    let step = if near.is_empty() { None } else { flee(s, creep, &near, reach) };
    if let Some(step) = step {
        wishes.walk(creep, step);
    }
    step.is_some()
}

fn heal(s: &Scope, creep: &Thing, sides: &Sides, wishes: &mut Wishes) {
    let hurt = |o: &Thing| num(o, "hitsMax") - num(o, "hits");
    let is_me = |o: &Thing| id_of(o) == id_of(creep);
    let near: Vec<Thing> = sides.own.iter().filter(|o| range(creep, o) <= 3).cloned().collect();
    if let Some(patient) = lowest(&near, |o| -hurt(o)) {
        wishes.aim(creep, if range(creep, patient) <= 1 { "heal" } else { "rangedHeal" }, patient);
    }
    let others = |wanted: &dyn Fn(&Thing) -> bool| -> Vec<Thing> {
        sides.own.iter().filter(|o| wanted(o)).cloned().collect()
    };
    let beside = Way { range: 1, ..Default::default() };
    if num(creep, "hits") < num(creep, "hitsMax") / 2.0 {
        if !keep_away(s, creep, 4, sides, wishes) {
            let healers = others(&|o| !is_me(o) && can(o, "heal"));
            let step = closest(s, creep, &healers, &Way::default()).and_then(|o| move_to(s, creep, pos(&o), &beside));
            if let Some(step) = step {
                wishes.walk(creep, step);
            }
        }
        return;
    }
    let mut target = closest(s, creep, &others(&|o| hurt(o) > 0.0), &Way::default());
    if target.is_none() {
        if keep_away(s, creep, 4, sides, wishes) {
            return;
        }
        target = closest(s, creep, &others(&|o| !is_me(o) && !can(o, "heal")), &Way::default());
    }
    let Some(target) = target else {
        return wishes.set(creep, "suicide", Obj::new());
    };
    let ((x, y), (tx, ty)) = (pos(creep), pos(&target));
    let step = if range(creep, &target) <= 1 { direction(tx - x, ty - y) } else { move_to(s, creep, (tx, ty), &beside) };
    if let Some(step) = step {
        wishes.walk(creep, step);
    }
}

fn raid(s: &Scope, creep: &Thing, sides: &Sides, wishes: &mut Wishes) {
    let fights = can(creep, "attack");
    if !fights && can(creep, "ranged_attack") && keep_away(s, creep, 3, sides, wishes) {
        return;
    }
    let off_road = Way { ignores_roads: true, ..Default::default() };
    let mut target = None;
    if num(creep, "hits") < num(creep, "hitsMax") / 2.0 && !fights {
        let healers: Vec<Thing> = sides.own.iter().filter(|o| can(o, "heal")).cloned().collect();
        target = closest(s, creep, &healers, &off_road).filter(|healer| {
            let step = move_to(s, creep, pos(healer), &off_road);
            step.map(|step| wishes.walk(creep, step)).is_some()
        });
    }
    if fights {
        if let Some(near) = sides.hostile.iter().find(|o| range(creep, o) <= 1) {
            wishes.aim(creep, "attack", near);
        }
    }
    // First around everything, then as if ramparts were open, then straight through.
    let through = Way { ignores_destructible: true, ..off_road };
    for way in [Way { ignores_creeps: true, ..off_road }, Way { open: &sides.walls, ..off_road }, through] {
        if target.is_some() {
            break;
        }
        target = closest(s, creep, &sides.hostile, &way);
        if let Some(found) = target.as_ref().filter(|t| fights || range(creep, t) > 3) {
            if let Some(step) = move_to(s, creep, pos(found), &way) {
                wishes.walk(creep, step);
            }
        }
    }
    let Some(target) = target else {
        let is_shut_off = |o: &Thing| {
            let way = find_path(s, creep, &[(pos(o), 0)], &Way::default(), false);
            // The spawn itself is in the way, so a path that ends beside it is as good as one that
            // reaches it.
            !way.last().map_or(range(creep, o) == 1, |end| distance(*end, pos(o)) <= 1)
        };
        let goal = s.all("spawn").into_iter().find(is_shut_off);
        match goal {
            None if s.room_owner().is_some() => wishes.set(creep, "suicide", Obj::new()),
            None => {}
            Some(goal) => {
                if let Some(step) = move_to(s, creep, pos(&goal), &through) {
                    wishes.walk(creep, step);
                }
            }
        }
        return;
    };
    wishes.aim(creep, "attack", &target);
    if !fights && !can(creep, "work") {
        return;
    }
    let Some(first) = child_or_none(creep).get("path").as_str().and_then(|path| path.chars().next()) else { return };
    let (x, y) = unpack(first);
    let is_built = |o: &Thing| !is(o, "spawn") && construction_cost(&text(o, "type")).is_some();
    if let Some(barrier) = s.objects.near(x, y).into_iter().find(is_built) {
        if can(creep, "ranged_attack") {
            wishes.aim(creep, "rangedAttack", &barrier);
        }
        wishes.aim(creep, if can(creep, "work") { "dismantle" } else { "attack" }, &barrier);
    }
}
