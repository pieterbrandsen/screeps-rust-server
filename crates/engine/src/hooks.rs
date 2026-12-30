//! Frozen extension hooks for processor and engine lifecycle events.

use crate::doc::{DocRef, Obj};
use crate::world::World;
use std::collections::HashMap;
use std::sync::Arc;

/// Hook callbacks fired inside P3 room processing.
#[derive(Default)]
pub struct ProcessorHooks {
    /// Records real energy/resource amounts for pickup, withdraw, drop, and transferEnergy
    /// (so history/tracker mods get exact amounts without altering vanilla `actionLog`).
    pub actionlog_amounts: Option<Arc<dyn Fn(&str, &str, &str, f64) + Send + Sync>>,
    /// Custom intent handlers registered by mods (`intent_name -> handler`).
    pub custom_intents: HashMap<String, Arc<dyn Fn(&str, &str, &Obj) + Send + Sync>>,
}

/// What changed in one room, tick by tick.
#[derive(Clone, Debug)]
pub struct HistoryChunk {
    pub room: String,
    pub base: u64,
    pub timestamp_ms: u64,
    /// The tick, and every object that changed in it: its id, and what it became if it is still there.
    pub ticks: Vec<(u64, Vec<(String, Option<DocRef>)>)>,
}

impl HistoryChunk {
    pub fn to_json(&self) -> String {
        let Self { room, base, timestamp_ms, ticks } = self;
        let mut out = format!(r#"{{"timestamp":{timestamp_ms},"room":"{room}","base":{base},"ticks":{{"#);
        for (i, (tick, changes)) in ticks.iter().enumerate() {
            out.push_str(if i > 0 { ",\"" } else { "\"" });
            out.push_str(&tick.to_string());
            out.push_str("\":{");
            for (i, (id, doc)) in changes.iter().enumerate() {
                out.push_str(if i > 0 { ",\"" } else { "\"" });
                out.push_str(id);
                out.push_str("\":");
                out.push_str(doc.as_ref().map_or("null", |d| d.json()));
            }
            out.push('}');
        }
        out.push_str("}}");
        out
    }
}

/// Engine-level lifecycle hooks registered by compiled Rust mods or server host.
#[derive(Default)]
pub struct EngineHooks {
    pub init: Option<Arc<dyn Fn(&mut World) + Send + Sync>>,
    pub history_fill_gaps: Option<Arc<dyn Fn(&World, u64) + Send + Sync>>,
    /// Gets a room's history of `history_chunk_size` ticks. Runs inside the tick, so leave the writing
    /// of the text (`HistoryChunk::to_json`) to another thread.
    pub history_buffered: Option<Arc<dyn Fn(HistoryChunk) + Send + Sync>>,
    pub crons: Vec<(String, Arc<dyn Fn(&mut World, u64) + Send + Sync>)>,
    pub gen_room: Option<Arc<dyn Fn(&mut World, &str) + Send + Sync>>,
    pub main_loop_stage: Option<Arc<dyn Fn(&mut World, &str) + Send + Sync>>,
    pub next_tick_delay: Option<Arc<dyn Fn(&World, u64) -> u64 + Send + Sync>>,
}

impl std::fmt::Debug for ProcessorHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessorHooks")
            .field("actionlog_amounts", &self.actionlog_amounts.is_some())
            .field("custom_intents", &self.custom_intents.len())
            .finish()
    }
}

impl std::fmt::Debug for EngineHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineHooks")
            .field("crons", &self.crons.len())
            .finish()
    }
}
