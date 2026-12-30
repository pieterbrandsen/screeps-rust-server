// mirror: @screeps/engine/src/processor.js
// parity: FAITHFUL
//! Room & global tick processor (P3 parallel active rooms, P4 serial install/IDs/seq, P5 global).

pub mod controllers;
pub mod creeps;
pub mod global;
pub mod global_market;
pub mod global_power;
pub mod hot_room;
pub mod market;
pub mod movement;
pub mod npc;
pub mod power_creeps;
pub mod room_orders;
pub mod room_tick;
pub mod rules;
pub mod scope;
pub mod source;
pub mod spawns;
pub mod stronghold;
pub mod structures;
pub mod upkeep;

use crate::doc::DocRef;
use crate::world::RoomSnapshot;
use std::sync::Arc;

#[derive(Debug)]
pub struct RoomCrash {
    pub room: String,
    pub message: String,
}

#[derive(Debug)]
pub struct RoomOutcome {
    pub room: String,
    /// `None` keeps the previous `Arc<RoomSnapshot>` pointer-equal (zero allocation / zero diff).
    pub next: Option<Arc<RoomSnapshot>>,
    pub added_ids: Vec<String>,
    pub removed_ids: Vec<String>,
    pub notifications: Vec<(String, String)>,
    pub crash: Option<RoomCrash>,
    pub updated_docs: Vec<DocRef>,
}
