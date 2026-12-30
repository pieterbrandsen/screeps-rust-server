//! Pluggable per-account runner runtime (`Strict`, `FastJs`, `Native`).
//!
//! ONLY `runtime` (and transitively `server`) may link `v8`.

pub mod doc_reuse;
#[cfg(feature = "v8-runtime")]
pub mod js_host;
pub mod native_starter;
pub mod sched;
pub mod server_isolate;
pub mod store;
pub mod v8_host;

use engine::intents::UserIntents;
use engine::runner::{RunJob, RunOutput};
use engine::world::{RoomSnapshot, RoomTerrain, World};
use engine::doc::{Atom, Obj, Val};
use engine::system::{intent_schema, sanitize_intent};
use std::sync::Arc;
use util::json::Json;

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

/// Reads the orders a JS bot gave this tick, as `__krebs_run_tick` returns them.
pub fn read_intents(result: &Json) -> UserIntents {
    let mut intents = UserIntents::new();
    let no_custom_orders = Default::default();
    for (id, by_name) in result.get("intents").and_then(|v| v.as_obj()).into_iter().flatten() {
        let Some(by_name) = by_name.as_obj() else { continue };
        for (name, payload) in by_name {
            if id == "global" {
                for order in payload.as_arr().into_iter().flatten().filter_map(|item| known_fields(name, item)) {
                    let order = sanitize_intent(name, &order, &no_custom_orders);
                    intents.global.entry(name.clone()).or_default().push(order);
                }
                continue;
            }
            if id != "room" {
                if let Some(order) = known_fields(name, payload) {
                    let order = sanitize_intent(name, &order, &no_custom_orders);
                    intents.objects.entry(id.clone()).or_default().insert(name.clone(), order);
                }
                continue;
            }
            for item in payload.as_arr().into_iter().flatten() {
                let room = item.get("roomName").and_then(|v| v.as_str());
                if let (Some(room), Some(order)) = (room, known_fields(name, item)) {
                    let orders = intents.rooms.entry(room.to_string()).or_default();
                    orders.entry(name.clone()).or_default().push(order);
                }
            }
        }
    }
    intents
}

/// The fields an order of this name has, or nothing when there is no such order. Players write
/// the rest, and every field name that becomes an `Atom` stays in memory for good.
fn known_fields(name: &str, payload: &Json) -> Option<Obj> {
    let fields = intent_schema(name)?;
    payload.as_obj()?;
    let plain = |v: &Json| match v {
        Json::Obj(_) | Json::Arr(_) => Val::str("[object Object]"),
        other => Val::from_json(other),
    };
    let mut order = Obj::new();
    for (field, _) in fields {
        let value = match payload.get(field) {
            Some(Json::Arr(items)) => Val::Arr(items.iter().map(plain).collect()),
            Some(other) => plain(other),
            None => continue,
        };
        order.set(Atom::new(field), value);
    }
    Some(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_room_order_given_twice_in_one_tick_is_kept_twice() {
        let result = util::json::parse(
            r#"{"intents":{"room":{"createConstructionSite":[
                {"roomName":"E1N1","x":10,"y":10},{"roomName":"E1N1","x":11,"y":10},
                {"roomName":"E2N1","x":12,"y":10}]},"c1":{"move":{"direction":3}}}}"#,
        )
        .unwrap();
        let intents = read_intents(&result);
        let sites = |room: &str| -> Vec<f64> {
            intents.rooms[room]["createConstructionSite"]
                .iter()
                .map(|o| o.get("x").and_then(Val::as_f64).unwrap())
                .collect()
        };
        assert_eq!(sites("E1N1"), [10.0, 11.0]);
        assert_eq!(sites("E2N1"), [12.0]);
        assert_eq!(intents.objects["c1"]["move"].get("direction").and_then(Val::as_f64), Some(3.0));
        assert_eq!(intents.billable_count(), 4);
    }
}
