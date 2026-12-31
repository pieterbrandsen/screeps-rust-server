//! Room orders and player flags through the whole tick pipeline.

use engine::doc::{Doc, Obj, Val};
use engine::intents::UserIntents;
use engine::policy::{Compat, Policy};
use engine::runner::RunOutput;
use engine::tick::TickEngine;
use engine::world::{RoomSnapshot, RoomStatus, RoomTerrain, TerrainStore, UserState, World};
use engine::{loki, persist};
use std::sync::Arc;
use util::json;

const ROOM: &str = "E1N1";

fn obj(text: &str) -> Obj {
    match Val::from_json(&json::parse(text).unwrap()) {
        Val::Obj(o) => o,
        other => panic!("not an object: {other:?}"),
    }
}

/// One plain room owned by `owner`, with a swamp at 20,20 and a wall at 21,20.
fn world(level: u8, objects: &[&str]) -> World {
    let mut world = World::new(Policy::new(1, Compat::Private));
    let (x, y) = engine::common::room_name_to_xy(ROOM).unwrap();
    world.meta.insert(ROOM.into(), x, y, RoomStatus::Normal);
    let mut digits = vec![b'0'; 2500];
    digits[20 * 50 + 20] = b'2';
    digits[20 * 50 + 21] = b'1';
    let mut terrain = TerrainStore::new();
    terrain.insert(ROOM.into(), Arc::new(RoomTerrain::from_row_major_digits(&digits)));
    world.terrain = Arc::new(terrain);

    let controller = format!(
        r#"{{"_id":"c0","type":"controller","room":"{ROOM}","x":40,"y":40,"user":"owner","level":{level},"downgradeTime":900000}}"#
    );
    let mut docs = vec![Doc::new(1, obj(&controller))];
    for (i, text) in objects.iter().enumerate() {
        docs.push(Doc::new(i as u64 + 2, obj(text)));
    }
    for d in &docs {
        world.index.object_room.insert(d.id().unwrap().into(), ROOM.into());
    }
    world.rooms.insert(ROOM.into(), Arc::new(RoomSnapshot::new(ROOM.into(), docs)));
    for user in ["owner", "guest"] {
        let mut u = UserState::new(user.into(), user.into(), 20, 0);
        Arc::make_mut(&mut u.code_modules).insert("main".into(), "".into());
        world.users.insert(user.into(), u);
        world.index.presence.entry(user.into()).or_default().insert(ROOM.into());
    }
    world
}

/// Runs one tick in which `user` gives these room orders.
fn tick(world: &mut World, user: &str, orders: &[(&str, &str)]) {
    tick_with(world, user, orders, &[]);
}

/// The same, with orders to objects as `(object id, order, payload)`.
fn tick_with(world: &mut World, user: &str, orders: &[(&str, &str)], objects: &[(&str, &str, &str)]) {
    let mut intents = UserIntents::new();
    for (id, name, payload) in objects {
        intents.objects.of(id).insert(name.to_string(), obj(payload));
    }
    for (name, payload) in orders {
        let by_name = intents.rooms.entry(ROOM.into()).or_default();
        by_name.entry(name.to_string()).or_default().push(obj(payload));
    }
    let summary = TickEngine::new(1, None).step(world, Vec::new(), |_, job| RunOutput {
        user_id: job.user_id.clone(),
        intents: if job.user_id == user { intents.clone() } else { UserIntents::new() },
        ..Default::default()
    });
    assert!(summary.crashed_rooms.is_empty(), "{:?}", summary.crashed_rooms);
}

fn of_type(world: &World, kind: &str) -> Vec<Obj> {
    let is_kind = |d: &&engine::doc::DocRef| d.get("type").and_then(Val::as_str) == Some(kind);
    world.rooms[ROOM].objects.iter().filter(is_kind).map(|d| d.obj.clone()).collect()
}

fn num(o: &Obj, key: &str) -> f64 {
    o.get(key).and_then(Val::as_f64).unwrap_or(f64::NAN)
}

fn text<'a>(o: &'a Obj, key: &str) -> Option<&'a str> {
    o.get(key).and_then(Val::as_str)
}

fn site(kind: &str, x: i32, y: i32) -> (&'static str, String) {
    (
        "createConstructionSite",
        format!(r#"{{"roomName":"{ROOM}","structureType":"{kind}","x":{x},"y":{y},"name":"Home"}}"#),
    )
}

fn place(world: &mut World, user: &str, sites: &[(&'static str, String)]) {
    let orders: Vec<(&str, &str)> = sites.iter().map(|(n, p)| (*n, p.as_str())).collect();
    tick(world, user, &orders);
}

fn flags(world: &World, user: &str) -> String {
    let mut out = String::new();
    world.flags.write_user_json(user, &mut out);
    out
}

const CREEP: &str = r#"{"_id":"cr","type":"creep","name":"g","user":"guest","room":"E1N1","x":5,"y":5,"hits":100,"hitsMax":100,"body":[{"type":"move","hits":100}],"store":{},"fatigue":0,"ageTime":90000}"#;
const TOWER: &str = r#"{"_id":"t","type":"tower","user":"owner","room":"E1N1","x":10,"y":10,"hits":3000,"hitsMax":3000,"store":{"energy":70}}"#;

#[test]
fn every_site_ordered_in_one_tick_is_placed_for_its_player() {
    let mut w = world(2, &[]);
    place(&mut w, "owner", &[site("extension", 10, 10), site("extension", 12, 10), site("extension", 14, 10)]);
    let sites = of_type(&w, "constructionSite");
    assert_eq!(sites.iter().map(|s| num(s, "x")).collect::<Vec<_>>(), [10.0, 12.0, 14.0]);
    assert!(sites.iter().all(|s| text(s, "user") == Some("owner")));
}

#[test]
fn the_controller_level_limits_sites_placed_in_one_tick() {
    let mut w = world(2, &[]);
    let row: Vec<_> = (0..7).map(|i| site("extension", 10 + i, 10)).collect();
    place(&mut w, "owner", &row);
    assert_eq!(of_type(&w, "constructionSite").len(), 5);
    place(&mut w, "owner", &[site("tower", 30, 30), site("spawn", 31, 30)]);
    let sites = of_type(&w, "constructionSite");
    assert_eq!(sites.len(), 6, "level 2 allows a spawn but no tower");
    assert_eq!(text(sites.last().unwrap(), "name"), Some("Home"));
}

#[test]
fn a_site_needs_a_free_and_allowed_tile() {
    let mut w = world(3, &[TOWER]);
    let refused = [
        site("extension", 10, 10), // taken by the tower
        site("extension", 21, 20), // wall
        site("extension", 1, 25),  // beside an open exit
        site("extractor", 30, 30), // no mineral
    ];
    place(&mut w, "owner", &refused);
    assert!(of_type(&w, "constructionSite").is_empty());

    place(&mut w, "owner", &[site("road", 20, 20), site("road", 21, 20), site("road", 22, 20), site("container", 22, 20)]);
    let costs: Vec<f64> = of_type(&w, "constructionSite").iter().map(|s| num(s, "progressTotal")).collect();
    assert_eq!(costs, [1500.0, 45_000.0, 300.0], "swamp, wall, plain; one site per tile");
}

#[test]
fn another_player_can_not_build_or_break_in_an_owned_room() {
    let theirs = r#"{"_id":"s","type":"constructionSite","structureType":"road","user":"owner","room":"E1N1","x":12,"y":12,"progress":0,"progressTotal":300}"#;
    let mut w = world(3, &[TOWER, theirs]);
    let (name, order) = site("road", 15, 15);
    let break_in = [(name, order.as_str()), ("destroyStructure", r#"{"id":"t"}"#), ("removeConstructionSite", r#"{"id":"s"}"#)];
    tick(&mut w, "guest", &break_in);
    assert_eq!(of_type(&w, "tower").len(), 1);
    assert_eq!(of_type(&w, "constructionSite").len(), 1);
}

#[test]
fn the_owner_destroys_a_structure_into_a_ruin_that_keeps_its_store() {
    let mut w = world(3, &[TOWER]);
    tick(&mut w, "owner", &[("destroyStructure", r#"{"id":"t"}"#), ("destroyStructure", r#"{"id":"t"}"#)]);
    assert!(of_type(&w, "tower").is_empty());
    let ruins = of_type(&w, "ruin");
    assert_eq!(ruins.len(), 1);
    assert_eq!(ruins[0].get("store").and_then(Val::as_obj).map(|s| num(s, "energy")), Some(70.0));

    let mut w = world(3, &[TOWER, CREEP]);
    tick(&mut w, "owner", &[("destroyStructure", r#"{"id":"t"}"#), ("destroyStructure", r#"{"id":"c0"}"#)]);
    assert_eq!(of_type(&w, "tower").len(), 1, "a stranger's creep is in the room");
    assert_eq!(of_type(&w, "controller").len(), 1);
}

#[test]
fn removing_a_site_gives_half_of_its_energy_back() {
    let mine = r#"{"_id":"s","type":"constructionSite","structureType":"road","user":"guest","room":"E1N1","x":12,"y":12,"progress":101,"progressTotal":300}"#;
    let mut w = world(3, &[mine]);
    tick(&mut w, "guest", &[("removeConstructionSite", r#"{"id":"s"}"#)]);
    assert!(of_type(&w, "constructionSite").is_empty());
    assert_eq!(of_type(&w, "energy").iter().map(|e| num(e, "energy")).collect::<Vec<_>>(), [49.0], "a new pile loses 1 at once");
}

const FLAG: &str = r#"{"roomName":"E1N1","name":"a|b~c","color":3,"secondaryColor":4,"x":0,"y":49}"#;

#[test]
fn a_flag_reaches_its_player_and_outlives_changes_to_the_room() {
    let mut w = world(2, &[]);
    tick(&mut w, "owner", &[("createFlag", FLAG)]);
    let expected = r#"[{"user":"owner","room":"E1N1","data":"a$VLINE$b$TILDE$c~3~4~0~49"}]"#;
    assert_eq!(flags(&w, "owner"), expected);
    assert_eq!(flags(&w, "guest"), "[]");

    let before = w.rooms[ROOM].clone();
    place(&mut w, "owner", &[site("road", 10, 10)]);
    assert!(!Arc::ptr_eq(&before, &w.rooms[ROOM]), "the room was rebuilt");
    assert_eq!(flags(&w, "owner"), expected);
}

#[test]
fn moving_a_flag_keeps_one_and_bad_or_double_flags_are_refused() {
    let mut w = world(2, &[]);
    tick(&mut w, "owner", &[("createFlag", FLAG)]);
    let moved = r#"{"roomName":"E1N1","name":"a|b~c","color":3,"secondaryColor":4,"x":7,"y":8}"#;
    tick(&mut w, "owner", &[("createFlag", moved)]);
    assert!(flags(&w, "owner").contains("~0~49"), "the name is taken");
    tick(&mut w, "owner", &[("createFlag", moved), ("removeFlag", moved)]);
    assert_eq!(flags(&w, "owner").matches("~3~4~").count(), 1);
    assert!(flags(&w, "owner").contains("~3~4~7~8"));

    let bad = [
        r#"{"roomName":"E1N1","name":"x","color":11,"secondaryColor":4,"x":7,"y":8}"#,
        r#"{"roomName":"E1N1","name":"y","color":1,"secondaryColor":1,"x":50,"y":8}"#,
        r#"{"roomName":"E1N1","name":"z","color":1,"secondaryColor":1,"y":8}"#,
    ];
    tick(&mut w, "guest", &bad.map(|b| ("createFlag", b)));
    assert_eq!(flags(&w, "guest"), "[]");
    tick(&mut w, "owner", &[("removeFlag", moved)]);
    assert!(w.flags.is_empty());
}

#[test]
fn flags_survive_a_checkpoint_and_a_db_json_round_trip() {
    let mut w = world(2, &[]);
    tick(&mut w, "owner", &[("createFlag", FLAG)]);
    let dir = std::env::temp_dir().join(format!("krebs-flags-{}", std::process::id()));
    persist::save_checkpoint(&mut w, &dir).unwrap();
    assert_eq!(persist::load_checkpoint(&dir).unwrap().flags, w.flags);
    let db = dir.join("db.json");
    loki::export_db_json(&w, &db).unwrap();
    assert_eq!(loki::import_db_json(&db).unwrap().flags, w.flags);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_finished_spawn_keeps_the_name_its_player_gave_it() {
    let builder = r#"{"_id":"b","type":"creep","name":"b","user":"owner","room":"E1N1","x":10,"y":11,"hits":100,"hitsMax":100,"body":[{"type":"work","hits":100}],"store":{"energy":50},"fatigue":0,"ageTime":90000}"#;
    let nearly = r#"{"_id":"s","type":"constructionSite","structureType":"spawn","name":"Home","user":"owner","room":"E1N1","x":10,"y":10,"progress":14999,"progressTotal":15000}"#;
    let mut w = world(2, &[builder, nearly]);
    tick_with(&mut w, "owner", &[], &[("b", "build", r#"{"id":"s"}"#)]);
    assert_eq!(of_type(&w, "spawn").first().and_then(|s| text(s, "name")), Some("Home"));
}

#[test]
fn a_structure_destroyed_this_tick_can_no_longer_be_used() {
    let carrier = r#"{"_id":"b","type":"creep","name":"b","user":"owner","room":"E1N1","x":10,"y":11,"hits":100,"hitsMax":100,"body":[{"type":"carry","hits":100}],"store":{},"storeCapacity":50,"fatigue":0,"ageTime":90000}"#;
    let spawn = r#"{"_id":"sp","type":"spawn","name":"S","user":"owner","room":"E1N1","x":30,"y":30,"hits":5000,"hitsMax":5000,"store":{"energy":300},"storeCapacityResource":{"energy":300}}"#;
    let withdraw = ("b", "withdraw", r#"{"id":"t","resourceType":"energy","amount":50}"#);
    let create = ("sp", "createCreep", r#"{"name":"n","body":["move"]}"#);

    let mut used = world(3, &[TOWER, carrier, spawn]);
    tick_with(&mut used, "owner", &[], &[withdraw, create]);
    assert_eq!(of_type(&used, "creep").len(), 2, "both orders work while the structures stand");

    let mut w = world(3, &[TOWER, carrier, spawn]);
    let destroy = [("destroyStructure", r#"{"id":"t"}"#), ("destroyStructure", r#"{"id":"sp"}"#)];
    tick_with(&mut w, "owner", &destroy, &[withdraw, create]);
    let creeps = of_type(&w, "creep");
    assert_eq!(creeps.len(), 1);
    assert!(creeps[0].get("store").and_then(Val::as_obj).is_none_or(|s| s.get("energy").is_none()));
    assert_eq!(of_type(&w, "ruin").len(), 2);
}

#[test]
fn a_ruin_drops_what_it_held_and_goes_away() {
    let ruin = r#"{"_id":"r","type":"ruin","room":"E1N1","x":10,"y":10,"destroyTime":1,"decayTime":4,"store":{"energy":70}}"#;
    let mut w = world(3, &[ruin]);
    let start = w.game_time();
    while w.game_time() < 3 {
        assert_eq!(of_type(&w, "ruin").len(), 1);
        tick(&mut w, "owner", &[]);
    }
    assert!(start < 3);
    tick(&mut w, "owner", &[]);
    assert!(of_type(&w, "ruin").is_empty());
    assert_eq!(num(&of_type(&w, "energy")[0], "energy"), 70.0);
}

#[test]
fn a_refund_fills_the_container_on_the_tile_first() {
    let mine = r#"{"_id":"s","type":"constructionSite","structureType":"road","user":"owner","room":"E1N1","x":12,"y":12,"progress":100,"progressTotal":300}"#;
    let container = r#"{"_id":"k","type":"container","room":"E1N1","x":12,"y":12,"hits":100,"hitsMax":100,"store":{"energy":1980},"storeCapacity":2000,"nextDecayTime":90000}"#;
    let mut w = world(3, &[mine, container]);
    tick(&mut w, "owner", &[("removeConstructionSite", r#"{"id":"s"}"#)]);
    assert_eq!(of_type(&w, "container")[0].get("store").and_then(Val::as_obj).map(|s| num(s, "energy")), Some(2000.0));
    assert_eq!(num(&of_type(&w, "energy")[0], "energy"), 29.0);
}

#[test]
fn a_room_holds_five_containers() {
    let mut w = world(3, &[]);
    let row: Vec<_> = (0..6).map(|i| site("container", 10 + i, 10)).collect();
    place(&mut w, "owner", &row);
    assert_eq!(of_type(&w, "constructionSite").len(), 5);
}

#[test]
fn a_flag_can_move_to_a_room_without_objects() {
    let mut w = world(2, &[]);
    let (x, y) = engine::common::room_name_to_xy("E2N1").unwrap();
    w.meta.insert("E2N1".into(), x, y, RoomStatus::Normal);
    let mut intents = UserIntents::new();
    for room in ["E2N1", "E9N9"] {
        let order = obj(r#"{"name":"far","color":1,"secondaryColor":1,"x":25,"y":25}"#);
        intents.rooms.entry(room.into()).or_default().insert("createFlag".into(), vec![order]);
    }
    TickEngine::new(1, None).step(&mut w, Vec::new(), |_, job| RunOutput {
        user_id: job.user_id.clone(),
        intents: if job.user_id == "owner" { intents.clone() } else { UserIntents::new() },
        ..Default::default()
    });
    assert_eq!(flags(&w, "owner"), r#"[{"user":"owner","room":"E2N1","data":"far~1~1~25~25"}]"#);
}

/// A highway room holds nothing most of the time, and then has no entry in `rooms`.
#[test]
fn a_creep_walks_into_a_room_without_objects_but_not_into_a_closed_one() {
    let edge = CREEP.replace(r#""x":5"#, r#""x":48"#);
    for (status, second_step, places) in [
        (RoomStatus::Normal, 3, [("E2N1", 0.0), ("E2N1", 1.0)]),
        (RoomStatus::OutOfBorders, 7, [("E1N1", 49.0), ("E1N1", 48.0)]),
    ] {
        let mut w = world(2, &[&edge]);
        let (x, y) = engine::common::room_name_to_xy("E2N1").unwrap();
        w.meta.insert("E2N1".into(), x, y, status);
        let plain = Arc::new(RoomTerrain::from_row_major_digits(&[b'0'; 2500]));
        Arc::get_mut(&mut w.terrain).unwrap().insert("E2N1".into(), plain);
        for (direction, place) in [3, second_step].into_iter().zip(places) {
            tick_with(&mut w, "guest", &[], &[("cr", "move", &format!(r#"{{"direction":{direction}}}"#))]);
            let creeps: Vec<_> = w.objects_of("guest").into_iter().map(|(room, d)| (room, num(&d.obj, "x"))).collect();
            assert_eq!(creeps, [place]);
        }
    }
}

#[test]
fn a_construction_site_alone_does_not_show_its_player_the_room() {
    let mut w = world(2, &[]);
    let nobodys = obj(&format!(r#"{{"_id":"c0","type":"controller","room":"{ROOM}","x":40,"y":40,"level":0}}"#));
    w.rooms.insert(ROOM.into(), Arc::new(RoomSnapshot::new(ROOM.into(), vec![Doc::new(1, nobodys)])));
    w.index.presence.clear();
    place(&mut w, "owner", &[site("road", 10, 10)]);
    assert_eq!(of_type(&w, "constructionSite").len(), 1);
    assert!(!w.index.presence.contains_key("owner"));
}

#[test]
fn a_player_can_not_give_orders_to_another_players_objects() {
    let step = r#"{"direction":3}"#;
    for (user, x) in [("owner", 5.0), ("guest", 6.0)] {
        let mut w = world(2, &[CREEP]);
        tick_with(&mut w, user, &[], &[("cr", "move", step)]);
        assert_eq!(num(&of_type(&w, "creep")[0], "x"), x, "ordered by {user}");
    }
}

#[test]
fn code_comes_with_an_imported_world() {
    let db = r#"{"collections":[
        {"name":"users.code","data":[
            {"user":"u1","branch":"old","activeWorld":false,"modules":{"main":"old"}},
            {"user":"u1","branch":"default","activeWorld":true,"modules":{"main":"new","lib$SLASH$a$DOT$b":{"binary":"AAE="}}}]},
        {"name":"users","data":[{"_id":"u1","username":"alice","cpu":20}]}]}"#;
    let path = std::env::temp_dir().join(format!("krebs-code-{}.json", std::process::id()));
    std::fs::write(&path, db).unwrap();
    let w = loki::import_db_json(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    let mut code = String::new();
    engine::runner::write_modules_json(&w.users["u1"].code_modules, &mut code);
    assert_eq!(code, r#"{"lib/a.b":{"binary":"AAE="},"main":"new"}"#);
}

const SPAWN: &str = r#"{"_id":"s","type":"spawn","name":"Home","user":"owner","room":"E1N1","x":30,"y":30,"hits":5000,"hitsMax":5000,"store":{"energy":300},"storeCapacityResource":{"energy":300}}"#;

fn born_at(w: &mut World, order: &str) -> (f64, f64) {
    tick_with(w, "owner", &[], &[("s", "createCreep", order)]);
    for _ in 0..5 {
        tick(w, "owner", &[]);
    }
    of_type(w, "creep").iter().find(|c| text(c, "name") == Some("new")).map_or((0.0, 0.0), |c| (num(c, "x"), num(c, "y")))
}

#[test]
fn a_creep_leaves_its_spawn_on_the_side_the_bot_chose() {
    let order = |d: &str| format!(r#"{{"name":"new","body":["move"]{d}}}"#);
    assert_eq!(born_at(&mut world(2, &[SPAWN]), &order("")), (30.0, 29.0));
    assert_eq!(born_at(&mut world(2, &[SPAWN]), &order(r#","directions":[5,3]"#)), (30.0, 31.0));
    assert_eq!(born_at(&mut world(2, &[SPAWN]), &order(r#","directions":[9]"#)), (0.0, 0.0), "refused");
}

#[test]
fn a_bot_can_change_the_side_while_the_creep_is_made() {
    let mut w = world(2, &[SPAWN]);
    tick_with(&mut w, "owner", &[], &[("s", "createCreep", r#"{"name":"new","body":["move"]}"#)]);
    tick_with(&mut w, "owner", &[], &[("s", "setSpawnDirections", r#"{"directions":[3]}"#)]);
    for _ in 0..4 {
        tick(&mut w, "owner", &[]);
    }
    let creeps = of_type(&w, "creep");
    assert_eq!((num(&creeps[0], "x"), num(&creeps[0], "y")), (31.0, 30.0));
}

#[test]
fn a_creep_waits_inside_while_every_chosen_side_is_taken() {
    let wall = r#"{"_id":"w","type":"constructedWall","room":"E1N1","x":30,"y":29,"hits":1000,"hitsMax":1000}"#;
    let mut w = world(2, &[SPAWN, wall]);
    let order = r#"{"name":"new","body":["move"],"directions":[1]}"#;
    assert_eq!(born_at(&mut w, order), (30.0, 30.0));
    assert_eq!(of_type(&w, "creep")[0].get("spawning").and_then(Val::as_bool), Some(true));
}

#[test]
fn an_enemy_that_closes_in_a_spawn_is_crushed() {
    let wall = |i: usize, x: i32, y: i32| {
        format!(r#"{{"_id":"w{i}","type":"constructedWall","room":"E1N1","x":{x},"y":{y},"hits":1000,"hitsMax":1000}}"#)
    };
    let around = [(30, 29), (31, 29), (31, 30), (31, 31), (30, 31), (29, 31), (29, 30)];
    let mut objects: Vec<String> = around.iter().enumerate().map(|(i, (x, y))| wall(i, *x, *y)).collect();
    objects.push(CREEP.replace(r#""x":5,"y":5"#, r#""x":29,"y":29"#));
    objects.push(SPAWN.to_string());
    let all: Vec<&str> = objects.iter().map(String::as_str).collect();
    let order = r#"{"name":"new","body":["move"]}"#;
    assert_eq!(born_at(&mut world(2, &all), order), (29.0, 29.0));
    // With another way out the bot has to wait for the one it chose.
    let mut w = world(2, &all[1..]);
    assert_eq!(born_at(&mut w, r#"{"name":"new","body":["move"],"directions":[8]}"#), (30.0, 30.0));
    assert_eq!(of_type(&w, "creep").len(), 2);
}

#[test]
fn no_creep_is_born_on_a_controller_mineral_or_deposit() {
    for kind in ["controller", "mineral", "deposit"] {
        let thing = format!(r#"{{"_id":"o","type":"{kind}","room":"E1N1","x":30,"y":29,"decayTime":900000}}"#);
        let mut w = world(2, &[SPAWN, &thing]);
        assert_eq!(born_at(&mut w, r#"{"name":"new","body":["move"],"directions":[1,3]}"#), (31.0, 30.0), "{kind}");
    }
}

/// The game API carries the official list, so a type missing here is told to bots and not kept to.
#[test]
fn the_list_of_obstacles_is_the_one_bots_read() {
    let api = include_str!("../../runtime/js/api_bundle.js");
    let list = api.split("OBSTACLE_OBJECT_TYPES: [").nth(1).unwrap().split(']').next().unwrap();
    let official: Vec<&str> = list.split(',').map(|t| t.trim().trim_matches('"')).collect();
    assert_eq!(engine::constants::OBSTACLE_OBJECT_TYPES, official);
}

/// Healing a healthy creep changes nothing but is an event, so the same order twice leaves only an event log.
#[test]
fn an_event_log_lasts_one_tick_when_nothing_else_changed() {
    let medic = format!(
        r#"{{"_id":"medic","type":"creep","name":"medic","user":"guest","room":"{ROOM}","x":25,"y":25,"hits":200,"hitsMax":200,
        "fatigue":0,"ageTime":90000,"store":{{}},"storeCapacity":0,"body":[{{"type":"heal","hits":100}},{{"type":"move","hits":100}}]}}"#
    );
    let mut w = world(1, &[&medic]);
    for _ in 0..3 {
        tick_with(&mut w, "guest", &[], &[("medic", "heal", r#"{"id":"medic"}"#)]);
        assert!(w.rooms.get(ROOM).unwrap().event_log.is_some());
    }
    for _ in 0..2 {
        tick(&mut w, "guest", &[]);
        assert_eq!(w.rooms.get(ROOM).unwrap().event_log, None);
    }
}

/// Runs ticks 1 to 6 in pieces of `size`, with these room orders in tick 2, and answers per
/// tick in the history what it says of objects of this type.
fn history(world: &mut World, size: u64, kind: &str, order: Option<(&str, &str)>, before_tick_2: Option<&str>) -> Vec<(u64, String)> {
    let pieces: Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let kept = pieces.clone();
    let mut engine = TickEngine::new(1, None);
    engine.history_chunk_size = size;
    engine.engine_hooks.history_buffered = Some(Arc::new(move |piece| kept.lock().unwrap().push(piece.to_json())));
    for tick in 1..=6 {
        assert_eq!(world.game_time(), tick);
        let mut intents = UserIntents::new();
        if tick == 2 {
            if let Some(made) = before_tick_2 {
                engine::db::write(world, "rooms.objects", vec![engine::db::Write::Insert(obj(made))]).unwrap();
            }
            if let Some((name, payload)) = order {
                let by_name = intents.rooms.entry(ROOM.into()).or_default();
                by_name.entry(name.to_string()).or_default().push(obj(payload));
            }
        }
        engine.step(world, Vec::new(), |_, job| RunOutput {
            user_id: job.user_id.clone(),
            intents: if job.user_id == "owner" { intents.clone() } else { UserIntents::new() },
            ..Default::default()
        });
    }
    engine.flush_history(world);
    let mut seen = Vec::new();
    for piece in pieces.lock().unwrap().iter() {
        let piece = json::parse(piece).unwrap();
        for (tick, objects) in piece.get("ticks").and_then(|t| t.as_obj()).unwrap() {
            for (_, o) in objects.as_obj().unwrap() {
                if o.get("type").and_then(|t| t.as_str()) == Some(kind) {
                    seen.push((tick.parse().unwrap(), o.get("progress").map_or("whole".into(), |p| p.to_json_string())));
                }
            }
        }
    }
    seen.sort();
    seen
}

#[test]
fn the_history_shows_what_the_console_made_from_that_tick_on() {
    let mut w = world(2, &[]);
    assert_eq!(history(&mut w, 100, "tower", None, Some(TOWER)), [(2, "whole".to_string())]);
}

#[test]
fn the_history_shows_what_the_game_made_from_the_next_tick_on() {
    let (name, order) = site("extension", 10, 10);
    let first_seen = |tick: u64| (tick, "0".to_string());
    let mut w = world(2, &[]);
    assert_eq!(history(&mut w, 100, "constructionSite", Some((name, &order)), None), [first_seen(3)]);
    // The next tick begins a new piece of history, which shows the whole room.
    let mut w = world(2, &[]);
    assert_eq!(history(&mut w, 3, "constructionSite", Some((name, &order)), None), [first_seen(3), first_seen(6)]);
}

#[test]
fn the_history_shows_piles_at_once_and_the_dead_until_their_tombstone() {
    let creep = |id: &str, x: u8, ends: u64| {
        format!(
            r#"{{"_id":"{id}","type":"creep","name":"{id}","user":"owner","room":"{ROOM}","x":{x},"y":25,"hits":100,"hitsMax":100,"fatigue":0,
            "ageTime":{ends},"store":{{"energy":50}},"storeCapacity":50,"body":[{{"type":"carry","hits":100}}]}}"#
        )
    };
    // Pieces of one tick, so that each begins right after the tick in which something came or went.
    for size in [1, 100] {
        let mut w = world(2, &[&creep("b", 25, 90000), &creep("old", 30, 3)]);
        let pieces: Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let kept = pieces.clone();
        let mut engine = TickEngine::new(1, None);
        engine.history_chunk_size = size;
        engine.engine_hooks.history_buffered = Some(Arc::new(move |piece| kept.lock().unwrap().push(piece.to_json())));
        for tick in 1..=4 {
            let mut intents = UserIntents::new();
            if tick == 1 {
                intents.objects.of("b").insert("drop".into(), obj(r#"{"resourceType":"energy","amount":50}"#));
            }
            engine.step(&mut w, Vec::new(), |_, job| RunOutput {
                user_id: job.user_id.clone(),
                intents: if job.user_id == "owner" { intents.clone() } else { UserIntents::new() },
                ..Default::default()
            });
        }
        engine.flush_history(&w);
        // Every tick as a client shows it: the whole room first, then what changed.
        let mut told = Vec::new();
        for piece in pieces.lock().unwrap().iter() {
            let piece = json::parse(piece).unwrap();
            let mut there: std::collections::BTreeMap<String, String> = Default::default();
            for (tick, objects) in piece.get("ticks").and_then(|t| t.as_obj()).unwrap() {
                for (id, o) in objects.as_obj().unwrap() {
                    if o.as_obj().is_none() {
                        there.remove(id);
                    } else if let Some(kind) = o.get("type").and_then(|t| t.as_str()) {
                        there.insert(id.clone(), if kind == "creep" { id.clone() } else { kind.to_string() });
                    }
                }
                let mut names: Vec<&str> = there.values().map(String::as_str).filter(|n| *n != "controller").collect();
                names.sort();
                told.push(format!("{tick}: {}", names.join(" ")));
            }
        }
        told.retain(|line| line.starts_with(['1', '2', '3']));
        assert_eq!(told, ["1: b energy old", "2: b energy old", "3: b energy tombstone"], "pieces of {size}");
    }
}
