//! A room gains and loses the same energy on the hot path as on the vanilla path, by the official
//! engine's rules (`sources/tick.js`, `creeps/harvest.js`, `_create-energy.js`).

use engine::doc::{Doc, Id, Obj, Val};
use engine::intents::{TypedIntent, UserIntents};
use engine::policy::{Compat, Policy};
use engine::runner::RunOutput;
use engine::tick::TickEngine;
use engine::world::{RoomSnapshot, RoomStatus, RoomTerrain, TerrainStore, UserState, World};
use std::sync::Arc;
use util::json;

const ROOM: &str = "E1N1";
const START: u64 = 1000;

fn obj(text: &str) -> Obj {
    match Val::from_json(&json::parse(text).unwrap()) {
        Val::Obj(o) => o,
        other => panic!("not an object: {other:?}"),
    }
}

fn source(energy: u32, capacity: u32, timer: &str) -> String {
    format!(
        r#"{{"_id":"a1","type":"source","room":"{ROOM}","x":10,"y":10,"energy":{energy},"energyCapacity":{capacity},"nextRegenerationTime":{timer}}}"#
    )
}

/// A creep next to the source with `work` WORK parts, one CARRY and one MOVE, holding `energy`.
fn creep(work: usize, energy: u32) -> String {
    let work = r#"{"type":"work","hits":100},"#.repeat(work);
    format!(
        r#"{{"_id":"c1","type":"creep","name":"m","user":"owner","room":"{ROOM}","x":11,"y":10,"hits":300,"hitsMax":300,"body":[{work}{{"type":"carry","hits":100}},{{"type":"move","hits":100}}],"store":{{"energy":{energy}}},"storeCapacity":50,"fatigue":0,"ageTime":90000}}"#
    )
}

struct Room {
    world: World,
    engine: TickEngine,
}

impl Room {
    fn new(hot: bool, objects: &[String]) -> Self {
        let mut world = World::new(Policy::new(1, Compat::Private));
        world.policy.vclock.game_time = START;
        let (x, y) = engine::common::room_name_to_xy(ROOM).unwrap();
        world.meta.insert(ROOM.into(), x, y, RoomStatus::Normal);
        let mut terrain = TerrainStore::new();
        terrain.insert(ROOM.into(), Arc::new(RoomTerrain::from_row_major_digits(&vec![b'0'; 2500])));
        world.terrain = Arc::new(terrain);
        let docs: Vec<_> = objects.iter().enumerate().map(|(i, t)| Doc::new(i as u64 + 1, obj(t))).collect();
        for d in &docs {
            world.index.object_room.insert(d.id().unwrap().into(), ROOM.into());
        }
        world.rooms.insert(ROOM.into(), Arc::new(RoomSnapshot::new(ROOM.into(), docs)));
        let mut u = UserState::new("owner".into(), "owner".into(), 20, 0);
        Arc::make_mut(&mut u.code_modules).insert("main".into(), "".into());
        world.users.insert("owner".into(), u);
        world.index.presence.entry("owner".into()).or_default().insert(ROOM.into());
        let mut engine = TickEngine::new(1, None);
        engine.publish_view = !hot;
        Self { world, engine }
    }

    fn controller(owner: bool) -> String {
        let user = if owner { r#""user":"owner","level":1,"downgradeTime":900000,"# } else { "" };
        format!(r#"{{"_id":"b1",{user}"type":"controller","room":"{ROOM}","x":40,"y":40}}"#)
    }

    fn tick(&mut self, intents: &[TypedIntent]) {
        let s = self.engine.step(&mut self.world, Vec::new(), |_, job| RunOutput {
            user_id: job.user_id.clone(),
            intents: UserIntents { typed: intents.to_vec(), ..Default::default() },
            ..Default::default()
        });
        assert!(s.crashed_rooms.is_empty(), "{:?}", s.crashed_rooms);
    }

    fn harvest(&mut self) {
        self.tick(&[TypedIntent::Harvest { actor: id("c1"), target: id("a1") }]);
    }

    /// `(type, energy)` of every object, in the room's order.
    fn energy(&mut self) -> Vec<(String, f64)> {
        self.world.flush_all_hot_rooms();
        let of = |d: &Doc| {
            let store = d.get("store").and_then(Val::as_obj).and_then(|s| s.get("energy"));
            store.or(d.get("energy")).and_then(Val::as_f64).unwrap_or(0.0)
        };
        let docs = &self.world.rooms[ROOM].objects;
        docs.iter().map(|d| (d.get("type").and_then(Val::as_str).unwrap().to_string(), of(d))).collect()
    }

    fn of(&mut self, kind: &str) -> Vec<f64> {
        self.energy().into_iter().filter(|x| x.0 == kind).map(|x| x.1).collect()
    }

    fn capacity(&mut self) -> f64 {
        self.world.flush_all_hot_rooms();
        let docs = &self.world.rooms[ROOM].objects;
        let s = docs.iter().find(|d| d.id() == Some("a1")).unwrap();
        s.get("energyCapacity").and_then(Val::as_f64).unwrap()
    }
}

fn id(s: &str) -> Id {
    Id::try_from_str(s).unwrap()
}

#[test]
fn a_full_source_nobody_harvests_stays_as_it_is() {
    for hot in [false, true] {
        let mut r = Room::new(hot, &[Room::controller(true), source(3000, 3000, "null"), creep(1, 10)]);
        // The hot path runs this tick, and has no `drop`, so the next one is vanilla in both modes.
        r.tick(&[TypedIntent::Move { actor: id("c1"), direction: 3 }]);
        assert_eq!(!r.world.hot_rooms.is_empty(), hot);
        r.tick(&[TypedIntent::Drop { actor: id("c1"), resource: "energy".into(), amount: 1.0 }]);
        let s = r.world.rooms[ROOM].objects.iter().find(|d| d.id() == Some("a1")).unwrap();
        let timer = s.get("nextRegenerationTime").and_then(Val::as_f64);
        assert_eq!((r.of("source")[0], timer), (3000.0, None), "hot={hot}");
    }
}

#[test]
fn a_source_harvested_every_tick_refills_on_time() {
    for hot in [false, true] {
        let mut r = Room::new(hot, &[Room::controller(true), source(3000, 3000, "null"), creep(1, 0)]);
        // The timer starts with the first harvest, at START, for START + 300; the engine refills one
        // tick early (`gameTime >= nextRegenerationTime - 1`).
        for _ in 0..299 {
            r.harvest();
        }
        assert_eq!(r.of("source"), [3000.0 - 2.0 * 299.0], "hot={hot}");
        r.harvest();
        assert_eq!(r.of("source"), [3000.0], "hot={hot}");
        r.harvest();
        assert_eq!(r.of("source"), [2998.0], "hot={hot}");
    }
}

#[test]
fn a_source_nobody_harvests_still_refills() {
    let mut r = Room::new(false, &[Room::controller(true), source(100, 3000, "1010")]);
    for _ in 0..9 {
        r.tick(&[]);
    }
    assert_eq!(r.of("source"), [100.0]);
    r.tick(&[]);
    assert_eq!(r.of("source"), [3000.0]);
}

#[test]
fn an_owned_rooms_source_gets_its_capacity_at_once() {
    for hot in [false, true] {
        let mut r = Room::new(hot, &[Room::controller(true), source(1500, 1500, "null"), creep(1, 0)]);
        r.harvest();
        assert_eq!((r.of("source")[0], r.capacity()), (1498.0, 3000.0), "hot={hot}");
    }
    let mut r = Room::new(false, &[Room::controller(false), source(3000, 3000, "null"), creep(1, 0)]);
    r.harvest();
    assert_eq!((r.of("source")[0], r.capacity()), (1500.0, 1500.0));
}

#[test]
fn what_a_full_creep_harvests_falls_on_the_ground() {
    for hot in [false, true] {
        let mut r = Room::new(hot, &[Room::controller(true), source(3000, 3000, "null"), creep(5, 45)]);
        r.harvest();
        assert_eq!(r.of("creep"), [50.0], "hot={hot}");
        // 10 harvested, 5 kept.
        assert_eq!(r.of("source"), [2990.0], "hot={hot}");
        assert_eq!(r.of("energy"), [4.0], "hot={hot}");
        // The next 10 join the pile. It loses 1 to decay every tick, also on the first.
        r.harvest();
        assert_eq!(r.of("energy"), [13.0], "hot={hot}");
        assert_eq!(r.of("source"), [2980.0], "hot={hot}");
    }
}

#[test]
fn overflow_goes_into_a_container_under_the_creep_first() {
    let container = format!(
        r#"{{"_id":"d1","type":"container","room":"{ROOM}","x":11,"y":10,"hits":250000,"hitsMax":250000,"store":{{"energy":1994}},"storeCapacity":2000,"nextDecayTime":900000}}"#
    );
    let mut r = Room::new(false, &[Room::controller(true), source(3000, 3000, "null"), creep(5, 50), container]);
    r.harvest();
    assert_eq!(r.of("container"), [2000.0]);
    assert_eq!(r.of("energy"), [3.0]);
}

#[test]
fn leaving_the_hot_path_keeps_the_objects_in_order() {
    let objects = [Room::controller(true), source(3000, 3000, "null"), creep(1, 0)];
    let (mut hot, mut vanilla) = (Room::new(true, &objects), Room::new(false, &objects));
    hot.harvest();
    vanilla.harvest();
    assert!(!hot.world.hot_rooms.is_empty(), "the hot path ran");
    assert_eq!(hot.energy(), vanilla.energy());
}

/// In a generated or edited world these can stand on open ground, so the terrain does not stop a creep.
#[test]
fn a_creep_never_walks_onto_a_controller_source_or_mineral() {
    let mineral = format!(r#"{{"_id":"e1","type":"mineral","room":"{ROOM}","x":12,"y":9,"mineralType":"H","mineralAmount":5000}}"#);
    let controller = Room::controller(true).replace(r#""x":40,"y":40"#, r#""x":12,"y":11"#);
    let objects = [controller, source(3000, 3000, "null"), mineral, creep(1, 0)];
    // North-east to the mineral, south-east to the controller, west to the source, and east to open ground.
    for (direction, goes_to) in [(2, 11.0), (4, 11.0), (7, 11.0), (3, 12.0)] {
        for hot in [false, true] {
            let mut r = Room::new(hot, &objects);
            r.tick(&[TypedIntent::Move { actor: id("c1"), direction }]);
            assert_eq!(!r.world.hot_rooms.is_empty(), hot);
            r.world.flush_all_hot_rooms();
            let creep = r.world.rooms[ROOM].objects.iter().find(|d| d.id() == Some("c1")).unwrap();
            assert_eq!(creep.get("x").and_then(Val::as_f64), Some(goes_to), "direction {direction}, hot={hot}");
        }
    }
}
