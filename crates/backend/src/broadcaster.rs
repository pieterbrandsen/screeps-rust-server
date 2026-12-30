//! Off-thread broadcaster computing `common::get_diff` once per subscribed room per tick.

use crate::sockjs::MAX_WS_QUEUE_BYTES;
use engine::common::get_diff;
use engine::doc::DocRef;
use engine::world::WorldView;
use std::collections::{BTreeSet, HashMap, HashSet};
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
    /// The player's own channels this client follows: `console` and `cpu`.
    pub own_channels: HashSet<String>,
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
            own_channels: HashSet::new(),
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
}

/// The world map, among the channels a client follows.
const MAP: &str = "map";

pub struct Broadcaster {
    pub user_room_limit: usize,
    pub socket_update_throttle: u64,
    baselines: HashMap<String, Vec<DocRef>>,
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

    pub fn user_of(&self, id: u64) -> Option<String> {
        self.subs.iter().find(|s| s.id == id)?.user_id.clone()
    }

    /// The rooms a player's clients have open, and whether one has the world map open.
    pub fn watched_by(&self, user_id: &str) -> (BTreeSet<String>, bool) {
        let own = || self.subs.iter().filter(|s| s.user_id.as_deref() == Some(user_id));
        (own().flat_map(|s| s.rooms.iter().cloned()).collect(), own().any(|s| s.own_channels.contains(MAP)))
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
        }
        sub.user_id = user_id;
    }

    /// Follows `room:NAME`, or a channel of the player that this client logged in as.
    pub fn subscribe(&mut self, id: u64, channel: &str, view: &WorldView) {
        let limit = self.user_room_limit;
        let Some(sub) = self.subs.iter_mut().find(|s| s.id == id) else { return };
        let Some(user_id) = &sub.user_id else { return };
        if let Some(owner) = channel.strip_prefix("mapVisual:") {
            if owner.split('/').next() == Some(user_id) {
                sub.own_channels.insert(MAP.into());
            }
        } else if let Some(room) = channel.strip_prefix("room:") {
            let Some(snap) = view.rooms.get(room) else { return };
            if sub.rooms.len() >= limit || !sub.rooms.insert(room.to_string()) {
                return;
            }
            // The whole room first; the changes after it build on that.
            let all = get_diff(&[], &snap.objects).to_json_string();
            sub.send(room_message(room, &all, view.game_time));
            let followed = self.subs.iter().any(|s| s.id != id && s.rooms.contains(room));
            if !followed {
                self.baselines.insert(room.to_string(), snap.objects.clone());
            }
        } else if let Some((owner, topic)) = channel.strip_prefix("user:").and_then(|c| c.split_once('/')) {
            if owner == user_id && matches!(topic, "console" | "cpu") {
                sub.own_channels.insert(topic.to_string());
            }
        }
    }

    pub fn unsubscribe(&mut self, id: u64, channel: &str) {
        let Some(sub) = self.sub_mut(id) else { return };
        if let Some(room) = channel.strip_prefix("room:") {
            sub.rooms.remove(room);
        } else if channel.starts_with("mapVisual:") {
            sub.own_channels.remove(MAP);
        } else if let Some((_, topic)) = channel.split_once('/') {
            sub.own_channels.remove(topic);
        }
    }

    pub fn send_to(&mut self, id: u64, msg: String) {
        if let Some(sub) = self.sub_mut(id) {
            sub.send(msg);
        }
    }

    fn send_own(&mut self, user_id: &str, topic: &str, body: &str) {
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
    pub fn broadcast(&mut self, report: &TickReport) -> usize {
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

        let mut payloads: HashMap<String, String> = HashMap::new();
        for room_name in needed {
            let Some(snap) = report.view.rooms.get(&room_name) else {
                continue;
            };
            let prev = self.baselines.get(&room_name).map(Vec::as_slice).unwrap_or(&[]);
            let diff = get_diff(prev, &snap.objects);
            if !diff.is_empty() {
                let msg = room_message(&room_name, &diff.to_json_string(), report.game_time);
                payloads.insert(room_name.clone(), msg);
            }
            self.baselines.insert(room_name, snap.objects.clone());
        }

        let mut pushed = 0usize;
        self.subs.retain(|s| {
            for r in &s.rooms {
                if let Some(msg) = payloads.get(r) {
                    if !s.send(msg.clone()) {
                        return false;
                    }
                    pushed += 1;
                }
            }
            true
        });
        pushed
    }
}

fn room_message(room: &str, objects: &str, game_time: u64) -> String {
    format!(r#"["room:{room}",{{"objects":{objects},"gameTime":{game_time}}}]"#)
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
    use engine::doc::{Doc, Obj, Val};
    use engine::world::RoomSnapshot;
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
        assert_eq!(bc.broadcast(&TickReport { game_time: 1, view: v1.clone(), active_rooms: vec!["W0N0".into()] }), 1);
        let msg1 = rx.recv().unwrap();
        assert!(msg1.contains("room:W0N0") && msg1.contains("1500"));

        // Pointer-equal snapshot produces zero diff.
        assert_eq!(bc.broadcast(&TickReport { game_time: 2, view: v1, active_rooms: vec![] }), 0);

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
        assert_eq!(bc.broadcast(&TickReport { game_time: 3, view: v2, active_rooms: vec!["W0N0".into()] }), 1);
        let msg2 = rx.recv().unwrap();
        assert!(msg2.contains("1490"));
        assert!(!msg2.contains("\"type\""));
    }
}
