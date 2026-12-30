// mirror: @screeps/driver/lib/runtime/data.js
// parity: FAITHFUL
//! What a player's run starts from besides the world itself, which every runner reads directly.

use crate::runner::RunInput;
use crate::world::World;
use std::collections::HashMap;
use util::jsstr::JsStr;

/// Built for every player on every tick, so it holds only what a runner reads.
pub fn build_input(world: &World, user_id: &str) -> RunInput {
    match world.users.get(user_id) {
        Some(u) => RunInput {
            memory: u.memory.clone(),
            segments: u.segments.clone(),
            inter_shard_memory: u.inter_shard_memory.clone(),
        },
        None => RunInput {
            memory: JsStr::from_utf8("{}"),
            segments: HashMap::new(),
            inter_shard_memory: JsStr::empty(),
        },
    }
}
