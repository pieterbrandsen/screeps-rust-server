//! `krebs` CLI entrypoint (`serve`, `new`, `import`, `export`, `user add`, `bench`).

use backend::auth;
use backend::broadcaster::{Broadcaster, Subscriber, TickReport};
use backend::http::{read_request, HttpRequest, HttpResponse};
use backend::sockjs;
use backend::ws::{self, WsFrame};
use engine::atom;
use engine::doc::{Doc, Obj, Val};
use engine::mapgen::{generate_world, MapGenOptions};
use engine::policy::Policy;
use engine::tick::{spawn_snapshot_drop_thread, TickEngine};
use engine::world::{RoomSnapshot, UserState, World};
use runtime::native_starter::StarterNativeBot;
use runtime::{BotRunner, NativeBotRunner};
use std::collections::HashSet;
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

struct AppState {
    world: World,
    secret: Vec<u8>,
    broadcaster: Broadcaster,
    next_sub_id: u64,
    shards: Vec<String>,
    cli_cfg: backend::cli::CliConfig,
    client_dir: Option<String>,
    world_original: Option<String>,
    pending_cmds: Vec<engine::world::Command>,
    tick_rate_ms: u64,
    paused: bool,
}

#[derive(Clone, Debug)]
struct KrebsConfig {
    http_host: String,
    http_port: u16,
    cli_cfg: backend::cli::CliConfig,
    data_dir: Option<String>,
    world_original: Option<String>,
    history_chunk_size: u64,
    history_keep_ticks: u64,
    disabled_cronjobs: Vec<String>,
    tick_rate_ms: u64,
    runner_threads: usize,
    shard_name: Option<String>,
    client_dir: Option<String>,
}

impl Default for KrebsConfig {
    fn default() -> Self {
        Self {
            http_host: "127.0.0.1".into(),
            http_port: 21025,
            cli_cfg: backend::cli::CliConfig::default(),
            data_dir: None,
            world_original: None,
            history_chunk_size: 20,
            history_keep_ticks: 100_000,
            disabled_cronjobs: Vec::new(),
            tick_rate_ms: 100,
            runner_threads: util::sys::physical_cores(),
            shard_name: None,
            client_dir: None,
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

    // Load companion `<data>/ucs.json` when present (shard name, history retention, clientDir).
    if let Some(data_dir) = &cfg.data_dir {
        let ucs_path = std::path::Path::new(data_dir).join("ucs.json");
        if let Ok(ucs_raw) = std::fs::read_to_string(&ucs_path) {
            if let Ok(ucs) = util::json::parse(&ucs_raw) {
                if let Some(sn) = ucs.get("shardName").and_then(|v| v.as_str()) {
                    cfg.shard_name = Some(sn.to_string());
                }
                if let Some(cd) = ucs.get("clientDir").and_then(|v| v.as_str()) {
                    cfg.client_dir = Some(cd.to_string());
                }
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

fn eval_cli_command(state: &Arc<Mutex<AppState>>, cmd: &str) -> String {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut g = state.lock().unwrap();
    if trimmed.contains("system.pauseSimulation") {
        g.paused = true;
        g.pending_cmds.push(engine::world::Command::Pause);
        return "ok".into();
    }
    if trimmed.contains("system.resumeSimulation") {
        g.paused = false;
        g.pending_cmds.push(engine::world::Command::Resume);
        return "ok".into();
    }
    if trimmed.contains("system.getTickDuration") {
        return g.tick_rate_ms.to_string();
    }
    if trimmed.contains("system.save") {
        g.pending_cmds.push(engine::world::Command::Save);
        return "ok".into();
    }
    if trimmed.contains("system.resetAllData") {
        if let Some(orig) = g.world_original.clone() {
            match engine::loki::import_db_json(std::path::Path::new(&orig)) {
                Ok(mut w) => {
                    w.policy.disabled_cronjobs = g.world.policy.disabled_cronjobs.clone();
                    g.world = w;
                    return "ok".into();
                }
                Err(e) => return format!("error: {e}"),
            }
        }
        return "error: world.original not configured".into();
    }
    if trimmed.contains("storage.env.get('gameTime')")
        || trimmed.contains("storage.env.get(\"gameTime\")")
        || trimmed.contains("gameTime")
    {
        return g.world.game_time().to_string();
    }
    if trimmed == "help" || trimmed == "help()" {
        return "commands: system.pauseSimulation(), system.resumeSimulation(), system.getTickDuration(), system.resetAllData(), system.save()".into();
    }
    format!("ok (ignored: {trimmed})")
}

fn serve_client_static(client_dir: &str, req_path: &str) -> Option<HttpResponse> {
    if req_path.starts_with("/api/") || req_path.starts_with("/socket/") || req_path.starts_with("/assets/") {
        return None;
    }
    let rel = req_path.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    if rel.contains("..") || rel.contains('\\') {
        return Some(HttpResponse::text(403, "text/plain", "forbidden"));
    }
    let full = std::path::Path::new(client_dir).join(rel);
    let data = std::fs::read(&full).ok()?;
    let ctype = match full.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    };
    Some(HttpResponse::text(200, ctype, data))
}

fn main() {
    util::sys::install_signal_handlers();
    let mut reg = modlist::Registry::new();
    reg.add(Box::new(modlist::builtins::DevtoolsMod));
    let _ = reg.resolve_order();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("new") => cmd_new(&args[1..]),
        Some("serve") => cmd_serve(&args[1..]),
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

fn cmd_new(args: &[String]) {
    let (w, h) = arg_val(args, "--world").map(parse_dims).unwrap_or((2, 2));
    let seed: u64 = arg_val(args, "--seed").and_then(|s| s.parse().ok()).unwrap_or(1);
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
    .expect("mapgen failed");
    println!(
        "generated {w}x{h} world (seed={seed}, rooms={}): {}",
        rooms.len(),
        rooms.join(", ")
    );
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

fn cmd_serve(args: &[String]) {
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
    let tick_rate_ms: u64 = arg_val(args, "--tick-rate")
        .and_then(|s| s.parse().ok())
        .unwrap_or(cfg.tick_rate_ms);
    let max_ticks: Option<u64> = arg_val(args, "--ticks").and_then(|s| s.parse().ok());
    let shards = if arg_val(args, "--shards").is_some() {
        parse_shards(arg_val(args, "--shards"))
    } else if let Some(sn) = &cfg.shard_name {
        vec![sn.clone()]
    } else {
        vec!["shard0".to_string()]
    };

    let (mut world, world_source) = if let Some(orig) = &cfg.world_original {
        let p = std::path::Path::new(orig);
        if p.exists() {
            match engine::loki::import_db_json(p) {
                Ok(w) => (w, format!("imported {orig}")),
                Err(e) => {
                    eprintln!("warning: failed to import {orig}: {e}; generating {w}x{h} world");
                    let mut nw = World::new(Policy::new(seed, engine::policy::Compat::Private));
                    let rooms = generate_world(
                        &mut nw,
                        &MapGenOptions {
                            width: w,
                            height: h,
                            seed,
                            portals: false,
                            threads: cfg.runner_threads,
                        },
                    )
                    .expect("mapgen failed");
                    (nw, format!("generated {w}x{h} ({} rooms)", rooms.len()))
                }
            }
        } else {
            let mut nw = World::new(Policy::new(seed, engine::policy::Compat::Private));
            let rooms = generate_world(
                &mut nw,
                &MapGenOptions {
                    width: w,
                    height: h,
                    seed,
                    portals: false,
                    threads: cfg.runner_threads,
                },
            )
            .expect("mapgen failed");
            (nw, format!("generated {w}x{h} ({} rooms)", rooms.len()))
        }
    } else {
        let mut nw = World::new(Policy::new(seed, engine::policy::Compat::Private));
        let rooms = generate_world(
            &mut nw,
            &MapGenOptions {
                width: w,
                height: h,
                seed,
                portals: false,
                threads: cfg.runner_threads,
            },
        )
        .expect("mapgen failed");
        (nw, format!("generated {w}x{h} ({} rooms)", rooms.len()))
    };
    world.policy.disabled_cronjobs = cfg.disabled_cronjobs.clone();

    let history_store = Arc::new(modlist::builtins::HistoryStore::new(
        modlist::builtins::HistoryConfig {
            chunk_size: cfg.history_chunk_size,
            keep_ticks: cfg.history_keep_ticks,
        },
    ));

    let mut secret = vec![0u8; 32];
    let _ = util::sys::os_random_bytes(&mut secret);

    let cli_cfg = cfg.cli_cfg.clone();
    let start_cli_tcp = config_path.is_some();
    let state = Arc::new(Mutex::new(AppState {
        world,
        secret,
        broadcaster: Broadcaster::new(),
        next_sub_id: 1,
        shards,
        cli_cfg: cli_cfg.clone(),
        client_dir: cfg.client_dir.clone(),
        world_original: cfg.world_original.clone(),
        pending_cmds: Vec::new(),
        tick_rate_ms,
        paused: false,
    }));

    let listener = TcpListener::bind((http_host.as_str(), port)).expect("bind HTTP port");
    listener.set_nonblocking(true).ok();
    println!(
        "krebs serving on http://{http_host}:{port} ({world_source}, threads={})",
        cfg.runner_threads
    );

    // Optional TCP CLI line server (enabled with --config; binds loopback unless cli.container: true).
    if start_cli_tcp {
        let (cli_host, cli_port) = cli_cfg.bind_addr();
        match TcpListener::bind((cli_host, cli_port)) {
            Ok(cli_listener) => {
                cli_listener.set_nonblocking(true).ok();
                println!("krebs CLI listening on tcp://{cli_host}:{cli_port}");
                let cli_state = state.clone();
                thread::Builder::new()
                    .name("cli-accept".into())
                    .spawn(move || {
                        use std::io::BufRead;
                        while !util::sys::is_shutdown_requested() {
                            match cli_listener.accept() {
                                Ok((stream, _)) => {
                                    let st = cli_state.clone();
                                    thread::spawn(move || {
                                        let Ok(read_stream) = stream.try_clone() else { return };
                                        let mut reader = BufReader::new(read_stream);
                                        let mut writer = stream;
                                        let _ = writer.write_all(b"krebs-rs CLI\n");
                                        let mut line = String::new();
                                        while reader.read_line(&mut line).unwrap_or(0) > 0 {
                                            let resp = eval_cli_command(&st, &line);
                                            let _ = writeln!(writer, "{resp}");
                                            let _ = writer.flush();
                                            line.clear();
                                        }
                                    });
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                    thread::sleep(Duration::from_millis(10));
                                }
                                Err(_) => break,
                            }
                        }
                    })
                    .expect("spawn cli-accept");
            }
            Err(e) => {
                eprintln!("warning: could not bind CLI tcp://{cli_host}:{cli_port}: {e}");
            }
        }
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
        store: history_store,
    };
    modlist::Mod::register(&hmod, &mut engine.engine_hooks, &mut engine.processor_hooks);
    let mut ticks_done = 0u64;

    while !util::sys::is_shutdown_requested() {
        let t0 = Instant::now();
        let report = {
            let mut guard = state.lock().unwrap();
            let has_subs = guard.broadcaster.has_subscribers();
            engine.publish_view = has_subs;
            let cmds = std::mem::take(&mut guard.pending_cmds);
            let sum = engine.step(&mut guard.world, cmds, |w, job| {
                let mut runner = NativeBotRunner::new(StarterNativeBot);
                runner.run(w, job)
            });
            let report = TickReport {
                game_time: sum.game_time,
                view: guard.world.latest_view.clone(),
                active_rooms: sum.active_rooms,
            };
            if has_subs {
                guard.broadcaster.broadcast(&report);
            }
            report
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
        let guard = state.lock().unwrap();
        engine.flush_history(&guard.world);
    }
    drop(engine);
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
    let active_rooms_n: usize = arg_val(args, "--active-rooms")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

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

    // Seed N active claimed colonies with a spawn + 4 active creeps each for realistic P1-P4 profiling.
    if active_rooms_n > 0 {
        let count = active_rooms_n.min(rooms.len());
        let mut user = UserState::new("u1".into(), "native_bot".into(), 300, world.policy.vclock.now_ms());
        user.code_modules.insert("main".into(), "// native".into());
        world.users.insert("u1".into(), user);
        for rname in rooms.iter().take(count) {
            let Some(prev) = world.rooms.get(rname).cloned() else { continue };
            let mut docs = prev.objects.clone();
            let mut src_pos = (20.0, 20.0);
            for d in &mut docs {
                match d.get("type").and_then(Val::as_str) {
                    Some("controller") => {
                        let mut o = d.obj.clone();
                        o.set(atom!("user"), Val::str("u1"));
                        o.set(atom!("level"), Val::Num(1.0));
                        o.set(atom!("progress"), Val::Num(0.0));
                        o.set(atom!("downgradeTime"), Val::Num(20_000.0));
                        *d = Doc::new(d.seq, o);
                    }
                    Some("source") => {
                        src_pos = (
                            d.get("x").and_then(Val::as_f64).unwrap_or(20.0),
                            d.get("y").and_then(Val::as_f64).unwrap_or(20.0),
                        );
                    }
                    _ => {}
                }
            }
            let sp_id = world.ids.next_id();
            let mut sp = Obj::new();
            sp.set(atom!("_id"), Val::str(sp_id.as_str()));
            sp.set(atom!("type"), Val::str("spawn"));
            sp.set(atom!("name"), Val::str(format!("Sp_{rname}")));
            sp.set(atom!("user"), Val::str("u1"));
            sp.set(atom!("room"), Val::str(rname.as_str()));
            sp.set(atom!("x"), Val::Num((src_pos.0 + 1.0).min(48.0)));
            sp.set(atom!("y"), Val::Num(src_pos.1));
            sp.set(atom!("hits"), Val::Num(5000.0));
            sp.set(atom!("hitsMax"), Val::Num(5000.0));
            let mut st = Obj::new();
            st.set(atom!("energy"), Val::Num(300.0));
            sp.set(atom!("store"), Val::Obj(st));
            let mut cap = Obj::new();
            cap.set(atom!("energy"), Val::Num(300.0));
            sp.set(atom!("storeCapacityResource"), Val::Obj(cap));
            docs.push(Doc::new(world.ids.next_seq(), sp));
            world.index.object_room.insert(sp_id.to_string(), rname.clone());

            for ci in 0..4u32 {
                let cid = world.ids.next_id();
                let mut c = Obj::new();
                c.set(atom!("_id"), Val::str(cid.as_str()));
                c.set(atom!("type"), Val::str("creep"));
                c.set(atom!("name"), Val::str(format!("c_{rname}_{ci}")));
                c.set(atom!("user"), Val::str("u1"));
                c.set(atom!("room"), Val::str(rname.as_str()));
                c.set(atom!("x"), Val::Num((src_pos.0 + (ci as f64 - 1.5)).clamp(1.0, 48.0)));
                c.set(atom!("y"), Val::Num((src_pos.1 + 1.0).min(48.0)));
                c.set(atom!("hits"), Val::Num(300.0));
                c.set(atom!("hitsMax"), Val::Num(300.0));
                c.set(atom!("fatigue"), Val::Num(0.0));
                c.set(atom!("spawning"), Val::Bool(false));
                c.set(atom!("ageTime"), Val::Num(10_000.0));
                let mut body = Vec::new();
                for p in ["work", "carry", "move"] {
                    let mut po = Obj::new();
                    po.set(atom!("type"), Val::str(p));
                    po.set(atom!("hits"), Val::Num(100.0));
                    body.push(Val::Obj(po));
                }
                c.set(atom!("body"), Val::Arr(body));
                let mut cs = Obj::new();
                cs.set(atom!("energy"), Val::Num(0.0));
                c.set(atom!("store"), Val::Obj(cs));
                c.set(atom!("storeCapacity"), Val::Num(50.0));
                docs.push(Doc::new(world.ids.next_seq(), c));
                world.index.object_room.insert(cid.to_string(), rname.clone());
            }
            world.index.presence.entry("u1".into()).or_default().insert(rname.clone());
            world.rooms.insert(rname.clone(), Arc::new(RoomSnapshot::new(rname.clone(), docs)));
        }
    }

    let mut engine = TickEngine::new(util::sys::physical_cores(), None);
    engine.publish_view = false;
    let mut p1 = 0u64;
    let mut p2 = 0u64;
    let mut p3 = 0u64;
    let mut p4 = 0u64;
    let mut p5 = 0u64;
    let mut p6 = 0u64;
    let t0 = Instant::now();
    for _ in 0..ticks {
        let sum = engine.step(&mut world, Vec::new(), |w, job| {
            let mut r = NativeBotRunner::new(StarterNativeBot);
            r.run(w, job)
        });
        p1 += sum.p1_ns;
        p2 += sum.p2_ns;
        p3 += sum.p3_ns;
        p4 += sum.p4_ns;
        p5 += sum.p5_ns;
        p6 += sum.p6_ns;
    }
    let elapsed = t0.elapsed();
    let tps = (ticks as f64) / elapsed.as_secs_f64().max(1e-9);
    let d = (ticks.max(1) as f64) * 1_000_000.0;
    println!(
        "bench: {ticks} ticks on {w}x{h} in {:.3}s ({tps:.1} ticks/s) [P1={:.3} P2={:.3} P3={:.3} P4={:.3} P5={:.3} P6={:.3} ms/t]",
        elapsed.as_secs_f64(),
        p1 as f64 / d,
        p2 as f64 / d,
        p3 as f64 / d,
        p4 as f64 / d,
        p5 as f64 / d,
        p6 as f64 / d
    );
    drop(engine);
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
            id: i + 1,
            user_id: None,
            rooms: sub_rooms,
            tx,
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
        });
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
    let mut engine = TickEngine::new(util::sys::physical_cores(), None);
    engine.publish_view = false;
    let ticks = 100u64;
    let t0 = Instant::now();
    for _ in 0..ticks {
        let _ = engine.step(&mut world, Vec::new(), |w, job| {
            let mut r = NativeBotRunner::new(StarterNativeBot);
            r.run(w, job)
        });
    }
    let elapsed = t0.elapsed();
    let ms_per_tick = elapsed.as_secs_f64() * 1000.0 / ticks as f64;
    println!(
        "world_65k: {} rooms, {ticks} idle ticks in {:.3}s ({ms_per_tick:.3} ms/tick)",
        world.meta.len(),
        elapsed.as_secs_f64()
    );
    drop(engine);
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
    code.insert("main".into(), bot_src.clone());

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
        user.code_modules.insert("main".into(), bot_src.clone());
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
    user.code_modules.insert("main".into(), bot_src.clone());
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
    code.insert("main".into(), bot_src);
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
                for m in intents.objects.values() {
                    for k in m.keys() {
                        *ic.entry(k.clone()).or_insert(0) += 1;
                    }
                }
                for m in intents.rooms.values() {
                    for k in m.keys() {
                        *ic.entry(format!("room:{k}")).or_insert(0) += 1;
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

fn handle_conn(mut stream: TcpStream, state: Arc<Mutex<AppState>>) {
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
        let sub_id = {
            let mut g = state.lock().unwrap();
            let id = g.next_sub_id;
            g.next_sub_id += 1;
            g.broadcaster.add_subscriber(Subscriber {
                id,
                user_id: None,
                rooms: HashSet::new(),
                tx,
            });
            id
        };
        let mut writer = stream.try_clone().expect("clone ws stream");
        let w_handle = thread::spawn(move || {
            while let Ok(msg) = rx.recv() {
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
                    let _ = t;
                }
                _ => {}
            }
        }
        state.lock().unwrap().broadcaster.remove_subscriber(sub_id);
        let _ = w_handle.join();
        return;
    }

    let resp = route_http(&req, &state);
    let _ = resp.write_to(&mut stream, false);
    let _ = stream.flush();
}

fn route_http(req: &HttpRequest, state: &Arc<Mutex<AppState>>) -> HttpResponse {
    if req.method == "OPTIONS" {
        return HttpResponse::empty(204);
    }
    if req.path == "/greeting" || req.path == "/cli" {
        let cli_cfg = state.lock().unwrap().cli_cfg.clone();
        return backend::cli::handle_http_cli(&cli_cfg, req, |cmd| eval_cli_command(state, cmd));
    }
    if req.path == "/socket/info" {
        return HttpResponse::json(200, sockjs::info_json());
    }
    if let Some(resp) = {
        let g = state.lock().unwrap();
        backend::routes::handle_common_routes_with_shards(&g.world, req, &g.shards)
    } {
        return resp;
    }
    let body_json = std::str::from_utf8(&req.body)
        .ok()
        .and_then(|s| util::json::parse(s).ok());

    match req.path.as_str() {
        "/api/version" => HttpResponse::json(
            200,
            r#"{"ok":1,"protocol":14,"useNativeAuth":false,"serverData":{"shards":["shard0"],"welcomeText":"krebs-rs"}}"#,
        ),
        "/api/game/time" => {
            let gt = state.lock().unwrap().world.game_time();
            HttpResponse::json(200, format!(r#"{{"ok":1,"time":{gt}}}"#))
        }
        "/api/game/rooms" => {
            let names: Vec<String> = state.lock().unwrap().world.meta.names.clone();
            let list = names
                .iter()
                .map(|n| format!(r#""{n}""#))
                .collect::<Vec<_>>()
                .join(",");
            HttpResponse::json(200, format!(r#"{{"ok":1,"rooms":[{list}]}}"#))
        }
        "/api/register/submit" => {
            let Some(j) = body_json else {
                return HttpResponse::json(400, r#"{"error":"invalid json"}"#);
            };
            let username = j.get("username").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let password = j.get("password").and_then(|v| v.as_str()).unwrap_or("");
            if username.is_empty() || password.is_empty() {
                return HttpResponse::json(400, r#"{"error":"missing username or password"}"#);
            }
            let mut g = state.lock().unwrap();
            let uid = g.world.ids.next_id().to_string();
            let now = g.world.policy.vclock.now_ms();
            let mut user = UserState::new(uid.clone(), username, 20, now);
            user.auth.password_salt = Some(uid.clone());
            user.auth.password_algo = Some("pbkdf2-sha256".into());
            user.auth.password_hash = Some(auth::hash_password_sha256(password, &uid, 4096));
            g.world.users.insert(uid.clone(), user);
            let tok = auth::issue_token(&g.secret, &uid, now / 1000);
            HttpResponse::json(200, format!(r#"{{"ok":1,"token":"{tok}"}}"#))
        }
        "/api/auth/signin" => {
            let Some(j) = body_json else {
                return HttpResponse::json(400, r#"{"error":"invalid json"}"#);
            };
            let email = j.get("email").and_then(|v| v.as_str()).unwrap_or("");
            let password = j.get("password").and_then(|v| v.as_str()).unwrap_or("");
            let g = state.lock().unwrap();
            let found = g
                .world
                .users
                .values()
                .find(|u| u.username == email || u.email.as_deref() == Some(email));
            if let Some(u) = found {
                if let (Some(salt), Some(algo), Some(hash)) = (
                    u.auth.password_salt.as_deref(),
                    u.auth.password_algo.as_deref(),
                    u.auth.password_hash.as_deref(),
                ) {
                    if auth::verify_password(password, salt, algo, hash, 4096) {
                        let tok = auth::issue_token(
                            &g.secret,
                            &u.id,
                            g.world.policy.vclock.now_ms() / 1000,
                        );
                        return HttpResponse::json(200, format!(r#"{{"ok":1,"token":"{tok}"}}"#));
                    }
                }
            }
            HttpResponse::json(401, r#"{"error":"invalid credentials"}"#)
        }
        "/api/game/place-spawn" => {
            let Some(j) = body_json else {
                return HttpResponse::json(400, r#"{"error":"invalid json"}"#);
            };
            let room = j.get("room").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let x = j.get("x").and_then(|v| v.as_f64()).unwrap_or(25.0);
            let y = j.get("y").and_then(|v| v.as_f64()).unwrap_or(25.0);
            let name = j.get("name").and_then(|v| v.as_str()).unwrap_or("Spawn1").to_string();
            let mut g = state.lock().unwrap();
            let Some(uid) = g.world.users.keys().next().cloned() else {
                return HttpResponse::json(401, r#"{"error":"no user"}"#);
            };
            let Some(prev) = g.world.rooms.get(&room).cloned() else {
                return HttpResponse::json(404, r#"{"error":"room not found"}"#);
            };
            let mut docs = prev.objects.clone();
            for d in &mut docs {
                if d.get("type").and_then(Val::as_str) == Some("controller") {
                    let mut o = d.obj.clone();
                    o.set(atom!("user"), Val::str(uid.as_str()));
                    o.set(atom!("level"), Val::Num(1.0));
                    o.set(atom!("progress"), Val::Num(0.0));
                    o.set(atom!("downgradeTime"), Val::Num(20_000.0));
                    *d = Doc::new(d.seq, o);
                }
            }
            let sid = g.world.ids.next_id();
            let sseq = g.world.ids.next_seq();
            let mut sp = Obj::new();
            sp.set(atom!("_id"), Val::str(sid.as_str()));
            sp.set(atom!("type"), Val::str("spawn"));
            sp.set(atom!("name"), Val::str(name.as_str()));
            sp.set(atom!("user"), Val::str(uid.as_str()));
            sp.set(atom!("room"), Val::str(room.as_str()));
            sp.set(atom!("x"), Val::Num(x));
            sp.set(atom!("y"), Val::Num(y));
            sp.set(atom!("hits"), Val::Num(5000.0));
            sp.set(atom!("hitsMax"), Val::Num(5000.0));
            let mut store = Obj::new();
            store.set(atom!("energy"), Val::Num(300.0));
            sp.set(atom!("store"), Val::Obj(store));
            let mut cap = Obj::new();
            cap.set(atom!("energy"), Val::Num(300.0));
            sp.set(atom!("storeCapacityResource"), Val::Obj(cap));
            docs.push(Doc::new(sseq, sp));
            g.world.index.object_room.insert(sid.to_string(), room.clone());
            g.world.index.presence.entry(uid).or_default().insert(room.clone());
            g.world.rooms.insert(room.clone(), Arc::new(RoomSnapshot::new(room, docs)));
            let _ = g.world.publish_view();
            HttpResponse::json(200, r#"{"ok":1}"#)
        }
        _ => {
            if req.method == "GET" {
                let cdir = state.lock().unwrap().client_dir.clone();
                if let Some(dir) = cdir {
                    if let Some(resp) = serve_client_static(&dir, &req.path) {
                        return resp;
                    }
                }
            }
            HttpResponse::json(404, r#"{"error":"not found"}"#)
        }
    }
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
