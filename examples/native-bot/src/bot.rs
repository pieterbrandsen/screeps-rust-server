//! A bot that mines and upgrades, and uses everything the server has for a bot at least once.

use server::engine::doc::{DocRef, Val};
use server::runtime::{IntentEmitter, NativeBot, NativeTick};
use server::util::json;
use std::collections::HashSet;

const WORKERS: usize = 4;
const SAVE_EVERY: u64 = 10;
/// The segment with the bot's diary.
const DIARY: u8 = 1;

#[derive(Default)]
pub struct ExampleBot {
    /// What is kept in `Memory`. Nothing until the first tick has read it.
    saved: Option<Saved>,
    /// The workers that are on their way to the controller. A bot that starts afresh may forget them.
    full: HashSet<String>,
    ticks_awake: u64,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Saved {
    /// The ticks this bot has played, over all restarts.
    ticks: u64,
    /// How often it began.
    starts: u64,
}

impl Saved {
    fn read(text: &str) -> Self {
        let memory = json::parse(text).ok();
        let number = |key: &str| memory.as_ref().and_then(|m| m.get(key)?.as_f64()).unwrap_or(0.0) as u64;
        Self { ticks: number("ticks"), starts: number("starts") }
    }

    fn write(&self) -> String {
        format!(r#"{{"ticks":{},"starts":{}}}"#, self.ticks, self.starts)
    }
}

impl NativeBot for ExampleBot {
    fn tick(&mut self, tick: &mut NativeTick<'_>) {
        let is_start = self.saved.is_none();
        if is_start || tick.is_memory_changed_outside() {
            self.saved = Some(Saved::read(&tick.memory().to_utf8_lossy()));
        }
        let saved = self.saved.as_mut().expect("read just now");
        saved.ticks += 1;
        self.ticks_awake += 1;
        let asked = if is_start {
            saved.starts += 1;
            tick.log(format!("start {} in tick {}", saved.starts, tick.world.game_time()));
            tick.set_active_segments(&[DIARY])
        } else {
            Ok(())
        };
        // Memory costs something only in the ticks that write it.
        let kept = if is_start || saved.ticks % SAVE_EVERY == 0 { tick.set_memory(saved.write()) } else { Ok(()) };
        for error in [asked, kept].into_iter().filter_map(Result::err) {
            tick.log(error);
        }
        self.play(tick);
    }

    fn command(&mut self, tick: &mut NativeTick<'_>, command: &str) -> Result<String, String> {
        match command.split_once(' ').unwrap_or((command, "")) {
            ("status", _) => Ok(format!(
                "awake {}, {:.1} of {} ms, bucket {}",
                self.ticks_awake,
                tick.cpu_used(),
                tick.cpu_tick_limit(),
                tick.cpu_bucket()
            )),
            ("note", text) => tick.set_segment(DIARY, text).map(|()| "noted".into()),
            ("diary", _) => Ok(tick.segment(DIARY).map_or("closed".into(), |text| text.to_utf8_lossy())),
            ("panic", _) => panic!("as you wish"),
            ("sleep", ms) => {
                std::thread::sleep(std::time::Duration::from_millis(ms.parse().map_err(|e| format!("{ms}: {e}"))?));
                Ok("slept".into())
            }
            _ => Err(format!("no such command: {command}")),
        }
    }
}

impl ExampleBot {
    /// Keeps a few workers, who go to and fro between a source and the controller.
    fn play(&mut self, tick: &mut NativeTick<'_>) {
        let view = tick.view();
        for room in view.visible_rooms() {
            let (source, controller) = (view.sources_in(room).next(), view.controller_in(room));
            let workers: Vec<&DocRef> = view.my_creeps_in(room).collect();
            let mut orders = IntentEmitter::new(&mut tick.intents);
            for spawn in view.my_spawns_in(room).filter(|s| !matches!(s.get("spawning"), Some(Val::Obj(_)))) {
                if workers.len() < WORKERS && energy(spawn) >= 200.0 {
                    let name = format!("worker{}", view.game_time());
                    orders.create_creep(spawn.id().unwrap_or_default(), &name, &["work", "carry", "move"]);
                }
            }
            for worker in workers {
                let Some(id) = worker.id() else { continue };
                if energy(worker) >= 50.0 {
                    self.full.insert(id.to_string());
                } else if energy(worker) == 0.0 {
                    self.full.remove(id);
                }
                let is_full = self.full.contains(id);
                let Some(goal) = (if is_full { controller } else { source }) else { continue };
                let (from, to) = (place(worker), place(goal));
                let (dx, dy) = (to.0 - from.0, to.1 - from.1);
                let goal_id = goal.id().unwrap_or_default();
                match dx.abs().max(dy.abs()) {
                    0..=1 if !is_full => orders.harvest(id, goal_id),
                    0..=3 if is_full => orders.upgrade_controller(id, goal_id),
                    _ => orders.move_dir(id, direction(dx, dy)),
                }
            }
            let ticks = self.saved.unwrap_or_default().ticks;
            let _ = tick.draw(room, &format!("{{\"t\":\"t\",\"text\":\"{ticks} ticks\",\"x\":1,\"y\":1}}\n"));
        }
    }
}

fn energy(object: &DocRef) -> f64 {
    object.get("store").and_then(Val::as_obj).and_then(|s| s.get("energy")?.as_f64()).unwrap_or(0.0)
}

fn place(object: &DocRef) -> (i32, i32) {
    let number = |key: &str| object.get(key).and_then(Val::as_f64).unwrap_or(0.0) as i32;
    (number("x"), number("y"))
}

/// The direction of one step there: 1 is up, and on with the clock to 8.
fn direction(dx: i32, dy: i32) -> u8 {
    match (dx.signum(), dy.signum()) {
        (0, -1) => 1,
        (1, -1) => 2,
        (1, 0) => 3,
        (1, 1) => 4,
        (0, 1) => 5,
        (-1, 1) => 6,
        (-1, 0) => 7,
        _ => 8,
    }
}
