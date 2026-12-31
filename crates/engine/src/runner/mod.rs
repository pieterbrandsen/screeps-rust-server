//! Runner job/input/output types shared between `engine` and `runtime` (P1/P2).

pub mod data;
pub mod make;

use crate::intents::UserIntents;
use std::collections::HashMap;
use std::sync::Arc;
use util::json::{self, Json};
use util::jsstr::JsStr;

/// One module of a player's code, as `POST /api/user/code` takes it.
#[derive(Clone, Debug, PartialEq)]
pub enum CodeModule {
    Text(String),
    /// Base64 of a binary module such as compiled WebAssembly.
    Binary(String),
}

/// Shared, because the runner receives a player's whole code every tick.
pub type CodeModules = Arc<HashMap<String, CodeModule>>;

impl From<&str> for CodeModule {
    fn from(s: &str) -> Self {
        CodeModule::Text(s.to_string())
    }
}

impl From<String> for CodeModule {
    fn from(s: String) -> Self {
        CodeModule::Text(s)
    }
}

impl CodeModule {
    pub fn from_json(v: &Json) -> Option<Self> {
        if let Some(text) = v.as_str() {
            return Some(CodeModule::Text(text.to_string()));
        }
        let data = v.get("binary")?.as_str()?;
        Some(CodeModule::Binary(data.to_string()))
    }
}

/// Appends `{"name": "source" | {"binary": "..."}}` in a stable order.
pub fn write_modules_json(modules: &HashMap<String, CodeModule>, out: &mut String) {
    let mut names: Vec<&String> = modules.keys().collect();
    names.sort();
    out.push('{');
    for (i, name) in names.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json::write_json_string(out, name);
        out.push(':');
        match &modules[name] {
            CodeModule::Text(s) => json::write_json_string(out, s),
            CodeModule::Binary(s) => {
                out.push_str(r#"{"binary":"#);
                json::write_json_string(out, s);
                out.push('}');
            }
        }
    }
    out.push('}');
}

/// Reads a modules object; entries that are neither text nor binary are left out.
pub fn read_modules_json(v: &Json) -> HashMap<String, CodeModule> {
    let entries = v.as_obj().into_iter().flatten();
    entries
        .filter_map(|(name, m)| Some((name.clone(), CodeModule::from_json(m)?)))
        .collect()
}

#[derive(Clone, Debug)]
pub struct CodeBundle {
    pub branch: String,
    pub timestamp: u64,
    pub modules: CodeModules,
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
    pub memory: JsStr,
    pub segments: HashMap<u8, JsStr>,
    pub inter_shard_memory: JsStr,
}

#[derive(Clone, Debug, Default)]
pub struct RunOutput {
    pub user_id: String,
    pub intents: UserIntents,
    pub memory: Option<JsStr>,
    pub memory_segments: HashMap<u8, JsStr>,
    pub inter_shard_memory: Option<JsStr>,
    pub console_log: Vec<(String, bool)>,
    /// The bot was not asked anything, because it rests after a crash or could not start.
    pub is_resting: bool,
    /// The outcome of each console command of the player that is not hidden.
    pub console_results: Vec<String>,
    pub console_error: Option<String>,
    /// What the bot drew in the places it was asked about: a room, all rooms (`""`) or the world map (`"map"`).
    pub visuals: HashMap<String, String>,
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
