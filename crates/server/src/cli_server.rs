//! TCP line CLI listener and shared CLI command evaluator.

use crate::AppState;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub fn eval_cli_command(state: &Arc<Mutex<AppState>>, cmd: &str) -> String {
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


pub fn spawn_cli_tcp_server(cli_cfg: &backend::cli::CliConfig, state: Arc<Mutex<AppState>>) {
    let (cli_host, cli_port) = cli_cfg.bind_addr();
    match TcpListener::bind((cli_host, cli_port)) {
        Ok(cli_listener) => {
            cli_listener.set_nonblocking(true).ok();
            println!("krebs CLI listening on tcp://{cli_host}:{cli_port}");
            thread::Builder::new()
                .name("cli-accept".into())
                .spawn(move || {
                    while !util::sys::is_shutdown_requested() {
                        match cli_listener.accept() {
                            Ok((stream, _)) => {
                                let st = state.clone();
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
