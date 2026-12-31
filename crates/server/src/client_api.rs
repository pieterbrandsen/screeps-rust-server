//! What the game's own page asks for when a person plays by hand: building sites, orders, flags, the badge, messages,
//! the market and the overview. The answers and the refusals are those of the official server's `backend/lib/game/api`.

use crate::player_api::{is_code_hidden, login, next_token};
use crate::shared::Shared;
use crate::tools_api::{briefs, object, ok, query_text};
use crate::AppState;
use backend::http::{HttpRequest, HttpResponse};
use engine::atom;
use engine::constants::{
    construction_cost, controller_structures, CONSTRUCTION_COST_ROAD_SWAMP_RATIO, CONSTRUCTION_COST_ROAD_WALL_RATIO,
    MAX_CONSTRUCTION_SITES, TERRAIN_MASK_SWAMP, TERRAIN_MASK_WALL,
};
use engine::db::{self, Write};
use engine::doc::{Atom, DocRef, Obj, Val};
use engine::intents::UserIntents;
use engine::processor::room_orders::terrain_allows;
use engine::processor::rules;
use engine::system::{intent_names, sanitize_intent, UNSUPPORTED_INTENTS};
use engine::world::{RoomStatus, World};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use util::json::{self, Json};

type Refusal = (u16, &'static str);
type Answer = Result<Json, Refusal>;

/// The official server refuses with status 200 and an `error`; the page reads the text.
const fn no(message: &'static str) -> Refusal {
    (200, message)
}
const INVALID: Refusal = no("invalid params");
const MESSAGE_LIMIT: usize = 100 * 1024;
/// So many a player keeps, both ways together; the oldest go first.
const MESSAGES_KEPT: usize = 500;

/// What was asked, and by whom.
struct Ask<'a> {
    req: &'a HttpRequest,
    body: Option<&'a Json>,
    user: &'a str,
}

impl Ask<'_> {
    fn get(&self, key: &str) -> Option<&Json> {
        self.body.and_then(|b| b.get(key))
    }
    fn text(&self, key: &str) -> &str {
        self.get(key).and_then(Json::as_str).unwrap_or("")
    }
    fn query(&self, key: &str) -> String {
        query_text(&self.req.query, key).unwrap_or_default()
    }
    fn tile(&self) -> Result<(i32, i32), Refusal> {
        let coordinate = |key| self.get(key).and_then(Json::as_f64).filter(|n| (0.0..50.0).contains(n)).map(|n| n as i32);
        Ok((coordinate("x").ok_or(INVALID)?, coordinate("y").ok_or(INVALID)?))
    }
}

/// Answers the routes of this module, or nothing when the request is for another one.
pub fn route(req: &HttpRequest, body: Option<&Json>, state: &Arc<Shared>) -> Option<Result<HttpResponse, Refusal>> {
    let path = req.path.strip_prefix("/api/")?;
    if req.method == "GET" {
        let g = state.lock().unwrap();
        let open = Ask { req, body, user: "" };
        match path {
            "game/world-size" => return Some(Ok(ok(world_size(&g.world)))),
            "game/tick" => return Some(Ok(ok(object(vec![("tick", Json::Num(g.tick_rate_ms as f64))])))),
            "leaderboard/seasons" => return Some(Ok(ok(seasons()))),
            "leaderboard/list" => return Some(Ok(ok(object(vec![("list", list()), ("count", Json::Num(0.0)), ("users", object(vec![]))])))),
            "leaderboard/find" if !open.query("season").is_empty() => return Some(Err(no("result not found"))),
            "leaderboard/find" => return Some(Ok(ok(object(vec![("list", list())])))),
            "register/check-username" => return Some(is_free(&g.world, &open.query("username"), "invalid username")),
            "register/check-email" => return Some(is_free(&g.world, &open.query("email"), "invalid email")),
            "user/stats" => return Some(Ok(ok(object(vec![("stats", object(vec![]))])))),
            "user/rooms" => return Some(Ok(ok(object(vec![("rooms", names(rooms_of(&g.world, &open.query("id"))))])))),
            "user/badge-svg" => return Some(badge_picture(&g.world, &open)),
            _ => {}
        }
    }
    if (req.method.as_str(), path) == ("POST", "game/rooms") {
        return Some(terrain_of_rooms(body, state));
    }
    if !ROUTES.contains(&(req.method.as_str(), path)) {
        return None;
    }
    let mut g = state.lock().unwrap();
    let user = match login(req, &g) {
        Ok(user) => user,
        Err(refusal) => return Some(Err(refusal)),
    };
    let ask = Ask { req, body, user: &user };
    Some(answer(path, &ask, &mut g).map(|body| {
        let mut resp = ok(body);
        resp.headers.push(("X-Token".into(), next_token(req, &g, &user)));
        resp
    }))
}

/// The routes that need a login.
const ROUTES: &[(&str, &str)] = &[
    ("POST", "game/add-global-intent"),
    ("POST", "game/add-object-intent"),
    ("POST", "game/change-flag-color"),
    ("POST", "game/check-unique-flag-name"),
    ("POST", "game/check-unique-object-name"),
    ("POST", "game/create-construction"),
    ("POST", "game/create-invader"),
    ("POST", "game/gen-unique-flag-name"),
    ("POST", "game/gen-unique-object-name"),
    ("GET", "game/market/my-orders"),
    ("GET", "game/market/orders"),
    ("GET", "game/market/orders-index"),
    ("GET", "game/market/stats"),
    ("POST", "game/power-creeps/cancel-delete"),
    ("POST", "game/power-creeps/create"),
    ("POST", "game/power-creeps/delete"),
    ("GET", "game/power-creeps/list"),
    ("POST", "game/power-creeps/rename"),
    ("POST", "game/power-creeps/upgrade"),
    ("POST", "game/remove-flag"),
    ("POST", "game/remove-invader"),
    ("GET", "game/room-decorations"),
    ("GET", "game/room-overview"),
    ("GET", "game/room-status"),
    ("POST", "game/set-notify-when-attacked"),
    ("POST", "user/badge"),
    ("GET", "user/branches"),
    ("POST", "user/clone-branch"),
    ("GET", "user/decorations/inventory"),
    ("GET", "user/decorations/themes"),
    ("POST", "user/delete-branch"),
    ("POST", "user/email"),
    ("GET", "user/messages/index"),
    ("GET", "user/messages/list"),
    ("POST", "user/messages/mark-read"),
    ("POST", "user/messages/send"),
    ("GET", "user/messages/unread-count"),
    ("GET", "user/money-history"),
    ("POST", "user/notify-prefs"),
    ("GET", "user/overview"),
    ("GET", "user/respawn-prohibited-rooms"),
    ("POST", "user/set-active-branch"),
    ("POST", "user/set-steam-visible"),
    ("POST", "user/tutorial-done"),
    ("POST", "register/set-username"),
    ("POST", "game/power-creeps/experimentation"),
    ("GET", "user/world-start-room"),
];

fn answer(path: &str, ask: &Ask, g: &mut AppState) -> Answer {
    let world = &mut g.world;
    match path {
        "game/add-global-intent" => global_order(ask, world),
        "game/add-object-intent" => object_order(ask, world),
        "game/change-flag-color" => change_flag(ask, world),
        "game/remove-flag" => {
            world.flags.take(ask.user, ask.text("room"), ask.text("name"));
            Ok(Json::Null)
        }
        "game/check-unique-flag-name" if world.flags.is_named(ask.user, ask.text("name")) => Err(no("name exists")),
        "game/check-unique-flag-name" => Ok(Json::Null),
        "game/gen-unique-flag-name" => Ok(free_name("Flag", |name| world.flags.is_named(ask.user, name))),
        "game/check-unique-object-name" | "game/gen-unique-object-name" => spawn_name(path, ask, world),
        "game/create-construction" => create_construction(ask, world),
        "game/create-invader" => create_invader(ask, world),
        "game/remove-invader" => remove_invader(ask, world),
        "game/market/orders-index" => Ok(orders_index(world)),
        "game/market/orders" => {
            let resource = ask.query("resourceType");
            Ok(orders(world, |o| is_active(o) && str_of(o, "resourceType") == Some(&resource)))
        }
        "game/market/my-orders" => Ok(orders(world, |o| str_of(o, "user") == Some(ask.user))),
        "game/market/stats" => {
            let resource = ask.query("resourceType");
            let of_resource = |d: &Json| d.get("resourceType").and_then(Json::as_str) == Some(&resource);
            Ok(object(vec![("stats", Json::Arr(newest_first(stored(world, "market.stats"), of_resource)))]))
        }
        "game/power-creeps/list" => {
            let creeps = world.users[ask.user].power_creeps.iter().map(to_json).collect();
            Ok(object(vec![("list", Json::Arr(creeps))]))
        }
        "game/power-creeps/experimentation" => Err(no("no power resets")),
        "register/set-username" => Err(no("username already set")),
        _ if path.starts_with("game/power-creeps/") => power_creep_order(path, ask, world),
        "game/room-overview" => {
            let owner = controller_of(world, &ask.query("room")).and_then(|c| str_of(&c.obj, "user")).map(String::from);
            let owner = owner.and_then(|id| person(world, &id)).unwrap_or(Json::Null);
            Ok(object(vec![("owner", owner), ("stats", object(vec![])), ("statsMax", object(vec![])), ("totals", object(vec![]))]))
        }
        "game/room-decorations" => Ok(object(vec![("decorations", list())])),
        "user/decorations/inventory" | "user/decorations/themes" => Ok(object(vec![("list", list())])),
        "game/room-status" => room_status(ask, world),
        "game/set-notify-when-attacked" => notify_when_attacked(ask, world),
        "user/badge" => set_badge(ask, world),
        "user/branches" => Ok(branches(ask, world)),
        // A player has one branch of code, which always runs. Saying so beats losing what somebody stored in another.
        "user/clone-branch" if ask.text("newName") == world.users[ask.user].code_branch => Ok(Json::Null),
        "user/set-active-branch" if ask.text("branch") == world.users[ask.user].code_branch => Ok(Json::Null),
        "user/clone-branch" | "user/set-active-branch" | "user/delete-branch" => Err(no("this server keeps one branch of code")),
        "user/email" => set_email(ask, world),
        "user/messages/index" => Ok(message_index(ask, world)),
        "user/messages/list" => {
            let with = ask.query("respondent");
            let mut all = newest_first(stored(world, MESSAGES), |m| is_message(m, ask.user, &with));
            all.truncate(100);
            all.reverse();
            Ok(object(vec![("messages", Json::Arr(all))]))
        }
        "user/messages/unread-count" => {
            let unread = stored(world, MESSAGES).iter().filter(|m| is_unread(m, ask.user)).count();
            Ok(object(vec![("count", Json::Num(unread as f64))]))
        }
        "user/messages/send" => send_message(ask, g),
        "user/messages/mark-read" => mark_read(ask, g),
        "user/money-history" => Ok(money_history(ask, world)),
        "user/notify-prefs" => Ok(notify_prefs(ask, world)),
        "user/overview" => Ok(object(vec![
            ("rooms", names(rooms_of(world, ask.user))),
            ("stats", object(vec![])),
            ("totals", object(vec![])),
            ("gametimes", list()),
        ])),
        "user/respawn-prohibited-rooms" => Ok(object(vec![("rooms", list())])),
        "user/world-start-room" => {
            let room = rooms_of(world, ask.user).into_iter().next().or_else(|| start_room(world)).unwrap_or_default();
            Ok(object(vec![("room", names(vec![room]))]))
        }
        _ => Ok(Json::Null),
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

pub fn list() -> Json {
    Json::Arr(Vec::new())
}

fn names(all: Vec<String>) -> Json {
    Json::Arr(all.into_iter().map(Json::Str).collect())
}

pub fn to_json(doc: &Obj) -> Json {
    json::parse(&doc.to_json_string()).unwrap_or(Json::Null)
}

pub fn str_of<'a>(o: &'a Obj, key: &str) -> Option<&'a str> {
    o.get(key).and_then(Val::as_str)
}

pub fn num_of(o: &Obj, key: &str) -> Option<f64> {
    o.get(key).and_then(Val::as_f64)
}

pub fn objects<'a>(world: &'a World, room: &str) -> &'a [DocRef] {
    world.rooms.get(room).map_or(&[], |r| &r.objects)
}

fn every_object(world: &World) -> impl Iterator<Item = &DocRef> {
    world.rooms.values().flat_map(|r| &r.objects)
}

fn controller_of<'a>(world: &'a World, room: &str) -> Option<&'a DocRef> {
    objects(world, room).iter().find(|d| str_of(&d.obj, "type") == Some("controller"))
}

fn find_object<'a>(world: &'a World, id: &str) -> Option<&'a DocRef> {
    objects(world, world.index.object_room.get(id)?).iter().find(|d| d.id() == Some(id))
}

/// A player's rooms, the highest level first.
fn rooms_of(world: &World, user: &str) -> Vec<String> {
    let own = |d: &&DocRef| str_of(&d.obj, "type") == Some("controller") && str_of(&d.obj, "user") == Some(user);
    let mut rooms: Vec<(f64, &str)> =
        every_object(world).filter(own).filter_map(|d| Some((-num_of(&d.obj, "level").unwrap_or(0.0), str_of(&d.obj, "room")?))).collect();
    rooms.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(b.1)));
    rooms.into_iter().map(|(_, room)| room.to_string()).collect()
}

/// The free room nearest the middle of the world. The official server names W5N5, which not every world has.
fn start_room(world: &World) -> Option<String> {
    let is_free = |name: &&String| {
        let open = world.meta.index_of(name).is_some_and(|i| world.meta.statuses[i] == RoomStatus::Normal);
        open && controller_of(world, name).is_some_and(|c| str_of(&c.obj, "user").is_none())
    };
    let far = |name: &String| engine::common::room_name_to_xy(name).map_or(i32::MAX, |(x, y)| x * x + y * y);
    world.meta.names.iter().filter(is_free).min_by_key(|name| (far(name), name.to_string())).cloned()
}

fn person(world: &World, id: &str) -> Option<Json> {
    let mut found = briefs(world, &BTreeSet::from([id.to_string()]));
    found.get_mut(id).map(|user| std::mem::replace(user, Json::Null))
}

/// The room a person wants to change something in.
fn open_room<'a>(world: &World, room: &'a str) -> Result<&'a str, Refusal> {
    let i = world.meta.index_of(room).ok_or(no("invalid room"))?;
    let opens = world.meta.open_times[i].is_some_and(|time| time as f64 > world.policy.vclock.now_ms() as f64);
    if world.meta.statuses[i] != RoomStatus::Normal || opens {
        return Err(no("out of borders"));
    }
    Ok(room)
}

fn store(world: &mut World, collection: &str, writes: Vec<Write>) -> Result<Vec<Obj>, Refusal> {
    db::write(world, collection, writes).map_err(|e| {
        eprintln!("warning: a change from the game's page was not stored: {e}");
        no("not stored")
    })
}

fn stored(world: &mut World, collection: &str) -> Vec<Json> {
    match json::parse(&db::docs(world, collection)) {
        Ok(Json::Arr(all)) => all,
        _ => Vec::new(),
    }
}

fn newest_first(all: Vec<Json>, wanted: impl Fn(&Json) -> bool) -> Vec<Json> {
    let date = |d: &Json| d.get("date").and_then(Json::as_f64).unwrap_or(0.0);
    let mut all: Vec<Json> = all.into_iter().filter(wanted).collect();
    // What was stored last is first among those of one moment.
    all.reverse();
    all.sort_by(|a, b| date(b).total_cmp(&date(a)));
    all
}

fn free_name(base: &str, is_taken: impl Fn(&str) -> bool) -> Json {
    let name = (1..).map(|n| format!("{base}{n}")).find(|name| !is_taken(name)).unwrap_or_default();
    object(vec![("name", Json::Str(name))])
}

pub fn doc(fields: Vec<(&str, Val)>) -> Obj {
    let mut out = Obj::new();
    for (key, val) in fields {
        out.set(Atom::new(key), val);
    }
    out
}

// ---------------------------------------------------------------------------
// The world
// ---------------------------------------------------------------------------

fn world_size(world: &World) -> Json {
    // `calcWorldSize` of the official server.
    let far = |at: fn((i32, i32)) -> i32| {
        let all = world.meta.names.iter().filter_map(|n| engine::common::room_name_to_xy(n)).map(at);
        all.clone().max().unwrap_or(0) - all.min().unwrap_or(0) + 1
    };
    let size = Json::Num(far(|p| p.0).max(far(|p| p.1)) as f64);
    object(vec![("width", size.clone()), ("height", size)])
}

fn seasons() -> Json {
    let empty = |id: &str| object(vec![("_id", Json::Str(id.into())), ("name", Json::Str("—".into()))]);
    object(vec![("seasons", Json::Arr(vec![empty("empty1"), empty("empty2")]))])
}

fn is_free(world: &World, name: &str, missing: &'static str) -> Result<HttpResponse, Refusal> {
    let is = |other: &str| other.eq_ignore_ascii_case(name);
    if name.is_empty() {
        return Err(no(missing));
    }
    if world.users.values().any(|u| is(&u.username) || u.email.as_deref().is_some_and(is)) {
        return Err(no("exists"));
    }
    Ok(ok(Json::Null))
}

/// The terrain of the rooms on somebody's map. Writing it out takes a while, so the lock is not held for it.
fn terrain_of_rooms(body: Option<&Json>, state: &Arc<Shared>) -> Result<HttpResponse, Refusal> {
    let asked = body.and_then(|b| b.get("rooms")).and_then(Json::as_arr).ok_or(INVALID)?;
    let terrain = state.lock().unwrap().world.terrain.clone();
    let asked: BTreeSet<&str> = asked.iter().filter_map(Json::as_str).collect();
    let found = asked.into_iter().filter_map(|room| {
        let digits = terrain.get(room)?.to_digits_string();
        Some(object(vec![("room", Json::Str(room.into())), ("terrain", Json::Str(digits)), ("type", Json::Str("terrain".into()))]))
    });
    Ok(ok(object(vec![("rooms", Json::Arr(found.collect()))])))
}

fn room_status(ask: &Ask, world: &World) -> Answer {
    let Some(i) = world.meta.index_of(&ask.query("room")) else { return Ok(object(vec![("room", object(vec![]))])) };
    let is_open = world.meta.statuses[i] == RoomStatus::Normal;
    let mut room = object(vec![("status", Json::Str(if is_open { "normal" } else { "out of borders" }.into()))]);
    for (key, times) in [("novice", &world.meta.novice), ("respawnArea", &world.meta.respawn_area), ("openTime", &world.meta.open_times)] {
        if let Some(time) = times[i] {
            room.set(key, Json::Num(time as f64));
        }
    }
    Ok(object(vec![("room", room)]))
}

fn spawn_name(path: &str, ask: &Ask, world: &World) -> Answer {
    if ask.text("type") != "spawn" {
        return Err(INVALID);
    }
    let taken: BTreeSet<&str> = every_object(world)
        .filter(|d| str_of(&d.obj, "user") == Some(ask.user))
        .filter(|d| matches!(str_of(&d.obj, "type"), Some("spawn" | "constructionSite")))
        .filter_map(|d| str_of(&d.obj, "name"))
        .collect();
    if path.contains("gen-") {
        return Ok(free_name("Spawn", |name| taken.contains(name)));
    }
    if ask.text("name").is_empty() {
        return Err(INVALID);
    }
    if taken.contains(ask.text("name")) { Err(no("name exists")) } else { Ok(Json::Null) }
}

fn create_construction(ask: &Ask, world: &mut World) -> Answer {
    let (x, y) = ask.tile()?;
    let (kind, name) = (ask.text("structureType"), ask.text("name"));
    let mut cost = construction_cost(kind).ok_or(INVALID)?;
    if name.encode_utf16().count() > 50 || kind == "spawn" && name.is_empty() {
        return Err(INVALID);
    }
    let room = open_room(world, ask.text("room"))?;
    let terrain = world.terrain.get(room).ok_or(no("invalid room"))?.clone();
    let here = |d: &&DocRef| num_of(&d.obj, "x") == Some(x as f64) && num_of(&d.obj, "y") == Some(y as f64);
    let types: Vec<&str> = objects(world, room).iter().filter(here).filter_map(|d| str_of(&d.obj, "type")).collect();
    let is_blocked = match kind {
        "extractor" => !types.contains(&"mineral") || types.contains(&"extractor") || types.contains(&"constructionSite"),
        _ => {
            types.iter().any(|t| *t == kind || *t == "constructionSite")
                || !matches!(kind, "rampart" | "road") && types.iter().any(|t| !matches!(*t, "rampart" | "road") && construction_cost(t).is_some())
        }
    };
    if !(1..49).contains(&x) || !(1..49).contains(&y) || is_blocked || !terrain_allows(&terrain, kind, x, y) {
        return Err(no("invalid location"));
    }
    let mut level = 0;
    if let Some(controller) = controller_of(world, room) {
        let reserver = controller.get("reservation").and_then(Val::as_obj).and_then(|r| str_of(r, "user"));
        let owner = str_of(&controller.obj, "user");
        if owner.or(reserver).is_some_and(|holder| holder != ask.user) {
            return Err(no("not a controller owner"));
        }
        level = owner.and(num_of(&controller.obj, "level")).unwrap_or(0.0) as u8;
    }
    let is_kind = |d: &&DocRef| {
        let is = str_of(&d.obj, "type");
        is == Some(kind) || is == Some("constructionSite") && str_of(&d.obj, "structureType") == Some(kind)
    };
    if objects(world, room).iter().filter(is_kind).count() >= controller_structures(kind, level) {
        return Err(no("RCL not enough"));
    }
    let own_site = |d: &&DocRef| str_of(&d.obj, "type") == Some("constructionSite") && str_of(&d.obj, "user") == Some(ask.user);
    if every_object(world).filter(own_site).count() >= MAX_CONSTRUCTION_SITES.get() {
        return Err(no("too many"));
    }
    if kind == "road" {
        let ground = terrain.at(x as usize, y as usize);
        cost *= if ground & TERRAIN_MASK_SWAMP != 0 { CONSTRUCTION_COST_ROAD_SWAMP_RATIO } else { 1.0 };
        cost *= if ground & TERRAIN_MASK_WALL != 0 { CONSTRUCTION_COST_ROAD_WALL_RATIO } else { 1.0 };
    }
    let mut site = doc(vec![
        ("type", Val::str("constructionSite")),
        ("room", Val::str(room)),
        ("x", Val::Num(x as f64)),
        ("y", Val::Num(y as f64)),
        ("structureType", Val::str(kind)),
        ("user", Val::str(ask.user)),
        ("progress", Val::Num(0.0)),
        ("progressTotal", Val::Num(cost)),
    ]);
    if !name.is_empty() {
        site.set(atom!("name"), Val::str(name));
    }
    let made = store(world, "rooms.objects", vec![Write::Insert(site)])?;
    db::wake_room(world, room);
    let id = made.first().and_then(|d| str_of(d, "_id")).unwrap_or("").to_string();
    Ok(object(vec![("_id", Json::Str(id))]))
}

/// The order's fields the game knows, for each of what may be one order or a list.
fn clean_orders(name: &str, given: Option<&Json>) -> Result<Vec<Obj>, Refusal> {
    if !intent_names().contains(&name) || UNSUPPORTED_INTENTS.contains(&name) {
        return Err(INVALID);
    }
    let one = |order: &Json| match Val::from_json(order) {
        Val::Obj(order) => Ok(sanitize_intent(name, &order, &HashMap::new())),
        _ => Err(INVALID),
    };
    match given {
        Some(Json::Arr(all)) if all.len() <= 100 => all.iter().map(one).collect(),
        Some(order @ Json::Obj(_)) => Ok(vec![one(order)?]),
        None | Some(Json::Null) => Ok(vec![Obj::new()]),
        _ => Err(INVALID),
    }
}

/// An order a person gives by hand. It is carried out in the next tick, beside those of the player's code.
fn object_order(ask: &Ask, world: &mut World) -> Answer {
    let (name, target) = (ask.text("name"), ask.text("_id"));
    let room = open_room(world, ask.text("room"))?;
    if name == "activateSafeMode" {
        let now = world.game_time() as f64;
        let is_safe = |d: &DocRef| str_of(&d.obj, "user") == Some(ask.user) && num_of(&d.obj, "safeMode").is_some_and(|t| t > now);
        if every_object(world).any(is_safe) {
            return Err(no("safe mode active already"));
        }
    }
    let orders = clean_orders(name, ask.get("intent"))?;
    if target != "room" && world.index.object_room.get(target).map(String::as_str) != Some(room) {
        return Err(no("invalid object"));
    }
    let given = orders_of(world, ask.user)?;
    if target == "room" {
        given.rooms.entry(room.to_string()).or_default().entry(name.to_string()).or_default().extend(orders);
    } else if let Some(order) = orders.into_iter().next() {
        given.objects.of(target).insert(name.to_string(), order);
    }
    db::wake_room(world, room);
    Ok(Json::Null)
}

/// Where a player's orders by hand wait for the next tick. A paused game must not pile them up.
fn orders_of<'a>(world: &'a mut World, user: &str) -> Result<&'a mut UserIntents, Refusal> {
    const WAITING: usize = 1000;
    let given = world.manual_orders.entry(user.to_string()).or_default();
    if given.billable_count() >= WAITING { Err(no("too many orders are waiting")) } else { Ok(given) }
}

fn give_global(world: &mut World, user: &str, name: &str, orders: Vec<Obj>) -> Answer {
    orders_of(world, user)?.global.entry(name.to_string()).or_default().extend(orders);
    Ok(Json::Null)
}

fn global_order(ask: &Ask, world: &mut World) -> Answer {
    let orders = clean_orders(ask.text("name"), ask.get("intent"))?;
    give_global(world, ask.user, ask.text("name"), orders)
}

fn power_creep_order(path: &str, ask: &Ask, world: &mut World) -> Answer {
    let text = |key| Val::str(ask.text(key));
    if path.ends_with("/create") {
        return give_global(world, ask.user, "createPowerCreep", vec![doc(vec![("name", text("name")), ("className", text("className"))])]);
    }
    let of_player = &world.users[ask.user].power_creeps;
    let creep = of_player.iter().find(|c| str_of(c, "_id") == Some(ask.text("id"))).ok_or(no("invalid id"))?;
    let (name, orders) = match path {
        "game/power-creeps/rename" => ("renamePowerCreep", vec![doc(vec![("id", text("id")), ("name", text("name"))])]),
        "game/power-creeps/upgrade" => {
            // The page sends the levels it wants; the game takes one level an order.
            let wanted = ask.get("powers").and_then(Json::as_obj).ok_or(INVALID)?;
            let level = |power: &str| {
                let known = creep.get("powers").and_then(Val::as_obj).and_then(|p| p.get(power)).and_then(Val::as_obj);
                known.and_then(|p| num_of(p, "level")).unwrap_or(0.0)
            };
            let mut missing: Vec<(u32, f64, f64)> = Vec::new();
            for (power, to) in wanted {
                let to = to.as_f64().filter(|to| to.fract() == 0.0 && (0.0..=5.0).contains(to)).ok_or(INVALID)?;
                let has = level(power);
                if to < has {
                    return Err(no("cannot downgrade power"));
                }
                missing.push((power.parse().map_err(|_| INVALID)?, has, to));
            }
            // Each level asks for a creep of some level, so the order in which they are given counts.
            let mut own = num_of(creep, "level").unwrap_or(0.0);
            let mut orders = Vec::new();
            while missing.iter().any(|(_, has, to)| has < to) {
                let fits = |m: &&mut (u32, f64, f64)| m.1 < m.2 && rules::power(m.0, "level", m.1 + 1.0).is_some_and(|need| need <= own);
                let next = missing.iter_mut().find(fits).ok_or(no("powers set is not valid"))?;
                next.1 += 1.0;
                own += 1.0;
                orders.push(doc(vec![("id", text("id")), ("power", Val::Num(next.0.into()))]));
            }
            ("upgradePowerCreep", orders)
        }
        _ => {
            let cancel = Val::Bool(path.ends_with("cancel-delete"));
            ("deletePowerCreep", vec![doc(vec![("id", text("id")), ("cancel", cancel)])])
        }
    };
    give_global(world, ask.user, name, orders)
}

fn change_flag(ask: &Ask, world: &mut World) -> Answer {
    let color = |key| ask.get(key).and_then(Json::as_f64).filter(|n| n.fract() == 0.0 && (1.0..=10.0).contains(n)).map(|n| n as u8);
    let (first, second) = (color("color").ok_or(INVALID)?, color("secondaryColor").ok_or(INVALID)?);
    world.flags.recolor(ask.user, ask.text("room"), ask.text("name"), first, second);
    Ok(Json::Null)
}

fn notify_when_attacked(ask: &Ask, world: &mut World) -> Answer {
    let found = find_object(world, ask.text("_id")).ok_or(no("invalid object"))?;
    let room = str_of(&found.obj, "room").unwrap_or("");
    match str_of(&found.obj, "user") {
        Some(owner) if owner == ask.user => {}
        Some(_) => return Err(no("not owner")),
        None if controller_of(world, room).and_then(|c| str_of(&c.obj, "user")) == Some(ask.user) => {}
        None => return Err(no("not controller owner")),
    }
    let mut changed = found.obj.clone();
    changed.set(atom!("notifyWhenAttacked"), Val::Bool(ask.get("enabled").and_then(Json::as_bool).unwrap_or(false)));
    store(world, "rooms.objects", vec![Write::Replace(ask.text("_id").to_string(), changed)])?;
    Ok(Json::Null)
}

/// Bodies of the invaders a player can call to their own room, as counts in the official order.
fn invader_body(name: &str) -> Option<&'static [(&'static str, usize)]> {
    Some(match name {
        "bigHealer" => &[("move", 24), ("heal", 25), ("move", 1)],
        "bigRanged" => &[("tough", 6), ("move", 24), ("ranged_attack", 18), ("work", 1), ("move", 1)],
        "bigMelee" => &[("tough", 16), ("move", 24), ("ranged_attack", 3), ("work", 4), ("attack", 2), ("move", 1)],
        "smallHealer" => &[("move", 4), ("heal", 5), ("move", 1)],
        "smallRanged" => &[("tough", 2), ("move", 4), ("ranged_attack", 3), ("move", 1)],
        "smallMelee" => &[("tough", 2), ("move", 4), ("ranged_attack", 1), ("work", 1), ("attack", 1), ("move", 1)],
        _ => return None,
    })
}

fn create_invader(ask: &Ask, world: &mut World) -> Answer {
    let (x, y) = ask.tile()?;
    let room = open_room(world, ask.text("room"))?;
    let owners: Vec<&str> =
        objects(world, room).iter().filter(|d| str_of(&d.obj, "type") == Some("creep")).filter_map(|d| str_of(&d.obj, "user")).collect();
    if owners.iter().filter(|o| **o == "2").count() >= 5 {
        return Err(no("too many invaders exist"));
    }
    if owners.iter().any(|o| *o != "2" && *o != ask.user) {
        return Err(no("hostiles present"));
    }
    let holds = |c: &DocRef| {
        let reserver = c.get("reservation").and_then(Val::as_obj).and_then(|r| str_of(r, "user"));
        str_of(&c.obj, "user") == Some(ask.user) || reserver == Some(ask.user)
    };
    if !controller_of(world, room).is_some_and(holds) {
        return Err(no("not owned"));
    }
    let parts = invader_body(&format!("{}{}", ask.text("size"), ask.text("type"))).ok_or(INVALID)?;
    let is_boosted = ask.get("boosted").and_then(Json::as_bool) == Some(true);
    let mut body = Vec::new();
    for (kind, count) in parts {
        for _ in 0..*count {
            let mut part = doc(vec![("type", Val::str(*kind)), ("hits", Val::Num(100.0))]);
            let boost = match *kind {
                "heal" => "LO",
                "ranged_attack" => "KO",
                "work" => "ZH",
                "attack" => "UH",
                _ => "",
            };
            if is_boosted && !boost.is_empty() {
                part.set(atom!("boost"), Val::str(boost));
            }
            body.push(Val::Obj(part));
        }
    }
    let hits = body.len() as f64 * 100.0;
    let id = world.ids.next_id().to_string();
    let creep = doc(vec![
        ("_id", Val::str(id.as_str())),
        ("type", Val::str("creep")),
        ("user", Val::str("2")),
        ("body", Val::Arr(body.into())),
        ("hits", Val::Num(hits)),
        ("hitsMax", Val::Num(hits)),
        ("ageTime", Val::Num(world.game_time() as f64 + 1500.0)),
        ("x", Val::Num(x as f64)),
        ("y", Val::Num(y as f64)),
        ("room", Val::str(room)),
        ("fatigue", Val::Num(0.0)),
        ("store", Val::Obj(Obj::new())),
        ("storeCapacity", Val::Num(0.0)),
        ("name", Val::str(format!("invader_{room}_{}", &id[id.len() - 4..]))),
        ("userSummoned", Val::str(ask.user)),
    ]);
    store(world, "rooms.objects", vec![Write::Insert(creep)])?;
    db::wake_room(world, room);
    Ok(Json::Null)
}

fn remove_invader(ask: &Ask, world: &mut World) -> Answer {
    let id = ask.text("_id");
    if find_object(world, id).and_then(|d| str_of(&d.obj, "userSummoned")) != Some(ask.user) {
        return Err(no("invalid object"));
    }
    store(world, "rooms.objects", vec![Write::Remove(id.to_string())])?;
    Ok(Json::Null)
}

// ---------------------------------------------------------------------------
// The market
// ---------------------------------------------------------------------------

fn is_active(order: &Obj) -> bool {
    order.get("active").and_then(Val::as_bool) == Some(true)
}

/// Prices are kept in thousandths of a credit.
fn orders(world: &World, wanted: impl Fn(&Obj) -> bool) -> Json {
    let all = world.market.orders.iter().filter(|d| wanted(&d.obj)).map(|d| {
        let mut order = to_json(&d.obj);
        order.set("price", Json::Num(num_of(&d.obj, "price").unwrap_or(0.0) / 1000.0));
        order
    });
    object(vec![("list", Json::Arr(all.collect()))])
}

fn orders_index(world: &World) -> Json {
    let mut counts: BTreeMap<&str, (f64, f64)> = BTreeMap::new();
    for order in world.market.orders.iter().map(|d| &d.obj).filter(|o| is_active(o)) {
        let (buying, selling) = counts.entry(str_of(order, "resourceType").unwrap_or("")).or_default();
        match str_of(order, "type") {
            Some("buy") => *buying += 1.0,
            _ => *selling += 1.0,
        }
    }
    let line = |(resource, (buying, selling)): (&str, (f64, f64))| {
        object(vec![
            ("_id", Json::Str(resource.into())),
            ("count", Json::Num(buying + selling)),
            ("buying", Json::Num(buying)),
            ("selling", Json::Num(selling)),
        ])
    };
    object(vec![("list", Json::Arr(counts.into_iter().map(line).collect()))])
}

// ---------------------------------------------------------------------------
// The player
// ---------------------------------------------------------------------------

fn is_color(color: &str) -> bool {
    let hex = color.strip_prefix('#').unwrap_or("");
    hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn set_badge(ask: &Ask, world: &mut World) -> Answer {
    let given = ask.get("badge").filter(|b| b.as_obj().is_some()).ok_or(INVALID)?;
    let number = |key| match given.get(key) {
        Some(Json::Str(text)) => text.trim().parse().ok(),
        other => other.and_then(Json::as_f64),
    };
    let param = number("param").filter(|p: &f64| (-100.0..=100.0).contains(p)).ok_or(INVALID)?;
    let color = |key| given.get(key).and_then(Json::as_str).filter(|c| is_color(c)).map(Val::str).ok_or(INVALID);
    let kind = match given.get("type") {
        Some(Json::Num(n)) if n.fract() == 0.0 && (1.0..=24.0).contains(n) => Val::Num(*n),
        Some(own @ Json::Obj(_)) if db::extra(world, "users", ask.user, "customBadge").is_some_and(|b| b.to_json_string() == Val::from_json(own).to_json_string()) => Val::from_json(own),
        _ => return Err(INVALID),
    };
    let badge = doc(vec![
        ("type", kind),
        ("color1", color("color1")?),
        ("color2", color("color2")?),
        ("color3", color("color3")?),
        ("param", Val::Num(param)),
        ("flip", Val::Bool(given.get("flip").and_then(Json::as_bool).unwrap_or(false))),
    ]);
    if let Some(user) = world.users.get_mut(ask.user) {
        user.badge = Some(badge);
    }
    world.publish_view();
    Ok(Json::Null)
}

fn badge_picture(world: &World, ask: &Ask) -> Result<HttpResponse, Refusal> {
    let name = ask.query("username");
    let user = world.users.values().find(|u| u.username.eq_ignore_ascii_case(&name)).ok_or((404, "not found"))?;
    let drawn = user.badge.as_ref().and_then(|b| backend::badge::get_badge_svg(&to_json(b), ask.query("border") == "1"));
    let svg = drawn.unwrap_or_else(|| r#"<svg xmlns="http://www.w3.org/2000/svg"></svg>"#.into());
    Ok(HttpResponse::text(200, "image/svg+xml; charset=utf-8", svg.into_bytes()))
}

fn branches(ask: &Ask, world: &World) -> Json {
    let user = &world.users[ask.user];
    let mut modules = String::from("{}");
    if !is_code_hidden(world, ask.user) {
        modules.clear();
        engine::runner::write_modules_json(&user.code_modules, &mut modules);
    }
    let branch = object(vec![
        ("_id", Json::Str(format!("code-{}", user.id))),
        ("branch", Json::Str(user.code_branch.clone())),
        ("activeWorld", Json::Bool(true)),
        ("activeSim", Json::Bool(true)),
        ("modules", json::parse(&modules).unwrap_or(Json::Null)),
        ("timestamp", Json::Num(user.code_timestamp as f64)),
    ]);
    object(vec![("list", Json::Arr(vec![branch]))])
}

fn set_email(ask: &Ask, world: &mut World) -> Answer {
    let email = ask.text("email").to_lowercase();
    let is_word = |c: char| c.is_ascii_alphanumeric() || "_-.+&".contains(c);
    let is_valid = email.split_once('@').is_some_and(|(name, host)| {
        let ends_well = host.rsplit_once('.').is_some_and(|(site, end)| !site.is_empty() && end.len() >= 2);
        !name.is_empty() && ends_well && name.chars().chain(host.chars()).all(is_word)
    });
    if !is_valid {
        return Err(no("invalid email"));
    }
    if world.users.values().any(|u| u.email.as_deref() == Some(&email)) {
        return Err(no("email already exists"));
    }
    if let Some(user) = world.users.get_mut(ask.user) {
        user.email = Some(email);
    }
    Ok(Json::Null)
}

fn notify_prefs(ask: &Ask, world: &mut World) -> Json {
    const EVERY: [f64; 9] = [5.0, 10.0, 30.0, 60.0, 180.0, 360.0, 720.0, 1440.0, 4320.0];
    let Some(user) = world.users.get_mut(ask.user) else { return Json::Null };
    for key in ["disabled", "disabledOnMessages", "sendOnline"] {
        if let Some(on) = ask.get(key) {
            user.notify_prefs.set(Atom::new(key), Val::Bool(!matches!(on, Json::Bool(false) | Json::Null)));
        }
    }
    for (key, more) in [("interval", &[][..]), ("errorsInterval", &[0.0, 100_000.0][..])] {
        if let Some(n) = ask.get(key).and_then(Json::as_f64).filter(|n| EVERY.contains(n) || more.contains(n)) {
            user.notify_prefs.set(Atom::new(key), Val::Num(n));
        }
    }
    Json::Null
}

fn money_history(ask: &Ask, world: &mut World) -> Json {
    const PAGE: usize = 20;
    let page = ask.query("page").parse::<usize>().unwrap_or(0).min(100_000);
    let all = newest_first(stored(world, "users.money"), |d| d.get("user").and_then(Json::as_str) == Some(ask.user));
    let has_more = all.len() > (page + 1) * PAGE;
    let part = all.into_iter().skip(page * PAGE).take(PAGE).collect();
    object(vec![("page", Json::Num(page as f64)), ("list", Json::Arr(part)), ("hasMore", Json::Bool(has_more))])
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

const MESSAGES: &str = "users.messages";

fn is_from(message: &Json, key: &str, id: &str) -> bool {
    message.get(key).and_then(Json::as_str) == Some(id)
}

fn is_message(message: &Json, user: &str, respondent: &str) -> bool {
    is_from(message, "user", user) && is_from(message, "respondent", respondent)
}

fn is_unread(message: &Json, user: &str) -> bool {
    is_from(message, "user", user) && is_from(message, "type", "in") && message.get("unread") == Some(&Json::Bool(true))
}

/// The last message with each other player. The official server means to do this too, but compares with the wrong id and
/// sends every message as a line of its own.
fn message_index(ask: &Ask, world: &mut World) -> Json {
    let mut lines: Vec<Json> = Vec::new();
    let mut ids = BTreeSet::new();
    for message in newest_first(stored(world, MESSAGES), |m| is_from(m, "user", ask.user)) {
        let with = message.get("respondent").and_then(Json::as_str).unwrap_or("").to_string();
        if ids.insert(with.clone()) {
            lines.push(object(vec![("_id", Json::Str(with)), ("message", message)]));
        }
    }
    object(vec![("messages", Json::Arr(lines)), ("users", briefs(world, &ids))])
}

fn send_message(ask: &Ask, g: &mut AppState) -> Answer {
    let (text, to) = (ask.text("text"), ask.text("respondent"));
    if ask.get("text").and_then(Json::as_str).is_none() || text.len() > MESSAGE_LIMIT {
        return Err(no("text too long"));
    }
    if !g.world.users.contains_key(to) {
        return Err(no("invalid respondent"));
    }
    let date = Val::Num(g.world.policy.vclock.now_ms() as f64);
    let message = |user: &str, respondent: &str, way: &str| {
        doc(vec![
            ("user", Val::str(user)),
            ("respondent", Val::str(respondent)),
            ("date", date.clone()),
            ("type", Val::str(way)),
            ("text", Val::str(text)),
            ("unread", Val::Bool(true)),
        ])
    };
    let sent = store(&mut g.world, MESSAGES, vec![Write::Insert(message(ask.user, to, "out"))])?.remove(0);
    let mut incoming = message(to, ask.user, "in");
    incoming.set(atom!("outMessage"), sent.get("_id").cloned().unwrap_or(Val::Null));
    let incoming = store(&mut g.world, MESSAGES, vec![Write::Insert(incoming)])?.remove(0);
    for user in [ask.user, to] {
        let old = newest_first(stored(&mut g.world, MESSAGES), |m| is_from(m, "user", user)).split_off_after(MESSAGES_KEPT);
        store(&mut g.world, MESSAGES, old.into_iter().map(Write::Remove).collect())?;
    }
    let news = |message: &Obj| format!(r#"{{"message":{}}}"#, message.to_json_string());
    g.broadcaster.send_own(ask.user, &format!("message:{to}"), &news(&sent));
    g.broadcaster.send_own(to, &format!("message:{}", ask.user), &news(&incoming));
    g.broadcaster.send_own(to, "newMessage", &news(&incoming));
    Ok(Json::Null)
}

trait SplitOffAfter {
    fn split_off_after(self, kept: usize) -> Vec<String>;
}

impl SplitOffAfter for Vec<Json> {
    /// The ids of what comes after the first `kept`.
    fn split_off_after(self, kept: usize) -> Vec<String> {
        self.into_iter().skip(kept).filter_map(|m| m.get("_id").and_then(Json::as_str).map(String::from)).collect()
    }
}

fn mark_read(ask: &Ask, g: &mut AppState) -> Answer {
    let all = stored(&mut g.world, MESSAGES);
    let with_id = |id: &str| all.iter().find(|m| is_from(m, "_id", id));
    let is_own = |m: &&Json| is_from(m, "user", ask.user) && is_from(m, "type", "in");
    let message = with_id(ask.text("id")).filter(is_own).ok_or(no("invalid id"))?;
    let other = with_id(message.get("outMessage").and_then(Json::as_str).unwrap_or(""));
    for m in [Some(message), other].into_iter().flatten() {
        let Val::Obj(mut read) = Val::from_json(m) else { continue };
        read.set(atom!("unread"), Val::Bool(false));
        let (id, user, with) = (str_of(&read, "_id"), str_of(&read, "user"), str_of(&read, "respondent"));
        let (Some(id), Some(user), Some(with)) = (id.map(String::from), user.map(String::from), with.map(String::from)) else { continue };
        store(&mut g.world, MESSAGES, vec![Write::Replace(id.clone(), read)])?;
        let news = object(vec![("message", object(vec![("_id", Json::Str(id)), ("unread", Json::Bool(false))]))]);
        g.broadcaster.send_own(&user, &format!("message:{with}"), &news.to_json_string());
    }
    Ok(Json::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player_api::tests::{ask, free_tile, join, server};

    type Server = Arc<Shared>;

    /// Somebody with a first spawn, and their room.
    fn settled() -> (Server, String, String) {
        let (state, room) = server();
        let token = join(&state, "Alice");
        let (x, y) = free_tile(&state, &room);
        let spawn = format!(r#"{{"room":"{room}","x":{x},"y":{y},"name":"Spawn1"}}"#);
        assert_eq!(ask(&state, "POST", "/api/game/place-spawn", &token, &spawn).0, 200);
        (state, room, token)
    }

    fn post(state: &Server, path: &str, token: &str, body: &str) -> Json {
        let (status, answer, _) = ask(state, "POST", path, token, body);
        assert_eq!(status, 200, "{path}");
        answer
    }

    fn get(state: &Server, path: &str, token: &str) -> Json {
        let (status, answer, _) = ask(state, "GET", path, token, "");
        assert_eq!(status, 200, "{path}");
        answer
    }

    fn refusal(answer: &Json) -> &str {
        answer.get("error").and_then(Json::as_str).unwrap_or("")
    }

    fn step(state: &Server) {
        let mut engine = engine::tick::TickEngine::new(1, None);
        engine.step(&mut state.lock().unwrap().world, Vec::new(), |_, job| engine::runner::RunOutput {
            user_id: job.user_id.clone(),
            ..Default::default()
        });
    }

    #[test]
    fn a_badge_is_kept_and_a_wrong_one_is_refused() {
        let (state, _, token) = settled();
        let badge = r##"{"badge":{"type":5,"color1":"#ff0000","color2":"#00ff00","color3":"#0000ff","param":10,"flip":true}}"##;
        let own = |token: &str| get(&state, "/api/auth/me", token).get("badge").cloned();
        assert!(own(&token).is_none());
        assert_eq!(refusal(&post(&state, "/api/user/badge", &token, badge)), "");
        assert_eq!(own(&token).and_then(|b| b.get("type").and_then(Json::as_f64)), Some(5.0), "the client asks a player without one to make it");
        let found = get(&state, "/api/user/find?username=alice", "");
        assert_eq!(found.get("user").and_then(|u| u.get("badge")).and_then(|b| b.get("type")).and_then(Json::as_f64), Some(5.0));
        for wrong in [badge.replace("\"type\":5", "\"type\":25"), badge.replace("#ff0000", "red"), badge.replace(":10", ":101")] {
            assert_eq!(refusal(&post(&state, "/api/user/badge", &token, &wrong)), "invalid params");
        }
        assert_eq!(ask(&state, "POST", "/api/user/badge", "", badge).0, 401);
    }

    #[test]
    fn a_site_is_placed_by_hand_under_the_rules_of_the_game() {
        let (state, room, token) = settled();
        let site = |kind: &str| {
            let (x, y) = free_tile(&state, &room);
            format!(r#"{{"room":"{room}","x":{x},"y":{y},"structureType":"{kind}"}}"#)
        };
        let made = post(&state, "/api/game/create-construction", &token, &site("road"));
        assert!(made.get("_id").and_then(Json::as_str).is_some_and(|id| !id.is_empty()), "{made:?}");
        assert_eq!(refusal(&post(&state, "/api/game/create-construction", &token, &site("tower"))), "RCL not enough");
        assert_eq!(refusal(&post(&state, "/api/game/create-construction", &token, &site("castle"))), "invalid params");
        let other = join(&state, "Bob");
        assert_eq!(refusal(&post(&state, "/api/game/create-construction", &other, &site("road"))), "not a controller owner");
    }

    #[test]
    fn an_order_by_hand_is_carried_out_in_the_next_tick() {
        let (state, room, token) = settled();
        let (x, y) = free_tile(&state, &room);
        let place = format!(r#"{{"room":"{room}","_id":"room","name":"createConstructionSite","intent":[{{"x":{x},"y":{y},"structureType":"road"}}]}}"#);
        let sites = || {
            let g = state.lock().unwrap();
            objects(&g.world, &room).iter().filter(|d| str_of(&d.obj, "type") == Some("constructionSite")).count()
        };
        assert_eq!(refusal(&post(&state, "/api/game/add-object-intent", &token, &place)), "");
        assert_eq!(sites(), 0);
        step(&state);
        assert_eq!(sites(), 1);
        step(&state);
        assert_eq!(sites(), 1, "an order is given once");
        let unknown = place.replace("createConstructionSite", "winGame");
        assert_eq!(refusal(&post(&state, "/api/game/add-object-intent", &token, &unknown)), "invalid params");
    }

    #[test]
    fn nobody_orders_another_players_building_about() {
        let (state, room, _) = settled();
        let bob = join(&state, "Bob");
        let spawn = {
            let g = state.lock().unwrap();
            objects(&g.world, &room).iter().find(|d| str_of(&d.obj, "type") == Some("spawn")).unwrap().id().unwrap().to_string()
        };
        let order = format!(r#"{{"room":"{room}","_id":"room","name":"destroyStructure","intent":[{{"roomName":"{room}","id":"{spawn}"}}]}}"#);
        post(&state, "/api/game/add-object-intent", &bob, &order);
        step(&state);
        assert!(find_object(&state.lock().unwrap().world, &spawn).is_some());
        let attacked = format!(r#"{{"_id":"{spawn}","enabled":true}}"#);
        assert_eq!(refusal(&post(&state, "/api/game/set-notify-when-attacked", &bob, &attacked)), "not owner");
    }

    #[test]
    fn a_flag_is_recoloured_and_taken_away() {
        let (state, room, token) = settled();
        let flag = format!(r#"{{"room":"{room}","x":5,"y":6,"name":"a|b","color":1,"secondaryColor":2}}"#);
        post(&state, "/api/game/create-flag", &token, &flag);
        assert_eq!(refusal(&post(&state, "/api/game/check-unique-flag-name", &token, r#"{"name":"a|b"}"#)), "name exists");
        post(&state, "/api/game/change-flag-color", &token, &flag.replace(":1,", ":3,"));
        let user = state.lock().unwrap().world.users.keys().next().unwrap().clone();
        assert_eq!(state.lock().unwrap().world.flags.of(&user, &room)[0].color, 3);
        post(&state, "/api/game/remove-flag", &token, &flag);
        assert!(state.lock().unwrap().world.flags.is_empty());
        let name = post(&state, "/api/game/gen-unique-flag-name", &token, "{}");
        assert_eq!(name.get("name").and_then(Json::as_str), Some("Flag1"));
    }

    #[test]
    fn a_message_arrives_and_is_read() {
        let (state, _, alice) = settled();
        let bob = join(&state, "Bob");
        let id = |name: &str| state.lock().unwrap().world.users.values().find(|u| u.username == name).unwrap().id.clone();
        let (alice_id, bob_id) = (id("Alice"), id("Bob"));
        post(&state, "/api/user/messages/send", &alice, &format!(r#"{{"respondent":"{bob_id}","text":"hello"}}"#));
        let unread = |token: &str| get(&state, "/api/user/messages/unread-count", token).get("count").and_then(Json::as_f64);
        assert_eq!((unread(&bob), unread(&alice)), (Some(1.0), Some(0.0)));
        let all = get(&state, &format!("/api/user/messages/list?respondent={alice_id}"), &bob);
        let message = &all.get("messages").and_then(Json::as_arr).unwrap()[0];
        assert_eq!(message.get("text").and_then(Json::as_str), Some("hello"));
        let read = format!(r#"{{"id":"{}"}}"#, message.get("_id").and_then(Json::as_str).unwrap());
        assert_eq!(refusal(&post(&state, "/api/user/messages/mark-read", &alice, &read)), "invalid id");
        post(&state, "/api/user/messages/mark-read", &bob, &read);
        assert_eq!(unread(&bob), Some(0.0));
        assert_eq!(get(&state, "/api/user/messages/index", &bob).get("messages").and_then(Json::as_arr).map(<[Json]>::len), Some(1));
    }

    #[test]
    fn the_page_gets_the_terrain_it_asks_for() {
        let (state, room, _) = settled();
        let answer = post(&state, "/api/game/rooms?encoded=true", "", &format!(r#"{{"rooms":["{room}","W99N99"]}}"#));
        let rooms = answer.get("rooms").and_then(Json::as_arr).unwrap();
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].get("terrain").and_then(Json::as_str).map(str::len), Some(2500));
    }

    /// Every route of the official server and of the launcher's mods has an answer here.
    #[test]
    fn no_route_of_a_launcher_server_is_missing() {
        let (state, room, token) = settled();
        let gets = "auth/me auth/query-token authmod experimental/nukes experimental/pvp game/market/my-orders \
            game/market/orders game/market/orders-index game/market/stats game/power-creeps/list game/room-decorations \
            game/room-objects game/room-overview game/room-status game/room-terrain game/shards/info game/tick game/time \
            game/world-size leaderboard/find leaderboard/list leaderboard/seasons mods register/check-email \
            register/check-username user/auth-token user/badge-svg user/branches user/code user/decorations/inventory \
            user/decorations/themes user/find user/memory user/memory-segment user/messages/index user/messages/list \
            user/messages/unread-count user/money-history user/name user/overview user/respawn-prohibited-rooms user/rooms \
            user/stats user/world-start-room user/world-status version warpath/battles";
        let posts = "auth/query-token auth/signin auth/steam-ticket game/add-global-intent game/add-object-intent \
            game/change-flag-color game/check-unique-flag-name game/check-unique-object-name game/create-construction \
            game/create-flag game/create-invader game/gen-unique-flag-name game/gen-unique-object-name game/map-stats \
            game/place-spawn game/power-creeps/cancel-delete game/power-creeps/create game/power-creeps/delete \
            game/power-creeps/experimentation game/power-creeps/rename game/power-creeps/upgrade game/remove-flag \
            game/remove-invader game/rooms game/set-notify-when-attacked register/set-username register/submit \
            user/auth-token user/badge user/clone-branch user/code user/console user/delete-auth-token user/delete-branch \
            user/email user/memory user/memory-segment user/messages/mark-read user/messages/send user/noratelimit \
            user/notify-prefs user/password user/set-active-branch user/set-steam-visible user/tutorial-done \
            user/unlink-steam user/respawn";
        for (method, all) in [("GET", gets), ("POST", posts)] {
            for path in all.split_whitespace() {
                let req = HttpRequest {
                    method: method.into(),
                    path: format!("/api/{path}"),
                    query: format!("room={room}&username=Alice&segment=1"),
                    headers: vec![("X-Token".into(), token.clone())],
                    body: b"{}".to_vec(),
                };
                let body = crate::route_http(&req, &state).body;
                assert_ne!(String::from_utf8_lossy(&body), r#"{"error":"not found"}"#, "{method} {path}");
            }
        }
    }
}
