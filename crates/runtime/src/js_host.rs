//! Runs each player's JavaScript in a live server.
//!
//! Every bot has a thread of its own, because V8 ties an isolate to the stack it was made on. A
//! worker of the tick pool builds the tick data, hands it over and waits, so the number of bots
//! that run at once is still the size of that pool. Players are strangers to each other and to
//! the server: a bot that loops forever, fills its heap or crashes costs only its own tick.

use crate::v8_host::{build_runtime_data_json, init_v8, BotStart, StopHandle, V8BotRunner, V8TickStats, WorldFacts};
use engine::intents::UserIntents;
use engine::runner::{CodeModules, RunJob, RunOutput};
use engine::world::World;
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use util::jsstr::JsStr;

/// A bot that starts compiles all its code first, which takes seconds for the largest ones.
const FIRST_RUN: Duration = Duration::from_secs(10);
/// How many ticks apart one player may have such a start.
const LONG_START_EVERY: u64 = 100;
/// How long a stopped bot may take to come to a halt before the tick goes on without it.
const STOP_GRACE: Duration = Duration::from_secs(1);
/// The most a tick may cost, as `Game.cpu.tickLimit` says.
const TICK_LIMIT_MS: i64 = 500;
const ERROR_CHARS: usize = 10_000;
/// The official limit on `InterShardMemory`.
const INTER_SHARD_BYTES: usize = 100 * 1024;

#[derive(Clone)]
pub struct JsHostConfig {
    pub api_bundle: Arc<str>,
    pub shard_name: String,
    /// The longest a tick may take on the clock. Generous, because a busy computer slows bots down.
    pub timeout: Duration,
    pub heap_limit_mb: usize,
}

type Reply = (UserIntents, V8TickStats);

struct Bot {
    facts: Arc<WorldFacts>,
    ticks: Sender<String>,
    replies: Receiver<Reply>,
    stop: StopHandle,
    first_run: bool,
    /// It did not halt when told to; its late reply still has to be thrown away.
    stuck: bool,
}

struct StartOrder {
    config: JsHostConfig,
    facts: Arc<WorldFacts>,
    code: CodeModules,
    memory: JsStr,
    segments: HashMap<u8, JsStr>,
    inter_shard_memory: JsStr,
    fast_js: bool,
}

/// One player's place: the running bot, and how it did.
#[derive(Default)]
struct Place {
    bot: Option<Bot>,
    code_timestamp: u64,
    crashes: u32,
    /// The bot stays off until this tick.
    rests_until: u64,
    /// From this tick on a start may take long again, however often the code is replaced.
    long_start_from: u64,
}

impl Place {
    fn replace_code(&mut self, timestamp: u64) {
        *self = Place { code_timestamp: timestamp, long_start_from: self.long_start_from, ..Default::default() };
    }

    /// Lets go of a crashed bot. Starting it takes far more time than a tick, so a bot that keeps
    /// crashing waits longer each time: 10 ticks, 20, 40, up to 1,280.
    fn crashed(&mut self, game_time: u64) {
        self.bot = None;
        self.rests_until = game_time + (10 << self.crashes.min(7));
        self.crashes += 1;
    }
}

type Slot = Arc<Mutex<Place>>;

pub struct JsHost {
    config: JsHostConfig,
    facts: Mutex<Option<Arc<WorldFacts>>>,
    bots: Mutex<HashMap<String, Slot>>,
}

impl JsHost {
    /// Call this on the main thread, see `init_v8`.
    pub fn new(config: JsHostConfig) -> Self {
        init_v8(util::sys::physical_cores().clamp(1, 4) as u32);
        Self { config, facts: Mutex::new(None), bots: Mutex::new(HashMap::new()) }
    }

    /// Runs one player's tick. Whatever the bot does, this returns.
    pub fn run(&self, world: &World, job: &RunJob) -> RunOutput {
        let mut out = RunOutput {
            user_id: job.user_id.clone(),
            runner_mode: job.runner_mode.clone(),
            ..Default::default()
        };
        let slot = self.bots.lock().unwrap().entry(job.user_id.clone()).or_default().clone();
        let mut place = slot.lock().unwrap();
        let place = &mut *place;
        let facts = self.facts_of(world);
        // First of all, because new code may not start while the old still uses a processor.
        if let Some(bot) = place.bot.as_mut().filter(|b| b.stuck) {
            match bot.replies.try_recv() {
                Ok(_) => bot.stuck = false,
                Err(TryRecvError::Disconnected) => place.crashed(job.game_time),
                Err(TryRecvError::Empty) => {
                    out.timed_out = true;
                    out.cpu_used_clean_ms = TICK_LIMIT_MS as f64;
                    out.console_error = Some("The script is still busy with an earlier tick".into());
                    return out;
                }
            }
        }
        let other_world = place.bot.as_ref().is_some_and(|b| !Arc::ptr_eq(&b.facts, &facts));
        if other_world || place.code_timestamp != job.code.timestamp {
            place.replace_code(job.code.timestamp);
        }
        if job.game_time < place.rests_until {
            return out;
        }
        let bot = match &mut place.bot {
            Some(bot) => bot,
            empty => match self.start(job, facts) {
                Ok(bot) => empty.insert(bot),
                Err(e) => {
                    out.console_error = Some(e);
                    place.crashed(job.game_time);
                    return out;
                }
            },
        };
        let mut limit = self.tick_timeout(job);
        if std::mem::take(&mut bot.first_run) && job.game_time >= place.long_start_from {
            place.long_start_from = job.game_time + LONG_START_EVERY;
            limit = FIRST_RUN;
        }
        let sent = bot.ticks.send(build_runtime_data_json(world, &job.user_id)).is_ok();
        let mut late = false;
        let mut reply = if sent { bot.replies.recv_timeout(limit) } else { Err(RecvTimeoutError::Disconnected) };
        if matches!(reply, Err(RecvTimeoutError::Timeout)) {
            late = true;
            bot.stop.stop();
            reply = bot.replies.recv_timeout(STOP_GRACE);
        }
        match reply {
            Ok((intents, stats)) => {
                if stats.out_of_memory {
                    late = true;
                    place.crashed(job.game_time);
                    out.console_error = Some(format!(
                        "Script used more than {} MB of memory and was restarted",
                        self.config.heap_limit_mb
                    ));
                } else if late || stats.terminated {
                    late = true;
                    out.console_error = Some("Script execution timed out: CPU time limit reached".into());
                } else {
                    out.console_error = stats.error.map(|e| e.chars().take(ERROR_CHARS).collect());
                    out.intents = intents;
                    out.memory = stats.memory;
                    out.memory_segments = stats.segments.into_iter().collect();
                    let shared = stats.inter_shard_memory.filter(|s| s.len() <= INTER_SHARD_BYTES);
                    out.inter_shard_memory = shared.as_deref().map(JsStr::from_utf8);
                }
                out.console_log = stats.logs;
                out.cpu_used_clean_ms = (stats.ns_billed / 1e6).min(TICK_LIMIT_MS as f64);
            }
            Err(RecvTimeoutError::Timeout) => {
                bot.stuck = true;
                out.console_error = Some("Script execution timed out: CPU time limit reached".into());
            }
            Err(RecvTimeoutError::Disconnected) => {
                place.crashed(job.game_time);
                out.console_error = Some("The script crashed and was restarted".into());
            }
        }
        if late {
            out.timed_out = true;
            out.cpu_used_clean_ms = TICK_LIMIT_MS as f64;
        }
        out.cpu_used_raw_ms = out.cpu_used_clean_ms;
        out
    }

    /// Stops the bots of players who are gone.
    pub fn forget_missing(&self, world: &World) {
        self.bots.lock().unwrap().retain(|id, _| world.users.contains_key(id));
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
        let order = StartOrder {
            config: self.config.clone(),
            facts: facts.clone(),
            code: job.code.modules.clone(),
            memory: job.input.memory.clone(),
            segments: job.input.segments.clone(),
            inter_shard_memory: job.input.inter_shard_memory.clone(),
            fast_js: job.runner_mode == "fast_js",
        };
        let (ticks, tick_rx) = channel::<String>();
        let (reply_tx, replies) = channel::<Reply>();
        let (ready_tx, ready) = channel();
        std::thread::Builder::new()
            .name(format!("bot-{}", job.user_id))
            .stack_size(8 * 1024 * 1024)
            .spawn(move || run_bot(order, ready_tx, tick_rx, reply_tx))
            .map_err(|e| format!("The script could not be started: {e}"))?;
        let stop = ready.recv().map_err(|_| "The script could not be started".to_string())??;
        Ok(Bot {
            facts,
            ticks,
            replies,
            stop,
            first_run: true,
            stuck: false,
        })
    }
}

/// The life of one bot's thread. It ends when the host lets go of the bot.
fn run_bot(
    order: StartOrder,
    ready: Sender<Result<StopHandle, String>>,
    ticks: Receiver<String>,
    replies: Sender<Reply>,
) {
    let start = BotStart {
        code: &order.code,
        shard_name: &order.config.shard_name,
        memory: &order.memory,
        segments: &order.segments,
        inter_shard_memory: &order.inter_shard_memory,
        heap_limit_bytes: order.config.heap_limit_mb * 1024 * 1024,
    };
    let mut runner = match V8BotRunner::start(&order.config.api_bundle, &order.facts, &start) {
        Ok(r) => r,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    runner.set_fast_js(order.fast_js);
    drop(order);
    if ready.send(Ok(runner.stop_handle())).is_err() {
        return;
    }
    while let Ok(data) = ticks.recv() {
        let reply = runner.run_json(&data);
        let done = reply.1.out_of_memory;
        if replies.send(reply).is_err() || done {
            return;
        }
    }
}
