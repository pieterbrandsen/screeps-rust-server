//! Players' JavaScript in a live world, with players who misbehave.
//!
//! Needs the game's own JavaScript, see `BUNDLE`.
#![cfg(feature = "v8-runtime")]

use engine::doc::{Doc, Obj, Val};
use engine::policy::{Compat, Policy};
use engine::runner::{CodeModule, RunOutput};
use engine::tick::TickEngine;
use engine::world::{RoomSnapshot, RoomStatus, RoomTerrain, UserState, World};
use runtime::js_host::{JsHost, JsHostConfig};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use util::json;

const BUNDLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../runtime/js/api_bundle.js");

fn obj(text: &str) -> Obj {
    match Val::from_json(&json::parse(text).unwrap()) {
        Val::Obj(o) => o,
        _ => panic!("not an object: {text}"),
    }
}

struct Game {
    world: World,
    engine: TickEngine,
    host: JsHost,
    /// Where somebody looks at what the bots draw.
    places: Vec<String>,
}

fn host(bundle: &str, timeout: Duration) -> JsHost {
    JsHost::new(JsHostConfig {
        program: env!("CARGO_BIN_EXE_krebs").into(),
        api_bundle: bundle.into(),
        shard_name: "shard0".into(),
        timeout,
        heap_limit_mb: 128,
        semi_space_mb: None,
    })
}

impl Game {
    /// One room for each player, with their controller and spawn.
    fn new(bots: &[(&str, &str)]) -> Self {
        Self::with_timeout(bots, Duration::from_millis(1500))
    }

    /// For what a bot does with its memory: a slow computer may not run out of time first. A bot's
    /// very first tick has a limit of its own, so slow work belongs in a later one.
    fn patient(bots: &[(&str, &str)]) -> Self {
        Self::with_timeout(bots, Duration::from_secs(60))
    }

    fn with_timeout(bots: &[(&str, &str)], timeout: Duration) -> Self {
        let bundle = std::env::var("KREBS_API_BUNDLE").unwrap_or_else(|_| BUNDLE.into());
        let bundle = std::fs::read_to_string(&bundle)
            .unwrap_or_else(|e| panic!("{bundle}: {e}. Make it with tools/bundle-api.js"));
        let mut world = World::new(Policy::new(1, Compat::Private));
        let mut terrain = engine::world::TerrainStore::new();
        for (i, (player, code)) in bots.iter().enumerate() {
            let room = format!("E{}N1", i + 1);
            let (x, y) = engine::common::room_name_to_xy(&room).unwrap();
            world.meta.insert(room.clone(), x, y, RoomStatus::Normal);
            terrain.insert(room.clone(), Arc::new(RoomTerrain::from_row_major_digits(&[b'0'; 2500])));
            let docs = [
                format!(r#"{{"_id":"ctrl-{player}","type":"controller","user":"{player}","room":"{room}","x":5,"y":5,"level":1,"progress":0,"downgradeTime":90000}}"#),
                format!(r#"{{"_id":"spawn-{player}","type":"spawn","name":"Home","user":"{player}","room":"{room}","x":25,"y":25,"hits":5000,"hitsMax":5000,"store":{{"energy":300}},"storeCapacityResource":{{"energy":300}}}}"#),
            ];
            let docs: Vec<_> = docs.iter().enumerate().map(|(n, d)| Doc::new((i * 10 + n) as u64, obj(d))).collect();
            for d in &docs {
                world.index.object_room.insert(d.id().unwrap().to_string(), room.clone());
            }
            world.index.presence.entry(player.to_string()).or_default().insert(room.clone());
            world.rooms.insert(room.clone(), Arc::new(RoomSnapshot::new(room, docs)));
            let mut user = UserState::new(player.to_string(), player.to_string(), 100, 0);
            user.set_code(HashMap::from([("main".to_string(), CodeModule::from(*code))]), 1);
            world.users.insert(player.to_string(), user);
        }
        world.terrain = Arc::new(terrain);
        let _ = world.publish_view();
        Self { world, engine: TickEngine::new(2, None), host: host(&bundle, timeout), places: Vec::new() }
    }

    fn tick(&mut self) -> HashMap<String, RunOutput> {
        let outs = Mutex::new(HashMap::new());
        let (host, places) = (&self.host, &self.places);
        self.engine.step(&mut self.world, Vec::new(), |w, job| {
            let out = host.run(w, job, places);
            outs.lock().unwrap().insert(out.user_id.clone(), out.clone());
            out
        });
        outs.into_inner().unwrap()
    }

    fn memory(&self, player: &str) -> String {
        self.world.users[player].memory.to_utf8_lossy().to_string()
    }

    fn set_code(&mut self, player: &str, code: &str) {
        let modules = HashMap::from([("main".to_string(), CodeModule::from(code))]);
        self.world.users.get_mut(player).unwrap().set_code(modules, 0);
    }
}

fn lines(out: &RunOutput) -> Vec<&str> {
    out.console_log.iter().map(|(line, _)| line.as_str()).collect()
}

const COUNTER: &str = "module.exports.loop = () => { Memory.n = (Memory.n || 0) + 1; console.log('n', Memory.n); };";

#[test]
fn a_bot_plays_and_keeps_its_memory_across_an_upload() {
    let code = "module.exports.loop = () => {
        Memory.n = (Memory.n || 0) + 1;
        RawMemory.segments[3] = 'kept ' + Memory.n + ' \u{e9}\u{20ac}';
        console.log('spawn', Game.spawns.Home.spawnCreep([MOVE], 'a' + Game.time));
    };";
    let mut g = Game::new(&[("alice", code)]);
    let out = g.tick().remove("alice").unwrap();
    assert_eq!(out.console_error, None);
    assert_eq!(lines(&out), ["spawn 0"]);
    assert_eq!(g.memory("alice"), r#"{"n":1,"creeps":{"a1":{}}}"#);
    let creep = |d: &&engine::doc::DocRef| d.get("type").and_then(Val::as_str) == Some("creep");
    assert!(g.world.rooms["E1N1"].objects.iter().any(|d| creep(&d)));

    // Segments are there from the tick after a bot asks for them, empty ones as well.
    g.set_code("alice", "module.exports.loop = () => { Memory.n++; const s = RawMemory.segments; console.log(typeof s[3], s[3], s[4] === ''); RawMemory.setActiveSegments([3, 4]); };");
    assert_eq!(lines(&g.tick()["alice"]), ["undefined undefined false"]);
    assert_eq!(lines(&g.tick()["alice"]), ["string kept 1 \u{e9}\u{20ac} true"]);
    assert!(g.memory("alice").contains(r#""n":3"#), "{}", g.memory("alice"));
    assert!(g.world.users["alice"].segments[&3].to_utf8_lossy().starts_with("kept 1 \u{e9}\u{20ac}"));
}

#[test]
fn a_bot_trades_and_makes_power_creeps() {
    let code = "module.exports.loop = () => {
        if (Memory.done) {
            const mine = Object.values(Game.market.orders);
            console.log(mine.length, mine[0].resourceType, mine[0].price, mine[0].remainingAmount, Game.market.credits);
            console.log(Object.keys(Game.powerCreeps).join(), Game.powerCreeps.Op.className);
            return;
        }
        Memory.done = 1;
        console.log(Game.market.createOrder('buy', 'pixel', 2, 10), PowerCreep.create('Op', POWER_CLASS.OPERATOR));
    };";
    let mut g = Game::new(&[("alice", code)]);
    let alice = g.world.users.get_mut("alice").unwrap();
    (alice.money, alice.power) = (1_000_000.0, 5000.0);
    let out = g.tick().remove("alice").unwrap();
    assert_eq!((lines(&out), &out.console_error), (vec!["0 0"], &None));
    let out = g.tick().remove("alice").unwrap();
    assert_eq!(out.console_error, None);
    // The fee is 5% of what the order is worth.
    assert_eq!(lines(&out), ["1 pixel 2 10 999", "Op operator"]);
}

#[test]
fn a_bot_sees_the_market_as_it_is_now() {
    let code = "module.exports.loop = () => {
        const o = Game.market.getAllOrders({ resourceType: 'H' }).map(o => o.id + ':' + o.price).sort().join();
        const one = Game.market.getOrderById('o1');
        const h = Game.market.getHistory('H'), n = Game.market.getAllOrders().length;
        console.log(o || '-', one && one.price, n, h.length ? h[0].volume : 0);
        Object.values(h).forEach(day => { day.volume = -1; });
        Game.market.getAllOrders().forEach(order => { order.price = -1; order.extra = 1; });
        if (one) one.price = -1;
    };";
    let mut g = Game::new(&[("alice", code), ("bob", code)]);
    let order = |id: &str, price: u32| {
        Doc::new(1, obj(&format!(r#"{{"_id":"{id}","active":true,"type":"sell","resourceType":"H","price":{price},"remainingAmount":5}}"#)))
    };
    let day = |volume: u32| vec![obj(&format!(r#"{{"resourceType":"H","date":"2026-01-01","volume":{volume}}}"#))];
    let see = |g: &mut Game| {
        let outs = g.tick();
        assert_eq!(lines(&outs["alice"]), lines(&outs["bob"]), "{:?}", outs["alice"].console_error);
        lines(&outs["alice"]).join("|")
    };
    assert_eq!(see(&mut g), "- null 0 0");
    g.world.market.orders.push(order("o1", 2000));
    g.world.market.stats.insert("H".into(), day(7));
    for _ in 0..3 {
        assert_eq!(see(&mut g), "o1:2 2 1 7", "what a bot does to its copy is gone in the next tick");
    }
    g.world.market.orders[0] = order("o1", 3000);
    assert_eq!(see(&mut g), "o1:3 3 1 7", "another price");
    g.world.market.orders.push(order("o2", 1000));
    assert_eq!(see(&mut g), "o1:3,o2:1 3 2 7", "another order");
    g.world.market.stats.insert("H".into(), day(8));
    assert_eq!(see(&mut g), "o1:3,o2:1 3 2 8", "another history");

    // A bot that starts afresh, by new code or after a restart, has not seen the market yet.
    g.set_code("alice", &format!("{code}//"));
    assert_eq!(see(&mut g), "o1:3,o2:1 3 2 8");
    g.host.restart("alice");
    assert_eq!(see(&mut g), "o1:3,o2:1 3 2 8");

    g.world.market.orders.clear();
    g.world.market.stats.clear();
    assert_eq!(see(&mut g), "- null 0 0", "an empty market");
}

#[test]
fn the_market_is_sent_again_only_when_it_changed_or_a_tick_failed() {
    // Only a bot that replaces a function of the language can tell whether it is the same market.
    let code = "let n = 0, last, raw;
    const text = JSON.stringify;
    JSON.stringify = (x, ...more) => { if (x && x.o1) raw = x; return text(x, ...more); };
    module.exports.loop = () => {
        const ids = Game.market.getAllOrders().map(o => o.id).join();
        const same = raw === last;
        last = raw;
        if (++n === 4) while (true);
        console.log(ids, same);
    };";
    let mut g = Game::new(&[("alice", code)]);
    let order = |id: &str| Doc::new(1, obj(&format!(r#"{{"_id":"{id}","active":true,"resourceType":"H","price":5}}"#)));
    g.world.market.orders.push(order("o1"));
    assert_eq!(lines(&g.tick()["alice"]), ["o1 false"]);
    assert_eq!(lines(&g.tick()["alice"]), ["o1 true"]);
    g.world.market.orders.push(order("o2"));
    assert_eq!(lines(&g.tick()["alice"]), ["o1,o2 false"]);
    assert!(g.tick()["alice"].timed_out);
    assert_eq!(lines(&g.tick()["alice"]), ["o1,o2 false"]);
    assert_eq!(lines(&g.tick()["alice"]), ["o1,o2 true"]);
}

#[test]
fn a_tile_shows_what_stands_there_now() {
    let code = "module.exports.loop = () => {
        const at = [];
        for (const name of ['E1N1', 'E2N1']) {
            const room = Game.rooms[name];
            if (!room) continue;
            for (let x = 0; x < 50; x++) for (let y = 0; y < 50; y++)
                for (const o of room.lookAt(x, y)) if (o.type !== 'terrain') {
                    const it = o[o.type];
                    at.push([name, x, y, o.type, it.id || it.name, Game.getObjectById(it.id) === it || it.name in Game.flags].join(' '));
                }
        }
        const area = Game.rooms.E1N1.lookForAtArea('creep', 0, 0, 49, 49, true).map(o => o.x + ' ' + o.y);
        console.log(at.join(), '/', area.join() || '-');
    };";
    let mut g = Game::new(&[("alice", code)]);
    let put = |g: &mut Game, room: &str, docs: &[&str]| {
        let mut all: Vec<_> = g.world.rooms[room].objects.iter().filter(|d| d.id().unwrap().contains('-')).cloned().collect();
        all.extend(docs.iter().enumerate().map(|(n, d)| Doc::new(100 + n as u64, obj(d))));
        for d in &all {
            g.world.index.object_room.insert(d.id().unwrap().to_string(), room.to_string());
        }
        g.world.rooms.insert(room.to_string(), Arc::new(RoomSnapshot::new(room.to_string(), all)));
    };
    let creep = |id: &str, x: u32| {
        format!(r#"{{"_id":"{id}","type":"creep","user":"alice","name":"{id}","room":"E1N1","x":{x},"y":7,"body":[{{"type":"move","hits":100}}],"hits":100,"hitsMax":100,"store":{{}},"storeCapacity":0,"fatigue":0,"ageTime":90000}}"#)
    };
    let still = "E1N1 5 5 structure ctrl-alice true";
    let spawn = "E1N1 25 25 structure spawn-alice true";
    let see = |g: &mut Game| lines(&g.tick()["alice"]).join("|");
    assert_eq!(see(&mut g), format!("{still},{spawn} / -"));
    put(&mut g, "E1N1", &[&creep("c1", 9), &creep("c2", 9)]);
    let both = format!("{still},E1N1 9 7 creep c1 true,E1N1 9 7 creep c2 true,{spawn} / 9 7,9 7");
    assert_eq!(see(&mut g), both);
    assert_eq!(see(&mut g), both, "nobody stands there twice");
    put(&mut g, "E1N1", &[&creep("c2", 10)]);
    assert_eq!(see(&mut g), format!("{still},E1N1 10 7 creep c2 true,{spawn} / 10 7"), "one moved, one died");
    put(&mut g, "E1N1", &[]);
    assert_eq!(see(&mut g), format!("{still},{spawn} / -"));
}

/// The answers are those of the official code (`Game` as it was before it was built in fewer steps).
#[test]
fn a_bot_sees_the_official_lists_in_the_official_order() {
    let code = "module.exports.loop = () => {
        const room = Game.rooms.E1N1, id = o => o.id || o.name, all = l => l.map(id).join();
        const show = (...parts) => console.log(parts.join(' | '));
        // Before the bot asks anything: what a getter answered stays on its object, where a bot can see it.
        show(...['mine', 'egg', 'his', 'wall', 'fort', 'mast', 'spawn-alice'].map(i => i + ':' + Object.keys(Game.getObjectById(i)).filter(k => k[0] === '_')));
        show(...['CREEPS', 'MY_CREEPS', 'HOSTILE_CREEPS', 'STRUCTURES', 'MY_STRUCTURES', 'HOSTILE_STRUCTURES', 'MY_SPAWNS', 'HOSTILE_SPAWNS', 'SOURCES', 'SOURCES_ACTIVE', 'CONSTRUCTION_SITES', 'MY_CONSTRUCTION_SITES', 'HOSTILE_CONSTRUCTION_SITES', 'DROPPED_RESOURCES', 'POWER_CREEPS'].map(f => f + ' ' + all(room.find(global['FIND_' + f]))));
        show(...['creeps', 'structures', 'spawns', 'constructionSites', 'powerCreeps'].map(k => k + ' ' + Object.keys(Game[k])));
        show(all(room.lookForAt('creep', 9, 7)), all(room.lookForAt('structure', 9, 7)), all(room.lookForAt('powerCreep', 9, 7)), all(room.lookForAt('energy', 9, 7)), room.lookForAt('nothing', 9, 7));
        show(room.lookForAtArea('powerCreep', 9, 9, 49, 49, true).length, all(room.lookForAtArea('powerCreep', 0, 0, 49, 49, true).map(o => o.powerCreep)), all(room.lookForAtArea('creep', 7, 9, 7, 9, true).map(o => o.creep)));
        show(room.energyAvailable, room.energyCapacityAvailable, Game.getObjectById('spawn-alice').isActive(), room.createConstructionSite(9, 7, 'extension'), room.createConstructionSite(12, 12, 'road'));
        const at = (...a) => { try { const p = new RoomPosition(...a); return p + JSON.stringify(Object.getOwnPropertyDescriptor(p, '__packedPos')); } catch (e) { return e.message; } };
        show(at(1, 2, 'E1N1'), at('3', 2, 'E1N1'), at(-1, 2, 'E1N1'), at(1, 50, 'E1N1'), at(NaN, 2, 'E1N1'), at(1, 2, 'here'));
    };";
    let mut g = Game::new(&[("alice", code), ("bob", "module.exports.loop = () => {};")]);
    let on = |text: &str| format!(r#"{{"room":"E1N1","x":9,"y":7,"hits":100,"hitsMax":100,{text}}}"#);
    let creep = |id: &str, user: &str, rest: &str| {
        on(&format!(r#""_id":"{id}","type":"creep","user":"{user}","name":"{id}","body":[{{"type":"move","hits":100}}],"store":{{}},"storeCapacity":0,"fatigue":0,"ageTime":90000{rest}"#))
    };
    let power = |id: &str, user: &str| {
        on(&format!(r#""_id":"{id}","type":"powerCreep","user":"{user}","name":"{id}","className":"operator","level":0,"powers":{{}},"store":{{}},"storeCapacity":100,"ageTime":90000"#))
    };
    let docs = [
        creep("mine", "alice", ""),
        power("his-power", "bob"),
        creep("egg", "alice", r#","spawning":true"#),
        creep("his", "bob", ""),
        on(r#""_id":"wall","type":"constructedWall""#),
        on(r#""_id":"fort","type":"rampart","user":"alice","nextDecayTime":90000"#),
        on(r#""_id":"mast","type":"tower","user":"bob","store":{"energy":10},"storeCapacityResource":{"energy":1000}"#),
        r#"{"_id":"full","type":"source","room":"E1N1","x":3,"y":3,"energy":9,"energyCapacity":3000,"ticksToRegeneration":300}"#.into(),
        r#"{"_id":"none","type":"source","room":"E1N1","x":4,"y":3,"energy":0,"energyCapacity":3000,"nextRegenerationTime":90000}"#.into(),
        r#"{"_id":"plan","type":"constructionSite","structureType":"road","user":"alice","room":"E1N1","x":4,"y":4,"progress":0,"progressTotal":300}"#.into(),
        r#"{"_id":"plot","type":"constructionSite","structureType":"road","user":"bob","room":"E1N1","x":4,"y":5,"progress":0,"progressTotal":300}"#.into(),
        r#"{"_id":"pile","type":"energy","resourceType":"energy","energy":50,"room":"E1N1","x":9,"y":7}"#.into(),
    ];
    let mut all: Vec<_> = g.world.rooms["E1N1"].objects.iter().cloned().collect();
    all.extend(docs.iter().enumerate().map(|(n, d)| Doc::new(100 + n as u64, obj(d))));
    for d in &all {
        g.world.index.object_room.insert(d.id().unwrap().to_string(), "E1N1".into());
    }
    g.world.rooms.insert("E1N1".into(), Arc::new(RoomSnapshot::new("E1N1".into(), all)));
    let out = g.tick().remove("alice").unwrap();
    assert_eq!(out.console_error, None);
    let expected = [
        "mine:_name,_spawning,_my | egg:_name,_spawning | his:_spawning,_my | wall: | fort:_my | mast:_my,_owner | spawn-alice:_my,_name",
        "CREEPS his,mine | MY_CREEPS mine | HOSTILE_CREEPS his | STRUCTURES wall,mast,ctrl-alice,spawn-alice,fort | MY_STRUCTURES ctrl-alice,spawn-alice,fort | HOSTILE_STRUCTURES mast | MY_SPAWNS spawn-alice | HOSTILE_SPAWNS  | SOURCES full,none | SOURCES_ACTIVE full | CONSTRUCTION_SITES plot,plan | MY_CONSTRUCTION_SITES plan | HOSTILE_CONSTRUCTION_SITES plot | DROPPED_RESOURCES pile | POWER_CREEPS his-power",
        "creeps mine,egg | structures ctrl-alice,spawn-alice,fort | spawns Home | constructionSites plan | powerCreeps ",
        "his,mine,egg | wall,mast,fort | his-power | pile | -10",
        "0 | his-power | his,mine,egg",
        "300 | 300 | true | -14 | 0",
        r#"[room E1N1 pos 1,2]{"value":-2122448638,"writable":true,"enumerable":false,"configurable":false} | [room E1N1 pos 3,2]{"value":-2122448126,"writable":true,"enumerable":false,"configurable":false} | Invalid arguments in RoomPosition constructor | Invalid arguments in RoomPosition constructor | Invalid arguments in RoomPosition constructor | Invalid arguments in RoomPosition constructor"#,
    ];
    assert_eq!(lines(&out), expected);
}

#[test]
fn a_look_that_filled_the_stack_can_be_done_again() {
    let code = "let n = 0;
    module.exports.loop = () => {
        const room = Game.rooms.E1N1, look = () => room.lookForAt('structure', 25, 25).length + ' ' + room.lookForAtArea('structure', 0, 0, 49, 49, true).length;
        if (n++ < 40) return void look();
        // Looks for the first time in this tick with as good as no stack left, each time a little more.
        const pad = Array(n % 60).fill(0);
        const down = (...rest) => { try { down(...rest); } catch (e) { look(); } };
        try { down(...pad); } catch (e) {}
        console.log(look());
    };";
    let mut g = Game::patient(&[("alice", code)]);
    for n in 1..=100 {
        let out = g.tick().remove("alice").unwrap();
        assert_eq!(out.console_error, None);
        if n > 40 {
            assert_eq!(lines(&out), ["1 2"], "tick {n}");
        }
    }
}

#[test]
fn an_endless_loop_costs_only_its_own_player() {
    let code = "module.exports.loop = () => { console.log(Game.time); if (Memory.spin) while (true) {} Memory.spin = 1; };";
    let mut g = Game::new(&[("alice", COUNTER), ("eve", code)]);
    g.tick();
    let started = Instant::now();
    let outs = g.tick();
    assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
    assert!(outs["eve"].timed_out);
    assert!(outs["eve"].console_error.as_ref().unwrap().contains("CPU time limit"));
    assert_eq!(lines(&outs["alice"]), ["n 2"]);
    assert_eq!(g.world.users["eve"].cpu_available, 9_600, "a timed out tick is billed in full");
    g.set_code("eve", COUNTER);
    assert_eq!(g.tick()["eve"].console_error, None, "new code runs again");
}

#[test]
fn a_loop_with_a_short_loop_inside_can_be_stopped() {
    let code = "let n = 0; module.exports.loop = () => { if (n++) while (true) new Array(1000).fill(0); };";
    let mut g = Game::new(&[("eve", code)]);
    g.tick();
    assert!(g.tick()["eve"].timed_out);
    g.set_code("eve", COUNTER);
    assert_eq!(lines(&g.tick()["eve"]), ["n 1"]);
    // It halted when told to, so its next tick is not refused.
    let mut g = Game::new(&[("eve", code)]);
    g.tick();
    g.tick();
    assert!(!g.tick()["eve"].console_error.as_ref().unwrap().contains("still busy"));
}

#[test]
fn an_empty_bucket_shortens_the_time_a_loop_may_take() {
    let mut g = Game::new(&[("eve", "let n = 0; module.exports.loop = () => { if (n++) while (true) {} };")]);
    g.tick();
    g.world.users.get_mut("eve").unwrap().cpu_available = 0;
    let started = Instant::now();
    assert!(g.tick()["eve"].timed_out);
    assert!(started.elapsed() < Duration::from_millis(1200), "{:?}", started.elapsed());
}

#[test]
fn filling_the_memory_restarts_only_that_bot() {
    let code = "const all = []; module.exports.loop = () => { while (true) all.push(new Array(1000).fill({})); };";
    let mut g = Game::new(&[("alice", COUNTER), ("eve", code)]);
    let outs = g.tick();
    assert!(outs["eve"].console_error.as_ref().unwrap().contains("128 MB"), "{:?}", outs["eve"].console_error);
    assert_eq!(lines(&outs["alice"]), ["n 1"]);
    let started = Instant::now();
    for _ in 0..5 {
        assert!(lines(&g.tick()["eve"]).is_empty(), "it rests");
    }
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    g.set_code("eve", COUNTER);
    assert_eq!(lines(&g.tick()["eve"]), ["n 1"], "new code starts at once");
}

/// A bot with much WebAssembly needs memory beside its heap, and more of it while V8 compiles.
#[test]
fn a_bot_has_room_beside_its_heap() {
    let code = "module.exports.loop = () => { const all = []; try { for (let i = 0; i < 6; i++) all.push(new WebAssembly.Memory({ initial: 2048 })); } catch (e) { console.log(e.name); } console.log(all.length); };";
    let mut g = Game::patient(&[("alice", code)]);
    let out = g.tick().remove("alice").unwrap();
    assert_eq!((lines(&out), out.console_error.clone()), (vec!["6"], None));
}

#[test]
fn a_bot_sees_its_real_memory_use() {
    let code = "const keep = []; module.exports.loop = () => {
        const before = Game.cpu.getHeapStatistics();
        keep.push(new Array(2e6).fill(1.5), new Uint8Array(1 << 24));
        const after = Game.cpu.getHeapStatistics();
        console.log(Object.keys(after).join());
        console.log(Object.values(after).every(Number.isInteger), after.heap_size_limit / 1024 / 1024);
        console.log(after.used_heap_size - before.used_heap_size > 1.5e7, after.externally_allocated_size - before.externally_allocated_size >= 1 << 24);
        keep.push(new WebAssembly.Memory({ initial: 1024 }));
        console.log('wasm', Game.cpu.getHeapStatistics().externally_allocated_size - after.externally_allocated_size < 1 << 20);
        console.log(before.used_heap_size > 1e6, after.total_heap_size >= after.used_heap_size, after.total_available_size > 0, after.total_available_size <= after.heap_size_limit);
    };";
    let mut g = Game::patient(&[("alice", code)]);
    let out = g.tick().remove("alice").unwrap();
    let names = "total_heap_size,total_heap_size_executable,total_physical_size,total_available_size,used_heap_size,heap_size_limit,malloced_memory,peak_malloced_memory,does_zap_garbage,externally_allocated_size";
    assert_eq!((lines(&out), out.console_error.clone()), (vec![names, "true 128", "true true", "wasm true", "true true true true"], None));
}

#[test]
fn buffers_outside_the_heap_are_limited_too() {
    let code = "module.exports.loop = () => { const all = []; try { for (let i = 0; i < 64; i++) all.push(new Uint8Array(1 << 24)); } catch (e) { console.log(e.name, all.length < 10); } };";
    let mut g = Game::new(&[("eve", code)]);
    assert_eq!(lines(&g.tick()["eve"]), ["RangeError true"]);
}

#[test]
fn a_bot_that_replaces_the_games_functions_harms_only_itself() {
    let code = "module.exports.loop = () => {
        for (const k of Object.getOwnPropertyNames(globalThis)) if (k.startsWith('__krebs')) globalThis[k] = () => '{\"intents\":5}';
        JSON.stringify = () => '[';
        Array.prototype.push = Array.prototype.map = () => { throw 1; };
        String = undefined;
        let sum = 0;
        for (let i = 0; i < 3e7; i++) sum += Math.sqrt(i);
        globalThis.sum = sum;
    };";
    let mut g = Game::new(&[("alice", COUNTER), ("eve", code)]);
    for n in 1..=3 {
        let outs = g.tick();
        assert_eq!(lines(&outs["alice"]), [format!("n {n}")]);
        let eve = &outs["eve"];
        // After the first tick its own changes keep the game from starting, so it does no work.
        assert!(if n == 1 { eve.billed_cpu() >= 5 } else { eve.console_error.is_some() }, "{n}: {} {:?}", eve.billed_cpu(), eve.console_error);
    }
}

#[test]
fn drawings_come_back_only_for_the_places_somebody_looks_at() {
    let code = "module.exports.loop = () => {
        new RoomVisual().text('all', 1, 2);
        Game.rooms.E1N1.visual.circle(3, 4).text('\u{e9}\u{20ac}', 5, 6);
        new RoomVisual('W9N9').line(1, 1, 2, 2);
        Game.map.visual.circle(new RoomPosition(7, 8, 'E1N1'));
        console.log(Game.rooms.E1N1.visual.export().length);
        if (Game.time === 4) throw new Error('late');
        if (Game.time === 5) Game.rooms.E1N1.visual.clear();
    };";
    let mut g = Game::new(&[("alice", code), ("bob", COUNTER)]);
    let out = g.tick().remove("alice").unwrap();
    assert_eq!(out.console_error, None);
    assert!(out.visuals.is_empty(), "nobody looks: {:?}", out.visuals);

    g.places = ["", "E1N1", "E2N1", "map", "constructor", "__proto__"].map(String::from).to_vec();
    let own = "{\"t\":\"c\",\"x\":3,\"y\":4}\n{\"t\":\"t\",\"text\":\"\u{e9}\u{20ac}\",\"x\":5,\"y\":6}\n";
    let all = "{\"t\":\"t\",\"text\":\"all\",\"x\":1,\"y\":2}\n";
    let map = "{\"t\":\"c\",\"x\":7,\"y\":8,\"n\":\"E1N1\",\"s\":{}}\n";
    let drawn = |all_of: &[(&str, &str)]| all_of.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect::<HashMap<_, _>>();
    for n in 2..=4 {
        let outs = g.tick();
        assert_eq!(outs["alice"].visuals, drawn(&[("", all), ("E1N1", own), ("map", map)]), "{n}");
        assert_eq!(outs["alice"].console_error.is_some(), n == 4, "{:?}", outs["alice"].console_error);
        assert!(outs["bob"].visuals.is_empty(), "somebody else's drawings");
    }
    assert_eq!(g.tick()["alice"].visuals, drawn(&[("", all), ("map", map)]), "cleared");
}

/// The game allows 500 KB in each room, and somebody can look at many rooms.
#[test]
fn drawings_never_cost_a_bot_its_tick() {
    let code = "module.exports.loop = () => {
        Object.defineProperty(Object.prototype, 'E3N1', { set() {}, get() { return 'not drawn'; }, configurable: true });
        for (let i = 1; i <= 60; i++) if (i !== 3) new RoomVisual('E' + i + 'N1').import('\u{20ac}'.repeat(5e5));
        new RoomVisual('E3N1').text('x', 1, 1);
        Memory.n = (Memory.n || 0) + 1;
        console.log('n', Memory.n);
    };";
    let mut g = Game::patient(&[("eve", code)]);
    g.places = (1..=60).map(|i| format!("E{i}N1")).collect();
    for n in 1..=3 {
        let out = g.tick().remove("eve").unwrap();
        assert_eq!((lines(&out), &out.console_error), (vec![format!("n {n}").as_str()], &None));
        assert_eq!(out.visuals.len(), 11, "1.5 MB each");
    }
}

/// The drawings are read after the time of the tick is taken.
#[test]
fn a_getter_in_place_of_a_drawing_never_runs() {
    let code = "module.exports.loop = () => {
        Object.defineProperty(Object.prototype, 'E1N1', { configurable: true, set() {}, get() {
            Object.defineProperty(this, 'E1N1', { configurable: true, get() { return 'x'; }, set() {} });
        } });
        new RoomVisual('E1N1').text('x', 1, 1);
        delete Object.prototype.E1N1;
        console.log('played');
        Object.defineProperty(Object.prototype, 'value', { configurable: true, get() { return 'its code ran'; } });
    };";
    let mut g = Game::new(&[("eve", code)]);
    g.places = vec!["E1N1".into()];
    let out = g.tick().remove("eve").unwrap();
    assert_eq!((lines(&out), &out.console_error), (vec!["played"], &None));
    assert!(out.visuals.is_empty(), "{:?}", out.visuals);
}

#[test]
fn the_servers_own_functions_are_out_of_reach() {
    let code = "module.exports.loop = () => console.log(Object.getOwnPropertyNames(globalThis).filter(k => k.startsWith('__krebs')).sort());";
    let mut g = Game::new(&[("eve", code)]);
    let names = "__krebs_consts_installed,__krebs_fast_js,__krebs_set_remote_intershard,__krebs_skip_visuals,__krebs_world_size";
    assert_eq!(lines(&g.tick()["eve"]), [names]);
}

#[test]
fn work_in_a_promise_is_billed_and_can_be_stopped() {
    let mut g = Game::new(&[("eve", "let n = 0; module.exports.loop = () => { if (n++) Promise.resolve().then(() => { while (true) {} }); };")]);
    g.tick();
    let out = g.tick().remove("eve").unwrap();
    assert!(out.timed_out);
    assert_eq!(out.billed_cpu(), 500);
}

#[test]
fn a_huge_result_is_refused() {
    let code = "Object.prototype.toJSON = function () { return this.intents ? { intents: {}, pad: 'x'.repeat(2e7) } : this; }; module.exports.loop = () => {};";
    let mut g = Game::new(&[("alice", COUNTER), ("eve", code)]);
    let outs = g.tick();
    assert!(outs["eve"].console_error.as_ref().unwrap().contains("too large"), "{:?}", outs["eve"].console_error);
    assert_eq!(lines(&outs["alice"]), ["n 1"]);
}

#[test]
fn one_enormous_request_for_memory_ends_only_that_bot() {
    for grab in [
        "const a = []; for (;;) a.push(1.5);",
        "new Array(3e7).fill(0).map(x => [x]);",
        "JSON.stringify('x'.repeat(5e8));",
        "let s = 'ab'; for (;;) { s += s; s.charCodeAt(0); [...s]; }",
        "const m = new Map(); for (let i = 0; ; i++) m.set(i, i);",
    ] {
        let mut g = Game::new(&[("alice", COUNTER), ("eve", &format!("module.exports.loop = () => {{ {grab} }};"))]);
        let outs = g.tick();
        assert!(outs["eve"].console_error.is_some(), "{grab}");
        assert_eq!(lines(&outs["alice"]), ["n 1"]);
        assert_eq!(lines(&g.tick()["alice"]), ["n 2"]);
    }
}

#[test]
fn a_step_that_nothing_can_stop_ends_with_its_process() {
    let code = "let n = 0; module.exports.loop = () => { if (n++) JSON.parse('[' + '[],'.repeat(6e7) + '0]'); };";
    let mut g = Game::new(&[("alice", COUNTER), ("eve", code)]);
    g.tick();
    let started = Instant::now();
    let outs = g.tick();
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    assert!(outs["eve"].timed_out);
    assert_eq!(outs["eve"].billed_cpu(), 500);
    assert_eq!(lines(&outs["alice"]), ["n 2"]);
}

#[test]
fn code_that_needs_long_to_start_waits_for_a_long_start() {
    // Nothing can stop this step, like the compiling of very large code.
    let slow = "'a'.repeat(1e6).lastIndexOf('a'.repeat(5e5) + 'b'); module.exports.loop = () => {};";
    let mut g = Game::new(&[("alice", "module.exports.loop = () => {};")]);
    g.tick();
    g.set_code("alice", slow);
    let error = g.tick().remove("alice").unwrap().console_error.unwrap();
    assert!(error.contains("next try is in 99 ticks"), "{error}");
    assert_eq!(g.tick()["alice"].console_error, None, "it waits");
}

#[test]
fn uploading_again_does_not_end_the_rest_after_repeated_crashes() {
    let bomb = "module.exports.loop = () => { if (Game.time > 1) { const a = []; for (;;) a.push([1]); } };";
    let mut g = Game::patient(&[("eve", bomb)]);
    assert!(!g.tick()["eve"].timed_out);
    let crash = |g: &mut Game| {
        let error = g.tick().remove("eve").unwrap().console_error.unwrap_or_default();
        assert!(error.contains("memory"), "{error}");
    };
    crash(&mut g);
    g.set_code("eve", bomb);
    crash(&mut g); // the first new code starts at once
    g.set_code("eve", bomb);
    assert!(!g.tick()["eve"].timed_out, "it rests");
}

#[test]
fn a_tick_that_does_not_count_saves_nothing() {
    let code = "let n = 0; module.exports.loop = () => {
        const s = RawMemory.segments; RawMemory.setActiveSegments([1]);
        console.log(Memory.v, s[1]);
        if (++n === 2) { Memory.v = s[1] = 'lost'; Promise.resolve().then(() => { while (true) {} }); }
        if (n === 1) Memory.v = s[1] = 'kept';
    };";
    let mut g = Game::new(&[("alice", code)]);
    g.tick();
    assert!(g.tick()["alice"].timed_out);
    assert_eq!(lines(&g.tick()["alice"]), ["kept kept"]);
}

#[test]
fn a_binary_module_loaded_again_counts_as_memory() {
    let mut g = Game::patient(&[("eve", "")]);
    let main = "const keep = []; module.exports.loop = () => { if (Game.time < 2) return; try { for (let i = 0; i < 100; i++) { delete require.cache.lib; keep.push(require('lib')); } console.log('all', keep[0] === keep[1]); } catch (e) { console.log(e.name); } };";
    let modules = HashMap::from([
        ("main".to_string(), CodeModule::from(main)),
        ("lib".to_string(), CodeModule::Binary("AAAA".repeat(1 << 20))),
    ]);
    g.world.users.get_mut("eve").unwrap().set_code(modules, 0);
    g.tick();
    let out = g.tick().remove("eve").unwrap();
    assert!(lines(&out) == ["RangeError"] || lines(&out) == ["all true"], "{:?} {:?}", lines(&out), out.console_error);
}

#[test]
fn a_heavy_path_search_can_be_stopped() {
    let code = "let n = 0; module.exports.loop = () => { if (!n++) return;
        const goals = new Array(300000).fill({ pos: new RoomPosition(1, 1, 'E9N9'), range: 0 });
        PathFinder.search(Game.spawns.Home.pos, goals, { maxOps: 1e9, maxRooms: 64 }); };";
    let mut g = Game::new(&[("eve", code)]);
    g.tick();
    let started = Instant::now();
    let out = g.tick().remove("eve").unwrap();
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    if out.timed_out {
        assert!(!g.tick()["eve"].console_error.as_ref().is_some_and(|e| e.contains("still busy")));
    }
}

#[test]
fn uploading_again_and_again_gives_no_extra_time() {
    let mut g = Game::new(&[("eve", "while (true) {}")]);
    g.tick();
    g.set_code("eve", "while (true) {} // again");
    let started = Instant::now();
    assert!(g.tick()["eve"].timed_out);
    assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
}

#[test]
fn a_bot_sees_who_owns_what_is_in_its_room() {
    let code = "module.exports.loop = () => console.log(Game.rooms.E1N1.find(FIND_HOSTILE_CREEPS).map(c => c.owner.username).sort());";
    let mut g = Game::new(&[("alice", code), ("bob", "")]);
    g.world.users.get_mut("bob").unwrap().username = "Bobby".into();
    let mut docs = g.world.rooms["E1N1"].objects.clone();
    for (i, user) in ["bob", "2"].iter().enumerate() {
        docs.push(Doc::new(90 + i as u64, obj(&format!(
            r#"{{"_id":"c{i}","type":"creep","name":"c{i}","user":"{user}","room":"E1N1","x":{},"y":9,"hits":100,"hitsMax":100,"body":[{{"type":"move","hits":100}}],"store":{{}},"storeCapacity":0,"fatigue":0,"spawning":false,"ageTime":90000}}"#,
            10 + i
        ))));
    }
    g.world.rooms.insert("E1N1".into(), Arc::new(RoomSnapshot::new("E1N1".into(), docs)));
    let out = g.tick().remove("alice").unwrap();
    assert_eq!((lines(&out), out.console_error.clone()), (vec!["Bobby,Invader"], None));
}

/// A highway room holds nothing most of the time, and then has no objects of its own to be known by.
#[test]
fn an_observer_shows_an_empty_room_too() {
    let code = "module.exports.loop = () => {
        const seen = Game.rooms.E2N1;
        console.log(Object.keys(Game.rooms).join(), seen ? [seen.find(FIND_STRUCTURES).length, typeof seen.controller].join() : 'unseen');
        console.log(['E2N1', 'E9N1'].map((room) => Game.getObjectById('watch').observeRoom(room)).join());
    };";
    let mut g = Game::new(&[("alice", code), ("bob", "")]);
    g.world.users.remove("bob");
    g.world.index.presence.remove("bob");
    g.world.rooms.remove("E2N1");
    let mut docs: Vec<_> = g.world.rooms["E1N1"].objects.iter().filter(|d| d.id() != Some("ctrl-alice")).cloned().collect();
    docs.push(Doc::new(90, obj(r#"{"_id":"ctrl-alice","type":"controller","user":"alice","room":"E1N1","x":5,"y":5,"level":8,"progress":0,"downgradeTime":90000}"#)));
    docs.push(Doc::new(91, obj(r#"{"_id":"watch","type":"observer","user":"alice","room":"E1N1","x":9,"y":9,"hits":500,"hitsMax":500}"#)));
    g.world.install_room(Arc::new(RoomSnapshot::new("E1N1".into(), docs)));
    g.world.index.object_room.insert("watch".into(), "E1N1".into());
    // The last order counts, and room E9N1 is not in this world.
    assert_eq!(lines(&g.tick()["alice"]), ["E1N1 unseen", "0,0"]);
    assert_eq!(lines(&g.tick()["alice"]), ["E1N1 unseen", "0,0"]);
    g.set_code("alice", &code.replace("'E2N1', 'E9N1'", "'E2N1'"));
    assert_eq!(lines(&g.tick()["alice"]), ["E1N1 unseen", "0"]);
    assert_eq!(lines(&g.tick()["alice"]), ["E1N1,E2N1 0,undefined", "0"]);
}

/// Else the server plays on while every bot rests, and only the players' consoles say why.
#[test]
fn a_server_whose_game_api_is_incomplete_finds_out_before_it_plays() {
    assert_eq!(Game::new(&[]).host.check(), Ok(()));
    let error = host("throw new Error('API module not found: heap');", Duration::from_millis(1500)).check().unwrap_err();
    assert!(error.contains("API module not found: heap"), "{error}");
}

/// What engine 4.4 changed in the game's own JavaScript.
#[test]
fn a_bot_gets_the_answers_of_engine_4_4() {
    let code = r#"module.exports.loop = () => {
        const {controller} = Game.rooms.E1N1, answers = [];
        // Ten rooms apart, whatever the size of the world.
        answers.push(Game.market.calcTransactionCost(1000, 'E1N1', 'E11N1'));
        answers.push(controller.destroy(), Game.spawns.Home.destroy());
        answers.push(Game.map.hasTerminalConnection('E1N1', 'E11N1'), Game.map.hasTerminalConnection('E1N1', 'sim'));
        const way = () => JSON.stringify(Game.spawns.Home.pos.findPathTo(40, 30, {ignoreCreeps: true}));
        const before = way();
        PathFinder.use(false);
        answers.push(before === way());
        console.log(JSON.stringify(answers));
    };"#;
    let mut game = Game::new(&[("alice", code)]);
    let out = &game.tick()["alice"];
    let said = lines(out);
    assert!(said.contains(&"[284,-7,0,true,false,true]"), "{said:?}");
    assert!(said.iter().any(|line| line.contains("`PathFinder.use` is deprecated and has no effect")), "{said:?}");
}

#[test]
fn errors_and_broken_code_reach_the_player() {
    let mut g = Game::new(&[("alice", "module.exports.loop = () => { Memory.a = 1; throw new Error('oops'); };"), ("bob", "this is not code")]);
    let outs = g.tick();
    assert!(outs["alice"].console_error.as_ref().unwrap().contains("oops"));
    assert!(outs["bob"].console_error.as_ref().unwrap().contains("SyntaxError"), "{:?}", outs["bob"].console_error);
    assert!(g.memory("alice").contains(r#""a":1"#));
}

#[test]
fn too_much_memory_is_refused_and_the_old_memory_stays() {
    let mut g = Game::new(&[("alice", "module.exports.loop = () => { if (Memory.ok) Memory.big = 'x'.repeat(3e6); Memory.ok = 1; };")]);
    g.tick();
    let out = g.tick().remove("alice").unwrap();
    assert!(out.console_error.unwrap().contains("2 MB"));
    assert_eq!(g.memory("alice"), r#"{"ok":1}"#);
}

#[test]
fn inter_shard_memory_outlives_an_upload() {
    let mut g = Game::new(&[("alice", "module.exports.loop = () => InterShardMemory.setLocal('kept');")]);
    g.tick();
    g.set_code("alice", "module.exports.loop = () => console.log(InterShardMemory.getLocal());");
    assert_eq!(lines(&g.tick()["alice"]), ["kept"]);
    assert_eq!(g.world.users["alice"].inter_shard_memory.to_utf8_lossy(), "kept");
}

#[test]
fn inter_shard_memory_nobody_wrote_reads_as_null() {
    // Hivemind parses it as it comes: `null` is JSON, an empty text is not.
    let mut g = Game::new(&[("alice", "module.exports.loop = () => console.log(JSON.stringify([InterShardMemory.getLocal(), InterShardMemory.getRemote('shard9')]));")]);
    assert_eq!(lines(&g.tick()["alice"]), ["[null,null]"]);
}

#[test]
fn inter_shard_memory_can_be_written_every_tick() {
    let mut g = Game::new(&[("alice", "module.exports.loop = () => InterShardMemory.setLocal((InterShardMemory.getLocal() || '') + 'x');")]);
    for _ in 0..3 {
        g.tick();
    }
    assert_eq!(g.world.users["alice"].inter_shard_memory.to_utf8_lossy(), "xxx");
}

#[test]
fn a_bot_can_ask_whether_a_room_is_open() {
    let code = "module.exports.loop = () => console.log(['E1N1', 'E2N1', 'E3N1'].map(r => Game.map.getRoomStatus(r).status));";
    let mut g = Game::new(&[("alice", code), ("bob", ""), ("carol", "")]);
    g.world.meta.novice[1] = Some(u64::MAX / 2);
    g.world.meta.statuses[2] = RoomStatus::OutOfBorders;
    assert_eq!(lines(&g.tick()["alice"]), ["normal,novice,closed"]);
}

#[test]
fn a_binary_module_arrives_as_bytes() {
    let mut g = Game::new(&[("alice", "")]);
    let modules = HashMap::from([
        ("main".to_string(), CodeModule::from("module.exports.loop = () => console.log(new WebAssembly.Module(require('lib')) instanceof WebAssembly.Module);")),
        ("lib".to_string(), CodeModule::Binary("AGFzbQEAAAA=".into())),
    ]);
    g.world.users.get_mut("alice").unwrap().set_code(modules, 0);
    let out = g.tick().remove("alice").unwrap();
    assert_eq!((lines(&out), out.console_error.clone()), (vec!["true"], None));
}

/// The second tick reads the flag back from the server, which keeps the players' flags apart.
#[test]
fn a_flag_placed_by_code_is_in_game_flags_the_next_tick() {
    let code = "module.exports.loop = () => {
        console.log(Object.keys(Game.flags).join());
        if (Game.time === 1) Game.rooms.E1N1.createFlag(7, 8, 'mine', COLOR_RED, COLOR_BLUE);
    };";
    let mut g = Game::new(&[("alice", code), ("bob", code.replace("E1N1", "E2N1").replace("mine", "theirs").as_str())]);
    g.tick();
    let out = g.tick();
    assert_eq!((lines(&out["alice"]), lines(&out["bob"])), (vec!["mine"], vec!["theirs"]));
}
