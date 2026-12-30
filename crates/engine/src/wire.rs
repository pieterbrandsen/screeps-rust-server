//! Zero-dependency compact binary wire codec for `TypedIntent` and `HotRoomState`
//! (inspired by `overtick-wire` / `postcard`, zero JSON and zero external crates).

use crate::doc::{Atom, Id};
use crate::intents::TypedIntent;
use crate::processor::hot_room::HotRoomState;

/// Encodes `intents` into `out` (appends). Format:
/// `varint(len)` followed by `[tag: u8, actor_id, ...fields]`.
pub fn encode_intents(intents: &[TypedIntent], out: &mut Vec<u8>) {
    write_varint(intents.len() as u64, out);
    for it in intents {
        match it {
            TypedIntent::Move { actor, direction } => {
                out.push(1);
                write_id(*actor, out);
                out.push(*direction);
            }
            TypedIntent::Harvest { actor, target } => {
                out.push(2);
                write_id(*actor, out);
                write_id(*target, out);
            }
            TypedIntent::Transfer { actor, target, resource, amount } => {
                out.push(3);
                write_id(*actor, out);
                write_id(*target, out);
                write_str(resource.as_str(), out);
                out.extend_from_slice(&amount.to_le_bytes());
            }
            TypedIntent::Withdraw { actor, target, resource, amount } => {
                out.push(4);
                write_id(*actor, out);
                write_id(*target, out);
                write_str(resource.as_str(), out);
                out.extend_from_slice(&amount.to_le_bytes());
            }
            TypedIntent::Pickup { actor, target } => {
                out.push(5);
                write_id(*actor, out);
                write_id(*target, out);
            }
            TypedIntent::Drop { actor, resource, amount } => {
                out.push(6);
                write_id(*actor, out);
                write_str(resource.as_str(), out);
                out.extend_from_slice(&amount.to_le_bytes());
            }
            TypedIntent::UpgradeController { actor, target } => {
                out.push(7);
                write_id(*actor, out);
                write_id(*target, out);
            }
            TypedIntent::Build { actor, target } => {
                out.push(8);
                write_id(*actor, out);
                write_id(*target, out);
            }
            TypedIntent::Repair { actor, target } => {
                out.push(9);
                write_id(*actor, out);
                write_id(*target, out);
            }
            TypedIntent::Attack { actor, target } => {
                out.push(10);
                write_id(*actor, out);
                write_id(*target, out);
            }
            TypedIntent::RangedAttack { actor, target } => {
                out.push(11);
                write_id(*actor, out);
                write_id(*target, out);
            }
            TypedIntent::Heal { actor, target } => {
                out.push(12);
                write_id(*actor, out);
                write_id(*target, out);
            }
            TypedIntent::RangedHeal { actor, target } => {
                out.push(13);
                write_id(*actor, out);
                write_id(*target, out);
            }
        }
    }
}

/// Decodes a batch of `TypedIntent`s previously produced by [`encode_intents`].
pub fn decode_intents(data: &[u8]) -> Result<Vec<TypedIntent>, &'static str> {
    let mut cur = data;
    let count = read_varint(&mut cur)? as usize;
    let mut out = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let tag = read_u8(&mut cur)?;
        let actor = read_id(&mut cur)?;
        let it = match tag {
            1 => TypedIntent::Move { actor, direction: read_u8(&mut cur)? },
            2 => TypedIntent::Harvest { actor, target: read_id(&mut cur)? },
            3 => TypedIntent::Transfer {
                actor,
                target: read_id(&mut cur)?,
                resource: Atom::new(read_str(&mut cur)?),
                amount: read_f64(&mut cur)?,
            },
            4 => TypedIntent::Withdraw {
                actor,
                target: read_id(&mut cur)?,
                resource: Atom::new(read_str(&mut cur)?),
                amount: read_f64(&mut cur)?,
            },
            5 => TypedIntent::Pickup { actor, target: read_id(&mut cur)? },
            6 => TypedIntent::Drop {
                actor,
                resource: Atom::new(read_str(&mut cur)?),
                amount: read_f64(&mut cur)?,
            },
            7 => TypedIntent::UpgradeController { actor, target: read_id(&mut cur)? },
            8 => TypedIntent::Build { actor, target: read_id(&mut cur)? },
            9 => TypedIntent::Repair { actor, target: read_id(&mut cur)? },
            10 => TypedIntent::Attack { actor, target: read_id(&mut cur)? },
            11 => TypedIntent::RangedAttack { actor, target: read_id(&mut cur)? },
            12 => TypedIntent::Heal { actor, target: read_id(&mut cur)? },
            13 => TypedIntent::RangedHeal { actor, target: read_id(&mut cur)? },
            _ => return Err("unknown intent tag"),
        };
        out.push(it);
    }
    Ok(out)
}

/// Encodes a `HotRoomState` SoA snapshot into compact binary bytes (zero JSON).
pub fn encode_hot_room(state: &HotRoomState, out: &mut Vec<u8>) {
    write_varint(state.creeps.len() as u64, out);
    for i in 0..state.creeps.len() {
        write_id(state.creeps.ids[i], out);
        out.push(state.creeps.x[i]);
        out.push(state.creeps.y[i]);
        out.extend_from_slice(&state.creeps.hits[i].to_le_bytes());
        out.extend_from_slice(&state.creeps.hits_max[i].to_le_bytes());
        out.extend_from_slice(&state.creeps.fatigue[i].to_le_bytes());
        out.extend_from_slice(&state.creeps.energy[i].to_le_bytes());
        out.extend_from_slice(&state.creeps.energy_cap[i].to_le_bytes());
        write_varint(state.creeps.age_time[i], out);
        out.push(state.creeps.spawning[i] as u8);
    }
    write_varint(state.sources.len() as u64, out);
    for i in 0..state.sources.len() {
        write_id(state.sources.ids[i], out);
        out.push(state.sources.x[i]);
        out.push(state.sources.y[i]);
        out.extend_from_slice(&state.sources.energy[i].to_le_bytes());
        out.extend_from_slice(&state.sources.energy_cap[i].to_le_bytes());
        write_varint(state.sources.next_regen[i], out);
    }
    write_varint(state.spawns.len() as u64, out);
    for i in 0..state.spawns.len() {
        write_id(state.spawns.ids[i], out);
        out.push(state.spawns.x[i]);
        out.push(state.spawns.y[i]);
        out.extend_from_slice(&state.spawns.energy[i].to_le_bytes());
        out.push(state.spawns.spawning[i] as u8);
    }
    match &state.controller {
        Some(c) => {
            out.push(1);
            write_id(c.id, out);
            out.push(c.x);
            out.push(c.y);
            out.push(c.level);
            out.extend_from_slice(&c.progress.to_le_bytes());
            write_varint(c.downgrade_time, out);
        }
        None => out.push(0),
    }
}

#[inline]
fn write_varint(mut n: u64, out: &mut Vec<u8>) {
    while n >= 0x80 {
        out.push((n as u8) | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

#[inline]
fn read_varint(cur: &mut &[u8]) -> Result<u64, &'static str> {
    let mut val = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let b = read_u8(cur)?;
        val |= ((b & 0x7F) as u64) << shift;
        if b < 0x80 {
            return Ok(val);
        }
        shift += 7;
    }
    Err("varint overflow")
}

#[inline]
fn read_u8(cur: &mut &[u8]) -> Result<u8, &'static str> {
    let Some((&b, rest)) = cur.split_first() else {
        return Err("unexpected EOF");
    };
    *cur = rest;
    Ok(b)
}

#[inline]
fn write_str(s: &str, out: &mut Vec<u8>) {
    write_varint(s.len() as u64, out);
    out.extend_from_slice(s.as_bytes());
}

#[inline]
fn read_str<'a>(cur: &mut &'a [u8]) -> Result<&'a str, &'static str> {
    let len = read_varint(cur)? as usize;
    if cur.len() < len {
        return Err("unexpected EOF reading str");
    }
    let (head, rest) = cur.split_at(len);
    *cur = rest;
    std::str::from_utf8(head).map_err(|_| "invalid utf-8")
}

#[inline]
fn write_id(id: Id, out: &mut Vec<u8>) {
    write_str(id.as_str(), out);
}

#[inline]
fn read_id(cur: &mut &[u8]) -> Result<Id, &'static str> {
    let s = read_str(cur)?;
    Id::try_from_str(s).ok_or("invalid id")
}

#[inline]
fn read_f64(cur: &mut &[u8]) -> Result<f64, &'static str> {
    if cur.len() < 8 {
        return Err("unexpected EOF reading f64");
    }
    let (head, rest) = cur.split_at(8);
    *cur = rest;
    let mut b = [0u8; 8];
    b.copy_from_slice(head);
    Ok(f64::from_le_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_intents_roundtrip_and_compact() {
        let a = Id::try_from_str("abc123").unwrap();
        let t = Id::try_from_str("def456").unwrap();
        let orig = vec![
            TypedIntent::Move { actor: a, direction: 3 },
            TypedIntent::Harvest { actor: a, target: t },
            TypedIntent::Transfer { actor: a, target: t, resource: Atom::new("energy"), amount: 50.0 },
        ];
        let mut buf = Vec::new();
        encode_intents(&orig, &mut buf);
        let back = decode_intents(&buf).unwrap();
        assert_eq!(back, orig);
        // Compact: 3 intents well under 64 bytes (vs ~180 bytes in JSON).
        assert!(buf.len() < 64, "encoded len={}", buf.len());
    }
}
