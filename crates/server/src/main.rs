//! `krebs` CLI entrypoint (`serve`, `new`, `import`, `export`, `user add`, `bench`).

mod bench;
mod cli_server;
mod config;
mod http_server;

use backend::broadcaster::{Broadcaster, TickReport};
use config::{arg_val, load_krebs_config, parse_dims, parse_shards, KrebsConfig};
use engine::mapgen::{generate_world, MapGenOptions};
use engine::policy::Policy;
use engine::tick::{spawn_snapshot_drop_thread, TickEngine};
use engine::world::World;
use runtime::native_starter::StarterNativeBot;
use runtime::{BotRunner, NativeBotRunner};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub struct AppState {
    pub world: World,
    pub secret: Vec<u8>,
    pub broadcaster: Broadcaster,
    pub next_sub_id: u64,
    pub shards: Vec<String>,
    pub cli_cfg: backend::cli::CliConfig,
    pub client_dir: Option<String>,
    pub world_original: Option<String>,
    pub pending_cmds: Vec<engine::world::Command>,
    pub tick_rate_ms: u64,
    pub paused: bool,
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
            bench::cmd_bench(&args[1..]);
        }
        _ => {
            eprintln!("usage: krebs <serve|new|import|export|user|bench> [options]");
            std::process::exit(2);
        }
    }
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

    let gen_default = || -> (World, String) {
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
    let (mut world, world_source) = match cfg.world_original.as_deref() {
        Some(orig) if std::path::Path::new(orig).exists() => {
            match engine::loki::import_db_json(std::path::Path::new(orig)) {
                Ok(w) => (w, format!("imported {orig}")),
                Err(e) => {
                    eprintln!("warning: failed to import {orig}: {e}; generating {w}x{h} world");
                    gen_default()
                }
            }
        }
        _ => gen_default(),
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

    if start_cli_tcp {
        cli_server::spawn_cli_tcp_server(&cli_cfg, state.clone());
    }

    let http_state = state.clone();
    thread::Builder::new()
        .name("http-accept".into())
        .spawn(move || {
            while !util::sys::is_shutdown_requested() {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let st = http_state.clone();
                        thread::spawn(move || http_server::handle_conn(stream, st));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        })
        .expect("spawn http-accept");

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
