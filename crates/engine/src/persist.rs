//! CRC32-framed binary checkpoint (`world.bin`) with separate immutable static
//! terrain section, atomic `tmp -> fsync -> .prev -> rename`, and fsync'd
//! `journal/accounts.log` replay for user/auth/code writes.

use crate::atom;
use crate::doc::{Atom, Doc, Obj, Val};
use crate::flags::PlayerFlags;
use crate::policy::{Compat, Policy};
use crate::world::{
    MarketState, RoomPlans, RoomSnapshot, RoomStatus, RoomTerrain, RoomsMeta, Score, TerrainStore, UserAuth, UserState, World,
    TERRAIN_PACKED_LEN,
};
use std::collections::HashMap;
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

/// Everything a checkpoint holds, taken at one moment. The game goes on while it is written.
pub struct Checkpoint {
    policy: Policy,
    ids: (u64, u64),
    meta: RoomsMeta,
    terrain: Arc<TerrainStore>,
    rooms: HashMap<String, Arc<RoomSnapshot>>,
    users: HashMap<String, UserState>,
    market: MarketState,
    flags: PlayerFlags,
    custom_data: HashMap<String, Val>,
    season: String,
}

fn sorted<V>(map: &HashMap<String, V>) -> Vec<(&String, &V)> {
    let mut all: Vec<_> = map.iter().collect();
    all.sort_by_key(|(key, _)| *key);
    all
}

/// Text that JSON cannot hold, such as half a sign in a player's memory, is kept as UTF-16.
fn js_str(s: &JsStr) -> Val {
    let text = s.to_utf8_lossy();
    if JsStr::from_utf8(&text) == *s {
        return Val::str(text);
    }
    let units: Vec<u8> = s.to_utf16_vec().into_iter().flat_map(u16::to_le_bytes).collect();
    let mut o = Obj::new();
    o.set(atom!("utf16"), Val::str(util::base64::encode(&units)));
    Val::Obj(o)
}

fn read_js_str(j: &json::Json) -> Option<JsStr> {
    if let Some(text) = j.as_str() {
        return Some(JsStr::from_utf8(text));
    }
    let bytes = util::base64::decode(j.get("utf16")?.as_str()?).ok()?;
    Some(JsStr::from_utf16(bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect()))
}

fn score_doc(score: &Score) -> Val {
    let mut o = Obj::new();
    o.set(atom!("control"), Val::Num(score.control));
    o.set(atom!("power"), Val::Num(score.power));
    Val::Obj(o)
}

fn read_score(j: &json::Json) -> Score {
    let num = |key: &str| j.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
    Score { control: num("control"), power: num("power") }
}

fn write_user(u: &UserState, out: &mut String) {
    let mut o = Obj::new();
    let mut put = |key: &str, val: Val| o.set(Atom::new(key), val);
    let text = |s: &Option<String>| s.as_deref().map_or(Val::Null, Val::str);
    put("id", Val::str(u.id.as_str()));
    put("username", Val::str(u.username.as_str()));
    put("email", text(&u.email));
    put("badge", u.badge.clone().map_or(Val::Null, Val::Obj));
    put("cpu", Val::Num(u.cpu as f64));
    put("cpuAvailable", Val::Num(u.cpu_available as f64));
    put("gcl", Val::Num(u.gcl));
    put("power", Val::Num(u.power));
    put("score", score_doc(&u.score));
    let mut past = Obj::new();
    for (month, score) in &u.past_scores {
        past.set(Atom::new(month), score_doc(score));
    }
    put("pastScores", Val::Obj(past));
    put("money", Val::Num(u.money));
    let mut resources = Obj::new();
    for (resource, amount) in &u.resources {
        resources.set(Atom::new(resource), Val::Num(*amount));
    }
    put("resources", Val::Obj(resources));
    put("powerCreeps", Val::Arr(u.power_creeps.iter().cloned().map(Val::Obj).collect()));
    put("active", Val::Num(u.active as f64));
    put("registeredDate", Val::Num(u.registered_date as f64));
    put("lastUsedCpu", Val::Num(u.last_used_cpu as f64));
    put("lastUsedDirtyTime", Val::Num(u.last_used_dirty_time as f64));
    put("runnerMode", Val::str(u.runner_mode.as_str()));
    put("memory", js_str(&u.memory));
    let mut segments = Obj::new();
    let mut ids: Vec<&u8> = u.segments.keys().collect();
    ids.sort();
    for id in ids {
        segments.set(Atom::new(&id.to_string()), js_str(&u.segments[id]));
    }
    put("segments", Val::Obj(segments));
    put("interShardMemory", js_str(&u.inter_shard_memory));
    put("codeBranch", Val::str(u.code_branch.as_str()));
    put("codeTimestamp", Val::Num(u.code_timestamp as f64));
    put("notifyPrefs", Val::Obj(u.notify_prefs.clone()));
    put("skipTicksPenalty", Val::Num(u.skip_ticks_penalty as f64));
    let mut auth = Obj::new();
    auth.set(atom!("passwordHash"), text(&u.auth.password_hash));
    auth.set(atom!("passwordSalt"), text(&u.auth.password_salt));
    auth.set(atom!("passwordAlgo"), text(&u.auth.password_algo));
    auth.set(atom!("authTokens"), Val::Arr(u.auth.auth_tokens.iter().map(|t| Val::str(t.as_str())).collect()));
    auth.set(atom!("steamId"), text(&u.auth.steam_id));
    put("auth", Val::Obj(auth));
    o.write_json(out);
    out.pop();
    out.push_str(r#","code":"#);
    crate::runner::write_modules_json(&u.code_modules, out);
    out.push('}');
}

fn read_user(uv: &json::Json, now_ms: u64) -> UserState {
    let text = |key: &str| uv.get(key).and_then(|v| v.as_str()).map(String::from);
    let num = |key: &str| uv.get(key).and_then(|v| v.as_f64());
    let object = |key: &str| match uv.get(key).map(Val::from_json) {
        Some(Val::Obj(o)) => Some(o),
        _ => None,
    };
    let cpu = num("cpu").unwrap_or(20.0) as u32;
    let mut u = UserState::new(text("id").unwrap_or_default(), text("username").unwrap_or_default(), cpu, now_ms);
    u.email = text("email");
    u.badge = object("badge");
    u.cpu_available = num("cpuAvailable").unwrap_or(10_000.0) as i64;
    u.gcl = num("gcl").unwrap_or(0.0);
    u.power = num("power").unwrap_or(0.0);
    u.score = uv.get("score").map(read_score).unwrap_or_default();
    for (month, score) in uv.get("pastScores").and_then(|v| v.as_obj()).into_iter().flatten() {
        u.past_scores.insert(month.clone(), read_score(score));
    }
    u.money = num("money").unwrap_or(0.0);
    for (resource, amount) in uv.get("resources").and_then(|v| v.as_obj()).into_iter().flatten() {
        u.resources.insert(resource.clone(), amount.as_f64().unwrap_or(0.0));
    }
    u.power_creeps = read_list(uv.get("powerCreeps"));
    u.active = num("active").map_or(u.active, |v| v as u32);
    u.registered_date = num("registeredDate").map_or(u.registered_date, |v| v as u64);
    u.last_used_cpu = num("lastUsedCpu").unwrap_or(0.0) as u32;
    u.last_used_dirty_time = num("lastUsedDirtyTime").unwrap_or(0.0) as u64;
    u.runner_mode = text("runnerMode").unwrap_or(u.runner_mode);
    if let Some(memory) = uv.get("memory").and_then(read_js_str) {
        u.memory = memory;
    }
    for (id, segment) in uv.get("segments").and_then(|v| v.as_obj()).into_iter().flatten() {
        if let (Ok(id), Some(segment)) = (id.parse(), read_js_str(segment)) {
            u.segments.insert(id, segment);
        }
    }
    if let Some(memory) = uv.get("interShardMemory").and_then(read_js_str) {
        u.inter_shard_memory = memory;
    }
    u.code_branch = text("codeBranch").unwrap_or(u.code_branch);
    u.code_timestamp = num("codeTimestamp").map_or(u.code_timestamp, |v| v as u64);
    if let Some(code) = uv.get("code") {
        u.code_modules = Arc::new(crate::runner::read_modules_json(code));
    }
    u.notify_prefs = object("notifyPrefs").unwrap_or_default();
    u.skip_ticks_penalty = num("skipTicksPenalty").unwrap_or(0.0) as u32;
    if let Some(auth) = uv.get("auth") {
        let text = |key: &str| auth.get(key).and_then(|v| v.as_str()).map(String::from);
        let tokens = auth.get("authTokens").and_then(|v| v.as_arr()).into_iter().flatten();
        u.auth = UserAuth {
            password_hash: text("passwordHash"),
            password_salt: text("passwordSalt"),
            password_algo: text("passwordAlgo"),
            auth_tokens: tokens.filter_map(|t| t.as_str().map(String::from)).collect(),
            steam_id: text("steamId"),
        };
    }
    u
}

/// What `RoomsMeta` holds about a room besides its name, with the names the official database uses,
/// left out where it is the usual.
pub(crate) fn room_facts(meta: &RoomsMeta, i: usize) -> Obj {
    let mut o = Obj::new();
    let plans = &meta.plans[i];
    if meta.statuses[i] == RoomStatus::OutOfBorders {
        o.set(atom!("status"), Val::str("out of borders"));
    }
    if plans.is_highway {
        o.set(atom!("bus"), Val::Bool(true));
    }
    if let Some(kind) = &plans.deposit_type {
        o.set(atom!("depositType"), Val::str(kind.as_str()));
    }
    let numbers = [
        ("openTime", meta.open_times[i].map(|t| t as f64)),
        ("novice", meta.novice[i].map(|t| t as f64)),
        ("respawnArea", meta.respawn_area[i].map(|t| t as f64)),
        ("invaderGoal", plans.invader_goal),
        ("powerBankTime", plans.power_bank_time.map(|t| t as f64)),
        ("nextNpcMarketOrder", plans.next_npc_order.map(|t| t as f64)),
    ];
    for (key, value) in numbers {
        if let Some(value) = value {
            o.set(Atom::new(key), Val::Num(value));
        }
    }
    o
}

pub(crate) fn take_room_facts(meta: &mut RoomsMeta, i: usize, o: &json::Json) {
    if o.get("status").and_then(|v| v.as_str()) == Some("out of borders") {
        meta.statuses[i] = RoomStatus::OutOfBorders;
    }
    let number = |key: &str| o.get(key).and_then(|v| v.as_f64());
    let time = |key: &str| number(key).map(|v| v as u64);
    (meta.open_times[i], meta.novice[i], meta.respawn_area[i]) = (time("openTime"), time("novice"), time("respawnArea"));
    meta.plans[i] = RoomPlans {
        is_highway: o.get("bus").and_then(|v| v.as_bool()).unwrap_or(false),
        deposit_type: o.get("depositType").and_then(|v| v.as_str()).map(String::from),
        invader_goal: number("invaderGoal"),
        power_bank_time: time("powerBankTime"),
        next_npc_order: time("nextNpcMarketOrder"),
    };
}

fn write_room_facts(meta: &RoomsMeta, out: &mut String) {
    let mut all = Obj::new();
    for (i, name) in meta.names.iter().enumerate() {
        let facts = room_facts(meta, i);
        if !facts.is_empty() {
            all.set(Atom::new(name), Val::Obj(facts));
        }
    }
    all.write_json(out);
}

fn read_room_facts(meta: &mut RoomsMeta, facts: Option<&json::Json>) {
    for (name, o) in facts.and_then(|v| v.as_obj()).into_iter().flatten() {
        if let Some(i) = meta.index_of(name) {
            take_room_facts(meta, i, o);
        }
    }
}

/// Saves `world` to `<dir>/world.bin`.
pub fn save_checkpoint(world: &mut World, dir: &Path) -> io::Result<()> {
    Checkpoint::of(world).save(dir)
}

impl Checkpoint {
    /// Copies hardly anything: rooms, terrain, memory and code are shared with the world.
    pub fn of(world: &mut World) -> Self {
        world.flush_all_hot_rooms();
        Self {
            policy: world.policy.clone(),
            ids: (world.ids.counter(), world.ids.seq()),
            meta: world.meta.clone(),
            terrain: world.terrain.clone(),
            rooms: world.rooms.clone(),
            users: world.users.clone(),
            market: world.market.clone(),
            flags: world.flags.clone(),
            custom_data: world.custom_data.clone(),
            season: world.season.clone(),
        }
    }

    pub fn game_time(&self) -> u64 {
        self.policy.vclock.game_time
    }

    /// Writes `<dir>/world.bin` in one move and keeps the one before it as `world.bin.prev`.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let mut out = Vec::with_capacity(64 * 1024);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());

        let clock = &self.policy.vclock;
        let mut meta = format!(
            r#"{{"seed":{},"compat":"{}","gameTime":{},"epochMs":{},"msPerTick":{},"idCounter":{},"seq":{},"minX":{},"maxX":{},"minY":{},"maxY":{},"wideCoords":{},"rooms":["#,
            self.policy.seed,
            match self.policy.compat {
                Compat::Private => "private",
                Compat::Mmo => "mmo",
            },
            clock.game_time,
            clock.epoch_ms,
            clock.ms_per_tick,
            self.ids.0,
            self.ids.1,
            self.meta.min_x,
            self.meta.max_x,
            self.meta.min_y,
            self.meta.max_y,
            self.policy.wide_coords,
        );
        for (i, n) in self.meta.names.iter().enumerate() {
            meta.push_str(if i > 0 { "," } else { "" });
            json::write_json_string(&mut meta, n);
        }
        meta.push_str(r#"],"season":"#);
        json::write_json_string(&mut meta, &self.season);
        meta.push_str(r#","roomFacts":"#);
        write_room_facts(&self.meta, &mut meta);
        meta.push_str(r#","customData":{"#);
        for (i, (key, val)) in sorted(&self.custom_data).into_iter().enumerate() {
            meta.push_str(if i > 0 { "," } else { "" });
            json::write_json_string(&mut meta, key);
            meta.push(':');
            val.write_json(&mut meta);
        }
        meta.push_str("}}");
        write_framed_section(&mut out, b"META", meta.as_bytes());

        // Terrain, packed to 625 bytes a room.
        let mut terr = Vec::new();
        let mut rnames: Vec<(&String, _)> = self.terrain.iter().collect();
        rnames.sort_by_key(|(name, _)| *name);
        terr.extend_from_slice(&(rnames.len() as u32).to_le_bytes());
        for (name, t) in rnames {
            terr.push(name.len() as u8);
            terr.extend_from_slice(name.as_bytes());
            terr.extend_from_slice(&*t.packed);
        }
        write_framed_section(&mut out, b"TERR", &terr);

        // Every room's objects in their order, each with its `seq`.
        let mut objs = String::from("{");
        for (ri, (rname, snap)) in sorted(&self.rooms).into_iter().enumerate() {
            objs.push_str(if ri > 0 { "," } else { "" });
            json::write_json_string(&mut objs, rname);
            objs.push_str(":[");
            for (oi, d) in snap.objects.iter().enumerate() {
                objs.push_str(if oi > 0 { "," } else { "" });
                objs.push_str(&format!(r#"{{"seq":{},"doc":"#, d.seq));
                d.obj.write_json(&mut objs);
                objs.push('}');
            }
            objs.push(']');
        }
        objs.push('}');
        write_framed_section(&mut out, b"OBJS", objs.as_bytes());

        let mut usrs = String::from("[");
        for (i, (_, u)) in sorted(&self.users).into_iter().enumerate() {
            usrs.push_str(if i > 0 { "," } else { "" });
            write_user(u, &mut usrs);
        }
        usrs.push(']');
        write_framed_section(&mut out, b"USRS", usrs.as_bytes());

        // Player flags as official `rooms.flags` records.
        let mut flags = String::new();
        self.flags.write_all_json(&mut flags);
        write_framed_section(&mut out, b"FLAG", flags.as_bytes());

        // Orders with their `seq`, the transactions players see, and the histories.
        let mut market = String::from(r#"{"orders":["#);
        for (i, order) in self.market.orders.iter().enumerate() {
            market.push_str(if i > 0 { "," } else { "" });
            market.push_str(&format!(r#"{{"seq":{},"doc":{}}}"#, order.seq, order.json()));
        }
        market.push_str(r#"],"transactions":"#);
        write_list(&self.market.transactions, &mut market);
        for (name, lists) in [("moneyHistory", &self.market.money_history), ("stats", &self.market.stats)] {
            market.push_str(&format!(r#","{name}":{{"#));
            for (i, (key, list)) in sorted(lists).into_iter().enumerate() {
                market.push_str(if i > 0 { "," } else { "" });
                json::write_json_string(&mut market, key);
                market.push(':');
                write_list(list, &mut market);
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
}

/// Whether there is a saved world in `dir`, good or bad.
pub fn has_checkpoint(dir: &Path) -> bool {
    dir.join("world.bin").exists() || dir.join("world.bin.prev").exists()
}

/// Loads the last world saved in `dir`, or the one before it when that one cannot be read.
pub fn load_checkpoint(dir: &Path) -> io::Result<World> {
    load_file(&dir.join("world.bin")).or_else(|error| load_file(&dir.join("world.bin.prev")).map_err(|_| error))
}

/// Loads one saved world, checking its magic, version and the CRC32 of every section.
fn load_file(path: &Path) -> io::Result<World> {
    let mut buf = Vec::new();
    File::open(path)?.read_to_end(&mut buf)?;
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
    let mut rooms = Vec::new();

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
                if let Some(epoch) = j.get("epochMs").and_then(|v| v.as_f64()) {
                    policy.vclock.epoch_ms = epoch as u64;
                }
                if let Some(ms) = j.get("msPerTick").and_then(|v| v.as_f64()) {
                    policy.vclock.ms_per_tick = ms as u64;
                }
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
                read_room_facts(&mut world.meta, j.get("roomFacts"));
                world.season = j.get("season").and_then(|v| v.as_str()).unwrap_or("").to_string();
                for (key, val) in j.get("customData").and_then(|v| v.as_obj()).into_iter().flatten() {
                    world.custom_data.insert(key.clone(), Val::from_json(val));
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
                                        if let (Some(id), Some(Val::Obj(_))) = (obj.get("_id").and_then(Val::as_str), obj.get("send")) {
                                            world.index.terminal_sends.push((rname.clone(), id.to_string()));
                                        }
                                        docs.push(Doc::new(seq, obj));
                                    }
                                }
                            }
                        }
                        rooms.push(RoomSnapshot::new(rname.clone(), docs));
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
                        let u = read_user(uv, world.policy.vclock.now_ms());
                        world.users.insert(u.id.clone(), u);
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
    // Each room runs once, whoever is in it, and settles again from there.
    for room in rooms {
        world.install_room(Arc::new(room));
    }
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
        save_checkpoint(&mut world, &dir).unwrap();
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

    #[test]
    fn everything_about_a_player_and_a_room_comes_back() {
        let mut world = World::new(Policy::new(7, Compat::Private));
        let options = MapGenOptions { width: 2, height: 2, seed: 7, portals: false, threads: 1 };
        generate_world(&mut world, &options).unwrap();
        world.policy.vclock.ms_per_tick = 250;
        (world.meta.novice[1], world.meta.respawn_area[2], world.meta.open_times[3]) = (Some(11), Some(12), Some(13));
        world.meta.statuses[2] = RoomStatus::OutOfBorders;
        world.meta.plans[1] = RoomPlans {
            is_highway: true,
            deposit_type: Some("mist".into()),
            invader_goal: Some(1.0),
            power_bank_time: Some(2),
            next_npc_order: Some(3),
        };
        world.custom_data.insert("whitelist".into(), Val::Arr(vec![Val::str("alice")]));
        world.season = "2027-01".into();
        let mut u = UserState::new("u1".into(), "alice".into(), 30, 5);
        u.score = Score { control: 12.0, power: 3.0 };
        u.past_scores.insert("2026-12".into(), Score { control: 7.0, power: 0.0 });
        (u.email, u.active, u.last_used_cpu, u.last_used_dirty_time) = (Some("a@b.c".into()), 77, 3, 4);
        u.badge = Some(world.rooms.values().next().unwrap().objects[0].obj.clone());
        u.memory = JsStr::from_utf16(vec![0x41, 0xD83D, 0x42]);
        u.segments.insert(9, JsStr::from_utf8("é€"));
        u.inter_shard_memory = JsStr::from_utf8("shared");
        (u.code_branch, u.code_timestamp, u.skip_ticks_penalty) = ("sim".into(), 99, 2);
        u.notify_prefs.set(atom!("disabled"), Val::Bool(true));
        u.auth = UserAuth {
            password_hash: Some("h".into()),
            password_salt: Some("s".into()),
            password_algo: Some("pbkdf2-sha1".into()),
            auth_tokens: vec!["t1".into(), "t2".into()],
            steam_id: Some("765".into()),
        };
        world.users.insert("u1".into(), u);

        let dir = std::env::temp_dir().join(format!("krebs_all_back_{}", std::process::id()));
        save_checkpoint(&mut world, &dir).unwrap();
        let loaded = load_checkpoint(&dir).unwrap();
        assert_eq!(format!("{:?}", loaded.users["u1"]), format!("{:?}", world.users["u1"]));
        let facts = |m: &RoomsMeta| {
            let times = (m.open_times.clone(), m.novice.clone(), m.respawn_area.clone());
            (m.names.clone(), m.statuses.clone(), times, m.plans.clone())
        };
        assert_eq!(facts(&loaded.meta), facts(&world.meta));
        assert_eq!(loaded.policy.vclock, world.policy.vclock);
        assert_eq!(loaded.custom_data, world.custom_data);
        assert_eq!(loaded.season, "2027-01");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_save_falls_back_to_the_one_before() {
        let dir = std::env::temp_dir().join(format!("krebs_damaged_{}", std::process::id()));
        let mut world = World::new(Policy::new(7, Compat::Private));
        assert!(!has_checkpoint(&dir));
        for time in [5, 6] {
            world.policy.vclock.game_time = time;
            save_checkpoint(&mut world, &dir).unwrap();
        }
        assert_eq!(load_checkpoint(&dir).unwrap().game_time(), 6);
        let path = dir.join("world.bin");
        let mut bytes = fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        fs::write(&path, &bytes).unwrap();
        assert_eq!(load_checkpoint(&dir).unwrap().game_time(), 5);
        fs::write(dir.join("world.bin.prev"), b"nothing").unwrap();
        assert!(load_checkpoint(&dir).is_err() && has_checkpoint(&dir));
        let _ = fs::remove_dir_all(&dir);
    }
}
