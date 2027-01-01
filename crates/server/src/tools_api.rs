//! What the tools around our lanes and the browser client ask for beside the player's own routes: Memory,
//! whole rooms, players by name, and the client's own files.

use crate::AppState;
use backend::http::HttpResponse;
use backend::routes::query_param;
use engine::db;
use engine::doc::{Obj, Val};
use engine::world::World;
use runtime::native_host::NATIVE_MODE;
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use util::json::{self, Json};
use util::jsstr::JsStr;

type Answer = Result<HttpResponse, (u16, &'static str)>;

const SEGMENT_LIMIT: usize = 100 * 1024;
const MEMORY_WRITE_LIMIT: usize = 1024 * 1024;

pub fn ok(body: Json) -> HttpResponse {
    let mut all = vec![("ok".to_string(), Json::Num(1.0))];
    all.extend(body.as_obj().unwrap_or_default().iter().cloned());
    HttpResponse::json(200, Json::Obj(all).to_json_string())
}

pub fn object(fields: Vec<(&str, Json)>) -> Json {
    Json::Obj(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

/// A text from the query, with `%20` and `+` read as they are meant.
pub fn query_text(query: &str, key: &str) -> Option<String> {
    let raw = query_param(query, key)?.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let hex = raw.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (raw[i], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 2;
            }
            (b'+', _) => out.push(b' '),
            (byte, _) => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// `Memory.a.b` for `a.b`. An error where JavaScript would throw, and nothing for `undefined`.
pub fn walk<'a>(memory: &'a Json, path: &str) -> Result<Option<&'a Json>, ()> {
    let mut at = Some(memory);
    for part in path.split('.') {
        at = match at {
            None | Some(Json::Null) => return Err(()),
            Some(Json::Arr(items)) => part.parse::<usize>().ok().and_then(|i| items.get(i)),
            Some(other) => other.get(part),
        };
    }
    Ok(at)
}

/// The text of a player's Memory comes in, so that the server's lock is free while it is read and packed.
pub fn read_memory(memory: &str, path: Option<String>) -> HttpResponse {
    let parsed = json::parse(if memory.is_empty() { "{}" } else { memory }).map_err(|_| ());
    let found = parsed.as_ref().map_err(|()| ()).and_then(|m| match path.filter(|p| !p.is_empty()) {
        Some(path) => walk(m, &path),
        None => Ok(Some(m)),
    });
    let data = match found {
        Ok(None) => return ok(Json::Null),
        Ok(Some(part)) => {
            let packed = util::deflate::gzip_compress(part.to_json_string().as_bytes());
            format!("gz:{}", util::base64::encode(&packed))
        }
        Err(()) => "Incorrect memory path".to_string(),
    };
    ok(object(vec![("data", Json::Str(data))]))
}

fn queue(world: &mut World, user: &str, expression: &str, hidden: bool) -> Answer {
    let mut doc = Obj::new();
    doc.set(engine::atom!("user"), Val::str(user));
    doc.set(engine::atom!("expression"), Val::str(expression));
    doc.set(engine::atom!("hidden"), Val::Bool(hidden));
    db::queue_console(world, &doc).map_err(|_| (400, "too many console commands are waiting"))?;
    Ok(ok(Json::Null))
}

/// `POST /api/user/console`
pub fn console(body: Option<&Json>, world: &mut World, user: &str) -> Answer {
    let expression = body.and_then(|b| b.get("expression")).and_then(Json::as_str).ok_or((400, "invalid params"))?;
    queue(world, user, expression, body.and_then(|b| b.get("hidden")) == Some(&Json::Bool(true)))
}

/// Does to saved Memory what `Memory.a.b = value` does for `a.b`, or `delete` without a value. False where JavaScript would throw.
fn change(memory: &mut Json, path: &str, value: Option<Json>) -> bool {
    let (holder, last) = path.rsplit_once('.').unwrap_or(("", path));
    let mut at = memory;
    for part in holder.split('.').filter(|_| !holder.is_empty()) {
        let next = match at {
            Json::Arr(items) => part.parse::<usize>().ok().and_then(|i| items.get_mut(i)),
            other => other.get_mut(part),
        };
        let Some(next) = next else { return false };
        at = next;
    }
    match (at, value) {
        (Json::Obj(fields), None) => fields.retain(|(key, _)| key != last),
        (Json::Obj(fields), Some(value)) => match fields.iter_mut().find(|(key, _)| key == last) {
            Some((_, old)) => *old = value,
            None => fields.push((last.to_string(), value)),
        },
        (Json::Arr(items), value) => match last.parse::<usize>() {
            Ok(i) if i < items.len() => items[i] = value.unwrap_or(Json::Null),
            Ok(i) if i == items.len() => items.extend(value),
            _ => return false,
        },
        _ => return false,
    }
    true
}

/// A Rust bot runs no JavaScript, so for its player the server changes what is saved, and the bot is told.
fn write_saved_memory(body: Option<&Json>, world: &mut World, user: &str) -> Answer {
    let user = world.users.get_mut(user).ok_or((400, "invalid params"))?;
    let value = body.and_then(|b| b.get("value")).cloned();
    let memory = match body.and_then(|b| b.get("path")).and_then(Json::as_str).filter(|p| !p.is_empty()) {
        Some(path) => {
            let text = user.memory.to_utf8_lossy();
            let mut memory = json::parse(if text.is_empty() { "{}" } else { &text }).map_err(|_| (400, "this bot's memory is not JSON"))?;
            if !change(&mut memory, path, value) {
                return Err((400, "Incorrect memory path"));
            }
            memory
        }
        None => value.filter(|v| v.as_obj().is_some()).unwrap_or(Json::Obj(Vec::new())),
    };
    user.set_memory(JsStr::from_utf8(&memory.to_json_string()));
    Ok(ok(Json::Null))
}

/// `POST /api/user/memory`: the bot's next tick changes its own Memory, as on the official server.
pub fn write_memory(body: Option<&Json>, world: &mut World, user: &str) -> Answer {
    let value = body.and_then(|b| b.get("value")).map(Json::to_json_string);
    if value.as_ref().is_some_and(|v| v.len() > MEMORY_WRITE_LIMIT) {
        return Err((400, "memory size is too large"));
    }
    if world.users.get(user).is_some_and(|u| u.runner_mode.starts_with(NATIVE_MODE)) {
        return write_saved_memory(body, world, user);
    }
    let expression = match body.and_then(|b| b.get("path")).and_then(Json::as_str).filter(|p| !p.is_empty()) {
        Some(path) => {
            let place: String = path
                .split('.')
                .map(|part| format!("['{}']", part.replace('\\', "\\\\").replace('\'', "\\'")))
                .collect();
            match value {
                Some(value) => format!("Memory{place}= {value}"),
                None => format!("delete Memory{place}"),
            }
        }
        None => {
            format!("for(var i in Memory) {{ delete Memory[i]; }} _.extend(Memory,{});", value.as_deref().unwrap_or("undefined"))
        }
    };
    queue(world, user, &expression, true)
}

fn segment_id(v: Option<&Json>) -> Result<u8, (u16, &'static str)> {
    let id = match v {
        Some(Json::Num(n)) if n.fract() == 0.0 && (0.0..100.0).contains(n) => Some(*n as u8),
        Some(Json::Str(s)) => s.parse().ok().filter(|id| *id < 100),
        _ => None,
    };
    id.ok_or((400, "invalid segment ID"))
}

/// `GET /api/user/memory-segment`
pub fn read_segment(query: &str, world: &World, user: &str) -> Answer {
    let id = segment_id(query_text(query, "segment").map(Json::Str).as_ref())?;
    Ok(match world.users[user].segments.get(&id) {
        Some(text) => ok(object(vec![("data", Json::Str(text.to_utf8_lossy()))])),
        None => ok(Json::Null),
    })
}

/// `POST /api/user/memory-segment`
pub fn write_segment(body: Option<&Json>, world: &mut World, user: &str) -> Answer {
    let id = segment_id(body.and_then(|b| b.get("segment")))?;
    let text = body.and_then(|b| b.get("data")).and_then(Json::as_str).unwrap_or("");
    if text.encode_utf16().count() > SEGMENT_LIMIT {
        return Err((400, "length limit exceeded"));
    }
    if let Some(u) = world.users.get_mut(user) {
        u.set_segment(id, JsStr::from_utf8(text));
    }
    Ok(ok(Json::Null))
}

/// `POST /api/user/respawn`
pub fn respawn(world: &mut World, user: &str) -> Answer {
    db::respawn(world, user);
    Ok(ok(Json::Null))
}

fn brief(world: &World, id: &str) -> Option<(String, Json)> {
    let (name, badge) = match (world.users.get(id), id) {
        (Some(u), _) => (u.username.as_str(), u.badge.as_ref()),
        (None, "2") => ("Invader", None),
        (None, "3") => ("Source Keeper", None),
        _ => return None,
    };
    let mut fields = vec![("_id", Json::Str(id.into())), ("username", Json::Str(name.into()))];
    if let Some(badge) = badge.and_then(|b| json::parse(&b.to_json_string()).ok()) {
        fields.push(("badge", badge));
    }
    Some((id.to_string(), object(fields)))
}

pub fn briefs(world: &World, ids: &BTreeSet<String>) -> Json {
    Json::Obj(ids.iter().filter_map(|id| brief(world, id)).collect())
}

/// `GET /api/game/room-objects`: every object of a room as it is stored, and the players in it.
pub fn room_objects(query: &str, world: &mut World) -> HttpResponse {
    world.flush_all_hot_rooms();
    let room = query_text(query, "room").unwrap_or_default();
    let mut ids: BTreeSet<String> = ["2", "3"].map(String::from).into();
    let mut body = String::from(r#"{"objects":["#);
    for (i, d) in world.rooms.get(&room).into_iter().flat_map(|r| &r.objects).enumerate() {
        body.push_str(if i > 0 { "," } else { "" });
        body.push_str(d.json());
        ids.extend(d.get("user").and_then(Val::as_str).map(String::from));
    }
    body.push_str(r#"],"users":"#);
    body.push_str(&briefs(world, &ids).to_json_string());
    body.push('}');
    HttpResponse::json(200, body)
}

/// `GET /api/user/find`
pub fn find_user(query: &str, world: &World) -> Answer {
    let name = query_text(query, "username");
    let id = query_text(query, "id");
    let is_asked = |u: &&engine::world::UserState| match (&id, &name) {
        (Some(id), _) => u.id == *id,
        (None, Some(name)) => u.username.eq_ignore_ascii_case(name),
        _ => false,
    };
    let u = world.users.values().find(is_asked).ok_or((200, "user not found"))?;
    let (_, Json::Obj(mut fields)) = brief(world, &u.id).ok_or((200, "user not found"))? else {
        return Err((200, "user not found"));
    };
    fields.push(("gcl".into(), Json::Num(u.gcl)));
    fields.push(("power".into(), Json::Num(u.power)));
    let steam = db::extra(world, "users", &u.id, "steam").and_then(Val::as_obj);
    let is_hidden = steam.and_then(|s| s.get("steamProfileLinkHidden")).and_then(Val::as_bool) == Some(true);
    if let Some(steam) = u.auth.steam_id.as_ref().filter(|_| !is_hidden) {
        fields.push(("steam".into(), object(vec![("id", Json::Str(steam.clone()))])));
    }
    Ok(ok(object(vec![("user", Json::Obj(fields))])))
}

/// `POST /api/game/map-stats`
pub fn map_stats(body: Option<&Json>, world: &World) -> Answer {
    let rooms = body.and_then(|b| b.get("rooms")).and_then(Json::as_arr).ok_or((400, "invalid params"))?;
    let stat = body.and_then(|b| b.get("statName")).and_then(Json::as_str).unwrap_or("");
    if !stat.ends_with(|c: char| c.is_ascii_digit()) {
        return Err((400, "invalid params"));
    }
    let value = |v: Option<&Val>| v.and_then(|v| json::parse(&v.to_json_string()).ok());
    let mut users = BTreeSet::new();
    let mut stats = Vec::new();
    for name in rooms.iter().filter_map(Json::as_str) {
        let Some(i) = world.meta.index_of(name) else { continue };
        let is_open = world.meta.statuses[i] == engine::world::RoomStatus::Normal;
        let mut of_room = object(vec![("status", Json::Str(if is_open { "normal" } else { "out of borders" }.into()))]);
        for (key, times) in [("novice", &world.meta.novice), ("respawnArea", &world.meta.respawn_area), ("openTime", &world.meta.open_times)] {
            if let Some(time) = times[i] {
                of_room.set(key, Json::Num(time as f64));
            }
        }
        for d in world.rooms.get(name).into_iter().flat_map(|r| &r.objects) {
            let user = d.get("user").and_then(Val::as_str);
            let own = |user: &str, level: Option<&Val>| {
                object(vec![("user", Json::Str(user.into())), ("level", value(level).unwrap_or(Json::Num(0.0)))])
            };
            match d.get("type").and_then(Val::as_str) {
                Some("controller") => {
                    if let Some(user) = user {
                        of_room.set("own", own(user, d.get("level")));
                        users.insert(user.to_string());
                    }
                    let reserver = d.get("reservation").and_then(Val::as_obj).and_then(|r| r.get("user")).and_then(Val::as_str);
                    if let Some(user) = reserver {
                        of_room.set("own", own(user, None));
                        users.insert(user.to_string());
                    }
                    if let Some(sign) = d.get("sign").filter(|s| s.as_obj().is_some()) {
                        of_room.set("sign", value(Some(sign)).unwrap_or(Json::Null));
                        users.extend(sign.as_obj().and_then(|s| s.get("user")).and_then(Val::as_str).map(String::from));
                    }
                    if d.get("safeMode").and_then(Val::as_f64).is_some_and(|t| t > world.game_time() as f64) {
                        of_room.set("safeMode", Json::Bool(true));
                    }
                }
                Some("invaderCore") if d.get("level").and_then(Val::as_f64).is_some_and(|l| l > 0.0) => {
                    if let Some(user) = user {
                        of_room.set("own", own(user, d.get("level")));
                        users.insert(user.to_string());
                    }
                }
                Some("mineral") => {
                    let kind = value(d.get("mineralType")).unwrap_or(Json::Null);
                    let density = value(d.get("density")).unwrap_or(Json::Null);
                    of_room.set("minerals0", object(vec![("type", kind), ("density", density)]));
                }
                _ => {}
            }
        }
        stats.push((name.to_string(), of_room));
    }
    Ok(ok(object(vec![
        ("gameTime", Json::Num(world.game_time() as f64)),
        ("stats", Json::Obj(stats)),
        ("statsMax", Json::Obj(Vec::new())),
        ("users", briefs(world, &users)),
    ])))
}

/// `GET /api/version`
pub fn version(state: &AppState) -> Json {
    let players = state.world.users.values().filter(|u| u.active > 0 && u.cpu > 0 && u.has_bot()).count();
    let empty = || Json::Obj(Vec::new());
    object(vec![
        ("ok", Json::Num(1.0)),
        ("protocol", Json::Num(14.0)),
        ("useNativeAuth", Json::Bool(false)),
        ("users", Json::Num(players as f64)),
        (
            "serverData",
            object(vec![
                ("welcomeText", Json::Str("krebs-rs".into())),
                ("customObjectTypes", empty()),
                ("historyChunkSize", Json::Num(state.history_chunk_size as f64)),
                // How many ticks back a client may ask for: older history is gone.
                ("historyKeepTicks", Json::Num(state.history.config.keep_ticks as f64)),
                ("renderer", object(vec![("resources", empty()), ("metadata", empty())])),
                ("socketUpdateThrottle", Json::Num(200.0)),
                ("features", Json::Arr(vec![object(vec![("name", Json::Str("auth".into())), ("version", Json::Num(1.0))])])),
                ("shards", Json::Arr(state.shards.iter().cloned().map(Json::Str).collect())),
            ]),
        ),
    ])
}

// ---------------------------------------------------------------------------
// The browser client
// ---------------------------------------------------------------------------

/// The page our recordings are made from: the client on one room.
const BROADCAST: &str = include_str!("broadcast.html");

/// Where the client's files are, and the rules its page is sent with.
#[derive(Clone, Debug, Default)]
pub struct ClientFiles {
    pub dir: Option<PathBuf>,
    pub policy: Option<String>,
}

fn content_type(file: &Path) -> &'static str {
    match file.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn file_under(dir: &Path, rel: &str) -> Option<PathBuf> {
    let rel = Path::new(rel.trim_start_matches('/'));
    let is_inside = !rel.as_os_str().is_empty() && rel.components().all(|c| matches!(c, Component::Normal(_)));
    is_inside.then(|| dir.join(rel)).filter(|f| f.is_file())
}

/// The client learns from its page that a server hands it out, and which one.
fn with_bootstrap(html: &str, version: &Json) -> String {
    let safe = |v: &Json| v.to_json_string().replace('<', "\\u003c");
    let embedded = object(vec![
        ("kind", Json::Str("screeps-mod".into())),
        ("packageName", Json::Str("screepsmod-client-new".into())),
        ("version", Json::Str("0.2.33".into())),
    ]);
    let script = format!(
        "<script>window.__SCREEPS_CLIENT_EMBEDDED__={};window.__SCREEPS_BOOTSTRAP__={}</script>",
        safe(&embedded),
        safe(version)
    );
    match html.find("</head>") {
        Some(i) => format!("{}{script}{}", &html[..i], &html[i..]),
        None => format!("{script}{html}"),
    }
}

/// `GET /`, `/client/*` and `/broadcast`, or nothing for another path. The client finds its own way
/// among its pages, so a path that is no file gets its first page.
pub fn client(files: &ClientFiles, path: &str, version: &Json) -> Option<HttpResponse> {
    let with = |mut resp: HttpResponse, key: &str, val: &str| {
        resp.headers.push((key.to_string(), val.to_string()));
        resp
    };
    if path == "/broadcast" {
        return Some(HttpResponse::text(200, "text/html; charset=utf-8", BROADCAST));
    }
    let dir = files.dir.as_deref()?;
    if path == "/" {
        return Some(with(HttpResponse::text(302, "text/plain; charset=utf-8", "/client/"), "Location", "/client/"));
    }
    let rel = path.strip_prefix("/client").filter(|r| r.is_empty() || r.starts_with('/'))?;
    if rel != "/index.html" {
        if let Some((file, data)) = file_under(dir, rel).and_then(|f| Some((f.clone(), std::fs::read(f).ok()?))) {
            let cache = if rel.starts_with("/_client/") { "public, max-age=31536000, immutable" } else { "no-cache" };
            return Some(with(HttpResponse::text(200, content_type(&file), data), "Cache-Control", cache));
        }
    }
    let Ok(html) = std::fs::read_to_string(dir.join("index.html")) else {
        return Some(HttpResponse::text(404, "text/plain; charset=utf-8", "The browser client is not installed on this server."));
    };
    let page = HttpResponse::text(200, "text/html; charset=utf-8", with_bootstrap(&html, version));
    let page = with(page, "Cache-Control", "no-cache");
    Some(match &files.policy {
        Some(policy) => with(page, "Content-Security-Policy", policy),
        None => page,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_memory_path_answers_as_javascript_would() {
        let memory = json::parse(r#"{"a":{"b":[1,{"c":2}]},"n":null}"#).unwrap();
        assert_eq!(walk(&memory, "a.b.1.c"), Ok(Some(&Json::Num(2.0))));
        assert_eq!(walk(&memory, "a.x"), Ok(None));
        assert_eq!(walk(&memory, "a.x.y"), Err(()));
        assert_eq!(walk(&memory, "n.y"), Err(()));
        let answer = |path: &str| String::from_utf8(read_memory(r#"{"a":1}"#, Some(path.into())).body).unwrap();
        assert_eq!(answer("nothing"), r#"{"ok":1}"#);
        assert!(answer("a").contains("gz:"));
        assert!(answer("b.c").contains("Incorrect memory path"));
    }

    #[test]
    fn memory_of_a_rust_bot_is_changed_where_it_is_saved() {
        let mut world = World::new(Default::default());
        let mut user = engine::world::UserState::new("u".into(), "u".into(), 20, 0);
        (user.runner_mode, user.memory) = ("native:starter".into(), r#"{"a":{"b":[1,2]},"c":3}"#.into());
        world.users.insert("u".into(), user);
        let mut write = |body: &str| {
            let is_done = write_memory(Some(&json::parse(body).unwrap()), &mut world, "u").is_ok();
            (is_done, world.users["u"].memory.to_utf8_lossy())
        };
        let same = |text: &str| (false, text.to_string());
        let done = |text: &str| (true, text.to_string());
        assert_eq!(write(r#"{"path":"a.b.1","value":{"x":5}}"#), done(r#"{"a":{"b":[1,{"x":5}]},"c":3}"#));
        assert_eq!(write(r#"{"path":"c"}"#), done(r#"{"a":{"b":[1,{"x":5}]}}"#));
        assert_eq!(write(r#"{"path":"new","value":"d"}"#), done(r#"{"a":{"b":[1,{"x":5}]},"new":"d"}"#));
        assert_eq!(write(r#"{"path":"no.way","value":1}"#), same(r#"{"a":{"b":[1,{"x":5}]},"new":"d"}"#));
        assert_eq!(write(r#"{"path":"new.way","value":1}"#), same(r#"{"a":{"b":[1,{"x":5}]},"new":"d"}"#));
        assert_eq!(write(r#"{"path":"","value":{"all":1}}"#), done(r#"{"all":1}"#));
        assert!(world.users["u"].outside_memory.is_memory_new && world.users["u"].console_commands.is_empty());
    }

    #[test]
    fn the_version_says_how_long_history_is_kept() {
        let (state, _) = crate::player_api::tests::server();
        let config = modlist::builtins::HistoryConfig { chunk_size: 100, keep_ticks: 50_000 };
        let mut g = state.lock().unwrap();
        g.history = std::sync::Arc::new(modlist::builtins::HistoryStore::new(config));
        let answer = version(&g);
        assert_eq!(answer.get("serverData").and_then(|d| d.get("historyKeepTicks")), Some(&Json::Num(50_000.0)));
    }

    #[test]
    fn a_text_from_the_query_is_decoded() {
        assert_eq!(query_text("a=1&email=me%40x.nl&p=a+b%", "email").as_deref(), Some("me@x.nl"));
        assert_eq!(query_text("a=1&p=a+b%", "p").as_deref(), Some("a b%"));
        assert_eq!(query_text("a=1", "p"), None);
    }

    #[test]
    fn the_client_gets_its_files_and_nothing_outside_them() {
        let dir = std::env::temp_dir().join(format!("krebs-client-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("_client")).unwrap();
        std::fs::write(dir.join("index.html"), "<head></head>").unwrap();
        std::fs::write(dir.join("_client/a.js"), "1").unwrap();
        let files = ClientFiles { dir: Some(dir.clone()), policy: Some("default-src 'self'".into()) };
        let get = |path: &str| client(&files, path, &Json::Str("</script>".into()));
        assert_eq!(get("/client/_client/a.js").unwrap().body, b"1");
        for page in ["/client", "/client/", "/client/room/W7N3", "/client/../../etc/passwd"] {
            let body = String::from_utf8(get(page).unwrap().body).unwrap();
            assert!(body.starts_with("<head><script>") && body.contains("\\u003c/script>"), "{page}: {body}");
        }
        assert_eq!(get("/").unwrap().status, 302);
        assert!(get("/clients").is_none() && get("/api/x").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
