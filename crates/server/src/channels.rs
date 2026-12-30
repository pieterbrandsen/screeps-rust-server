//! The channels of a player that follow the game rather than an event: parts of their Memory, their resources, and the
//! dots of the world map.

use crate::tools_api;
use crate::AppState;
use engine::doc::{Obj, Val};
use engine::world::WorldView;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use util::json::{self, Json};

/// Reading Memory takes long, so a fast game fills these channels only so often.
const EVERY: Duration = Duration::from_secs(1);
const MEMORY: &str = "memory/";
const RESOURCES: &str = "resources";

/// What JavaScript makes of `"" + value`.
fn as_text(value: Option<&Json>) -> String {
    match value {
        None => "undefined".into(),
        Some(Json::Str(text)) => text.clone(),
        Some(Json::Obj(_)) => "[object Object]".into(),
        Some(Json::Arr(all)) => {
            let part = |v: &Json| if *v == Json::Null { String::new() } else { as_text(Some(v)) };
            all.iter().map(part).collect::<Vec<_>>().join(",")
        }
        Some(other) => other.to_json_string(),
    }
}

fn send_memory(state: &mut AppState, user: &str, topics: &[String]) {
    let Some(memory) = state.world.users.get(user).map(|u| u.memory.to_utf8_lossy()) else { return };
    let memory = json::parse(&memory).unwrap_or(Json::Null);
    for topic in topics {
        let found = tools_api::walk(&memory, &topic[MEMORY.len()..]);
        let text = found.map_or("Incorrect memory path".to_string(), as_text);
        state.broadcaster.send_own(user, topic, &Json::Str(text).to_json_string());
    }
}

fn send_resources(state: &mut AppState, user: &str) {
    let Some(u) = state.world.users.get(user) else { return };
    let mut all = Obj::new();
    for (resource, amount) in &u.resources {
        all.set(resource.as_str().into(), Val::Num(*amount));
    }
    all.set("credits".into(), Val::Num(u.money / 1000.0));
    state.broadcaster.send_own(user, RESOURCES, &all.to_json_string());
}

/// What somebody gets as soon as they follow a channel.
pub fn greet(state: &mut AppState, sub_id: u64, channel: &str) {
    let Some(user) = state.broadcaster.user_of(sub_id) else { return };
    let Some(topic) = channel.strip_prefix("user:").and_then(|c| c.strip_prefix(&user)).and_then(|c| c.strip_prefix('/')) else {
        return;
    };
    if topic.starts_with(MEMORY) {
        send_memory(state, &user, &[topic.to_string()]);
    } else if topic == RESOURCES {
        send_resources(state, &user);
    }
}

/// Runs after every tick.
pub fn send(state: &mut AppState, view: &WorldView) {
    if !state.broadcaster.has_subscribers() {
        return;
    }
    state.broadcaster.send_dots(view);
    if state.channels_sent.is_some_and(|last| last.elapsed() < EVERY) {
        return;
    }
    state.channels_sent = Some(Instant::now());
    let mut asked: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (user, topic) in state.broadcaster.followed(MEMORY) {
        asked.entry(user).or_default().push(topic);
    }
    for (user, topics) in asked {
        send_memory(state, &user, &topics);
    }
    for (user, _) in state.broadcaster.followed(RESOURCES) {
        send_resources(state, &user);
    }
}
