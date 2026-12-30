//! The console over HTTP, asked of the real server.
//!
//! Needs the game's own JavaScript, see `BUNDLE`.
#![cfg(feature = "v8-runtime")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BUNDLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../runtime/js/api_bundle.js");

struct Server(Child, std::path::PathBuf);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn post(port: u16, path: &str, token: &str, body: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    write!(stream, "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Token: {token}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply.split_once("\r\n\r\n").map_or("", |(_, body)| body).trim().to_string())
}

fn ask(port: u16) -> std::io::Result<String> {
    post(port, "/cli", "", "storage.db.users.count({})")
}

/// A server of its own for the test called `name`, with its HTTP and console ports.
fn start(name: &str) -> (Server, u16, u16) {
    let dir = std::env::temp_dir().join(format!("krebs-{name}-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("data")).unwrap();
    let (http, cli) = (free_port(), free_port());
    let config = dir.join("krebs.json");
    let data = dir.join("data").display().to_string().replace('\\', "/");
    std::fs::write(
        &config,
        format!(
            r#"{{"http":{{"host":"127.0.0.1","port":{http}}},"cli":{{"host":"127.0.0.1","port":{cli},"http":true}},"data":"{data}","auth":{{"steam":"off"}}}}"#
        ),
    )
    .unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_krebs"))
        .args(["serve", "--config"])
        .arg(&config)
        .env("KREBS_API_BUNDLE", std::env::var("KREBS_API_BUNDLE").unwrap_or_else(|_| BUNDLE.into()))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let server = Server(child, dir);

    let start = Instant::now();
    while TcpStream::connect(("127.0.0.1", cli)).is_err() {
        assert!(start.elapsed() < Duration::from_secs(30), "the console never opened");
        std::thread::sleep(Duration::from_millis(50));
    }
    (server, http, cli)
}

/// Each request runs on a thread of its own, and all of them run V8.
#[test]
fn every_console_request_is_answered_not_only_the_first() {
    let (mut server, _, cli) = start("console");
    for request in 1..=5 {
        let reply = ask(cli);
        assert!(server.0.try_wait().unwrap().is_none(), "the server died on request {request}");
        let reply = reply.unwrap_or_else(|e| panic!("request {request}: {e}"));
        assert!(reply.parse::<u32>().is_ok(), "request {request} was answered with {reply:?}");
    }
}

/// A bot that spawns a creep named after each flag it sees, so the test reads what `Game.flags` held.
const FLAG_WATCHER: &str = "module.exports.loop = () => { for (const f of Object.values(Game.flags)) \
    Game.spawns.Spawn1.spawnCreep([MOVE], [f.name, f.pos.roomName, f.pos.x, f.pos.y, f.color].join('/')); };";

/// A player who plays `code`: their login token, their id and their room.
fn join(http: u16, cli: u16, code: &str) -> (String, String, String) {
    let reply = post(http, "/api/register/submit", "", r#"{"username":"alice","password":"pw"}"#).unwrap();
    let token = reply.split(r#""token":""#).nth(1).and_then(|t| t.split('"').next()).expect("a token").to_string();
    let upload = format!(r#"{{"modules":{{"main":"{}"}}}}"#, code.replace('"', "\\\""));
    assert!(post(http, "/api/user/code", &token, &upload).unwrap().contains(r#""ok":1"#));
    let controllers = post(cli, "/cli", "", r#"storage.db["rooms.objects"].find({type:"controller"}).then(cs => cs.map(c => c.room).join(" "))"#).unwrap();
    for room in controllers.split(' ') {
        for tile in 0..1600 {
            let body = format!(r#"{{"room":"{room}","x":{},"y":{}}}"#, 5 + tile % 40, 5 + tile / 40);
            if post(http, "/api/game/place-spawn", &token, &body).unwrap().contains(r#""ok":1"#) {
                let id = post(cli, "/cli", "", r#"storage.db.users.findOne({username:"alice"}).then(u => u._id)"#).unwrap();
                return (token, id, room.to_string());
            }
        }
    }
    panic!("no room takes a spawn: {controllers}");
}

fn creep_appears(cli: u16, name: &str) {
    let count = format!(r#"storage.db["rooms.objects"].count({{type:"creep",name:"{name}"}})"#);
    let start = Instant::now();
    while post(cli, "/cli", "", &count).unwrap() != "1" {
        assert!(start.elapsed() < Duration::from_secs(20), "the bot never saw {name} in Game.flags");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_flag_placed_through_the_api_reaches_game_flags() {
    let (_server, http, cli) = start("api-flag");
    let (token, _, room) = join(http, cli, FLAG_WATCHER);
    let flag = |x: u32, color: u32| {
        post(http, "/api/game/create-flag", &token, &format!(r#"{{"room":"{room}","x":{x},"y":27,"name":"attack:{room}","color":{color},"secondaryColor":1}}"#)).unwrap()
    };
    let answer = flag(36, 1);
    assert!(answer.contains(r#""ok":1"#), "{answer}");
    creep_appears(cli, &format!("attack:{room}/{room}/36/27/1"));
    // A name exists once, so placing it again moves the flag.
    assert!(flag(12, 3).contains(r#""ok":1"#));
    creep_appears(cli, &format!("attack:{room}/{room}/12/27/3"));
    assert!(flag(50, 1).contains("invalid params"));
    assert!(flag(5, 11).contains("invalid params"));
}

#[test]
fn a_flag_inserted_through_the_console_reaches_game_flags() {
    let (_server, http, cli) = start("console-flag");
    let (_, id, room) = join(http, cli, FLAG_WATCHER);
    let console = |line: &str| post(cli, "/cli", "", line).unwrap();
    let insert = |data: &str| console(&format!(r#"storage.db["rooms.flags"].insert({{user:"{id}",room:"{room}",data:"{data}"}}).then(() => "inserted")"#));
    for data in ["home", "home~2~1~50~12", "home~11~1~11~12"] {
        assert!(insert(data).starts_with("error"), "{data}");
    }
    assert_eq!(insert("home~2~1~11~12"), "inserted");
    creep_appears(cli, &format!("home/{room}/11/12/2"));
    let data = format!(r#"storage.db["rooms.flags"].findOne({{user:"{id}",room:"{room}"}}).then(f => f.data)"#);
    assert_eq!(console(&data), "home~2~1~11~12");
    assert!(insert("more~2~1~11~12").contains("already has a flag record"));
    let update = console(&format!(r#"storage.db["rooms.flags"].update({{user:"{id}"}},{{$set:{{data:""}}}})"#));
    assert!(update.starts_with("error"), "what is not supported says so: {update}");
}
