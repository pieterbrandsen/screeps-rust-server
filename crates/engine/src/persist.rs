//! CRC32-framed binary checkpoint (`world.bin`) with separate immutable static
//! terrain section, atomic `tmp -> fsync -> .prev -> rename`, and fsync'd
//! `journal/accounts.log` replay for user/auth/code writes.

use crate::doc::{Doc, Obj, Val};
use crate::policy::{Compat, Policy};
use crate::world::{RoomSnapshot, RoomStatus, RoomTerrain, RoomsMeta, TerrainStore, UserState, World, TERRAIN_PACKED_LEN};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::Arc;
use util::deflate::crc32;
use util::json;
use util::jsstr::JsStr;

const MAGIC: &[u8; 8] = b"KRBSWLD1";
const VERSION: u32 = 1;

fn write_framed_section(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(tag);
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&crc32(payload).to_le_bytes());
    out.extend_from_slice(payload);
}

fn read_framed_section(buf: &[u8], off: &mut usize) -> io::Result<([u8; 4], Vec<u8>)> {
    if *off + 16 > buf.len() {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated section header"));
    }
    let tag: [u8; 4] = buf[*off..*off + 4].try_into().unwrap();
    let len = u64::from_le_bytes(buf[*off + 4..*off + 12].try_into().unwrap()) as usize;
    let expected_crc = u32::from_le_bytes(buf[*off + 12..*off + 16].try_into().unwrap());
    *off += 16;
    if *off + len > buf.len() {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated section payload"));
    }
    let payload = buf[*off..*off + len].to_vec();
    *off += len;
    if crc32(&payload) != expected_crc {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "section CRC32 mismatch"));
    }
    Ok((tag, payload))
}

fn write_list(list: &[Obj], out: &mut String) {
    out.push('[');
    for (i, item) in list.iter().enumerate() {
        out.push_str(if i > 0 { "," } else { "" });
        item.write_json(out);
    }
    out.push(']');
}

fn read_list(j: Option<&json::Json>) -> Vec<Obj> {
    let items = j.and_then(|v| v.as_arr()).into_iter().flatten();
    items.filter_map(|item| match Val::from_json(item) { Val::Obj(o) => Some(o), _ => None }).collect()
}

/// Saves `world` atomically to `<dir>/world.bin` (`tmp -> fsync -> .prev -> rename`).
pub fn save_checkpoint(world: &World, dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut out = Vec::with_capacity(64 * 1024);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());

    // Section 1: META (policy + ids + gameTime + room names)
    let mut meta = String::new();
    meta.push_str(&format!(
        r#"{{"seed":{},"compat":"{}","gameTime":{},"idCounter":{},"seq":{},"minX":{},"maxX":{},"minY":{},"maxY":{},"wideCoords":{},"rooms":["#,
        world.policy.seed,
        match world.policy.compat {
            Compat::Private => "private",
            Compat::Mmo => "mmo",
        },
        world.game_time(),
        world.ids.counter(),
        world.ids.seq(),
        world.meta.min_x,
        world.meta.max_x,
        world.meta.min_y,
        world.meta.max_y,
        world.policy.wide_coords,
    ));
    for (i, n) in world.meta.names.iter().enumerate() {
        if i > 0 {
            meta.push(',');
        }
        json::write_json_string(&mut meta, n);
    }
    meta.push_str("]}");
    write_framed_section(&mut out, b"META", meta.as_bytes());

    // Section 2: TERR (immutable static packed 625 B/room)
    let mut terr = Vec::new();
    let mut rnames: Vec<&String> = world.terrain.iter().map(|(k, _)| k).collect();
    rnames.sort();
    terr.extend_from_slice(&(rnames.len() as u32).to_le_bytes());
    for name in rnames {
        let t = world.terrain.get(name).unwrap();
        let nb = name.as_bytes();
        terr.push(nb.len() as u8);
        terr.extend_from_slice(nb);
        terr.extend_from_slice(&*t.packed);
    }
    write_framed_section(&mut out, b"TERR", &terr);

    // Section 3: OBJS (per-room ordered JSON snapshots preserving seq)
    let mut objs = String::new();
    objs.push('{');
    let mut room_keys: Vec<&String> = world.rooms.keys().collect();
    room_keys.sort();
    for (ri, rname) in room_keys.iter().enumerate() {
        if ri > 0 {
            objs.push(',');
        }
        json::write_json_string(&mut objs, rname);
        objs.push(':');
        let snap = &world.rooms[*rname];
        objs.push('[');
        for (oi, d) in snap.objects.iter().enumerate() {
            if oi > 0 {
                objs.push(',');
            }
            objs.push_str(&format!(r#"{{"seq":{},"doc":{}}}"#, d.seq, d.json()));
        }
        objs.push(']');
    }
    objs.push('}');
    write_framed_section(&mut out, b"OBJS", objs.as_bytes());

    // Section 4: USRS (user state + memory + code + private auth kept on disk)
    let mut usrs = String::new();
    usrs.push('[');
    let mut ukeys: Vec<&String> = world.users.keys().collect();
    ukeys.sort();
    for (i, uid) in ukeys.iter().enumerate() {
        if i > 0 {
            usrs.push(',');
        }
        let u = &world.users[*uid];
        usrs.push_str(r#"{"id":"#);
        json::write_json_string(&mut usrs, &u.id);
        usrs.push_str(r#","username":"#);
        json::write_json_string(&mut usrs, &u.username);
        usrs.push_str(&format!(
            r#","cpu":{},"cpuAvailable":{},"gcl":{},"power":{},"money":{},"resources":{{"#,
            u.cpu, u.cpu_available, u.gcl, u.power, u.money
        ));
        for (i, (resource, amount)) in u.resources.iter().enumerate() {
            usrs.push_str(if i > 0 { "," } else { "" });
            json::write_json_string(&mut usrs, resource);
            usrs.push_str(&format!(":{amount}"));
        }
        usrs.push_str(r#"},"powerCreeps":"#);
        write_list(&u.power_creeps, &mut usrs);
        usrs.push_str(r#","runnerMode":"#);
        json::write_json_string(&mut usrs, &u.runner_mode);
        usrs.push_str(r#","memory":"#);
        json::write_json_string(&mut usrs, &u.memory.to_utf8_lossy());
        usrs.push_str(r#","code":"#);
        crate::runner::write_modules_json(&u.code_modules, &mut usrs);
        usrs.push('}');
    }
    usrs.push(']');
    write_framed_section(&mut out, b"USRS", usrs.as_bytes());

    // Section 5: FLAG (player flags as official `rooms.flags` records)
    let mut flags = String::new();
    world.flags.write_all_json(&mut flags);
    write_framed_section(&mut out, b"FLAG", flags.as_bytes());

    // Section 6: MRKT (orders with their seq, the transactions players see, and money histories)
    let mut market = String::from(r#"{"orders":["#);
    for (i, order) in world.market.orders.iter().enumerate() {
        market.push_str(if i > 0 { "," } else { "" });
        market.push_str(&format!(r#"{{"seq":{},"doc":{}}}"#, order.seq, order.json()));
    }
    market.push_str(r#"],"transactions":"#);
    write_list(&world.market.transactions, &mut market);
    for (name, lists) in [("moneyHistory", &world.market.money_history), ("stats", &world.market.stats)] {
        market.push_str(&format!(r#","{name}":{{"#));
        let mut keys: Vec<&String> = lists.keys().collect();
        keys.sort();
        for (i, key) in keys.into_iter().enumerate() {
            market.push_str(if i > 0 { "," } else { "" });
            json::write_json_string(&mut market, key);
            market.push(':');
            write_list(&lists[key], &mut market);
        }
        market.push('}');
    }
    market.push('}');
    write_framed_section(&mut out, b"MRKT", market.as_bytes());

    let final_path = dir.join("world.bin");
    let prev_path = dir.join("world.bin.prev");
    let tmp_path = dir.join("world.bin.tmp");

    {
        let mut f = File::create(&tmp_path)?;
        f.write_all(&out)?;
        f.sync_all()?;
    }
    if final_path.exists() {
        let _ = fs::rename(&final_path, &prev_path);
    }
    fs::rename(&tmp_path, &final_path)?;
    Ok(())
}

/// Loads `world.bin` verifying magic, version, and CRC32 on every section.
pub fn load_checkpoint(dir: &Path) -> io::Result<World> {
    let path = dir.join("world.bin");
    let mut buf = Vec::new();
    File::open(&path)?.read_to_end(&mut buf)?;
    if buf.len() < 12 || &buf[..8] != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid world.bin magic"));
    }
    let ver = u32::from_le_bytes(buf[8..12].try_into().unwrap());
    if ver != VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "unsupported world.bin version"));
    }

    let mut off = 12;
    let mut world = World::new(Policy::default());
    let mut terrain_store = TerrainStore::new();

    while off < buf.len() {
        let (tag, payload) = read_framed_section(&buf, &mut off)?;
        match &tag {
            b"META" => {
                let s = std::str::from_utf8(&payload)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad META utf8"))?;
                let j = json::parse(s)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                let seed = j.get("seed").and_then(|v| v.as_f64()).unwrap_or(1.0) as u64;
                let compat = if j.get("compat").and_then(|v| v.as_str()) == Some("mmo") {
                    Compat::Mmo
                } else {
                    Compat::Private
                };
                let gt = j.get("gameTime").and_then(|v| v.as_f64()).unwrap_or(1.0) as u64;
                let id_c = j.get("idCounter").and_then(|v| v.as_f64()).unwrap_or(0.0) as u64;
                let seq = j.get("seq").and_then(|v| v.as_f64()).unwrap_or(0.0) as u64;
                let mut policy = Policy::new(seed, compat);
                policy.vclock.game_time = gt;
                policy.wide_coords = j.get("wideCoords").and_then(|v| v.as_bool()).unwrap_or(false);
                world.policy = policy;
                world.ids = crate::ids::IdGen::new(seed, compat);
                world.ids.set_state(id_c, seq);
                let min_x = j.get("minX").and_then(|v| v.as_f64()).unwrap_or(-10.0) as i32;
                let max_x = j.get("maxX").and_then(|v| v.as_f64()).unwrap_or(10.0) as i32;
                let min_y = j.get("minY").and_then(|v| v.as_f64()).unwrap_or(-10.0) as i32;
                let max_y = j.get("maxY").and_then(|v| v.as_f64()).unwrap_or(10.0) as i32;
                world.meta = RoomsMeta::new(min_x, max_x, min_y, max_y, world.policy.wide_coords);
                if let Some(arr) = j.get("rooms").and_then(|v| v.as_arr()) {
                    for rv in arr {
                        if let Some(rn) = rv.as_str() {
                            if let Some((rx, ry)) = crate::common::room_name_to_xy(rn) {
                                world.meta.insert(rn.to_string(), rx, ry, RoomStatus::Normal);
                            }
                        }
                    }
                }
            }
            b"TERR" => {
                if payload.len() >= 4 {
                    let count = u32::from_le_bytes(payload[..4].try_into().unwrap()) as usize;
                    let mut p = 4;
                    for _ in 0..count {
                        let nlen = payload[p] as usize;
                        p += 1;
                        let name = std::str::from_utf8(&payload[p..p + nlen])
                            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad room name"))?
                            .to_string();
                        p += nlen;
                        let mut bits = [0u8; TERRAIN_PACKED_LEN];
                        bits.copy_from_slice(&payload[p..p + TERRAIN_PACKED_LEN]);
                        p += TERRAIN_PACKED_LEN;
                        terrain_store.insert(name, Arc::new(RoomTerrain::from_packed(Arc::new(bits))));
                    }
                }
            }
            b"OBJS" => {
                let s = std::str::from_utf8(&payload)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad OBJS utf8"))?;
                let j = json::parse(s)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                if let Some(rooms_arr) = j.as_obj() {
                    for (rname, rval) in rooms_arr {
                        let mut docs = Vec::new();
                        if let Some(arr) = rval.as_arr() {
                            for entry in arr {
                                let seq = entry.get("seq").and_then(|v| v.as_f64()).unwrap_or(0.0) as u64;
                                if let Some(dv) = entry.get("doc") {
                                    if let Val::Obj(obj) = Val::from_json(dv) {
                                        if let Some(id) = obj.get("_id").and_then(Val::as_str) {
                                            world.index.object_room.insert(id.to_string(), rname.clone());
                                            if let Some(parsed_id) = crate::doc::Id::try_from_str(id) {
                                                world.ids.reserve_imported(parsed_id);
                                            }
                                        }
                                        if let (Some(id), Some(Val::Obj(_))) = (obj.get("_id").and_then(Val::as_str), obj.get("interRoom")) {
                                            world.index.movers.push(id.to_string());
                                        }
                                        if let Some(u) = crate::world::vision_owner(&obj) {
                                            world.index.presence.entry(u.to_string()).or_default().insert(rname.clone());
                                        }
                                        docs.push(Doc::new(seq, obj));
                                    }
                                }
                            }
                        }
                        world.rooms.insert(rname.clone(), Arc::new(RoomSnapshot::new(rname.clone(), docs)));
                    }
                }
            }
            b"USRS" => {
                let s = std::str::from_utf8(&payload)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad USRS utf8"))?;
                let j = json::parse(s)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                if let Some(arr) = j.as_arr() {
                    for uv in arr {
                        let id = uv.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let username = uv.get("username").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let cpu = uv.get("cpu").and_then(|v| v.as_f64()).unwrap_or(20.0) as u32;
                        let mut u = UserState::new(id.clone(), username, cpu, world.policy.vclock.now_ms());
                        u.cpu_available = uv.get("cpuAvailable").and_then(|v| v.as_f64()).unwrap_or(10_000.0) as i64;
                        u.gcl = uv.get("gcl").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        u.power = uv.get("power").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        u.money = uv.get("money").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        for (resource, amount) in uv.get("resources").and_then(|v| v.as_obj()).into_iter().flatten() {
                            u.resources.insert(resource.clone(), amount.as_f64().unwrap_or(0.0));
                        }
                        u.power_creeps = read_list(uv.get("powerCreeps"));
                        u.runner_mode = uv.get("runnerMode").and_then(|v| v.as_str()).unwrap_or("strict").to_string();
                        if let Some(mem) = uv.get("memory").and_then(|v| v.as_str()) {
                            u.memory = JsStr::from_utf8(mem);
                        }
                        if let Some(code) = uv.get("code") {
                            u.code_modules = Arc::new(crate::runner::read_modules_json(code));
                        }
                        world.users.insert(id, u);
                    }
                }
            }
            b"FLAG" => {
                let s = std::str::from_utf8(&payload)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad FLAG utf8"))?;
                let j = json::parse(s)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                if let Some(records) = j.as_arr() {
                    world.flags.import_records(records);
                }
            }
            b"MRKT" => {
                let s = std::str::from_utf8(&payload)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad MRKT utf8"))?;
                let j = json::parse(s)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                for entry in j.get("orders").and_then(|v| v.as_arr()).into_iter().flatten() {
                    let seq = entry.get("seq").and_then(|v| v.as_f64()).unwrap_or(0.0) as u64;
                    if let Some(Val::Obj(order)) = entry.get("doc").map(Val::from_json) {
                        world.market.orders.push(Doc::new(seq, order));
                    }
                }
                world.market.transactions = read_list(j.get("transactions"));
                let lists = |name: &str| {
                    let all = j.get(name).and_then(|v| v.as_obj()).into_iter().flatten();
                    all.map(|(key, list)| (key.clone(), read_list(Some(list)))).collect()
                };
                world.market.money_history = lists("moneyHistory");
                world.market.stats = lists("stats");
            }
            _ => {}
        }
    }
    world.terrain = Arc::new(terrain_store);
    let _ = world.publish_view();
    Ok(world)
}

/// Appends one fsync'd JSON line to `<dir>/journal/accounts.log`.
pub fn append_account_journal(dir: &Path, line: &str) -> io::Result<()> {
    let jdir = dir.join("journal");
    fs::create_dir_all(&jdir)?;
    let path = jdir.join("accounts.log");
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(f, "{line}")?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapgen::{generate_world, MapGenOptions};

    #[test]
    fn checkpoint_roundtrip_and_crc_verification() {
        let mut world = World::new(Policy::new(7, Compat::Private));
        let rooms = generate_world(
            &mut world,
            &MapGenOptions {
                width: 2,
                height: 2,
                seed: 7,
                portals: false,
                threads: 1,
            },
        )
        .unwrap();
        let u = UserState::new("u1".into(), "alice".into(), 30, world.policy.vclock.now_ms());
        let mut u = u;
        (u.power, u.money) = (2000.0, 1500.0);
        u.resources.insert("pixel".into(), 4.0);
        let mut thing = Obj::new();
        thing.set(crate::atom!("_id"), Val::str("x1"));
        u.power_creeps.push(thing.clone());
        world.users.insert("u1".into(), u);
        world.market.orders.push(Doc::new(77, thing.clone()));
        world.market.transactions.push(thing.clone());
        world.market.money_history.insert("u1".into(), vec![thing.clone()]);

        let dir = std::env::temp_dir().join("krebs_rs_ckpt_test");
        let _ = fs::remove_dir_all(&dir);
        save_checkpoint(&world, &dir).unwrap();
        append_account_journal(&dir, r#"{"op":"user","id":"u1"}"#).unwrap();

        let loaded = load_checkpoint(&dir).unwrap();
        assert_eq!(loaded.policy.seed, 7);
        assert_eq!(loaded.rooms.len(), rooms.len());
        assert_eq!(loaded.users.get("u1").unwrap().username, "alice");
        assert!(loaded.terrain.get(&rooms[0]).is_some());
        let alice = &loaded.users["u1"];
        assert_eq!((alice.power, alice.money, alice.resources["pixel"]), (2000.0, 1500.0, 4.0));
        assert_eq!(alice.power_creeps, [thing.clone()]);
        assert_eq!((loaded.market.orders[0].seq, loaded.market.orders[0].id()), (77, Some("x1")));
        assert_eq!(loaded.market.transactions, [thing.clone()]);
        assert_eq!(loaded.market.money_history["u1"], [thing]);
        let _ = fs::remove_dir_all(&dir);
    }
}
