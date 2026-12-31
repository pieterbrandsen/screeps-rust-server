//! The whole program, started and stopped as its users do.
//!
//! Needs the game's own JavaScript, see `BUNDLE`.
#![cfg(all(feature = "v8-runtime", unix))]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use util::json::{self, Json};

const BUNDLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../runtime/js/api_bundle.js");
const PATIENCE: Duration = Duration::from_secs(30);

/// A folder for one test, gone at its end.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("krebs-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("data")).unwrap();
        Self(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Server {
    child: Child,
    http: u16,
    cli: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn wait_for<T>(what: &str, mut done: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = done() {
            return found;
        }
        assert!(start.elapsed() < PATIENCE, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl Server {
    /// `save_seconds` is 0 to save only when asked and at the end.
    fn start(dir: &Path, save_seconds: u64) -> Self {
        let (http, cli) = (free_port(), free_port());
        let config = dir.join("krebs.json");
        let data = dir.join("data").display().to_string();
        let text = format!(
            r#"{{"http":{{"host":"127.0.0.1","port":{http}}},"cli":{{"port":{cli},"http":true}},"data":"{data}",
                "engine":{{"tickRateMs":2,"historyChunkSize":20,"saveSeconds":{save_seconds}}},"runner":{{"threads":2}}}}"#
        );
        std::fs::write(&config, text).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_krebs"))
            .args(["serve", "--config"])
            .arg(&config)
            .env("KREBS_API_BUNDLE", std::env::var("KREBS_API_BUNDLE").unwrap_or_else(|_| BUNDLE.into()))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let server = Self { child, http, cli };
        for port in [http, cli] {
            wait_for("an open port", || TcpStream::connect(("127.0.0.1", port)).ok());
        }
        server
    }

    fn ask(&self, port: u16, method: &str, path: &str, token: &str, body: &str) -> std::io::Result<(u16, String)> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Token: {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply)?;
        let (head, body) = reply.split_once("\r\n\r\n").unwrap_or((&reply, ""));
        let status = head.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        Ok((status, body.trim().to_string()))
    }

    fn api(&self, method: &str, path: &str, token: &str, body: &str) -> (u16, Json) {
        let (status, body) = self.ask(self.http, method, path, token, body).unwrap();
        (status, json::parse(&body).unwrap_or(Json::Str(body)))
    }

    fn console(&self, command: &str) -> std::io::Result<String> {
        self.ask(self.cli, "POST", "/cli", "", command).map(|(_, body)| body)
    }

    fn time(&self) -> u64 {
        self.api("GET", "/api/game/time", "", "").1.get("time").unwrap().as_f64().unwrap() as u64
    }

    /// Stops it as Docker and Ctrl+C do, and waits until it has gone by itself.
    fn stop(mut self) {
        let pid = self.child.id().to_string();
        assert!(Command::new("sh").args(["-c", "kill -TERM $0", &pid]).status().unwrap().success());
        let status = wait_for("the server to stop", || self.child.try_wait().unwrap());
        assert!(status.success(), "{status}");
    }
}

fn token_of(answer: &Json) -> String {
    answer.get("token").and_then(Json::as_str).unwrap_or_else(|| panic!("no token in {answer:?}")).to_string()
}

/// Each request runs on a thread of its own, and all of them run V8.
#[test]
fn every_console_request_is_answered_not_only_the_first() {
    let dir = Folder::new("console");
    let mut server = Server::start(&dir.0, 0);
    for request in 1..=5 {
        let reply = server.console("storage.db.users.count({})");
        assert!(server.child.try_wait().unwrap().is_none(), "the server died on request {request}");
        let reply = reply.unwrap_or_else(|e| panic!("request {request}: {e}"));
        assert!(reply.parse::<u32>().is_ok(), "request {request} was answered with {reply:?}");
    }
}

#[test]
fn a_stopped_server_goes_on_where_it_was() {
    let dir = Folder::new("restart");
    let server = Server::start(&dir.0, 0);
    let account = r#"{"username":"alice","password":"secret","email":"alice"}"#;
    let (status, answer) = server.api("POST", "/api/register/submit", "", account);
    assert_eq!(status, 200, "{answer:?}");
    let token = token_of(&answer);
    let code = r#"{"branch":"default","modules":{"main":"Memory.ticks = (Memory.ticks || 0) + 1"}}"#;
    assert_eq!(server.api("POST", "/api/user/code", &token, code).0, 200);
    // One free tile is enough.
    let (_, rooms) = server.api("GET", "/api/game/rooms", "", "");
    let rooms: Vec<&str> = rooms.get("rooms").unwrap().as_arr().unwrap().iter().filter_map(Json::as_str).collect();
    let tiles = rooms.iter().flat_map(|room| (20..30).map(move |x| format!(r#"{{"room":"{room}","x":{x},"y":22}}"#)));
    let spawn = tiles.into_iter().find(|body| server.api("POST", "/api/game/place-spawn", &token, body).0 == 200);
    let room = json::parse(&spawn.expect("no place for a spawn")).unwrap().get("room").unwrap().as_str().unwrap().to_string();
    let base = server.time() / 20 * 20 + 20;
    let history = |server: &Server, base: u64| server.api("GET", &format!("/room-history?room={room}&time={base}"), "", "");
    let of_first = wait_for("the first history", || Some(history(&server, base)).filter(|(status, _)| *status == 200)).1;
    let stopped_after = server.time();
    server.stop();

    let server = Server::start(&dir.0, 0);
    let started_at = server.time();
    assert!(started_at >= stopped_after, "tick {started_at} after {stopped_after}");
    // Nobody has to sign in again.
    assert_eq!(server.api("GET", "/api/user/code", &token, "").0, 200);
    assert_eq!(server.api("GET", "/api/user/code", &format!("{token}x"), "").0, 401);
    let login = r#"{"email":"alice","password":"secret"}"#;
    let (status, answer) = server.api("POST", "/api/auth/signin", "", login);
    assert_eq!(status, 200, "{answer:?}");
    let (_, saved) = server.api("GET", "/api/user/code", &token_of(&answer), "");
    assert_eq!(saved.get("modules").and_then(|m| m.get("main")).and_then(Json::as_str), Some("Memory.ticks = (Memory.ticks || 0) + 1"));
    assert_eq!(history(&server, base).1, of_first);

    // Every window from the first to the latest is there and starts with the whole room, also the
    // one in which the server was away.
    wait_for("more ticks", || (server.time() > started_at + 40).then_some(()));
    for base in (base..=started_at / 20 * 20).step_by(20) {
        let (status, chunk) = wait_for("history", || Some(history(&server, base)).filter(|(status, _)| *status != 425));
        assert_eq!(status, 200, "history of {base}: {chunk:?}");
        let ticks = chunk.get("ticks").and_then(Json::as_obj).unwrap();
        assert_eq!(ticks[0].0, base.to_string());
        let kinds: Vec<&str> = ticks[0].1.as_obj().unwrap().iter().filter_map(|(_, o)| o.get("type")?.as_str()).collect();
        for kind in ["controller", "source", "spawn"] {
            assert!(kinds.contains(&kind), "no {kind} in {kinds:?} of {base}");
        }
    }
}

#[test]
fn a_killed_server_goes_on_from_its_last_save() {
    let dir = Folder::new("killed");
    let server = Server::start(&dir.0, 0);
    wait_for("some ticks", || (server.time() > 50).then_some(()));
    let asked_at = server.time();
    assert_eq!(server.console("system.save()").unwrap(), "OK");
    wait_for("the save", || dir.0.join("data/world.bin").exists().then_some(()));
    drop(server);

    let server = Server::start(&dir.0, 1);
    assert!(server.time() >= asked_at);
    // This one saves by itself.
    let before = std::fs::metadata(dir.0.join("data/world.bin")).unwrap().modified().unwrap();
    let is_newer = || std::fs::metadata(dir.0.join("data/world.bin")).ok()?.modified().ok().filter(|t| *t > before);
    wait_for("a save by itself", is_newer);
}

/// A player's client on the game's socket.
struct Client(TcpStream);

impl Client {
    fn new(server: &Server, token: &str, channels: &[String]) -> Self {
        let mut stream = TcpStream::connect(("127.0.0.1", server.http)).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        let ask = "GET /socket/websocket HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
        stream.write_all(ask.as_bytes()).unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let mut client = Self(stream);
        client.say(&format!("auth {token}"));
        for channel in channels {
            client.say(&format!("subscribe {channel}"));
        }
        client
    }

    fn say(&mut self, line: &str) {
        // A mask of zeros leaves the text as it is.
        let mut frame = vec![0x81, 0x80 | 126, (line.len() >> 8) as u8, line.len() as u8, 0, 0, 0, 0];
        frame.extend(line.as_bytes());
        self.0.write_all(&frame).unwrap();
    }

    fn hear(&mut self) -> String {
        let mut head = [0u8; 2];
        self.0.read_exact(&mut head).unwrap();
        let mut long = [0u8; 8];
        let len = match head[1] & 127 {
            126 => {
                self.0.read_exact(&mut long[6..]).unwrap();
                u64::from_be_bytes(long)
            }
            127 => {
                self.0.read_exact(&mut long).unwrap();
                u64::from_be_bytes(long)
            }
            short => short as u64,
        };
        let mut body = vec![0; len as usize];
        self.0.read_exact(&mut body).unwrap();
        String::from_utf8_lossy(&body).into_owned()
    }

    /// What the next messages on one channel say, as many as are asked for.
    fn hear_on(&mut self, channel: &str, count: usize) -> Vec<Json> {
        let start = Instant::now();
        let mut found = Vec::new();
        while found.len() < count {
            assert!(start.elapsed() < PATIENCE, "waited too long for {channel}, got {found:?}");
            let Ok(Json::Arr(message)) = json::parse(&self.hear()) else { continue };
            if message[0].as_str() == Some(channel) {
                found.push(message[1].clone());
            }
        }
        found
    }
}

#[test]
fn a_client_gets_what_its_own_bot_draws_and_nobody_elses() {
    let dir = Folder::new("drawings");
    let server = Server::start(&dir.0, 0);
    let (_, rooms) = server.api("GET", "/api/game/rooms", "", "");
    let rooms: Vec<&str> = rooms.get("rooms").unwrap().as_arr().unwrap().iter().filter_map(Json::as_str).collect();
    let tiles: Vec<_> = rooms.iter().flat_map(|room| (20..30).map(move |x| format!(r#"{{"room":"{room}","x":{x},"y":22}}"#))).collect();
    let player = |name: &str| {
        let account = format!(r#"{{"username":"{name}","password":"secret","email":"{name}"}}"#);
        let token = token_of(&server.api("POST", "/api/register/submit", "", &account).1);
        let main = format!(
            "new RoomVisual().text('{name} all', 1, 1); for (const n in Game.rooms) Game.rooms[n].visual.text('{name} ' + Game.time, 2, 2); Game.map.visual.text('{name} map', new RoomPosition(3, 3, '{}'));",
            rooms[0]
        );
        let code = json::parse(&format!(r#"{{"branch":"default","modules":{{"main":"{main}"}}}}"#)).unwrap().to_json_string();
        assert_eq!(server.api("POST", "/api/user/code", &token, &code).0, 200);
        let spawn = tiles.iter().find(|body| server.api("POST", "/api/game/place-spawn", &token, body).0 == 200);
        let room = json::parse(spawn.expect("no place for a spawn")).unwrap().get("room").unwrap().as_str().unwrap().to_string();
        let (_, me) = server.api("GET", "/api/auth/me", &token, "");
        (token, me.get("_id").unwrap().as_str().unwrap().to_string(), room)
    };
    let (alice, bob) = (player("alice"), player("bob"));
    let map = |id: &str| format!("mapVisual:{id}");
    let room = format!("room:{}", alice.2);
    let follow = |who: &(String, String, String)| Client::new(&server, &who.0, &[room.clone(), map(&alice.1), map(&bob.1)]);
    let (mut of_alice, mut of_bob) = (follow(&alice), follow(&bob));

    let drawn = |messages: &[Json]| -> Vec<String> {
        messages.iter().filter_map(|m| m.get("visual")?.as_str().map(String::from)).collect()
    };
    let has = |texts: &[String], part: &str| texts.iter().any(|t| t.contains(part));
    let messages = of_alice.hear_on(&room, 200);
    let texts = drawn(&messages);
    assert!(has(&texts, r#"{"t":"t","text":"alice all","x":1,"y":1}"#), "{:?}", messages.last());
    assert!(!has(&texts, "bob"));
    // The time in the drawing is the tick the bot saw; the message comes with the one after it.
    let of_tick = |m: &Json| {
        let time = m.get("gameTime")?.as_f64()?;
        m.get("visual")?.as_str()?.contains(&format!(r#""text":"alice {}""#, time - 1.0)).then_some(())
    };
    assert!(messages.iter().any(|m| of_tick(m).is_some()), "{:?}", messages.last());
    let told: Vec<Json> = of_alice.hear_on(&map(&alice.1), 20);
    assert!(told.iter().any(|m| m.as_str().is_some_and(|t| t.contains("alice map") && !t.contains("bob"))), "{told:?}");

    let texts = drawn(&of_bob.hear_on(&room, 200));
    assert!(has(&texts, "bob all") && !has(&texts, "alice"), "{:?}", texts.last());
    assert!(of_bob.hear_on(&map(&bob.1), 20).iter().any(|m| m.as_str().is_some_and(|t| t.contains("bob map"))));
}
