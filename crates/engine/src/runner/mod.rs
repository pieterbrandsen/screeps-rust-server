//! Runner job/input/output types shared between `engine` and `runtime` (P1/P2).

pub mod data;
pub mod make;

use crate::intents::UserIntents;
use crate::world::RoomBlob;
use std::collections::HashMap;
use std::sync::Arc;
use util::jsstr::JsStr;

#[derive(Clone, Debug)]
pub struct CodeBundle {
    pub branch: String,
    pub timestamp: u64,
    pub modules: HashMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct RunJob {
    pub user_id: String,
    pub game_time: u64,
    pub cpu_limit: u32,
    pub cpu_bucket: i64,
    pub runner_mode: String,
    pub code: Arc<CodeBundle>,
    pub input: RunInput,
}

#[derive(Clone, Debug)]
pub struct RunInput {
    pub meta_json: Arc<str>,
    pub room_blobs: Vec<(String, Arc<RoomBlob>)>,
    pub event_logs: Vec<(String, Arc<str>)>,
    pub visible_rooms: Vec<String>,
    pub memory: JsStr,
    pub segments: HashMap<u8, JsStr>,
    pub inter_shard_memory: JsStr,
    pub allow_doc_reuse: bool,
}

#[derive(Clone, Debug, Default)]
pub struct RunOutput {
    pub user_id: String,
    pub intents: UserIntents,
    pub memory: Option<JsStr>,
    pub memory_segments: HashMap<u8, JsStr>,
    pub inter_shard_memory: Option<JsStr>,
    pub console_log: Vec<String>,
    pub console_error: Option<String>,
    pub visuals: HashMap<String, Vec<String>>,
    pub cpu_used_raw_ms: f64,
    pub cpu_used_clean_ms: f64,
    pub timed_out: bool,
    pub wall_reset: bool,
    pub total_error: bool,
    pub fatal_error: Option<String>,
    pub runner_mode: String,
}

impl RunOutput {
    /// Vanilla CPU billing: `ceil(usedClean + 0.2 * billableIntentCount)`.
    pub fn billed_cpu(&self) -> u32 {
        if self.total_error || self.wall_reset {
            return 0;
        }
        let billable = self.intents.billable_count() as f64;
        (self.cpu_used_clean_ms + 0.2 * billable).ceil().max(0.0) as u32
    }
}
