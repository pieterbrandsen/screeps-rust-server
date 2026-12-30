//! Pluggable per-account runner runtime (`Strict`, `FastJs`, `Native`).
//!
//! ONLY `runtime` (and transitively `server`) may link `v8`.

pub mod doc_reuse;
pub mod native_starter;
pub mod sched;
pub mod server_isolate;
pub mod store;
pub mod v8_host;

use engine::intents::UserIntents;
use engine::runner::{RunJob, RunOutput};
use engine::world::{RoomSnapshot, RoomTerrain, World};
use std::sync::Arc;

/// Per-account execution mode isolated behind `BotRunner`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunnerMode {
    /// Default: 1:1 vanilla JS API fidelity, safe against prototype patches.
    Strict,
    /// Opt-in for trusted JS/TS bots that do not patch global prototypes or Proxy.
    FastJs,
    /// Optional: in-process Rust bot runner (zero V8/JSON/ValueSerializer overhead).
    Native { bot_id: &'static str },
}

impl RunnerMode {
    pub fn as_log_str(&self) -> String {
        match self {
            RunnerMode::Strict => "strict".to_string(),
            RunnerMode::FastJs => "fast_js".to_string(),
            RunnerMode::Native { bot_id } => format!("native:{bot_id}"),
        }
    }
}

/// CPU metering strategy for bot execution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CpuMeter {
    /// OS thread CPU time (`CLOCK_THREAD_CPUTIME_ID` / `QueryThreadCycleTime`).
    Thread,
    /// Monotonic wall-clock time.
    Wall,
    /// Deterministic virtual budget per tick (for replays & tests).
    Fixed { ms_per_tick: f64 },
}

/// Safe read-only visibility-scoped view over `World` for `RunnerMode::Native`.
pub struct BotView<'a> {
    world: &'a World,
    user_id: &'a str,
}

impl<'a> BotView<'a> {
    pub fn new(world: &'a World, user_id: &'a str) -> Self {
        Self { world, user_id }
    }

    pub fn game_time(&self) -> u64 {
        self.world.game_time()
    }

    pub fn visible_rooms(&self) -> Vec<&'a str> {
        self.world
            .index
            .presence
            .get(self.user_id)
            .map(|set| {
                let mut v: Vec<&str> = set.iter().map(String::as_str).collect();
                v.sort_unstable();
                v
            })
            .unwrap_or_default()
    }

    pub fn room(&self, name: &str) -> Option<&'a Arc<RoomSnapshot>> {
        let visible = self
            .world
            .index
            .presence
            .get(self.user_id)
            .is_some_and(|s| s.contains(name));
        if visible {
            self.world.rooms.get(name)
        } else {
            None
        }
    }

    pub fn terrain(&self, name: &str) -> Option<&'a Arc<RoomTerrain>> {
        self.world.terrain.get(name)
    }

    /// Zero-copy slice of objects in a visible room.
    pub fn room_objects(&self, name: &str) -> Option<&'a [engine::doc::DocRef]> {
        self.room(name).map(|s| s.objects.as_slice())
    }

    pub fn user(&self) -> Option<&'a engine::world::UserState> {
        self.world.users.get(self.user_id)
    }

    pub fn gcl(&self) -> f64 {
        self.user().map(|u| u.gcl).unwrap_or(0.0)
    }

    pub fn power(&self) -> f64 {
        self.user().map(|u| u.power).unwrap_or(0.0)
    }

    pub fn money(&self) -> f64 {
        self.user().map(|u| u.money).unwrap_or(0.0)
    }

    pub fn cpu_limit(&self) -> u32 {
        self.user().map(|u| u.cpu).unwrap_or(0)
    }

    pub fn bucket(&self) -> i64 {
        self.user().map(|u| u.cpu_available).unwrap_or(0)
    }

    pub fn inter_shard_memory(&self) -> Option<&'a util::jsstr::JsStr> {
        self.user().map(|u| &u.inter_shard_memory)
    }

    pub fn market_orders(&self) -> &'a [engine::doc::DocRef] {
        self.world.market.orders.as_slice()
    }
}

/// Unified trait implemented by `Strict`, `FastJs`, and `Native` runners.
pub trait BotRunner: Send {
    fn mode(&self) -> RunnerMode;
    fn run(&mut self, world: &World, job: &RunJob) -> RunOutput;
}

/// Helper adapter allowing pure-Rust bots to implement `BotRunner` without V8.
pub trait NativeBot: Send {
    fn bot_id(&self) -> &'static str;
    fn tick(&mut self, view: &BotView<'_>, intents: &mut UserIntents);
}

pub struct NativeBotRunner<B: NativeBot> {
    bot: B,
}

impl<B: NativeBot> NativeBotRunner<B> {
    pub fn new(bot: B) -> Self {
        Self { bot }
    }
}

impl<B: NativeBot> BotRunner for NativeBotRunner<B> {
    fn mode(&self) -> RunnerMode {
        RunnerMode::Native {
            bot_id: self.bot.bot_id(),
        }
    }

    fn run(&mut self, world: &World, job: &RunJob) -> RunOutput {
        let mut out = RunOutput {
            user_id: job.user_id.clone(),
            runner_mode: self.mode().as_log_str(),
            ..Default::default()
        };
        let view = BotView::new(world, &job.user_id);
        self.bot.tick(&view, &mut out.intents);
        out
    }
}
