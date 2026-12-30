//! HTTP (`POST /cli`, `GET /greeting`) and TCP line CLI listener backed by the
//! official Screeps JS console globals (`storage.db.*`, `storage.env`, `system.*`,
//! `utils.*`, `auth.*`, `bots.*`, `map.*`).

use crate::AppState;
use backend::auth;
use backend::cli::{handle_http_cli, CliConfig};
use backend::http::read_request;
use engine::atom;
use engine::doc::{Doc, Val};
use engine::world::{RoomSnapshot, UserState};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use util::json::{self, Json};

pub fn eval_cli_command(state: &Arc<Mutex<AppState>>, cmd: &str) -> String {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    #[cfg(feature = "v8-runtime")]
    {
        return runtime::cli_js::eval_cli_js(trimmed, |op, args_json| {
            dispatch_cli_op(state, op, args_json)
        });
    }
    #[cfg(not(feature = "v8-runtime"))]
    {
        eval_cli_fallback(state, trimmed)
    }
}

#[cfg(not(feature = "v8-runtime"))]
fn eval_cli_fallback(state: &Arc<Mutex<AppState>>, trimmed: &str) -> String {
    if trimmed.starts_with("storage.db.users.count") {
        let g = state.lock().unwrap();
        return g.world.users.len().to_string();
    }
    if trimmed.contains("system.pauseSimulation") {
        return dispatch_cli_op(state, "system.pauseSimulation", "null");
    }
    if trimmed.contains("system.resumeSimulation") {
        return dispatch_cli_op(state, "system.resumeSimulation", "null");
    }
    if trimmed.contains("system.getTickDuration") {
        return dispatch_cli_op(state, "system.getTickDuration", "null");
    }
    if trimmed.contains("system.save") {
        return dispatch_cli_op(state, "system.save", "null");
    }
    if trimmed.contains("system.resetAllData") {
        return dispatch_cli_op(state, "system.resetAllData", "null");
    }
    if trimmed.contains("storage.env.get('gameTime')")
        || trimmed.contains("storage.env.get(\"gameTime\")")
        || trimmed == "gameTime"
    {
        return state.lock().unwrap().world.game_time().to_string();
    }
    if trimmed == "help" || trimmed == "help()" {
        return "commands: storage.db.*, storage.env, system.*, utils.*, auth.*, bots.*, map.* (build with --features v8-runtime for full JS)".into();
    }
    format!("error: unsupported CLI command without --features v8-runtime: {trimmed}")
}

fn json_matches_query(doc: &Json, query: &Json) -> bool {
    let Some(qobj) = query.as_obj() else {
        return true;
    };
    for (k, qv) in qobj {
        let dv = doc.get(k);
        if dv != Some(qv) {
            return false;
        }
    }
    true
}

fn user_to_json(u: &UserState) -> Json {
    let mut entries = Vec::new();
    entries.push(("_id".into(), Json::Str(u.id.clone())));
    entries.push(("username".into(), Json::Str(u.username.clone())));
    entries.push(("usernameLower".into(), Json::Str(u.username.to_lowercase())));
    entries.push(("cpu".into(), Json::Num(u.cpu as f64)));
    entries.push(("cpuAvailable".into(), Json::Num(u.cpu_available as f64)));
    entries.push(("gcl".into(), Json::Num(u.gcl)));
    entries.push(("power".into(), Json::Num(u.power)));
    entries.push(("money".into(), Json::Num(u.money)));
    entries.push(("active".into(), Json::Num(u.active as f64)));
    if let Some(e) = &u.email {
        entries.push(("email".into(), Json::Str(e.clone())));
    }
    Json::Obj(entries)
}

fn err_json(msg: impl Into<String>) -> String {
    let mut out = String::from(r#"{"__err":"#);
    json::write_json_string(&mut out, &msg.into());
    out.push('}');
    out
}

pub fn dispatch_cli_op(state: &Arc<Mutex<AppState>>, op: &str, args_json: &str) -> String {
    let args = json::parse(args_json).unwrap_or(Json::Null);
    let mut g = state.lock().unwrap();
    match op {
        "system.pauseSimulation" => {
            g.paused = true;
            g.pending_cmds.push(engine::world::Command::Pause);
            "true".into()
        }
        "system.resumeSimulation" => {
            g.paused = false;
            g.pending_cmds.push(engine::world::Command::Resume);
            "true".into()
        }
        "system.getTickDuration" => g.tick_rate_ms.to_string(),
        "system.setTickDuration" => {
            let ms = args.get("ms").and_then(Json::as_f64).unwrap_or(100.0).max(0.0) as u64;
            g.tick_rate_ms = ms;
            g.pending_cmds.push(engine::world::Command::SetTickRateMs(ms));
            ms.to_string()
        }
        "system.save" => {
            g.pending_cmds.push(engine::world::Command::Save);
            "true".into()
        }
        "system.runTicks" => {
            let n = args.get("n").and_then(Json::as_f64).unwrap_or(1.0).max(1.0) as u64;
            g.pending_cmds.push(engine::world::Command::RunTicks(n));
            "true".into()
        }
        "system.resetAllData" => {
            let Some(orig) = g.world_original.clone() else {
                return err_json("world.original not configured");
            };
            match engine::loki::import_db_json(std::path::Path::new(&orig)) {
                Ok(mut w) => {
                    w.policy.disabled_cronjobs = g.world.policy.disabled_cronjobs.clone();
                    g.world = w;
                    "true".into()
                }
                Err(e) => err_json(e),
            }
        }
        "env.get" => {
            let key = args.get("key").and_then(Json::as_str).unwrap_or("");
            match key {
                "gameTime" => g.world.game_time().to_string(),
                "mainLoopPaused" => if g.paused { "1".into() } else { "0".into() },
                "tickDuration" => g.tick_rate_ms.to_string(),
                other => g
                    .world
                    .custom_data
                    .get(other)
                    .map(Val::to_json_string)
                    .unwrap_or_else(|| "null".into()),
            }
        }
        "env.set" => {
            let key = args.get("key").and_then(Json::as_str).unwrap_or("").to_string();
            let val = args.get("value").cloned().unwrap_or(Json::Null);
            match key.as_str() {
                "gameTime" => {
                    if let Some(gt) = val.as_f64() {
                        g.world.policy.vclock.game_time = gt.max(0.0) as u64;
                    }
                }
                "mainLoopPaused" => {
                    let paused = val.as_f64().unwrap_or(0.0) != 0.0 || val == Json::Bool(true);
                    g.paused = paused;
                    g.pending_cmds.push(if paused {
                        engine::world::Command::Pause
                    } else {
                        engine::world::Command::Resume
                    });
                }
                "tickDuration" => {
                    if let Some(ms) = val.as_f64() {
                        g.tick_rate_ms = ms.max(0.0) as u64;
                    }
                }
                _ => {
                    g.world.custom_data.insert(key, Val::from_json(&val));
                }
            }
            "true".into()
        }
        "env.del" => {
            let key = args.get("key").and_then(Json::as_str).unwrap_or("");
            g.world.custom_data.remove(key);
            "true".into()
        }
        "utils.setCPULimit" => {
            let username = args.get("username").and_then(Json::as_str).unwrap_or("");
            let limit = args.get("limit").and_then(Json::as_f64).unwrap_or(20.0).max(0.0) as u32;
            if let Some(u) = g
                .world
                .users
                .values_mut()
                .find(|u| u.username == username || u.id == username)
            {
                u.cpu = limit;
                "true".into()
            } else {
                "false".into()
            }
        }
        "utils.addWhitelistUser" => {
            let room = args.get("username").and_then(Json::as_str).unwrap_or("").to_string();
            let mut arr = match g.world.custom_data.get("whitelist") {
                Some(Val::Arr(a)) => a.clone(),
                _ => Vec::new(),
            };
            if !arr.iter().any(|v| v.as_str() == Some(&room)) {
                arr.push(Val::str(room));
            }
            g.world.custom_data.insert("whitelist".into(), Val::Arr(arr));
            "true".into()
        }
        "auth.createAuthToken" => {
            let name = args.get("user").and_then(Json::as_str).unwrap_or("");
            let found = g
                .world
                .users
                .values()
                .find(|u| u.username == name || u.id == name)
                .map(|u| u.id.clone());
            let Some(uid) = found else {
                return err_json(format!("user not found: {name}"));
            };
            let now_s = g.world.policy.vclock.now_ms() / 1000;
            let tok = auth::issue_token(&g.secret, &uid, now_s);
            let mut out = String::new();
            json::write_json_string(&mut out, &tok);
            out
        }
        "bots.removeUser" => {
            let name = args.get("user").and_then(Json::as_str).unwrap_or("");
            let uid_opt = g
                .world
                .users
                .values()
                .find(|u| u.username == name || u.id == name)
                .map(|u| u.id.clone());
            if let Some(uid) = uid_opt {
                g.world.users.remove(&uid);
                g.world.index.presence.remove(&uid);
                "true".into()
            } else {
                "false".into()
            }
        }
        "map.updateRoomImageAssets" => "true".into(),
        "db.count" | "db.find" | "db.findOne" => {
            let col = args.get("col").and_then(Json::as_str).unwrap_or("");
            let query = args.get("query").cloned().unwrap_or(Json::Obj(Vec::new()));
            let docs: Vec<Json> = match col {
                "users" => g.world.users.values().map(user_to_json).collect(),
                "rooms" => g
                    .world
                    .meta
                    .names
                    .iter()
                    .map(|rn| {
                        Json::Obj(vec![
                            ("_id".into(), Json::Str(rn.clone())),
                            ("status".into(), Json::Str("normal".into())),
                        ])
                    })
                    .collect(),
                "rooms.objects" => g
                    .world
                    .rooms
                    .values()
                    .flat_map(|s| s.objects.iter())
                    .filter_map(|d| json::parse(d.json()).ok())
                    .collect(),
                _ => Vec::new(),
            };
            let matched: Vec<Json> = docs
                .into_iter()
                .filter(|d| json_matches_query(d, &query))
                .collect();
            match op {
                "db.count" => matched.len().to_string(),
                "db.findOne" => matched
                    .first()
                    .map(Json::to_json_string)
                    .unwrap_or_else(|| "null".into()),
                _ => Json::Arr(matched).to_json_string(),
            }
        }
        "db.insert" => {
            let col = args.get("col").and_then(Json::as_str).unwrap_or("");
            let Some(doc) = args.get("doc") else {
                return err_json("missing doc");
            };
            match col {
                "users" => {
                    let uid = doc
                        .get("_id")
                        .and_then(Json::as_str)
                        .map(String::from)
                        .unwrap_or_else(|| g.world.ids.next_id().to_string());
                    let username = doc
                        .get("username")
                        .and_then(Json::as_str)
                        .unwrap_or(&uid)
                        .to_string();
                    let cpu = doc.get("cpu").and_then(Json::as_f64).unwrap_or(20.0) as u32;
                    let now = g.world.policy.vclock.now_ms();
                    let mut u = UserState::new(uid.clone(), username, cpu, now);
                    u.active = doc.get("active").and_then(Json::as_f64).unwrap_or(10_000.0) as u32;
                    u.gcl = doc.get("gcl").and_then(Json::as_f64).unwrap_or(0.0);
                    u.cpu_available = doc.get("cpuAvailable").and_then(Json::as_f64).unwrap_or(10_000.0) as i64;
                    if let Some(p) = doc.get("password").and_then(Json::as_str) {
                        u.auth.password_hash = Some(p.to_string());
                        u.auth.password_algo = Some("pbkdf2-sha256".into());
                    }
                    if let Some(s) = doc.get("salt").and_then(Json::as_str) {
                        u.auth.password_salt = Some(s.to_string());
                    }
                    let out = user_to_json(&u).to_json_string();
                    g.world.users.insert(uid, u);
                    out
                }
                "rooms.objects" => {
                    let Val::Obj(mut obj) = Val::from_json(doc) else {
                        return err_json("doc must be object");
                    };
                    let Some(room) = obj.get("room").and_then(Val::as_str).map(String::from) else {
                        return err_json("missing room");
                    };
                    let id = obj
                        .get("_id")
                        .and_then(Val::as_str)
                        .map(String::from)
                        .unwrap_or_else(|| g.world.ids.next_id().to_string());
                    obj.set(atom!("_id"), Val::str(id.as_str()));
                    if let Some(u) = obj.get("user").and_then(Val::as_str) {
                        g.world.index.presence.entry(u.to_string()).or_default().insert(room.clone());
                    }
                    g.world.index.object_room.insert(id, room.clone());
                    let seq = g.world.ids.next_seq();
                    let mut docs = g
                        .world
                        .rooms
                        .get(&room)
                        .map(|s| s.objects.clone())
                        .unwrap_or_default();
                    let new_doc = Doc::new(seq, obj);
                    let out = new_doc.json().to_string();
                    docs.push(new_doc);
                    g.world.rooms.insert(room.clone(), Arc::new(RoomSnapshot::new(room, docs)));
                    g.world.rooms_dirty = true;
                    out
                }
                _ => err_json(format!("unsupported insert collection: {col}")),
            }
        }
        "db.update" => {
            let col = args.get("col").and_then(Json::as_str).unwrap_or("");
            let query = args.get("query").cloned().unwrap_or(Json::Obj(Vec::new()));
            let set_fields = args
                .get("update")
                .and_then(|u| u.get("$set"))
                .and_then(Json::as_obj);
            if col == "users" {
                if let Some(fields) = set_fields {
                    let mut updated = 0usize;
                    for u in g.world.users.values_mut() {
                        if json_matches_query(&user_to_json(u), &query) {
                            for (k, v) in fields {
                                match k.as_str() {
                                    "cpu" => if let Some(n) = v.as_f64() { u.cpu = n as u32; },
                                    "active" => if let Some(n) = v.as_f64() { u.active = n as u32; },
                                    "gcl" => if let Some(n) = v.as_f64() { u.gcl = n; },
                                    "cpuAvailable" => if let Some(n) = v.as_f64() { u.cpu_available = n as i64; },
                                    _ => {}
                                }
                            }
                            updated += 1;
                        }
                    }
                    return format!(r#"{{"modified":{updated}}}"#);
                }
            }
            r#"{"modified":0}"#.into()
        }
        "db.removeWhere" => {
            let col = args.get("col").and_then(Json::as_str).unwrap_or("");
            let query = args.get("query").cloned().unwrap_or(Json::Obj(Vec::new()));
            if col == "users" {
                let before = g.world.users.len();
                g.world.users.retain(|_, u| !json_matches_query(&user_to_json(u), &query));
                return format!(r#"{{"removed":{}}}"#, before - g.world.users.len());
            }
            r#"{"removed":0}"#.into()
        }
        other => err_json(format!("unknown CLI op: {other}")),
    }
}

fn handle_cli_http_conn(mut stream: TcpStream, cli_cfg: &CliConfig, state: &Arc<Mutex<AppState>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let Ok(mut read_stream) = stream.try_clone() else { return };
    let mut reader = BufReader::new(&mut read_stream);
    let Ok(Some(req)) = read_request(&mut reader) else {
        return;
    };
    let resp = handle_http_cli(cli_cfg, &req, |cmd| eval_cli_command(state, cmd));
    let _ = resp.write_to(&mut stream, false);
    let _ = stream.flush();
}

pub fn spawn_cli_tcp_server(cli_cfg: &CliConfig, state: Arc<Mutex<AppState>>) {
    let (cli_host, cli_port) = cli_cfg.bind_addr();
    let http_mode = cli_cfg.http_enabled;
    let cfg_clone = cli_cfg.clone();
    match TcpListener::bind((cli_host, cli_port)) {
        Ok(cli_listener) => {
            cli_listener.set_nonblocking(true).ok();
            let proto = if http_mode { "http" } else { "tcp" };
            println!("krebs CLI listening on {proto}://{cli_host}:{cli_port}");
            thread::Builder::new()
                .name("cli-accept".into())
                .spawn(move || {
                    while !util::sys::is_shutdown_requested() {
                        match cli_listener.accept() {
                            Ok((stream, _)) => {
                                let st = state.clone();
                                let cc = cfg_clone.clone();
                                thread::spawn(move || {
                                    if cc.http_enabled {
                                        handle_cli_http_conn(stream, &cc, &st);
                                    } else {
                                        let Ok(read_stream) = stream.try_clone() else { return };
                                        let mut reader = BufReader::new(read_stream);
                                        let mut writer = stream;
                                        let _ = writer.write_all(b"krebs-rs CLI\n");
                                        let mut line = String::new();
                                        while reader.read_line(&mut line).unwrap_or(0) > 0 {
                                            let resp = eval_cli_command(&st, &line);
                                            let _ = writeln!(writer, "{resp}");
                                            let _ = writer.flush();
                                            line.clear();
                                        }
                                    }
                                });
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(10));
                            }
                            Err(_) => break,
                        }
                    }
                })
                .expect("spawn cli-accept");
        }
        Err(e) => {
            eprintln!("warning: could not bind CLI {cli_host}:{cli_port}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use backend::broadcaster::Broadcaster;
    use backend::http::HttpRequest;
    use engine::policy::Policy;
    use engine::world::World;

    #[test]
    fn http_cli_handles_storage_db_users_count_and_rejects_origin() {
        let state = Arc::new(Mutex::new(AppState {
            world: World::new(Policy::default()),
            secret: b"test-secret".to_vec(),
            broadcaster: Broadcaster::new(),
            next_sub_id: 1,
            shards: vec!["shard0".into()],
            cli_cfg: CliConfig {
                http_enabled: true,
                container: true,
                port: 21026,
            },
            client_dir: None,
            world_original: None,
            pending_cmds: Vec::new(),
            tick_rate_ms: 0,
            paused: false,
            history: Default::default(),
        }));
        let cfg = state.lock().unwrap().cli_cfg.clone();

        let req = HttpRequest {
            method: "POST".into(),
            path: "/cli".into(),
            query: String::new(),
            headers: Vec::new(),
            body: b"storage.db.users.count({})".to_vec(),
        };
        let resp = handle_http_cli(&cfg, &req, |cmd| eval_cli_command(&state, cmd));
        assert_eq!(resp.status, 200);
        assert_eq!(String::from_utf8(resp.body).unwrap(), "0");

        let _ = dispatch_cli_op(&state, "db.insert", r#"{"col":"users","doc":{"username":"bot1","cpu":100}}"#);
        let resp2 = handle_http_cli(&cfg, &req, |cmd| eval_cli_command(&state, cmd));
        assert_eq!(String::from_utf8(resp2.body).unwrap(), "1");

        let csrf = HttpRequest {
            method: "POST".into(),
            path: "/cli".into(),
            query: String::new(),
            headers: vec![("Origin".into(), "https://evil.example".into())],
            body: b"storage.db.users.count({})".to_vec(),
        };
        assert_eq!(handle_http_cli(&cfg, &csrf, |cmd| eval_cli_command(&state, cmd)).status, 403);
    }
}
