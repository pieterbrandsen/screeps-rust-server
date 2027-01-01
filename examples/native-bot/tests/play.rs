//! The example's own server, in which its bot plays next to a player with JavaScript.
//!
//! Needs the game's own JavaScript, see `BUNDLE`.
#![cfg(unix)]

use server::util::json::{self, Json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BUNDLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/runtime/js/api_bundle.js");
const COUNTER: &str = "module.exports.loop = () => { Memory.ticks = (Memory.ticks || 0) + 1; };";

/// A folder for one test, gone at its end.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("krebs-native-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("data")).unwrap();
        Self(dir)
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.0.join("log")).unwrap()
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
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_for<T>(what: &str, mut done: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = done() {
            return found;
        }
        assert!(start.elapsed() < Duration::from_secs(40), "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Player<'a> {
    server: &'a Server,
    token: String,
}

impl Server {
    /// `native_bots` is what the settings say under that name. What the server complains about goes into the log.
    fn spawn(dir: &Folder, native_bots: &str) -> Self {
        let port = || TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (http, cli, data) = (port(), port(), dir.0.join("data").display().to_string());
        let config = dir.0.join("krebs.json");
        let text = format!(
            r#"{{"http":{{"host":"127.0.0.1","port":{http}}},"cli":{{"port":{cli},"http":true}},"data":"{data}",
                "engine":{{"tickRateMs":2,"saveSeconds":0}},"runner":{{"threads":2,"nativeBots":{native_bots}}}}}"#
        );
        std::fs::write(&config, text).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_native-bot"))
            .args(["serve", "--config"])
            .arg(&config)
            .env("KREBS_API_BUNDLE", std::env::var("KREBS_API_BUNDLE").unwrap_or_else(|_| BUNDLE.into()))
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.0.join("log")).unwrap())
            .spawn()
            .unwrap();
        Self { child, http }
    }

    fn start(dir: &Folder, native_bots: &str) -> Self {
        let server = Self::spawn(dir, native_bots);
        wait_for("an open port", || TcpStream::connect(("127.0.0.1", server.http)).ok());
        server
    }

    fn api(&self, method: &str, path: &str, token: &str, body: &str) -> Json {
        let mut stream = TcpStream::connect(("127.0.0.1", self.http)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Token: {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        json::parse(reply.split_once("\r\n\r\n").unwrap().1.trim()).unwrap_or(Json::Null)
    }

    /// A player with a spawn, and with code when they have any.
    fn join(&self, name: &str, code: Option<&str>) -> Player<'_> {
        let account = format!(r#"{{"username":"{name}","password":"secret","email":"{name}"}}"#);
        let answer = self.api("POST", "/api/register/submit", "", &account);
        let token = answer.get("token").and_then(Json::as_str).expect("a token").to_string();
        let player = Player { server: self, token };
        if let Some(code) = code {
            player.upload(code);
        }
        let rooms = self.api("GET", "/api/game/rooms", "", "");
        let rooms = rooms.get("rooms").unwrap().as_arr().unwrap().iter().filter_map(Json::as_str);
        let mut tiles = rooms.flat_map(|room| (20..30).map(move |x| format!(r#"{{"room":"{room}","x":{x},"y":22}}"#)));
        let is_free = |tile: &String| self.api("POST", "/api/game/place-spawn", &player.token, tile).get("ok").is_some();
        tiles.find(is_free).expect("no place for a spawn");
        player
    }

    /// Stops it as Docker and Ctrl+C do.
    fn stop(mut self) {
        assert!(Command::new("kill").arg(self.child.id().to_string()).status().unwrap().success());
        assert!(wait_for("the server to stop", || self.child.try_wait().unwrap()).success());
    }
}

impl Player<'_> {
    fn upload(&self, code: &str) {
        let answer = self.server.api("POST", "/api/user/code", &self.token, &format!(r#"{{"branch":"default","modules":{{"main":"{code}"}}}}"#));
        assert!(answer.get("ok").is_some(), "{answer:?}");
    }

    fn memory(&self, key: &str) -> f64 {
        let answer = self.server.api("GET", &format!("/api/user/memory?path={key}"), &self.token, "");
        let Some(packed) = answer.get("data").and_then(Json::as_str).and_then(|d| d.strip_prefix("gz:")) else { return 0.0 };
        let text = server::util::deflate::gzip_decompress(&server::util::base64::decode(packed).unwrap()).unwrap();
        String::from_utf8(text).unwrap().parse().unwrap_or(0.0)
    }

    fn diary(&self) -> String {
        let answer = self.server.api("GET", "/api/user/memory-segment?segment=1", &self.token, "");
        answer.get("data").and_then(Json::as_str).unwrap_or_default().to_string()
    }

    fn say(&self, command: &str) {
        let answer = self.server.api("POST", "/api/user/console", &self.token, &format!(r#"{{"expression":"{command}"}}"#));
        assert!(answer.get("ok").is_some(), "{answer:?}");
    }

    fn plays_on(&self, ticks: f64) -> f64 {
        let until = self.memory("ticks") + ticks;
        wait_for("more ticks", || Some(self.memory("ticks")).filter(|n| *n >= until))
    }
}

const ALICE: &str = r#"{"alice":"example"}"#;

#[test]
fn the_bot_plays_next_to_javascript_through_a_panic_and_a_restart_and_hands_its_memory_over() {
    if !server::runtime::HAS_V8 {
        return;
    }
    let dir = Folder::new("play");
    let server = Server::start(&dir, ALICE);
    let (alice, bob) = (server.join("alice", None), server.join("bob", Some(COUNTER)));
    alice.plays_on(300.0);
    bob.plays_on(100.0);
    assert_eq!(alice.memory("starts"), 1.0);
    alice.say("note dear diary");
    wait_for("the note", || (alice.diary() == "dear diary").then_some(()));

    // The game goes on for both, and the bot with what it had saved.
    alice.say("panic");
    wait_for("a new start", || (alice.memory("starts") == 2.0).then_some(()));
    let of_alice = alice.plays_on(300.0);
    let of_bob = bob.plays_on(300.0);
    assert!(dir.log().contains("as you wish"), "{}", dir.log());
    let tokens = (alice.token.clone(), bob.token.clone());
    server.stop();

    let server = Server::start(&dir, ALICE);
    let (alice, bob) = (Player { server: &server, token: tokens.0 }, Player { server: &server, token: tokens.1 });
    wait_for("the start after the restart", || (alice.memory("starts") == 3.0).then_some(()));
    assert!(alice.memory("ticks") >= of_alice && bob.memory("ticks") >= of_bob);
    assert_eq!(alice.diary(), "dear diary");
    alice.plays_on(300.0);
    bob.plays_on(100.0);

    // Memory that was written from outside is where the bot goes on.
    assert!(server.api("POST", "/api/user/memory", &alice.token, r#"{"path":"ticks","value":1000000}"#).get("ok").is_some());
    assert!(alice.plays_on(100.0) > 1_000_000.0);
    // The player goes on in JavaScript, with the same memory.
    alice.upload(COUNTER);
    let token = alice.token.clone();
    server.stop();
    let server = Server::start(&dir, "{}");
    let alice = Player { server: &server, token };
    assert!(alice.plays_on(100.0) > 1_000_100.0);
    assert_eq!(alice.memory("starts"), 3.0, "it is the code that counts now");
}

#[test]
fn a_bot_that_hangs_is_named_in_the_log() {
    if !server::runtime::HAS_V8 {
        return;
    }
    let dir = Folder::new("hang");
    let server = Server::start(&dir, ALICE);
    let alice = server.join("alice", None);
    alice.plays_on(20.0);
    assert!(!dir.log().contains("busy"), "{}", dir.log());
    alice.say("sleep 7000");
    wait_for("the warning", || dir.log().contains("native bot example of player alice").then_some(()));
    assert!(dir.log().contains("has been busy for"), "{}", dir.log());
    wait_for("its return", || dir.log().contains("came back after 7 s").then_some(()));
    // It pays for the seven seconds out of its bucket, and plays on.
    alice.plays_on(20.0);
}

#[test]
fn a_bot_that_is_not_there_stops_the_start() {
    let dir = Folder::new("unknown");
    let mut server = Server::spawn(&dir, r#"{"alice":"exmaple"}"#);
    let status = wait_for("the end", || server.child.try_wait().unwrap());
    assert!(!status.success());
    let log = dir.log();
    assert!(log.contains("no bot called exmaple, only example, starter"), "{log}");
}
