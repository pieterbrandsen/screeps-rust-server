// mirror: @screeps/engine/src/processor/intents/movement.js
// parity: FAITHFUL
//! Exact Rust port of Screeps `movement.js`:
//! - rate1 (swap=100, else affectedCnt), rate2 (`_pulled`), rate3 (`_pull`), rate4 (`moves/weight`)
//! - stable registration-order tie-breaking
//! - live carry weight computed from the **end** of `body`
//! - recursive cascade removal when a mover is blocked
//! - pull train validation & edge-tile fatigue reset

use crate::atom;
use crate::constants::{
    is_obstacle_type, CARRY_CAPACITY, TERRAIN_MASK_WALL,
};
use crate::live::{to_number, truthy, Node, RoomObjects, V};
use crate::world::RoomTerrain;
use std::collections::HashMap;
use std::rc::Rc;

pub struct Movement {
    /// Tile `(x, y)` -> list of objects requesting to enter, in registration order.
    matrix: HashMap<(i32, i32), Vec<Rc<Node>>>,
    /// The requested tiles in the order they were first asked for, so that a tick can be repeated.
    order: Vec<(i32, i32)>,
    /// Resolved tile `(x, y)` -> winning object.
    resolved: HashMap<(i32, i32), Rc<Node>>,
    /// Object ID -> resolved destination `(x, y)` (or `None` if cancelled).
    objects: HashMap<String, Option<(i32, i32)>>,
    /// Tile `(x, y)` -> count of intents targeting it.
    affected_cnt: HashMap<(i32, i32), usize>,
}

impl Default for Movement {
    fn default() -> Self {
        Self::new()
    }
}

impl Movement {
    pub fn new() -> Self {
        Self {
            matrix: HashMap::new(),
            order: Vec::new(),
            resolved: HashMap::new(),
            objects: HashMap::new(),
            affected_cnt: HashMap::new(),
        }
    }

    /// Clears all per-tick maps while retaining heap capacity for reuse.
    #[inline]
    pub fn clear(&mut self) {
        self.matrix.clear();
        self.order.clear();
        self.resolved.clear();
        self.objects.clear();
        self.affected_cnt.clear();
    }

    pub fn add(&mut self, obj: &Rc<Node>, dx: i32, dy: i32) {
        let x = (to_number(&obj.get("x")) as i32 + dx).clamp(0, 49);
        let y = (to_number(&obj.get("y")) as i32 + dy).clamp(0, 49);
        let asked = self.matrix.entry((x, y)).or_default();
        if asked.is_empty() {
            self.order.push((x, y));
        }
        asked.push(obj.clone());
        *self.affected_cnt.entry((x, y)).or_insert(0) += 1;
    }

    pub fn add_pulling(&self, obj: &Rc<Node>, target: &Rc<Node>, room_objects: &RoomObjects) {
        let obj_id = obj.get("_id").as_str().unwrap_or("").to_string();
        let mut cur = target.clone();
        for _ in 0..64 {
            let cid_v = cur.get("_id");
            let cid = cid_v.as_str().unwrap_or("");
            if cid == obj_id {
                return;
            }
            if let V::Str(next_id) = cur.get("_pull") {
                if let Some(next_obj) = room_objects.get(&next_id) {
                    cur = next_obj;
                    continue;
                }
            }
            break;
        }
        let target_id = target.get("_id").as_str().unwrap_or("").to_string();
        obj.set(atom!("_pull"), V::str(target_id));
        target.set(atom!("_pulled"), V::str(obj_id));
    }

    pub fn remove_pulling(&self, obj: &Rc<Node>, room_objects: &RoomObjects) {
        if let V::Str(tid) = obj.get("_pull") {
            if let Some(t) = room_objects.get(&tid) {
                t.delete("_pulled");
            }
        }
        obj.delete("_pull");
    }

    pub fn is_tile_busy(&self, x: i32, y: i32) -> bool {
        self.matrix.contains_key(&(x, y)) || self.resolved.contains_key(&(x, y))
    }

    pub fn check(&mut self, room_objects: &RoomObjects, terrain: &RoomTerrain, safe_mode_user: Option<&str>) {
        // Resolve each contested tile using vanilla rate1..rate4, preserving registration order on ties.
        let keys = self.order.clone();
        for &(x, y) in &keys {
            let candidates = &self.matrix[&(x, y)];
            let winner = if candidates.len() == 1 {
                candidates[0].clone()
            } else {
                let mut scored: Vec<(usize, i32, i32, i32, f64, Rc<Node>)> =
                    Vec::with_capacity(candidates.len());
                for (reg_idx, obj) in candidates.iter().enumerate() {
                    let ox = to_number(&obj.get("x")) as i32;
                    let oy = to_number(&obj.get("y")) as i32;
                    let is_power = obj.get("type").as_str() == Some("powerCreep");
                    let moves = if is_power {
                        0.0
                    } else {
                        calc_move_effectiveness(obj)
                    };
                    let mut weight = if is_power {
                        0usize
                    } else {
                        calc_non_carry_weight(obj) + calc_resources_weight(obj)
                    };
                    if weight == 0 {
                        weight = 1;
                    }
                    let mut rate1 = *self.affected_cnt.get(&(ox, oy)).unwrap_or(&0) as i32;
                    if let Some(origin_movers) = self.matrix.get(&(ox, oy)) {
                        if origin_movers.iter().any(|m| {
                            to_number(&m.get("x")) as i32 == x && to_number(&m.get("y")) as i32 == y
                        }) {
                            rate1 = 100;
                        }
                    }
                    let rate2 = if truthy(&obj.get("_pulled")) { 1 } else { 0 };
                    let rate3 = if truthy(&obj.get("_pull")) { 1 } else { 0 };
                    let rate4 = moves / (weight as f64);
                    scored.push((reg_idx, rate1, rate2, rate3, rate4, obj.clone()));
                }
                // Stable sort: higher rate wins; ties keep earlier registration order.
                scored.sort_by(|a, b| {
                    b.1.cmp(&a.1)
                        .then_with(|| b.2.cmp(&a.2))
                        .then_with(|| b.3.cmp(&a.3))
                        .then_with(|| b.4.partial_cmp(&a.4).unwrap_or(std::cmp::Ordering::Equal))
                        .then_with(|| a.0.cmp(&b.0))
                });
                scored[0].5.clone()
            };
            if let V::Str(id) = winner.get("_id") {
                self.objects.insert(id.to_string(), Some((x, y)));
            }
            self.resolved.insert((x, y), winner);
        }

        // Validate pull links, canMove, and obstacles; cascade removals to followers.
        for pos in keys {
            let Some(obj) = self.resolved.get(&pos).cloned() else {
                continue;
            };
            if let V::Str(puller_id) = obj.get("_pulled") {
                if let Some(puller) = room_objects.get(&puller_id) {
                    let obj_id_v = obj.get("_id");
                    let obj_id = obj_id_v.as_str().unwrap_or("");
                    let px = to_number(&puller.get("x")) as i32;
                    let py = to_number(&puller.get("y")) as i32;
                    if puller.get("_pull").as_str() != Some(obj_id) || (px, py) != pos {
                        puller.delete("_pull");
                        obj.delete("_pulled");
                    }
                }
            }
            if !can_move(&obj)
                || self.has_obstacle_at(pos.0, pos.1, &obj, room_objects, terrain, safe_mode_user)
            {
                self.remove_from_resolved(pos);
            }
        }
        // From here on a tile is taken only by the one that really moves there.
        self.matrix.clear();
    }

    fn remove_from_resolved(&mut self, pos: (i32, i32)) {
        let Some(obj) = self.resolved.remove(&pos) else {
            return;
        };
        if let V::Str(id) = obj.get("_id") {
            self.objects.insert(id.to_string(), None);
        }
        let origin = (
            to_number(&obj.get("x")) as i32,
            to_number(&obj.get("y")) as i32,
        );
        if self.resolved.contains_key(&origin) {
            self.remove_from_resolved(origin);
        }
    }

    fn has_obstacle_at(
        &self,
        x: i32,
        y: i32,
        mover: &Rc<Node>,
        room_objects: &RoomObjects,
        terrain: &RoomTerrain,
        safe_mode_user: Option<&str>,
    ) -> bool {
        let mover_user_v = mover.get("user");
        let mover_user = mover_user_v.as_str().unwrap_or("");
        let mut has_road = false;
        for obj in room_objects.near(x, y) {
            let t_v = obj.get("type");
            let t = t_v.as_str().unwrap_or("");
            if t == "creep" || t == "powerCreep" {
                let oid_v = obj.get("_id");
                let oid = oid_v.as_str().unwrap_or("");
                let is_moving_away = matches!(self.objects.get(oid), Some(Some(_)));
                if !is_moving_away {
                    let ouser_v = obj.get("user");
                    let ouser = ouser_v.as_str().unwrap_or("");
                    let blocked = match safe_mode_user {
                        None => true,
                        Some(sm) if sm != mover_user => true,
                        Some(_) => mover_user == ouser,
                    };
                    if blocked {
                        return true;
                    }
                }
            } else if is_obstacle_type(t) {
                return true;
            } else if t == "rampart" {
                let is_public = truthy(&obj.get("isPublic"));
                let ouser_v = obj.get("user");
                let ouser = ouser_v.as_str().unwrap_or("");
                if !is_public && ouser != mover_user {
                    return true;
                }
            } else if t == "constructionSite" {
                let ouser_v = obj.get("user");
                let ouser = ouser_v.as_str().unwrap_or("");
                let st_v = obj.get("structureType");
                let st = st_v.as_str().unwrap_or("");
                if ouser == mover_user && is_obstacle_type(st) {
                    return true;
                }
            } else if t == "road" {
                has_road = true;
            }
        }
        (terrain.at(x as usize, y as usize) & TERRAIN_MASK_WALL) != 0 && !has_road
    }

    /// Where the object goes this tick, once every contested tile is decided.
    pub fn destination(&self, obj: &Rc<Node>) -> Option<(i32, i32)> {
        let to = self.objects.get(obj.get("_id").as_str()?).copied().flatten()?;
        can_move(obj).then_some(to)
    }
}

pub fn can_move(obj: &Rc<Node>) -> bool {
    if obj.get("type").as_str() == Some("powerCreep") {
        return true;
    }
    if truthy(&obj.get("_pulled")) {
        return true;
    }
    let old_fatigue = to_number(&obj.get("_oldFatigue"));
    if old_fatigue.is_finite() && old_fatigue > 0.0 {
        return false;
    }
    if let V::Arr(body) = obj.get("body") {
        return body.borrow().iter().any(|p| {
            p.get("type").as_str() == Some("move") && to_number(&p.get("hits")) > 0.0
        });
    }
    false
}

fn calc_move_effectiveness(obj: &Rc<Node>) -> f64 {
    let mut power = 0.0;
    if let V::Arr(body) = obj.get("body") {
        for p in body.borrow().iter() {
            if p.get("type").as_str() == Some("move") && to_number(&p.get("hits")) > 0.0 {
                let mult = match p.get("boost").as_str() {
                    Some("ZO") => 2.0,
                    Some("ZHO2") => 3.0,
                    Some("XZHO2") => 4.0,
                    _ => 1.0,
                };
                power += mult;
            }
        }
    }
    power
}

pub fn calc_non_carry_weight(obj: &Rc<Node>) -> usize {
    match obj.get("body") {
        V::Arr(body) => body
            .borrow()
            .iter()
            .filter(|p| {
                let t_v = p.get("type");
                let t = t_v.as_str().unwrap_or("");
                t != "move" && t != "carry"
            })
            .count(),
        _ => 0,
    }
}

/// Live carry weight computed from the **end** of `body` (vanilla `movement.js`).
pub fn calc_resources_weight(obj: &Rc<Node>) -> usize {
    let mut total_carry = 0.0f64;
    if let V::Obj(store) = obj.get("store") {
        for k in store.keys() {
            let v = to_number(&store.get(k.as_str()));
            if v.is_finite() && v > 0.0 {
                total_carry += v;
            }
        }
    }
    if total_carry <= 0.0 {
        return 0;
    }
    let mut weight = 0usize;
    if let V::Arr(body) = obj.get("body") {
        let items = body.borrow();
        for part in items.iter().rev() {
            if total_carry <= 0.0 {
                break;
            }
            if part.get("type").as_str() != Some("carry") || to_number(&part.get("hits")) <= 0.0 {
                continue;
            }
            let boost = match part.get("boost").as_str() {
                Some("KH") => 2.0,
                Some("KH2O") => 3.0,
                Some("XKH2O") => 4.0,
                _ => 1.0,
            };
            total_carry -= total_carry.min(CARRY_CAPACITY.get() * boost);
            weight += 1;
        }
    }
    weight
}
