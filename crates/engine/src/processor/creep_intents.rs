//! Creep intent handlers (`harvest`, `transfer`, `withdraw`, `pickup`, `drop`, `upgrade`, `build`, `repair`).

use crate::atom;
use crate::bulk::{Bulk, Target};
use crate::common::chebyshev_dist;
use crate::constants::*;
use crate::doc::Atom;
use crate::live::{to_number, Node, V};
use crate::processor::structure_tick::create_energy;
use std::rc::Rc;

pub(crate) fn count_body_parts(obj: &Rc<Node>, part_type: &str) -> f64 {
    let mut count = 0.0;
    if let V::Arr(body) = obj.get("body") {
        for p in body.borrow().iter() {
            if p.get("type").as_str() == Some(part_type) && to_number(&p.get("hits")) > 0.0 {
                count += 1.0;
            }
        }
    }
    count
}

pub(crate) fn store_used(obj: &Rc<Node>) -> f64 {
    let mut sum = 0.0;
    if let V::Obj(s) = obj.get("store") {
        for k in s.keys() {
            let v = to_number(&s.get(k.as_str()));
            if v.is_finite() && v > 0.0 {
                sum += v;
            }
        }
    }
    sum
}

pub(crate) fn store_capacity(obj: &Rc<Node>, res: &str) -> f64 {
    let cap_res = obj.get("storeCapacityResource");
    if let V::Obj(m) = cap_res {
        let specific = to_number(&m.get(res));
        if specific.is_finite() && specific > 0.0 {
            return specific;
        }
    }
    to_number(&obj.get("storeCapacity")).max(0.0)
}

pub(crate) fn obj_pos(obj: &Rc<Node>) -> (i32, i32) {
    (to_number(&obj.get("x")) as i32, to_number(&obj.get("y")) as i32)
}

pub(crate) fn handle_harvest(
    creep: &Rc<Node>,
    target: &Rc<Node>,
    bulk: &mut Bulk,
    game_time: u64,
) -> Result<bool, String> {
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(target);
    if chebyshev_dist(cx, cy, tx, ty) > 1 {
        return Ok(false);
    }
    if target.get("type").as_str() != Some("source") {
        return Ok(false);
    }
    let work = count_body_parts(creep, "work");
    if work <= 0.0 {
        return Ok(false);
    }
    let avail = to_number(&target.get("energy"));
    if avail <= 0.0 {
        return Ok(false);
    }
    let cap = store_capacity(creep, "energy");
    let free = (cap - store_used(creep)).max(0.0);
    let harvested = (work * HARVEST_POWER).min(avail);
    let stored = harvested.min(free);

    let s_patch = V::empty_obj();
    s_patch.set(atom!("energy"), V::Num(avail - harvested));
    if !to_number(&target.get("nextRegenerationTime")).is_finite()
        || to_number(&target.get("nextRegenerationTime")) <= game_time as f64
    {
        s_patch.set(
            atom!("nextRegenerationTime"),
            V::Num((game_time + ENERGY_REGEN_TIME) as f64),
        );
    }
    bulk.update(Target::Obj(target.clone()), &s_patch)
        .map_err(|e| e.to_string())?;

    if stored > 0.0 {
        let cur = to_number(&creep.get("store").get("energy")).max(0.0);
        let c_patch = V::empty_obj();
        let st = V::empty_obj();
        st.set(atom!("energy"), V::Num(cur + stored));
        c_patch.set(atom!("store"), st);
        bulk.update(Target::Obj(creep.clone()), &c_patch)
            .map_err(|e| e.to_string())?;
    }
    Ok(true)
}

pub(crate) fn handle_transfer(
    creep: &Rc<Node>,
    target: &Rc<Node>,
    res: &str,
    req_amount: f64,
    bulk: &mut Bulk,
) -> Result<Option<f64>, String> {
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(target);
    if chebyshev_dist(cx, cy, tx, ty) > 1 || req_amount <= 0.0 {
        return Ok(None);
    }
    let have = to_number(&creep.get("store").get(res)).max(0.0);
    let t_cap = store_capacity(target, res);
    let t_used = to_number(&target.get("store").get(res)).max(0.0);
    let free = (t_cap - t_used).max(0.0);
    let amount = req_amount.min(have).min(free);
    if amount <= 0.0 {
        return Ok(None);
    }
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(Atom::new(res), V::Num(have - amount));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;

    let tp = V::empty_obj();
    let ts = V::empty_obj();
    ts.set(Atom::new(res), V::Num(t_used + amount));
    tp.set(atom!("store"), ts);
    bulk.update(Target::Obj(target.clone()), &tp)
        .map_err(|e| e.to_string())?;
    Ok(Some(amount))
}

pub(crate) fn handle_withdraw(
    creep: &Rc<Node>,
    target: &Rc<Node>,
    res: &str,
    req_amount: f64,
    bulk: &mut Bulk,
) -> Result<Option<f64>, String> {
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(target);
    if chebyshev_dist(cx, cy, tx, ty) > 1 || req_amount <= 0.0 {
        return Ok(None);
    }
    let have = to_number(&target.get("store").get(res)).max(0.0);
    let free = (store_capacity(creep, res) - store_used(creep)).max(0.0);
    let amount = req_amount.min(have).min(free);
    if amount <= 0.0 {
        return Ok(None);
    }
    let c_have = to_number(&creep.get("store").get(res)).max(0.0);
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(Atom::new(res), V::Num(c_have + amount));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;

    let tp = V::empty_obj();
    let ts = V::empty_obj();
    ts.set(Atom::new(res), V::Num(have - amount));
    tp.set(atom!("store"), ts);
    bulk.update(Target::Obj(target.clone()), &tp)
        .map_err(|e| e.to_string())?;
    Ok(Some(amount))
}

pub(crate) fn handle_pickup(
    creep: &Rc<Node>,
    target: &Rc<Node>,
    bulk: &mut Bulk,
) -> Result<Option<f64>, String> {
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(target);
    if chebyshev_dist(cx, cy, tx, ty) > 1 || target.get("type").as_str() != Some("energy") {
        return Ok(None);
    }
    let res_v = target.get("resourceType");
    let res = res_v.as_str().unwrap_or("energy");
    let avail = to_number(&target.get(res)).max(0.0);
    let free = (store_capacity(creep, res) - store_used(creep)).max(0.0);
    let amount = avail.min(free);
    if amount <= 0.0 {
        return Ok(None);
    }
    let c_have = to_number(&creep.get("store").get(res)).max(0.0);
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(Atom::new(res), V::Num(c_have + amount));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;

    if avail - amount <= 0.0 {
        bulk.remove(Target::Obj(target.clone()));
    } else {
        let tp = V::empty_obj();
        tp.set(Atom::new(res), V::Num(avail - amount));
        bulk.update(Target::Obj(target.clone()), &tp)
            .map_err(|e| e.to_string())?;
    }
    Ok(Some(amount))
}

pub(crate) fn handle_drop(
    creep: &Rc<Node>,
    res: &str,
    req_amount: f64,
    room: &str,
    bulk: &mut Bulk,
) -> Result<Option<f64>, String> {
    let have = to_number(&creep.get("store").get(res)).max(0.0);
    let amount = req_amount.min(have);
    if amount <= 0.0 {
        return Ok(None);
    }
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(Atom::new(res), V::Num(have - amount));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;
    let (x, y) = obj_pos(creep);
    create_energy(room, x, y, amount, res, bulk);
    Ok(Some(amount))
}

pub(crate) fn handle_upgrade(
    creep: &Rc<Node>,
    controller: &Rc<Node>,
    bulk: &mut Bulk,
    game_time: u64,
) -> Result<Option<(String, f64)>, String> {
    if controller.get("type").as_str() != Some("controller") {
        return Ok(None);
    }
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(controller);
    if chebyshev_dist(cx, cy, tx, ty) > 3 {
        return Ok(None);
    }
    let work = count_body_parts(creep, "work");
    let have = to_number(&creep.get("store").get("energy")).max(0.0);
    let amount = (work * UPGRADE_CONTROLLER_POWER).min(have);
    if amount <= 0.0 {
        return Ok(None);
    }
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(atom!("energy"), V::Num(have - amount));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;

    let mut level = to_number(&controller.get("level")).max(0.0) as u8;
    let mut progress = to_number(&controller.get("progress")).max(0.0) + amount;
    let mut downgrade_time = to_number(&controller.get("downgradeTime"));
    if level >= 1 && level <= 8 {
        let cap = (game_time + CONTROLLER_DOWNGRADE[level as usize]) as f64;
        if !downgrade_time.is_finite() || downgrade_time < cap {
            downgrade_time = cap;
        }
    }
    while level >= 1 && level < 8 {
        let needed = CONTROLLER_LEVELS[level as usize];
        if progress >= needed {
            progress -= needed;
            level += 1;
            downgrade_time = (game_time + CONTROLLER_DOWNGRADE[level as usize]) as f64;
        } else {
            break;
        }
    }
    let tp = V::empty_obj();
    tp.set(atom!("level"), V::Num(level as f64));
    tp.set(atom!("progress"), V::Num(progress));
    if downgrade_time.is_finite() {
        tp.set(atom!("downgradeTime"), V::Num(downgrade_time));
    }
    bulk.update(Target::Obj(controller.clone()), &tp)
        .map_err(|e| e.to_string())?;

    let owner = controller
        .get("user")
        .as_str()
        .unwrap_or("")
        .to_string();
    Ok(Some((owner, amount)))
}

pub(crate) fn handle_build(
    creep: &Rc<Node>,
    site: &Rc<Node>,
    bulk: &mut Bulk,
    rcl: u8,
    game_time: u64,
) -> Result<bool, String> {
    if site.get("type").as_str() != Some("constructionSite") {
        return Ok(false);
    }
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(site);
    if chebyshev_dist(cx, cy, tx, ty) > 3 {
        return Ok(false);
    }
    let work = count_body_parts(creep, "work");
    let have = to_number(&creep.get("store").get("energy")).max(0.0);
    let progress = to_number(&site.get("progress")).max(0.0);
    let total = to_number(&site.get("progressTotal")).max(1.0);
    let amount = (work * BUILD_POWER).min(have).min((total - progress).max(0.0));
    if amount <= 0.0 {
        return Ok(false);
    }
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(atom!("energy"), V::Num(have - amount));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;

    if progress + amount >= total {
        let st = site.get("structureType").as_str().unwrap_or("road").to_string();
        let owner = site.get("user").as_str().unwrap_or("").to_string();
        let room = site.get("room").as_str().unwrap_or("").to_string();
        let new_struct = V::empty_obj();
        new_struct.set(atom!("type"), V::str(st.as_str()));
        new_struct.set(atom!("room"), V::str(room.as_str()));
        new_struct.set(atom!("x"), V::Num(tx as f64));
        new_struct.set(atom!("y"), V::Num(ty as f64));
        if !owner.is_empty() && st != "road" && st != "container" {
            new_struct.set(atom!("user"), V::str(owner.as_str()));
        }
        match st.as_str() {
            "extension" => {
                new_struct.set(atom!("hits"), V::Num(EXTENSION_HITS));
                new_struct.set(atom!("hitsMax"), V::Num(EXTENSION_HITS));
                let s = V::empty_obj();
                s.set(atom!("energy"), V::Num(0.0));
                new_struct.set(atom!("store"), s);
                let sc = V::empty_obj();
                sc.set(atom!("energy"), V::Num(extension_energy_capacity(rcl)));
                new_struct.set(atom!("storeCapacityResource"), sc);
            }
            "road" => {
                new_struct.set(atom!("hits"), V::Num(ROAD_HITS));
                new_struct.set(atom!("hitsMax"), V::Num(ROAD_HITS));
                new_struct.set(
                    atom!("nextDecayTime"),
                    V::Num((game_time + ROAD_DECAY_TIME) as f64),
                );
            }
            "container" => {
                new_struct.set(atom!("hits"), V::Num(CONTAINER_HITS));
                new_struct.set(atom!("hitsMax"), V::Num(CONTAINER_HITS));
                new_struct.set(atom!("store"), V::empty_obj());
                new_struct.set(atom!("storeCapacity"), V::Num(CONTAINER_CAPACITY));
                new_struct.set(
                    atom!("nextDecayTime"),
                    V::Num((game_time + CONTAINER_DECAY_TIME_OWNED) as f64),
                );
            }
            "spawn" => {
                new_struct.set(atom!("hits"), V::Num(SPAWN_HITS));
                new_struct.set(atom!("hitsMax"), V::Num(SPAWN_HITS));
                let s = V::empty_obj();
                s.set(atom!("energy"), V::Num(0.0));
                new_struct.set(atom!("store"), s);
                let sc = V::empty_obj();
                sc.set(atom!("energy"), V::Num(SPAWN_ENERGY_CAPACITY));
                new_struct.set(atom!("storeCapacityResource"), sc);
            }
            _ => {
                new_struct.set(atom!("hits"), V::Num(1000.0));
                new_struct.set(atom!("hitsMax"), V::Num(1000.0));
            }
        }
        bulk.remove(Target::Obj(site.clone()));
        bulk.insert(&new_struct, None);
    } else {
        let sp = V::empty_obj();
        sp.set(atom!("progress"), V::Num(progress + amount));
        bulk.update(Target::Obj(site.clone()), &sp)
            .map_err(|e| e.to_string())?;
    }
    Ok(true)
}

pub(crate) fn handle_repair(
    creep: &Rc<Node>,
    target: &Rc<Node>,
    bulk: &mut Bulk,
) -> Result<bool, String> {
    let (cx, cy) = obj_pos(creep);
    let (tx, ty) = obj_pos(target);
    if chebyshev_dist(cx, cy, tx, ty) > 3 {
        return Ok(false);
    }
    let hits = to_number(&target.get("hits"));
    let hits_max = to_number(&target.get("hitsMax"));
    if !hits_max.is_finite() || hits >= hits_max {
        return Ok(false);
    }
    let work = count_body_parts(creep, "work");
    let have = to_number(&creep.get("store").get("energy")).max(0.0);
    let max_energy = have.min((hits_max - hits) * REPAIR_COST).min(work * REPAIR_POWER * REPAIR_COST);
    let energy_used = max_energy.ceil().min(have);
    if energy_used <= 0.0 {
        return Ok(false);
    }
    let cp = V::empty_obj();
    let cs = V::empty_obj();
    cs.set(atom!("energy"), V::Num(have - energy_used));
    cp.set(atom!("store"), cs);
    bulk.update(Target::Obj(creep.clone()), &cp)
        .map_err(|e| e.to_string())?;

    let tp = V::empty_obj();
    tp.set(
        atom!("hits"),
        V::Num((hits + energy_used / REPAIR_COST).min(hits_max)),
    );
    bulk.update(Target::Obj(target.clone()), &tp)
        .map_err(|e| e.to_string())?;
    Ok(true)
}

