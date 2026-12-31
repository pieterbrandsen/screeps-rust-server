//! Runs each player's JavaScript in a live server.
//!
//! Every bot has a process of its own, see `bot_process`. A worker of the tick pool builds the
//! tick data, hands it over and waits, so the number of bots that run at once is still the size
//! of that pool. Players are strangers to each other and to the server: a bot that loops forever,
//! fills its memory or crashes costs only its own tick.

use crate::bot_process::{read_message, read_run_message, start_message, write_message, Parts, ANSWER_LIMIT};
use crate::v8_host::{build_runtime_data_json, read_run, BotStart, MarketText, WorldFacts};
use engine::policy::{Compat, Policy};
use engine::runner::{CodeBundle, CodeModule, RunInput, RunJob, RunOutput};
use engine::world::World;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use util::jsstr::JsStr;

/// A bot that starts compiles all its code first, which takes seconds for the largest ones.
const FIRST_RUN: Duration = Duration::from_secs(10);
/// How many ticks apart one player may have such a start.
const LONG_START_EVERY: u64 = 100;
/// How long a stopped bot may take to come to a halt before its process is ended.
const STOP_GRACE: Duration = Duration::from_millis(500);
/// Crashes further apart than this have nothing to do with each other.
const CRASH_MEMORY: u64 = 1000;
/// The most a tick may cost, as `Game.cpu.tickLimit` says.
const TICK_LIMIT_MS: i64 = 500;
const ERROR_CHARS: usize = 10_000;
/// The official limit on `InterShardMemory`.
const INTER_SHARD_BYTES: usize = 100 * 1024;

const TIMED_OUT: &str = "Script execution timed out: CPU time limit reached";

#[derive(Clone)]
pub struct JsHostConfig {
    /// The program whose first argument `bot-process` makes it call `bot_process::main`.
    pub program: PathBuf,
    pub api_bundle: Arc<str>,
    pub shard_name: String,
    /// The longest a tick may take on the clock. Generous, because a busy computer slows bots down.
    pub timeout: Duration,
    pub heap_limit_mb: usize,
    /// The young part of V8's memory in megabytes, when it is not V8's own choice.
    pub semi_space_mb: Option<usize>,
}

struct Bot {
    facts: Arc<WorldFacts>,
    process: Child,
    /// Written by a thread, because a process that stops reading would hold up the server.
    messages: SyncSender<Vec<u8>>,
    answers: Receiver<Vec<u8>>,
    first_run: bool,
    /// The market that the bot keeps from its last tick.
    market: Option<Arc<str>>,
}

impl Bot {
    /// Sends a message and waits for its answer. Nothing the process does makes this take longer.
    fn ask(&self, message: Vec<u8>, limit: Duration) -> Result<Vec<u8>, RecvTimeoutError> {
        // An honest process never speaks first.
        if self.answers.try_recv().is_ok() || self.messages.try_send(message).is_err() {
            return Err(RecvTimeoutError::Disconnected);
        }
        self.answers.recv_timeout(limit)
    }
}

impl Drop for Bot {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// One player's place: the running bot, and how it did.
#[derive(Default)]
struct Place {
    bot: Option<Bot>,
    code_timestamp: u64,
    crashes: u32,
    last_crash: u64,
    /// The bot stays off until this tick.
    rests_until: u64,
    /// From this tick on a start may take long again, however often the code is replaced.
    long_start_from: u64,
}

impl Place {
    /// New code may start at once, but not to get around the rest after repeated crashes.
    fn replace_code(&mut self, timestamp: u64) {
        self.bot = None;
        self.code_timestamp = timestamp;
        if self.crashes < 2 {
            self.rests_until = 0;
        }
    }

    /// Lets go of a crashed bot. Starting it takes far more time than a tick, so a bot that keeps
    /// crashing waits longer each time: 10 ticks, 20, 40, up to 1,280.
    fn crashed(&mut self, game_time: u64) {
        self.bot = None;
        if game_time > self.last_crash + CRASH_MEMORY {
            self.crashes = 0;
        }
        self.rests_until = game_time + (10 << self.crashes.min(7));
        self.last_crash = game_time;
        self.crashes += 1;
    }
}

type Slot = Arc<Mutex<Place>>;

pub struct JsHost {
    config: JsHostConfig,
    facts: Mutex<Option<Arc<WorldFacts>>>,
    market: Mutex<MarketText>,
    bots: Mutex<HashMap<String, Slot>>,
}

impl JsHost {
    pub fn new(config: JsHostConfig) -> Self {
        Self { config, facts: Mutex::new(None), market: Mutex::default(), bots: Mutex::new(HashMap::new()) }
    }

    /// Starts and ends an empty bot, so that a server that can run no bot at all says so before it plays.
    pub fn check(&self) -> Result<(), String> {
        let world = World::new(Policy::new(1, Compat::Private));
        let modules = HashMap::from([("main".to_string(), CodeModule::from(""))]);
        let job = RunJob {
            user_id: String::new(),
            game_time: 0,
            cpu_limit: 0,
            cpu_bucket: 0,
            runner_mode: String::new(),
            code: Arc::new(CodeBundle { branch: String::new(), timestamp: 0, modules: modules.into() }),
            input: RunInput { memory: JsStr::from_utf8("{}"), segments: HashMap::new(), inter_shard_memory: JsStr::from_utf8("") },
        };
        self.start(&job, Arc::new(WorldFacts::of(&world))).map(drop)
    }

    /// Runs one player's tick. Whatever the bot does, this returns. What it drew comes back only for `places`.
    pub fn run(&self, world: &World, job: &RunJob, places: &[String]) -> RunOutput {
        let mut out = RunOutput {
            user_id: job.user_id.clone(),
            runner_mode: job.runner_mode.clone(),
            ..Default::default()
        };
        let slot = self.bots.lock().unwrap().entry(job.user_id.clone()).or_default().clone();
        let mut place = slot.lock().unwrap();
        let place = &mut *place;
        let facts = self.facts_of(world);
        let other_world = place.bot.as_ref().is_some_and(|b| !Arc::ptr_eq(&b.facts, &facts));
        if other_world || place.code_timestamp != job.code.timestamp {
            place.replace_code(job.code.timestamp);
        }
        if job.game_time < place.rests_until {
            out.is_resting = true;
            return out;
        }
        let bot = match &mut place.bot {
            Some(bot) => bot,
            empty => match self.start(job, facts) {
                Ok(bot) => empty.insert(bot),
                Err(e) => {
                    out.console_error = Some(e);
                    out.is_resting = true;
                    place.crashed(job.game_time);
                    return out;
                }
            },
        };

        let mut limit = self.tick_timeout(job);
        let mut hurried = std::mem::take(&mut bot.first_run);
        if hurried && job.game_time >= place.long_start_from {
            place.long_start_from = job.game_time + LONG_START_EVERY;
            limit = FIRST_RUN;
            hurried = false;
        }
        let market = self.market.lock().unwrap().of(world);
        let has_market = bot.market.take().is_some_and(|m| Arc::ptr_eq(&m, &market));
        let data = build_runtime_data_json(world, &job.user_id, if has_market { "" } else { &market });
        let mut message = Parts::default();
        message.number(limit.as_millis() as u64).bytes(data.as_bytes()).number(places.len() as u64);
        for place in places {
            message.bytes(place.as_bytes());
        }
        let run = bot.ask(message.0, limit + STOP_GRACE).and_then(|a| read_run_message(&a).ok_or(RecvTimeoutError::Disconnected));
        match run {
            Ok(run) if run.out_of_memory => {
                place.crashed(job.game_time);
                let limit = self.config.heap_limit_mb;
                out.console_error = Some(format!("Script used more than {limit} MB of memory and was restarted"));
                out.timed_out = true;
            }
            Ok(run) if run.terminated => {
                out.console_error = Some(TIMED_OUT.into());
                out.timed_out = true;
            }
            Ok(mut run) => {
                // After a run that failed nobody knows how far the bot came with what it was sent.
                bot.market = run.error.is_none().then_some(market);
                let drawings = std::mem::take(&mut run.drawings);
                let (intents, stats) = read_run(run);
                if stats.halted {
                    // The game drops everything of such a tick, and the next one starts the bot afresh.
                    place.bot = None;
                    out.console_error = Some("CPU halted".into());
                    return out;
                }
                out.console_results = stats.results;
                out.console_error = stats.error.map(|e| e.chars().take(ERROR_CHARS).collect());
                out.intents = intents;
                out.memory = stats.memory;
                out.memory_segments = stats.segments.into_iter().collect();
                let shared = stats.inter_shard_memory.filter(|s| s.len() <= INTER_SHARD_BYTES);
                out.inter_shard_memory = shared.as_deref().map(JsStr::from_utf8);
                out.console_log = stats.logs;
                out.visuals = drawings.into_iter().collect();
                out.cpu_used_clean_ms = (stats.ns_billed / 1e6).min(TICK_LIMIT_MS as f64);
            }
            Err(RecvTimeoutError::Timeout) if hurried => {
                // Large code needs the long start, and that is no crash.
                place.bot = None;
                place.rests_until = place.long_start_from;
                let wait = place.long_start_from - job.game_time;
                out.console_error = Some(format!("The code takes long to start; the next try is in {wait} ticks"));
                out.timed_out = true;
            }
            Err(RecvTimeoutError::Timeout) => {
                place.crashed(job.game_time);
                out.console_error = Some(TIMED_OUT.into());
                out.timed_out = true;
            }
            Err(RecvTimeoutError::Disconnected) => {
                place.crashed(job.game_time);
                out.console_error = Some("The script used too much memory or crashed, and was restarted".into());
                out.timed_out = true;
            }
        }
        if out.timed_out {
            out.cpu_used_clean_ms = TICK_LIMIT_MS as f64;
        }
        out.cpu_used_raw_ms = out.cpu_used_clean_ms;
        out
    }

    /// Stops the bots of players who are gone.
    pub fn forget_missing(&self, world: &World) {
        self.bots.lock().unwrap().retain(|id, _| world.users.contains_key(id));
    }

    /// Ends a player's bot, which starts afresh in the next tick.
    pub fn restart(&self, user: &str) {
        if let Some(slot) = self.bots.lock().unwrap().remove(user) {
            slot.lock().unwrap().bot = None;
        }
    }

    /// A player with an empty CPU bucket gets less time, so an endless loop soon costs little.
    fn tick_timeout(&self, job: &RunJob) -> Duration {
        let allowed_ms = (job.cpu_limit as i64 + job.cpu_bucket).clamp(20, TICK_LIMIT_MS);
        self.config.timeout.mul_f64(allowed_ms as f64 / TICK_LIMIT_MS as f64)
    }

    fn facts_of(&self, world: &World) -> Arc<WorldFacts> {
        let mut known = self.facts.lock().unwrap();
        if let Some(facts) = known.as_ref().filter(|f| f.fits(world)) {
            return facts.clone();
        }
        let facts = Arc::new(WorldFacts::of(world));
        *known = Some(facts.clone());
        facts
    }

    fn start(&self, job: &RunJob, facts: Arc<WorldFacts>) -> Result<Bot, String> {
        let failed = |e: std::io::Error| format!("The script could not be started: {e}");
        let start = BotStart {
            code: &job.code.modules,
            shard_name: &self.config.shard_name,
            memory: &job.input.memory,
            segments: &job.input.segments,
            inter_shard_memory: &job.input.inter_shard_memory,
            heap_limit_bytes: self.config.heap_limit_mb * 1024 * 1024,
        };
        // Nothing of the server's own surroundings goes along, only V8's settings.
        let chosen = self.config.semi_space_mb.map(|mb| crate::v8_host::flags_with_semi_space(mb).into());
        let v8_flags = std::env::var_os("KREBS_V8_FLAGS").or(chosen).map(|flags| ("KREBS_V8_FLAGS", flags));
        let mut process = Command::new(&self.config.program)
            .arg("bot-process")
            .env_clear()
            .envs(v8_flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(failed)?;
        let mut input = process.stdin.take().expect("piped");
        let mut output = process.stdout.take().expect("piped");
        let (messages, message_rx) = sync_channel::<Vec<u8>>(1);
        let (answer_tx, answers) = sync_channel(1);
        // From here on every way out ends the process.
        let bot = Bot { facts, process, messages, answers, first_run: true, market: None };
        std::thread::Builder::new()
            .name("bot-answers".into())
            .spawn(move || {
                while let Ok(answer) = read_message(&mut output, ANSWER_LIMIT) {
                    if answer_tx.send(answer).is_err() {
                        return;
                    }
                }
            })
            .map_err(failed)?;
        std::thread::Builder::new()
            .name("bot-messages".into())
            .spawn(move || while message_rx.recv().is_ok_and(|m| write_message(&mut input, &m).is_ok()) {})
            .map_err(failed)?;
        let message = start_message(&self.config.api_bundle, &bot.facts, &start, job.runner_mode == "fast_js");
        match bot.ask(message, FIRST_RUN) {
            Ok(error) if error.is_empty() => Ok(bot),
            Ok(error) => Err(String::from_utf8_lossy(&error).into_owned()),
            Err(e) => Err(format!("The script could not be started: {e}")),
        }
    }
}
