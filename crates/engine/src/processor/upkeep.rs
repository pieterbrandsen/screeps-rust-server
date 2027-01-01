// mirror: @screeps/engine/src/processor/intents/{roads,ramparts,containers,sources,minerals,...}/tick.js
//! What happens to a room's objects by themselves: decay, refills, cooldowns and capacities.

use crate::atom;
use crate::constants::*;
use crate::doc::Atom;
use crate::live::{truthy, Seen, V};
use crate::processor::rules;
use crate::processor::scope::*;
use crate::processor::source::{room_capacity, SourceState};
use crate::processor::structures::road_ground;

pub fn tick_object(s: &mut Scope, o: &Thing) {
    match kind_of(o).as_str() {
        "creep" => super::creeps::tick_creep(s, o),
        "powerCreep" => super::power_creeps::tick_power_creep(s, o),
        "spawn" => super::spawns::tick_spawn(s, o),
        "controller" => super::controllers::tick_controller(s, o),
        "energy" => tick_pile(s, o),
        "source" => tick_source(s, o),
        "mineral" => tick_mineral(s, o),
        "deposit" => {
            if num(o, "_cooldown") > 0.0 {
                put(o, atom!("cooldownTime"), s.now() + num(o, "_cooldown"));
            }
        }
        "extension" => tick_extension(s, o),
        "storage" => tick_capacity(s, o, "storage", STORAGE_CAPACITY.get()),
        "terminal" => tick_capacity(s, o, "terminal", TERMINAL_CAPACITY.get()),
        "factory" => tick_capacity(s, o, "factory", FACTORY_CAPACITY.get()),
        "link" => cool_down(o),
        "extractor" => {
            cool_down(o);
            if num(o, "_cooldown") > 0.0 {
                put(o, atom!("cooldown"), num(o, "_cooldown"));
            }
        }
        "rampart" => tick_rampart(s, o),
        "constructedWall" => tick_wall(s, o),
        "road" => tick_road(s, o),
        "container" => tick_container(s, o),
        "tombstone" | "ruin" => {
            if is_due(s, o, "decayTime") {
                s.spill(o);
                s.remove(o);
            }
        }
        "keeperLair" => tick_lair(s, o),
        "invaderCore" => super::stronghold::tick_core(s, o),
        "portal" => tick_portal(s, o),
        "nuke" => tick_nuke(s, o),
        _ => {}
    }
    let collapses = |e: &Thing| num(e, "effect") == EFFECT_COLLAPSE_TIMER && num(e, "endTime") <= s.now();
    if effects(o).iter().any(collapses)
        || is_any(o, &["powerBank", "deposit"]) && s.now() >= num(o, "decayTime") - 1.0
    {
        s.remove(o);
    }
}

/// A timer is due on the tick before the time it shows, and at once when it was never set.
fn is_due(s: &Scope, o: &Thing, timer: &str) -> bool {
    s.now() >= num(o, timer) - 1.0
}

fn cool_down(o: &Thing) {
    let cooldown = num(o, "cooldown");
    if cooldown > 0.0 {
        put(o, atom!("cooldown"), (cooldown - 1.0).max(0.0));
    }
}

fn tick_pile(s: &mut Scope, pile: &Thing) {
    let resource = Some(text(pile, "resourceType")).filter(|r| !r.is_empty()).unwrap_or("energy".into());
    let amount = num(pile, &resource);
    let left = amount - (amount / ENERGY_DECAY.get()).ceil();
    put(pile, Atom::new(&resource), left);
    if left <= 0.0 {
        s.remove(pile);
    }
}

fn tick_source(s: &mut Scope, source: &Thing) {
    let timer = num(source, "nextRegenerationTime");
    let was = SourceState {
        energy: num(source, "energy"),
        capacity: num(source, "energyCapacity"),
        timer: (timer > 0.0).then_some(timer as u64),
    };
    let mut state = was;
    let is_short = state.energy < state.capacity;
    if is_short && power_level(source, PWR_DISRUPT_SOURCE, s.time, false).is_some() {
        state.timer = Some(state.timer.unwrap_or(s.time + ENERGY_REGEN_TIME.get()) + 1);
    }
    state = state.tick(state.capacity, s.time);
    if let Some(extra) = regenerated(s, source, PWR_REGEN_SOURCE).filter(|_| is_short) {
        state.energy = state.capacity.min(state.energy + extra);
    }
    let held = s.controller.as_ref().map(|c| owner_of(c).is_some() || truthy(&c.get("reservation")));
    state = state.tick(room_capacity(held), s.time);
    if state != was {
        put(source, atom!("energy"), state.energy);
        put(source, atom!("energyCapacity"), state.capacity);
        source.set(atom!("nextRegenerationTime"), state.timer.map_or(V::Null, |t| V::Num(t as f64)));
    }
}

/// What a regeneration power adds this tick: once in every period, counted from its end.
fn regenerated(s: &Scope, o: &Thing, power: u32) -> Option<f64> {
    let level = power_level(o, power, s.time, false)?;
    let ends = effects(o).into_iter().find(|e| num(e, "power") == power as f64).map(|e| num(&e, "endTime"))?;
    let period = rules::power(power, "period", level)?;
    ((ends - s.now() - 1.0) % period == 0.0).then(|| rules::power(power, "effect", level))?
}

fn tick_mineral(s: &mut Scope, mineral: &Thing) {
    if num(mineral, "mineralAmount") == 0.0 {
        if num(mineral, "nextRegenerationTime") == 0.0 {
            put(mineral, atom!("nextRegenerationTime"), (s.time + MINERAL_REGEN_TIME.get()) as f64);
        }
        if is_due(s, mineral, "nextRegenerationTime") {
            let density = num(mineral, "density");
            mineral.set(atom!("nextRegenerationTime"), V::Null);
            put(mineral, atom!("mineralAmount"), rules::mineral_density(density));
            // Dice of the room's own, so that a run can be repeated.
            let mut throws = (0u64..).map(|n| {
                let seed = util::hash::fx_hash_str(&format!("{}:{}:{n}", id_of(mineral), s.time));
                (seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 11) as f64 / (1u64 << 53) as f64
            });
            if density == 1.0 || density == 4.0 || throws.next().is_some_and(|d| d < MINERAL_DENSITY_CHANGE) {
                if let Some(next) = throws.map(rules::density_for).find(|d| *d != density) {
                    put(mineral, atom!("density"), next);
                }
            }
        }
    }
    if num(mineral, "nextRegenerationTime") == 0.0 && num(mineral, "mineralAmount") > 0.0 {
        if let Some(extra) = regenerated(s, mineral, PWR_REGEN_MINERAL) {
            put(mineral, atom!("mineralAmount"), num(mineral, "mineralAmount") + extra);
        }
    }
}

fn tick_extension(s: &mut Scope, extension: &Thing) {
    if s.controller.is_some() {
        let capacity = extension_energy_capacity(s.level());
        if extension.look_inside("storeCapacityResource", "energy", |v| v == Seen::Num(capacity)) {
            return;
        }
        let per_resource = child(extension, "storeCapacityResource");
        if num(&per_resource, "energy") != capacity {
            put(&per_resource, atom!("energy"), capacity);
        }
    }
}

fn tick_capacity(s: &mut Scope, o: &Thing, kind: &str, full: f64) {
    if s.controller.is_none() {
        return;
    }
    let works = s.owns_room(o) && controller_structures(kind, s.level()) > 0;
    let mut capacity = if works { full } else { 0.0 };
    if works && kind == "storage" {
        let level = power_level(o, PWR_OPERATE_STORAGE, s.time, false);
        capacity += level.and_then(|l| rules::power(PWR_OPERATE_STORAGE, "effect", l)).unwrap_or(0.0);
    }
    if num(o, "storeCapacity") != capacity || !o.has("storeCapacity") {
        put(o, atom!("storeCapacity"), capacity);
    }
}

/// Takes the decay off; returns whether the structure still stands.
fn decay(s: &mut Scope, o: &Thing, amount: f64, every: u64) -> bool {
    let hits = num(o, "hits") - amount;
    if hits <= 0.0 {
        return false;
    }
    put(o, atom!("hits"), hits);
    put(o, atom!("nextDecayTime"), (s.time + every) as f64);
    true
}

fn tick_rampart(s: &mut Scope, rampart: &Thing) {
    if let Some(shield) = effects(rampart).iter().find(|e| num(e, "power") == PWR_SHIELD as f64) {
        if num(shield, "endTime") <= s.now() {
            s.remove(rampart);
        }
        return;
    }
    if s.controller.is_some() && rampart.look("user", |v| v != Seen::Str(INVADER)) {
        let max = if s.owns_room(rampart) { rampart_hits_max(s.level()) } else { 0.0 };
        if num(rampart, "hitsMax") != max || !rampart.has("hitsMax") {
            put(rampart, atom!("hitsMax"), max);
        }
    }
    if is_due(s, rampart, "nextDecayTime") && !decay(s, rampart, RAMPART_DECAY_AMOUNT.get(), RAMPART_DECAY_TIME.get()) {
        s.remove(rampart);
    }
}

fn tick_wall(s: &mut Scope, wall: &Thing) {
    if s.controller.is_some() && !has_set(wall, "newbieWall") {
        let max = if controller_structures("constructedWall", s.level()) > 0 { WALL_HITS_MAX } else { 0.0 };
        if num(wall, "hitsMax") != max || !wall.has("hitsMax") {
            put(wall, atom!("hitsMax"), max);
        }
    }
    if num(wall, "ticksToLive") > 0.0 {
        put(wall, atom!("decayTime"), s.now() + num(wall, "ticksToLive"));
        wall.set(atom!("ticksToLive"), V::Null);
    }
    let decays = wall.get("decayTime");
    let is_over = if decays.is_plain_obj() {
        s.around.now_ms as f64 > crate::live::to_number(&decays.get("timestamp"))
    } else {
        truthy(&decays) && (is_due(s, wall, "decayTime") || s.controller.is_some() && s.room_owner().is_none())
    };
    if is_over {
        s.remove(wall);
    }
}

fn tick_road(s: &mut Scope, road: &Thing) {
    if is_due(s, road, "nextDecayTime") {
        let (x, y) = pos(road);
        if !decay(s, road, ROAD_DECAY_AMOUNT.get() * road_ground(s, x, y), ROAD_DECAY_TIME.get()) {
            s.remove(road);
        }
    }
}

fn tick_container(s: &mut Scope, container: &Thing) {
    if is_due(s, container, "nextDecayTime") {
        let every = if s.level() > 0 { CONTAINER_DECAY_TIME_OWNED.get() } else { CONTAINER_DECAY_TIME.get() };
        if !decay(s, container, CONTAINER_DECAY.get(), every) {
            put(container, atom!("hits"), 0.0);
            s.spill(container);
            s.remove(container);
        }
    }
}

fn tick_lair(s: &mut Scope, lair: &Thing) {
    let name = format!("Keeper{}", id_of(lair));
    let is_mine = |o: &&Thing| {
        is(o, "creep") && owner_of(o).as_deref() == Some(KEEPER) && text(o, "name") == name
    };
    let keeper = s.objects.iter().map(|(_, o)| o).find(is_mine).cloned();
    if num(lair, "nextSpawnTime") == 0.0 {
        if keeper.as_ref().is_none_or(|k| num(k, "hits") < KEEPER_HITS) {
            put(lair, atom!("nextSpawnTime"), (s.time + ENERGY_REGEN_TIME.get()) as f64);
        }
        return;
    }
    if !is_due(s, lair, "nextSpawnTime") {
        return;
    }
    if let Some(old) = keeper {
        s.remove(&old);
    }
    let kinds = std::iter::repeat_n(["tough"].as_slice(), 17)
        .chain(std::iter::repeat_n(["move"].as_slice(), 13))
        .chain(std::iter::repeat_n(["attack", "ranged_attack"].as_slice(), 10))
        .flatten();
    let part = |kind: &&str| V::Obj(object_from(vec![("type", V::str(*kind)), ("hits", V::Num(100.0))]));
    s.make(object_from(vec![
        ("name", V::str(name.as_str())),
        ("x", lair.get("x")),
        ("y", lair.get("y")),
        ("body", V::arr(kinds.map(part).collect())),
        ("store", V::Obj(object_from(vec![("energy", V::Num(0.0))]))),
        ("storeCapacity", V::Num(0.0)),
        ("type", V::str("creep")),
        ("room", V::str(s.room)),
        ("user", V::str(KEEPER)),
        ("hits", V::Num(KEEPER_HITS)),
        ("hitsMax", V::Num(KEEPER_HITS)),
        ("spawning", V::Bool(false)),
        ("fatigue", V::Num(0.0)),
    ]));
    lair.set(atom!("nextSpawnTime"), V::Null);
}

fn tick_portal(s: &mut Scope, portal: &Thing) {
    let unstable = num(portal, "unstableDate");
    if unstable > 0.0 && s.around.now_ms as f64 > unstable {
        put(portal, atom!("decayTime"), (s.time + PORTAL_DECAY) as f64);
        portal.set(atom!("unstableDate"), V::Null);
    }
    let decays = num(portal, "decayTime");
    if decays > 0.0 && s.now() > decays {
        s.remove(portal);
        let (x, y) = pos(portal);
        if let Some(wall) = s.at(x + 1, y + 1, "constructedWall") {
            s.remove(&wall);
        }
    }
}

fn tick_nuke(s: &mut Scope, nuke: &Thing) {
    if s.around.protected {
        return s.remove(nuke);
    }
    let lands = num(nuke, "landTime");
    if s.now() == lands - 1.0 {
        explode(s, nuke);
    }
    if s.now() >= lands {
        s.remove(nuke);
    }
}

fn explode(s: &mut Scope, nuke: &Thing) {
    for key in s.objects.keys_snapshot() {
        let Some(o) = s.objects.get(key.as_str()) else { continue };
        match text(&o, "type").as_str() {
            "creep" => s.die(&o, 0.0, Some(Attack::Nuke)),
            "powerCreep" => {
                put(&o, atom!("hits"), 0.0);
                o.set(atom!("killedByNuke"), V::Bool(true));
            }
            "constructionSite" | "energy" | "tombstone" | "ruin" => s.remove(&o),
            "spawn" if is_busy_spawning(&o) => o.set(atom!("spawning"), V::Null),
            _ => {}
        }
    }
    let (cx, cy) = pos(nuke);
    for dx in -2..=2 {
        for dy in -2..=2 {
            let mut damage = if (dx, dy) == (0, 0) { NUKE_DAMAGE_CENTRE } else { NUKE_DAMAGE_AROUND };
            let (rampart, others): (Vec<Thing>, Vec<Thing>) =
                s.objects.near(cx + dx, cy + dy).into_iter().partition(|o| is(o, "rampart"));
            if let Some(rampart) = rampart.first() {
                let absorbs = num(rampart, "hits");
                s.damage(nuke, rampart, damage, Attack::Nuke);
                damage -= absorbs;
            }
            if damage > 0.0 {
                for o in others {
                    s.damage(nuke, &o, damage, Attack::Nuke);
                }
            }
        }
    }
    let Some(controller) = s.controller.clone() else { return };
    if s.in_safe_mode() {
        put(&controller, atom!("safeMode"), s.now());
        controller.set(atom!("safeModeCooldown"), V::Null);
    }
    let blocked = num(&controller, "upgradeBlocked");
    let is_open = owner_of(&controller).is_some() && !is_shielded(&controller, &[], s.time, false) && blocked == 0.0;
    if is_open || blocked > 0.0 && blocked < s.now() {
        put(&controller, atom!("upgradeBlocked"), (s.time + CONTROLLER_NUKE_BLOCKED_UPGRADE) as f64);
    }
}
