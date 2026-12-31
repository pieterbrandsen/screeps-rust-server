//! Off-thread broadcaster computing `common::get_diff` once per subscribed room per tick.

use crate::sockjs::MAX_WS_QUEUE_BYTES;
use engine::common::get_diff;
use engine::doc::{DocRef, Obj, Val};
use engine::flags::PlayerFlags;
use engine::world::{RoomSnapshot, WorldView};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use util::json;

#[derive(Clone, Debug)]
pub struct TickReport {
    pub game_time: u64,
    pub view: Arc<WorldView>,
    pub active_rooms: Vec<String>,
}

pub struct Subscriber {
    pub id: u64,
    pub user_id: Option<String>,
    pub rooms: HashSet<String>,
    /// The player's own flags in those rooms, as they were last sent; a room without flags is left out.
    pub flags: HashMap<String, String>,
    /// The places in which the client shows drawings of the last tick, so that it is told when they are gone.
    pub drawn: HashSet<String>,
    /// The rooms whose dots this client follows on the world map.
    pub map_rooms: HashSet<String>,
    /// The player's own channels this client follows, such as `console`, `cpu` and `memory/a.b`.
    pub own_channels: HashSet<String>,
    /// What the token this client came with may do, when that is not everything.
    pub rights: Option<Obj>,
    /// Bytes sent to the client that it has not taken yet; its writer counts them down.
    pub waiting: Arc<AtomicUsize>,
    pub tx: Sender<String>,
}

impl Subscriber {
    pub fn new(id: u64, tx: Sender<String>) -> Self {
        Self {
            id,
            user_id: None,
            rooms: HashSet::new(),
            flags: HashMap::new(),
            drawn: HashSet::new(),
            map_rooms: HashSet::new(),
            own_channels: HashSet::new(),
            rights: None,
            waiting: Arc::default(),
            tx,
        }
    }

    /// False when the client is gone, or so far behind that its messages would fill the memory.
    fn send(&self, msg: String) -> bool {
        let len = msg.len();
        if self.waiting.fetch_add(len, Ordering::Relaxed) + len > MAX_WS_QUEUE_BYTES {
            return false;
        }
        self.tx.send(msg).is_ok()
    }

    /// Notes whether the client now shows a drawing in this place, and tells whether it has to hear of it.
    fn shows(&mut self, place: &str, is_drawn: bool) -> bool {
        if is_drawn {
            self.drawn.insert(place.to_string());
            return true;
        }
        self.drawn.remove(place)
    }

    /// Drawings are the first to go when a client falls behind, and leave half of what may wait to other messages.
    fn has_time_for(&self, drawing_len: usize) -> bool {
        self.waiting.load(Ordering::Relaxed) + drawing_len <= MAX_WS_QUEUE_BYTES / 2
    }
}

/// So many rooms a client has on its world map at once, and so many channels of its own.
const MAP_ROOMS: usize = 2000;
const OWN_CHANNELS: usize = 60;

/// The world map, among the channels a client follows.
const MAP: &str = "map";
/// What a bot draws in no room in particular shows in every room.
const ALL_ROOMS: &str = "";

/// What each player drew in the last tick, by place: a room, `ALL_ROOMS` or `MAP`.
pub type Drawings = HashMap<String, HashMap<String, String>>;

pub struct Broadcaster {
    pub user_room_limit: usize,
    pub socket_update_throttle: u64,
    baselines: HashMap<String, Vec<DocRef>>,
    /// The rooms as they were when their dots were last sent.
    dots: HashMap<String, Arc<RoomSnapshot>>,
    drawings: Drawings,
    subs: Vec<Subscriber>,
}

impl Default for Broadcaster {
    fn default() -> Self {
        Self::new()
    }
}

impl Broadcaster {
    pub fn new() -> Self {
        Self {
            user_room_limit: 2,
            socket_update_throttle: 1,
            baselines: HashMap::new(),
            dots: HashMap::new(),
            drawings: HashMap::new(),
            subs: Vec::new(),
        }
    }

    pub fn set_user_room_limit(&mut self, limit: usize) {
        self.user_room_limit = limit.max(1);
    }

    pub fn add_subscriber(&mut self, sub: Subscriber) {
        self.subs.push(sub);
    }

    pub fn remove_subscriber(&mut self, id: u64) {
        self.subs.retain(|s| s.id != id);
    }

    #[inline]
    pub fn has_subscribers(&self) -> bool {
        !self.subs.is_empty()
    }

    pub fn limit(&mut self, id: u64, rights: Option<Obj>) {
        if let Some(sub) = self.sub_mut(id) {
            sub.rights = rights;
        }
    }

    pub fn limit_of(&self, id: u64) -> Option<&Obj> {
        self.subs.iter().find(|s| s.id == id)?.rights.as_ref()
    }

    /// The channels that players follow and that start like this, each with its player.
    pub fn followed(&self, start: &str) -> BTreeSet<(String, String)> {
        let of = |s: &Subscriber| {
            let user = s.user_id.clone().unwrap_or_default();
            s.own_channels.iter().filter(|c| c.starts_with(start)).map(move |c| (user.clone(), c.clone())).collect::<Vec<_>>()
        };
        self.subs.iter().flat_map(of).collect()
    }

    /// Sends the dots of the rooms on somebody's world map that changed since the last time.
    pub fn send_dots(&mut self, view: &WorldView) {
        let asked: BTreeSet<&String> = self.subs.iter().flat_map(|s| &s.map_rooms).collect();
        let mut news: HashMap<String, String> = HashMap::new();
        let mut shown = HashMap::new();
        for room in asked {
            let Some(snap) = view.rooms.get(room) else { continue };
            if !self.dots.get(room).is_some_and(|old| Arc::ptr_eq(old, snap)) {
                news.insert(room.clone(), dots_message(room, &snap.objects));
            }
            shown.insert(room.clone(), snap.clone());
        }
        self.dots = shown;
        self.subs.retain(|s| s.map_rooms.iter().filter_map(|room| news.get(room)).all(|msg| s.send(msg.clone())));
    }

    pub fn user_of(&self, id: u64) -> Option<String> {
        self.subs.iter().find(|s| s.id == id)?.user_id.clone()
    }

    /// The rooms a player's clients have open, and whether one has the world map open.
    pub fn watched_by(&self, user_id: &str) -> (BTreeSet<String>, bool) {
        let own = || self.subs.iter().filter(|s| s.user_id.as_deref() == Some(user_id));
        (own().flat_map(|s| s.rooms.iter().cloned()).collect(), own().any(|s| s.own_channels.contains(MAP)))
    }

    /// The places of which a player's own clients show the drawings. A bot is asked for no others.
    pub fn watched_drawings(&self) -> HashMap<String, Vec<String>> {
        let mut places: HashMap<&String, BTreeSet<&str>> = HashMap::new();
        for sub in &self.subs {
            let Some(user) = &sub.user_id else { continue };
            if !sub.rooms.is_empty() {
                places.entry(user).or_default().insert(ALL_ROOMS);
                places.entry(user).or_default().extend(sub.rooms.iter().map(String::as_str));
            }
            if sub.own_channels.contains(MAP) {
                places.entry(user).or_default().insert(MAP);
            }
        }
        places.into_iter().map(|(user, all)| (user.clone(), all.into_iter().map(String::from).collect())).collect()
    }

    /// Takes what the players drew in this tick and sends each their own drawings on the world map. Those in rooms go
    /// along with the rooms.
    pub fn set_drawings(&mut self, drawings: Drawings) {
        self.drawings = drawings;
        let drawings = &self.drawings;
        // A player can have many clients, so what they get is written once.
        let mut written: HashMap<String, String> = HashMap::new();
        self.subs.retain_mut(|s| {
            let Some(user) = s.user_id.clone().filter(|_| s.own_channels.contains(MAP)) else { return true };
            let drawing = drawings.get(&user).and_then(|d| d.get(MAP)).filter(|d| s.has_time_for(d.len()));
            if !s.shows(MAP, drawing.is_some()) {
                return true;
            }
            let Some(drawing) = drawing else { return s.send(map_drawing_message(&user, None)) };
            let msg = written.entry(user).or_insert_with_key(|user| map_drawing_message(user, Some(drawing)));
            s.send(msg.clone())
        });
    }

    pub fn send_all(&mut self, channel: &str, body: &str) {
        self.subs.retain(|s| s.send(format!(r#"["{channel}",{body}]"#)));
    }

    fn sub_mut(&mut self, id: u64) -> Option<&mut Subscriber> {
        self.subs.iter_mut().find(|s| s.id == id)
    }

    /// Ties a client to a player, or to nobody. What it followed as someone else ends.
    pub fn set_user(&mut self, id: u64, user_id: Option<String>) {
        let Some(sub) = self.sub_mut(id) else { return };
        if sub.user_id != user_id {
            sub.own_channels.clear();
            sub.rooms.clear();
            sub.flags.clear();
            sub.drawn.clear();
            sub.map_rooms.clear();
        }
        sub.user_id = user_id;
    }

    /// Follows `room:NAME`, or a channel of the player that this client logged in as.
    pub fn subscribe(&mut self, id: u64, channel: &str, view: &WorldView, flags: &PlayerFlags) {
        let limit = self.user_room_limit;
        let Some(sub) = self.subs.iter_mut().find(|s| s.id == id) else { return };
        let Some(user_id) = &sub.user_id else { return };
        if let Some(owner) = channel.strip_prefix("mapVisual:") {
            if owner.split('/').next() == Some(user_id) {
                // The drawing itself comes with the next tick: until now nobody may have asked the bot for it.
                let msg = map_drawing_message(user_id, None);
                if sub.own_channels.insert(MAP.into()) {
                    sub.send(msg);
                }
            }
        } else if let Some(room) = channel.strip_prefix("roomMap2:") {
            let Some(snap) = view.rooms.get(room) else { return };
            if sub.map_rooms.len() < MAP_ROOMS && sub.map_rooms.insert(room.to_string()) {
                sub.send(dots_message(room, &snap.objects));
            }
        } else if let Some(room) = channel.strip_prefix("room:") {
            let Some(snap) = view.rooms.get(room) else { return };
            if sub.rooms.len() >= limit || !sub.rooms.insert(room.to_string()) {
                return;
            }
            // The whole room first; the changes after it build on that.
            let all = get_diff(&[], &snap.objects).to_json_string();
            let mut ids = users_in(&snap.objects);
            ids.extend(BUILTIN.map(|(id, _)| id));
            let own = flags.data(user_id, room);
            sub.send(room_message(room, &all, &names(&ids, view), &flags_part(&own), view.game_time));
            if !own.is_empty() {
                sub.flags.insert(room.to_string(), own);
            }
            let followed = self.subs.iter().any(|s| s.id != id && s.rooms.contains(room));
            if !followed {
                self.baselines.insert(room.to_string(), snap.objects.clone());
            }
        } else if let Some((owner, topic)) = channel.strip_prefix("user:").and_then(|c| c.split_once('/')) {
            let is_known = matches!(topic, "console" | "cpu" | "newMessage" | "resources" | "code" | "set-active-branch");
            let is_one_of_many = topic.starts_with("message:") || topic.starts_with("memory/");
            if owner == user_id && (is_known || is_one_of_many) && sub.own_channels.len() < OWN_CHANNELS {
                sub.own_channels.insert(topic.to_string());
            }
        }
    }

    pub fn unsubscribe(&mut self, id: u64, channel: &str) {
        let Some(sub) = self.sub_mut(id) else { return };
        if let Some(room) = channel.strip_prefix("room:") {
            sub.rooms.remove(room);
            sub.flags.remove(room);
            sub.drawn.remove(room);
        } else if let Some(room) = channel.strip_prefix("roomMap2:") {
            sub.map_rooms.remove(room);
        } else if channel.starts_with("mapVisual:") {
            sub.own_channels.remove(MAP);
            sub.drawn.remove(MAP);
        } else if let Some((_, topic)) = channel.split_once('/') {
            sub.own_channels.remove(topic);
        }
    }

    pub fn send_to(&mut self, id: u64, msg: String) {
        if let Some(sub) = self.sub_mut(id) {
            sub.send(msg);
        }
    }

    /// Tells one player, on a channel they follow.
    pub fn send_own(&mut self, user_id: &str, topic: &str, body: &str) {
        let msg = || format!(r#"["user:{user_id}/{topic}",{body}]"#);
        let follows = |s: &Subscriber| s.user_id.as_deref() == Some(user_id) && s.own_channels.contains(topic);
        self.subs.retain(|s| !follows(s) || s.send(msg()));
    }

    pub fn send_console(&mut self, user_id: &str, lines: &[(String, bool)], results: &[String], error: Option<&str>) {
        if !lines.is_empty() || !results.is_empty() {
            let mut body = String::from(r#"{"messages":{"log":["#);
            for (i, (line, escape)) in lines.iter().enumerate() {
                if i > 0 {
                    body.push(',');
                }
                if *escape {
                    json::write_json_string(&mut body, &escape_html(line));
                } else {
                    json::write_json_string(&mut body, line);
                }
            }
            body.push_str(r#"],"results":["#);
            for (i, result) in results.iter().enumerate() {
                body.push_str(if i > 0 { "," } else { "" });
                json::write_json_string(&mut body, &escape_html(result));
            }
            body.push_str("]}}");
            self.send_own(user_id, "console", &body);
        }
        if let Some(error) = error {
            let mut body = String::from(r#"{"error":"#);
            json::write_json_string(&mut body, &escape_html(error));
            body.push('}');
            self.send_own(user_id, "console", &body);
        }
    }

    pub fn send_cpu(&mut self, user_id: &str, cpu: u32, memory: usize) {
        self.send_own(user_id, "cpu", &format!(r#"{{"cpu":{cpu},"memory":{memory}}}"#));
    }

    /// Computes room diffs ONCE per subscribed room and pushes frames to subscribers.
    ///
    /// Flags and drawings are only told to the player they are of, also when nothing else in the room changed.
    pub fn broadcast(&mut self, report: &TickReport, flags: &PlayerFlags) -> usize {
        if self.subs.is_empty() {
            return 0;
        }
        if self.socket_update_throttle > 1
            && report.game_time % self.socket_update_throttle != 0
        {
            return 0;
        }

        let mut needed: HashSet<String> = HashSet::new();
        for s in &self.subs {
            for r in &s.rooms {
                needed.insert(r.clone());
            }
        }

        let mut payloads: HashMap<String, (String, String)> = HashMap::new();
        for room_name in needed {
            let Some(snap) = report.view.rooms.get(&room_name) else {
                continue;
            };
            let prev = self.baselines.get(&room_name).map(Vec::as_slice).unwrap_or(&[]);
            let diff = get_diff(prev, &snap.objects);
            if !diff.is_empty() {
                // Whoever follows the room knows the players of its last message.
                let known = users_in(prev);
                let new: BTreeSet<&str> = users_in(&snap.objects).difference(&known).copied().collect();
                payloads.insert(room_name.clone(), (diff.to_json_string(), names(&new, &report.view)));
            }
            self.baselines.insert(room_name, snap.objects.clone());
        }

        let mut pushed = 0usize;
        // Clients without flags and drawings in a room all get the same message, so it is written once.
        let mut plain: HashMap<String, String> = HashMap::new();
        let drawings = &self.drawings;
        // The drawings of a player in a room, written once for all their clients.
        let mut written: HashMap<(String, String), String> = HashMap::new();
        self.subs.retain_mut(|s| {
            let rooms = std::mem::take(&mut s.rooms);
            for r in &rooms {
                let own = s.user_id.as_deref().map(|user| flags.data(user, r)).unwrap_or_default();
                let is_new = s.flags.get(r).map_or("", String::as_str) != own;
                let payload = payloads.get(r);
                let drawn = s.user_id.as_deref().and_then(|user| drawings.get_key_value(user)).and_then(|(user, all)| {
                    let parts = [ALL_ROOMS, r].map(|place| all.get(place).map_or("", String::as_str));
                    let len = parts[0].len() + parts[1].len();
                    (len > 0 && s.has_time_for(len)).then_some((user, parts))
                });
                let is_drawing_news = s.shows(r, drawn.is_some());
                if payload.is_none() && !is_new && !is_drawing_news {
                    continue;
                }
                let (objects, users) = payload.map_or(("{}", ""), |(objects, users)| (objects, users));
                let msg = if own.is_empty() && !is_new && drawn.is_none() {
                    let write = || room_message(r, objects, users, &drawing_part(""), report.game_time);
                    plain.entry(r.clone()).or_insert_with(write).clone()
                } else {
                    let mut own_parts = flags_part(&own);
                    match drawn {
                        Some((user, parts)) => {
                            let write = || drawing_part(&parts.concat());
                            own_parts += written.entry((user.clone(), r.clone())).or_insert_with(write);
                        }
                        None => own_parts += &drawing_part(""),
                    }
                    room_message(r, objects, users, &own_parts, report.game_time)
                };
                if !s.send(msg) {
                    return false;
                }
                pushed += 1;
                if own.is_empty() {
                    s.flags.remove(r);
                } else if is_new {
                    s.flags.insert(r.clone(), own);
                }
            }
            s.rooms = rooms;
            true
        });
        pushed
    }
}

/// Where things stand in a room, as the engine's `mapView` tells the world map.
fn dots_message(room: &str, objects: &[DocRef]) -> String {
    let mut groups: BTreeMap<&str, Vec<String>> = ["w", "r", "pb", "p", "s", "c", "m", "k"].map(|k| (k, Vec::new())).into();
    for d in objects {
        let text = |key: &str| d.get(key).and_then(Val::as_str);
        let is_set = |key: &str| d.get(key).and_then(Val::as_bool) == Some(true);
        let Some(kind) = text("type") else { continue };
        let group = match (text("user"), kind) {
            (Some(_), "constructionSite" | "ruin" | "tombstone") => continue,
            (Some(_), "rampart") if is_set("isPublic") => continue,
            (Some(_), _) if is_set("newbieWall") => continue,
            (Some(user), _) => user,
            (None, "constructedWall") => "w",
            (None, "road") => "r",
            (None, "powerBank") => "pb",
            (None, "portal") => "p",
            (None, "source") => "s",
            (None, "mineral" | "deposit") => "m",
            (None, "controller") => "c",
            (None, "keeperLair") => "k",
            (None, "energy") if text("resourceType") == Some("power") => "pb",
            _ => continue,
        };
        let at = |key: &str| d.get(key).and_then(Val::as_f64).unwrap_or(0.0);
        groups.entry(group).or_default().push(format!("[{},{}]", at("x"), at("y")));
    }
    let groups: Vec<String> = groups.iter().map(|(key, at)| format!(r#""{key}":[{}]"#, at.join(","))).collect();
    format!(r#"["roomMap2:{room}",{{{}}}]"#, groups.join(","))
}

/// Players the game has itself, who are in no list of users.
const BUILTIN: [(&str, &str); 2] = [("2", "Invader"), ("3", "Source Keeper")];

/// Whoever owns, reserves or signed something in a room.
fn users_in(objects: &[DocRef]) -> BTreeSet<&str> {
    fn of<'d>(d: &'d DocRef, key: &str) -> Option<&'d str> {
        d.get(key).and_then(Val::as_obj)?.get("user").and_then(Val::as_str)
    }
    let mut ids = BTreeSet::new();
    for d in objects {
        ids.extend(d.get("user").and_then(Val::as_str));
        ids.extend(of(d, "reservation"));
        ids.extend(of(d, "sign"));
    }
    ids
}

/// The names and badges of players, as the `users` of a room message; empty when there is nobody to tell of.
fn names(ids: &BTreeSet<&str>, view: &WorldView) -> String {
    let mut out = String::new();
    for id in ids {
        let user = view.users.get(*id);
        let builtin = || BUILTIN.iter().find(|(own, _)| own == id).map(|(_, name)| *name);
        let Some(name) = user.map(|u| u.username.as_str()).or_else(builtin) else { continue };
        out.push_str(if out.is_empty() { r#","users":{"# } else { "," });
        json::write_json_string(&mut out, id);
        out.push_str(r#":{"_id":"#);
        json::write_json_string(&mut out, id);
        out.push_str(r#","username":"#);
        json::write_json_string(&mut out, name);
        if let Some(badge) = user.and_then(|u| u.badge.as_ref()) {
            out.push_str(r#","badge":"#);
            out.push_str(&badge.to_json_string());
        }
        out.push('}');
    }
    if !out.is_empty() {
        out.push('}');
    }
    out
}

/// The `flags` of a room message. An empty text tells the client that its last flag is gone.
fn flags_part(own: &str) -> String {
    let mut out = String::from(r#","flags":"#);
    json::write_json_string(&mut out, own);
    out
}

/// The `visual` of a room message. Every tick has its own, so an empty text ends what the last one showed.
fn drawing_part(drawing: &str) -> String {
    let mut out = String::from(r#","visual":"#);
    json::write_json_string(&mut out, drawing);
    out
}

/// Without a drawing it holds `null`, as on the official server.
fn map_drawing_message(user: &str, drawing: Option<&String>) -> String {
    let mut out = format!(r#"["mapVisual:{user}","#);
    match drawing {
        Some(drawing) => json::write_json_string(&mut out, drawing),
        None => out.push_str("null"),
    }
    out.push(']');
    out
}

/// `own` holds the parts that are for one player only.
fn room_message(room: &str, objects: &str, users: &str, own: &str, game_time: u64) -> String {
    format!(r#"["room:{room}",{{"objects":{objects}{users}{own},"gameTime":{game_time}}}]"#)
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::atom;
    use engine::doc::Doc;
    use std::sync::mpsc::channel;

    #[test]
    fn broadcaster_emits_room_diffs_once_per_change() {
        let mut bc = Broadcaster::new();
        let (tx, rx) = channel();
        let mut rooms = HashSet::new();
        rooms.insert("W0N0".into());
        bc.add_subscriber(Subscriber {
            user_id: Some("u1".into()),
            rooms,
            ..Subscriber::new(1, tx)
        });

        let mut obj = Obj::new();
        obj.set(atom!("_id"), Val::str("s1"));
        obj.set(atom!("type"), Val::str("source"));
        obj.set(atom!("energy"), Val::Num(1500.0));
        let d1 = Doc::new(1, obj.clone());
        let mut map = HashMap::new();
        map.insert("W0N0".into(), Arc::new(RoomSnapshot::new("W0N0".into(), vec![d1.clone()])));
        let v1 = Arc::new(WorldView {
            game_time: 1,
            rooms: map.into(),
            users: HashMap::new(),
            market_orders: Arc::new(Vec::new()),
        });
        assert_eq!(bc.broadcast(&TickReport { game_time: 1, view: v1.clone(), active_rooms: vec!["W0N0".into()] }, &PlayerFlags::default()), 1);
        let msg1 = rx.recv().unwrap();
        assert!(msg1.contains("room:W0N0") && msg1.contains("1500"));

        // Pointer-equal snapshot produces zero diff.
        assert_eq!(bc.broadcast(&TickReport { game_time: 2, view: v1, active_rooms: vec![] }, &PlayerFlags::default()), 0);

        // Updated energy emits minimal delta.
        obj.set(atom!("energy"), Val::Num(1490.0));
        let d2 = Doc::new(1, obj);
        let mut map2 = HashMap::new();
        map2.insert("W0N0".into(), Arc::new(RoomSnapshot::new("W0N0".into(), vec![d2])));
        let v2 = Arc::new(WorldView {
            game_time: 3,
            rooms: map2.into(),
            users: HashMap::new(),
            market_orders: Arc::new(Vec::new()),
        });
        assert_eq!(bc.broadcast(&TickReport { game_time: 3, view: v2, active_rooms: vec!["W0N0".into()] }, &PlayerFlags::default()), 1);
        let msg2 = rx.recv().unwrap();
        assert!(msg2.contains("1490"));
        assert!(!msg2.contains("\"type\""));
    }

    #[test]
    fn a_room_comes_with_the_names_of_its_players_and_later_with_those_who_are_new() {
        let player = |id: &str, name: &str| {
            let badge = Some(json_obj(r#"{"type":5}"#)).filter(|_| id == "u1");
            let user = engine::world::UserPublicView {
                id: id.into(), username: name.into(), badge, gcl: 0.0, power: 0.0, money: 0.0, cpu: 1, cpu_available: 0, active: 1, runner_mode: Default::default(),
            };
            (id.to_string(), Arc::new(user))
        };
        let view = |game_time: u64, objects: &[&str]| {
            let docs = objects.iter().enumerate().map(|(i, text)| Doc::new(i as u64 + 1, json_obj(text))).collect();
            Arc::new(WorldView {
                game_time,
                rooms: Arc::new(HashMap::from([("W1N1".into(), Arc::new(RoomSnapshot::new("W1N1".into(), docs)))])),
                users: [player("u1", "Ann"), player("u2", "Bob"), player("u3", "Cid"), player("u4", "Dee")].into(),
                market_orders: Arc::new(Vec::new()),
            })
        };
        let (tx, rx) = channel();
        let mut bc = Broadcaster::new();
        bc.add_subscriber(Subscriber { user_id: Some("u1".into()), ..Subscriber::new(1, tx) });
        let users = |msg: String| json::parse(&msg).unwrap().as_arr().unwrap()[1].get("users").map(|u| u.to_json_string());

        let own = r#"{"_id":"c","type":"controller","user":"u1","sign":{"user":"u2","text":"hi"}}"#;
        bc.subscribe(1, "room:W1N1", &view(1, &[own]), &PlayerFlags::default());
        let told = users(rx.recv().unwrap()).unwrap();
        for part in [r#""username":"Ann","badge":{"type":5}"#, r#""username":"Bob""#, "Invader", "Source Keeper"] {
            assert!(told.contains(part), "{part} in {told}");
        }
        assert!(!told.contains("Cid"));

        let creep = r#"{"_id":"d","type":"creep","user":"u3"}"#;
        let mut tick = |t: u64, objects: &[&str]| {
            bc.broadcast(&TickReport { game_time: t, view: view(t, objects), active_rooms: vec![] }, &PlayerFlags::default());
            users(rx.recv().unwrap())
        };
        assert_eq!(tick(2, &[own, creep]).unwrap(), r#"{"u3":{"_id":"u3","username":"Cid"}}"#);
        assert_eq!(tick(3, &[own, r#"{"_id":"d","type":"creep","user":"u3","x":4}"#]), None, "nobody is new");
        let reserved = r#"{"_id":"e","type":"controller","reservation":{"user":"u4"}}"#;
        assert!(tick(4, &[own, reserved]).unwrap().contains("Dee"));
    }

    #[test]
    fn a_player_sees_only_their_own_flags_and_every_change_of_them() {
        let objects = vec![Doc::new(1, json_obj(r#"{"_id":"s","type":"source"}"#))];
        let view = Arc::new(WorldView {
            game_time: 1,
            rooms: Arc::new(HashMap::from([("W1N1".into(), Arc::new(RoomSnapshot::new("W1N1".into(), objects)))])),
            users: HashMap::new(),
            market_orders: Arc::new(Vec::new()),
        });
        let mut flags = PlayerFlags::default();
        flags.import("u1", "W1N1", "home~2~1~11~12");
        let mut bc = Broadcaster::new();
        let (tx, own) = channel();
        let (tx2, other) = channel();
        bc.add_subscriber(Subscriber { user_id: Some("u1".into()), ..Subscriber::new(1, tx) });
        bc.add_subscriber(Subscriber { user_id: Some("u2".into()), ..Subscriber::new(2, tx2) });
        let told = |msg: String| json::parse(&msg).unwrap().as_arr().unwrap()[1].get("flags").and_then(|f| f.as_str().map(String::from));

        bc.subscribe(1, "room:W1N1", &view, &flags);
        bc.subscribe(2, "room:W1N1", &view, &flags);
        assert_eq!(told(own.recv().unwrap()).as_deref(), Some("home~2~1~11~12"));
        assert_eq!(told(other.recv().unwrap()).as_deref(), Some(""), "somebody else's flag");

        // The room itself stands still, so only a changed flag is worth a message.
        let mut tick = |flags: &PlayerFlags| bc.broadcast(&TickReport { game_time: 2, view: view.clone(), active_rooms: vec![] }, flags);
        assert_eq!(tick(&flags), 0);
        flags.import("u1", "W1N1", "more~3~1~21~12");
        assert_eq!(tick(&flags), 1);
        assert_eq!(told(own.recv().unwrap()).as_deref(), Some("home~2~1~11~12|more~3~1~21~12"));
        flags.clear_room("u1", "W1N1");
        assert_eq!(tick(&flags), 1);
        assert_eq!(told(own.recv().unwrap()).as_deref(), Some(""), "the last flag is gone");
        assert_eq!(tick(&flags), 0);
        assert!(other.try_recv().is_err());
    }

    #[test]
    fn a_player_sees_only_their_own_drawings_and_only_for_their_tick() {
        let objects = vec![Doc::new(1, json_obj(r#"{"_id":"s","type":"source"}"#))];
        let snap = |name: &str| (name.to_string(), Arc::new(RoomSnapshot::new(name.into(), objects.clone())));
        let view = Arc::new(WorldView {
            game_time: 1,
            rooms: Arc::new(HashMap::from([snap("W1N1"), snap("W2N1")])),
            users: HashMap::new(),
            market_orders: Arc::new(Vec::new()),
        });
        let flags = PlayerFlags::default();
        let mut bc = Broadcaster::new();
        let (tx, own) = channel();
        let (tx2, other) = channel();
        bc.add_subscriber(Subscriber { user_id: Some("u1".into()), ..Subscriber::new(1, tx) });
        bc.add_subscriber(Subscriber { user_id: Some("u2".into()), ..Subscriber::new(2, tx2) });
        assert!(bc.watched_drawings().is_empty(), "nobody looks at anything");
        bc.subscribe(1, "room:W1N1", &view, &flags);
        bc.subscribe(1, "mapVisual:u1", &view, &flags);
        bc.subscribe(2, "room:W1N1", &view, &flags);
        bc.subscribe(2, "mapVisual:u1", &view, &flags);
        let places = |all: &[&str]| all.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        assert_eq!(bc.watched_drawings(), HashMap::from([("u1".into(), places(&["", "W1N1", "map"])), ("u2".into(), places(&["", "W1N1"]))]));
        assert!(own.recv().unwrap().starts_with(r#"["room:W1N1""#));
        assert_eq!(own.recv().unwrap(), r#"["mapVisual:u1",null]"#);
        bc.subscribe(1, "mapVisual:u1", &view, &flags);
        assert!(own.try_recv().is_err(), "it follows the map already");
        other.recv().unwrap();

        // The room stands still, so every message is about a drawing.
        let mut tick = |drawn: &[(&str, &str, &str)]| {
            let mut drawings = Drawings::new();
            for (user, place, text) in drawn {
                drawings.entry(user.to_string()).or_default().insert(place.to_string(), text.to_string());
            }
            bc.set_drawings(drawings);
            bc.broadcast(&TickReport { game_time: 2, view: view.clone(), active_rooms: vec![] }, &flags);
            (own.try_iter().collect::<Vec<_>>(), other.try_iter().collect::<Vec<_>>())
        };
        let room = |visual: &str| format!(r#"["room:W1N1",{{"objects":{{}}{visual},"gameTime":2}}]"#);
        let nothing = Vec::<String>::new();
        assert_eq!(tick(&[]), (nothing.clone(), nothing.clone()));
        let drawn = [("u1", "", "all\n"), ("u1", "W1N1", "\"here\"\n"), ("u1", "W2N1", "elsewhere\n"), ("u1", "map", "far\n")];
        let shown = vec![r#"["mapVisual:u1","far\n"]"#.to_string(), room(r#","flags":"","visual":"all\n\"here\"\n""#)];
        assert_eq!(tick(&drawn), (shown.clone(), nothing.clone()));
        assert_eq!(tick(&drawn), (shown, nothing.clone()), "the same drawing is of a new tick");
        assert_eq!(tick(&[("u2", "W1N1", "mine"), ("u2", "map", "mine")]), (
            vec![r#"["mapVisual:u1",null]"#.to_string(), room(r#","visual":"""#)],
            vec![room(r#","flags":"","visual":"mine""#)],
        ));
        assert_eq!(tick(&[]), (nothing.clone(), vec![room(r#","visual":"""#)]));
        assert_eq!(tick(&[]), (nothing.clone(), nothing));
    }

    #[test]
    fn a_client_that_is_behind_goes_without_drawings_and_stays() {
        let mut bc = Broadcaster::new();
        let (tx, rx) = channel();
        bc.add_subscriber(Subscriber { user_id: Some("u1".into()), own_channels: HashSet::from([MAP.into()]), ..Subscriber::new(1, tx) });
        let drawings = || Drawings::from([("u1".into(), HashMap::from([(MAP.into(), "x".repeat(1_000_000))]))]);
        for _ in 0..20 {
            bc.set_drawings(drawings());
        }
        bc.send_all("news", &"9".repeat(1_500_000));
        assert!(bc.has_subscribers(), "other messages still fit");
        assert!(rx.try_iter().filter(|m| m.len() > 1_000_000).count() < 5);
    }

    fn json_obj(text: &str) -> Obj {
        Val::from_json(&json::parse(text).unwrap()).as_obj().unwrap().clone()
    }
}
