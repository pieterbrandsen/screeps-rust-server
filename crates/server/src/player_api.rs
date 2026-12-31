//! What a player does with the server: make an account, upload code, place a first spawn and
//! follow the console.

use crate::channels;
use crate::shared::Shared;
use crate::tools_api::{self, query_text};
use crate::{client_api, lane_rules, launcher_api, AppState};
use backend::auth;
use backend::http::{HttpRequest, HttpResponse};
use engine::atom;
use engine::constants::{CONTROLLER_DOWNGRADE, OBSTACLE_OBJECT_TYPES, SPAWN_ENERGY_CAPACITY, SPAWN_ENERGY_START, SPAWN_HITS};
use engine::doc::{Doc, Obj, Val};
use engine::runner::{read_modules_json, write_modules_json};
use engine::world::{RoomSnapshot, UserState, World};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use util::hmac::ct_eq;
use util::json::{self, Json};

/// The most a player's code may be. The official server takes 5 MB.
const CODE_LIMIT_BYTES: usize = 20 * 1024 * 1024;
/// Clients send a login and short channel names, nothing longer.
const SOCKET_FRAME_LIMIT: usize = 4096;
const PASSWORD_ROUNDS: u32 = 4096;
const CONSOLE_PASSWORD_ROUNDS: u32 = 25_000;

/// The real time. The world has a clock of its own that runs with the ticks, and a login must not
/// run out sooner because the ticks are fast.
fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn failure(status: u16, message: &str) -> HttpResponse {
    let mut body = String::from(r#"{"error":"#);
    json::write_json_string(&mut body, message);
    body.push('}');
    HttpResponse::json(status, body)
}

/// The player a login token belongs to.
pub fn player_of_token(state: &AppState, token: &str) -> Option<String> {
    if let Some(id) = owner_of_lasting_token(state, token) {
        return Some(id);
    }
    let id = auth::verify_token(&state.secret, token, now_secs())?;
    state.world.users.contains_key(&id).then_some(id)
}

/// A token from the console's `auth.createAuthToken` does not run out.
fn owner_of_lasting_token(state: &AppState, token: &str) -> Option<String> {
    let has_it = |u: &&UserState| u.auth.auth_tokens.iter().any(|t| ct_eq(t.as_bytes(), token.as_bytes()));
    let of_console = (token.len() >= 16).then(|| state.world.users.values().find(has_it).map(|u| u.id.clone()))?;
    of_console.or_else(|| launcher_api::owner_of_full_token(&state.world, token))
}

pub fn new_token(state: &AppState, user_id: &str) -> String {
    auth::issue_token(&state.secret, user_id, now_secs())
}

/// Answers the routes of this module, or nothing when the request is for another one.
pub fn route(req: &HttpRequest, body: Option<&Json>, state: &Arc<Shared>) -> Option<HttpResponse> {
    let resp = match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/register/submit") => register(body, state),
        ("POST", "/api/auth/signin") => sign_in(req, body, state),
        ("GET", "/api/user/memory") => read_memory(req, state),
        ("GET", "/api/user/find") => tools_api::find_user(&req.query, &state.lock().unwrap().world),
        ("GET", "/api/game/room-objects") => Ok(tools_api::room_objects(&req.query, &mut state.lock().unwrap().world)),
        ("POST", "/api/user/code") if req.header("x-token").is_none() && req.header("authorization").is_some() => {
            upload_with_password(req, body, state)
        }
        ("GET", "/api/auth/me")
        | ("GET" | "POST", "/api/user/code")
        | ("GET", "/api/user/world-status")
        | ("POST", "/api/game/place-spawn" | "/api/game/create-flag" | "/api/game/map-stats")
        | ("POST", "/api/user/memory" | "/api/user/console" | "/api/user/respawn")
        | ("GET" | "POST", "/api/user/memory-segment") => with_login(req, body, state),
        _ => launcher_api::route(req, body, state).or_else(|| client_api::route(req, body, state))?,
    };
    Some(resp.unwrap_or_else(|(status, message)| failure(status, message)))
}

type Answer = Result<HttpResponse, (u16, &'static str)>;

fn text<'a>(body: Option<&'a Json>, key: &str) -> &'a str {
    body.and_then(|b| b.get(key)).and_then(Json::as_str).unwrap_or("")
}

fn with_login(req: &HttpRequest, body: Option<&Json>, state: &Arc<Shared>) -> Answer {
    let mut g = state.lock().unwrap();
    let user_id = login(req, &g)?;
    let mut resp = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/auth/me") => me(&g.world, &user_id),
        ("GET", "/api/user/code") | ("POST", "/api/user/console") if is_code_hidden(&g.world, &user_id) => Err(HIDDEN),
        ("GET", "/api/user/code") => read_code(&g.world, &user_id),
        ("POST", "/api/user/code") => upload_code(req, body, &mut g.world, &user_id),
        ("POST", "/api/game/create-flag") => create_flag(body, &mut g.world, &user_id),
        ("POST", "/api/game/map-stats") => tools_api::map_stats(body, &g.world),
        ("POST", "/api/user/memory") => tools_api::write_memory(body, &mut g.world, &user_id),
        ("GET", "/api/user/memory-segment") => tools_api::read_segment(&req.query, &g.world, &user_id),
        ("POST", "/api/user/memory-segment") => tools_api::write_segment(body, &mut g.world, &user_id),
        ("POST", "/api/user/console") => tools_api::console(body, &mut g.world, &user_id),
        ("POST", "/api/user/respawn") => tools_api::respawn(&mut g.world, &user_id),
        ("GET", _) => Ok(HttpResponse::json(
            200,
            format!(r#"{{"ok":1,"status":"{}"}}"#, if owns_anything(&g.world, &user_id) { "normal" } else { "empty" }),
        )),
        _ if lane_rules::is_kept_out(&g.rules, &g.world, &user_id) => Err((400, "blocked")),
        _ => place_spawn(body, &mut g.world, &user_id),
    }?;
    if (req.method.as_str(), req.path.as_str()) == ("POST", "/api/user/code") {
        tell_of_code(&mut g, &user_id);
    }
    // A token lives five minutes, so every answer carries the next one.
    resp.headers.push(("X-Token".into(), next_token(req, &g, &user_id)));
    Ok(resp)
}

fn token_of(req: &HttpRequest) -> String {
    req.header("x-token").map(String::from).or_else(|| query_text(&req.query, "_token")).unwrap_or_default()
}

pub fn login(req: &HttpRequest, state: &AppState) -> Result<String, (u16, &'static str)> {
    let token = token_of(req);
    if let Some(user) = player_of_token(state, &token) {
        return Ok(user);
    }
    let (user, rights) = launcher_api::limited_token(&state.world, &token).ok_or((401, "unauthorized"))?;
    if launcher_api::may_ask(rights, req) { Ok(user) } else { Err((403, "forbidden")) }
}

/// A lasting token stays the one to use.
pub fn next_token(req: &HttpRequest, state: &AppState, user_id: &str) -> String {
    let token = token_of(req);
    let is_lasting = owner_of_lasting_token(state, &token).is_some() || launcher_api::limited_token(&state.world, &token).is_some();
    if is_lasting { token } else { new_token(state, user_id) }
}

/// Memory can be megabytes, so it is only copied under the lock and packed after it.
fn read_memory(req: &HttpRequest, state: &Arc<Shared>) -> Answer {
    let (memory, token) = {
        let g = state.lock().unwrap();
        let user_id = login(req, &g)?;
        (g.world.users[&user_id].memory.clone(), next_token(req, &g, &user_id))
    };
    let mut resp = tools_api::read_memory(&memory.to_utf8_lossy(), query_text(&req.query, "path"));
    resp.headers.push(("X-Token".into(), token));
    Ok(resp)
}

fn register(body: Option<&Json>, state: &Arc<Shared>) -> Answer {
    let username = text(body, "username").to_string();
    let password = text(body, "password");
    if password.is_empty() {
        return Err((400, "missing username or password"));
    }
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if !(3..=32).contains(&username.len()) || !username.chars().all(allowed) {
        return Err((400, "a username has 3 to 32 letters, digits, dashes or underscores"));
    }
    let mut g = state.lock().unwrap();
    let taken = |name: &str| name.eq_ignore_ascii_case(&username);
    if g.world.users.values().any(|u| taken(&u.username)) || taken("Invader") {
        return Err((400, "username already exists"));
    }
    let id = g.world.ids.next_id().to_string();
    let mut user = UserState::new(id.clone(), username, 20, g.world.policy.vclock.now_ms());
    // Code runs from the first spawn on.
    user.active = 0;
    user.auth.password_salt = Some(id.clone());
    user.auth.password_algo = Some("pbkdf2-sha256".into());
    user.auth.password_hash = Some(auth::hash_password_sha256(password, &id, PASSWORD_ROUNDS));
    g.world.users.insert(id.clone(), user);
    Ok(HttpResponse::json(200, format!(r#"{{"ok":1,"token":"{}"}}"#, new_token(&g, &id))))
}

/// What is stored of a player's password.
pub struct Known {
    salt: Option<String>,
    algo: Option<String>,
    hash: Option<String>,
}

impl Known {
    pub fn of(user: &UserState) -> Self {
        let auth = &user.auth;
        Self { salt: auth.password_salt.clone(), algo: auth.password_algo.clone(), hash: auth.password_hash.clone() }
    }

    pub fn has_password(&self) -> bool {
        self.hash.is_some()
    }

    /// A new password, which takes long on purpose to make.
    pub fn new(password: &str) -> std::io::Result<Self> {
        let mut bytes = [0u8; 16];
        util::sys::os_random_bytes(&mut bytes)?;
        let salt: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let hash = auth::hash_password_sha256(password, &salt, PASSWORD_ROUNDS);
        Ok(Self { salt: Some(salt), algo: Some("pbkdf2-sha256".into()), hash: Some(hash) })
    }

    pub fn keep_in(self, user: &mut UserState) {
        (user.auth.password_salt, user.auth.password_algo, user.auth.password_hash) = (self.salt, self.algo, self.hash);
    }
}

pub fn is_password(given: &str, known: &Known) -> bool {
    let (Some(salt), Some(algo), Some(hash)) = (&known.salt, &known.algo, &known.hash) else { return false };
    // Hashes that came through the console are made by the official password mod, with more rounds.
    let (algo, rounds) = match algo.as_str() {
        engine::db::CONSOLE_PASSWORD_ALGO => ("pbkdf2-sha256", CONSOLE_PASSWORD_ROUNDS),
        algo => (algo, PASSWORD_ROUNDS),
    };
    auth::verify_password(given, salt, algo, hash, rounds)
}

/// Some tools upload code with a name and password in the request instead of a token.
fn upload_with_password(req: &HttpRequest, body: Option<&Json>, state: &Arc<Shared>) -> Answer {
    let basic = req.header("authorization").and_then(|h| h.strip_prefix("Basic ")).ok_or((401, "unauthorized"))?;
    let login = util::base64::decode(basic.trim()).ok().and_then(|b| String::from_utf8(b).ok()).ok_or((401, "unauthorized"))?;
    let (name, password) = login.split_once(':').ok_or((401, "unauthorized"))?;
    let (user, known) = {
        let g = state.lock().unwrap();
        let named = |u: &&UserState| u.username == name || u.email.as_deref() == Some(name);
        let user = g.world.users.values().find(named).ok_or((401, "unauthorized"))?;
        (user.id.clone(), Known::of(user))
    };
    if !is_password(password, &known) {
        return Err((401, "unauthorized"));
    }
    upload_code(req, body, &mut state.lock().unwrap().world, &user)
}

/// Takes the login from the body, or from the query as the official server does too.
fn sign_in(req: &HttpRequest, body: Option<&Json>, state: &Arc<Shared>) -> Answer {
    let given = |key: &str| match text(body, key) {
        "" => query_text(&req.query, key).unwrap_or_default(),
        text => text.to_string(),
    };
    let (name, password) = (given("email"), given("password"));
    let (name, password) = (name.as_str(), password.as_str());
    let g = state.lock().unwrap();
    let user = g
        .world
        .users
        .values()
        .find(|u| u.username == name || u.email.as_deref() == Some(name))
        .ok_or((401, "invalid credentials"))?;
    let known = Known::of(user);
    let user_id = user.id.clone();
    // The check takes long on purpose, and the game goes on meanwhile.
    drop(g);
    if !is_password(password, &known) {
        return Err((401, "invalid credentials"));
    }
    Ok(HttpResponse::json(200, format!(r#"{{"ok":1,"token":"{}"}}"#, new_token(&state.lock().unwrap(), &user_id))))
}

fn me(world: &World, user_id: &str) -> Answer {
    let user = &world.users[user_id];
    let mut out = String::from(r#"{"ok":1,"_id":"#);
    json::write_json_string(&mut out, user_id);
    out.push_str(r#","username":"#);
    json::write_json_string(&mut out, &user.username);
    out.push_str(&format!(r#","cpu":{},"gcl":{},"password":true"#, user.cpu, user.gcl));
    // Without it the client asks the player to make a badge.
    if let Some(badge) = &user.badge {
        out.push_str(r#","badge":"#);
        out.push_str(&badge.to_json_string());
    }
    out.push('}');
    Ok(HttpResponse::json(200, out))
}

pub const HIDDEN: (u16, &str) = (403, "this player's code is hidden on this server");

/// Whether the server's owner keeps this player's code from being read (`codeHidden` on the user's document). Its
/// console takes no commands then, because a command can print the code. New code still comes in.
pub fn is_code_hidden(world: &World, user_id: &str) -> bool {
    engine::db::extra(world, "users", user_id, "codeHidden").and_then(Val::as_bool) == Some(true)
}

fn read_code(world: &World, user_id: &str) -> Answer {
    let user = &world.users[user_id];
    let mut out = String::from(r#"{"ok":1,"branch":"#);
    json::write_json_string(&mut out, &user.code_branch);
    out.push_str(r#","modules":"#);
    write_modules_json(&user.code_modules, &mut out);
    out.push('}');
    Ok(HttpResponse::json(200, out))
}

/// Takes the upload of the usual tools. There is one branch, the active one, whatever they name.
fn upload_code(req: &HttpRequest, body: Option<&Json>, world: &mut World, user_id: &str) -> Answer {
    if req.body.len() > CODE_LIMIT_BYTES {
        return Err((413, "code length exceeds 20 MB limit"));
    }
    let modules = body.and_then(|b| b.get("modules")).ok_or((400, "invalid params"))?;
    let given = modules.as_obj().ok_or((400, "invalid params"))?.len();
    let modules = read_modules_json(modules);
    if modules.len() != given {
        return Err((400, "a module must be text or {\"binary\": base64}"));
    }
    if !modules.contains_key("main") {
        return Err((400, "there is no main module"));
    }
    let now = world.policy.vclock.now_ms();
    let user = world.users.get_mut(user_id).expect("a login is of a known player");
    user.set_code(modules, now);
    Ok(HttpResponse::json(200, format!(r#"{{"ok":1,"timestamp":{}}}"#, user.code_timestamp)))
}

/// Whoever has the player's code open sees the new one.
fn tell_of_code(g: &mut AppState, user_id: &str) {
    if g.broadcaster.followed("code").is_empty() || is_code_hidden(&g.world, user_id) {
        return;
    }
    let user = &g.world.users[user_id];
    let mut out = String::from(r#"{"branch":"#);
    json::write_json_string(&mut out, &user.code_branch);
    out.push_str(r#","modules":"#);
    write_modules_json(&user.code_modules, &mut out);
    out.push_str(&format!(r#","timestamp":{}}}"#, user.code_timestamp));
    g.broadcaster.send_own(user_id, "code", &out);
}

fn owns_anything(world: &World, user_id: &str) -> bool {
    let is_theirs = |d: &engine::doc::DocRef| d.get("user").and_then(Val::as_str) == Some(user_id);
    world.rooms.values().any(|room| room.objects.iter().any(is_theirs))
}

fn create_flag(body: Option<&Json>, world: &mut World, user_id: &str) -> Answer {
    let Some(Val::Obj(order)) = body.map(Val::from_json) else {
        return Err((400, "invalid params"));
    };
    let room = text(body, "room");
    if world.meta.index_of(room).is_none() {
        return Err((400, "invalid room"));
    }
    world.flags.place(user_id, room, &order).map_err(|message| (400, message))?;
    Ok(HttpResponse::json(200, r#"{"ok":1}"#))
}

fn place_spawn(body: Option<&Json>, world: &mut World, user_id: &str) -> Answer {
    let room = text(body, "room").to_string();
    let coordinate = |key| {
        let v = body.and_then(|b| b.get(key)).and_then(Json::as_f64).unwrap_or(25.0);
        (v.fract() == 0.0 && (2.0..=47.0).contains(&v)).then_some(v).ok_or((400, "invalid position"))
    };
    let (x, y) = (coordinate("x")?, coordinate("y")?);
    let name = match text(body, "name") {
        "" => "Spawn1",
        name if name.chars().count() <= 100 => name,
        _ => return Err((400, "the name is too long")),
    };
    let Some(prev) = world.rooms.get(&room).cloned() else {
        return Err((404, "room not found"));
    };
    if owns_anything(world, user_id) {
        return Err((400, "already playing"));
    }
    let terrain = world.terrain.get(&room).ok_or((404, "room not found"))?;
    if terrain.at(x as usize, y as usize) & 1 != 0 {
        return Err((400, "there is a wall at that position"));
    }
    let mut has_controller = false;
    for d in &prev.objects {
        let kind = d.get("type").and_then(Val::as_str).unwrap_or("");
        if kind == "controller" {
            has_controller = true;
            let holder = d.get("user").and_then(Val::as_str);
            if holder.is_some() || matches!(d.get("reservation"), Some(Val::Obj(_))) {
                return Err((400, "the room belongs to another player"));
            }
        }
        let here = d.get("x").and_then(Val::as_f64) == Some(x) && d.get("y").and_then(Val::as_f64) == Some(y);
        if here && OBSTACLE_OBJECT_TYPES.contains(&kind) {
            return Err((400, "something is already at that position"));
        }
    }
    if !has_controller {
        return Err((400, "the room has no controller"));
    }

    let mut docs = prev.objects.clone();
    for d in &mut docs {
        if d.get("type").and_then(Val::as_str) == Some("controller") {
            let mut o = d.obj.clone();
            o.set(atom!("user"), Val::str(user_id));
            o.set(atom!("level"), Val::Num(1.0));
            o.set(atom!("progress"), Val::Num(0.0));
            o.set(atom!("downgradeTime"), Val::Num((world.game_time() + CONTROLLER_DOWNGRADE.get()[1]) as f64));
            *d = Doc::new(d.seq, o);
        }
    }
    let id = world.ids.next_id();
    let seq = world.ids.next_seq();
    let mut spawn = Obj::new();
    spawn.set(atom!("_id"), Val::str(id.as_str()));
    spawn.set(atom!("type"), Val::str("spawn"));
    spawn.set(atom!("name"), Val::str(name));
    spawn.set(atom!("user"), Val::str(user_id));
    spawn.set(atom!("room"), Val::str(room.as_str()));
    spawn.set(atom!("x"), Val::Num(x));
    spawn.set(atom!("y"), Val::Num(y));
    spawn.set(atom!("hits"), Val::Num(SPAWN_HITS.get()));
    spawn.set(atom!("hitsMax"), Val::Num(SPAWN_HITS.get()));
    let energy = |amount| {
        let mut energy = Obj::new();
        energy.set(atom!("energy"), Val::Num(amount));
        Val::Obj(energy)
    };
    spawn.set(atom!("store"), energy(SPAWN_ENERGY_START.get()));
    spawn.set(atom!("storeCapacityResource"), energy(SPAWN_ENERGY_CAPACITY.get()));
    docs.push(Doc::new(seq, spawn));
    world.index.object_room.insert(id.to_string(), room.clone());
    world.index.presence.entry(user_id.to_string()).or_default().insert(room.clone());
    world.rooms.insert(room.clone(), Arc::new(RoomSnapshot::new(room, docs)));
    if let Some(user) = world.users.get_mut(user_id) {
        user.active = 10_000;
    }
    let _ = world.publish_view();
    Ok(HttpResponse::json(200, r#"{"ok":1}"#))
}

/// Handles one line a client sends over its websocket.
pub fn socket_line(state: &mut AppState, sub_id: u64, line: &str) {
    let (verb, rest) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
    match verb {
        "auth" => {
            let limited = launcher_api::limited_token(&state.world, rest).map(|(user, rights)| (user, rights.clone()));
            let player = player_of_token(state, rest).or_else(|| limited.as_ref().map(|l| l.0.clone()));
            let answer = match (&player, &limited) {
                (Some(_), Some(_)) => format!("auth ok {rest}"),
                (Some(id), None) => format!("auth ok {}", new_token(state, id)),
                _ => "auth failed".to_string(),
            };
            state.broadcaster.set_user(sub_id, player);
            state.broadcaster.limit(sub_id, limited.map(|l| l.1));
            state.broadcaster.send_to(sub_id, answer);
        }
        "subscribe" => {
            if state.broadcaster.limit_of(sub_id).is_some_and(|rights| !launcher_api::may_follow(rights, rest)) {
                return;
            }
            // Without followers no tick publishes a view, so the last one may be old.
            state.world.publish_view();
            let view = state.world.latest_view.clone();
            state.broadcaster.subscribe(sub_id, rest, &view, &state.world.flags);
            channels::greet(state, sub_id, rest);
        }
        "unsubscribe" => state.broadcaster.unsubscribe(sub_id, rest),
        _ => {}
    }
}

/// The lines in one text frame: SockJS clients send a JSON list of them, others the bare line.
pub fn socket_lines(frame: &str) -> Vec<String> {
    if frame.len() > SOCKET_FRAME_LIMIT {
        return Vec::new();
    }
    match json::parse(frame) {
        Ok(Json::Arr(items)) => items.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
        Ok(Json::Str(line)) => vec![line],
        _ => vec![frame.to_string()],
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use backend::broadcaster::{Broadcaster, Subscriber};
    use engine::mapgen::{generate_world, MapGenOptions};
    use engine::policy::{Compat, Policy};
    use std::sync::mpsc::channel;

    pub fn server() -> (Arc<Shared>, String) {
        let mut world = World::new(Policy::new(7, Compat::Private));
        let options = MapGenOptions { width: 2, height: 2, seed: 7, portals: false, threads: 1 };
        generate_world(&mut world, &options).unwrap();
        let has_controller = |r: &RoomSnapshot| {
            r.objects.iter().any(|d| d.get("type").and_then(Val::as_str) == Some("controller"))
        };
        let mut rooms: Vec<String> =
            world.rooms.iter().filter(|(_, r)| has_controller(r)).map(|(n, _)| n.clone()).collect();
        rooms.sort();
        let state = AppState {
            world,
            secret: vec![1; 32],
            broadcaster: Broadcaster::new(),
            next_sub_id: 1,
            shards: vec!["shard0".into()],
            client: Default::default(),
            world_original: None,
            data_dir: None,
            pending_cmds: Vec::new(),
            tick_rate_ms: 0,
            paused: false,
            run_ticks: 0,
            history_chunk_size: 20,
            rules: Default::default(),
            history: Default::default(),
            tick_times: Default::default(),
            channels_sent: None,
        };
        (Arc::new(Shared::new(state)), rooms[0].clone())
    }

    pub fn ask(state: &Arc<Shared>, method: &str, path: &str, token: &str, body: &str) -> (u16, Json, String) {
        let req = HttpRequest {
            method: method.into(),
            path: path.split('?').next().unwrap().into(),
            query: path.split_once('?').map_or("", |p| p.1).into(),
            headers: vec![("X-Token".into(), token.into())],
            body: body.as_bytes().to_vec(),
        };
        let resp = crate::route_http(&req, state);
        let token = resp.headers.iter().find(|(k, _)| k == "X-Token").map_or(String::new(), |(_, v)| v.clone());
        (resp.status, json::parse(std::str::from_utf8(&resp.body).unwrap()).unwrap(), token)
    }

    pub fn join(state: &Arc<Shared>, name: &str) -> String {
        let body = format!(r#"{{"username":"{name}","password":"pw-{name}"}}"#);
        let (status, answer, _) = ask(state, "POST", "/api/register/submit", "", &body);
        assert_eq!(status, 200);
        answer.get("token").unwrap().as_str().unwrap().to_string()
    }

    pub fn free_tile(state: &Arc<Shared>, room: &str) -> (usize, usize) {
        let g = state.lock().unwrap();
        let terrain = g.world.terrain.get(room).unwrap().clone();
        let taken = |x: usize, y: usize| {
            g.world.rooms[room].objects.iter().any(|d| {
                d.get("x").and_then(Val::as_f64) == Some(x as f64) && d.get("y").and_then(Val::as_f64) == Some(y as f64)
            })
        };
        let tiles = (2..48).flat_map(|x| (2..48).map(move |y| (x, y)));
        tiles.into_iter().find(|&(x, y)| terrain.at(x, y) & 1 == 0 && !taken(x, y)).unwrap()
    }

    #[test]
    fn code_needs_a_login_and_comes_back_as_uploaded() {
        let (state, _) = server();
        let code = r#"{"branch":"default","modules":{"main":"1","lib":{"binary":"AAE="}}}"#;
        assert_eq!(ask(&state, "POST", "/api/user/code", "", code).0, 401);
        let alice = join(&state, "alice");
        let bob = join(&state, "bob");
        let (status, _, renewed) = ask(&state, "POST", "/api/user/code", &alice, code);
        assert_eq!(status, 200);
        let (_, answer, _) = ask(&state, "GET", "/api/user/code", &renewed, "");
        let modules = answer.get("modules").unwrap();
        assert_eq!(modules.get("main").unwrap().as_str(), Some("1"));
        assert_eq!(modules.get("lib").unwrap().get("binary").unwrap().as_str(), Some("AAE="));
        let (_, answer, _) = ask(&state, "GET", "/api/user/code", &bob, "");
        assert!(answer.get("modules").unwrap().as_obj().unwrap().is_empty());
    }

    #[test]
    fn a_second_upload_always_gets_a_later_timestamp() {
        let (state, _) = server();
        let alice = join(&state, "alice");
        let code = r#"{"modules":{"main":""}}"#;
        let stamp = |a: Json| a.get("timestamp").unwrap().as_f64().unwrap();
        let first = stamp(ask(&state, "POST", "/api/user/code", &alice, code).1);
        assert!(stamp(ask(&state, "POST", "/api/user/code", &alice, code).1) > first);
    }

    #[test]
    fn bad_uploads_are_refused() {
        let (state, _) = server();
        let alice = join(&state, "alice");
        for body in ["{", "{}", r#"{"modules":{"lib":""}}"#, r#"{"modules":{"main":5}}"#] {
            assert_eq!(ask(&state, "POST", "/api/user/code", &alice, body).0, 400, "{body}");
        }
        let big = format!(r#"{{"modules":{{"main":"{}"}}}}"#, "x".repeat(CODE_LIMIT_BYTES));
        assert_eq!(ask(&state, "POST", "/api/user/code", &alice, &big).0, 413);
        let most = format!(r#"{{"modules":{{"main":"{}"}}}}"#, "x".repeat(CODE_LIMIT_BYTES - 100));
        assert_eq!(ask(&state, "POST", "/api/user/code", &alice, &most).0, 200);
    }

    #[test]
    fn a_username_cannot_be_taken_twice() {
        let (state, _) = server();
        join(&state, "alice");
        for name in ["Alice", "invader", "a", "a\\\"b"] {
            let body = format!(r#"{{"username":"{name}","password":"x"}}"#);
            assert_eq!(ask(&state, "POST", "/api/register/submit", "", &body).0, 400, "{name}");
        }
    }

    #[test]
    fn a_spawn_is_the_players_own_and_only_the_first() {
        let (state, room) = server();
        let (x, y) = free_tile(&state, &room);
        let body = format!(r#"{{"room":"{room}","x":{x},"y":{y}}}"#);
        assert_eq!(ask(&state, "POST", "/api/game/place-spawn", "", &body).0, 401);
        let alice = join(&state, "alice");
        let bob = join(&state, "bob");
        assert_eq!(ask(&state, "POST", "/api/game/place-spawn", &bob, &body).0, 200);
        assert_eq!(ask(&state, "POST", "/api/game/place-spawn", &bob, &body).0, 400);
        assert_eq!(ask(&state, "POST", "/api/game/place-spawn", &alice, &body).0, 400);
        let g = state.lock().unwrap();
        let spawn = |d: &&engine::doc::DocRef| d.get("type").and_then(Val::as_str) == Some("spawn");
        let owner = g.world.rooms[&room].objects.iter().find(spawn).unwrap().get("user").cloned();
        let bob = g.world.users.values().find(|u| u.username == "bob").unwrap();
        assert_eq!(owner.as_ref().and_then(Val::as_str), Some(bob.id.as_str()));
        let active = |name: &str| g.world.users.values().find(|u| u.username == name).unwrap().active;
        assert_eq!((active("alice"), active("bob")), (0, 10_000));
    }

    #[test]
    fn a_console_is_only_for_its_own_player() {
        let (state, _) = server();
        let alice = join(&state, "alice");
        join(&state, "bob");
        let mut g = state.lock().unwrap();
        let id_of = |g: &AppState, name: &str| {
            g.world.users.values().find(|u| u.username == name).unwrap().id.clone()
        };
        let (alice_id, bob_id) = (id_of(&g, "alice"), id_of(&g, "bob"));
        let (tx, rx) = channel();
        g.broadcaster.add_subscriber(Subscriber::new(1, tx));
        for line in socket_lines(&format!(r#"["auth {alice}","subscribe user:{alice_id}/console","subscribe user:{bob_id}/console"]"#)) {
            socket_line(&mut g, 1, &line);
        }
        assert!(rx.try_recv().unwrap().starts_with("auth ok "));
        let log = [("hello <b>".to_string(), true)];
        g.broadcaster.send_console(&bob_id, &log, &[], None);
        assert!(rx.try_recv().is_err());
        g.broadcaster.send_console(&alice_id, &log, &["2 < 3".into()], Some("oops"));
        assert_eq!(
            rx.try_recv().unwrap(),
            format!(r#"["user:{alice_id}/console",{{"messages":{{"log":["hello &lt;b&gt;"],"results":["2 &lt; 3"]}}}}]"#)
        );
        assert_eq!(rx.try_recv().unwrap(), format!(r#"["user:{alice_id}/console",{{"error":"oops"}}]"#));
    }

    /// Ticks publish no view while nobody follows along, so the room must come from the world itself.
    #[test]
    fn who_starts_to_follow_a_room_gets_it_as_it_is_now() {
        let (state, room) = server();
        let mut g = state.lock().unwrap();
        let mut objects = g.world.rooms[&room].objects.clone();
        let mut creep = Obj::new();
        creep.set(atom!("_id"), Val::str("newborn"));
        creep.set(atom!("type"), Val::str("creep"));
        objects.push(Doc::new(9_999, creep));
        g.world.install_room(Arc::new(RoomSnapshot::new(room.clone(), objects)));
        let (tx, rx) = channel();
        g.broadcaster.add_subscriber(Subscriber::new(1, tx));
        g.broadcaster.set_user(1, Some("u1".into()));
        socket_line(&mut g, 1, &format!("subscribe room:{room}"));
        assert!(rx.try_recv().expect("the room").contains("newborn"));
    }
}
