//! The server as a library: `run` is the whole `krebs` program (`serve`, `new`, `import`, `export`, `user`, `bench`).
//! A program with bots in Rust calls it with a list of those, see `examples/native-bot`.

pub use {engine, pathfinder, runtime, util};

mod cli_server;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use backend::broadcaster::{Broadcaster, Subscriber, TickReport};
use backend::http::{read_request, HttpRequest, HttpResponse};
use backend::sockjs;
use backend::ws::{self, WsFrame};
use engine::atom;
use engine::doc::{Doc, Val};
#[cfg(feature = "v8-runtime")]
use engine::doc::Obj;
use engine::mapgen::{generate_world, MapGenOptions};
use engine::persist::Checkpoint;
use engine::policy::Policy;
use engine::tick::{spawn_snapshot_drop_thread, TickEngine};
use engine::world::{RoomSnapshot, World};
#[cfg(feature = "v8-runtime")]
use engine::world::UserState;
use modlist::builtins::{HistoryConfig, HistoryStore};
use runtime::native_host::NativeHost;
use runtime::{native_starter, NativeBotKind};
use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

mod bots;
mod channels;
mod client_api;
mod history_api;
mod lane_rules;
mod leaderboard;
mod launcher_api;
mod player_api;
mod shared;
mod sign_in_key;
mod tools_api;

use shared::Shared;

pub(crate) struct AppState {
    pub world: World,
    pub secret: Vec<u8>,
    pub broadcaster: Broadcaster,
    pub next_sub_id: u64,
    pub shards: Vec<String>,
    pub client: tools_api::ClientFiles,
    pub world_original: Option<String>,
    pub data_dir: Option<PathBuf>,
    pub pending_cmds: Vec<engine::world::Command>,
    pub tick_rate_ms: u64,
    pub paused: bool,
    /// Ticks still to run while the game is paused.
    pub run_ticks: u64,
    pub history_chunk_size: u64,
    pub rules: lane_rules::LaneRules,
    pub history: Arc<HistoryStore>,
    /// How long the last ticks took from one to the next, in milliseconds, the newest first.
    pub tick_times: std::collections::VecDeque<u64>,
    /// When the channels that cost much to fill were last filled.
    pub channels_sent: Option<Instant>,
}

#[derive(Clone, Debug)]
struct KrebsConfig {
    http_host: String,
    http_port: u16,
    cli_cfg: backend::cli::CliConfig,
    data_dir: Option<String>,
    /// Seconds between two saves of the world, 0 to save only when asked and at the end.
    save_seconds: u64,
    world_original: Option<String>,
    history_chunk_size: u64,
    history_keep_ticks: u64,
    disabled_cronjobs: Vec<String>,
    tick_rate_ms: u64,
    runner_threads: usize,
    bots: bots::BotsConfig,
    shard_name: Option<String>,
    client: tools_api::ClientFiles,
    rules: lane_rules::LaneRules,
}

impl Default for KrebsConfig {
    fn default() -> Self {
        Self {
            http_host: "127.0.0.1".into(),
            http_port: 21025,
            cli_cfg: backend::cli::CliConfig::default(),
            data_dir: None,
            save_seconds: 60,
            world_original: None,
            history_chunk_size: 20,
            history_keep_ticks: 100_000,
            disabled_cronjobs: Vec::new(),
            tick_rate_ms: 100,
            runner_threads: util::sys::physical_cores(),
            bots: bots::BotsConfig::default(),
            shard_name: None,
            client: Default::default(),
            rules: Default::default(),
        }
    }
}

fn load_krebs_config(path: &std::path::Path) -> Result<KrebsConfig, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("read config {}: {e}", path.display()))?;
    let root = util::json::parse(&raw)
        .map_err(|e| format!("parse config {}: {e}", path.display()))?;
    let mut cfg = KrebsConfig::default();

    if let Some(http) = root.get("http") {
        if let Some(h) = http.get("host").and_then(|v| v.as_str()) {
            cfg.http_host = h.to_string();
        }
        if let Some(p) = http.get("port").and_then(|v| v.as_f64()) {
            cfg.http_port = p as u16;
        }
    }
    if let Some(cli) = root.get("cli") {
        if let Some(p) = cli.get("port").and_then(|v| v.as_f64()) {
            cfg.cli_cfg.port = p as u16;
        }
        if let Some(c) = cli.get("container").and_then(|v| v.as_bool()) {
            cfg.cli_cfg.container = c;
        }
        if let Some(h) = cli.get("http").and_then(|v| v.as_bool()) {
            cfg.cli_cfg.http_enabled = h;
        }
    }
    if let Some(d) = root.get("data").and_then(|v| v.as_str()) {
        cfg.data_dir = Some(d.to_string());
    }
    if let Some(orig) = root
        .get("world")
        .and_then(|w| w.get("original"))
        .and_then(|v| v.as_str())
    {
        cfg.world_original = Some(orig.to_string());
    }
    if let Some(constants) = root.get("constants") {
        engine::constants::set_rules(constants)?;
    }
    if let Some(eng) = root.get("engine") {
        if let Some(cs) = eng.get("historyChunkSize").and_then(|v| v.as_f64()) {
            if cs >= 1.0 {
                cfg.history_chunk_size = cs as u64;
            }
        }
        if let Some(tr) = eng.get("tickRateMs").and_then(|v| v.as_f64()) {
            if tr >= 0.0 {
                cfg.tick_rate_ms = tr as u64;
            }
        }
        if let Some(s) = eng.get("saveSeconds").and_then(|v| v.as_f64()) {
            if s >= 0.0 {
                cfg.save_seconds = s as u64;
            }
        }
        if let Some(arr) = eng.get("disabledCronjobs").and_then(|v| v.as_arr()) {
            cfg.disabled_cronjobs = arr
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
        }
    }
    if let Some(threads) = root
        .get("runner")
        .and_then(|r| r.get("threads"))
        .and_then(|v| v.as_f64())
    {
        if threads >= 1.0 {
            cfg.runner_threads = threads as usize;
        }
    }

    if let Some(runner) = root.get("runner") {
        if let Some(path) = runner.get("apiBundle").and_then(|v| v.as_str()) {
            cfg.bots.api_bundle = path.to_string();
        }
        if let Some(ms) = runner.get("timeoutMs").and_then(|v| v.as_f64()) {
            cfg.bots.timeout_ms = ms.max(100.0) as u64;
        }
        if let Some(mb) = runner.get("semiSpaceMb").and_then(|v| v.as_f64()) {
            cfg.bots.semi_space_mb = Some(mb.max(1.0) as usize);
        }
        if let Some(mb) = runner.get("heapMb").and_then(|v| v.as_f64()) {
            cfg.bots.heap_mb = mb.max(64.0) as usize;
        }
        if let Some(players) = runner.get("nativeBots") {
            let players = players.as_obj().ok_or("runner.nativeBots: expected a bot for each player, as in {\"alice\": \"starter\"}")?;
            for (player, bot) in players {
                let bot = bot.as_str().ok_or_else(|| format!("runner.nativeBots.{player}: expected the name of a bot"))?;
                cfg.bots.native.insert(player.clone(), bot.to_string());
            }
        }
    }

    // Load companion `<data>/ucs.json` when present (shard name, history retention, clientDir).
    if let Some(data_dir) = &cfg.data_dir {
        let ucs_path = std::path::Path::new(data_dir).join("ucs.json");
        if let Ok(ucs_raw) = std::fs::read_to_string(&ucs_path) {
            if let Ok(ucs) = util::json::parse(&ucs_raw) {
                if let Some(sn) = ucs.get("shardName").and_then(|v| v.as_str()) {
                    cfg.shard_name = Some(sn.to_string());
                }
                if let Some(cd) = ucs.get("clientDir").and_then(|v| v.as_str()) {
                    cfg.client.dir = Some(cd.into());
                }
                cfg.client.policy = ucs.get("clientPolicy").and_then(|v| v.as_str()).map(String::from);
                cfg.rules = lane_rules::LaneRules::read(&ucs);
                cfg.rules.any_number_of_rooms |=
                    std::path::Path::new(data_dir).join("continuous-room-capture.enabled").exists();
                if let Some(hist) = ucs.get("history") {
                    if let Some(cs) = hist.get("chunkSize").and_then(|v| v.as_f64()) {
                        if cs >= 1.0 {
                            cfg.history_chunk_size = cs as u64;
                        }
                    }
                    if let Some(kt) = hist.get("keepTicks").and_then(|v| v.as_f64()) {
                        if kt >= 1.0 {
                            cfg.history_keep_ticks = kt as u64;
                        }
                    }
                }
            }
        }
    }
    Ok(cfg)
}

/// The whole server program, which reads its arguments and settings as `krebs` does. `bots` are the Rust bots that
/// `runner.nativeBots` in the settings can give to a player, by their names. Call it first thing in `main`: the program
/// starts itself again for each JavaScript bot.
pub fn run(bots: impl IntoIterator<Item = NativeBotKind>) {
    // One player's bot, started by `serve`. It ends when the server closes its pipe.
    #[cfg(feature = "v8-runtime")]
    if std::env::args().nth(1).as_deref() == Some("bot-process") {
        return runtime::bot_process::main();
    }
    util::sys::install_signal_handlers();
    let mut reg = modlist::Registry::new();
    reg.add(Box::new(modlist::builtins::DevtoolsMod));
    let _ = reg.resolve_order();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("new") => cmd_new(&args[1..]),
        Some("serve") => cmd_serve(&args[1..], bots.into_iter().collect()),
        Some("import") | Some("export") => {
            println!("krebs import/export: use Phase 3 loki codec");
        }
        Some("user") => {
            println!("krebs user: use --user option or POST /api/register/submit");
        }
        Some("bench") => {
            cmd_bench(&args[1..]);
        }
        _ => {
            eprintln!("usage: krebs <serve|new|import|export|user|bench> [options]");
            std::process::exit(2);
        }
    }
}

fn parse_dims(s: &str) -> (u32, u32) {
    if let Some((a, b)) = s.split_once('x').or_else(|| s.split_once('X')) {
        (a.parse().unwrap_or(2), b.parse().unwrap_or(2))
    } else {
        (2, 2)
    }
}

fn arg_val<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let mut i = 0;
    while i + 1 < args.len() {
        if args[i] == flag {
            return Some(args[i + 1].as_str());
        }
        i += 1;
    }
    None
}

/// `--world 4x4` is counted in rooms. `--sectors 3x3` makes whole sectors as the official game does, and `--out` keeps
/// the world as an official `db.json`, which `world.original` takes.
fn cmd_new(args: &[String]) {
    let (w, h) = arg_val(args, "--world").map(parse_dims).unwrap_or((2, 2));
    let seed: u64 = arg_val(args, "--seed").and_then(|s| s.parse().ok()).unwrap_or(1);
    let mut world = World::new(Policy::new(seed, engine::policy::Compat::Private));
    let threads = util::sys::physical_cores();
    let made = if let Some(sectors) = arg_val(args, "--sectors") {
        sectors
            .split_once('x')
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .ok_or_else(|| format!("--sectors {sectors}: expected a size such as 3x3"))
            .and_then(|(w, h)| engine::sectors::generate_sectors(&mut world, w, h, seed, threads))
            .map(|()| println!("generated {sectors} sectors (seed={seed}, rooms={})", world.meta.len()))
    } else {
        let options = MapGenOptions { width: w, height: h, seed, portals: false, threads };
        generate_world(&mut world, &options).map(|rooms| {
            println!("generated {w}x{h} world (seed={seed}, rooms={}): {}", rooms.len(), rooms.join(", "))
        })
    };
    let written = made.and_then(|()| match arg_val(args, "--out") {
        Some(out) => engine::loki::export_db_json(&world, std::path::Path::new(out)),
        None => Ok(()),
    });
    if let Err(e) = written {
        eprintln!("error: {e}");
        std::process::exit(2);
    }
}

fn parse_shards(s: Option<&str>) -> Vec<String> {
    match s {
        Some(raw) => {
            let list: Vec<String> = raw
                .split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect();
            if list.is_empty() {
                vec!["shard0".to_string()]
            } else {
                list
            }
        }
        None => vec!["shard0".to_string()],
    }
}

/// The world to start with: the one in `original`, or a generated one.
fn new_world(original: Option<&str>, (width, height): (u32, u32), seed: u64, threads: usize) -> (World, String) {
    if let Some(original) = original.filter(|path| std::path::Path::new(path).exists()) {
        match engine::loki::import_db_json(std::path::Path::new(original)) {
            Ok(world) => return (world, format!("imported {original}")),
            Err(e) => {
                eprintln!("warning: failed to import {original}: {e}; generating {width}x{height} world")
            }
        }
    }
    let mut world = World::new(Policy::new(seed, engine::policy::Compat::Private));
    let options = MapGenOptions { width, height, seed, portals: false, threads };
    let rooms = generate_world(&mut world, &options).expect("mapgen failed");
    (world, format!("generated {width}x{height} ({} rooms)", rooms.len()))
}

/// Saves the world while the game goes on.
struct Saver {
    dir: PathBuf,
    every: Duration,
    last: Instant,
    is_asked: bool,
    writing: Option<thread::JoinHandle<()>>,
}

impl Saver {
    /// Starts a save when one is due and the last one is done.
    fn save_when_due(&mut self, world: &mut World) {
        let is_due = !self.every.is_zero() && self.last.elapsed() >= self.every;
        if !(self.is_asked || is_due) || self.writing.as_ref().is_some_and(|w| !w.is_finished()) {
            return;
        }
        (self.is_asked, self.last) = (false, Instant::now());
        let (dir, checkpoint) = (self.dir.clone(), Checkpoint::of(world));
        self.writing = Some(thread::spawn(move || {
            if let Err(e) = checkpoint.save(&dir) {
                eprintln!("error: tick {} is not saved in {}: {e}", checkpoint.game_time(), dir.display());
            }
        }));
    }

    fn save_at_the_end(self, world: &mut World) {
        if let Some(writing) = self.writing {
            let _ = writing.join();
        }
        match Checkpoint::of(world).save(&self.dir) {
            Ok(()) => println!("saved tick {} in {}", world.game_time(), self.dir.display()),
            Err(e) => eprintln!("error: tick {} is not saved in {}: {e}", world.game_time(), self.dir.display()),
        }
    }
}

fn cmd_serve(args: &[String], native: Vec<NativeBotKind>) {
    // V8 guards its code pages with a protection key that only the initializing thread and its
    // descendants hold. Left to the first console request's own thread, every other request's
    // thread faults, so it is started here, above them all.
    #[cfg(feature = "v8-runtime")]
    runtime::v8_host::init_v8(1);
    let config_path = arg_val(args, "--config");
    let cfg = if let Some(cp) = config_path {
        load_krebs_config(std::path::Path::new(cp)).unwrap_or_else(|e| {
            eprintln!("error: {e}");
            std::process::exit(2);
        })
    } else {
        KrebsConfig::default()
    };

    let port: u16 = arg_val(args, "--port")
        .and_then(|s| s.parse().ok())
        .unwrap_or(cfg.http_port);
    let http_host = cfg.http_host.clone();
    let (w, h) = arg_val(args, "--world").map(parse_dims).unwrap_or((2, 2));
    let seed: u64 = arg_val(args, "--seed").and_then(|s| s.parse().ok()).unwrap_or(1);
    let max_ticks: Option<u64> = arg_val(args, "--ticks").and_then(|s| s.parse().ok());
    let shards = if arg_val(args, "--shards").is_some() {
        parse_shards(arg_val(args, "--shards"))
    } else if let Some(sn) = &cfg.shard_name {
        vec![sn.clone()]
    } else {
        vec!["shard0".to_string()]
    };

    let data_dir = arg_val(args, "--data").map(String::from).or(cfg.data_dir.clone()).map(PathBuf::from);
    let saved = data_dir.as_deref().filter(|dir| engine::persist::has_checkpoint(dir));
    let is_saved = saved.is_some();
    let (mut world, world_source) = if let Some(dir) = saved {
        // A new world would soon be saved over the one that cannot be read, so rather stop.
        let world = engine::persist::load_checkpoint(dir).unwrap_or_else(|e| {
            eprintln!("error: the world saved in {} cannot be read: {e}", dir.display());
            std::process::exit(2);
        });
        let source = format!("saved world of tick {}", world.game_time());
        (world, source)
    } else {
        new_world(cfg.world_original.as_deref(), (w, h), seed, cfg.runner_threads)
    };
    world.policy.disabled_cronjobs = cfg.disabled_cronjobs.clone();
    lane_rules::at_start(&cfg.rules, &mut world, !is_saved);
    let kept = |key: &str| world.custom_data.get(key).map(|v| v.as_str().map_or_else(|| v.as_f64().unwrap_or(0.0), |s| s.parse().unwrap_or(0.0)));
    // A pause and a pace set on the console outlive a restart.
    let paused = kept("env:mainLoopPaused").is_some_and(|p| p != 0.0);
    let tick_rate_ms = arg_val(args, "--tick-rate")
        .and_then(|s| s.parse().ok())
        .or(kept("env:tickRate").map(|ms| ms as u64))
        .unwrap_or(cfg.tick_rate_ms);

    let history_config = HistoryConfig { chunk_size: cfg.history_chunk_size, keep_ticks: cfg.history_keep_ticks };
    let history_store = Arc::new(match &data_dir {
        Some(dir) => HistoryStore::in_dir(history_config, dir.join("room-history")),
        None => HistoryStore::new(history_config),
    });
    if !is_saved {
        history_store.clear();
    }

    let bots = bots::Bots::new(&cfg.bots, &shards[0], native).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(2);
    });

    let secret = sign_in_key::of(data_dir.as_deref(), is_saved).unwrap_or_else(|e| {
        eprintln!("error: no key for the players' sign-ins: {e}");
        std::process::exit(2);
    });

    let cli_cfg = cfg.cli_cfg.clone();
    let start_cli_tcp = config_path.is_some();
    let mut broadcaster = Broadcaster::new();
    if cfg.rules.any_number_of_rooms {
        broadcaster.set_user_room_limit(usize::MAX);
    }
    let state = Arc::new(Shared::new(AppState {
        world,
        secret,
        broadcaster,
        next_sub_id: 1,
        shards,
        client: cfg.client.clone(),
        world_original: cfg.world_original.clone(),
        data_dir: data_dir.clone(),
        pending_cmds: Vec::new(),
        tick_rate_ms,
        paused,
        run_ticks: 0,
        history_chunk_size: cfg.history_chunk_size,
        rules: cfg.rules.clone(),
        history: history_store.clone(),
        tick_times: Default::default(),
        channels_sent: None,
    }));

    let listener = TcpListener::bind((http_host.as_str(), port)).expect("bind HTTP port");
    listener.set_nonblocking(true).ok();
    println!(
        "krebs serving on http://{http_host}:{port} ({world_source}, threads={})",
        cfg.runner_threads
    );

    // HTTP or TCP CLI server (enabled with --config; binds loopback unless cli.container: true).
    if start_cli_tcp {
        cli_server::spawn_cli_tcp_server(&cli_cfg, state.clone());
    }

    // Spawn HTTP/SockJS accept loop thread.
    let http_state = state.clone();
    thread::Builder::new()
        .name("http-accept".into())
        .spawn(move || {
            while !util::sys::is_shutdown_requested() {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let st = http_state.clone();
                        thread::spawn(move || handle_conn(stream, st));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        })
        .expect("spawn http-accept");

    // Tick loop (P0-P7 + snapshot-drop thread).
    let (drop_tx, drop_h) = spawn_snapshot_drop_thread();
    let mut engine = TickEngine::new(cfg.runner_threads, Some(drop_tx));
    engine.history_chunk_size = cfg.history_chunk_size;
    let hmod = modlist::builtins::HistoryMod {
        store: history_store.clone(),
    };
    modlist::Mod::register(&hmod, &mut engine.engine_hooks, &mut engine.processor_hooks);
    let mut ticks_done = 0u64;
    let mut last_tick: Option<Instant> = None;
    let mut saver = data_dir.map(|dir| Saver {
        dir,
        every: Duration::from_secs(cfg.save_seconds),
        last: Instant::now(),
        is_asked: false,
        writing: None,
    });

    while !util::sys::is_shutdown_requested() {
        let t0 = Instant::now();
        let (report, tick_rate_ms) = {
            let mut guard = state.lock_for_tick().unwrap();
            for cmd in std::mem::take(&mut guard.pending_cmds) {
                match (cmd, &mut saver) {
                    (engine::world::Command::Save, Some(saver)) => saver.is_asked = true,
                    (engine::world::Command::Save, None) => eprintln!("warning: nothing is saved without a data folder"),
                    (engine::world::Command::ResetUserRuntime(user), _) => bots.restart(&user),
                    _ => {}
                }
            }
            if guard.paused && guard.run_ticks == 0 {
                if let Some(saver) = &mut saver {
                    saver.save_when_due(&mut guard.world);
                }
                drop(guard);
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            guard.run_ticks = guard.run_ticks.saturating_sub(1);
            let g = &mut *guard;
            lane_rules::before_tick(&g.rules, &mut g.world);
            bots.before_tick(&mut g.world);
            leaderboard::follow_calendar(&mut g.world);
            let news = Mutex::new(Vec::new());
            // Copying the list of rooms on every tick is only worth it when a client follows along.
            engine.publish_view = guard.broadcaster.has_subscribers();
            let watched = guard.broadcaster.watched_drawings();
            let sum = engine.step(&mut guard.world, Vec::new(), |w, job| {
                let mut out = bots.run(w, job, watched.get(&job.user_id).map_or(&[], Vec::as_slice));
                let drawings = std::mem::take(&mut out.visuals);
                let memory = out.memory.as_ref().unwrap_or(&job.input.memory).len_utf16();
                let console = (out.console_log.clone(), out.console_results.clone(), out.console_error.clone());
                news.lock().unwrap().push((out.user_id.clone(), console, out.billed_cpu(), memory, drawings));
                out
            });
            bots.forget_missing(&guard.world);
            if let Some(saver) = &mut saver {
                saver.save_when_due(&mut guard.world);
            }
            let mut drawings = HashMap::new();
            for (user_id, (log, results, error), cpu, memory, drawn) in news.into_inner().unwrap() {
                guard.broadcaster.send_console(&user_id, &log, &results, error.as_deref());
                guard.broadcaster.send_cpu(&user_id, cpu, memory);
                if !drawn.is_empty() {
                    drawings.insert(user_id, drawn);
                }
            }
            guard.broadcaster.set_drawings(drawings);
            let view = guard.world.latest_view.clone();
            let report = TickReport {
                game_time: sum.game_time,
                view,
                active_rooms: sum.active_rooms,
            };
            let g = &mut *guard;
            g.broadcaster.broadcast(&report, &g.world.flags);
            channels::send(&mut guard, &report.view);
            if let Some(last) = last_tick.replace(t0) {
                launcher_api::note_tick(&mut guard, (t0 - last).as_millis() as u64);
            }
            (report, guard.tick_rate_ms)
        };
        ticks_done += 1;
        if let Some(limit) = max_ticks {
            if ticks_done >= limit {
                println!("reached --ticks {limit} at gameTime={}", report.game_time);
                break;
            }
        }
        if tick_rate_ms > 0 {
            let elapsed = t0.elapsed();
            let target = Duration::from_millis(tick_rate_ms);
            if elapsed < target {
                thread::sleep(target - elapsed);
            }
        }
    }
    util::sys::request_shutdown();
    {
        let mut guard = state.lock().unwrap();
        engine.flush_history(&guard.world);
        if let Some(saver) = saver {
            saver.save_at_the_end(&mut guard.world);
        }
    }
    // The history thread ends when it has written what it was given.
    drop(engine);
    while history_store.is_writing() {
        thread::sleep(Duration::from_millis(5));
    }
    let _ = drop_h.join();
}

fn cmd_bench(args: &[String]) {
    if args.iter().any(|a| a == "--sockets-1000") {
        cmd_bench_sockets_1000();
        return;
    }
    if args.iter().any(|a| a == "--world-65k") {
        cmd_bench_world_65k();
        return;
    }
    let ticks: u64 = arg_val(args, "--ticks").and_then(|s| s.parse().ok()).unwrap_or(500);
    let (w, h) = arg_val(args, "--world").map(parse_dims).unwrap_or((2, 2));
    let bot_path = arg_val(args, "--bot");
    let seed: u64 = arg_val(args, "--seed").and_then(|s| s.parse().ok()).unwrap_or(1);
    let fast_js = args.iter().any(|a| a == "--fast-js");
    let shards = parse_shards(arg_val(args, "--shards"));

    let mut world = World::new(Policy::new(seed, engine::policy::Compat::Private));
    let rooms = generate_world(
        &mut world,
        &MapGenOptions {
            width: w,
            height: h,
            seed,
            portals: false,
            threads: util::sys::physical_cores(),
        },
    )
    .expect("mapgen");

    if let Some(bp) = bot_path {
        #[cfg(feature = "v8-runtime")]
        {
            if shards.len() > 1 {
                run_multishard_v8_bench(&shards, w, h, seed, bp, ticks, fast_js);
            } else {
                run_v8_bench(&mut world, &rooms, bp, ticks, fast_js, &shards[0]);
            }
            return;
        }
        #[cfg(not(feature = "v8-runtime"))]
        {
            let _ = (bp, &rooms, fast_js, &shards);
            eprintln!("error: --bot requires building with --features v8-runtime");
            std::process::exit(2);
        }
    }

    let (drop_tx, drop_h) = spawn_snapshot_drop_thread();
    let mut engine = TickEngine::new(util::sys::physical_cores(), Some(drop_tx));
    let starter = NativeHost::new([native_starter::kind()], Duration::from_secs(10)).expect("one bot");
    let t0 = Instant::now();
    for _ in 0..ticks {
        let _ = engine.step(&mut world, Vec::new(), |w, job| starter.run(native_starter::NAME, w, job, &[]));
    }
    let elapsed = t0.elapsed();
    let tps = (ticks as f64) / elapsed.as_secs_f64().max(1e-9);
    println!("bench: {ticks} ticks on {w}x{h} in {:.3}s ({tps:.1} ticks/s)", elapsed.as_secs_f64());
    drop(engine);
    let _ = drop_h.join();
}

#[cfg(feature = "v8-runtime")]
fn read_vm_rss_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse::<f64>().ok())
                .map(|kb| kb / 1024.0)
        })
        .unwrap_or(0.0)
}

fn cmd_bench_sockets_1000() {
    let mut bc = Broadcaster::new();
    let mut rxs = Vec::with_capacity(1000);
    let mut world = World::new(Policy::new(1, engine::policy::Compat::Private));
    let rooms = generate_world(
        &mut world,
        &MapGenOptions {
            width: 4,
            height: 4,
            seed: 1,
            portals: false,
            threads: util::sys::physical_cores(),
        },
    )
    .expect("mapgen");
    for i in 0..1000u64 {
        let (tx, rx) = channel();
        let mut sub_rooms = HashSet::new();
        sub_rooms.insert(rooms[(i as usize) % rooms.len()].clone());
        sub_rooms.insert(rooms[((i as usize) + 1) % rooms.len()].clone());
        bc.add_subscriber(Subscriber {
            rooms: sub_rooms,
            ..Subscriber::new(i + 1, tx)
        });
        rxs.push(rx);
    }
    let ticks = 50u64;
    let t0 = Instant::now();
    let mut total_msgs = 0usize;
    for t in 1..=ticks {
        // Mutate one object in room 0 every tick to simulate active room diffs.
        let r0 = &rooms[0];
        let prev = world.rooms.get(r0).unwrap().clone();
        let mut docs = prev.objects.clone();
        if let Some(first) = docs.first_mut() {
            let mut o = first.obj.clone();
            o.set(atom!("energy"), Val::Num((1500 - (t % 300)) as f64));
            *first = Doc::new(first.seq, o);
        }
        world.rooms.insert(r0.clone(), Arc::new(RoomSnapshot::new(r0.clone(), docs)));
        let view = world.publish_view();
        total_msgs += bc.broadcast(&TickReport {
            game_time: t,
            view,
            active_rooms: vec![r0.clone()],
        }, &world.flags);
    }
    let elapsed = t0.elapsed();
    let ms_per_tick = elapsed.as_secs_f64() * 1000.0 / ticks as f64;
    println!(
        "sockets_1000: {ticks} ticks, 1000 clients x 2 rooms, {total_msgs} msgs in {:.3}s ({ms_per_tick:.3} ms/tick)",
        elapsed.as_secs_f64()
    );
}

fn cmd_bench_world_65k() {
    let mut world = World::new(Policy::new(1, engine::policy::Compat::Private));
    world.meta = engine::world::RoomsMeta::new(-128, 127, -128, 127, true);
    for ry in -128..128 {
        for rx in -128..128 {
            let name = engine::common::get_room_name_from_xy(rx, ry);
            world.meta.insert(name, rx, ry, engine::world::RoomStatus::Normal);
        }
    }
    let (drop_tx, drop_h) = spawn_snapshot_drop_thread();
    let mut engine = TickEngine::new(util::sys::physical_cores(), Some(drop_tx));
    let ticks = 100u64;
    let starter = NativeHost::new([native_starter::kind()], Duration::from_secs(10)).expect("one bot");
    let t0 = Instant::now();
    for _ in 0..ticks {
        let _ = engine.step(&mut world, Vec::new(), |w, job| starter.run(native_starter::NAME, w, job, &[]));
    }
    let elapsed = t0.elapsed();
    let ms_per_tick = elapsed.as_secs_f64() * 1000.0 / ticks as f64;
    println!(
        "world_65k: {} rooms, {ticks} idle ticks in {:.3}s ({ms_per_tick:.3} ms/tick)",
        world.meta.len(),
        elapsed.as_secs_f64()
    );
    drop(engine);
    let _ = drop_h.join();
}

#[cfg(feature = "v8-runtime")]
fn run_multishard_v8_bench(
    shards: &[String],
    w: u32,
    h: u32,
    seed: u64,
    bot_path: &str,
    ticks: u64,
    fast_js: bool,
) {
    use engine::intershard::MultiShardHub;
    use engine::runner::RunOutput;
    use runtime::v8_host::{init_v8, V8BotRunner};
    use std::collections::HashMap;
    use util::jsstr::JsStr;

    init_v8(util::sys::physical_cores() as u32);
    let bot_src = std::fs::read_to_string(bot_path).expect("read bot main.js");
    let api_path = std::env::var("KREBS_API_BUNDLE")
        .unwrap_or_else(|_| "crates/runtime/js/api_bundle.js".to_string());
    let api_js = std::fs::read_to_string(&api_path).expect("read api_bundle.js");
    let mut code = HashMap::new();
    code.insert("main".into(), bot_src.as_str().into());

    let hub = MultiShardHub::new();
    struct ShardCtx {
        name: String,
        world: World,
        home: String,
        engine: TickEngine,
        runner: V8BotRunner,
        errors: u64,
    }

    let mut ctxs: Vec<ShardCtx> = Vec::with_capacity(shards.len());
    for (idx, sname) in shards.iter().enumerate() {
        let s_seed = seed.wrapping_add(idx as u64 * 9973);
        let mut world = World::new(Policy::new(s_seed, engine::policy::Compat::Private));
        let rooms = generate_world(
            &mut world,
            &MapGenOptions {
                width: w,
                height: h,
                seed: s_seed,
                portals: false,
                threads: util::sys::physical_cores(),
            },
        )
        .expect("mapgen");
        let home = rooms
            .iter()
            .find(|rn| {
                world.rooms.get(*rn).is_some_and(|s| {
                    s.objects
                        .iter()
                        .any(|d| d.get("type").and_then(Val::as_str) == Some("controller"))
                })
            })
            .cloned()
            .unwrap_or_else(|| rooms[0].clone());
        let mut user = UserState::new("u1".into(), "Bench0".into(), 100, world.policy.vclock.now_ms());
        Arc::make_mut(&mut user.code_modules).insert("main".into(), bot_src.as_str().into());
        world.users.insert("u1".into(), user);
        world.index.presence.entry("u1".into()).or_default().insert(home.clone());
        let prev = world.rooms.get(&home).unwrap().clone();
        let mut docs = prev.objects.clone();
        let mut cpos = (25.0, 25.0);
        for d in &mut docs {
            if d.get("type").and_then(Val::as_str) == Some("controller") {
                let mut o = d.obj.clone();
                o.set(atom!("user"), Val::str("u1"));
                o.set(atom!("level"), Val::Num(1.0));
                o.set(atom!("progress"), Val::Num(0.0));
                o.set(atom!("downgradeTime"), Val::Num(20_000.0));
                cpos = (
                    o.get("x").and_then(Val::as_f64).unwrap_or(25.0),
                    o.get("y").and_then(Val::as_f64).unwrap_or(25.0),
                );
                *d = Doc::new(d.seq, o);
            }
        }
        let sid = world.ids.next_id();
        let sseq = world.ids.next_seq();
        let mut sp = Obj::new();
        sp.set(atom!("_id"), Val::str(sid.as_str()));
        sp.set(atom!("type"), Val::str("spawn"));
        sp.set(atom!("name"), Val::str("Spawn1"));
        sp.set(atom!("user"), Val::str("u1"));
        sp.set(atom!("room"), Val::str(home.as_str()));
        sp.set(atom!("x"), Val::Num((cpos.0 - 1.0).max(2.0)));
        sp.set(atom!("y"), Val::Num(cpos.1));
        sp.set(atom!("hits"), Val::Num(5000.0));
        sp.set(atom!("hitsMax"), Val::Num(5000.0));
        let mut store = Obj::new();
        store.set(atom!("energy"), Val::Num(300.0));
        sp.set(atom!("store"), Val::Obj(store));
        let mut cap = Obj::new();
        cap.set(atom!("energy"), Val::Num(300.0));
        sp.set(atom!("storeCapacityResource"), Val::Obj(cap));
        docs.push(Doc::new(sseq, sp));
        world.index.object_room.insert(sid.to_string(), home.clone());
        world.rooms.insert(home.clone(), Arc::new(RoomSnapshot::new(home.clone(), docs)));

        let mut runner =
            V8BotRunner::new_with_shard(&api_js, &world, &code, sname).expect("create V8BotRunner");
        runner.set_fast_js(fast_js);
        ctxs.push(ShardCtx {
            name: sname.clone(),
            world,
            home,
            engine: TickEngine::new(1, None),
            runner,
            errors: 0,
        });
    }

    let t0 = Instant::now();
    for _ in 0..ticks {
        for s in &mut ctxs {
            let remotes = hub.memory.snapshot_remote_map(&s.name, "u1");
            s.runner.set_remote_intershard(&remotes);
            struct Local<'a>(std::cell::RefCell<&'a mut V8BotRunner>, std::cell::Cell<u64>);
            unsafe impl Send for Local<'_> {}
            unsafe impl Sync for Local<'_> {}
            impl Local<'_> {
                fn run(&self, w: &World, uid: &str) -> (engine::intents::UserIntents, runtime::v8_host::V8TickStats) {
                    let (intents, st) = self.0.borrow_mut().run_tick(w, uid);
                    if st.error.is_some() {
                        self.1.set(self.1.get() + 1);
                    }
                    (intents, st)
                }
            }
            let local = Local(std::cell::RefCell::new(&mut s.runner), std::cell::Cell::new(0));
            let _ = hub.step_shard(&s.name, &mut s.engine, &mut s.world, |w, job| {
                let (intents, st) = local.run(w, &job.user_id);
                RunOutput {
                    user_id: job.user_id.clone(),
                    intents,
                    inter_shard_memory: st.inter_shard_memory.map(|m| JsStr::from_utf8(&m)),
                    runner_mode: if fast_js { "fast_js".into() } else { "strict".into() },
                    ..Default::default()
                }
            });
            s.errors += local.1.get();
        }
    }
    let elapsed = t0.elapsed();
    let total_ticks = ticks * ctxs.len() as u64;
    println!(
        "multishard ({}): {} shards x {ticks} ticks ({total_ticks} shard-ticks) in {:.2} s = {:.1} shard-ticks/s",
        shards.join(","),
        ctxs.len(),
        elapsed.as_secs_f64(),
        total_ticks as f64 / elapsed.as_secs_f64().max(1e-9)
    );
    for s in &ctxs {
        let snap = s.world.rooms.get(&s.home).unwrap();
        let creeps = snap
            .objects
            .iter()
            .filter(|d| d.get("type").and_then(Val::as_str) == Some("creep"))
            .count();
        println!(
            "  {}: tick {}, home {} RCL {}, creeps {}, errors {}/{ticks}",
            s.name,
            s.world.game_time(),
            s.home,
            snap.controller_level,
            creeps,
            s.errors
        );
    }
}

#[cfg(feature = "v8-runtime")]
fn run_v8_bench(
    world: &mut World,
    rooms: &[String],
    bot_path: &str,
    ticks: u64,
    fast_js: bool,
    shard_name: &str,
) {
    use engine::runner::RunOutput;
    use runtime::v8_host::{init_v8, V8BotRunner, V8TickStats};
    use std::collections::HashMap;

    init_v8(util::sys::physical_cores() as u32);
    let bot_src = std::fs::read_to_string(bot_path).expect("read bot main.js");
    let api_path = std::env::var("KREBS_API_BUNDLE")
        .unwrap_or_else(|_| "crates/runtime/js/api_bundle.js".to_string());
    let api_js = std::fs::read_to_string(&api_path).expect("read api_bundle.js (run tools/bundle-api.js)");

    let home = rooms
        .iter()
        .find(|rn| {
            world.rooms.get(*rn).is_some_and(|s| {
                s.objects
                    .iter()
                    .any(|d| d.get("type").and_then(Val::as_str) == Some("controller"))
            })
        })
        .cloned()
        .unwrap_or_else(|| rooms[0].clone());
    // Also wire modlist built-ins so Registry is live in the binary.
    let mut mod_reg = modlist::Registry::new();
    mod_reg.add(Box::new(modlist::builtins::DevtoolsMod));
    let _ = mod_reg.resolve_order();
    let mut user = UserState::new("u1".into(), "Bench0".into(), 100, world.policy.vclock.now_ms());
    Arc::make_mut(&mut user.code_modules).insert("main".into(), bot_src.as_str().into());
    world.users.insert("u1".into(), user);
    // Give the bot visibility of home + its immediate room-name neighbors (if present).
    world
        .index
        .presence
        .entry("u1".into())
        .or_default()
        .insert(home.clone());

    // Claim controller and place spawn next to controller.
    let prev = world.rooms.get(&home).unwrap().clone();
    let mut docs = prev.objects.clone();
    let mut cpos = (25.0, 25.0);
    for d in &mut docs {
        if d.get("type").and_then(Val::as_str) == Some("controller") {
            let mut o = d.obj.clone();
            o.set(atom!("user"), Val::str("u1"));
            o.set(atom!("level"), Val::Num(1.0));
            o.set(atom!("progress"), Val::Num(0.0));
            o.set(atom!("downgradeTime"), Val::Num(20_000.0));
            cpos = (
                o.get("x").and_then(Val::as_f64).unwrap_or(25.0),
                o.get("y").and_then(Val::as_f64).unwrap_or(25.0),
            );
            *d = Doc::new(d.seq, o);
        }
    }
    let sid = world.ids.next_id();
    let sseq = world.ids.next_seq();
    let mut sp = Obj::new();
    sp.set(atom!("_id"), Val::str(sid.as_str()));
    sp.set(atom!("type"), Val::str("spawn"));
    sp.set(atom!("name"), Val::str("Spawn1"));
    sp.set(atom!("user"), Val::str("u1"));
    sp.set(atom!("room"), Val::str(home.as_str()));
    sp.set(atom!("x"), Val::Num((cpos.0 - 1.0).max(2.0)));
    sp.set(atom!("y"), Val::Num(cpos.1));
    sp.set(atom!("hits"), Val::Num(5000.0));
    sp.set(atom!("hitsMax"), Val::Num(5000.0));
    let mut store = Obj::new();
    store.set(atom!("energy"), Val::Num(300.0));
    sp.set(atom!("store"), Val::Obj(store));
    let mut cap = Obj::new();
    cap.set(atom!("energy"), Val::Num(300.0));
    sp.set(atom!("storeCapacityResource"), Val::Obj(cap));
    docs.push(Doc::new(sseq, sp));
    world.index.object_room.insert(sid.to_string(), home.clone());
    world.rooms.insert(home.clone(), Arc::new(RoomSnapshot::new(home.clone(), docs)));
    let _ = world.publish_view();

    let mut code = HashMap::new();
    code.insert("main".into(), bot_src.into());
    let mut v8_runner = V8BotRunner::new_with_shard(&api_js, world, &code, shard_name).expect("create V8BotRunner");
    v8_runner.set_fast_js(fast_js);
    let mode_label = if fast_js { "fast_js" } else { "strict" };
    // Single-threaded bench: TickEngine(1) executes P1 synchronously on the calling thread.
    struct BenchLocal(std::cell::RefCell<V8BotRunner>);
    unsafe impl Send for BenchLocal {}
    unsafe impl Sync for BenchLocal {}
    impl BenchLocal {
        fn run(&self, w: &World, uid: &str) -> (engine::intents::UserIntents, V8TickStats) {
            self.0.borrow_mut().run_tick(w, uid)
        }
    }
    let v8_cell = BenchLocal(std::cell::RefCell::new(v8_runner));

    // Headless bench has no HTTP/SockJS subscribers, so pass None to skip cloning 484-room WorldView each tick.
    let mut engine = TickEngine::new(1, None);

    let warmup = 20u64.min(ticks);
    let csv_path = std::env::var("KREBS_SOAK_CSV").ok();
    let progress_every: u64 = std::env::var("KREBS_PROGRESS_EVERY")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1000)
        .max(1);
    let mut csv_file = csv_path.as_ref().and_then(|p| {
        if let Some(parent) = std::path::Path::new(p).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut f = std::fs::File::create(p).ok()?;
        let _ = writeln!(
            f,
            "tick,elapsed_s,tps,rss_mb,p1_ms,p2_ms,p3_ms,p4_ms,p5_ms,p6_ms,js_parse_ms,js_setup_ms,js_loop_ms,js_mem_ms,extract_ms,rcl,ctrl_progress,creeps,errors"
        );
        Some(f)
    });
    let first_err = Mutex::new(Option::<String>::None);
    let intent_counts = Mutex::new(std::collections::HashMap::<String, usize>::new());
    let first_logs = Mutex::new(Vec::<String>::new());
    let mut phase_ns = [0u64; 6];
    let mut rooms_proc = 0usize;
    let mut win_phase_ns = [0u64; 6];
    let mut win_js = [0.0f64; 6]; // build_in, parse, setup, loop, mem, extract
    let mut tot_js = [0.0f64; 6];
    let mut err_count = 0u64;
    let mut win_err_count = 0u64;
    let mut win_ticks = 0u64;
    let last_stats = Mutex::new(V8TickStats::default());

    let tw0 = Instant::now();
    for _ in 0..warmup {
        let _ = engine.step(world, Vec::new(), |w, job| {
            let (intents, st) = v8_cell.run(w, &job.user_id);
            if let Some(ref e) = st.error {
                let mut fe = first_err.lock().unwrap();
                if fe.is_none() {
                    *fe = Some(e.clone());
                }
            }
            RunOutput {
                user_id: job.user_id.clone(),
                intents,
                runner_mode: mode_label.into(),
                ..Default::default()
            }
        });
    }
    let tw = tw0.elapsed();
    println!(
        "warmup: {warmup} ticks in {:.2} s = {:.1} ticks/s ({:.1} ms/tick)",
        tw.as_secs_f64(),
        warmup as f64 / tw.as_secs_f64().max(1e-9),
        tw.as_secs_f64() * 1000.0 / warmup.max(1) as f64
    );

    let tm0 = Instant::now();
    let mut tw_win = Instant::now();
    for t_idx in 1..=ticks {
        let sum = engine.step(world, Vec::new(), |w, job| {
            let (intents, st) = v8_cell.run(w, &job.user_id);
            if let Some(ref e) = st.error {
                let mut fe = first_err.lock().unwrap();
                if fe.is_none() {
                    *fe = Some(e.clone());
                }
            }
            if let Some(ref l) = st.first_log {
                let mut fl = first_logs.lock().unwrap();
                if fl.len() < 5 {
                    fl.push(l.clone());
                }
            }
            {
                let mut ic = intent_counts.lock().unwrap();
                for (_, m) in intents.objects.iter() {
                    for k in m.keys() {
                        *ic.entry(k.clone()).or_insert(0) += 1;
                    }
                }
                for m in intents.rooms.values() {
                    for (k, list) in m {
                        *ic.entry(format!("room:{k}")).or_insert(0) += list.len();
                    }
                }
            }
            *last_stats.lock().unwrap() = st;
            RunOutput {
                user_id: job.user_id.clone(),
                intents,
                runner_mode: mode_label.into(),
                ..Default::default()
            }
        });
        let st = last_stats.lock().unwrap().clone();
        let js_arr = [
            st.ns_build_input,
            st.ns_parse,
            st.ns_setup,
            st.ns_loop,
            st.ns_mem,
            st.ns_extract,
        ];
        for i in 0..6 {
            win_js[i] += js_arr[i];
            tot_js[i] += js_arr[i];
        }
        if st.error.is_some() {
            err_count += 1;
            win_err_count += 1;
        }
        phase_ns[0] += sum.p1_ns;
        phase_ns[1] += sum.p2_ns;
        phase_ns[2] += sum.p3_ns;
        phase_ns[3] += sum.p4_ns;
        phase_ns[4] += sum.p5_ns;
        phase_ns[5] += sum.p6_ns;
        win_phase_ns[0] += sum.p1_ns;
        win_phase_ns[1] += sum.p2_ns;
        win_phase_ns[2] += sum.p3_ns;
        win_phase_ns[3] += sum.p4_ns;
        win_phase_ns[4] += sum.p5_ns;
        win_phase_ns[5] += sum.p6_ns;
        rooms_proc += sum.active_rooms.len();
        win_ticks += 1;

        if t_idx % progress_every == 0 || t_idx == ticks {
            let win_s = tw_win.elapsed().as_secs_f64().max(1e-9);
            let wf = win_ticks.max(1) as f64;
            let wtps = wf / win_s;
            let rss_mb = read_vm_rss_mb();
            let snap = world.rooms.get(&home).unwrap();
            let creeps = snap
                .objects
                .iter()
                .filter(|d| d.get("type").and_then(Val::as_str) == Some("creep"))
                .count();
            let ctrl_prog = snap
                .objects
                .iter()
                .find(|d| d.get("type").and_then(Val::as_str) == Some("controller"))
                .and_then(|d| d.get("progress").and_then(Val::as_f64))
                .unwrap_or(0.0);
            let el_s = tm0.elapsed().as_secs_f64();
            println!(
                "  tick {t_idx}/{ticks}: {wtps:.1} tps ({:.2} ms/t), rss={rss_mb:.0}MB, RCL {} prog={ctrl_prog:.0}, creeps={creeps}, err={win_err_count}",
                1000.0 / wtps.max(1e-9),
                snap.controller_level
            );
            let _ = std::io::stdout().flush();
            if let Some(ref mut f) = csv_file {
                let _ = writeln!(
                    f,
                    "{t_idx},{el_s:.3},{wtps:.2},{rss_mb:.1},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{},{ctrl_prog:.0},{creeps},{win_err_count}",
                    win_phase_ns[0] as f64 / wf / 1e6,
                    win_phase_ns[1] as f64 / wf / 1e6,
                    win_phase_ns[2] as f64 / wf / 1e6,
                    win_phase_ns[3] as f64 / wf / 1e6,
                    win_phase_ns[4] as f64 / wf / 1e6,
                    win_phase_ns[5] as f64 / wf / 1e6,
                    win_js[1] / wf / 1e6,
                    win_js[2] / wf / 1e6,
                    win_js[3] / wf / 1e6,
                    win_js[4] / wf / 1e6,
                    win_js[5] / wf / 1e6,
                    snap.controller_level
                );
                let _ = f.flush();
            }
            win_phase_ns = [0; 6];
            win_js = [0.0; 6];
            win_err_count = 0;
            win_ticks = 0;
            tw_win = Instant::now();
        }
    }
    let tm = tm0.elapsed();
    let n = ticks.max(1) as f64;
    let snap = world.rooms.get(&home).unwrap();
    let creeps = snap
        .objects
        .iter()
        .filter(|d| d.get("type").and_then(Val::as_str) == Some("creep"))
        .count();
    let ctrl_prog = snap
        .objects
        .iter()
        .find(|d| d.get("type").and_then(Val::as_str) == Some("controller"))
        .and_then(|d| d.get("progress").and_then(Val::as_f64))
        .unwrap_or(0.0);

    println!(
        "measured: {ticks} ticks in {:.2} s = {:.1} ticks/s ({:.2} ms/tick)",
        tm.as_secs_f64(),
        ticks as f64 / tm.as_secs_f64().max(1e-9),
        tm.as_secs_f64() * 1000.0 / ticks.max(1) as f64
    );
    let rss_mb = read_vm_rss_mb();
    let tf = ticks.max(1) as f64;
    println!("  runner mode: {mode_label}");
    println!("  process memory: {rss_mb:.0} MB");
    println!("  P1 run phase  {:.3} ms/tick", phase_ns[0] as f64 / tf / 1e6);
    println!("  P2 save       {:.3} ms/tick", phase_ns[1] as f64 / tf / 1e6);
    println!(
        "  P3 rooms      {:.3} ms/tick ({:.1} µs CPU/room)",
        phase_ns[2] as f64 / tf / 1e6,
        phase_ns[2] as f64 / rooms_proc.max(1) as f64 / 1e3
    );
    println!("  P4 install    {:.3} ms/tick", phase_ns[3] as f64 / tf / 1e6);
    println!("  P5 global     {:.3} ms/tick", phase_ns[4] as f64 / tf / 1e6);
    println!("  P6 crons/pub  {:.3} ms/tick", phase_ns[5] as f64 / tf / 1e6);
    println!("  run phase avg (ms/tick):");
    println!("    build input   {:.3} ms", tot_js[0] / n / 1e6);
    println!("    JS parse      {:.3} ms", tot_js[1] / n / 1e6);
    println!("    JS Game setup {:.3} ms", tot_js[2] / n / 1e6);
    println!("    JS loop       {:.3} ms", tot_js[3] / n / 1e6);
    println!("    JS Mem+out    {:.3} ms", tot_js[4] / n / 1e6);
    println!("    extract       {:.3} ms", tot_js[5] / n / 1e6);
    println!("  errors: {err_count}/{ticks}");
    println!("  intents emitted: {:?}", *intent_counts.lock().unwrap());
    for l in first_logs.lock().unwrap().iter() {
        println!("  log: {}", l.chars().take(160).collect::<String>());
    }
    if let Some(e) = first_err.lock().unwrap().as_ref() {
        println!("  first error: {}", e.lines().take(6).collect::<Vec<_>>().join(" | "));
    }
    println!(
        "end: tick {}, room {home} RCL {} progress {ctrl_prog:.0}, {creeps} creeps",
        world.game_time(),
        snap.controller_level
    );
    drop(engine);
}

fn handle_conn(mut stream: TcpStream, state: Arc<Shared>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let mut reader = BufReader::new(&mut stream);
    let req = match read_request(&mut reader) {
        Ok(Some(r)) => r,
        _ => return,
    };
    drop(reader);

    if req.is_websocket_upgrade() {
        let Some(key) = req.header("sec-websocket-key").map(String::from) else {
            return;
        };
        if ws::write_handshake(&mut stream, &key).is_err() {
            return;
        }
        let is_sockjs = req.path.contains("/socket/") && !req.path.ends_with("/socket/websocket");
        if is_sockjs {
            let _ = ws::write_text(&mut stream, "o");
        }
        let (tx, rx) = channel::<String>();
        // A client may be quiet for as long as it likes.
        let _ = stream.set_read_timeout(None);
        let (sub_id, waiting) = {
            let mut g = state.lock().unwrap();
            let id = g.next_sub_id;
            g.next_sub_id += 1;
            let sub = Subscriber::new(id, tx);
            let waiting = sub.waiting.clone();
            g.broadcaster.add_subscriber(sub);
            (id, waiting)
        };
        let mut writer = stream.try_clone().expect("clone ws stream");
        let w_handle = thread::spawn(move || {
            while let Ok(msg) = rx.recv() {
                waiting.fetch_sub(msg.len(), std::sync::atomic::Ordering::Relaxed);
                let frame = if is_sockjs {
                    sockjs::frame_array_msg(&msg)
                } else {
                    msg
                };
                if ws::write_text(&mut writer, &frame).is_err() {
                    break;
                }
            }
        });
        while let Ok(Some(frame)) = ws::read_frame(&mut stream) {
            match frame {
                WsFrame::Close => break,
                WsFrame::Ping(p) => {
                    let _ = ws::write_frame(&mut stream, 0x0a, &p);
                }
                WsFrame::Text(t) => {
                    let lines = player_api::socket_lines(&t);
                    let mut g = state.lock().unwrap();
                    for line in lines {
                        player_api::socket_line(&mut g, sub_id, &line);
                    }
                    lane_rules::note_watched(&mut g, sub_id);
                }
                _ => {}
            }
        }
        {
            let mut g = state.lock().unwrap();
            let user = g.broadcaster.user_of(sub_id);
            g.broadcaster.remove_subscriber(sub_id);
            if let Some(user) = user {
                lane_rules::write_watched(&mut g, &user);
            }
        }
        let _ = w_handle.join();
        return;
    }

    let resp = route_http(&req, &state);
    let _ = resp.write_to(&mut stream, false);
    let _ = stream.flush();
}

fn route_http(req: &HttpRequest, state: &Arc<Shared>) -> HttpResponse {
    if req.method == "OPTIONS" {
        return HttpResponse::empty(204);
    }
    // The admin console has a port of its own: who plays here must not reach it.
    if req.method == "GET" && req.path.starts_with("/assets/map/") {
        let terrain = state.lock().unwrap().world.terrain.clone();
        return backend::routes::map_picture(&terrain, &req.path);
    }
    if history_api::is_history(&req.path) {
        let (store, game_time) = {
            let g = state.lock().unwrap();
            (g.history.clone(), g.world.game_time())
        };
        return history_api::answer(&store, game_time, req);
    }
    if req.path == "/socket/info" {
        return HttpResponse::json(200, sockjs::info_json());
    }
    if let Some(resp) = {
        let g = state.lock().unwrap();
        backend::routes::handle_common_routes(&g.world, req)
    } {
        return resp;
    }
    if req.method == "GET" && req.path == "/api/version" {
        return HttpResponse::json(200, tools_api::version(&state.lock().unwrap()).to_json_string());
    }
    let body_json = std::str::from_utf8(&req.body)
        .ok()
        .and_then(|s| util::json::parse(s).ok());

    if let Some(resp) = player_api::route(req, body_json.as_ref(), state) {
        return resp;
    }
    if req.method == "GET" {
        let (files, version) = {
            let g = state.lock().unwrap();
            (g.client.clone(), tools_api::version(&g))
        };
        if let Some(resp) = tools_api::client(&files, &req.path, &version) {
            return resp;
        }
    }
    HttpResponse::json(404, r#"{"error":"not found"}"#)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_krebs_lane_config_and_handles_cli_commands() {
        let dir = std::env::temp_dir().join(format!("krebs_cfg_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("krebs.json");
        std::fs::write(
            &cfg_path,
            r#"{
                "http": {"host": "0.0.0.0", "port": 21025},
                "cli": {"host": "0.0.0.0", "port": 21026, "http": true, "container": true},
                "data": "/nonexistent_test_data",
                "world": {"original": "/krebs/seed-db.json"},
                "engine": {"historyChunkSize": 100, "disabledCronjobs": ["genInvaders"], "tickRateMs": 0},
                "runner": {"threads": 4}
            }"#,
        )
        .unwrap();
        let cfg = load_krebs_config(&cfg_path).unwrap();
        assert_eq!(cfg.http_host, "0.0.0.0");
        assert_eq!(cfg.http_port, 21025);
        assert!(cfg.cli_cfg.http_enabled);
        assert!(cfg.cli_cfg.container);
        assert_eq!(cfg.cli_cfg.bind_addr(), ("0.0.0.0", 21026));
        assert_eq!(cfg.history_chunk_size, 100);
        assert_eq!(cfg.disabled_cronjobs, vec!["genInvaders"]);
        assert_eq!(cfg.tick_rate_ms, 0);
        assert_eq!(cfg.runner_threads, 4);
        assert_eq!(cfg.world_original.as_deref(), Some("/krebs/seed-db.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
