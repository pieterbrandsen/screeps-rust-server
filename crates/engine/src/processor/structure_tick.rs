//! Structure & room passive tick handlers (`source`, `spawn`, `creep`, `controller`, `energy`, `road`, `container`, `tombstone`).

use crate::atom;
use crate::bulk::{Bulk, Target};
use crate::common::offsets_by_direction;
use crate::constants::*;
use crate::doc::{Atom, Obj, Val};
use crate::live::{to_number, truthy, Node, RoomObjects, V};
use crate::processor::creep_intents::{count_body_parts, obj_pos};
use crate::world::RoomTerrain;
use std::rc::Rc;

pub(crate) fn handle_create_site(
    _room_objects: &RoomObjects,
    terrain: &RoomTerrain,
    bulk: &mut Bulk,
    intent: &Obj,
    room: &str,
) -> Result<bool, String> {
    let x = intent.get("x").and_then(Val::as_f64).unwrap_or(-1.0) as i32;
    let y = intent.get("y").and_then(Val::as_f64).unwrap_or(-1.0) as i32;
    let st = intent.get("structureType").and_then(Val::as_str).unwrap_or("");
    if !(1..49).contains(&x) || !(1..49).contains(&y) {
        return Ok(false);
    }
    let Some(cost) = construction_cost(st) else {
        return Ok(false);
    };
    if st != "road" && (terrain.at(x as usize, y as usize) & TERRAIN_MASK_WALL) != 0 {
        return Ok(false);
    }
    let site = V::empty_obj();
    site.set(atom!("type"), V::str("constructionSite"));
    site.set(atom!("room"), V::str(room));
    site.set(atom!("x"), V::Num(x as f64));
    site.set(atom!("y"), V::Num(y as f64));
    site.set(atom!("structureType"), V::str(st));
    site.set(atom!("progress"), V::Num(0.0));
    site.set(atom!("progressTotal"), V::Num(cost));
    bulk.insert(&site, None);
    Ok(true)
}

pub(crate) fn handle_create_creep(
    spawn: &Rc<Node>,
    room_objects: &RoomObjects,
    intent: &Obj,
    bulk: &mut Bulk,
    room: &str,
    game_time: u64,
) -> Result<bool, String> {
    if truthy(&spawn.get("spawning")) {
        return Ok(false);
    }
    let name = intent.get("name").and_then(Val::as_str).unwrap_or("");
    if name.is_empty() {
        return Ok(false);
    }
    let Some(body_vals) = intent.get("body").and_then(Val::as_arr) else {
        return Ok(false);
    };
    if body_vals.is_empty() || body_vals.len() > MAX_CREEP_SIZE {
        return Ok(false);
    }
    let mut cost = 0.0;
    let mut body_arr = Vec::with_capacity(body_vals.len());
    for bv in body_vals {
        let Some(part) = bv.as_str() else {
            return Ok(false);
        };
        let Some(pc) = bodypart_cost(part) else {
            return Ok(false);
        };
        cost += pc;
        let pv = V::empty_obj();
        pv.set(atom!("type"), V::str(part));
        pv.set(atom!("hits"), V::Num(100.0));
        body_arr.push(pv);
    }
    let owner = spawn.get("user").as_str().unwrap_or("").to_string();
    // Gather energy from spawn + extensions owned by same user.
    let mut sources: Vec<Rc<Node>> = vec![spawn.clone()];
    for (_, n) in room_objects.iter() {
        if n.get("type").as_str() == Some("extension") && n.get("user").as_str() == Some(&owner) {
            sources.push(n.clone());
        }
    }
    let total_energy: f64 = sources
        .iter()
        .map(|s| to_number(&s.get("store").get("energy")).max(0.0))
        .sum();
    if total_energy < cost {
        return Ok(false);
    }
    // Charge energy.
    let mut rem = cost;
    for src in sources {
        if rem <= 0.0 {
            break;
        }
        let have = to_number(&src.get("store").get("energy")).max(0.0);
        let take = have.min(rem);
        if take > 0.0 {
            let p = V::empty_obj();
            let s = V::empty_obj();
            s.set(atom!("energy"), V::Num(have - take));
            p.set(atom!("store"), s);
            bulk.update(Target::Obj(src), &p).map_err(|e| e.to_string())?;
            rem -= take;
        }
    }

    let need_time = (body_arr.len() as u64) * CREEP_SPAWN_TIME;
    let carry_cap = body_arr
        .iter()
        .filter(|p| p.get("type").as_str() == Some("carry"))
        .count() as f64
        * CARRY_CAPACITY;
    let (sx, sy) = obj_pos(spawn);
    let creep = V::empty_obj();
    creep.set(atom!("type"), V::str("creep"));
    creep.set(atom!("name"), V::str(name));
    creep.set(atom!("user"), V::str(owner.as_str()));
    creep.set(atom!("room"), V::str(room));
    creep.set(atom!("x"), V::Num(sx as f64));
    creep.set(atom!("y"), V::Num(sy as f64));
    creep.set(atom!("hits"), V::Num(body_arr.len() as f64 * 100.0));
    creep.set(atom!("hitsMax"), V::Num(body_arr.len() as f64 * 100.0));
    creep.set(atom!("body"), V::arr(body_arr));
    creep.set(atom!("fatigue"), V::Num(0.0));
    let st = V::empty_obj();
    st.set(atom!("energy"), V::Num(0.0));
    creep.set(atom!("store"), st);
    creep.set(atom!("storeCapacity"), V::Num(carry_cap));
    creep.set(atom!("spawning"), V::Bool(true));
    creep.set(
        atom!("ageTime"),
        V::Num((game_time + need_time + CREEP_LIFE_TIME) as f64),
    );
    bulk.insert(&creep, None);

    let sp = V::empty_obj();
    let spawning = V::empty_obj();
    spawning.set(atom!("name"), V::str(name));
    spawning.set(atom!("needTime"), V::Num(need_time as f64));
    spawning.set(atom!("spawnTime"), V::Num((game_time + need_time) as f64));
    sp.set(atom!("spawning"), spawning);
    bulk.update(Target::Obj(spawn.clone()), &sp)
        .map_err(|e| e.to_string())?;
    Ok(true)
}

pub(crate) fn tick_source(
    src: &Rc<Node>,
    bulk: &mut Bulk,
    game_time: u64,
    has_controller_owner: bool,
) -> Result<(), String> {
    let cap = if has_controller_owner {
        SOURCE_ENERGY_CAPACITY
    } else {
        SOURCE_ENERGY_NEUTRAL_CAPACITY
    };
    let next_regen = to_number(&src.get("nextRegenerationTime"));
    if next_regen.is_finite() && next_regen <= game_time as f64 {
        let p = V::empty_obj();
        p.set(atom!("energy"), V::Num(cap));
        p.set(atom!("energyCapacity"), V::Num(cap));
        p.set(
            atom!("nextRegenerationTime"),
            V::Num((game_time + ENERGY_REGEN_TIME) as f64),
        );
        bulk.update(Target::Obj(src.clone()), &p)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) fn tick_spawn(
    spawn: &Rc<Node>,
    room_objects: &RoomObjects,
    terrain: &RoomTerrain,
    bulk: &mut Bulk,
    game_time: u64,
) -> Result<(), String> {
    let spawning = spawn.get("spawning");
    if truthy(&spawning) {
        let spawn_time = to_number(&spawning.get("spawnTime"));
        if spawn_time.is_finite() && spawn_time <= game_time as f64 {
            let name = spawning.get("name").as_str().unwrap_or("").to_string();
            let (sx, sy) = obj_pos(spawn);
            // Find an open adjacent tile (1..=8).
            let mut dest = (sx, sy);
            for dir in 1..=8u8 {
                let (dx, dy) = offsets_by_direction(dir).unwrap();
                let nx = sx + dx;
                let ny = sy + dy;
                if !(0..50).contains(&nx) || !(0..50).contains(&ny) {
                    continue;
                }
                if (terrain.at(nx as usize, ny as usize) & TERRAIN_MASK_WALL) != 0 {
                    continue;
                }
                let blocked = room_objects
                    .near(nx, ny)
                    .iter()
                    .any(|o| is_obstacle_type(o.get("type").as_str().unwrap_or("")));
                if !blocked {
                    dest = (nx, ny);
                    break;
                }
            }
            for (_, obj) in room_objects.iter() {
                if obj.get("type").as_str() == Some("creep")
                    && truthy(&obj.get("spawning"))
                    && obj.get("name").as_str() == Some(name.as_str())
                {
                    let cp = V::empty_obj();
                    cp.set(atom!("spawning"), V::Bool(false));
                    cp.set(atom!("x"), V::Num(dest.0 as f64));
                    cp.set(atom!("y"), V::Num(dest.1 as f64));
                    cp.set(
                        atom!("ageTime"),
                        V::Num((game_time + CREEP_LIFE_TIME) as f64),
                    );
                    bulk.update(Target::Obj(obj.clone()), &cp)
                        .map_err(|e| e.to_string())?;
                    break;
                }
            }
            let sp = V::empty_obj();
            sp.set(atom!("spawning"), V::Null);
            bulk.update(Target::Obj(spawn.clone()), &sp)
                .map_err(|e| e.to_string())?;
        }
    } else if to_number(&spawn.get("store").get("energy")).max(0.0) < SPAWN_ENERGY_START {
        // Auto-regen energy up to 300 in owned rooms (1 energy/tick vanilla).
        let e = to_number(&spawn.get("store").get("energy")).max(0.0);
        let p = V::empty_obj();
        let s = V::empty_obj();
        s.set(atom!("energy"), V::Num((e + 1.0).min(SPAWN_ENERGY_START)));
        p.set(atom!("store"), s);
        bulk.update(Target::Obj(spawn.clone()), &p)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) fn tick_creep(creep: &Rc<Node>, bulk: &mut Bulk, game_time: u64) -> Result<(), String> {
    if truthy(&creep.get("spawning")) {
        return Ok(());
    }
    let age_time = to_number(&creep.get("ageTime"));
    if age_time.is_finite() && age_time <= game_time as f64 {
        spawn_tombstone(creep, bulk, game_time);
        bulk.remove(Target::Obj(creep.clone()));
        return Ok(());
    }
    let fatigue = to_number(&creep.get("_fatigue"));
    if fatigue.is_finite() && fatigue > 0.0 {
        let move_parts = count_body_parts(creep, "move");
        let next_f = (fatigue - move_parts * 2.0).max(0.0);
        let p = V::empty_obj();
        p.set(atom!("fatigue"), V::Num(next_f));
        bulk.update(Target::Obj(creep.clone()), &p)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) fn tick_controller(ctrl: &Rc<Node>, bulk: &mut Bulk, game_time: u64) -> Result<(), String> {
    if truthy(&ctrl.get("user")) {
        let dt = to_number(&ctrl.get("downgradeTime"));
        if dt.is_finite() && dt <= game_time as f64 {
            let level = to_number(&ctrl.get("level")).max(0.0) as u8;
            let p = V::empty_obj();
            if level <= 1 {
                p.set(atom!("user"), V::Null);
                p.set(atom!("level"), V::Num(0.0));
                p.set(atom!("progress"), V::Num(0.0));
                p.set(atom!("downgradeTime"), V::Null);
            } else {
                let next_lv = level - 1;
                p.set(atom!("level"), V::Num(next_lv as f64));
                p.set(atom!("progress"), V::Num(0.0));
                p.set(
                    atom!("downgradeTime"),
                    V::Num((game_time + CONTROLLER_DOWNGRADE[next_lv as usize] / 2) as f64),
                );
            }
            bulk.update(Target::Obj(ctrl.clone()), &p)
                .map_err(|e| e.to_string())?;
        }
    } else if truthy(&ctrl.get("reservation")) {
        let end = to_number(&ctrl.get("reservation").get("endTime"));
        if end.is_finite() && end <= game_time as f64 {
            let p = V::empty_obj();
            p.set(atom!("reservation"), V::Null);
            bulk.update(Target::Obj(ctrl.clone()), &p)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub(crate) fn tick_energy(obj: &Rc<Node>, bulk: &mut Bulk) -> Result<(), String> {
    let res_v = obj.get("resourceType");
    let res = res_v.as_str().unwrap_or("energy");
    let amt = to_number(&obj.get(res)).max(0.0);
    let decay = (amt / ENERGY_DECAY).ceil().max(1.0);
    let left = amt - decay;
    if left <= 0.0 {
        bulk.remove(Target::Obj(obj.clone()));
    } else {
        let p = V::empty_obj();
        p.set(Atom::new(res), V::Num(left));
        bulk.update(Target::Obj(obj.clone()), &p)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) fn tick_road(obj: &Rc<Node>, bulk: &mut Bulk, game_time: u64) -> Result<(), String> {
    if to_number(&obj.get("nextDecayTime")) <= game_time as f64 {
        let hits = to_number(&obj.get("hits")) - ROAD_DECAY_AMOUNT;
        if hits <= 0.0 {
            bulk.remove(Target::Obj(obj.clone()));
        } else {
            let p = V::empty_obj();
            p.set(atom!("hits"), V::Num(hits));
            p.set(
                atom!("nextDecayTime"),
                V::Num((game_time + ROAD_DECAY_TIME) as f64),
            );
            bulk.update(Target::Obj(obj.clone()), &p)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub(crate) fn tick_container(
    obj: &Rc<Node>,
    bulk: &mut Bulk,
    game_time: u64,
    owned: bool,
) -> Result<(), String> {
    if to_number(&obj.get("nextDecayTime")) <= game_time as f64 {
        let hits = to_number(&obj.get("hits")) - CONTAINER_DECAY;
        if hits <= 0.0 {
            bulk.remove(Target::Obj(obj.clone()));
        } else {
            let interval = if owned {
                CONTAINER_DECAY_TIME_OWNED
            } else {
                CONTAINER_DECAY_TIME
            };
            let p = V::empty_obj();
            p.set(atom!("hits"), V::Num(hits));
            p.set(atom!("nextDecayTime"), V::Num((game_time + interval) as f64));
            bulk.update(Target::Obj(obj.clone()), &p)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub(crate) fn spawn_tombstone(creep: &Rc<Node>, bulk: &mut Bulk, game_time: u64) {
    let (x, y) = obj_pos(creep);
    let room = creep.get("room").as_str().unwrap_or("").to_string();
    let body_len = match creep.get("body") {
        V::Arr(a) => a.borrow().len() as u64,
        _ => 1,
    };
    let tomb = V::empty_obj();
    tomb.set(atom!("type"), V::str("tombstone"));
    tomb.set(atom!("room"), V::str(room.as_str()));
    tomb.set(atom!("x"), V::Num(x as f64));
    tomb.set(atom!("y"), V::Num(y as f64));
    tomb.set(
        atom!("deathTime"),
        V::Num((game_time + body_len * TOMBSTONE_DECAY_PER_PART) as f64),
    );
    tomb.set(atom!("store"), creep.get("store"));
    bulk.insert(&tomb, None);
}

pub(crate) fn create_energy(room: &str, x: i32, y: i32, amount: f64, res: &str, bulk: &mut Bulk) {
    if amount <= 0.0 {
        return;
    }
    let e = V::empty_obj();
    e.set(atom!("type"), V::str("energy"));
    e.set(atom!("room"), V::str(room));
    e.set(atom!("x"), V::Num(x as f64));
    e.set(atom!("y"), V::Num(y as f64));
    e.set(atom!("resourceType"), V::str(res));
    e.set(Atom::new(res), V::Num(amount));
    bulk.insert(&e, None);
}
