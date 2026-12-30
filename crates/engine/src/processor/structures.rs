// mirror: @screeps/engine/src/processor/intents/{labs,links,towers,factories,nukers,power-spawns,terminal}/*.js
//! What structures can be ordered to do, and what a finished construction site becomes.

use crate::atom;
use crate::common::{calc_rooms_distance, room_name_to_xy};
use crate::constants::*;
use crate::doc::{Atom, Obj, Val};
use crate::live::{truthy, V};
use crate::processor::creeps::{free_lab, reserve_lab, Orders};
use crate::processor::rules;
use crate::processor::scope::*;
use crate::processor::spawns::remove_boosts;

/// Energy a terminal pays to move `amount` over `range` rooms (`utils.calcTerminalEnergyCost`).
pub fn calc_terminal_energy_cost(amount: f64, range: i32) -> f64 {
    (amount * (1.0 - (-(range as f64) / 30.0).exp())).ceil()
}

pub fn structure_orders(s: &mut Scope, o: &Thing, orders: &Orders) {
    let kind = text(o, "type");
    let order = |name: &str| orders.get(name);
    match kind.as_str() {
        "spawn" => super::spawns::spawn_orders(s, o, orders),
        "link" => {
            if let Some(order) = order("transfer") {
                link_transfer(s, o, order);
            }
        }
        "tower" => {
            if let Some(order) = order("heal") {
                tower_heal(s, o, order);
            } else if let Some(order) = order("repair") {
                tower_repair(s, o, order);
            } else if let Some(order) = order("attack") {
                tower_attack(s, o, order);
            }
        }
        "lab" => {
            if let Some(order) = order("boostCreep") {
                boost_creep(s, o, order);
            }
            if let Some(order) = order("unboostCreep") {
                unboost_creep(s, o, order);
            }
            if let Some(order) = order("runReaction") {
                run_reaction(s, o, order);
            } else if let Some(order) = order("reverseReaction") {
                reverse_reaction(s, o, order);
            }
        }
        "factory" => {
            if let Some(order) = order("produce") {
                produce(s, o, order);
            }
        }
        "powerSpawn" => {
            if order("processPower").is_some() {
                process_power(s, o);
            }
        }
        "nuker" => {
            if let Some(order) = order("launchNuke") {
                launch_nuke(s, o, order);
            }
        }
        "terminal" => {
            if let Some(order) = order("send") {
                send(s, o, order);
            }
        }
        "observer" => {
            if let Some(order) = order("observeRoom") {
                o.set(atom!("observeRoom"), V::str(order_text(order, "roomName")));
            }
        }
        "invaderCore" => super::stronghold::core_orders(s, o, orders),
        "rampart" => {
            if let Some(order) = order("setPublic") {
                let is_public = order.get("isPublic").and_then(Val::as_bool).unwrap_or(false);
                o.set(atom!("isPublic"), V::Bool(is_public));
            }
        }
        "controller" => {
            if order("unclaim").is_some() {
                super::controllers::unclaim(s, o);
            }
            if order("activateSafeMode").is_some() {
                super::controllers::activate_safe_mode(s, o);
            }
        }
        _ => {}
    }
}

// ---- links and towers ----

fn link_transfer(s: &mut Scope, link: &Thing, order: &Obj) {
    let amount = order_num(order, "amount");
    let Some(target) = s.target(order).filter(|t| is(t, "link")) else { return };
    let capacity = num(&child(&target, "storeCapacityResource"), "energy");
    let amount = amount.min(capacity - stored(&target, "energy"));
    if !(order_num(order, "amount") >= 0.0 && stored(link, "energy") >= order_num(order, "amount"))
        || num(link, "cooldown") > 0.0
        || amount <= 0.0
        || !s.is_active(link)
    {
        return;
    }
    add_stored(link, "energy", -amount);
    add_stored(&target, "energy", amount - (amount * LINK_LOSS_RATIO.get()).ceil());
    put(link, atom!("cooldown"), num(link, "cooldown") + LINK_COOLDOWN.get() * range(link, &target) as f64);
    s.log_at(link, "transferEnergy", &target);
    s.moved_goods(link, &target, "energy", amount);
}

/// What a tower does at this distance; nothing when it lacks the energy for a shot.
pub(super) fn tower_power(s: &Scope, tower: &Thing, target: &Thing, full: f64) -> f64 {
    if stored(tower, "energy") < TOWER_ENERGY_COST.get() {
        return 0.0;
    }
    let mut amount = full;
    let distance = range(tower, target).min(TOWER_FALLOFF_RANGE.get());
    if distance > TOWER_OPTIMAL_RANGE.get() {
        let far = (distance - TOWER_OPTIMAL_RANGE.get()) as f64 / (TOWER_FALLOFF_RANGE.get() - TOWER_OPTIMAL_RANGE.get()) as f64;
        amount -= amount * TOWER_FALLOFF.get() * far;
    }
    for power in [PWR_OPERATE_TOWER, PWR_DISRUPT_TOWER] {
        if let Some(level) = power_level(tower, power, s.time, false) {
            amount *= rules::power(power, "effect", level).unwrap_or(1.0);
        }
    }
    amount.floor()
}

fn tower_attack(s: &mut Scope, tower: &Thing, order: &Obj) {
    let Some(target) = s.target(order) else { return };
    let unborn = is(&target, "creep") && is_busy_spawning(&target);
    if id_of(&target) == id_of(tower) || unborn || num(&target, "hits") == 0.0 {
        return;
    }
    let target = s.behind_rampart(target);
    let amount = tower_power(s, tower, &target, TOWER_POWER_ATTACK.get());
    if amount > 0.0 {
        s.damage(tower, &target, amount, Attack::Ranged);
        add_stored(tower, "energy", -TOWER_ENERGY_COST.get());
        s.log_at(tower, "attack", &target);
    }
}

fn tower_heal(s: &mut Scope, tower: &Thing, order: &Obj) {
    let is_patient = |t: &Thing| is_any(t, &["creep", "powerCreep"]) && !is_busy_spawning(t);
    let Some(target) = s.target(order).filter(is_patient) else { return };
    let amount = tower_power(s, tower, &target, TOWER_POWER_HEAL.get());
    if amount > 0.0 {
        put(&target, atom!("_heal"), num(&target, "_heal") + amount);
        add_stored(tower, "energy", -TOWER_ENERGY_COST.get());
        s.log_at(tower, "heal", &target);
        s.healed(tower, &target, amount, EVENT_HEAL_TYPE_RANGED);
        s.log_at(&target, "healed", tower);
    }
}

fn tower_repair(s: &mut Scope, tower: &Thing, order: &Obj) {
    let is_damaged = |t: &Thing| {
        construction_cost(&text(t, "type")).is_some() && num(t, "hits") < num(t, "hitsMax")
    };
    let Some(target) = s.target(order).filter(is_damaged) else { return };
    let amount = tower_power(s, tower, &target, TOWER_POWER_REPAIR.get());
    if amount > 0.0 {
        put(&target, atom!("hits"), (num(&target, "hits") + amount).min(num(&target, "hitsMax")));
        add_stored(tower, "energy", -TOWER_ENERGY_COST.get());
        s.log_at(tower, "repair", &target);
        s.repaired(tower, &target, amount, TOWER_ENERGY_COST.get());
    }
}

// ---- labs ----

fn is_cooling(s: &Scope, o: &Thing) -> bool {
    num(o, "cooldownTime") > s.now()
}

fn boost_creep(s: &mut Scope, lab: &Thing, order: &Obj) {
    let Some(mineral) = mineral_in(lab) else { return };
    let Some(creep) = s.target_within(lab, order, 1).filter(|t| is(t, "creep") && !is_busy_spawning(t)) else {
        return;
    };
    let is_open = |p: &Thing| !truthy(&p.get("boost")) && rules::can_boost(&text(p, "type"), &mineral);
    let mut open: Vec<Thing> = parts(&creep).into_iter().filter(is_open).collect();
    if open.first().is_some_and(|p| !is(p, "tough")) {
        open.reverse();
    }
    let wanted = order_num(order, "bodyPartsCount");
    if wanted > 0.0 {
        open.truncate(wanted as usize);
    }
    let mut boosted = false;
    for part in open {
        if stored(lab, &mineral) < LAB_BOOST_MINERAL || stored(lab, "energy") < LAB_BOOST_ENERGY {
            break;
        }
        part.set(atom!("boost"), V::str(mineral.as_str()));
        add_stored(lab, &mineral, -LAB_BOOST_MINERAL);
        add_stored(lab, "energy", -LAB_BOOST_ENERGY);
        boosted = true;
    }
    if !boosted {
        return;
    }
    if stored(lab, &mineral) == 0.0 {
        free_lab(lab, &mineral);
    }
    recalc_body(&creep);
    s.log_at(&creep, "healed", lab);
}

fn unboost_creep(s: &mut Scope, lab: &Thing, order: &Obj) {
    let Some(creep) = s.target_within(lab, order, 1).filter(|t| is(t, "creep") && same_owner(t, lab)) else {
        return;
    };
    if is_cooling(s, lab) || !s.is_active(lab) {
        return;
    }
    let boosts: Vec<String> = parts(&creep).iter().filter_map(|p| p.get("boost").as_str().map(String::from)).collect();
    if !remove_boosts(&creep) {
        return;
    }
    recalc_body(&creep);
    let (x, y) = pos(&creep);
    let mut cooldown = 0.0;
    for resource in rules::resources() {
        let count = boosts.iter().filter(|b| *b == resource).count() as f64;
        if count > 0.0 {
            s.drop_on_tile(x, y, count * LAB_UNBOOST_MINERAL, resource);
            cooldown += count * rules::total_reaction_time(resource) * LAB_UNBOOST_MINERAL / LAB_REACTION_AMOUNT.get();
        }
    }
    if cooldown > 0.0 {
        put(lab, atom!("cooldownTime"), cooldown + s.now());
    }
}

fn reaction_amount(s: &Scope, lab: &Thing) -> f64 {
    let extra = power_level(lab, PWR_OPERATE_LAB, s.time, false).and_then(|l| rules::power(PWR_OPERATE_LAB, "effect", l));
    LAB_REACTION_AMOUNT.get() + extra.unwrap_or(0.0)
}

fn take_from_lab(lab: &Thing, mineral: &str, amount: f64) {
    add_stored(lab, mineral, -amount);
    if stored(lab, mineral) == 0.0 {
        free_lab(lab, mineral);
    }
}

fn add_to_lab(lab: &Thing, mineral: &str, amount: f64) {
    add_stored(lab, mineral, amount);
    if num(&child(lab, "storeCapacityResource"), mineral) == 0.0 {
        reserve_lab(lab, mineral);
    }
}

fn other_labs(s: &Scope, order: &Obj) -> Option<(Thing, Thing)> {
    let lab = |key| s.objects.get(order_text(order, key)).filter(|t| is(t, "lab"));
    Some((lab("lab1")?, lab("lab2")?))
}

fn log_reaction(s: &mut Scope, lab: &Thing, action: &'static str, first: &Thing, second: &Thing) {
    let ends = object_from(vec![
        ("x1", first.get("x")),
        ("y1", first.get("y")),
        ("x2", second.get("x")),
        ("y2", second.get("y")),
    ]);
    s.log(lab, action, V::Obj(ends));
}

fn run_reaction(s: &mut Scope, lab: &Thing, order: &Obj) {
    let amount = reaction_amount(s, lab);
    let Some((first, second)) = other_labs(s, order).filter(|_| !is_cooling(s, lab)) else { return };
    let (Some(one), Some(two)) = (mineral_in(&first), mineral_in(&second)) else { return };
    let holds = mineral_in(lab);
    let Some(product) = rules::reaction(&one, &two) else { return };
    let is_near = range(lab, &first) <= 2 && range(lab, &second) <= 2;
    let has_enough = stored(&first, &one) >= amount && stored(&second, &two) >= amount;
    let fits = holds.as_deref().is_none_or(|h| h == product) && stored(lab, product) + amount <= LAB_MINERAL_CAPACITY.get();
    if !is_near || !has_enough || !fits {
        return;
    }
    add_to_lab(lab, product, amount);
    put(lab, atom!("cooldownTime"), s.now() + rules::reaction_time(product));
    take_from_lab(&first, &one, amount);
    take_from_lab(&second, &two, amount);
    log_reaction(s, lab, "runReaction", &first, &second);
}

fn reverse_reaction(s: &mut Scope, lab: &Thing, order: &Obj) {
    let amount = reaction_amount(s, lab);
    let Some((first, second)) = other_labs(s, order).filter(|_| !is_cooling(s, lab)) else { return };
    let Some(compound) = mineral_in(lab).filter(|m| stored(lab, m) >= amount) else { return };
    let (one, two) = (mineral_in(&first), mineral_in(&second));
    let has_room = |lab: &Thing, holds: &Option<String>| {
        holds.as_ref().is_none_or(|m| stored(lab, m) + amount <= num(&child(lab, "storeCapacityResource"), m))
    };
    if id_of(&first) == id_of(&second) || !has_room(&first, &one) || !has_room(&second, &two) {
        return;
    }
    let accepts = |holds: &Option<String>, r: &str| holds.as_deref().is_none_or(|h| h == r);
    let pairs = rules::reagents(&compound);
    let Some((a, b)) = pairs.into_iter().find(|(a, b)| accepts(&one, a) && accepts(&two, b)) else { return };
    take_from_lab(lab, &compound, amount);
    put(lab, atom!("cooldownTime"), s.now() + rules::reaction_time(&compound));
    add_to_lab(&first, a, amount);
    add_to_lab(&second, b, amount);
    log_reaction(s, lab, "reverseReaction", &first, &second);
}

// ---- factories, power spawns, nukers, terminals ----

fn produce(s: &mut Scope, factory: &Thing, order: &Obj) {
    let resource = order_text(order, "resourceType");
    let Some(made) = rules::commodity(resource) else { return };
    let level = num(factory, "level");
    if made.level > 0.0 && level != made.level || is_cooling(s, factory) || !s.is_active(factory) {
        return;
    }
    let is_operated = effects(factory).iter().any(|e| {
        num(e, "power") == PWR_OPERATE_FACTORY as f64 && num(e, "level") == made.level && num(e, "endTime") >= s.now()
    });
    let used: f64 = made.components.iter().map(|(_, n)| n).sum();
    if made.level > 0.0 && !is_operated
        || made.components.iter().any(|(r, n)| stored(factory, r) < *n)
        || total_stored(factory) - used + made.amount > num(factory, "storeCapacity")
    {
        return;
    }
    for (component, n) in &made.components {
        add_stored(factory, component, -n);
    }
    add_stored(factory, resource, made.amount);
    put(factory, atom!("cooldownTime"), made.cooldown + s.now());
    let what = object_from(vec![
        ("x", factory.get("x")),
        ("y", factory.get("y")),
        ("resourceType", V::str(resource)),
    ]);
    s.log(factory, "produce", V::Obj(what));
}

fn process_power(s: &mut Scope, spawn: &Thing) {
    let mut amount = 1.0;
    if let Some(level) = power_level(spawn, PWR_OPERATE_POWER, s.time, true) {
        let extra = rules::power(PWR_OPERATE_POWER, "effect", level).unwrap_or(0.0);
        amount = stored(spawn, "power").min(amount + extra);
    }
    let energy = amount * POWER_SPAWN_ENERGY_RATIO;
    if amount <= 0.0
        || stored(spawn, "power") < amount
        || stored(spawn, "energy") < energy
        || !s.is_active(spawn)
    {
        return;
    }
    add_stored(spawn, "power", -amount);
    add_stored(spawn, "energy", -energy);
    if let Some(user) = owner_of(spawn) {
        *s.effects.power.entry(user).or_insert(0.0) += amount;
    }
    s.log_at(spawn, "processPower", spawn);
}

fn launch_nuke(s: &mut Scope, nuker: &Thing, order: &Obj) {
    let (x, y, room) = (order_num(order, "x"), order_num(order, "y"), order_text(order, "roomName"));
    let needs = child(nuker, "storeCapacityResource");
    let is_loaded = ["G", "energy"].iter().all(|r| stored(nuker, r) >= num(&needs, r));
    let on_map = |v: f64| (0.0..=49.0).contains(&v);
    let (Some((tx, ty)), Some((fx, fy))) = (room_name_to_xy(room), room_name_to_xy(s.room)) else { return };
    let is_near = (tx - fx).abs() <= NUKE_RANGE.get() && (ty - fy).abs() <= NUKE_RANGE.get();
    if !s.is_active(nuker) || !is_loaded || is_cooling(s, nuker) || !on_map(x) || !on_map(y) || !is_near
        || s.around.protected
    {
        return;
    }
    set_stored(nuker, "energy", 0.0);
    set_stored(nuker, "G", 0.0);
    put(nuker, atom!("cooldownTime"), (s.time + NUKER_COOLDOWN.get()) as f64);
    s.make(object_from(vec![
        ("type", V::str("nuke")),
        ("room", V::str(room)),
        ("x", V::Num(x)),
        ("y", V::Num(y)),
        ("landTime", V::Num((s.time + NUKE_LAND_TIME.get()) as f64)),
        ("launchRoomName", V::str(s.room)),
    ]));
}

/// Checks a transfer; the world's own step carries it out, because it changes another room.
fn send(s: &mut Scope, terminal: &Thing, order: &Obj) {
    let (to, resource) = (order_text(order, "targetRoomName"), order_text(order, "resourceType"));
    let amount = order_num(order, "amount");
    let Some(range) = calc_rooms_distance(s.room, to, s.around.world_size, true) else { return };
    if !rules::is_resource(resource) || !(amount > 0.0 && stored(terminal, resource) >= amount) {
        return;
    }
    let mut cost = calc_terminal_energy_cost(amount, range);
    if let Some(level) = power_level(terminal, PWR_OPERATE_TERMINAL, s.time, true) {
        cost = (cost * rules::power(PWR_OPERATE_TERMINAL, "effect", level).unwrap_or(1.0)).ceil();
    }
    let needs = if resource == "energy" { amount + cost } else { cost };
    if stored(terminal, "energy") >= needs {
        terminal.set(atom!("send"), V::from_val(&Val::Obj(order.clone())));
    }
}

// ---- construction ----

pub fn finished_structure(s: &Scope, site: &Thing, builder: &Thing) -> Thing {
    let kind = text(site, "structureType");
    let (x, y) = pos(site);
    let built = object_from(vec![
        ("type", V::str(kind.as_str())),
        ("x", site.get("x")),
        ("y", site.get("y")),
        ("room", site.get("room")),
        ("notifyWhenAttacked", V::Bool(true)),
    ]);
    let hits = |now: f64, max: f64| {
        put(&built, atom!("hits"), now);
        put(&built, atom!("hitsMax"), max);
    };
    let decays_in = |ticks: u64| put(&built, atom!("nextDecayTime"), (s.time + ticks) as f64);
    let holds = |total: Option<f64>, each: &[(&str, f64)]| {
        put(&child(&built, "store"), atom!("energy"), 0.0);
        if let Some(total) = total {
            put(&built, atom!("storeCapacity"), total);
        }
        for (resource, n) in each {
            put(&child(&built, "storeCapacityResource"), Atom::new(resource), *n);
        }
    };
    if !["road", "container", "constructedWall"].contains(&kind.as_str()) {
        built.set(atom!("user"), site.get("user"));
    }
    match kind.as_str() {
        "spawn" => {
            built.set(atom!("name"), site.get("name"));
            hits(SPAWN_HITS.get(), SPAWN_HITS.get());
            holds(None, &[("energy", SPAWN_ENERGY_CAPACITY.get())]);
        }
        // Its capacity follows from the controller on its first tick.
        "extension" => {
            hits(EXTENSION_HITS, EXTENSION_HITS);
            holds(None, &[("energy", 0.0)]);
        }
        "link" => {
            hits(LINK_HITS, LINK_HITS);
            holds(None, &[("energy", LINK_CAPACITY.get())]);
            put(&built, atom!("cooldown"), 0.0);
        }
        "storage" => {
            hits(STORAGE_HITS, STORAGE_HITS);
            holds(Some(STORAGE_CAPACITY.get()), &[]);
        }
        "rampart" => {
            hits(RAMPART_HITS, if s.owns_room(builder) { rampart_hits_max(s.level()) } else { 0.0 });
            decays_in(RAMPART_DECAY_TIME.get());
        }
        "road" => {
            let strong = ROAD_HITS * road_ground(s, x, y);
            hits(strong, strong);
            decays_in(ROAD_DECAY_TIME.get());
        }
        "constructedWall" => hits(WALL_HITS, WALL_HITS_MAX),
        "tower" => {
            hits(TOWER_HITS.get(), TOWER_HITS.get());
            holds(None, &[("energy", TOWER_CAPACITY.get())]);
        }
        "observer" => hits(OBSERVER_HITS, OBSERVER_HITS),
        "extractor" => hits(EXTRACTOR_HITS, EXTRACTOR_HITS),
        "lab" => {
            hits(LAB_HITS, LAB_HITS);
            holds(Some(LAB_ENERGY_CAPACITY.get() + LAB_MINERAL_CAPACITY.get()), &[("energy", LAB_ENERGY_CAPACITY.get())]);
            put(&built, atom!("mineralAmount"), 0.0);
            put(&built, atom!("cooldown"), 0.0);
        }
        "powerSpawn" => {
            hits(POWER_SPAWN_HITS, POWER_SPAWN_HITS);
            holds(None, &[("energy", POWER_SPAWN_ENERGY_CAPACITY), ("power", POWER_SPAWN_POWER_CAPACITY)]);
        }
        "terminal" => {
            hits(TERMINAL_HITS, TERMINAL_HITS);
            holds(Some(TERMINAL_CAPACITY.get()), &[]);
        }
        "container" => {
            hits(CONTAINER_HITS.get(), CONTAINER_HITS.get());
            holds(Some(CONTAINER_CAPACITY.get()), &[]);
            decays_in(CONTAINER_DECAY_TIME.get());
        }
        "nuker" => {
            hits(NUKER_HITS, NUKER_HITS);
            holds(None, &[("energy", NUKER_ENERGY_CAPACITY.get()), ("G", NUKER_GHODIUM_CAPACITY.get())]);
            put(&built, atom!("cooldownTime"), (s.time + NUKER_COOLDOWN.get()) as f64);
        }
        "factory" => {
            hits(FACTORY_HITS, FACTORY_HITS);
            holds(Some(FACTORY_CAPACITY.get()), &[]);
            put(&built, atom!("cooldown"), 0.0);
        }
        _ => {}
    }
    built
}

/// How much stronger a road is, and how much faster it wears, on swamp and through walls.
pub fn road_ground(s: &Scope, x: i32, y: i32) -> f64 {
    let swamp = if s.is_terrain(x, y, TERRAIN_MASK_SWAMP) { CONSTRUCTION_COST_ROAD_SWAMP_RATIO } else { 1.0 };
    let wall = if s.is_terrain(x, y, TERRAIN_MASK_WALL) { CONSTRUCTION_COST_ROAD_WALL_RATIO } else { 1.0 };
    swamp * wall
}
