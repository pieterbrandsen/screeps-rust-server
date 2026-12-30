//! Pluggable per-account runner runtime (`Strict`, `FastJs`, `Native`).
//!
//! ONLY `runtime` (and transitively `server`) may link `v8`.

pub mod cli_js;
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

    pub fn user_id(&self) -> &'a str {
        self.user_id
    }

    /// Lazy zero-alloc iterator over the caller's own creeps in a visible room.
    pub fn my_creeps_in(&self, room: &str) -> impl Iterator<Item = &'a engine::doc::DocRef> {
        let uid = self.user_id;
        self.room_objects(room)
            .into_iter()
            .flatten()
            .filter(move |d| {
                d.get("type").and_then(engine::doc::Val::as_str) == Some("creep")
                    && d.get("user").and_then(engine::doc::Val::as_str) == Some(uid)
            })
    }

    /// Lazy zero-alloc iterator over hostile creeps in a visible room.
    pub fn hostile_creeps_in(&self, room: &str) -> impl Iterator<Item = &'a engine::doc::DocRef> {
        let uid = self.user_id;
        self.room_objects(room)
            .into_iter()
            .flatten()
            .filter(move |d| {
                d.get("type").and_then(engine::doc::Val::as_str) == Some("creep")
                    && d.get("user").and_then(engine::doc::Val::as_str) != Some(uid)
            })
    }

    /// Lazy zero-alloc iterator over energy sources in a visible room.
    pub fn sources_in(&self, room: &str) -> impl Iterator<Item = &'a engine::doc::DocRef> {
        self.room_objects(room)
            .into_iter()
            .flatten()
            .filter(|d| d.get("type").and_then(engine::doc::Val::as_str) == Some("source"))
    }

    /// Returns the controller in a visible room, if present.
    pub fn controller_in(&self, room: &str) -> Option<&'a engine::doc::DocRef> {
        self.room_objects(room)?
            .iter()
            .find(|d| d.get("type").and_then(engine::doc::Val::as_str) == Some("controller"))
    }

    /// Lazy zero-alloc iterator over the caller's own spawns in a visible room.
    pub fn my_spawns_in(&self, room: &str) -> impl Iterator<Item = &'a engine::doc::DocRef> {
        let uid = self.user_id;
        self.room_objects(room)
            .into_iter()
            .flatten()
            .filter(move |d| {
                d.get("type").and_then(engine::doc::Val::as_str) == Some("spawn")
                    && d.get("user").and_then(engine::doc::Val::as_str) == Some(uid)
            })
    }

    /// Lazy zero-alloc iterator over all structures of `structure_type` in a visible room.
    pub fn objects_of_type_in<'b>(
        &self,
        room: &str,
        obj_type: &'b str,
    ) -> impl Iterator<Item = &'a engine::doc::DocRef> + 'b
    where
        'a: 'b,
    {
        self.room_objects(room)
            .into_iter()
            .flatten()
            .filter(move |d| d.get("type").and_then(engine::doc::Val::as_str) == Some(obj_type))
    }
}

/// Typed ergonomic intent writer over `UserIntents` for `NativeBot` implementations.
pub struct IntentEmitter<'a> {
    intents: &'a mut UserIntents,
}

impl<'a> IntentEmitter<'a> {
    pub fn new(intents: &'a mut UserIntents) -> Self {
        Self { intents }
    }

    fn set_obj(&mut self, id: &str, intent: &str, payload: engine::doc::Obj) {
        self.intents
            .objects
            .entry(id.to_string())
            .or_default()
            .insert(intent.to_string(), payload);
    }

    pub fn move_dir(&mut self, creep_id: &str, direction: u8) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("direction"), engine::doc::Val::Num(direction as f64));
        self.set_obj(creep_id, "move", o);
    }

    pub fn harvest(&mut self, creep_id: &str, target_id: &str) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("id"), engine::doc::Val::str(target_id));
        self.set_obj(creep_id, "harvest", o);
    }

    pub fn transfer(&mut self, creep_id: &str, target_id: &str, resource: &str, amount: f64) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("id"), engine::doc::Val::str(target_id));
        o.set(engine::atom!("resourceType"), engine::doc::Val::str(resource));
        o.set(engine::atom!("amount"), engine::doc::Val::Num(amount));
        self.set_obj(creep_id, "transfer", o);
    }

    pub fn withdraw(&mut self, creep_id: &str, target_id: &str, resource: &str, amount: f64) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("id"), engine::doc::Val::str(target_id));
        o.set(engine::atom!("resourceType"), engine::doc::Val::str(resource));
        o.set(engine::atom!("amount"), engine::doc::Val::Num(amount));
        self.set_obj(creep_id, "withdraw", o);
    }

    pub fn pickup(&mut self, creep_id: &str, target_id: &str) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("id"), engine::doc::Val::str(target_id));
        self.set_obj(creep_id, "pickup", o);
    }

    pub fn drop_res(&mut self, creep_id: &str, resource: &str, amount: f64) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("resourceType"), engine::doc::Val::str(resource));
        o.set(engine::atom!("amount"), engine::doc::Val::Num(amount));
        self.set_obj(creep_id, "drop", o);
    }

    pub fn upgrade_controller(&mut self, creep_id: &str, controller_id: &str) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("id"), engine::doc::Val::str(controller_id));
        self.set_obj(creep_id, "upgradeController", o);
    }

    pub fn build(&mut self, creep_id: &str, site_id: &str) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("id"), engine::doc::Val::str(site_id));
        self.set_obj(creep_id, "build", o);
    }

    pub fn repair(&mut self, creep_id: &str, target_id: &str) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("id"), engine::doc::Val::str(target_id));
        self.set_obj(creep_id, "repair", o);
    }

    pub fn attack(&mut self, attacker_id: &str, target_id: &str) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("id"), engine::doc::Val::str(target_id));
        self.set_obj(attacker_id, "attack", o);
    }

    pub fn ranged_attack(&mut self, attacker_id: &str, target_id: &str) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("id"), engine::doc::Val::str(target_id));
        self.set_obj(attacker_id, "rangedAttack", o);
    }

    pub fn heal(&mut self, healer_id: &str, target_id: &str) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("id"), engine::doc::Val::str(target_id));
        self.set_obj(healer_id, "heal", o);
    }

    pub fn ranged_heal(&mut self, healer_id: &str, target_id: &str) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("id"), engine::doc::Val::str(target_id));
        self.set_obj(healer_id, "rangedHeal", o);
    }

    pub fn say(&mut self, creep_id: &str, message: &str, is_public: bool) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("message"), engine::doc::Val::str(message));
        o.set(engine::atom!("isPublic"), engine::doc::Val::Bool(is_public));
        self.set_obj(creep_id, "say", o);
    }

    pub fn create_creep(&mut self, spawn_id: &str, name: &str, body: &[&str]) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("name"), engine::doc::Val::str(name));
        let arr = body.iter().map(|p| engine::doc::Val::str(*p)).collect();
        o.set(engine::atom!("body"), engine::doc::Val::Arr(arr));
        self.set_obj(spawn_id, "createCreep", o);
    }

    pub fn create_construction_site(&mut self, room: &str, x: u8, y: u8, structure_type: &str) {
        let mut o = engine::doc::Obj::new();
        o.set(engine::atom!("roomName"), engine::doc::Val::str(room));
        o.set(engine::atom!("x"), engine::doc::Val::Num(x as f64));
        o.set(engine::atom!("y"), engine::doc::Val::Num(y as f64));
        o.set(engine::atom!("structureType"), engine::doc::Val::str(structure_type));
        self.intents
            .rooms
            .entry(room.to_string())
            .or_default()
            .insert("createConstructionSite".to_string(), o);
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

#[cfg(test)]
mod tests {
    use super::*;
    use engine::doc::{Doc, Obj, Val};
    use engine::policy::Policy;

    #[test]
    fn bot_view_filters_visibility_and_emitter_writes_intents() {
        let mut world = World::new(Policy::default());
        let mut c1 = Obj::new();
        c1.set(engine::atom!("_id"), Val::str("c1"));
        c1.set(engine::atom!("type"), Val::str("creep"));
        c1.set(engine::atom!("user"), Val::str("u1"));
        let mut c2 = Obj::new();
        c2.set(engine::atom!("_id"), Val::str("c2"));
        c2.set(engine::atom!("type"), Val::str("creep"));
        c2.set(engine::atom!("user"), Val::str("u2"));
        world.rooms.insert(
            "W0N0".into(),
            Arc::new(RoomSnapshot::new(
                "W0N0".into(),
                vec![Doc::new(1, c1), Doc::new(2, c2)],
            )),
        );
        world.index.presence.entry("u1".into()).or_default().insert("W0N0".into());

        let view = BotView::new(&world, "u1");
        assert_eq!(view.my_creeps_in("W0N0").count(), 1);
        assert_eq!(view.hostile_creeps_in("W0N0").count(), 1);
        assert_eq!(view.my_creeps_in("W9N9").count(), 0); // not visible

        let mut intents = UserIntents::default();
        let mut em = IntentEmitter::new(&mut intents);
        em.move_dir("c1", 3);
        em.create_creep("sp1", "Harvester1", &["work", "carry", "move"]);
        assert_eq!(intents.objects["c1"]["move"].get("direction").and_then(Val::as_f64), Some(3.0));
        assert!(intents.objects["sp1"].contains_key("createCreep"));
    }
}
