//! Official Loki `db.json` import/export and `world.original` support.

use crate::common::room_name_to_xy;
use crate::doc::{Doc, Id, Val};
use crate::policy::{Compat, Policy};
use crate::world::{RoomSnapshot, RoomStatus, RoomTerrain, TerrainStore, UserState, World};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use util::json;

/// Imports an official `@screeps/launcher` Loki `db.json` file into a `World`.
pub fn import_db_json(path: &Path) -> Result<World, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read db.json: {e}"))?;
    let root = json::parse(&raw).map_err(|e| format!("parse db.json: {e}"))?;
    let mut world = World::new(Policy::new(1, Compat::Private));
    let mut terrain_store = TerrainStore::new();
    // The collections come in any order, so code waits until every user is known.
    let mut code = std::collections::HashMap::new();
    let mut room_objs: std::collections::HashMap<String, Vec<_>> = std::collections::HashMap::new();

    if let Some(cols) = root.get("collections").and_then(|v| v.as_arr()) {
        for col in cols {
            let name = col.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let Some(data) = col.get("data").and_then(|v| v.as_arr()) else {
                continue;
            };
            match name {
                "rooms" => {
                    for rv in data {
                        if let Some(rname) = rv.get("_id").and_then(|v| v.as_str()) {
                            if let Some((rx, ry)) = room_name_to_xy(rname) {
                                world.meta.insert(rname.to_string(), rx, ry, RoomStatus::Normal);
                            }
                        }
                    }
                }
                "rooms.terrain" => {
                    for tv in data {
                        if let (Some(rname), Some(tstr)) = (
                            tv.get("room").and_then(|v| v.as_str()),
                            tv.get("terrain").and_then(|v| v.as_str()),
                        ) {
                            if tstr.len() == 2500 {
                                terrain_store.insert(
                                    rname.to_string(),
                                    Arc::new(RoomTerrain::from_row_major_digits(tstr.as_bytes())),
                                );
                            }
                        }
                    }
                }
                "rooms.objects" => {
                    for ov in data {
                        if let Val::Obj(obj) = Val::from_json(ov) {
                            let Some(room) = obj.get("room").and_then(Val::as_str).map(String::from) else {
                                continue;
                            };
                            if let Some(id) = obj.get("_id").and_then(Val::as_str) {
                                world.index.object_room.insert(id.to_string(), room.clone());
                                if let Some(pid) = Id::try_from_str(id) {
                                    world.ids.reserve_imported(pid);
                                }
                            }
                            if let (Some(id), Some(Val::Obj(_))) = (obj.get("_id").and_then(Val::as_str), obj.get("interRoom")) {
                                world.index.movers.push(id.to_string());
                            }
                            if let Some(u) = crate::world::vision_owner(&obj) {
                                world
                                    .index
                                    .presence
                                    .entry(u.to_string())
                                    .or_default()
                                    .insert(room.clone());
                            }
                            let seq = world.ids.next_seq();
                            room_objs.entry(room).or_default().push(Doc::new(seq, obj));
                        }
                    }
                }
                "rooms.flags" => world.flags.import_records(data),
                "users.code" => {
                    for cv in data {
                        let active = cv.get("activeWorld").and_then(|v| v.as_bool()) == Some(true);
                        let owner = cv.get("user").and_then(|v| v.as_str());
                        if let (true, Some(owner), Some(modules)) = (active, owner, cv.get("modules")) {
                            code.insert(owner.to_string(), crate::runner::read_modules_json(modules));
                        }
                    }
                }
                "users" => {
                    for uv in data {
                        let Some(uid) = uv.get("_id").and_then(|v| v.as_str()) else {
                            continue;
                        };
                        let username = uv
                            .get("username")
                            .and_then(|v| v.as_str())
                            .unwrap_or(uid)
                            .to_string();
                        let cpu = uv.get("cpu").and_then(|v| v.as_f64()).unwrap_or(20.0) as u32;
                        let mut u = UserState::new(uid.to_string(), username, cpu, world.policy.vclock.now_ms());
                        u.gcl = uv.get("gcl").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        u.power = uv.get("power").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        u.money = uv.get("money").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        world.users.insert(uid.to_string(), u);
                    }
                }
                _ => {}
            }
        }
    }

    for (owner, modules) in code {
        // The database cannot hold these signs in a name.
        let real_name = |n: String| n.replace("$DOT$", ".").replace("$SLASH$", "/").replace("$BACKSLASH$", "\\");
        let modules: std::collections::HashMap<_, _> =
            modules.into_iter().map(|(name, module)| (real_name(name), module)).collect();
        if let Some(user) = world.users.get_mut(&owner) {
            user.code_modules = Arc::new(modules);
        }
    }
    for (rname, docs) in room_objs {
        world.rooms.insert(rname.clone(), Arc::new(RoomSnapshot::new(rname, docs)));
    }
    world.terrain = Arc::new(terrain_store);
    let _ = world.publish_view();
    Ok(world)
}

/// Exports `World` to a minimal Loki-compatible `db.json` file.
pub fn export_db_json(world: &World, path: &Path) -> Result<(), String> {
    let mut out = String::from(r#"{"collections":["#);
    out.push_str(r#"{"name":"rooms","data":["#);
    for (i, rname) in world.meta.names.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(r#"{"_id":"#);
        json::write_json_string(&mut out, rname);
        out.push_str(r#","status":"normal"}"#);
    }
    out.push_str(r#"]},{"name":"rooms.terrain","data":["#);
    let mut tnames: Vec<&String> = world.terrain.iter().map(|(k, _)| k).collect();
    tnames.sort();
    for (i, rname) in tnames.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let digits = world.terrain.get(rname).unwrap().to_digits_string();
        out.push_str(r#"{"room":"#);
        json::write_json_string(&mut out, rname);
        out.push_str(r#","terrain":"#);
        json::write_json_string(&mut out, &digits);
        out.push('}');
    }
    out.push_str(r#"]},{"name":"rooms.objects","data":["#);
    let mut first = true;
    let mut rkeys: Vec<&String> = world.rooms.keys().collect();
    rkeys.sort();
    for rname in rkeys {
        for d in &world.rooms[rname].objects {
            if !first {
                out.push(',');
            }
            first = false;
            out.push_str(d.json());
        }
    }
    out.push_str(r#"]},{"name":"rooms.flags","data":"#);
    world.flags.write_all_json(&mut out);
    out.push_str("}]}");
    fs::write(path, out).map_err(|e| format!("write db.json: {e}"))
}
