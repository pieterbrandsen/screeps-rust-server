// mirror: @screeps/engine/src/utils.js
// parity: FAITHFUL
//! Shared engine helpers (room name math, terrain codecs, get_diff, distance, cost formulas).

use crate::constants::{GCL_MULTIPLY, GCL_POW};
use crate::doc::{Atom, DocRef, Obj, Val};
use std::collections::HashMap;

/// The number in the room's name: 3 for W3 as well as for E3.
pub fn room_number(coordinate: i32) -> i32 {
    if coordinate < 0 { -coordinate - 1 } else { coordinate }
}

/// The nine rooms in the middle of a sector.
pub fn is_center(x: i32, y: i32) -> bool {
    [x, y].iter().all(|c| (4..=6).contains(&(room_number(*c) % 10)))
}

pub fn get_room_name_from_xy(x: i32, y: i32) -> String {
    let sx = if x < 0 {
        format!("W{}", -x - 1)
    } else {
        format!("E{x}")
    };
    let sy = if y < 0 {
        format!("N{}", -y - 1)
    } else {
        format!("S{y}")
    };
    format!("{sx}{sy}")
}

pub fn room_name_to_xy(name: &str) -> Option<(i32, i32)> {
    let b = name.as_bytes();
    if b.len() < 4 {
        return None;
    }
    let hdir = b[0];
    let mut i = 1;
    let x_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == x_start || i >= b.len() {
        return None;
    }
    let mut xx: i32 = name[x_start..i].parse().ok()?;
    let vdir = b[i];
    i += 1;
    let y_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == y_start || i != b.len() {
        return None;
    }
    let mut yy: i32 = name[y_start..i].parse().ok()?;
    match hdir {
        b'W' | b'w' => xx = -xx - 1,
        b'E' | b'e' => {}
        _ => return None,
    }
    match vdir {
        b'N' | b'n' => yy = -yy - 1,
        b'S' | b's' => {}
        _ => return None,
    }
    Some((xx, yy))
}

#[inline]
pub fn chebyshev_dist(x1: i32, y1: i32, x2: i32, y2: i32) -> i32 {
    (x1 - x2).abs().max((y1 - y2).abs())
}

pub fn offsets_by_direction(dir: u8) -> Option<(i32, i32)> {
    match dir {
        1 => Some((0, -1)),
        2 => Some((1, -1)),
        3 => Some((1, 0)),
        4 => Some((1, 1)),
        5 => Some((0, 1)),
        6 => Some((-1, 1)),
        7 => Some((-1, 0)),
        8 => Some((-1, -1)),
        _ => None,
    }
}

/// Computes vanilla `common.getDiff(oldDocs, newDocs)` skipping pointer-equal `DocRef`s.
pub fn get_diff(old_docs: &[DocRef], new_docs: &[DocRef]) -> Obj {
    let mut old_idx: HashMap<&str, &DocRef> = HashMap::with_capacity(old_docs.len());
    for d in old_docs {
        if let Some(id) = d.id() {
            old_idx.insert(id, d);
        }
    }
    let mut new_idx: HashMap<&str, &DocRef> = HashMap::with_capacity(new_docs.len());
    for d in new_docs {
        if let Some(id) = d.id() {
            new_idx.insert(id, d);
        }
    }

    let mut result = Obj::new();
    for old_doc in old_docs {
        let Some(id) = old_doc.id() else { continue };
        match new_idx.get(id) {
            None => result.set(Atom::new(id), Val::Null),
            Some(new_doc) => {
                if std::sync::Arc::ptr_eq(old_doc, new_doc) {
                    continue;
                }
                let mut diff = Obj::new();
                for (k, ov) in &old_doc.obj.entries {
                    if k.as_str() == "_id" {
                        continue;
                    }
                    match new_doc.obj.get_atom(k) {
                        None | Some(Val::Undef) => diff.set(k.clone(), Val::Null),
                        Some(nv) => {
                            if let (Val::Obj(oo), Val::Obj(no)) = (ov, nv) {
                                let mut sub = Obj::new();
                                for (sk, sov) in &oo.entries {
                                    match no.get_atom(sk) {
                                        None | Some(Val::Undef) => sub.set(sk.clone(), Val::Null),
                                        Some(snv) if snv != sov => sub.set(sk.clone(), snv.clone()),
                                        _ => {}
                                    }
                                }
                                for (sk, snv) in &no.entries {
                                    if oo.get_atom(sk).is_none() {
                                        sub.set(sk.clone(), snv.clone());
                                    }
                                }
                                if !sub.is_empty() {
                                    diff.set(k.clone(), Val::Obj(sub));
                                }
                            } else if ov != nv {
                                diff.set(k.clone(), nv.clone());
                            }
                        }
                    }
                }
                for (k, nv) in &new_doc.obj.entries {
                    if k.as_str() == "_id" {
                        continue;
                    }
                    if old_doc.obj.get_atom(k).is_none() && !nv.is_undef() {
                        diff.set(k.clone(), nv.clone());
                    }
                }
                if !diff.is_empty() {
                    result.set(Atom::new(id), Val::Obj(diff));
                }
            }
        }
    }
    for new_doc in new_docs {
        let Some(id) = new_doc.id() else { continue };
        if !old_idx.contains_key(id) {
            result.set(Atom::new(id), Val::Obj(new_doc.obj.clone()));
        }
    }
    result
}

/// Computes `utils.calcRoomsDistance(r1, r2, continuous)`.
pub fn calc_rooms_distance(room1: &str, room2: &str, world_size: i32, continuous: bool) -> Option<i32> {
    let (x1, y1) = room_name_to_xy(room1)?;
    let (x2, y2) = room_name_to_xy(room2)?;
    let mut dx = (x2 - x1).abs();
    let mut dy = (y2 - y1).abs();
    if continuous && world_size > 0 {
        dx = dx.min(world_size - dx);
        dy = dy.min(world_size - dy);
    }
    Some(dx.max(dy))
}

/// Computes `utils.calcNeededGcl(gclLevel)`.
pub fn calc_needed_gcl(gcl_level: u32) -> f64 {
    GCL_MULTIPLY.get() * (gcl_level.saturating_sub(1) as f64).powf(GCL_POW.get())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom;
    use crate::doc::Doc;

    #[test]
    fn room_math_and_get_diff_match_vanilla() {
        assert_eq!(room_name_to_xy("W0N0"), Some((-1, -1)));
        assert_eq!(room_name_to_xy("E0S0"), Some((0, 0)));
        assert_eq!(get_room_name_from_xy(-8, -4), "W7N3");
        assert_eq!(calc_rooms_distance("W0N0", "E1N0", 20, false), Some(2));
        assert_eq!(calc_needed_gcl(1), 0.0);
        assert_eq!(calc_needed_gcl(2), 1_000_000.0);

        let mut o1 = Obj::new();
        o1.set(atom!("_id"), Val::str("a"));
        o1.set(atom!("energy"), Val::Num(10.0));
        let d1 = Doc::new(1, o1.clone());
        let mut o2 = o1;
        o2.set(atom!("energy"), Val::Num(5.0));
        let d2 = Doc::new(1, o2);
        let diff = get_diff(&[d1.clone()], &[d2]);
        assert_eq!(
            diff.get("a").and_then(Val::as_obj).and_then(|o| o.get("energy")),
            Some(&Val::Num(5.0))
        );
        assert!(get_diff(&[d1.clone()], &[d1]).is_empty());
    }
}
