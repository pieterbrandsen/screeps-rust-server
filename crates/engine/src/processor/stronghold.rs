// mirror: @screeps/engine/src/processor/intents/invader-core/*.js
// mirror: @screeps/engine/src/processor/intents/invader-core/stronghold/*.js
//! Invader cores: what a core decides for itself, its towers and its defenders, what it can do, and
//! what it leaves when it falls. `cron::strongholds` puts the cores in the world.

use crate::atom;
use crate::constants::*;
use crate::doc::{Atom, Obj, Val};
use crate::live::{truthy, Node, V};
use crate::processor::creeps::Orders;
use crate::processor::npc::{closest, distance, fields, flee, lowest, walk_to, Tile, Way, Wishes};
use crate::processor::rules;
use crate::processor::scope::*;
use std::collections::BTreeMap;

/// The room as the core sees it.
struct Fort {
    core: Thing,
    level: usize,
    defenders: Vec<Thing>,
    hostiles: Vec<Thing>,
    towers: Vec<Thing>,
    ramparts: Vec<Thing>,
    worn_roads: Vec<Thing>,
    /// Where the coordinated defenders have to stand, by `50 * x + y`.
    posts: BTreeMap<i32, Thing>,
}

pub fn decide(s: &mut Scope, core: &Thing, wishes: &mut Wishes) {
    let mut fort = Fort {
        core: core.clone(),
        level: num(core, "level").clamp(0.0, 5.0) as usize,
        defenders: Vec::new(),
        hostiles: Vec::new(),
        towers: Vec::new(),
        ramparts: Vec::new(),
        worn_roads: Vec::new(),
        posts: BTreeMap::new(),
    };
    for (_, o) in s.objects.iter() {
        let is_ours = same_owner(o, core);
        if is_any(o, &["creep", "powerCreep"]) {
            if is_busy_spawning(o) {
            } else if is_ours {
                fort.defenders.push(o.clone());
            } else if owner_of(o).as_deref() != Some(KEEPER) {
                fort.hostiles.push(o.clone());
            }
        } else if is(o, "tower") && is_ours {
            fort.towers.push(o.clone());
        } else if is(o, "rampart") && is_ours {
            fort.ramparts.push(o.clone());
        } else if is(o, "road") && text(o, "strongholdId") == text(core, "strongholdId") && is_hurt(o) {
            fort.worn_roads.push(o.clone());
        }
    }
    hold_controller(s, core, wishes);
    if num(core, "deployTime") > 0.0 {
        return deploy(s, &fort);
    }
    let behavior = text(core, "strongholdBehavior");
    let fills_towers = fill_tower(s, &fort, wishes);
    if !fills_towers && !matches!(behavior.as_str(), "" | "default" | "bunker3") {
        fill_defender(&fort, wishes);
    }
    if matches!(behavior.as_str(), "bunker2" | "bunker3" | "bunker4" | "bunker5") {
        if !truthy(&core.get("population")) {
            let crew = crew(s, &behavior);
            core.set(atom!("population"), V::arr(crew));
        }
        if behavior == "bunker5" {
            expect_nukes(s, &fort);
        }
        if matches!(behavior.as_str(), "bunker4" | "bunker5") {
            fort.posts = posts(&fort);
        }
        keep_crew(s, &fort, wishes);
    }
    if matches!(behavior.as_str(), "bunker4" | "bunker5") {
        maintain(&mut fort, wishes);
        strike_hardest(s, &fort, wishes);
    } else {
        strike_closest(&fort, wishes);
    }
}

fn is_hurt(o: &Thing) -> bool {
    num(o, "hits") < num(o, "hitsMax")
}

fn is_covered(fort: &Fort, o: &Thing) -> bool {
    fort.ramparts.iter().any(|r| range(r, o) == 0)
}

fn hold_controller(s: &Scope, core: &Thing, wishes: &mut Wishes) {
    let Some(controller) = &s.controller else { return };
    let holder = controller.get("reservation").get("user");
    if same_owner(controller, core) {
        if num(controller, "downgradeTime") - s.now() < INVADER_CORE_CONTROLLER_DOWNGRADE - 25.0 {
            wishes.aim(core, "upgradeController", controller);
        }
    } else if holder.as_str().is_none_or(|user| Some(user) == owner_of(core).as_deref()) {
        wishes.aim(core, "reserveController", controller);
    } else {
        wishes.aim(core, "attackController", controller);
    }
}

// ---- unfolding ----

fn effect(kind: f64, ends: f64, duration: f64) -> V {
    V::Obj(object_from(vec![
        ("effect", V::Num(kind)),
        ("power", V::Num(kind)),
        ("endTime", V::Num(ends)),
        ("duration", V::Num(duration)),
    ]))
}

/// Puts the stronghold around a core whose waiting time is over.
fn deploy(s: &mut Scope, fort: &Fort) {
    let core = &fort.core;
    if num(core, "deployTime") > s.now() + 1.0 {
        return;
    }
    let duration = (STRONGHOLD_DECAY_TICKS * (0.9 + s.dice() * 0.2)).round();
    let ends = s.now() + duration;
    let collapse = || effect(EFFECT_COLLAPSE_TIMER, ends, duration);
    let mut now_working: Vec<V> = effects(core).into_iter().map(V::Obj).collect();
    now_working.push(collapse());
    core.set(atom!("effects"), V::arr(now_working));
    core.set(atom!("deployTime"), V::Null);
    put(core, atom!("decayTime"), ends);
    put(core, atom!("hits"), INVADER_CORE_HITS);
    put(core, atom!("hitsMax"), INVADER_CORE_HITS);
    for rampart in &fort.ramparts {
        s.remove(rampart);
    }
    let Some(plan) = rules::stronghold(&text(core, "templateName")) else { return };
    let (cx, cy) = pos(core);
    for part in plan.structures {
        let (x, y) = (cx + part.dx, cy + part.dy);
        clear_tile(s, x, y);
        let o = object_from(vec![
            ("type", V::str(part.kind)),
            ("x", V::Num(x as f64)),
            ("y", V::Num(y as f64)),
            ("room", core.get("room")),
            ("strongholdId", core.get("strongholdId")),
            ("decayTime", V::Num(ends)),
            ("effects", V::arr(vec![collapse()])),
        ]);
        let set = |hits: f64, max: f64| {
            put(&o, atom!("hits"), hits);
            put(&o, atom!("hitsMax"), max);
        };
        match part.kind {
            "rampart" => {
                set(STRONGHOLD_RAMPART_HITS[plan.reward_level], rampart_hits_max(8));
                put(&o, atom!("hitsTarget"), STRONGHOLD_RAMPART_HITS[fort.level]);
                put(&o, atom!("nextDecayTime"), ends);
                o.set(atom!("user"), core.get("user"));
            }
            "tower" => {
                set(TOWER_HITS.get(), TOWER_HITS.get());
                put(&child(&o, "store"), atom!("energy"), TOWER_CAPACITY.get());
                put(&child(&o, "storeCapacityResource"), atom!("energy"), TOWER_CAPACITY.get());
                o.set(atom!("user"), core.get("user"));
            }
            "container" => {
                set(CONTAINER_HITS.get(), CONTAINER_HITS.get());
                put(&o, atom!("nextDecayTime"), ends);
                put(&o, atom!("storeCapacity"), 0.0);
                o.set(atom!("notifyWhenAttacked"), V::Bool(false));
                let (goods, amount) = rules::container_rewards(plan.reward_level);
                o.set(atom!("store"), reward(s, &goods, amount, 3));
            }
            "road" => {
                set(ROAD_HITS, ROAD_HITS);
                put(&o, atom!("nextDecayTime"), ends);
                o.set(atom!("notifyWhenAttacked"), V::Bool(false));
            }
            _ => continue,
        }
        s.make_standing(o);
    }
}

fn clear_tile(s: &mut Scope, x: i32, y: i32) {
    for o in s.objects.near(x, y) {
        if truthy(&o.get("strongholdId")) {
            continue;
        }
        if is(&o, "creep") {
            s.die(&o, CREEP_CORPSE_RATE.get(), None);
        } else if is(&o, "powerCreep") {
            put(&o, atom!("hits"), 0.0);
        } else if is(&o, "constructionSite") {
            s.remove(&o);
            if num(&o, "progress") > 1.0 {
                s.drop_on_tile(x, y, (num(&o, "progress") / 2.0).floor(), "energy");
            }
        } else if construction_cost(&text(&o, "type")).is_some() {
            s.destroy(&o, None);
        }
    }
}

/// The official `utils.calcReward`: goods worth about `worth` together, of at most `kinds` kinds.
fn reward(s: &mut Scope, goods: &[(&'static str, f64)], worth: f64, kinds: usize) -> V {
    let mut order: Vec<usize> = (0..goods.len()).collect();
    s.shuffle(&mut order);
    order.truncate(kinds);
    let store = Node::empty();
    let mut so_far = 0.0;
    for (i, at) in order.iter().enumerate() {
        let is_last = i + 1 == order.len();
        // The official rule prices the last kind as if the goods were not shuffled.
        let price = if is_last { goods[i].1 } else { goods[*at].1 };
        let share = if is_last { 1.0 } else { s.dice() };
        let amount = (share * (worth - so_far) / price).round().max(0.0);
        so_far += amount * price;
        put(&store, Atom::new(goods[*at].0), amount);
    }
    V::Obj(store)
}

// ---- the crew ----

type Body = &'static [(&'static str, usize, Option<&'static str>)];

fn body_of(name: &str) -> Body {
    match name {
        "fortifier" => &[("work", 15, Some("XLH2O")), ("carry", 15, None), ("move", 15, None)],
        "weakDefender" => &[("attack", 15, None), ("move", 15, None)],
        "fullDefender" => &[("attack", 25, None), ("move", 25, None)],
        "boostedDefender" => &[("attack", 25, Some("UH2O")), ("move", 25, None)],
        "boostedRanger" => &[("ranged_attack", 25, Some("KHO2")), ("move", 25, None)],
        "fullBoostedMelee" => &[("attack", 44, Some("XUH2O")), ("move", 6, Some("XZHO2"))],
        "fullBoostedRanger" => &[("ranged_attack", 44, Some("XKHO2")), ("move", 6, Some("XZHO2"))],
        _ => &[],
    }
}

fn crew(s: &mut Scope, behavior: &str) -> Vec<V> {
    let repeat = |member: (&'static str, &'static str), n: usize| std::iter::repeat_n(member, n);
    let fortifier = ("fortifier", "fortifier");
    let mut deck: Vec<(&str, &str)> = match behavior {
        "bunker2" => vec![("weakDefender", "simple-melee")],
        "bunker3" => vec![("fullDefender", "simple-melee"); 2],
        "bunker4" => std::iter::once(fortifier)
            .chain(repeat(("boostedDefender", "coordinated"), 4))
            .chain(repeat(("boostedRanger", "coordinated"), 3))
            .collect(),
        _ => std::iter::once(fortifier)
            .chain(repeat(("fullBoostedMelee", "coordinated"), 7))
            .chain(repeat(("fullBoostedRanger", "coordinated"), 9))
            .collect(),
    };
    if behavior == "bunker4" {
        s.shuffle(&mut deck);
        deck.truncate(4);
    } else if behavior == "bunker5" {
        s.shuffle(&mut deck);
        s.shuffle(&mut deck);
        deck.truncate(8);
        deck.insert(0, fortifier);
    }
    let member = |(body, behavior)| V::Obj(object_from(vec![("body", V::str(body)), ("behavior", V::str(behavior))]));
    deck.into_iter().map(member).collect()
}

fn keep_crew(s: &Scope, fort: &Fort, wishes: &mut Wishes) {
    let core = &fort.core;
    let population = match core.get("population") {
        V::Arr(all) => all.borrow().iter().filter_map(|m| m.as_obj().cloned()).collect(),
        V::Obj(all) => all.keys().iter().filter_map(|k| all.get(k.as_str()).as_obj().cloned()).collect(),
        _ => Vec::new(),
    };
    let mut is_busy = is_busy_spawning(core);
    for (i, member) in population.iter().enumerate() {
        let name = format!("defender{i}");
        if let Some(creep) = fort.defenders.iter().find(|d| text(d, "name") == name) {
            match text(member, "behavior").as_str() {
                "simple-melee" => chase(s, fort, creep, wishes),
                "fortifier" => fortify(s, fort, creep, wishes),
                "coordinated" => take_posts(s, fort, wishes),
                _ => {}
            }
        } else if !is_busy {
            is_busy = true;
            let parts = || body_of(member.get("body").as_str().unwrap_or("")).iter();
            let kinds = parts().flat_map(|(kind, n, _)| std::iter::repeat_n(Val::str(*kind), *n)).collect();
            let boost = |b: &Option<&'static str>| b.map_or(Val::Null, Val::str);
            let boosts = parts().flat_map(|(_, n, b)| std::iter::repeat_n(boost(b), *n)).collect();
            let order = [("name", Val::str(name)), ("body", Val::Arr(kinds)), ("boosts", Val::Arr(boosts))];
            wishes.set(core, "createCreep", fields(&order));
        }
    }
}

/// With an enemy in the room the defenders stay under their ramparts.
fn safe_costs(s: &Scope, fort: &Fort) -> Option<Vec<u8>> {
    if fort.hostiles.is_empty() {
        return None;
    }
    let mut costs = vec![255u8; 2500];
    let index = |o: &Thing| (pos(o).0 * 50 + pos(o).1) as usize;
    for rampart in &fort.ramparts {
        costs[index(rampart)] = 1;
    }
    for (_, o) in s.objects.iter() {
        if !is(o, "creep") && is_obstacle_type(&text(o, "type")) {
            costs[index(o)] = 255;
        }
    }
    Some(costs)
}

fn chase(s: &Scope, fort: &Fort, creep: &Thing, wishes: &mut Wishes) {
    let costs = safe_costs(s, fort);
    let way = Way { costs: costs.as_deref(), ..Default::default() };
    let Some(target) = closest(s, creep, &fort.hostiles, &way) else { return };
    if range(creep, &target) <= 1 {
        wishes.aim(creep, "attack", &target);
    } else {
        walk_to(s, creep, pos(&target), &way, wishes);
    }
}

fn fortify(s: &Scope, fort: &Fort, creep: &Thing, wishes: &mut Wishes) {
    let is_weak = |r: &&Thing| num(r, "hits") < num(r, "hitsTarget");
    let weak: Vec<&Thing> = fort.ramparts.iter().filter(is_weak).collect();
    let Some(first) = weak.first().filter(|_| stored(creep, "energy") > 0.0) else { return };
    if range(creep, first) <= 3 {
        return wishes.aim(creep, "repair", first);
    }
    let costs = safe_costs(s, fort);
    walk_to(s, creep, pos(first), &Way { range: 3, costs: costs.as_deref(), ..Default::default() }, wishes);
    if let Some(near) = weak.iter().find(|r| range(creep, r) <= 3) {
        wishes.aim(creep, "repair", near);
    }
}

/// Every coordinated defender runs this for the whole crew, as in the official game.
fn take_posts(s: &Scope, fort: &Fort, wishes: &mut Wishes) {
    let costs = safe_costs(s, fort);
    let way = Way { costs: costs.as_deref(), ..Default::default() };
    for (post, creep) in &fort.posts {
        let at = (post / 50, post % 50);
        if pos(creep) != at {
            walk_to(s, creep, at, &way, wishes);
        }
    }
    if is_busy_spawning(&fort.core) {
        let has_post = |d: &Thing| fort.posts.values().any(|c| id_of(c) == id_of(d));
        // The first one that can makes room for the next defender.
        let core = std::slice::from_ref(&fort.core);
        for creep in fort.defenders.iter().filter(|d| !has_post(d) && range(d, &fort.core) == 1) {
            if let Some(step) = flee(s, creep, core, 2) {
                return wishes.walk(creep, step);
            }
        }
    }
}

fn posts(fort: &Fort) -> BTreeMap<i32, Thing> {
    let near = |reach: i32, taken: &[Tile]| {
        let mut spots: Vec<Tile> = Vec::new();
        for hostile in &fort.hostiles {
            for rampart in fort.ramparts.iter().filter(|r| range(hostile, r) <= reach) {
                let at = pos(rampart);
                if !spots.contains(&at) && !taken.contains(&at) {
                    spots.push(at);
                }
            }
        }
        spots
    };
    let with = |part: &str| fort.defenders.iter().filter(|d| has_part(d, part)).cloned().collect::<Vec<_>>();
    let beside = near(1, &[]);
    let in_reach = near(3, &beside);
    let mut posts = spread(&beside, with("attack"));
    posts.extend(spread(&in_reach, with("ranged_attack")));
    posts
}

/// Gives each defender a tile, far from the tiles that are already taken.
fn spread(tiles: &[Tile], defenders: Vec<Thing>) -> BTreeMap<i32, Thing> {
    let mut open: Vec<(Tile, i32)> = tiles.iter().map(|t| (*t, 100)).collect();
    let mut posts = BTreeMap::new();
    for creep in defenders.into_iter().take(tiles.len()) {
        let heaviest = open.iter().map(|(_, weight)| *weight).max().unwrap_or(0);
        let Some(i) = open.iter().position(|(_, weight)| *weight == heaviest) else { break };
        let (at, _) = open.remove(i);
        posts.insert(50 * at.0 + at.1, creep);
        let count = open.len() as i32;
        for (tile, weight) in &mut open {
            *weight -= (count - distance(*tile, at)).max(0);
        }
    }
    posts
}

// ---- energy and repairs ----

fn fill_tower(s: &mut Scope, fort: &Fort, wishes: &mut Wishes) -> bool {
    const CHANCE: [f64; 6] = [0.0, 0.01, 0.1, 0.3, 1.0, 1.0];
    let is_low = |t: &&Thing| stored(t, "energy") <= 2.0 * TOWER_ENERGY_COST.get() && is_covered(fort, t);
    let low: Vec<Thing> = fort.towers.iter().filter(is_low).cloned().collect();
    let Some(tower) = lowest(&low, |t| stored(t, "energy")) else { return false };
    if CHANCE[fort.level] < s.dice() {
        return false;
    }
    let capacity = num(&child(tower, "storeCapacityResource"), "energy");
    hand_over(&fort.core, tower, capacity - stored(tower, "energy"), wishes);
    true
}

fn fill_defender(fort: &Fort, wishes: &mut Wishes) {
    let is_low = |c: &&Thing| {
        let capacity = num(c, "storeCapacity");
        capacity > 0.0 && 2.0 * stored(c, "energy") <= capacity
    };
    let low: Vec<Thing> = fort.defenders.iter().filter(is_low).cloned().collect();
    if let Some(creep) = lowest(&low, |c| stored(c, "energy")) {
        hand_over(&fort.core, creep, num(creep, "storeCapacity") - stored(creep, "energy"), wishes);
    }
}

fn hand_over(core: &Thing, to: &Thing, amount: f64, wishes: &mut Wishes) {
    wishes.set(core, "transfer", fields(&[("id", Val::str(id_of(to))), ("amount", Val::Num(amount))]));
}

/// The first tower heals or repairs instead of shooting.
fn maintain(fort: &mut Fort, wishes: &mut Wishes) {
    if fort.towers.is_empty() {
        return;
    }
    let patient = fort.defenders.iter().find(|d| is_hurt(d) && is_covered(fort, d)).cloned();
    let has_covered_road = fort.worn_roads.iter().any(|r| is_covered(fort, r));
    if let Some(patient) = patient {
        wishes.aim(&fort.towers.remove(0), "heal", &patient);
    } else if has_covered_road {
        wishes.aim(&fort.towers.remove(0), "repair", &fort.worn_roads[0]);
    }
}

/// Ramparts that a nuke is going to hit are built up to survive it.
fn expect_nukes(s: &Scope, fort: &Fort) {
    if s.time % 10 != 0 {
        return;
    }
    let nukes = s.all("nuke");
    for rampart in &fort.ramparts {
        let (x, y) = pos(rampart);
        if s.at(x, y, "container").is_some() {
            continue;
        }
        let expected = |nuke: &Thing| match range(rampart, nuke) {
            0 => NUKE_DAMAGE_CENTRE,
            1 | 2 => NUKE_DAMAGE_AROUND,
            _ => 0.0,
        };
        let target = STRONGHOLD_RAMPART_HITS[fort.level] + nukes.iter().map(expected).sum::<f64>();
        if num(rampart, "hitsTarget") != target {
            put(rampart, atom!("hitsTarget"), target);
        }
    }
}

// ---- fighting ----

fn strike_closest(fort: &Fort, wishes: &mut Wishes) {
    if let Some(target) = lowest(&fort.hostiles, |c| range(c, &fort.core) as f64) {
        strike(fort, target, &fort.towers, wishes);
    }
}

/// Everything aims at the enemy that can be hurt most.
fn strike_hardest(s: &Scope, fort: &Fort, wishes: &mut Wishes) {
    let is_loaded = |t: &&Thing| stored(t, "energy") >= TOWER_ENERGY_COST.get();
    let towers: Vec<Thing> = fort.towers.iter().filter(is_loaded).cloned().collect();
    let damage = |enemy: &Thing| {
        let shots = towers.iter().map(|t| super::structures::tower_power(s, t, enemy, TOWER_POWER_ATTACK.get()));
        let blows = fort.defenders.iter().map(|d| {
            let reaches = |reach: i32, part: &str, action: &str, power: f64| {
                if range(d, enemy) <= reach { strength(d, part, action, power) } else { 0.0 }
            };
            reaches(3, "ranged_attack", "rangedAttack", RANGED_ATTACK_POWER.get()) + reaches(1, "attack", "attack", ATTACK_POWER.get())
        });
        shots.chain(blows).sum::<f64>()
    };
    if let Some(target) = lowest(&fort.hostiles, |enemy| -damage(enemy)) {
        strike(fort, target, &towers, wishes);
    }
}

fn strike(fort: &Fort, target: &Thing, towers: &[Thing], wishes: &mut Wishes) {
    for tower in towers {
        wishes.aim(tower, "attack", target);
    }
    for d in fort.defenders.iter().filter(|d| has_part(d, "attack") && range(d, target) == 1) {
        wishes.aim(d, "attack", target);
    }
    for d in fort.defenders.iter().filter(|d| has_part(d, "ranged_attack") && range(d, target) <= 3) {
        if range(d, target) == 1 {
            wishes.set(d, "rangedMassAttack", Obj::new());
        } else {
            wishes.aim(d, "rangedAttack", target);
        }
    }
}

// ---- what a core can do ----

pub fn core_orders(s: &mut Scope, core: &Thing, orders: &Orders) {
    if let Some(order) = orders.get("transfer") {
        transfer(s, core, order);
    }
    if let Some(order) = orders.get("createCreep") {
        create_creep(s, core, order);
    }
    let controller = |s: &Scope, name: &str| {
        let order = orders.get(name)?;
        s.target(order).filter(|t| is(t, "controller"))
    };
    if let Some(controller) = controller(s, "reserveController") {
        reserve(s, core, &controller);
    }
    if let Some(controller) = controller(s, "attackController") {
        attack(s, core, &controller);
    }
    if let Some(controller) = controller(s, "upgradeController") {
        upgrade(s, core, &controller);
    }
}

fn transfer(s: &mut Scope, core: &Thing, order: &Obj) {
    let Some(target) = s.target(order).filter(|t| is_any(t, &["tower", "creep"])) else { return };
    let holds = if is(&target, "creep") { total_stored(&target) } else { stored(&target, "energy") };
    let amount = order_num(order, "amount").min(capacity_for(&target, "energy") - holds);
    if amount > 0.0 {
        add_stored(&target, "energy", amount);
        s.log_at(core, "transferEnergy", &target);
        s.moved_goods(core, &target, "energy", amount);
    }
}

fn create_creep(s: &mut Scope, core: &Thing, order: &Obj) {
    let per_part = INVADER_CORE_CREEP_SPAWN_TIME[num(core, "level").clamp(0.0, 5.0) as usize];
    if per_part == 0.0 {
        return;
    }
    let listed = |key: &str| order.get(key).and_then(Val::as_arr).map_or(&[][..], |a| a);
    let boosts = listed("boosts");
    let mut body = Vec::new();
    for (i, kind) in listed("body").iter().take(MAX_CREEP_SIZE).enumerate() {
        let Some(kind) = kind.as_str().filter(|k| bodypart_cost(k).is_some()) else { continue };
        let part = object_from(vec![("type", V::str(kind)), ("hits", V::Num(100.0))]);
        if let Some(boost) = boosts.get(i).and_then(Val::as_str).filter(|b| rules::can_boost(kind, b)) {
            part.set(atom!("boost"), V::str(boost));
        }
        body.push(V::Obj(part));
    }
    let need = per_part * body.len() as f64;
    let hits = V::Num(body.len() as f64 * 100.0);
    let name = V::str(order_text(order, "name"));
    let creep = object_from(vec![
        ("strongholdId", core.get("strongholdId")),
        ("type", V::str("creep")),
        ("name", name.clone()),
        ("x", core.get("x")),
        ("y", core.get("y")),
        ("body", V::arr(body)),
        ("store", V::Obj(object_from(vec![("energy", V::Num(0.0))]))),
        ("room", core.get("room")),
        ("user", core.get("user")),
        ("hits", hits.clone()),
        ("hitsMax", hits),
        ("spawning", V::Bool(true)),
        ("fatigue", V::Num(0.0)),
        ("notifyWhenAttacked", V::Bool(false)),
        ("ageTime", core.get("decayTime")),
    ]);
    put(&creep, atom!("storeCapacity"), strength(&creep, "carry", "capacity", CARRY_CAPACITY.get()));
    s.make(creep);
    let spawning = vec![("name", name), ("needTime", V::Num(need)), ("spawnTime", V::Num(s.now() + need))];
    core.set(atom!("spawning"), V::Obj(object_from(spawning)));
}

fn reserve(s: &mut Scope, core: &Thing, controller: &Thing) {
    let holder = controller.get("reservation").get("user");
    if owner_of(controller).is_some() || holder.as_str().is_some_and(|u| Some(u) != owner_of(core).as_deref()) {
        return;
    }
    let ends = if holder.as_str().is_some() {
        num(&child(controller, "reservation"), "endTime")
    } else {
        s.now() + 1.0
    };
    let ends = ends + INVADER_CORE_CONTROLLER_POWER * CONTROLLER_RESERVE.get();
    if ends > s.now() + CONTROLLER_RESERVE_MAX.get() {
        return;
    }
    let reservation = child(controller, "reservation");
    reservation.set(atom!("user"), core.get("user"));
    put(&reservation, atom!("endTime"), ends);
    s.log_at(core, "reserveController", controller);
    let amount = V::Num(INVADER_CORE_CONTROLLER_POWER * CONTROLLER_RESERVE.get());
    s.event(EVENT_RESERVE_CONTROLLER, core, &[("amount", amount)]);
}

fn attack(s: &mut Scope, core: &Thing, controller: &Thing) {
    let is_reserved = controller.get("reservation").is_plain_obj();
    let is_owned = owner_of(controller).is_some();
    if is_busy_spawning(core)
        || !is_reserved && !is_owned
        || s.is_stopped_by_safe_mode(core)
        || num(controller, "upgradeBlocked") > s.now()
    {
        return;
    }
    if is_reserved {
        let reservation = child(controller, "reservation");
        let less = INVADER_CORE_CONTROLLER_POWER * CONTROLLER_RESERVE.get();
        put(&reservation, atom!("endTime"), num(&reservation, "endTime") - less);
    }
    if is_owned {
        let less = INVADER_CORE_CONTROLLER_POWER * CONTROLLER_CLAIM_DOWNGRADE;
        put(controller, atom!("downgradeTime"), num(controller, "downgradeTime") - less);
        put(controller, atom!("_upgradeBlocked"), (s.time + CONTROLLER_ATTACK_BLOCKED_UPGRADE) as f64);
    }
    s.log_at(core, "reserveController", controller);
    s.event(EVENT_ATTACK_CONTROLLER, core, &[]);
}

fn upgrade(s: &mut Scope, core: &Thing, controller: &Thing) {
    if num(controller, "level") == 0.0
        || !same_owner(controller, core)
        || num(controller, "upgradeBlocked") > s.now()
    {
        return;
    }
    let ends = s.now() + INVADER_CORE_CONTROLLER_DOWNGRADE;
    match effects(controller).into_iter().find(|e| num(e, "effect") == EFFECT_INVULNERABILITY) {
        Some(shield) => put(&shield, atom!("endTime"), ends),
        None => {
            let shield = object_from(vec![
                ("effect", V::Num(EFFECT_INVULNERABILITY)),
                ("endTime", V::Num(ends)),
                ("duration", V::Num(INVADER_CORE_CONTROLLER_DOWNGRADE)),
            ]);
            controller.set(atom!("effects"), V::arr(vec![V::Obj(shield)]));
        }
    }
    put(controller, atom!("downgradeTime"), ends);
    s.log_at(core, "upgradeController", controller);
    s.event(EVENT_UPGRADE_CONTROLLER, core, &[("amount", V::Num(1.0)), ("energySpent", V::Num(0.0))]);
}

// ---- every tick, and the end ----

pub fn tick_core(s: &mut Scope, core: &Thing) {
    let is_over = |e: &Thing| num(e, "effect") == EFFECT_COLLAPSE_TIMER && num(e, "endTime") <= s.now();
    if effects(core).iter().any(is_over) {
        return free_controller(s);
    }
    if is_busy_spawning(core) {
        let spawning = child(core, "spawning");
        if s.now() >= num(&spawning, "spawnTime") - 1.0 {
            if s.creep_inside(core).is_none_or(|creep| super::spawns::give_birth(s, core, &creep)) {
                core.set(atom!("spawning"), V::Null);
            } else {
                put(&spawning, atom!("spawnTime"), s.now() + 1.0);
            }
        }
    }
}

fn free_controller(s: &Scope) {
    let Some(controller) = &s.controller else { return };
    for key in [
        atom!("user"), atom!("downgradeTime"), atom!("safeMode"), atom!("safeModeCooldown"), atom!("effects"),
    ] {
        controller.set(key, V::Null);
    }
    for key in [atom!("level"), atom!("progress"), atom!("safeModeAvailable")] {
        put(controller, key, 0.0);
    }
    controller.set(atom!("isPowerEnabled"), V::Bool(false));
}

/// A destroyed core lets go of the controller, and what it guarded stays in its ruin.
pub fn core_falls(s: &mut Scope, core: &Node) {
    free_controller(s);
    let Some(plan) = rules::stronghold(&text(core, "templateName")) else { return };
    let Some((goods, worth)) = rules::core_rewards(&text(core, "depositType"), plan.reward_level) else { return };
    let kinds = goods.len();
    let store = reward(s, &goods, worth, kinds);
    core.set(atom!("store"), store);
}
