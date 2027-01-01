//! Bots in Rust, played by the real tick, with some that misbehave.

use engine::doc::{Doc, Obj, Val};
use engine::policy::{Compat, Policy};
use engine::runner::RunOutput;
use engine::tick::TickEngine;
use engine::world::{RoomSnapshot, RoomStatus, RoomTerrain, TerrainStore, UserState, World};
use runtime::native_host::NativeHost;
use runtime::{IntentEmitter, NativeBot, NativeBotKind, NativeTick};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use util::json;
use util::jsstr::JsStr;

/// Calls `play` with the number of ticks this bot has been awake, and repeats each command in its answer.
struct Scripted<F>(F, u64);

impl<F: Fn(u64, &mut NativeTick<'_>) + Send> NativeBot for Scripted<F> {
    fn tick(&mut self, tick: &mut NativeTick<'_>) {
        self.1 += 1;
        (self.0)(self.1, tick);
    }

    fn command(&mut self, tick: &mut NativeTick<'_>, command: &str) -> Result<String, String> {
        match command {
            "halt" => tick.halt(),
            "panic" => panic!("command"),
            "wrong" => return Err("no".into()),
            _ => {}
        }
        Ok(format!("{command} {}", self.1))
    }
}

fn kind(name: &str, play: impl Fn(u64, &mut NativeTick<'_>) + Send + Sync + Clone + 'static) -> NativeBotKind {
    NativeBotKind::new(name, move || Scripted(play.clone(), 0))
}

/// Says how many ticks it has been awake.
fn counter() -> NativeBotKind {
    kind("bob", |n, tick| tick.log(format!("n {n}")))
}

struct Game {
    world: World,
    engine: TickEngine,
    host: NativeHost,
    places: Vec<String>,
}

fn obj(text: &str) -> Obj {
    match Val::from_json(&json::parse(text).unwrap()) {
        Val::Obj(o) => o,
        _ => panic!("not an object: {text}"),
    }
}

impl Game {
    /// One room for each bot, whose player has its name.
    fn new(bots: Vec<NativeBotKind>) -> Self {
        let mut world = World::new(Policy::new(1, Compat::Private));
        let mut terrain = TerrainStore::new();
        for (i, player) in bots.iter().map(NativeBotKind::name).enumerate() {
            let room = format!("E{}N1", i + 1);
            let (x, y) = engine::common::room_name_to_xy(&room).unwrap();
            world.meta.insert(room.clone(), x, y, RoomStatus::Normal);
            terrain.insert(room.clone(), Arc::new(RoomTerrain::from_row_major_digits(&[b'0'; 2500])));
            let spawn = format!(r#"{{"_id":"spawn-{player}","type":"spawn","name":"Home","user":"{player}","room":"{room}","x":25,"y":25,"hits":5000,"hitsMax":5000,"store":{{"energy":300}},"storeCapacityResource":{{"energy":300}}}}"#);
            let controller = format!(r#"{{"_id":"ctrl-{player}","type":"controller","user":"{player}","room":"{room}","x":5,"y":5,"level":1,"progress":0,"downgradeTime":90000}}"#);
            world.index.object_room.insert(format!("spawn-{player}"), room.clone());
            let docs = [controller, spawn].iter().enumerate().map(|(n, d)| Doc::new((i * 10 + n) as u64, obj(d))).collect();
            world.install_room(Arc::new(RoomSnapshot::new(room, docs)));
            let mut user = UserState::new(player.to_string(), player.to_string(), 100, 0);
            user.runner_mode = format!("native:{player}");
            world.users.insert(player.to_string(), user);
        }
        world.terrain = Arc::new(terrain);
        // On the clock a tick may take 300 ms, or less with an empty bucket.
        let host = NativeHost::new(bots, Duration::from_millis(300)).unwrap();
        Self { world, engine: TickEngine::new(2, None), host, places: Vec::new() }
    }

    fn tick(&mut self) -> HashMap<String, RunOutput> {
        let outs = Mutex::new(HashMap::new());
        let (host, places) = (&self.host, &self.places);
        self.engine.step(&mut self.world, Vec::new(), |w, job| {
            let out = host.run(job.runner_mode.strip_prefix("native:").unwrap(), w, job, places);
            outs.lock().unwrap().insert(out.user_id.clone(), out.clone());
            out
        });
        outs.into_inner().unwrap()
    }

    fn user(&mut self, player: &str) -> &mut UserState {
        self.world.users.get_mut(player).unwrap()
    }

    fn lines(&mut self, player: &str) -> Vec<String> {
        lines(&self.tick()[player])
    }
}

fn lines(out: &RunOutput) -> Vec<String> {
    out.console_log.iter().map(|(line, _)| line.clone()).collect()
}

fn work(ms: u64) {
    let start = util::sys::thread_cpu_time_ns();
    while util::sys::thread_cpu_time_ns() - start < ms * 1_000_000 {
        std::hint::black_box(0);
    }
}

#[test]
fn a_bot_reads_the_whole_world_and_gives_orders_without_any_code_uploaded() {
    let alice = kind("alice", |_, tick| {
        let hidden = tick.world.rooms["E2N1"].objects.len();
        tick.log(format!("{} {} {hidden} {:?}", tick.user_id, tick.world.game_time(), tick.view().visible_rooms()));
        IntentEmitter::new(&mut tick.intents).create_creep("spawn-alice", "Ann", &["move"]);
    });
    let mut g = Game::new(vec![alice, counter()]);
    let time = g.world.game_time();
    assert_eq!(g.lines("alice"), [format!(r#"alice {time} 2 ["E1N1"]"#)]);
    let named = |d: &&engine::doc::DocRef| d.get("name").and_then(Val::as_str) == Some("Ann");
    assert!(g.world.rooms["E1N1"].objects.iter().any(|d| named(&d)));
}

#[test]
fn memory_is_kept_told_of_and_written_only_when_the_bot_wants_to() {
    let alice = kind("alice", |n, tick| {
        tick.log(format!("{} {}", tick.memory(), tick.is_memory_changed_outside()));
        if n == 2 {
            tick.set_memory("mine").unwrap();
            assert_eq!(tick.memory().to_utf8_lossy(), "mine");
            assert!(tick.set_memory("x".repeat(2 * 1024 * 1024 + 1)).is_err());
        }
    });
    let mut g = Game::new(vec![alice]);
    let out = &g.tick()["alice"];
    assert_eq!((lines(out), &out.memory), (vec!["{} false".to_string()], &None));
    assert_eq!(g.lines("alice"), ["{} false"]);
    assert_eq!(g.world.users["alice"].memory.to_utf8_lossy(), "mine");
    let text = |w: &World| match &w.users["alice"].memory {
        JsStr::Latin1(text) => text.clone(),
        JsStr::Utf16(_) => unreachable!(),
    };
    let before = text(&g.world);
    assert_eq!(g.lines("alice"), ["mine false"]);
    assert!(Arc::ptr_eq(&before, &text(&g.world)), "nothing is copied when nothing changed");
    g.user("alice").set_memory("theirs".into());
    assert_eq!(g.lines("alice"), ["theirs true"]);
    assert_eq!(g.lines("alice"), ["theirs false"]);
}

#[test]
fn segments_and_inter_shard_memory_follow_the_rules_of_javascript() {
    let alice = kind("alice", |n, tick| {
        let changed: Vec<u8> = tick.segments_changed_outside().collect();
        let shown = |id| tick.segment(id).map(|s| s.to_utf8_lossy());
        let line = format!("{:?} {:?} {changed:?} {:?}", shown(3), shown(4), tick.inter_shard_memory().map(|s| s.to_utf8_lossy()));
        tick.log(line);
        if n == 1 {
            tick.set_active_segments(&[3, 4]).unwrap();
            assert!(tick.set_active_segments(&[0; 11]).is_err() && tick.set_active_segments(&[100]).is_err());
            tick.set_segment(3, "three").unwrap();
            assert!(tick.set_segment(100, "").is_err());
            assert!(tick.set_segment(5, "x".repeat(100 * 1024 + 1)).is_err());
            tick.set_inter_shard_memory("shared").unwrap();
            assert!(tick.set_inter_shard_memory("\u{e9}".repeat(60_000)).is_err());
        }
        if n == 2 {
            // Two are active, so there is room for eight more.
            (10..18).for_each(|id| tick.set_segment(id, "").unwrap());
            assert!(tick.set_segment(18, "").is_err());
            tick.set_segment(3, "again").unwrap();
            tick.set_segment(10, "again").unwrap();
        }
    });
    let mut g = Game::new(vec![alice]);
    assert_eq!(g.lines("alice"), ["None None [] None"]);
    g.user("alice").set_segment(7, "outside".into());
    assert_eq!(g.lines("alice"), [r#"Some("three") Some("") [7] Some("shared")"#]);
    assert_eq!(g.lines("alice"), [r#"Some("again") Some("") [] Some("shared")"#]);
    assert_eq!(g.world.users["alice"].inter_shard_memory.to_utf8_lossy(), "shared");
    assert_eq!(g.world.users["alice"].segments[&7].to_utf8_lossy(), "outside");
}

#[test]
fn the_console_shows_lines_answers_and_errors() {
    let alice = kind("alice", |n, tick| {
        tick.log("plain");
        tick.log_html("<b>");
        if n == 2 {
            (0..2000).for_each(|i| tick.log(i.to_string()));
        }
        if n == 3 {
            tick.log("x".repeat(300_000));
            tick.log("more");
        }
    });
    let mut g = Game::new(vec![alice, counter()]);
    g.user("alice").console_commands = vec![("one".into(), false), ("two".into(), true), ("wrong".into(), false)];
    let out = g.tick().remove("alice").unwrap();
    assert_eq!(out.console_log, [("plain".to_string(), true), ("<b>".to_string(), false)]);
    assert_eq!(out.console_results, ["one 1", "Error: no"]);
    let out = g.tick().remove("alice").unwrap();
    assert_eq!((out.console_log.len(), out.console_results.len()), (1000, 0), "a command runs once");
    assert_eq!(g.lines("alice"), ["plain", "<b>", "[the rest of this tick was cut off]"]);
}

#[test]
fn drawings_come_back_only_where_somebody_looks() {
    let alice = kind("alice", |_, tick| {
        for place in ["E1N1", "E1N1", "", "map"] {
            tick.draw(place, "{}\n").unwrap();
        }
        assert!(tick.draw("E2N1", &"x".repeat(500 * 1024 + 1)).is_err());
        assert!(tick.draw("map", &"x".repeat(500 * 1024 + 1)).is_ok());
    });
    let mut g = Game::new(vec![alice]);
    assert!(g.tick()["alice"].visuals.is_empty());
    g.places = vec!["E1N1".into(), "".into(), "E2N1".into()];
    let expected = [("E1N1", "{}\n{}\n"), ("", "{}\n")].map(|(place, text)| (place.to_string(), text.to_string()));
    assert_eq!(g.tick()["alice"].visuals, HashMap::from(expected));
}

#[test]
fn time_and_orders_are_billed_and_told() {
    let alice = kind("alice", |_, tick| {
        work(30);
        for name in ["a", "b", "c", "d", "e"] {
            IntentEmitter::new(&mut tick.intents).move_dir(name, 1);
            IntentEmitter::new(&mut tick.intents).say(name, "free", true);
        }
        assert!(tick.cpu_time() >= 30.0 && tick.cpu_used() >= tick.cpu_time() - 1.0 + 1.0);
        tick.log(format!("{} {} {}", tick.cpu_limit(), tick.cpu_bucket(), tick.cpu_tick_limit()));
    });
    let mut g = Game::new(vec![alice]);
    g.user("alice").cpu_available = 1000;
    assert_eq!(g.lines("alice"), ["100 1000 500"]);
    let used = g.world.users["alice"].last_used_cpu;
    assert!((31..60).contains(&used), "{used}");
    assert_eq!(g.world.users["alice"].cpu_available, 1100 - used as i64);
    g.user("alice").cpu_available = 50;
    assert_eq!(g.lines("alice"), ["100 50 150"]);
}

#[test]
fn a_tick_that_takes_too_long_is_lost_and_paid_for() {
    let alice = kind("alice", |n, tick| {
        tick.log(format!("n {n} {}", tick.is_last_tick_lost()));
        if n == 2 || n == 4 {
            tick.set_memory("lost").unwrap();
            IntentEmitter::new(&mut tick.intents).create_creep("spawn-alice", "Ann", &["move"]);
            std::thread::sleep(Duration::from_millis(400));
        }
    });
    let mut g = Game::new(vec![alice, counter()]);
    g.tick();
    let outs = g.tick();
    assert!(outs["alice"].timed_out);
    assert!(outs["alice"].console_error.as_ref().unwrap().contains("CPU time limit reached"), "{:?}", outs["alice"].console_error);
    assert_eq!(lines(&outs["bob"]), ["n 2"]);
    // As for JavaScript: 500 of it, and 100 new ones.
    assert_eq!(g.world.users["alice"].cpu_available, 9_600);
    assert_eq!(g.world.users["alice"].memory.to_utf8_lossy(), "{}");
    assert_eq!(g.world.rooms["E1N1"].objects.len(), 2, "its orders are lost");
    assert_eq!(g.lines("alice"), ["n 3 true"], "the same bot goes on");

    // With nothing saved up it pays with the ticks that follow.
    g.user("alice").cpu_available = 0;
    let out = g.tick().remove("alice").unwrap();
    assert!(out.console_error.as_ref().unwrap().contains("next"), "{:?}", out.console_error);
    g.user("alice").console_commands.push(("hello".into(), false));
    g.user("alice").set_memory("new".into());
    let mut skipped = 0;
    let out = loop {
        let outs = g.tick();
        assert!(!lines(&outs["bob"]).is_empty());
        if !outs["alice"].is_resting {
            break outs["alice"].clone();
        }
        skipped += 1;
        assert!(g.world.users["alice"].cpu_available < 100, "what it gets pays the debt");
    };
    // 400 ms at least, of which the tick itself had 100.
    assert!((3..12).contains(&skipped), "{skipped}");
    assert_eq!((lines(&out), out.console_results.clone()), (vec!["n 5 true".to_string()], vec!["hello 5".to_string()]));
}

#[test]
fn memory_from_outside_waits_for_a_bot_that_pays() {
    let alice = kind("alice", |n, tick| {
        tick.log(tick.is_memory_changed_outside().to_string());
        if n == 2 {
            std::thread::sleep(Duration::from_millis(250));
        }
    });
    let mut g = Game::new(vec![alice]);
    g.tick();
    g.user("alice").cpu_available = 0;
    assert!(g.tick()["alice"].timed_out);
    g.user("alice").set_memory("new".into());
    assert!(g.tick()["alice"].is_resting);
    let said = std::iter::repeat_with(|| g.lines("alice")).find(|l| !l.is_empty()).unwrap();
    assert_eq!(said, ["true"]);
}

#[test]
fn a_panic_costs_one_tick_and_the_bot_starts_again_from_what_is_saved() {
    let alice = kind("alice", |n, tick| {
        tick.log(format!("n {n} {}", tick.memory()));
        tick.set_memory(format!("saved {n}")).unwrap();
        if n == 3 {
            tick.set_memory("never").unwrap();
            let nothing: Vec<u8> = Vec::new();
            let _ = nothing[n as usize];
        }
    });
    let mut g = Game::new(vec![alice, counter()]);
    g.tick();
    g.tick();
    let outs = g.tick();
    let error = outs["alice"].console_error.as_ref().unwrap();
    assert!(error.contains("index out of bounds") && error.contains("native_host.rs:"), "{error}");
    assert_eq!(lines(&outs["alice"]), ["n 3 saved 2"]);
    assert_eq!(lines(&outs["bob"]), ["n 3"]);
    let outs = g.tick();
    assert_eq!((lines(&outs["alice"]), &outs["alice"].console_error), (vec!["n 1 saved 2".to_string()], &None));
    assert_eq!(lines(&outs["bob"]), ["n 4"]);

    g.user("bob").console_commands.push(("panic".into(), false));
    assert!(g.tick()["bob"].console_error.as_ref().unwrap().contains("command"));
    assert_eq!(g.lines("bob"), ["n 1"], "the command that broke it is not tried again");
}

#[test]
fn a_bot_that_panics_while_it_is_made_or_dropped_harms_nobody() {
    struct Bad;
    impl NativeBot for Bad {
        fn tick(&mut self, _: &mut NativeTick<'_>) {
            panic!("tick");
        }
    }
    impl Drop for Bad {
        fn drop(&mut self) {
            panic!("drop");
        }
    }
    let unborn = NativeBotKind::new("unborn", || -> Bad { panic!("make") });
    let mut g = Game::new(vec![unborn, NativeBotKind::new("bad", || Bad), counter()]);
    for n in 1..=3 {
        let outs = g.tick();
        assert!(outs["unborn"].console_error.as_ref().unwrap().contains("make"));
        assert!(outs["bad"].console_error.as_ref().unwrap().contains("tick"));
        assert_eq!(lines(&outs["bob"]), [format!("n {n}")]);
    }
}

#[test]
fn a_halt_a_restart_and_another_world_each_make_a_new_bot() {
    let mut g = Game::new(vec![counter()]);
    g.tick();
    g.user("bob").console_commands = vec![("halt".into(), false), ("never".into(), false)];
    let out = g.tick().remove("bob").unwrap();
    assert_eq!((out.console_error.as_deref(), out.console_results.len()), (Some("CPU halted"), 1));
    assert_eq!(g.lines("bob"), ["n 1"]);
    assert_eq!(g.lines("bob"), ["n 2"]);
    g.host.restart("bob");
    assert_eq!(g.lines("bob"), ["n 1"]);
    let mut terrain = TerrainStore::new();
    terrain.insert("E1N1".into(), g.world.terrain.get("E1N1").unwrap().clone());
    g.world.terrain = Arc::new(terrain);
    assert_eq!(g.lines("bob"), ["n 1"]);
    let bob = g.world.users.remove("bob").unwrap();
    g.host.forget_missing(&g.world);
    g.world.users.insert("bob".into(), bob);
    assert_eq!(g.lines("bob"), ["n 1"]);
}

#[test]
fn bots_play_at_the_same_time() {
    // Each waits in its tick until the other is in its own, which only works side by side.
    let meeting = Arc::new((Mutex::new(0), Condvar::new()));
    let meets = |name: &str| {
        let meeting = meeting.clone();
        kind(name, move |_, tick| {
            let (here, came) = &*meeting;
            let mut here = here.lock().unwrap();
            *here += 1;
            came.notify_all();
            let start = Instant::now();
            while *here < 2 && start.elapsed() < Duration::from_secs(5) {
                here = came.wait_timeout(here, Duration::from_millis(100)).unwrap().0;
            }
            tick.log(format!("{} here", *here));
        })
    };
    let mut g = Game::new(vec![meets("alice"), meets("bob")]);
    let outs = g.tick();
    assert_eq!((lines(&outs["alice"]), lines(&outs["bob"])), (vec!["2 here".to_string()], vec!["2 here".to_string()]));
}

#[test]
fn a_name_belongs_to_one_bot() {
    let error = NativeHost::new([counter(), counter()], Duration::from_secs(1)).err().unwrap();
    assert!(error.contains("bob"), "{error}");
    let mut g = Game::new(vec![counter()]);
    g.user("bob").runner_mode = "native:gone".into();
    let out = g.tick().remove("bob").unwrap();
    assert!(out.is_resting && out.console_error.unwrap().contains("gone"));
}
