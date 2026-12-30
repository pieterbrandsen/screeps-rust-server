//! The world as the documents of the official database, for the admin console and our lane tools.
//!
//! What a document holds and the world has no place for is kept in `World::custom_data`, so that it
//! comes back as it was given and is saved with the world.

use crate::doc::{Atom, Doc, DocRef, Obj, Val};
use crate::runner::{read_modules_json, write_modules_json};
use crate::world::{RoomSnapshot, RoomStatus, RoomTerrain, UserState, World};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use util::json;

/// The name of a password hash that the console stores: 25,000 rounds, as `screepsmod-auth` makes them.
pub const CONSOLE_PASSWORD_ALGO: &str = "pbkdf2-sha256-25000";
/// A player has one branch of code, and its document has this in front of the player's id.
const CODE_ID: &str = "code-";

#[derive(Clone, Debug)]
pub enum Write {
    Insert(Obj),
    Replace(String, Obj),
    Remove(String),
}

/// Where `custom_data` keeps the further fields of one document.
fn extra_key(collection: &str, id: &str) -> String {
    format!("{collection}:{id}")
}

fn with_extra(world: &World, collection: &str, id: &str, mut doc: Obj) -> Obj {
    if let Some(Val::Obj(extra)) = world.custom_data.get(&extra_key(collection, id)) {
        for (key, val) in &extra.entries {
            doc.set(key.clone(), val.clone());
        }
    }
    doc
}

fn keep_extra(world: &mut World, collection: &str, id: &str, extra: Obj) {
    let key = extra_key(collection, id);
    if extra.is_empty() {
        world.custom_data.remove(&key);
    } else {
        world.custom_data.insert(key, Val::Obj(extra));
    }
}

fn text(val: &Val) -> Option<String> {
    val.as_str().map(String::from)
}

/// A field that a document of this collection has beside the ones the world knows, such as `bot`.
pub fn extra<'a>(world: &'a World, collection: &str, id: &str, field: &str) -> Option<&'a Val> {
    world.custom_data.get(&extra_key(collection, id))?.as_obj()?.get(field)
}

// ---------------------------------------------------------------------------
// Users
// ---------------------------------------------------------------------------

pub fn user_doc(world: &World, u: &UserState) -> Obj {
    let mut doc = Obj::new();
    let mut put = |key: &str, val: Val| doc.set(Atom::new(key), val);
    put("_id", Val::str(u.id.as_str()));
    put("username", Val::str(u.username.as_str()));
    put("usernameLower", Val::str(u.username.to_lowercase()));
    if let Some(email) = &u.email {
        put("email", Val::str(email.as_str()));
    }
    if let Some(badge) = &u.badge {
        put("badge", Val::Obj(badge.clone()));
    }
    for (key, n) in [
        ("cpu", u.cpu as f64),
        ("cpuAvailable", u.cpu_available as f64),
        ("gcl", u.gcl),
        ("power", u.power),
        ("money", u.money),
        ("active", u.active as f64),
        ("lastUsedCpu", u.last_used_cpu as f64),
        ("registeredDate", u.registered_date as f64),
    ] {
        put(key, Val::Num(n));
    }
    if let Some(hash) = &u.auth.password_hash {
        put("password", Val::str(hash.as_str()));
    }
    if let Some(salt) = &u.auth.password_salt {
        put("salt", Val::str(salt.as_str()));
    }
    if !u.resources.is_empty() {
        let mut resources = Obj::new();
        for (resource, amount) in &u.resources {
            resources.set(Atom::new(resource), Val::Num(*amount));
        }
        put("resources", Val::Obj(resources));
    }
    with_extra(world, "users", &u.id, doc)
}

/// Stores a user document, over the user that has this id already or as a new one.
fn put_user(world: &mut World, id: &str, doc: &Obj) {
    let now = world.policy.vclock.now_ms();
    let mut u = world.users.get(id).cloned().unwrap_or_else(|| {
        let mut u = UserState::new(id.to_string(), id.to_string(), 0, now);
        (u.active, u.cpu_available) = (0, 0);
        u
    });
    let old_hash = u.auth.password_hash.take();
    (u.email, u.badge, u.auth.password_salt, u.auth.steam_id) = (None, None, None, None);
    u.auth.auth_tokens.clear();
    let mut extra = Obj::new();
    for (key, val) in &doc.entries {
        match (key.as_str(), val) {
            ("_id" | "usernameLower", _) => {}
            ("username", Val::Str(name)) => u.username = name.to_string(),
            ("email", Val::Str(email)) => u.email = Some(email.to_string()),
            ("badge", Val::Obj(badge)) => u.badge = Some(badge.clone()),
            ("cpu", Val::Num(n)) => u.cpu = *n as u32,
            ("cpuAvailable", Val::Num(n)) => u.cpu_available = *n as i64,
            ("gcl", Val::Num(n)) => u.gcl = *n,
            ("power", Val::Num(n)) => u.power = *n,
            ("money", Val::Num(n)) => u.money = *n,
            ("active", Val::Num(n)) => u.active = *n as u32,
            ("lastUsedCpu", Val::Num(n)) => u.last_used_cpu = *n as u32,
            ("registeredDate", Val::Num(n)) => u.registered_date = *n as u64,
            ("password", Val::Str(hash)) => u.auth.password_hash = Some(hash.to_string()),
            ("salt", Val::Str(salt)) => u.auth.password_salt = Some(salt.to_string()),
            ("resources", Val::Obj(all)) if all.entries.iter().all(|(_, v)| v.as_f64().is_some()) => {
                u.resources = all.entries.iter().map(|(r, v)| (r.as_str().to_string(), v.as_f64().unwrap_or(0.0))).collect();
            }
            (name, _) => {
                // These two are read here and kept as they are, for the fields beside the ones read.
                if let ("steam", Val::Obj(steam)) = (name, val) {
                    u.auth.steam_id = steam.get("id").and_then(text);
                }
                if let ("authTokens", Val::Arr(tokens)) = (name, val) {
                    let token = |t: &Val| t.as_obj().and_then(|t| t.get("token")).and_then(text).or_else(|| text(t));
                    u.auth.auth_tokens = tokens.iter().filter_map(token).collect();
                }
                extra.set(key.clone(), val.clone());
            }
        }
    }
    if u.auth.password_hash != old_hash {
        u.auth.password_algo = u.auth.password_hash.is_some().then(|| CONSOLE_PASSWORD_ALGO.to_string());
    }
    keep_extra(world, "users", id, extra);
    world.users.insert(id.to_string(), u);
}

/// Takes a user out of the world with everything that only exists because of them, except their objects.
fn remove_user(world: &mut World, id: &str) {
    world.users.remove(id);
    keep_extra(world, "users", id, Obj::new());
}

// ---------------------------------------------------------------------------
// Code, rooms, flags, terrain
// ---------------------------------------------------------------------------

/// The database cannot hold these signs in a name.
pub fn module_name(stored: &str) -> String {
    stored.replace("$DOT$", ".").replace("$SLASH$", "/").replace("$BACKSLASH$", "\\")
}

fn code_doc(u: &UserState, out: &mut String) {
    let stored = |n: &String| n.replace('.', "$DOT$").replace('/', "$SLASH$").replace('\\', "$BACKSLASH$");
    let modules: HashMap<_, _> = u.code_modules.iter().map(|(n, m)| (stored(n), m.clone())).collect();
    out.push_str(r#"{"_id":"#);
    json::write_json_string(out, &format!("{CODE_ID}{}", u.id));
    out.push_str(r#","user":"#);
    json::write_json_string(out, &u.id);
    out.push_str(r#","branch":"#);
    json::write_json_string(out, &u.code_branch);
    out.push_str(&format!(r#","timestamp":{},"activeWorld":true,"activeSim":true,"modules":"#, u.code_timestamp));
    write_modules_json(&modules, out);
    out.push('}');
}

fn put_code(world: &mut World, doc: &Obj) -> Result<Obj, String> {
    let user = doc.get("user").and_then(Val::as_str).ok_or("a code document needs a user")?;
    if doc.get("activeWorld").and_then(Val::as_bool) != Some(true) {
        return Err("only the branch that is active in the world can be stored".into());
    }
    let modules = json::parse(&doc.get("modules").map_or("{}".into(), Val::to_json_string)).map_err(|e| e.to_string())?;
    let modules: HashMap<_, _> =
        read_modules_json(&modules).into_iter().map(|(name, module)| (module_name(&name), module)).collect();
    let now = world.policy.vclock.now_ms();
    let u = world.users.get_mut(user).ok_or_else(|| format!("there is no user {user}"))?;
    if let Some(branch) = doc.get("branch").and_then(Val::as_str) {
        u.code_branch = branch.to_string();
    }
    // The same code with a new timestamp starts the bot afresh, as on the official server.
    let is_touched = doc.get("timestamp").and_then(Val::as_f64).is_some_and(|t| t != u.code_timestamp as f64);
    if is_touched || *u.code_modules != modules {
        u.set_code(modules, now);
    }
    let mut stored = doc.clone();
    stored.set(Atom::new("_id"), Val::str(format!("{CODE_ID}{user}")));
    Ok(stored)
}

pub(crate) fn room_doc(world: &World, i: usize) -> Obj {
    let (meta, name) = (&world.meta, &world.meta.names[i]);
    let mut doc = Obj::new();
    let mut put = |key: &str, val: Val| doc.set(Atom::new(key), val);
    put("_id", Val::str(name.as_str()));
    put("status", Val::str(if meta.statuses[i] == RoomStatus::OutOfBorders { "out of borders" } else { "normal" }));
    crate::persist::room_facts(meta, i).entries.into_iter().for_each(|(key, val)| doc.set(key, val));
    with_extra(world, "rooms", name, doc)
}

/// Players fought in this room now, which its document tells as `lastPvpTime`.
pub fn note_fight(world: &mut World, room: &str) {
    let now = Val::Num(world.game_time() as f64);
    let known = world.custom_data.entry(extra_key("rooms", room)).or_insert_with(|| Val::Obj(Obj::new()));
    if let Val::Obj(known) = known {
        known.set(Atom::new("lastPvpTime"), now);
    }
}

pub fn put_room_doc(world: &mut World, name: &str, doc: &Obj) -> Result<(), String> {
    let (x, y) = crate::common::room_name_to_xy(name).ok_or_else(|| format!("{name} is no name of a room"))?;
    let is_normal = doc.get("status").and_then(Val::as_str).is_none_or(|s| s == "normal");
    let i = world.meta.insert(name.to_string(), x, y, if is_normal { RoomStatus::Normal } else { RoomStatus::OutOfBorders });
    let facts = json::parse(&Val::Obj(doc.clone()).to_json_string()).map_err(|e| e.to_string())?;
    crate::persist::take_room_facts(&mut world.meta, i, &facts);
    let known = |key: &str, val: &Val| match key {
        "_id" => true,
        "status" => matches!(val.as_str(), Some("normal" | "out of borders")),
        "bus" => val.as_bool().is_some(),
        "depositType" => val.as_str().is_some(),
        "openTime" | "novice" | "respawnArea" | "invaderGoal" | "powerBankTime" | "nextNpcMarketOrder" => {
            val.as_f64().is_some()
        }
        _ => false,
    };
    let extra = Obj { entries: doc.entries.iter().filter(|(k, v)| !known(k.as_str(), v)).cloned().collect() };
    keep_extra(world, "rooms", name, extra);
    world.access.dirty = true;
    Ok(())
}

fn put_flags(world: &mut World, doc: &Obj, is_new_content: bool) -> Result<Obj, String> {
    let field = |key: &str| doc.get(key).and_then(Val::as_str).ok_or(format!("a flag record needs a {key}"));
    let (user, room, data) = (field("user")?.to_string(), field("room")?.to_string(), field("data")?.to_string());
    if !data.is_empty() && !crate::flags::PlayerFlags::is_record(&data) {
        return Err(format!("{data:?} is no list of name~color~secondaryColor~x~y"));
    }
    if world.meta.index_of(&room).is_none() || !world.users.contains_key(&user) {
        return Err("a flag record needs the user and room of this world".into());
    }
    if is_new_content {
        world.flags.clear_room(&user, &room);
    }
    world.flags.import(&user, &room, &data);
    let mut stored = doc.clone();
    stored.set(Atom::new("_id"), Val::str(format!("{user}:{room}")));
    Ok(stored)
}

fn put_terrain(world: &mut World, doc: &Obj) -> Result<(), String> {
    let room = doc.get("room").and_then(Val::as_str).ok_or("terrain needs a room")?;
    let digits = doc.get("terrain").and_then(Val::as_str).unwrap_or("");
    if digits.len() != 2500 || !digits.bytes().all(|b| (b'0'..=b'3').contains(&b)) {
        return Err("terrain is 2500 digits from 0 to 3".into());
    }
    let mut store = crate::world::TerrainStore::new();
    for (name, terrain) in world.terrain.iter() {
        store.insert(name.clone(), terrain.clone());
    }
    store.insert(room.to_string(), Arc::new(RoomTerrain::from_row_major_digits(digits.as_bytes())));
    world.terrain = Arc::new(store);
    Ok(())
}

// ---------------------------------------------------------------------------
// Objects
// ---------------------------------------------------------------------------

/// Puts a new set of objects in a room, keeping what the room knows beside them.
pub fn install_objects(world: &mut World, room: &str, objects: Vec<DocRef>) {
    world.remember_room(room);
    let mut snap = RoomSnapshot::new(room.to_string(), objects);
    if let Some(old) = world.rooms.get(room) {
        (snap.event_log, snap.map_view, snap.last_active) = (old.event_log.clone(), old.map_view.clone(), old.last_active);
    }
    world.install_room(Arc::new(snap));
}

/// Changes objects between two ticks, a whole room at a time.
struct ObjectWrites<'a> {
    world: &'a mut World,
    rooms: BTreeMap<String, Vec<DocRef>>,
}

impl ObjectWrites<'_> {
    fn room(&mut self, name: &str) -> &mut Vec<DocRef> {
        let world = &self.world;
        self.rooms
            .entry(name.to_string())
            .or_insert_with(|| world.rooms.get(name).map_or_else(Vec::new, |r| r.objects.clone()))
    }

    fn take(&mut self, id: &str) -> Option<(usize, DocRef)> {
        let room = self.world.index.object_room.get(id)?.clone();
        let objects = self.room(&room);
        let i = objects.iter().position(|d| d.id() == Some(id))?;
        let old = objects.remove(i);
        self.world.index.object_room.remove(id);
        self.world.index.movers.retain(|m| m != id);
        self.world.index.terminal_sends.retain(|(_, t)| t != id);
        self.world.outside_changes.push((room, id.to_string(), None));
        Some((i, old))
    }

    /// The id and the room of an object that can be stored.
    fn place_of(&self, obj: &Obj) -> Result<(String, String), String> {
        let id = obj.get("_id").and_then(Val::as_str).ok_or("an object needs an _id")?.to_string();
        let room = obj.get("room").and_then(Val::as_str).ok_or("an object needs a room")?.to_string();
        if self.world.meta.index_of(&room).is_none() {
            return Err(format!("there is no room {room}"));
        }
        Ok((id, room))
    }

    fn put(&mut self, at: Option<usize>, seq: u64, obj: Obj) -> Result<(), String> {
        let (id, room) = self.place_of(&obj)?;
        if matches!(obj.get("interRoom"), Some(Val::Obj(_))) {
            self.world.index.movers.push(id.clone());
        }
        if matches!(obj.get("send"), Some(Val::Obj(_))) {
            self.world.index.terminal_sends.push((room.clone(), id.clone()));
        }
        let doc = Doc::new(seq, obj);
        self.world.index.object_room.insert(id.clone(), room.clone());
        self.world.outside_changes.push((room.clone(), id, Some(doc.clone())));
        let objects = self.room(&room);
        objects.insert(at.unwrap_or(objects.len()).min(objects.len()), doc);
        Ok(())
    }

    fn done(self) {
        for (room, objects) in self.rooms {
            install_objects(self.world, &room, objects);
        }
    }
}

// ---------------------------------------------------------------------------
// Reading and writing a collection
// ---------------------------------------------------------------------------

fn list(items: impl Iterator<Item = String>) -> String {
    let mut out = String::from("[");
    for (i, item) in items.enumerate() {
        out.push_str(if i > 0 { "," } else { "" });
        out.push_str(&item);
    }
    out.push(']');
    out
}

fn sorted_users(world: &World) -> Vec<&UserState> {
    let mut users: Vec<&UserState> = world.users.values().collect();
    users.sort_by(|a, b| a.id.cmp(&b.id));
    users
}

/// Every document of a collection, as a JSON list in a stable order.
pub fn docs(world: &mut World, collection: &str) -> String {
    world.flush_all_hot_rooms();
    let world = &*world;
    match collection {
        "users" => list(sorted_users(world).into_iter().map(|u| user_doc(world, u).to_json_string())),
        "users.code" => list(sorted_users(world).into_iter().filter(|u| !u.code_modules.is_empty()).map(|u| {
            let mut doc = String::new();
            code_doc(u, &mut doc);
            doc
        })),
        "users.power_creeps" => {
            list(sorted_users(world).into_iter().flat_map(|u| &u.power_creeps).map(Obj::to_json_string))
        }
        "users.console" => "[]".into(),
        "rooms" => list((0..world.meta.len()).map(|i| room_doc(world, i).to_json_string())),
        "rooms.objects" => {
            let mut objects: Vec<&DocRef> = world.rooms.values().flat_map(|r| &r.objects).collect();
            objects.sort_by_key(|d| d.seq);
            list(objects.into_iter().map(|d| d.json().to_string()))
        }
        "rooms.flags" => {
            let mut records = String::new();
            world.flags.write_all_json(&mut records);
            let records = json::parse(&records).unwrap_or(json::Json::Null);
            list(records.as_arr().into_iter().flatten().map(|r| {
                let mut r = r.clone();
                let part = |key: &str| r.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string();
                let id = format!("{}:{}", part("user"), part("room"));
                r.set("_id", json::Json::Str(id));
                r.to_json_string()
            }))
        }
        "rooms.terrain" => list(world.meta.names.iter().filter_map(|name| {
            let digits = world.terrain.get(name)?.to_digits_string();
            Some(format!(r#"{{"_id":"{name}","room":"{name}","terrain":"{digits}","type":"terrain"}}"#))
        })),
        "market.orders" => list(world.market.orders.iter().map(|d| d.json().to_string())),
        "transactions" => list(world.market.transactions.iter().map(Obj::to_json_string)),
        other => world.custom_data.get(&extra_key("db", other)).map_or("[]".into(), Val::to_json_string),
    }
}

/// Applies writes in order and answers the documents it inserted. It stops at the first that cannot be done.
pub fn write(world: &mut World, collection: &str, writes: Vec<Write>) -> Result<Vec<Obj>, String> {
    world.flush_all_hot_rooms();
    let mut inserted = Vec::new();
    let new_id = |world: &mut World, doc: &mut Obj| -> String {
        if let Some(id) = doc.get("_id").and_then(Val::as_str) {
            if let Some(id) = crate::doc::Id::try_from_str(id) {
                world.ids.reserve_imported(id);
            }
            return id.to_string();
        }
        let id = world.ids.next_id().to_string();
        doc.set(Atom::new("_id"), Val::str(id.as_str()));
        id
    };
    if collection == "rooms.objects" {
        let mut objects = ObjectWrites { world, rooms: BTreeMap::new() };
        let mut result = Ok(());
        for w in writes {
            result = match w {
                Write::Insert(mut doc) => {
                    new_id(objects.world, &mut doc);
                    let seq = objects.world.ids.next_seq();
                    inserted.push(doc.clone());
                    objects.put(None, seq, doc)
                }
                Write::Replace(id, doc) => {
                    // An object that cannot be stored must not cost the one that is there.
                    if let Err(e) = objects.place_of(&doc) {
                        result = Err(e);
                        break;
                    }
                    let Some((at, old)) = objects.take(&id) else { continue };
                    let stays = old.get("room").and_then(Val::as_str) == doc.get("room").and_then(Val::as_str);
                    objects.put(stays.then_some(at), old.seq, doc)
                }
                Write::Remove(id) => {
                    objects.take(&id);
                    Ok(())
                }
            };
            if result.is_err() {
                break;
            }
        }
        objects.done();
        return result.map(|()| inserted);
    }
    for w in writes {
        match (collection, w) {
            ("users", Write::Insert(mut doc)) => {
                let id = new_id(world, &mut doc);
                put_user(world, &id, &doc);
                inserted.push(doc);
            }
            ("users", Write::Replace(id, doc)) => put_user(world, &id, &doc),
            ("users", Write::Remove(id)) => remove_user(world, &id),
            ("users.code", Write::Insert(doc)) => inserted.push(put_code(world, &doc)?),
            ("users.code", Write::Replace(_, doc)) => drop(put_code(world, &doc)?),
            ("users.code", Write::Remove(id)) => {
                let now = world.policy.vclock.now_ms();
                if let Some(u) = id.strip_prefix(CODE_ID).and_then(|id| world.users.get_mut(id)) {
                    u.set_code(HashMap::new(), now);
                }
            }
            ("users.console", Write::Insert(mut doc)) => {
                new_id(world, &mut doc);
                queue_console(world, &doc)?;
                inserted.push(doc);
            }
            ("users.console", _) => {}
            ("users.power_creeps", Write::Insert(mut doc)) => {
                new_id(world, &mut doc);
                owner_of(world, &doc)?.power_creeps.push(doc.clone());
                inserted.push(doc);
            }
            ("users.power_creeps", Write::Replace(id, doc)) => {
                let creeps = &mut owner_of(world, &doc)?.power_creeps;
                if let Some(slot) = creeps.iter_mut().find(|c| has_id(c, &id)) {
                    *slot = doc;
                }
            }
            ("users.power_creeps", Write::Remove(id)) => {
                world.users.values_mut().for_each(|u| u.power_creeps.retain(|c| !has_id(c, &id)));
            }
            ("rooms", Write::Insert(doc)) => {
                let name = doc.get("_id").and_then(Val::as_str).ok_or("a room needs its name as _id")?.to_string();
                put_room_doc(world, &name, &doc)?;
                inserted.push(doc);
            }
            ("rooms", Write::Replace(name, doc)) => put_room_doc(world, &name, &doc)?,
            ("rooms", Write::Remove(_)) => return Err("a room cannot be removed; map.closeRoom shuts it".into()),
            ("rooms.flags", Write::Insert(doc)) => inserted.push(put_flags(world, &doc, false)?),
            ("rooms.flags", Write::Replace(_, doc)) => drop(put_flags(world, &doc, true)?),
            ("rooms.flags", Write::Remove(id)) => {
                if let Some((user, room)) = id.split_once(':') {
                    world.flags.clear_room(user, room);
                }
            }
            ("rooms.terrain", Write::Insert(doc)) => {
                put_terrain(world, &doc)?;
                inserted.push(doc);
            }
            ("rooms.terrain", Write::Replace(_, doc)) => put_terrain(world, &doc)?,
            ("rooms.terrain", Write::Remove(_)) => return Err("a room keeps its terrain".into()),
            ("market.orders", Write::Insert(mut doc)) => {
                new_id(world, &mut doc);
                let seq = world.ids.next_seq();
                world.market.orders.push(Doc::new(seq, doc.clone()));
                inserted.push(doc);
            }
            ("market.orders", Write::Replace(id, doc)) => {
                if let Some(slot) = world.market.orders.iter_mut().find(|d| d.id() == Some(id.as_str())) {
                    *slot = Doc::new(slot.seq, doc);
                }
            }
            ("market.orders", Write::Remove(id)) => world.market.orders.retain(|d| d.id() != Some(id.as_str())),
            ("transactions", Write::Insert(mut doc)) => {
                new_id(world, &mut doc);
                world.market.transactions.push(doc.clone());
                inserted.push(doc);
            }
            ("transactions", Write::Replace(id, doc)) => {
                if let Some(slot) = world.market.transactions.iter_mut().find(|t| has_id(t, &id)) {
                    *slot = doc;
                }
            }
            ("transactions", Write::Remove(id)) => world.market.transactions.retain(|t| !has_id(t, &id)),
            (other, w) => {
                let key = extra_key("db", other);
                let mut all = match world.custom_data.remove(&key) {
                    Some(Val::Arr(all)) => all,
                    _ => Vec::new(),
                };
                let is = |d: &Val, id: &str| d.as_obj().is_some_and(|d| has_id(d, id));
                match w {
                    Write::Insert(mut doc) => {
                        new_id(world, &mut doc);
                        all.push(Val::Obj(doc.clone()));
                        inserted.push(doc);
                    }
                    Write::Replace(id, doc) => {
                        if let Some(slot) = all.iter_mut().find(|d| is(d, &id)) {
                            *slot = Val::Obj(doc);
                        }
                    }
                    Write::Remove(id) => all.retain(|d| !is(d, &id)),
                }
                if !all.is_empty() {
                    world.custom_data.insert(key, Val::Arr(all));
                }
            }
        }
    }
    Ok(inserted)
}

fn has_id(doc: &Obj, id: &str) -> bool {
    doc.get("_id").and_then(Val::as_str) == Some(id)
}

fn owner_of<'a>(world: &'a mut World, doc: &Obj) -> Result<&'a mut UserState, String> {
    let user = doc.get("user").and_then(Val::as_str).unwrap_or("");
    world.users.get_mut(user).ok_or_else(|| format!("there is no user {user:?}"))
}

/// The most one player may have waiting for the next tick.
const CONSOLE_COMMANDS: usize = 100;
const CONSOLE_BYTES: usize = 4 << 20;

/// Has a player's next tick run an expression after their own code.
pub fn queue_console(world: &mut World, doc: &Obj) -> Result<(), String> {
    let expression = doc.get("expression").map_or_else(String::new, |e| match e {
        Val::Str(s) => s.to_string(),
        other => other.to_json_string(),
    });
    let hidden = matches!(doc.get("hidden"), Some(Val::Bool(true)));
    let queue = &mut owner_of(world, doc)?.console_commands;
    if queue.len() >= CONSOLE_COMMANDS || queue.iter().map(|(e, _)| e.len()).sum::<usize>() + expression.len() > CONSOLE_BYTES {
        return Err("too many console commands are waiting".into());
    }
    queue.push((expression, hidden));
    Ok(())
}

/// Takes everything of a player off the map, as the game's own respawn does: buildings leave a ruin, the
/// controller is free again, and creeps, sites and flags are gone.
pub fn respawn(world: &mut World, user: &str) {
    world.flush_all_hot_rooms();
    const SYSTEM: &str = "Screeps";
    let system = world.users.values().find(|u| u.username == SYSTEM).map_or("4".to_string(), |u| u.id.clone());
    let now = world.game_time() as f64;
    let own = |d: &DocRef| d.get("user").and_then(Val::as_str) == Some(user);
    let rooms: Vec<String> =
        world.rooms.values().filter(|r| r.objects.iter().any(own)).map(|r| r.name.clone()).collect();
    let mut writes = Vec::new();
    for room in &rooms {
        for d in world.rooms[room].objects.iter().filter(|d| own(d)) {
            let (kind, id) = (d.get("type").and_then(Val::as_str).unwrap_or(""), d.id().unwrap_or("").to_string());
            match kind {
                "ruin" => {
                    let mut o = d.obj.clone();
                    o.set(Atom::new("user"), Val::str(system.as_str()));
                    writes.push(Write::Replace(id, o));
                }
                "controller" => {
                    let mut o = d.obj.clone();
                    for key in ["level", "hits", "hitsMax", "progress", "progressTotal", "safeModeAvailable"] {
                        o.set(Atom::new(key), Val::Num(0.0));
                    }
                    for key in ["user", "downgradeTime", "safeMode", "safeModeCooldown"] {
                        o.set(Atom::new(key), Val::Null);
                    }
                    o.set(Atom::new("isPowerEnabled"), Val::Bool(false));
                    writes.push(Write::Replace(id, o));
                }
                _ => {
                    if crate::constants::construction_cost(kind).is_some() {
                        writes.push(Write::Insert(ruin_of(d, &system, now)));
                    }
                    writes.push(Write::Remove(id));
                }
            }
        }
    }
    let _ = write(world, "rooms.objects", writes);
    world.flags.clear_user(user);
    if let Some(u) = world.users.get_mut(user) {
        u.power_creeps.clear();
    }
}

fn ruin_of(d: &DocRef, system: &str, now: f64) -> Obj {
    let mut structure = Obj::new();
    let mut ruin = Obj::new();
    let mut put = |key: &str, val: Option<Val>| if let Some(val) = val { ruin.set(Atom::new(key), val) };
    put("type", Some(Val::str("ruin")));
    put("user", Some(Val::str(system)));
    for key in ["room", "x", "y"] {
        put(key, d.get(key).cloned());
    }
    structure.set(Atom::new("id"), d.get("_id").cloned().unwrap_or(Val::Null));
    structure.set(Atom::new("type"), d.get("type").cloned().unwrap_or(Val::Null));
    structure.set(Atom::new("hits"), Val::Num(0.0));
    if let Some(most) = d.get("hitsMax") {
        structure.set(Atom::new("hitsMax"), most.clone());
    }
    structure.set(Atom::new("user"), Val::str(system));
    put("structure", Some(Val::Obj(structure)));
    put("store", Some(d.get("store").filter(|s| s.as_obj().is_some()).cloned().unwrap_or(Val::Obj(Obj::new()))));
    put("destroyTime", Some(Val::Num(now)));
    put("decayTime", Some(Val::Num(now + 500_000.0)));
    ruin
}

/// Moves the world's clock. Every room then looks at its timers again.
pub fn set_game_time(world: &mut World, time: u64) {
    world.flush_all_hot_rooms();
    world.policy.vclock.game_time = time;
    world.index.force_update.clear();
    let names: Vec<String> = world.rooms.keys().cloned().collect();
    for name in names {
        wake_room(world, &name);
    }
}

/// Has a room run in the next tick, whether or not somebody is there.
pub fn wake_room(world: &mut World, name: &str) {
    if world.rooms.contains_key(name) {
        let now = world.game_time();
        world.index.force_update.push(std::cmp::Reverse((now, name.to_string())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::Policy;

    fn obj(text: &str) -> Obj {
        match Val::from_json(&json::parse(text).unwrap()) {
            Val::Obj(o) => o,
            other => panic!("{other:?}"),
        }
    }

    fn world() -> World {
        let mut world = World::new(Policy::default());
        put_room_doc(&mut world, "W1N1", &obj(r#"{"_id":"W1N1","status":"normal","invaderGoal":5,"myNote":7}"#)).unwrap();
        write(&mut world, "users", vec![Write::Insert(obj(r#"{"_id":"u1","username":"Bob","cpu":30,"active":10000}"#))]).unwrap();
        world
    }

    fn only(world: &mut World, collection: &str) -> Obj {
        let all = json::parse(&docs(world, collection)).unwrap();
        let all = all.as_arr().unwrap();
        assert_eq!(all.len(), 1, "{all:?}");
        obj(&all[0].to_json_string())
    }

    fn field(doc: &Obj, key: &str) -> String {
        doc.get(key).map_or("nothing".into(), Val::to_json_string)
    }

    #[test]
    fn a_user_keeps_the_fields_the_world_does_not_know() {
        let mut world = world();
        let mut doc = only(&mut world, "users");
        for (key, val) in [("bot", "\"ucsbot\""), ("fixedCPU", "30"), ("steam", r#"{"id":"7"}"#), ("cpu", "40")] {
            doc.set(Atom::new(key), Val::from_json(&json::parse(val).unwrap()));
        }
        write(&mut world, "users", vec![Write::Replace("u1".into(), doc)]).unwrap();
        let doc = only(&mut world, "users");
        assert_eq!((field(&doc, "bot"), field(&doc, "fixedCPU"), field(&doc, "cpu")), ("\"ucsbot\"".into(), "30".into(), "40".into()));
        assert_eq!(world.users["u1"].auth.steam_id.as_deref(), Some("7"));
        // Unset again, a field is gone.
        let mut doc = doc;
        doc.remove("fixedCPU");
        write(&mut world, "users", vec![Write::Replace("u1".into(), doc)]).unwrap();
        assert_eq!(field(&only(&mut world, "users"), "fixedCPU"), "nothing");
        write(&mut world, "users", vec![Write::Remove("u1".into())]).unwrap();
        assert!(world.users.is_empty() && !world.custom_data.keys().any(|k| k.starts_with("users:")));
    }

    #[test]
    fn a_password_keeps_the_way_it_was_made_until_it_changes() {
        let mut world = world();
        let u = world.users.get_mut("u1").unwrap();
        (u.auth.password_hash, u.auth.password_algo) = (Some("ab".into()), Some("pbkdf2-sha256".into()));
        let mut doc = only(&mut world, "users");
        write(&mut world, "users", vec![Write::Replace("u1".into(), doc.clone())]).unwrap();
        assert_eq!(world.users["u1"].auth.password_algo.as_deref(), Some("pbkdf2-sha256"));
        doc.set(Atom::new("password"), Val::str("cd"));
        write(&mut world, "users", vec![Write::Replace("u1".into(), doc)]).unwrap();
        assert_eq!(world.users["u1"].auth.password_algo.as_deref(), Some(CONSOLE_PASSWORD_ALGO));
    }

    #[test]
    fn objects_move_between_rooms_and_the_indexes_follow() {
        let mut world = world();
        put_room_doc(&mut world, "W2N1", &obj(r#"{"_id":"W2N1"}"#)).unwrap();
        let creep = obj(r#"{"_id":"c1","type":"creep","user":"u1","room":"W1N1","x":5,"y":5}"#);
        write(&mut world, "rooms.objects", vec![Write::Insert(creep.clone())]).unwrap();
        assert!(world.is_visible("u1", "W1N1"));
        let mut moved = creep;
        moved.set(Atom::new("room"), Val::str("W2N1"));
        write(&mut world, "rooms.objects", vec![Write::Replace("c1".into(), moved)]).unwrap();
        assert!(!world.is_visible("u1", "W1N1") && world.is_visible("u1", "W2N1"));
        assert_eq!(world.index.object_room["c1"], "W2N1");
        write(&mut world, "rooms.objects", vec![Write::Remove("c1".into())]).unwrap();
        assert!(!world.is_visible("u1", "W2N1") && world.index.object_room.is_empty());
        let nowhere = obj(r#"{"type":"creep","user":"u1","room":"W9N9","x":5,"y":5}"#);
        assert!(write(&mut world, "rooms.objects", vec![Write::Insert(nowhere)]).is_err());
    }

    #[test]
    fn code_is_stored_under_names_the_database_can_hold() {
        let mut world = world();
        let code = obj(r#"{"user":"u1","branch":"default","activeWorld":true,"modules":{"main":"1","a$DOT$b":"2"}}"#);
        write(&mut world, "users.code", vec![Write::Insert(code)]).unwrap();
        let u = &world.users["u1"];
        assert!(u.code_modules.contains_key("a.b"));
        let first = u.code_timestamp;
        let doc = only(&mut world, "users.code");
        assert!(field(&doc, "modules").contains("a$DOT$b"));
        // The same code again does not restart the bot.
        write(&mut world, "users.code", vec![Write::Replace("code-u1".into(), doc)]).unwrap();
        assert_eq!(world.users["u1"].code_timestamp, first);
    }

    #[test]
    fn a_respawn_leaves_ruins_and_a_free_controller() {
        let mut world = world();
        for text in [
            r#"{"_id":"k","type":"controller","user":"u1","level":7,"room":"W1N1","x":1,"y":1}"#,
            r#"{"_id":"s","type":"spawn","user":"u1","hitsMax":5000,"store":{"energy":9},"room":"W1N1","x":2,"y":2}"#,
            r#"{"_id":"c","type":"creep","user":"u1","room":"W1N1","x":3,"y":3}"#,
            r#"{"_id":"r","type":"road","room":"W1N1","x":4,"y":4}"#,
        ] {
            write(&mut world, "rooms.objects", vec![Write::Insert(obj(text))]).unwrap();
        }
        respawn(&mut world, "u1");
        let mut kinds: Vec<String> = world.rooms["W1N1"].objects.iter().map(|d| d.get("type").and_then(text).unwrap()).collect();
        kinds.sort();
        assert_eq!(kinds, ["controller", "road", "ruin"]);
        assert!(!world.is_visible("u1", "W1N1"));
        assert_eq!(world.rooms["W1N1"].controller_level, 0);
    }

    #[test]
    fn a_room_keeps_its_own_fields_and_a_flag_record_is_checked() {
        let mut world = world();
        assert_eq!(field(&only(&mut world, "rooms"), "invaderGoal"), "5");
        assert_eq!(field(&only(&mut world, "rooms"), "myNote"), "7");
        let flags = |data: &str| Write::Insert(obj(&format!(r#"{{"user":"u1","room":"W1N1","data":"{data}"}}"#)));
        for bad in ["home", "home~2~1~50~12", "home~11~1~11~12"] {
            assert!(write(&mut world, "rooms.flags", vec![flags(bad)]).is_err(), "{bad}");
        }
        write(&mut world, "rooms.flags", vec![flags("home~2~1~11~12")]).unwrap();
        assert_eq!(world.flags.of("u1", "W1N1").len(), 1);
    }

    #[test]
    fn other_collections_are_kept_as_they_are() {
        let mut world = world();
        write(&mut world, "users.messages", vec![Write::Insert(obj(r#"{"_id":"m","text":"hi"}"#))]).unwrap();
        assert_eq!(field(&only(&mut world, "users.messages"), "text"), "\"hi\"");
        write(&mut world, "users.messages", vec![Write::Remove("m".into())]).unwrap();
        assert_eq!(docs(&mut world, "users.messages"), "[]");
    }
}
