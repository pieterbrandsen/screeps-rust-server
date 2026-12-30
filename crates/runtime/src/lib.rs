//! Pluggable per-account runner runtime (`Strict`, `FastJs`, `Native`).
//!
//! ONLY `runtime` (and transitively `server`) may link `v8`.

pub mod cli_js;
pub mod doc_reuse;
#[cfg(feature = "v8-runtime")]
pub mod bot_process;
#[cfg(feature = "v8-runtime")]
pub mod js_host;
pub mod native_starter;
pub mod sched;
pub mod server_isolate;
pub mod store;
pub mod typed_view;
pub mod v8_host;

use engine::intents::UserIntents;
use engine::runner::{RunJob, RunOutput};
use engine::world::{RoomSnapshot, RoomTerrain, World};
use engine::doc::{Atom, Obj, Val};
use engine::system::{intent_schema, sanitize_intent, UNSUPPORTED_INTENTS};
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
        self.world.visible_rooms(self.user_id).into_iter().collect()
    }

    pub fn room(&self, name: &str) -> Option<&'a Arc<RoomSnapshot>> {
        let visible = self.world.is_visible(self.user_id, name);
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
            .of(id)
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
            .entry("createConstructionSite".to_string())
            .or_default()
            .push(o);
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
            // No part of the game API sends these, and nothing would carry them out.
            if UNSUPPORTED_INTENTS.contains(&name.as_str()) {
                continue;
            }
            if id == "global" {
                let orders = payload.as_arr().into_iter().flatten().filter_map(|item| known_fields(name, item));
                let orders = orders.map(|order| sanitize_intent(name, &order, &no_custom_orders)).collect();
                intents.global.insert(name.clone(), orders);
                continue;
            }
            if id != "room" {
                if let Some(order) = known_fields(name, payload) {
                    let order = sanitize_intent(name, &order, &no_custom_orders);
                    intents.objects.of(id).insert(name.clone(), order);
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
        assert_eq!(view.my_creeps_in("W9N9").count(), 0);

        let mut intents = UserIntents::default();
        let mut em = IntentEmitter::new(&mut intents);
        em.move_dir("c1", 3);
        em.create_creep("sp1", "Harvester1", &["work", "carry", "move"]);
        assert_eq!(intents.objects.get("c1").unwrap()["move"].get("direction").and_then(Val::as_f64), Some(3.0));
        assert!(intents.objects.get("sp1").unwrap().contains_key("createCreep"));
    }

    #[test]
    fn an_observed_room_is_visible_to_the_observer_only() {
        let object = |text: &str| match Val::from_json(&util::json::parse(text).unwrap()) {
            Val::Obj(o) => o,
            _ => unreachable!(),
        };
        let mut world = World::new(Policy::default());
        let observer = object(r#"{"_id":"o1","type":"observer","user":"u1","observeRoom":"W5N0"}"#);
        let guest = object(r#"{"_id":"c2","type":"creep","user":"u2"}"#);
        for (room, docs) in [("W0N0", vec![Doc::new(1, observer), Doc::new(2, guest)]), ("W5N0", Vec::new())] {
            let (x, y) = engine::common::room_name_to_xy(room).unwrap();
            world.meta.insert(room.into(), x, y, engine::world::RoomStatus::Normal);
            world.rooms.insert(room.into(), Arc::new(RoomSnapshot::new(room.into(), docs)));
        }
        for user in ["u1", "u2"] {
            world.index.presence.entry(user.into()).or_default().insert("W0N0".into());
        }
        assert_eq!(BotView::new(&world, "u1").visible_rooms(), ["W0N0", "W5N0"]);
        assert!(BotView::new(&world, "u1").room("W5N0").is_some());
        assert_eq!(BotView::new(&world, "u2").visible_rooms(), ["W0N0"]);
        assert!(BotView::new(&world, "u2").room("W5N0").is_none());
    }

    #[test]
    fn market_and_power_creep_orders_are_read() {
        let result = util::json::parse(
            r#"{"intents":{"global":{"createOrder":[{"type":"buy","resourceType":"H","price":0.25,"totalAmount":9,"roomName":"E1N1"}],
                "createPowerCreep":[{"name":"a","className":"operator"},{"name":"b","className":"operator"}]},
                "s1":{"destroy":{}}}}"#,
        )
        .unwrap();
        let intents = read_intents(&result);
        assert_eq!(intents.global["createOrder"][0].get("price").and_then(Val::as_f64), Some(250.0));
        assert_eq!(intents.global["createPowerCreep"].len(), 2);
        assert!(intents.objects.is_empty(), "an order nothing carries out is not accepted");
    }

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
        assert_eq!(intents.objects.get("c1").unwrap()["move"].get("direction").and_then(Val::as_f64), Some(3.0));
        assert_eq!(intents.billable_count(), 4);
    }
}
