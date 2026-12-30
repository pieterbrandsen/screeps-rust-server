//! The admin console: over HTTP (`POST /cli`, `GET /greeting`) or as lines over TCP. The commands
//! themselves are the official ones, in `runtime/js/cli`; this is what they ask of the server.

use crate::shared::Shared;
use crate::{lane_rules, AppState};
use backend::cli::{handle_http_cli, CliConfig};
use backend::http::read_request;
use engine::cron::cronjobs::run_now;
use engine::cron::{strongholds, Job};
use engine::processor::rules;
use engine::db::{self, Write};
use engine::doc::{Obj, Val};
use engine::world::Command;
use runtime::cli_js::CliHost;
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use util::json::{self, Json};
use util::jsstr::JsStr;

/// Runs one console command and gives back what it wrote.
pub fn eval_cli_command(state: &Arc<Shared>, cmd: &str) -> String {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return String::new();
    }
    #[cfg(feature = "v8-runtime")]
    return runtime::cli_js::run_console_command(cmd, &Console::new(state));
    #[cfg(not(feature = "v8-runtime"))]
    {
        let _ = state;
        "Error: this server was built without v8-runtime, so it has no console\n".into()
    }
}

/// The console's way to the server. Each call takes the lock for itself, or uses the one `hold` took.
#[cfg_attr(not(feature = "v8-runtime"), allow(dead_code))]
pub struct Console<'a> {
    state: &'a Arc<Shared>,
    held: RefCell<Option<MutexGuard<'a, AppState>>>,
}

#[cfg_attr(not(feature = "v8-runtime"), allow(dead_code))]
impl<'a> Console<'a> {
    pub fn new(state: &'a Arc<Shared>) -> Self {
        Self { state, held: RefCell::new(None) }
    }

    fn with<R>(&self, ask: impl FnOnce(&mut AppState) -> R) -> R {
        match self.held.borrow_mut().as_mut() {
            Some(state) => ask(state),
            None => ask(&mut self.state.lock().unwrap()),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn text(v: Option<&Json>) -> String {
    match v {
        Some(Json::Str(s)) => s.clone(),
        None | Some(Json::Null) => "null".into(),
        Some(other) => other.to_json_string(),
    }
}

/// What a value of the server's own is kept under in `World::custom_data`.
fn env_key(key: &str) -> String {
    format!("env:{key}")
}

/// Whether the world itself holds this value, and not only `custom_data`.
fn is_of_world(key: &str) -> bool {
    matches!(key, "gameTime" | "mainLoopPaused" | "tickRate" | "activeRooms" | "roomEventLog:")
        || ["memory:", "memorySegments:", "mapView:"].iter().any(|p| key.starts_with(p))
}

/// When a value that is kept for a while ends, in milliseconds of real time. It is saved with the value.
fn expiry_key(key: &str) -> String {
    format!("expiry:{key}")
}

fn ends_at(g: &AppState, key: &str) -> Option<u64> {
    g.world.custom_data.get(&expiry_key(key))?.as_f64().map(|ms| ms as u64)
}

fn env_get(g: &mut AppState, key: &str) -> Option<Json> {
    match key {
        "gameTime" => return Some(Json::Num(g.world.game_time() as f64)),
        "mainLoopPaused" => return Some(Json::Str(if g.paused { "1" } else { "0" }.into())),
        "tickRate" => return Some(Json::Num(g.tick_rate_ms as f64)),
        "activeRooms" => {
            let next = g.world.game_time() + 1;
            let names = g.world.rooms.values().filter(|r| r.due(next) <= next).map(|r| Json::Str(r.name.clone()));
            return Some(Json::Arr(names.collect()));
        }
        "roomEventLog:" => {
            let logs = g.world.rooms.values().filter_map(|r| Some((r.name.clone(), Json::Str(r.event_log.as_ref()?.to_string()))));
            return Some(Json::Obj(logs.collect()));
        }
        _ => {}
    }
    if let Some(user) = key.strip_prefix("memory:") {
        return g.world.users.get(user).map(|u| Json::Str(u.memory.to_utf8_lossy()));
    }
    if let Some(user) = key.strip_prefix("memorySegments:") {
        let mut segments: Vec<_> = g.world.users.get(user)?.segments.iter().collect();
        segments.sort_by_key(|(id, _)| **id);
        return Some(Json::Obj(segments.into_iter().map(|(id, s)| (id.to_string(), Json::Str(s.to_utf8_lossy()))).collect()));
    }
    if let Some(room) = key.strip_prefix("mapView:") {
        return g.world.rooms.get(room)?.map_view.as_ref().map(|v| Json::Str(v.to_string()));
    }
    if ends_at(g, key).is_some_and(|at| at < now_ms()) {
        g.world.custom_data.remove(&expiry_key(key));
        g.world.custom_data.remove(&env_key(key));
    }
    let val = g.world.custom_data.get(&env_key(key))?;
    json::parse(&val.to_json_string()).ok()
}

fn env_set(g: &mut AppState, key: &str, value: &Json) -> Result<(), String> {
    let number = || match value {
        Json::Num(n) => Some(*n),
        Json::Str(s) => s.trim().parse().ok(),
        _ => None,
    };
    match key {
        "gameTime" => {
            let time = number().filter(|n: &f64| *n >= 0.0).ok_or("the game time is a number")?;
            db::set_game_time(&mut g.world, time as u64);
            g.history.clear();
            return Ok(());
        }
        "mainLoopPaused" => {
            g.paused = !matches!(value, Json::Null | Json::Bool(false)) && number() != Some(0.0) && value.as_str() != Some("");
            if !g.paused {
                g.run_ticks = 0;
            }
            // Kept in the world, so that a paused server is still paused after a restart.
            let paused = Val::str(if g.paused { "1" } else { "0" });
            g.world.custom_data.insert(env_key(key), paused);
            return Ok(());
        }
        "tickRate" => {
            g.tick_rate_ms = number().filter(|n| *n >= 0.0).ok_or("the tick duration is a number")? as u64;
            g.world.custom_data.insert(env_key(key), Val::Num(g.tick_rate_ms as f64));
            return Ok(());
        }
        "activeRooms" => {
            for room in value.as_arr().into_iter().flatten().filter_map(Json::as_str) {
                db::wake_room(&mut g.world, room);
            }
            return Ok(());
        }
        _ => {}
    }
    if let Some(user) = key.strip_prefix("memory:") {
        if let Some(u) = g.world.users.get_mut(user) {
            u.set_memory(JsStr::from_utf8(&text(Some(value))));
        }
        return Ok(());
    }
    if let Some(user) = key.strip_prefix("memorySegments:") {
        if let Some(u) = g.world.users.get_mut(user) {
            for (id, segment) in value.as_obj().into_iter().flatten() {
                let id = id.parse().ok().filter(|id| *id < 100).ok_or_else(|| format!("{id} is no memory segment"))?;
                let segment = JsStr::from_utf8(&text(Some(segment)));
                if u.segments.get(&id) != Some(&segment) {
                    u.set_segment(id, segment);
                }
            }
        }
        return Ok(());
    }
    g.world.custom_data.insert(env_key(key), Val::from_json(value));
    Ok(())
}

fn env_del(g: &mut AppState, key: &str) -> bool {
    if is_of_world(key) {
        if let Some(u) = key.strip_prefix("memory:").and_then(|user| g.world.users.get_mut(user)) {
            u.set_memory(JsStr::from_utf8("{}"));
            return true;
        }
        if let Some(u) = key.strip_prefix("memorySegments:").and_then(|user| g.world.users.get_mut(user)) {
            let ids: Vec<u8> = u.segments.keys().copied().collect();
            ids.into_iter().for_each(|id| u.set_segment(id, JsStr::empty()));
            u.segments.clear();
            return true;
        }
        return false;
    }
    g.world.custom_data.remove(&expiry_key(key));
    g.world.custom_data.remove(&env_key(key)).is_some()
}

/// The bot scripts in `<data>/bots/<name>`.
fn bot_folders(data: Option<&PathBuf>) -> Vec<(String, PathBuf)> {
    let folders = data.and_then(|d| std::fs::read_dir(d.join("bots")).ok()).into_iter().flatten().flatten();
    let mut found: Vec<_> =
        folders.filter(|e| e.path().is_dir()).filter_map(|e| Some((e.file_name().to_str()?.to_string(), e.path()))).collect();
    found.sort();
    found
}

fn load_bot(data: Option<&PathBuf>, name: &str) -> Result<Json, String> {
    let found = bot_folders(data).into_iter().find(|(n, _)| n == name);
    let (_, dir) = found.ok_or_else(|| format!("Bot AI with the name \"{name}\" doesn't exist"))?;
    let main = dir.join("main.js");
    if !main.exists() {
        return Err(format!("ENOENT: no such file or directory, stat '{}'", main.display()));
    }
    let mut files: Vec<_> = std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).collect();
    files.sort();
    let mut modules = Vec::new();
    for file in files {
        if file.extension().and_then(|e| e.to_str()) == Some("js") {
            let name = file.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
            modules.push((name, Json::Str(std::fs::read_to_string(&file).map_err(|e| e.to_string())?)));
        }
    }
    Ok(Json::Obj(modules))
}

/// A random UUID, as long-lived tokens look.
fn new_uuid() -> Result<String, String> {
    let mut b = [0u8; 16];
    util::sys::os_random_bytes(&mut b).map_err(|e| e.to_string())?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]))
}

fn set_room_open(g: &mut AppState, room: &str, is_open: bool, time: Option<f64>) -> Result<Json, String> {
    if g.world.meta.index_of(room).is_none() {
        return Ok(Json::Obj(Vec::new()));
    }
    let all = json::parse(&db::docs(&mut g.world, "rooms")).map_err(|e| e.to_string())?;
    let doc = all.as_arr().into_iter().flatten().find(|d| d.get("_id").and_then(Json::as_str) == Some(room));
    let Some(Val::Obj(mut doc)) = doc.map(Val::from_json) else { return Ok(Json::Obj(Vec::new())) };
    doc.set(engine::atom!("status"), Val::str(if is_open { "normal" } else { "out of borders" }));
    doc.remove("openTime");
    if let Some(time) = time {
        doc.set(engine::atom!("openTime"), Val::Num(time));
    }
    db::put_room_doc(&mut g.world, room, &doc)?;
    Ok(Json::Obj(vec![("modified".into(), Json::Num(1.0))]))
}

/// Starts over with the world the server began with.
fn reset_all_data(g: &mut AppState) -> Result<(), String> {
    let mut world = match &g.world_original {
        Some(path) => engine::loki::import_db_json(std::path::Path::new(path))?,
        None => return Err("this server has no world.original to go back to".into()),
    };
    world.policy.disabled_cronjobs = g.world.policy.disabled_cronjobs.clone();
    g.world = world;
    (g.paused, g.run_ticks) = (false, 0);
    g.history.clear();
    lane_rules::at_start(&g.rules, &mut g.world, true);
    Ok(())
}

fn env_op(g: &mut AppState, op: &str, args: &str) -> Result<Option<String>, String> {
    let args = json::parse(args).map_err(|e| e.to_string())?;
    let arg = |i: usize| args.as_arr().and_then(|a| a.get(i)).cloned().unwrap_or(Json::Null);
    let key = text(Some(&arg(0)));
    let list_of = |v: Json| match v {
        Json::Arr(items) => items,
        Json::Null => Vec::new(),
        one => vec![one],
    };
    let answer = match op {
        "get" | "smembers" => env_get(g, &key),
        "mget" => Some(Json::Arr(list_of(arg(0)).iter().map(|k| env_get(g, &text(Some(k))).unwrap_or(Json::Null)).collect())),
        "set" => {
            env_set(g, &key, &arg(1))?;
            g.world.custom_data.remove(&expiry_key(&key));
            Some(arg(1))
        }
        "setex" | "expire" => {
            if op == "setex" {
                env_set(g, &key, &arg(2))?;
            }
            if g.world.custom_data.contains_key(&env_key(&key)) {
                let ms = arg(1).as_f64().unwrap_or(0.0).max(0.0) * 1000.0;
                g.world.custom_data.insert(expiry_key(&key), Val::Num(now_ms() as f64 + ms));
            }
            None
        }
        "ttl" => Some(Json::Num(match ends_at(g, &key) {
            Some(at) if at >= now_ms() => (at - now_ms()) as f64 / 1000.0,
            _ => -1.0,
        })),
        "del" => Some(Json::Num(env_del(g, &key) as u8 as f64)),
        "hget" => env_get(g, &key).and_then(|h| h.get(&text(Some(&arg(1)))).cloned()),
        "hmget" => {
            let h = env_get(g, &key).unwrap_or(Json::Null);
            Some(Json::Arr(list_of(arg(1)).iter().map(|f| h.get(&text(Some(f))).cloned().unwrap_or(Json::Null)).collect()))
        }
        "hset" | "hmset" => {
            let new = if op == "hset" { vec![(text(Some(&arg(1))), arg(2))] } else { arg(1).as_obj().unwrap_or_default().to_vec() };
            let mut h = match env_get(g, &key) {
                Some(h @ Json::Obj(_)) => h,
                _ => Json::Obj(Vec::new()),
            };
            new.into_iter().for_each(|(field, val)| h.set(field, val));
            env_set(g, &key, &h)?;
            Some(if op == "hset" { arg(2) } else { h })
        }
        "sadd" => {
            let mut all = env_get(g, &key).map(list_of).unwrap_or_default();
            for item in list_of(arg(1)) {
                if !all.contains(&item) {
                    all.push(item);
                }
            }
            let all = Json::Arr(all);
            env_set(g, &key, &all)?;
            Some(all)
        }
        _ => return Err(format!("env.{op} is not a function")),
    };
    Ok(answer.map(|a| a.to_json_string()))
}

fn server_call(g: &mut AppState, name: &str, args: &str) -> Result<String, String> {
    let args = json::parse(args).map_err(|e| e.to_string())?;
    let arg = |i: usize| args.as_arr().and_then(|a| a.get(i));
    let first = text(arg(0));
    let answer = match name {
        "bots" => {
            let all = bot_folders(g.data_dir.as_ref()).into_iter();
            Json::Obj(all.map(|(name, path)| (name, Json::Str(path.display().to_string()))).collect())
        }
        "respawnUser" => {
            db::respawn(&mut g.world, &first);
            Json::Null
        }
        "openRoom" => set_room_open(g, &first, true, arg(1).and_then(Json::as_f64))?,
        "closeRoom" => set_room_open(g, &first, false, None)?,
        // The pictures of rooms are drawn from the terrain when somebody asks for them.
        "updateRoomImageAssets" | "removeRoomImage" | "updateTerrainData" => Json::Null,
        "resetAllData" => {
            reset_all_data(g)?;
            Json::Null
        }
        "publish" => {
            if first == "serverMessage" {
                g.broadcaster.send_all("server-message", &Json::Str(text(arg(1))).to_json_string());
            }
            Json::Null
        }
        "runTicks" => {
            let n = arg(0).and_then(Json::as_f64).filter(|n| n.is_finite() && *n > 0.0).unwrap_or(0.0);
            g.run_ticks += n as u64;
            Json::Null
        }
        "save" => {
            g.pending_cmds.push(Command::Save);
            Json::Null
        }
        "resetUserRuntime" => {
            let user = g.world.users.values().find(|u| u.username.eq_ignore_ascii_case(&first));
            let id = user.map(|u| u.id.clone()).ok_or_else(|| format!("User {first} not found"))?;
            g.pending_cmds.push(Command::ResetUserRuntime(id));
            Json::Null
        }
        "cronjobs" => Json::Arr(engine::cron::cronjobs::ALL_CRONJOBS.iter().map(|j| Json::Str(j.to_string())).collect()),
        "runCronjob" => {
            engine::cron::cronjobs::run_by_name(&mut g.world, &first);
            Json::Null
        }
        "strongholdTemplates" => {
            let about = |name: &str| {
                let level = rules::stronghold(name).map_or(0, |plan| plan.level);
                Json::Obj(vec![("description".into(), Json::Str(format!("Level {level} bunker-style Stronghold")))])
            };
            Json::Obj(rules::stronghold_names().into_iter().map(|name| (name.to_string(), about(name))).collect())
        }
        "spawnStronghold" => {
            let opt = |key: &str| arg(1).and_then(|o| o.get(key));
            let number = |key: &str| opt(key).and_then(Json::as_f64);
            let user = opt("user").filter(|id| !matches!(id, Json::Null)).map(|id| text(Some(id))).filter(|id| !id.is_empty());
            if user.as_ref().is_some_and(|id| !g.world.users.contains_key(id.as_str()) && id != engine::processor::scope::INVADER) {
                return Err(format!("User {} not found", user.unwrap_or_default()));
            }
            if ["x", "y"].iter().any(|key| opt(key).is_some_and(|v| v.as_f64().is_none())) {
                return Err("x and y must be numbers".into());
            }
            let wanted = strongholds::Wanted {
                template: opt("templateName").and_then(Json::as_str),
                x: number("x").map(|x| x as i32),
                y: number("y").map(|y| y as i32),
                user: user.as_deref(),
                deploy_in: number("deployTime").unwrap_or(1.0).max(1.0) as u64,
            };
            let place = |job: &mut Job| strongholds::place(job, &first, &wanted);
            run_now(&mut g.world, "spawnStronghold", place).0?;
            Json::Str("OK".into())
        }
        "expandStronghold" => {
            let room = g.world.index.object_room.get(&first).cloned().ok_or("There is no NPC Stronghold in this room")?;
            Json::Bool(run_now(&mut g.world, "expandStronghold", |job| strongholds::expand_now(job, &room)).0)
        }
        "ucs.randomToken" => Json::Str(new_uuid()?),
        "ucs.whitelist" => Json::Arr(lane_rules::whitelist(&g.rules, &g.world).into_iter().map(Json::Str).collect()),
        "ucs.whitelistAdd" => {
            lane_rules::whitelist_add(&mut g.world, &first);
            Json::Null
        }
        "ucs.whitelistRemove" => {
            lane_rules::whitelist_remove(&mut g.rules, &mut g.world, &first);
            Json::Null
        }
        other => return Err(format!("{other} is not available on this server yet")),
    };
    Ok(answer.to_json_string())
}

impl CliHost for Console<'_> {
    fn docs(&self, collection: &str) -> Option<String> {
        Some(self.with(|g| db::docs(&mut g.world, collection)))
    }

    fn write(&self, collection: &str, writes: &str) -> Result<String, String> {
        let parsed = json::parse(writes).map_err(|e| e.to_string())?;
        let mut list = Vec::new();
        for w in parsed.as_arr().into_iter().flatten() {
            let doc = || match w.get("doc").map(Val::from_json) {
                Some(Val::Obj(o)) => Ok(o),
                _ => Err("Document needs to be an object".to_string()),
            };
            let id = || text(w.get("id"));
            list.push(match w.get("op").and_then(Json::as_str) {
                Some("insert") => Write::Insert(doc()?),
                Some("replace") => Write::Replace(id(), doc()?),
                _ => Write::Remove(id()),
            });
        }
        let inserted = self.with(|g| db::write(&mut g.world, collection, list))?;
        Ok(format!("[{}]", inserted.iter().map(Obj::to_json_string).collect::<Vec<_>>().join(",")))
    }

    fn hold(&self) {
        let guard = self.state.lock().unwrap();
        *self.held.borrow_mut() = Some(guard);
    }

    fn release(&self) {
        *self.held.borrow_mut() = None;
    }

    fn env(&self, op: &str, args: &str) -> Result<Option<String>, String> {
        self.with(|g| env_op(g, op, args))
    }

    fn call(&self, name: &str, args: &str) -> Result<String, String> {
        if name == "loadBot" {
            // Reading files must not stop the game.
            let args = json::parse(args).map_err(|e| e.to_string())?;
            let data = self.with(|g| g.data_dir.clone());
            return Ok(load_bot(data.as_ref(), &text(args.as_arr().and_then(|a| a.first())))?.to_json_string());
        }
        self.with(|g| server_call(g, name, args))
    }
}

fn handle_cli_http_conn(mut stream: TcpStream, cli_cfg: &CliConfig, state: &Arc<Shared>) {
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

fn handle_cli_lines(stream: TcpStream, state: &Arc<Shared>) {
    let Ok(read_stream) = stream.try_clone() else { return };
    let mut reader = BufReader::new(read_stream);
    let mut writer = stream;
    let _ = writer.write_all(b"krebs-rs CLI\n");
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        let answer = eval_cli_command(state, &line);
        if writer.write_all(answer.as_bytes()).and_then(|()| writer.flush()).is_err() {
            return;
        }
        line.clear();
    }
}

pub fn spawn_cli_tcp_server(cli_cfg: &CliConfig, state: Arc<Shared>) {
    let (cli_host, cli_port) = cli_cfg.bind_addr();
    let cfg = cli_cfg.clone();
    let listener = match TcpListener::bind((cli_host, cli_port)) {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("warning: could not bind CLI {cli_host}:{cli_port}: {e}");
            return;
        }
    };
    listener.set_nonblocking(true).ok();
    let proto = if cfg.http_enabled { "http" } else { "tcp" };
    println!("krebs CLI listening on {proto}://{cli_host}:{cli_port}");
    thread::Builder::new()
        .name("cli-accept".into())
        .spawn(move || {
            while !util::sys::is_shutdown_requested() {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let (state, cfg) = (state.clone(), cfg.clone());
                        // The accepted stream takes over the listener's way of waiting on some systems.
                        stream.set_nonblocking(false).ok();
                        thread::spawn(move || {
                            if cfg.http_enabled {
                                handle_cli_http_conn(stream, &cfg, &state);
                            } else {
                                handle_cli_lines(stream, &state);
                            }
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(10)),
                    Err(_) => break,
                }
            }
        })
        .expect("spawn cli-accept");
}
