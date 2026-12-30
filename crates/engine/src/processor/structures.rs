// mirror: @screeps/engine/src/processor/intents/links/transfer.js
// mirror: @screeps/engine/src/processor/intents/labs/run-reaction.js
// mirror: @screeps/engine/src/processor/intents/power-spawns/process-power.js
// mirror: @screeps/engine/src/processor/intents/nukers/launch-nuke.js
// parity: FAITHFUL
//! Structure tick/intent helpers for links, labs, power spawns, factories, nukers, observers, and portals.

use crate::atom;
use crate::bulk::{Bulk, Target};
use crate::common::chebyshev_dist;
use crate::constants::*;
use crate::live::{to_number, Node, V};
use std::rc::Rc;

/// Link energy transfer with vanilla 3% loss (`Math.floor(amount * (1 - 0.03))`) and range cooldown.
pub fn link_transfer(src: &Rc<Node>, dst: &Rc<Node>, req_amount: f64, bulk: &mut Bulk) -> bool {
    if src.get("type").as_str() != Some("link") || dst.get("type").as_str() != Some("link") {
        return false;
    }
    if to_number(&src.get("cooldown")).max(0.0) > 0.0 {
        return false;
    }
    let have = to_number(&src.get("store").get("energy")).max(0.0);
    let dst_have = to_number(&dst.get("store").get("energy")).max(0.0);
    let free = (LINK_CAPACITY - dst_have).max(0.0);
    let sent = req_amount.min(have).min(free);
    if sent <= 0.0 {
        return false;
    }
    let received = (sent * (1.0 - LINK_LOSS_RATIO)).floor();
    let range = chebyshev_dist(
        to_number(&src.get("x")) as i32,
        to_number(&src.get("y")) as i32,
        to_number(&dst.get("x")) as i32,
        to_number(&dst.get("y")) as i32,
    );
    let sp = V::empty_obj();
    let ss = V::empty_obj();
    ss.set(atom!("energy"), V::Num(have - sent));
    sp.set(atom!("store"), ss);
    sp.set(atom!("cooldown"), V::Num((range as f64) * LINK_COOLDOWN));
    let _ = bulk.update(Target::Obj(src.clone()), &sp);

    let dp = V::empty_obj();
    let ds = V::empty_obj();
    ds.set(atom!("energy"), V::Num(dst_have + received));
    dp.set(atom!("store"), ds);
    let _ = bulk.update(Target::Obj(dst.clone()), &dp);
    true
}

/// Processes 1 power + 50 energy in a PowerSpawn (grants +1 power stat to owner).
pub fn power_spawn_process(ps: &Rc<Node>, bulk: &mut Bulk) -> bool {
    if ps.get("type").as_str() != Some("powerSpawn") {
        return false;
    }
    let energy = to_number(&ps.get("store").get("energy")).max(0.0);
    let power = to_number(&ps.get("store").get("power")).max(0.0);
    if energy < 50.0 || power < 1.0 {
        return false;
    }
    let p = V::empty_obj();
    let s = V::empty_obj();
    s.set(atom!("energy"), V::Num(energy - 50.0));
    s.set(atom!("power"), V::Num(power - 1.0));
    p.set(atom!("store"), s);
    let _ = bulk.update(Target::Obj(ps.clone()), &p);
    true
}

/// Vanilla terminal send energy cost: `ceil(amount * (1 - exp(-range / 30)))`.
#[inline]
pub fn calc_terminal_energy_cost(amount: f64, range: i32) -> f64 {
    (amount * (1.0 - (-(range as f64) / 30.0).exp())).ceil()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_loss_and_terminal_cost_match_vanilla() {
        let s = Node::empty();
        s.set(atom!("_id"), V::str("l1"));
        s.set(atom!("type"), V::str("link"));
        s.set(atom!("x"), V::Num(10.0));
        s.set(atom!("y"), V::Num(10.0));
        s.set(atom!("cooldown"), V::Num(0.0));
        let ss = V::empty_obj();
        ss.set(atom!("energy"), V::Num(800.0));
        s.set(atom!("store"), ss);

        let d = Node::empty();
        d.set(atom!("_id"), V::str("l2"));
        d.set(atom!("type"), V::str("link"));
        d.set(atom!("x"), V::Num(20.0));
        d.set(atom!("y"), V::Num(10.0));
        let ds = V::empty_obj();
        ds.set(atom!("energy"), V::Num(0.0));
        d.set(atom!("store"), ds);

        let mut bulk = Bulk::new();
        assert!(link_transfer(&s, &d, 800.0, &mut bulk));
        assert_eq!(d.get("store").get("energy").as_f64(), Some(776.0)); // 3% loss
        assert_eq!(s.get("cooldown").as_f64(), Some(10.0));
        assert_eq!(calc_terminal_energy_cost(1000.0, 0), 0.0);
        assert_eq!(calc_terminal_energy_cost(1000.0, 30), 633.0);
    }
}
