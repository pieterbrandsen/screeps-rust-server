// mirror: @screeps/engine/src/processor/intents/room/create-flag.js
// mirror: @screeps/engine/src/processor/intents/room/remove-flag.js
// parity: FAITHFUL
//! Player flags (`Game.flags`), stored like the official `rooms.flags` collection.
//!
//! They live on the `World`, not on `RoomSnapshot`: a snapshot is rebuilt from its objects in
//! many places, and a flag kept there would vanish with the first rebuild.

use crate::doc::{Obj, Val};
use std::collections::{BTreeMap, HashMap};
use util::json;

const COLORS: std::ops::RangeInclusive<f64> = 1.0..=10.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Flag {
    /// Escaped as on the wire: `|` is `$VLINE$` and `~` is `$TILDE$`.
    pub name: String,
    pub color: u8,
    pub secondary_color: u8,
    pub x: u8,
    pub y: u8,
}

/// All flags: `userId -> room -> flags`, in the order they were placed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerFlags {
    users: HashMap<String, BTreeMap<String, Vec<Flag>>>,
}

fn escaped_name(order: &Obj) -> String {
    order
        .get("name")
        .and_then(Val::as_str)
        .unwrap_or("")
        .replace('|', "$VLINE$")
        .replace('~', "$TILDE$")
}

fn whole_number(order: &Obj, key: &str, allowed: std::ops::RangeInclusive<f64>) -> Option<u8> {
    let n = order.get(key).and_then(Val::as_f64)?;
    (allowed.contains(&n) && n.fract() == 0.0).then_some(n as u8)
}

impl PlayerFlags {
    pub fn is_empty(&self) -> bool {
        self.users.is_empty()
    }

    /// Applies one player's flag orders for one room. Removals come first, because
    /// `flag.setPosition` and `flag.setColor` send a removal and a creation of the same name.
    pub fn apply(&mut self, user: &str, room: &str, orders: &HashMap<String, Vec<Obj>>) {
        for order in orders.get("removeFlag").into_iter().flatten() {
            self.remove(user, room, &escaped_name(order));
        }
        for order in orders.get("createFlag").into_iter().flatten() {
            let (Some(color), Some(secondary_color), Some(x), Some(y)) = (
                whole_number(order, "color", COLORS),
                whole_number(order, "secondaryColor", COLORS),
                whole_number(order, "x", 0.0..=49.0),
                whole_number(order, "y", 0.0..=49.0),
            ) else {
                continue;
            };
            let name = escaped_name(order);
            self.insert(user, room, Flag { name, color, secondary_color, x, y });
        }
    }

    /// Adds a flag unless the player already has one with that name in the room.
    fn insert(&mut self, user: &str, room: &str, flag: Flag) {
        if self.of(user, room).iter().any(|f| f.name == flag.name) {
            return;
        }
        self.users
            .entry(user.to_string())
            .or_default()
            .entry(room.to_string())
            .or_default()
            .push(flag);
    }

    fn remove(&mut self, user: &str, room: &str, name: &str) {
        let Some(rooms) = self.users.get_mut(user) else { return };
        let Some(flags) = rooms.get_mut(room) else { return };
        flags.retain(|f| f.name != name);
        if flags.is_empty() {
            rooms.remove(room);
        }
        if rooms.is_empty() {
            self.users.remove(user);
        }
    }

    pub fn of(&self, user: &str, room: &str) -> &[Flag] {
        self.users
            .get(user)
            .and_then(|rooms| rooms.get(room))
            .map_or(&[], Vec::as_slice)
    }

    /// Reads one official `rooms.flags` record: `name~color~secondary~x~y|...`.
    pub fn import(&mut self, user: &str, room: &str, data: &str) {
        for entry in data.split('|') {
            let parts: Vec<&str> = entry.split('~').collect();
            let [name, color, secondary, x, y] = parts[..] else { continue };
            let (Ok(color), Ok(secondary_color), Ok(x), Ok(y)) =
                (color.parse(), secondary.parse(), x.parse(), y.parse())
            else {
                continue;
            };
            self.insert(user, room, Flag { name: name.to_string(), color, secondary_color, x, y });
        }
    }

    /// Appends one player's `runtimeData.flags` as the game API reads it.
    pub fn write_user_json(&self, user: &str, out: &mut String) {
        out.push('[');
        let rooms = self.users.get(user).into_iter().flatten();
        for (i, (room, flags)) in rooms.enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_record(user, room, flags, out);
        }
        out.push(']');
    }

    /// Appends every `rooms.flags` record, in a stable order.
    pub fn write_all_json(&self, out: &mut String) {
        out.push('[');
        let mut users: Vec<_> = self.users.iter().collect();
        users.sort_by_key(|(user, _)| *user);
        let mut first = true;
        for (user, rooms) in users {
            for (room, flags) in rooms {
                if !first {
                    out.push(',');
                }
                first = false;
                write_record(user, room, flags, out);
            }
        }
        out.push(']');
    }

    /// Reads records written by `write_all_json` or by the official server.
    pub fn import_records(&mut self, records: &[json::Json]) {
        for r in records {
            let field = |k: &str| r.get(k).and_then(|v| v.as_str());
            if let (Some(user), Some(room), Some(data)) = (field("user"), field("room"), field("data")) {
                self.import(user, room, data);
            }
        }
    }
}

fn write_record(user: &str, room: &str, flags: &[Flag], out: &mut String) {
    let data = flags
        .iter()
        .map(|f| format!("{}~{}~{}~{}~{}", f.name, f.color, f.secondary_color, f.x, f.y))
        .collect::<Vec<_>>()
        .join("|");
    out.push_str(r#"{"user":"#);
    json::write_json_string(out, user);
    out.push_str(r#","room":"#);
    json::write_json_string(out, room);
    out.push_str(r#","data":"#);
    json::write_json_string(out, &data);
    out.push('}');
}
