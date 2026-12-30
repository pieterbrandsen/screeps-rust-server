//! What the mods of a usual Screeps Launcher server answer beside the game's own routes: `screepsmod-auth` (names,
//! passwords and tokens) and `screepsmod-admin-utils` (server numbers, battles and nukes).

use crate::client_api::{doc, list, num_of, objects, str_of, to_json};
use crate::player_api::{is_password, login, Known};
use crate::shared::Shared;
use crate::tools_api::{object, ok, query_text};
use crate::AppState;
use backend::http::{HttpRequest, HttpResponse};
use engine::atom;
use engine::constants::{GCL_MULTIPLY, GCL_POW, POWER_LEVEL_MULTIPLY, POWER_LEVEL_POW};
use engine::db::{self, Write};
use engine::doc::{DocRef, Obj, Val};
use engine::world::{UserState, World};
use std::collections::BTreeMap;
use std::sync::Arc;
use util::json::Json;

type Refusal = (u16, &'static str);
type Answer = Result<HttpResponse, Refusal>;

/// The numbers of the last ticks, for whoever asks how fast the server is.
const TICKS_KEPT: usize = 100;
const TOKENS: &str = "users.tokens";
const TOKENS_EACH: usize = 100;
/// The routes a token with limited rights can be given.
const LIMITED: &[&str] = &[
    "GET /api/user/name",
    "GET /api/user/money-history",
    "GET /api/user/memory",
    "POST /api/user/memory",
    "GET /api/user/memory-segment",
    "POST /api/user/memory-segment",
    "GET /api/game/market/orders-index",
    "GET /api/game/market/orders",
    "GET /api/game/market/my-orders",
    "GET /api/game/market/stats",
];

/// Answers the routes of this module, or nothing when the request is for another one.
pub fn route(req: &HttpRequest, body: Option<&Json>, state: &Arc<Shared>) -> Option<Answer> {
    let text = |key: &str| body.and_then(|b| b.get(key)).and_then(Json::as_str).unwrap_or("").to_string();
    Some(match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/authmod") => Ok(ok(object(vec![
            ("name", Json::Str("screepsmod-auth".into())),
            ("version", Json::Str("2.9.0".into())),
            ("allowRegistration", Json::Bool(true)),
            ("steam", Json::Bool(false)),
        ]))),
        // The mods whose routes this server has itself.
        ("GET", "/api/mods") => {
            Ok(HttpResponse::json(200, r#"["screepsmod-auth","screepsmod-admin-utils","screepsmod-history"]"#))
        }
        ("GET", "/stats") => Ok(HttpResponse::json(200, stats(&state.lock().unwrap()).to_json_string())),
        ("GET", "/api/game/shards/info") => Ok(ok(shards(&state.lock().unwrap()))),
        ("GET", "/api/experimental/nukes") => {
            let g = state.lock().unwrap();
            let all = g.world.rooms.values().flat_map(|r| &r.objects).filter(|d| is(d, "nuke")).map(|d| to_json(&d.obj)).collect();
            Ok(ok(object(vec![("nukes", object(vec![(shard(&g), Json::Arr(all))]))])))
        }
        ("GET", "/api/experimental/pvp") => {
            let g = state.lock().unwrap();
            let line = |(room, time): (String, f64)| object(vec![("_id", Json::Str(room)), ("lastPvpTime", Json::Num(time))]);
            let rooms = fights(&g.world, req).into_iter().map(line).collect();
            let here = object(vec![("rooms", Json::Arr(rooms))]);
            Ok(ok(object(vec![("time", Json::Num(g.world.game_time() as f64)), ("pvp", object(vec![(shard(&g), here)]))])))
        }
        ("GET", "/api/warpath/battles") => {
            let g = state.lock().unwrap();
            let all = fights(&g.world, req).into_iter().filter_map(|(room, time)| battle(&g, &room, time)).collect();
            Ok(HttpResponse::json(200, Json::Arr(all).to_json_string()))
        }
        ("POST", "/api/auth/steam-ticket") => Err((200, "this server has no Steam login")),
        ("GET" | "POST", "/api/auth/query-token") => {
            let token = query_text(&req.query, "token").unwrap_or_else(|| text("token"));
            let g = state.lock().unwrap();
            let found = records(&g.world).find(|t| is_token(t, &token)).ok_or((200, "token not found"));
            found.map(|t| ok(object(vec![("token", shown(t, false))])))
        }
        ("GET", "/api/user/name") => with_player(req, state, |g, user| {
            Ok(object(vec![("username", Json::Str(g.world.users[user].username.clone()))]))
        }),
        ("GET", "/api/user/auth-token") => with_player(req, state, |g, user| Ok(tokens_of(&g.world, user))),
        ("POST", "/api/user/auth-token") => with_player(req, state, |g, user| add_token(&mut g.world, user, body)),
        ("POST", "/api/user/delete-auth-token") => {
            with_player(req, state, |g, user| delete_token(&mut g.world, user, &text("tokenId")))
        }
        ("POST", "/api/user/noratelimit") => with_player(req, state, |g, user| {
            // No request is held back here, so there is no limit to lift.
            let has = tokens_of(&g.world, user).get("tokens").and_then(Json::as_arr).is_some_and(|t| !t.is_empty());
            if has { Ok(Json::Null) } else { Err((404, "token not found")) }
        }),
        ("POST", "/api/user/unlink-steam") => with_player(req, state, |g, user| {
            if let Some(user) = g.world.users.get_mut(user) {
                user.auth.steam_id = None;
            }
            Ok(Json::Null)
        }),
        ("POST", "/api/user/password") => change_password(req, state, &text("oldPassword"), &text("password")),
        _ => return None,
    })
}

fn with_player(req: &HttpRequest, state: &Arc<Shared>, act: impl FnOnce(&mut AppState, &str) -> Result<Json, Refusal>) -> Answer {
    let mut g = state.lock().unwrap();
    let user = login(req, &g)?;
    act(&mut g, &user).map(ok)
}

fn is(d: &DocRef, kind: &str) -> bool {
    str_of(&d.obj, "type") == Some(kind)
}

fn shard(g: &AppState) -> &str {
    g.shards.first().map_or("shard0", String::as_str)
}

// ---------------------------------------------------------------------------
// Passwords and tokens
// ---------------------------------------------------------------------------

/// Hashing takes long on purpose, so the game goes on meanwhile.
fn change_password(req: &HttpRequest, state: &Arc<Shared>, old: &str, new: &str) -> Answer {
    let (user, known) = {
        let g = state.lock().unwrap();
        let user = login(req, &g)?;
        let known = Known::of(&g.world.users[&user]);
        (user, known)
    };
    if new.is_empty() {
        return Err((200, "Password required"));
    }
    if known.has_password() && !is_password(old, &known) {
        return Err((401, "Unauthorized"));
    }
    let made = Known::new(new).map_err(|_| (500, "no password could be made"))?;
    if let Some(user) = state.lock().unwrap().world.users.get_mut(&user) {
        made.keep_in(user);
    }
    Ok(ok(Json::Null))
}

fn records(world: &World) -> impl Iterator<Item = &Obj> {
    let kept = world.custom_data.get(&format!("db:{TOKENS}"));
    let all: &[Val] = match kept {
        Some(Val::Arr(all)) => all,
        _ => &[],
    };
    all.iter().filter_map(Val::as_obj)
}

fn is_token(record: &Obj, token: &str) -> bool {
    token.len() >= 16 && str_of(record, "token").is_some_and(|t| util::hmac::ct_eq(t.as_bytes(), token.as_bytes()))
}

fn is_on(record: &Obj, part: &str, key: &str) -> bool {
    record.get(part).and_then(Val::as_obj).and_then(|p| p.get(key)).and_then(Val::as_bool) == Some(true)
}

/// The player whose token this is, when it may do everything.
pub fn owner_of_full_token(world: &World, token: &str) -> Option<String> {
    let record = records(world).find(|t| is_token(t, token) && t.get("full").and_then(Val::as_bool) == Some(true))?;
    str_of(record, "user").filter(|user| world.users.contains_key(*user)).map(String::from)
}

/// The player and the rights of a token that may do only some things.
pub fn limited_token<'a>(world: &'a World, token: &str) -> Option<(String, &'a Obj)> {
    let record = records(world).find(|t| is_token(t, token) && t.get("full").and_then(Val::as_bool) != Some(true))?;
    let user = str_of(record, "user")?;
    world.users.contains_key(user).then(|| (user.to_string(), record))
}

pub fn may_ask(record: &Obj, req: &HttpRequest) -> bool {
    if !is_on(record, "endpoints", &format!("{} {}", req.method, req.path)) {
        return false;
    }
    let Some(Val::Arr(segments)) = record.get("memorySegments") else { return true };
    let asked = match req.path.as_str() {
        "/api/user/memory-segment" if req.method == "GET" => query_text(&req.query, "segment").and_then(|s| s.parse().ok()),
        "/api/user/memory-segment" => {
            let body = std::str::from_utf8(&req.body).ok().and_then(|b| util::json::parse(b).ok());
            body.and_then(|b| b.get("segment").and_then(Json::as_f64))
        }
        _ => return true,
    };
    asked.is_some_and(|n: f64| segments.iter().any(|s| s.as_f64() == Some(n)))
}

/// Whether a token with limited rights may follow a channel of its player.
pub fn may_follow(record: &Obj, channel: &str) -> bool {
    let is_room = channel.starts_with("room:") || channel.starts_with("roomMap2:");
    match channel.strip_prefix("user:").and_then(|c| c.split_once('/')) {
        Some((_, "console")) => is_on(record, "websockets", "console"),
        Some((_, topic)) if topic.starts_with("memory/") => is_on(record, "endpoints", "GET /api/user/memory"),
        _ => is_room && is_on(record, "websockets", "rooms"),
    }
}

fn shown(record: &Obj, is_masked: bool) -> Json {
    let token = str_of(record, "token").unwrap_or("");
    let is_full = record.get("full").and_then(Val::as_bool) == Some(true);
    let mut out = object(vec![
        ("_id", record.get("_id").and_then(Val::as_str).map_or(Json::Null, |id| Json::Str(id.into()))),
        ("token", Json::Str(if is_masked { masked(token) } else { token.into() })),
        ("full", Json::Bool(is_full)),
        ("description", str_of(record, "description").map_or(Json::Null, |d| Json::Str(d.into()))),
    ]);
    if !is_full {
        let routes = LIMITED.iter().filter(|r| is_on(record, "endpoints", r));
        out.set("endpoints", Json::Arr(routes.map(|r| Json::Str(r.replace("/api/game/", "/api/"))).collect()));
        let follows = ["console", "rooms"].into_iter().filter(|w| is_on(record, "websockets", w));
        out.set("websockets", Json::Arr(follows.map(|w| Json::Str(w.into())).collect()));
        if let Some(Val::Arr(segments)) = record.get("memorySegments") {
            out.set("memorySegments", Json::Arr(segments.iter().map(|s| Json::Str(s.to_json_string())).collect()));
        }
    }
    out
}

fn masked(token: &str) -> String {
    format!("{}-****-****-****-************", token.chars().take(8).collect::<String>())
}

/// A token made in the console has no record of its own. Its first letters name it.
fn tokens_of(world: &World, user: &str) -> Json {
    let mut all: Vec<Json> =
        records(world).filter(|t| str_of(t, "user") == Some(user)).map(|t| shown(t, true)).collect();
    for token in &world.users[user].auth.auth_tokens {
        let id: String = token.chars().take(8).collect();
        all.push(object(vec![
            ("_id", Json::Str(id)),
            ("token", Json::Str(masked(token))),
            ("full", Json::Bool(true)),
            ("description", Json::Null),
        ]));
    }
    object(vec![("tokens", Json::Arr(all))])
}

/// The segments a token may use: numbers with commas or spaces between them, or nothing for all of them.
fn segments(given: Option<&Json>) -> Result<Val, Refusal> {
    let text = given.and_then(Json::as_str).unwrap_or("");
    let parts = text.split([',', ' ']).filter(|p| !p.is_empty());
    let ids: Result<Vec<Val>, _> = parts.map(|p| p.parse::<u8>().ok().filter(|n| *n < 100).map(|n| Val::Num(n.into())).ok_or(())).collect();
    let ids = ids.map_err(|()| (400, "invalid memorySegments"))?;
    Ok(if ids.is_empty() { Val::Null } else { Val::Arr(ids) })
}

fn add_token(world: &mut World, user: &str, body: Option<&Json>) -> Result<Json, Refusal> {
    let given = |key: &str| body.and_then(|b| b.get(key));
    let is_full = given("type").and_then(Json::as_str) != Some("selected");
    let description = match given("description") {
        None | Some(Json::Null) => Val::Null,
        Some(Json::Str(text)) if text.len() <= 1000 => Val::str(text.as_str()),
        _ => return Err((400, "invalid description")),
    };
    if records(world).filter(|t| str_of(t, "user") == Some(user)).count() >= TOKENS_EACH {
        return Err((400, "too many tokens"));
    }
    let mut bytes = [0u8; 16];
    util::sys::os_random_bytes(&mut bytes).map_err(|_| (500, "no token could be made"))?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let token = format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]);
    let mut record = doc(vec![
        ("user", Val::str(user)),
        ("description", description),
        ("full", Val::Bool(is_full)),
        ("token", Val::str(token.as_str())),
    ]);
    if !is_full {
        let is_given = |part: &str, key: &str| {
            let on = given(part).and_then(|p| p.get(key));
            on.is_some_and(|v| !matches!(v, Json::Null | Json::Bool(false)))
        };
        let mut routes = Obj::new();
        for route in LIMITED {
            if is_given("endpoints", route) || is_given("endpoints", &route.replace("/api/game/", "/api/")) {
                routes.set((*route).into(), Val::Bool(true));
            }
        }
        record.set(atom!("endpoints"), Val::Obj(routes));
        let follows = ["console", "rooms"].map(|w| (w, Val::Bool(is_given("websockets", w))));
        record.set(atom!("websockets"), Val::Obj(doc(follows.to_vec())));
        record.set(atom!("memorySegments"), segments(given("memorySegments"))?);
    }
    db::write(world, TOKENS, vec![Write::Insert(record)]).map_err(|_| (500, "the token was not stored"))?;
    Ok(object(vec![("token", Json::Str(token))]))
}

fn delete_token(world: &mut World, user: &str, id: &str) -> Result<Json, Refusal> {
    let is_it = |t: &&Obj| str_of(t, "user") == Some(user) && str_of(t, "_id") == Some(id);
    if records(world).any(|t| is_it(&t)) {
        db::write(world, TOKENS, vec![Write::Remove(id.to_string())]).map_err(|_| (500, "the token was not deleted"))?;
    }
    if let Some(user) = world.users.get_mut(user).filter(|_| id.len() == 8) {
        user.auth.auth_tokens.retain(|t| !t.starts_with(id));
    }
    Ok(Json::Null)
}

// ---------------------------------------------------------------------------
// Numbers of the server
// ---------------------------------------------------------------------------

pub fn note_tick(g: &mut AppState, ms: u64) {
    g.tick_times.push_front(ms);
    g.tick_times.truncate(TICKS_KEPT);
}

fn ticks(g: &AppState) -> (Vec<f64>, f64) {
    let all: Vec<f64> = g.tick_times.iter().map(|ms| *ms as f64).collect();
    let average = all.iter().sum::<f64>() / all.len().max(1) as f64;
    (all, average)
}

fn numbers(all: Vec<f64>) -> Json {
    Json::Arr(all.into_iter().map(Json::Num).collect())
}

fn shards(g: &AppState) -> Json {
    let (mut last, _) = ticks(g);
    last.truncate(30);
    let average = last.iter().sum::<f64>() / last.len().max(1) as f64;
    let one = |name: &String| {
        object(vec![
            ("name", Json::Str(name.clone())),
            ("lastTicks", numbers(last.clone())),
            ("cpuLimit", Json::Num(0.0)),
            ("rooms", Json::Num(g.world.meta.len() as f64)),
            ("tick", Json::Num(average)),
        ])
    };
    object(vec![("shards", Json::Arr(g.shards.iter().map(one).collect()))])
}

fn level(points: f64, multiply: f64, pow: f64) -> f64 {
    (points / multiply).powf(1.0 / pow).floor()
}

fn stats(g: &AppState) -> Json {
    let world = &g.world;
    let num = |n: usize| Json::Num(n as f64);
    // The creeps and the levels of the controllers of each player.
    let mut own: BTreeMap<&str, (usize, Vec<f64>)> = BTreeMap::new();
    for d in world.rooms.values().flat_map(|r| &r.objects) {
        let Some(user) = str_of(&d.obj, "user") else { continue };
        if is(d, "creep") {
            own.entry(user).or_default().0 += 1;
        } else if is(d, "controller") {
            own.entry(user).or_default().1.push(num_of(&d.obj, "level").unwrap_or(0.0));
        }
    }
    let creeps: usize = own.values().map(|o| o.0).sum();
    let rooms: usize = own.values().map(|o| o.1.len()).sum();
    let mut players: Vec<&UserState> =
        world.users.values().filter(|u| u.active > 0 && db::extra(world, "users", &u.id, "bot").is_none()).collect();
    players.sort_by(|a, b| a.id.cmp(&b.id));
    let line = |u: &&UserState| {
        let (creeps, levels) = own.get(u.id.as_str()).cloned().unwrap_or_default();
        let at = |n: usize| levels.iter().filter(|l| **l == n as f64).count();
        let rcl = Json::Obj((1..=8).map(|n| (n.to_string(), num(at(n)))).collect());
        object(vec![
            ("id", Json::Str(u.id.clone())),
            ("username", Json::Str(u.username.clone())),
            ("gcl", Json::Num(u.gcl)),
            ("gclLevel", Json::Num(level(u.gcl, GCL_MULTIPLY.get(), GCL_POW.get()) + 1.0)),
            ("power", Json::Num(u.power)),
            ("powerLevel", Json::Num(level(u.power, POWER_LEVEL_MULTIPLY, POWER_LEVEL_POW))),
            ("score", Json::Num(0.0)),
            ("rank", Json::Num(0.0)),
            ("creeps", num(creeps)),
            ("rooms", num(levels.len())),
            ("combinedRCL", Json::Num(levels.iter().sum())),
            ("rcl", rcl),
            ("cpu", Json::Num(u.cpu as f64)),
            ("cpuAvailable", Json::Num(u.cpu_available as f64)),
            ("lastUsedCpu", Json::Num(u.last_used_cpu as f64)),
        ])
    };
    let (all, avg) = ticks(g);
    let max = all.iter().copied().fold(0.0, f64::max);
    let min = all.iter().copied().fold(max, f64::min);
    let now = world.game_time();
    let awake = world.rooms.values().filter(|r| r.last_active + 1 >= now).count();
    object(vec![
        ("activeUsers", num(players.len())),
        ("objects", object(vec![("all", num(creeps + rooms)), ("creeps", num(creeps))])),
        ("activeRooms", num(awake)),
        ("totalRooms", num(world.meta.len())),
        ("ownedRooms", num(rooms)),
        ("gametime", Json::Num(now as f64)),
        (
            "ticks",
            object(vec![
                ("avg", Json::Num(avg)),
                ("min", Json::Num(min)),
                ("max", Json::Num(max)),
                ("maxDeviation", Json::Num(max - min)),
                ("ticks", numbers(all)),
                ("stages", object(vec![])),
            ]),
        ),
        ("users", Json::Arr(players.iter().map(line).collect())),
    ])
}

// ---------------------------------------------------------------------------
// Battles
// ---------------------------------------------------------------------------

/// The rooms where players fought since the asked time, and when they last did.
fn fights(world: &World, req: &HttpRequest) -> Vec<(String, f64)> {
    let number = |key| query_text(&req.query, key).and_then(|n| n.parse::<f64>().ok());
    let start = number("start").filter(|n| *n > 0.0).unwrap_or(world.game_time() as f64);
    let since = start - number("interval").unwrap_or(1000.0).clamp(1.0, 10_000.0);
    let time = |room: &String| db::extra(world, "rooms", room, "lastPvpTime").and_then(Val::as_f64);
    let mut all: Vec<(String, f64)> =
        world.rooms.keys().filter_map(|room| Some((room.clone(), time(room).filter(|t| *t >= since)?))).collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

/// One player's part in a battle.
#[derive(Default)]
struct Side {
    holds_room: bool,
    is_boosted: bool,
    creeps: usize,
    heal: usize,
    /// Attack, ranged attack and work parts.
    strikes: usize,
    has_power_creep: bool,
}

/// `battledetect.js` of the mod: who fights in a room, and how large it is from 0 to 6.
fn battle(g: &AppState, room: &str, last: f64) -> Option<Json> {
    let world = &g.world;
    let here = objects(world, room);
    let controller = here.iter().find(|d| is(d, "controller"));
    let owner = controller.and_then(|c| str_of(&c.obj, "user"));
    let reserver = controller.and_then(|c| c.get("reservation")).and_then(Val::as_obj).and_then(|r| str_of(r, "user"));
    let name = |id: &str| match id {
        "2" => Some("Invader"),
        "3" => Some("Source Keeper"),
        id => world.users.get(id).map(|u| u.username.as_str()).filter(|n| *n != "Screeps"),
    };
    let mut sides: BTreeMap<&str, Side> = BTreeMap::new();
    for d in here {
        let Some(user) = str_of(&d.obj, "user").filter(|u| name(u).is_some()) else { continue };
        if is(d, "powerCreep") {
            sides.entry(user).or_default().has_power_creep = true;
        }
        if !is(d, "creep") {
            continue;
        }
        let Some(Val::Arr(body)) = d.get("body") else { continue };
        let parts: Vec<(&str, bool)> =
            body.iter().filter_map(Val::as_obj).filter_map(|p| Some((str_of(p, "type")?, p.get("boost").is_some()))).collect();
        let fights = |kind: &str| matches!(kind, "attack" | "ranged_attack" | "heal" | "tough");
        if !parts.iter().any(|p| fights(p.0)) {
            continue;
        }
        let side = sides.entry(user).or_default();
        side.creeps += 1;
        side.is_boosted |= parts.iter().any(|p| fights(p.0) && p.1);
        side.heal += parts.iter().filter(|p| p.0 == "heal").count();
        side.strikes += parts.iter().filter(|p| matches!(p.0, "attack" | "ranged_attack" | "work")).count();
    }
    for holder in [owner, reserver].into_iter().flatten() {
        sides.entry(holder).or_default().holds_room = true;
    }
    let now = world.game_time() as f64;
    let is_nuked = here.iter().any(|d| is(d, "nuke") && num_of(&d.obj, "landTime").is_some_and(|t| t <= now + 120.0));
    let visitors: Vec<&DocRef> =
        here.iter().filter(|d| is(d, "powerCreep") && str_of(&d.obj, "user").and_then(|u| sides.get(u)).is_some_and(|s| !s.holds_room)).collect();
    let extra = u8::from(is_nuked || !visitors.is_empty());
    let defender = owner.or(reserver).and_then(name);
    let attackers = sides.iter().filter(|(_, s)| !s.holds_room).filter_map(|(id, _)| name(id)).map(|n| Json::Str(n.into())).collect();
    let classification = size_of(&sides, here, owner.is_some(), reserver.is_some(), extra)?;
    let creep = |d: &&DocRef| {
        let mut c = object(vec![]);
        for key in ["name", "className", "level", "powers"] {
            c.set(key, d.get(key).and_then(|v| util::json::parse(&v.to_json_string()).ok()).unwrap_or(Json::Null));
        }
        c
    };
    let core = here.iter().find(|d| is(d, "invaderCore")).and_then(|d| num_of(&d.obj, "level")).unwrap_or(0.0);
    Some(object(vec![
        ("room", Json::Str(room.into())),
        ("shard", Json::Str(shard(g).into())),
        ("classification", Json::Num(classification.into())),
        ("defender", defender.map_or(Json::Bool(false), |n| Json::Str(n.into()))),
        ("attackers", Json::Arr(attackers)),
        ("lastPvpTime", Json::Num(last)),
        ("powerCreeps", if visitors.is_empty() { list() } else { Json::Arr(visitors.iter().map(creep).collect()) }),
        ("stronghold", Json::Num(core)),
    ]))
}

fn size_of(sides: &BTreeMap<&str, Side>, here: &[DocRef], is_claimed: bool, is_reserved: bool, extra: u8) -> Option<u8> {
    if sides.len() <= 1 {
        return (extra > 0).then_some(1);
    }
    let attackers: Vec<&Side> = sides.values().filter(|s| !s.holds_room).collect();
    let is_major = |s: &&&Side| s.is_boosted && s.creeps >= 2 || s.heal >= 100;
    let squads = attackers.iter().filter(is_major).count();
    let strength: usize = attackers.iter().map(|s| s.strikes.div_ceil(25)).sum();
    if strength < 1 {
        return Some(attackers.iter().any(|s| s.has_power_creep).into());
    }
    if !is_claimed && !is_reserved {
        return Some(u8::from(squads > 0) + extra);
    }
    let count = |kind: &str| here.iter().filter(|d| is(d, kind)).count();
    let rcl = here.iter().find(|d| is(d, "controller")).and_then(|d| num_of(&d.obj, "level")).unwrap_or(0.0);
    let towers = count("tower");
    // 0 and 1 have no defence, 2 is growing, 3 is settled and 4 is fortified.
    let grown = match () {
        () if rcl == 0.0 => 0,
        () if towers == 0 => 1,
        () if rcl < 6.0 || count("storage") + count("terminal") == 0 || towers < 2 => 2,
        () if rcl < 8.0 || towers < 5 => 3,
        () => 4,
    };
    Some(extra + match (is_claimed, squads) {
        (false, 0) => 1,
        (true, 0) if grown <= 1 => 1,
        (false, _) => if attackers.len() == 1 { 2 } else { 3 },
        (true, _) if grown <= 1 => if attackers.len() == 1 { 2 } else { 3 },
        (true, 0) if grown == 2 => 2,
        (true, _) if grown == 2 => 3,
        (true, 0) => 3,
        (true, _) => (if grown == 4 { 4 } else { 3 }) + u8::from(attackers.len() > 1 || strength >= 10),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player_api::tests::{ask, join, server};

    #[test]
    fn a_new_password_needs_the_old_one_and_replaces_it() {
        let (state, _) = server();
        let token = join(&state, "Alice");
        let change = |old: &str| ask(&state, "POST", "/api/user/password", &token, &format!(r#"{{"oldPassword":"{old}","password":"new-one"}}"#)).0;
        let sign_in = |password: &str| ask(&state, "POST", "/api/auth/signin", "", &format!(r#"{{"email":"Alice","password":"{password}"}}"#)).0;
        assert_eq!(change("wrong"), 401);
        assert_eq!(sign_in("pw-Alice"), 200);
        assert_eq!(change("pw-Alice"), 200);
        assert_eq!((sign_in("pw-Alice"), sign_in("new-one")), (401, 200));
    }

    #[test]
    fn hidden_code_cannot_be_read_and_can_be_replaced() {
        let (state, _) = server();
        let token = join(&state, "Alice");
        let upload = r#"{"modules":{"main":"secret plan"}}"#;
        assert_eq!(ask(&state, "POST", "/api/user/code", &token, upload).0, 200);
        let answers = || {
            let console = ask(&state, "POST", "/api/user/console", &token, r#"{"expression":"1"}"#).0;
            let (code, body, _) = ask(&state, "GET", "/api/user/code", &token, "");
            let (_, branches, _) = ask(&state, "GET", "/api/user/branches", &token, "");
            let shown = |json: &Json| json.to_json_string().contains("secret plan");
            (console, code, shown(&body), shown(&branches))
        };
        assert_eq!(answers(), (200, 200, true, true));
        {
            let mut g = state.lock().unwrap();
            let id = g.world.users.keys().next().unwrap().clone();
            let mut user = db::user_doc(&g.world, &g.world.users[&id]);
            user.set(atom!("codeHidden"), Val::Bool(true));
            db::write(&mut g.world, "users", vec![Write::Replace(id, user)]).unwrap();
        }
        assert_eq!(answers(), (403, 403, false, false));
        assert_eq!(ask(&state, "POST", "/api/user/code", &token, upload).0, 200);
    }

    #[test]
    fn a_limited_token_does_only_what_it_was_made_for() {
        let (state, _) = server();
        let login = join(&state, "Alice");
        let wanted = r#"{"type":"selected","endpoints":{"GET /api/user/memory-segment":true},"websockets":{"console":true},"memorySegments":"3, 4"}"#;
        let (_, made, _) = ask(&state, "POST", "/api/user/auth-token", &login, wanted);
        let token = made.get("token").and_then(Json::as_str).unwrap().to_string();
        let segment = |n: u8| ask(&state, "GET", &format!("/api/user/memory-segment?segment={n}"), &token, "");
        let (status, _, next) = segment(3);
        assert_eq!((status, next), (200, token.clone()), "it must not be traded for a login that can do everything");
        assert_eq!(segment(5).0, 403);
        assert_eq!(ask(&state, "GET", "/api/user/code", &token, "").0, 403);
        let g = state.lock().unwrap();
        let (_, rights) = limited_token(&g.world, &token).unwrap();
        assert!(may_follow(rights, "user:x/console") && !may_follow(rights, "room:W1N1") && !may_follow(rights, "user:x/code"));
    }

    #[test]
    fn a_full_token_works_until_it_is_deleted() {
        let (state, _) = server();
        let login = join(&state, "Alice");
        let (_, made, _) = ask(&state, "POST", "/api/user/auth-token", &login, r#"{"description":"tools"}"#);
        let token = made.get("token").and_then(Json::as_str).unwrap().to_string();
        assert_eq!(ask(&state, "GET", "/api/user/name", &token, "").0, 200);
        let (_, all, _) = ask(&state, "GET", "/api/user/auth-token", &login, "");
        let first = all.get("tokens").and_then(Json::as_arr).unwrap()[0].clone();
        assert!(!first.to_json_string().contains(&token));
        let id = first.get("_id").and_then(Json::as_str).unwrap();
        ask(&state, "POST", "/api/user/delete-auth-token", &login, &format!(r#"{{"tokenId":"{id}"}}"#));
        assert_eq!(ask(&state, "GET", "/api/user/name", &token, "").0, 401);
    }

    #[test]
    fn the_size_of_a_battle_grows_with_the_attack_and_the_defence() {
        let side = |holds_room, strikes, heal| Side { holds_room, strikes, heal, creeps: 2, ..Default::default() };
        let size = |attack| {
            let sides = BTreeMap::from([("a", side(true, 0, 0)), ("b", attack)]);
            size_of(&sides, &[], false, true, 0)
        };
        assert_eq!(size(side(false, 0, 10)), Some(0));
        assert_eq!(size(side(false, 30, 10)), Some(1));
        assert_eq!(size(side(false, 30, 100)), Some(2));
        assert_eq!(size_of(&BTreeMap::from([("a", side(true, 9, 9))]), &[], true, false, 0), None);
    }
}
