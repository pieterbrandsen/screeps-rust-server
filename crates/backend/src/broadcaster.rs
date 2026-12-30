//! Off-thread broadcaster computing `common::get_diff` once per subscribed room per tick.

use engine::common::get_diff;
use engine::doc::DocRef;
use engine::world::WorldView;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender;
use std::sync::Arc;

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
    pub tx: Sender<String>,
}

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
                let msg = format!(
                    r#"["room:{}",{{"objects":{},"gameTime":{}}}]"#,
                    room_name,
                    diff.to_json_string(),
                    report.game_time
                );
                payloads.insert(room_name.clone(), msg);
            }
            self.baselines.insert(room_name, snap.objects.clone());
        }

        let mut pushed = 0usize;
        self.subs.retain(|s| {
            for r in &s.rooms {
                if let Some(msg) = payloads.get(r) {
                    if s.tx.send(msg.clone()).is_err() {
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
            id: 1,
            user_id: Some("u1".into()),
            rooms,
            tx,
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
