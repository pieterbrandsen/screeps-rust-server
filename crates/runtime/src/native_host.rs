//! Runs the bots that are written in Rust and built into the server.
//!
//! Such a bot runs on a worker of the tick, in the server's own process. It keeps what it knows from one tick to the
//! next, and has the memory, segments, console, drawings and CPU rules of a JavaScript bot. A panic costs it that one
//! tick. What nothing can protect the server from: a bot that never returns, aborts the process or fills its memory.

use crate::limits::*;
use crate::BotView;
use engine::intents::UserIntents;
use engine::runner::{RunJob, RunOutput};
use engine::world::{TerrainStore, UserState, World};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, Once, OnceLock, Weak};
use std::time::{Duration, Instant};
use util::jsstr::JsStr;

/// What a player's `runner_mode` starts with when a Rust bot plays for them. The name of the bot follows.
pub const NATIVE_MODE: &str = "native:";
const LOG_LINES: usize = 1000;
const LOG_CHARS: usize = 256 * 1024;
const MEMORY_CHARS: usize = 2 * 1024 * 1024;
const SEGMENT_CHARS: usize = 100 * 1024;
const SEGMENTS_AT_ONCE: usize = 10;
const ROOM_DRAWING_CHARS: usize = 500 * 1024;
const MAP_DRAWING_CHARS: usize = 1000 * 1024;
/// A bot that takes this long is named in the server's log, and again each time this much longer.
const HANGS_AFTER: Duration = Duration::from_secs(5);
const HANGS_ON_EVERY: Duration = Duration::from_secs(30);

/// A bot written in Rust. The server makes one for each player who is played by it, and a new one after a restart, a
/// panic or `NativeTick::halt`. So whatever must not get lost belongs in `NativeTick::set_memory` or a segment.
pub trait NativeBot: Send {
    /// Plays one tick. Different players' bots do so at the same time, each on a thread of its own.
    fn tick(&mut self, tick: &mut NativeTick<'_>);

    /// Answers what the player typed in the console, after the `tick` in which it arrived.
    fn command(&mut self, _tick: &mut NativeTick<'_>, _command: &str) -> Result<String, String> {
        Err("this bot takes no commands".into())
    }
}

/// A bot the server can run, under the name that its settings use.
#[derive(Clone)]
pub struct NativeBotKind {
    name: String,
    make: Arc<dyn Fn() -> Box<dyn NativeBot> + Send + Sync>,
}

impl NativeBotKind {
    pub fn new<B: NativeBot + 'static>(name: &str, make: impl Fn() -> B + Send + Sync + 'static) -> Self {
        Self { name: name.to_string(), make: Arc::new(move || Box::new(make())) }
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Everything a bot has in one tick.
pub struct NativeTick<'a> {
    /// The whole world, also what the player cannot see. `view` shows a bot that plays fair what it may know.
    pub world: &'a World,
    pub user_id: &'a str,
    /// The orders of this tick, in the form that the engine reads: what `engine::system::sanitize_intent` makes of those of
    /// JavaScript. So prices are in thousandths.
    pub intents: UserIntents,
    user: Option<&'a UserState>,
    /// The places of which somebody wants to see the drawings.
    places: &'a [String],
    active_segments: BTreeSet<u8>,
    next_segments: Option<BTreeSet<u8>>,
    is_last_lost: bool,
    is_halted: bool,
    memory: Option<JsStr>,
    segments: HashMap<u8, JsStr>,
    inter_shard_memory: Option<JsStr>,
    log: Vec<(String, bool)>,
    log_chars: usize,
    is_log_full: bool,
    drawings: HashMap<String, String>,
    drawing_chars: HashMap<String, usize>,
    cpu_start: u64,
}

impl<'a> NativeTick<'a> {
    fn new(world: &'a World, user_id: &'a str, places: &'a [String], active_segments: BTreeSet<u8>, is_last_lost: bool) -> Self {
        Self {
            world,
            user_id,
            intents: UserIntents::new(),
            user: world.users.get(user_id),
            places,
            active_segments,
            next_segments: None,
            is_last_lost,
            is_halted: false,
            memory: None,
            segments: HashMap::new(),
            inter_shard_memory: None,
            log: Vec::new(),
            log_chars: 0,
            is_log_full: false,
            drawings: HashMap::new(),
            drawing_chars: HashMap::new(),
            cpu_start: util::sys::thread_cpu_time_ns(),
        }
    }

    /// Only what the player sees.
    pub fn view(&self) -> BotView<'a> {
        BotView::new(self.world, self.user_id)
    }

    /// Whether nothing came of the last tick, neither its orders nor what it saved, because it took too long.
    pub fn is_last_tick_lost(&self) -> bool {
        self.is_last_lost
    }

    // Memory

    /// The player's `Memory` as text: what was saved last, or what this tick put in its place.
    pub fn memory(&self) -> &JsStr {
        static NOTHING: OnceLock<JsStr> = OnceLock::new();
        let saved = || self.user.map_or_else(|| NOTHING.get_or_init(JsStr::empty), |u| &u.memory);
        self.memory.as_ref().unwrap_or_else(saved)
    }

    /// Whether the console or the API replaced `Memory` since the last tick of this player.
    pub fn is_memory_changed_outside(&self) -> bool {
        self.user.is_some_and(|u| u.outside_memory.is_memory_new)
    }

    /// Saves `Memory`, at most 2 MB. A tick that does not call this leaves it as it is, and costs nothing.
    pub fn set_memory(&mut self, text: impl Into<JsStr>) -> Result<(), String> {
        let text = text.into();
        if text.len_utf16() > MEMORY_CHARS {
            return Err("Raw memory length exceeded 2 MB limit".into());
        }
        self.memory = Some(text);
        Ok(())
    }

    /// Asks for these segments, at most 10, from the next tick on and until the bot asks for others. A bot that starts
    /// afresh has none.
    pub fn set_active_segments(&mut self, ids: &[u8]) -> Result<(), String> {
        if ids.len() > SEGMENTS_AT_ONCE {
            return Err("Only 10 memory segments can be active at the same time".into());
        }
        ids.iter().try_for_each(|id| check_segment(*id))?;
        self.next_segments = Some(ids.iter().copied().collect());
        Ok(())
    }

    /// One segment: nothing unless an earlier tick asked for it or this tick wrote it, and empty when it never was written.
    pub fn segment(&self, id: u8) -> Option<JsStr> {
        if let Some(new) = self.segments.get(&id) {
            return Some(new.clone());
        }
        let saved = || self.user.and_then(|u| u.segments.get(&id).cloned()).unwrap_or_default();
        self.active_segments.contains(&id).then(saved)
    }

    /// The segments that were replaced from outside since the last tick of this player, active or not.
    pub fn segments_changed_outside(&self) -> impl Iterator<Item = u8> + 'a {
        self.user.into_iter().flat_map(|u| u.outside_memory.new_segments.iter().copied())
    }

    /// Saves a segment from 0 to 99, at most 100 KB. As for JavaScript, those that are active and those that are written
    /// may not be more than 10 together.
    pub fn set_segment(&mut self, id: u8, text: impl Into<JsStr>) -> Result<(), String> {
        check_segment(id)?;
        let text = text.into();
        if text.len_utf16() > SEGMENT_CHARS {
            return Err(format!("Memory segment #{id} has exceeded 100 KB length limit"));
        }
        let others = self.segments.keys().filter(|other| **other != id && !self.active_segments.contains(other)).count();
        if !self.active_segments.contains(&id) && self.active_segments.len() + others >= SEGMENTS_AT_ONCE {
            return Err("Cannot save more than 10 memory segments on the same tick".into());
        }
        self.segments.insert(id, text);
        Ok(())
    }

    /// `InterShardMemory.getLocal()`: nothing while nobody has written any.
    pub fn inter_shard_memory(&self) -> Option<&JsStr> {
        let saved = self.user.map(|u| &u.inter_shard_memory);
        self.inter_shard_memory.as_ref().or(saved).filter(|text| !text.is_empty())
    }

    /// `InterShardMemory.setLocal()`, at most 100 KB.
    pub fn set_inter_shard_memory(&mut self, text: impl Into<JsStr>) -> Result<(), String> {
        let text = text.into();
        if text.utf8_byte_len() > INTER_SHARD_BYTES {
            return Err("InterShardMemory size limit exceeded (100 KB)".into());
        }
        self.inter_shard_memory = Some(text);
        Ok(())
    }

    // Console and drawings

    /// A line in the player's console, as from `console.log`.
    pub fn log(&mut self, line: impl Into<String>) {
        self.add_line(line.into(), true);
    }

    /// A line whose HTML the client shows, as from `console.logUnsafe`.
    pub fn log_html(&mut self, line: impl Into<String>) {
        self.add_line(line.into(), false);
    }

    fn add_line(&mut self, line: String, escape: bool) {
        if self.is_log_full || self.log.len() >= LOG_LINES {
            return;
        }
        self.log_chars += line.len();
        if self.log_chars > LOG_CHARS {
            self.is_log_full = true;
            self.log.push(("[the rest of this tick was cut off]".into(), true));
            return;
        }
        self.log.push((line, escape));
    }

    /// Adds to what the player's client draws in a room, in all rooms (`""`) or on the world map (`"map"`): the lines of
    /// JSON that `RoomVisual` and `Game.map.visual` make, each with `\n` at its end. At most 500 KB a room and 1000 KB
    /// for the map.
    pub fn draw(&mut self, place: &str, lines: &str) -> Result<(), String> {
        let limit = if place == "map" { MAP_DRAWING_CHARS } else { ROOM_DRAWING_CHARS };
        let size = self.drawing_chars.entry(place.to_string()).or_default();
        if *size + lines.len() > limit {
            let what = if place == "map" { "MapVisual size".into() } else { format!("RoomVisual size in room {place}") };
            return Err(format!("{what} has exceeded {} KB limit", limit / 1024));
        }
        *size += lines.len();
        if self.places.iter().any(|p| p == place) {
            self.drawings.entry(place.to_string()).or_default().push_str(lines);
        }
        Ok(())
    }

    // CPU

    /// What the player is given every tick, in milliseconds.
    pub fn cpu_limit(&self) -> f64 {
        self.user.map_or(0.0, |u| u.cpu as f64)
    }

    /// What the player has saved up, at most 10,000.
    pub fn cpu_bucket(&self) -> f64 {
        self.user.map_or(0.0, |u| u.cpu_available as f64)
    }

    /// The most this tick may take, as `Game.cpu.tickLimit` says.
    pub fn cpu_tick_limit(&self) -> f64 {
        (self.cpu_limit() + self.cpu_bucket()).min(TICK_LIMIT_MS as f64)
    }

    /// The CPU time of this tick so far in milliseconds, without the cost of the orders. Time on threads that the bot
    /// starts itself is not in it.
    pub fn cpu_time(&self) -> f64 {
        util::sys::thread_cpu_time_ns().saturating_sub(self.cpu_start) as f64 / 1e6
    }

    /// `Game.cpu.getUsed()`: the time, and 0.2 for each order. It counts all orders each time it is asked.
    pub fn cpu_used(&self) -> f64 {
        self.cpu_time() + 0.2 * self.intents.billable_count() as f64
    }

    /// `Game.cpu.halt()`: nothing comes of this tick once it returns, and the next one begins with a new bot.
    pub fn halt(&mut self) {
        self.is_halted = true;
    }
}

fn check_segment(id: u8) -> Result<(), String> {
    if id > 99 {
        return Err(format!("\"{id}\" is not a valid segment ID"));
    }
    Ok(())
}

/// One player's place: the bot, and what it still owes.
#[derive(Default)]
struct Place {
    bot: Option<Box<dyn NativeBot>>,
    kind: String,
    /// The map the bot has seen. Another one means another world.
    terrain: Option<Arc<TerrainStore>>,
    active_segments: BTreeSet<u8>,
    is_last_lost: bool,
    /// Milliseconds that were used and that the bucket could not pay.
    debt_ms: f64,
    /// From this tick on a start may take long again.
    long_start_from: u64,
}

impl Place {
    /// The bot goes, and with it everything that lives only as long as the bot does.
    fn empty(&mut self) {
        self.active_segments.clear();
        self.is_last_lost = false;
        if let Some(bot) = self.bot.take() {
            // Cleaning up is the bot's own code too. What it panics with there helps nobody.
            let _ = catch_unwind(AssertUnwindSafe(|| drop(bot)));
        }
    }
}

pub struct NativeHost {
    kinds: HashMap<String, NativeBotKind>,
    timeout: Duration,
    places: Mutex<HashMap<String, Arc<Mutex<Place>>>>,
    watch: Arc<Watch>,
}

impl NativeHost {
    /// `timeout` is the longest a tick may take on the clock, as for JavaScript bots.
    pub fn new(kinds: impl IntoIterator<Item = NativeBotKind>, timeout: Duration) -> Result<Self, String> {
        let mut by_name = HashMap::new();
        for kind in kinds {
            if kind.name.is_empty() {
                return Err("a native bot needs a name".into());
            }
            let name = kind.name.clone();
            if by_name.insert(name.clone(), kind).is_some() {
                return Err(format!("two native bots are called {name}"));
            }
        }
        note_panics();
        Ok(Self { kinds: by_name, timeout, places: Mutex::default(), watch: Arc::default() })
    }

    /// The names of the bots this server knows.
    pub fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.kinds.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }

    /// Runs one player's tick with the bot called `name`. A panic of the bot stays in here. What it drew comes back only
    /// for `places`.
    pub fn run(&self, name: &str, world: &World, job: &RunJob, places: &[String]) -> RunOutput {
        let mut out = RunOutput {
            user_id: job.user_id.clone(),
            runner_mode: format!("{NATIVE_MODE}{name}"),
            ..Default::default()
        };
        let Some(kind) = self.kinds.get(name) else {
            out.console_error = Some(format!("This server has no native bot called {name}"));
            out.is_resting = true;
            return out;
        };
        let place = self.places.lock().unwrap().entry(job.user_id.clone()).or_default().clone();
        let mut place = place.lock().unwrap();
        let place = &mut *place;
        let is_same_world = place.terrain.as_ref().is_some_and(|t| Arc::ptr_eq(t, &world.terrain));
        if !is_same_world || place.kind != name {
            place.empty();
            place.debt_ms = 0.0;
            place.long_start_from = 0;
            place.terrain = Some(world.terrain.clone());
            place.kind = name.to_string();
        }
        if place.debt_ms > 0.0 {
            // What the player is given for this tick pays for the one that took too long.
            out.cpu_used_clean_ms = place.debt_ms.min(job.cpu_limit as f64);
            out.cpu_used_raw_ms = out.cpu_used_clean_ms;
            place.debt_ms -= out.cpu_used_clean_ms;
            out.is_resting = true;
            return out;
        }

        let mut limit = tick_timeout(self.timeout, job);
        if place.bot.is_none() && job.game_time >= place.long_start_from {
            place.long_start_from = job.game_time + LONG_START_EVERY;
            limit = limit.max(FIRST_RUN);
        }
        let commands = world.users.get(&job.user_id).map_or(&[][..], |u| &u.console_commands);
        let was_lost = std::mem::take(&mut place.is_last_lost);
        let mut tick = NativeTick::new(world, &job.user_id, places, place.active_segments.clone(), was_lost);
        let started = Instant::now();
        let _watched = self.watch.begin(&job.user_id, world, name, job.game_time);
        PANIC.with(|p| *p.borrow_mut() = Some(String::new()));
        let played = catch_unwind(AssertUnwindSafe(|| {
            let bot = place.bot.get_or_insert_with(|| (kind.make)());
            bot.tick(&mut tick);
            for (command, is_hidden) in commands {
                if tick.is_halted {
                    return;
                }
                let answer = bot.command(&mut tick, command).unwrap_or_else(|e| format!("Error: {e}"));
                if !is_hidden {
                    out.console_results.push(answer.chars().take(LOG_CHARS).collect());
                }
            }
        }));
        let panic = PANIC.with(|p| p.borrow_mut().take()).unwrap_or_default();
        let cpu_ms = tick.cpu_time();
        let took_ms = started.elapsed().as_secs_f64() * 1e3;
        let is_late = took_ms > limit.as_secs_f64() * 1e3;
        // The server waited for all of a tick that took too long, so all of it is paid, and at least what a JavaScript bot
        // pays that was stopped.
        let cost = if is_late { took_ms.max(TICK_LIMIT_MS as f64) } else { cpu_ms.min(TICK_LIMIT_MS as f64) };
        (out.cpu_used_raw_ms, out.cpu_used_clean_ms) = (cpu_ms, cost);
        out.console_log = std::mem::take(&mut tick.log);
        if is_late {
            out.timed_out = true;
            place.debt_ms = (took_ms - job.cpu_limit as f64 - job.cpu_bucket.max(0) as f64).max(0.0);
        }
        // Nobody knows how far a bot came that panicked, so the next tick makes a new one from what is saved.
        if played.is_err() {
            place.empty();
            let text: String = panic.chars().take(ERROR_CHARS).collect();
            out.console_error = Some(format!("The bot panicked and starts afresh: {text}"));
            return out;
        }
        if tick.is_halted {
            place.empty();
            out.console_error = Some("CPU halted".into());
            return out;
        }
        if let Some(ids) = tick.next_segments {
            place.active_segments = ids;
        }
        if is_late {
            place.is_last_lost = true;
            let rest = match (place.debt_ms / job.cpu_limit.max(1) as f64).ceil() {
                0.0 => String::new(),
                ticks => format!(", and the bot pays for it with the next {ticks} ticks"),
            };
            out.console_error = Some(format!("{TIMED_OUT}. This tick took {took_ms:.0} ms and is lost{rest}"));
            return out;
        }
        out.intents = tick.intents;
        out.memory = tick.memory;
        out.memory_segments = tick.segments;
        out.inter_shard_memory = tick.inter_shard_memory;
        out.visuals = tick.drawings;
        out
    }

    /// Lets go of a player's bot. The next tick makes a new one from what is saved.
    pub fn restart(&self, user: &str) {
        if let Some(place) = self.places.lock().unwrap().remove(user) {
            place.lock().unwrap().empty();
        }
    }

    /// Lets go of the bots of players who are gone.
    pub fn forget_missing(&self, world: &World) {
        let mut places = self.places.lock().unwrap();
        let gone: Vec<String> = places.keys().filter(|id| !world.users.contains_key(*id)).cloned().collect();
        for place in gone.iter().filter_map(|id| places.remove(id)) {
            place.lock().unwrap().empty();
        }
    }
}

thread_local! {
    /// Where a panic of the bot on this thread is noted, while there is one.
    static PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Only the hook knows in which line of code a panic was. The log of the server gets it as well, as before.
fn note_panics() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let payload = info.payload();
            let text = payload.downcast_ref::<&str>().copied();
            let text = text.or_else(|| payload.downcast_ref::<String>().map(String::as_str)).unwrap_or("no message");
            let place = info.location().map_or(String::new(), |l| format!(", at {}:{}", l.file(), l.line()));
            PANIC.with(|p| {
                if let Some(note) = p.borrow_mut().as_mut() {
                    *note = format!("{text}{place}");
                }
            });
            before(info);
        }));
    });
}

/// Nothing can stop a Rust bot that never returns, and the game stands still for it. So at least the log says who it is.
#[derive(Default)]
struct Watch {
    running: Mutex<(u64, BTreeMap<u64, Running>)>,
    started: Once,
}

struct Running {
    who: String,
    since: Instant,
    warn_at: Duration,
}

struct Watched(Arc<Watch>, u64);

impl Watch {
    fn begin(self: &Arc<Self>, user_id: &str, world: &World, bot: &str, game_time: u64) -> Watched {
        self.started.call_once(|| {
            let watch = Arc::downgrade(self);
            let _ = std::thread::Builder::new().name("native-watch".into()).spawn(move || look_on(watch));
        });
        let player = world.users.get(user_id).map_or(user_id, |u| &u.username);
        let who = format!("the native bot {bot} of player {player}, in tick {game_time}");
        let mut running = self.running.lock().unwrap();
        running.0 += 1;
        let number = running.0;
        running.1.insert(number, Running { who, since: Instant::now(), warn_at: HANGS_AFTER });
        Watched(self.clone(), number)
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        let ended = self.0.running.lock().unwrap().1.remove(&self.1);
        if let Some(bot) = ended.filter(|bot| bot.warn_at > HANGS_AFTER) {
            eprintln!("warning: {} came back after {} s", bot.who, bot.since.elapsed().as_secs());
        }
    }
}

/// Looks once a second, until the host is gone.
fn look_on(watch: Weak<Watch>) {
    while let Some(watch) = watch.upgrade() {
        for bot in watch.running.lock().unwrap().1.values_mut() {
            let took = bot.since.elapsed();
            if took >= bot.warn_at {
                bot.warn_at = took + HANGS_ON_EVERY;
                eprintln!(
                    "warning: {} has been busy for {} s. The whole game waits for it and it cannot be stopped. If it does not \
                     come back, end the server and take this player out of runner.nativeBots",
                    bot.who,
                    took.as_secs()
                );
            }
        }
        drop(watch);
        std::thread::sleep(Duration::from_secs(1));
    }
}
