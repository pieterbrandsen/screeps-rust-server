// mirror: @screeps/driver/lib/runtime/data.js
// parity: FAITHFUL
//! Runner input builder (`RunInput`) from published `World` state.

use crate::runner::RunInput;
use crate::world::World;
use std::collections::HashMap;
use std::sync::Arc;
use util::jsstr::JsStr;

pub fn build_input(world: &World, user_id: &str) -> RunInput {
    let mut visible_rooms = Vec::new();
    let mut room_blobs = Vec::new();
    let mut event_logs = Vec::new();

    if let Some(rooms) = world.index.presence.get(user_id) {
        let mut names: Vec<String> = rooms.iter().cloned().collect();
        names.sort();
        for name in names {
            if let Some(snap) = world.rooms.get(&name) {
                visible_rooms.push(name.clone());
                room_blobs.push((name.clone(), snap.blob().clone()));
                if let Some(ev) = &snap.event_log {
                    event_logs.push((name, ev.clone()));
                }
            }
        }
    }

    let (memory, segments, inter_shard_memory) = match world.users.get(user_id) {
        Some(u) => (
            u.memory.clone(),
            u.segments.clone(),
            u.inter_shard_memory.clone(),
        ),
        None => (JsStr::from_utf8("{}"), HashMap::new(), JsStr::empty()),
    };

    let meta_json = Arc::from(format!(
        r#"{{"gameTime":{},"userId":"{}"}}"#,
        world.game_time(),
        user_id
    ));

    RunInput {
        meta_json,
        room_blobs,
        event_logs,
        visible_rooms,
        memory,
        segments,
        inter_shard_memory,
        allow_doc_reuse: true,
    }
}
