//! The console over HTTP, asked of the real server.
//!
//! Needs the game's own JavaScript, see `BUNDLE`.
#![cfg(feature = "v8-runtime")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU16, Ordering};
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
    // Each port is given once, or a test that starts next to this one could get it too.
    static NEXT: AtomicU16 = AtomicU16::new(23_000);
    loop {
        let port = NEXT.fetch_add(1, Ordering::Relaxed);
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

fn post(port: u16, path: &str, token: &str, body: &str) -> std::io::Result<String> {
    request(port, "POST", path, token, body)
}

fn get(port: u16, path: &str, token: &str) -> String {
    request(port, "GET", path, token, "").unwrap()
}

fn request(port: u16, method: &str, path: &str, token: &str, body: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    write!(stream, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Token: {token}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())?;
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
    std::fs::create_dir_all(dir.join("data/bots/scout")).unwrap();
    std::fs::write(dir.join("data/bots/scout/main.js"), "let heap = 0; module.exports.loop = () => { Memory.ticks = (Memory.ticks || 0) + 1; Memory.heap = ++heap; };").unwrap();
    std::fs::write(dir.join("data/ucs.json"), r#"{"shardName":"lane","gclToCPU":{"maxCPU":100,"baseCPU":20,"stepCPU":10}}"#).unwrap();
    start_in(dir)
}

fn start_in(dir: std::path::PathBuf) -> (Server, u16, u16) {
    start_with(dir, "")
}

/// `more` is put in the settings file.
fn start_with(dir: std::path::PathBuf, more: &str) -> (Server, u16, u16) {
    let (http, cli) = (free_port(), free_port());
    let config = dir.join("krebs.json");
    let data = dir.join("data").display().to_string().replace('\\', "/");
    std::fs::write(
        &config,
        format!(
            r#"{{"http":{{"host":"127.0.0.1","port":{http}}},"cli":{{"host":"127.0.0.1","port":{cli},"http":true}},"data":"{data}","auth":{{"steam":"off"}}{more}}}"#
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
    while [http, cli].iter().any(|port| TcpStream::connect(("127.0.0.1", *port)).is_err()) {
        assert!(start.elapsed() < Duration::from_secs(30), "the server never opened its ports");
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
        assert!(insert(data).starts_with("Error"), "{data}");
    }
    assert_eq!(insert("home~2~1~11~12"), "inserted");
    creep_appears(cli, &format!("home/{room}/11/12/2"));
    let data = format!(r#"storage.db["rooms.flags"].findOne({{user:"{id}",room:"{room}"}}).then(f => f.data)"#);
    assert_eq!(console(&data), "home~2~1~11~12");
    assert_eq!(insert("more~3~1~21~12"), "inserted");
    creep_appears(cli, &format!("more/{room}/21/12/3"));
    creep_appears(cli, &format!("home/{room}/11/12/2"));
    let update = format!(r#"storage.db["rooms.flags"].update({{user:"{id}"}},{{$set:{{data:"last~4~1~31~12"}}}}).then(() => "updated")"#);
    assert_eq!(console(&update), "updated");
    assert_eq!(console(&data), "last~4~1~31~12");
}

fn say(cli: u16, line: &str) -> String {
    post(cli, "/cli", "", line).unwrap()
}

fn tick(cli: u16) -> u64 {
    let time = say(cli, "storage.env.get(storage.env.keys.GAMETIME)");
    time.parse().unwrap_or_else(|_| panic!("no game time: {time}"))
}

fn eventually(what: &str, is_so: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < Duration::from_secs(20), "never: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_paused_game_moves_only_by_the_ticks_asked_for_and_stays_paused_over_a_restart() {
    let (mut server, _, cli) = start("pause");
    say(cli, "system.setTickDuration(1)");
    say(cli, "system.pauseSimulation()");
    let before = tick(cli);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(tick(cli), before);
    // Our lanes pause once more right after it, and still want their ticks.
    say(cli, "system.setTickDuration(200)");
    say(cli, "system.runTicks(5)");
    say(cli, "system.pauseSimulation()");
    eventually("five ticks", || tick(cli) >= before + 5);
    say(cli, "system.setTickDuration(1)");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(tick(cli), before + 5);

    // SIGTERM, as a container is stopped with.
    let stopped = Command::new("kill").arg(server.0.id().to_string()).status();
    assert!(stopped.unwrap().success());
    server.0.wait().unwrap();
    let dir = std::mem::take(&mut server.1);
    let (_server, _, cli) = start_in(dir);
    assert_eq!(tick(cli), before + 5);
    assert_eq!(say(cli, "storage.env.get(storage.env.keys.MAIN_LOOP_PAUSED)"), "1");
    assert_eq!(say(cli, "system.getTickDuration()"), "1");
    say(cli, "system.resumeSimulation()");
    eventually("the game goes on", || tick(cli) > before + 50);
}

#[test]
fn a_bot_is_spawned_by_the_console_and_its_memory_read_and_written() {
    let (_server, http, cli) = start("bot");
    let rooms = say(cli, r#"storage.db["rooms.objects"].find({type:"controller"}).then(cs => cs.map(c => c.room).join(" "))"#);
    let room = rooms.split(' ').next().unwrap();
    let spawned = say(cli, &format!("bots.spawn('scout', '{room}', {{username: 'Scout'}})"));
    assert!(!spawned.to_lowercase().contains("error"), "{spawned}");
    let memory = r#"storage.db.users.findOne({username:"Scout"}).then(u => storage.env.get(storage.env.keys.MEMORY + u._id)).then(m => JSON.parse(m).ticks || 0)"#;
    eventually("the bot counts its ticks", || say(cli, memory).parse::<f64>().is_ok_and(|n| n > 2.0));
    // One more level of CPU than the least, by the rules of the lane.
    assert_eq!(say(cli, r#"storage.db.users.findOne({username:"Scout"}).then(u => u.cpu)"#), "30");

    // The running bot takes over what was written from outside.
    say(cli, r#"storage.db.users.findOne({username:"Scout"}).then(u => storage.env.set(storage.env.keys.MEMORY + u._id, '{"ticks":100000,"kept":7}'))"#);
    eventually("the bot counts on from there", || say(cli, memory).parse::<f64>().is_ok_and(|n| n > 100_000.0));

    let token = say(cli, r#"auth.createAuthToken("Scout")"#);
    assert_eq!(token.len(), 36, "{token}");
    assert_eq!(get(http, "/api/user/memory?path=nothing.here", &token), r#"{"ok":1,"data":"Incorrect memory path"}"#);
    let kept = get(http, "/api/user/memory?path=kept", &token);
    let packed = kept.split("gz:").nth(1).and_then(|t| t.split('"').next()).expect(&kept);
    assert_eq!(util::deflate::gzip_decompress(&util::base64::decode(packed).unwrap()).unwrap(), b"7");
    let set = r#"storage.db.users.findOne({username:"Scout"}).then(u => storage.env.get(storage.env.keys.MEMORY + u._id)).then(m => m)"#;
    assert!(say(cli, set).contains("ticks"));
    assert_eq!(post(http, "/api/user/memory", &token, r#"{"path":"flag","value":5}"#).unwrap(), r#"{"ok":1}"#);
    eventually("the API's value is in Memory", || say(cli, set).contains(r#""flag":5"#));

    // A player's console command runs in the bot, and a halt starts it afresh.
    assert_eq!(post(http, "/api/user/console", &token, r#"{"expression":"RawMemory.segments[3] = 'said'"}"#).unwrap(), r#"{"ok":1}"#);
    eventually("the command ran", || get(http, "/api/user/memory-segment?segment=3", &token).contains("said"));
    let heap = || say(cli, &memory.replace("ticks", "heap")).parse::<f64>().unwrap();
    let before = heap();
    say(cli, r#"storage.db.users.findOne({username:"Scout"}).then(u => storage.db["users.console"].insert({user:u._id, expression:"Game.cpu.halt()", hidden:false}))"#);
    eventually("the halt starts the bot afresh", || (1.0..before).contains(&heap()));
    let before = heap();
    eventually("the bot runs on", || heap() > before + 5.0);
    say(cli, r#"storage.db.users.findOne({username:"Scout"}).then(u => storage.db["users.code"].update({user:u._id}, {$set:{timestamp: 5}}))"#);
    let before = before + 5.0;
    eventually("the same code with a new timestamp starts it afresh too", || (1.0..before).contains(&heap()));

    let objects = get(http, &format!("/api/game/room-objects?room={room}"), "");
    assert!(objects.contains(r#""type":"spawn""#) && objects.contains(r#""username":"Scout""#), "{objects}");
    let stats = post(http, "/api/game/map-stats", &token, &format!(r#"{{"rooms":["{room}"],"statName":"owner0"}}"#)).unwrap();
    assert!(stats.contains(r#""own":{"user":""#), "{stats}");
    assert!(get(http, "/api/user/find?username=scout", "").contains(r#""username":"Scout""#));
    assert!(get(http, "/api/version", "").contains(r#""shards":["lane"]"#));
}

#[test]
fn a_password_set_by_the_console_signs_in_also_by_query() {
    let (_server, http, cli) = start("password");
    let hash = util::hmac::to_hex(&util::hmac::pbkdf2_hmac_sha256(b"p w", b"salt", 25_000, 512));
    say(cli, r#"storage.db.users.insert({username:"tracker",cpu:0,active:0})"#);
    let set = format!(r#"storage.db.users.update({{username:"tracker"}},{{$set:{{password:"{hash}",salt:"salt"}}}}).then(() => "set")"#);
    assert_eq!(say(cli, &set), "set");
    assert!(post(http, "/api/auth/signin?email=tracker&password=p%20w", "", "").unwrap().contains("token"));
    assert!(post(http, "/api/auth/signin", "", r#"{"email":"tracker","password":"p w"}"#).unwrap().contains("token"));
    assert!(post(http, "/api/auth/signin?email=tracker&password=other", "", "").unwrap().contains("error"));
}

#[test]
fn a_change_that_is_refused_does_not_lose_the_object() {
    let (_server, http, cli) = start("whole");
    let (_, _, room) = join(http, cli, "module.exports.loop = () => { Memory.x = 1; };");
    let lost = format!(r#"storage.db["rooms.objects"].update({{room:"{room}",type:"spawn"}},{{$set:{{room:"W99N99"}}}})"#);
    assert!(say(cli, &lost).contains("no room W99N99"));
    assert_eq!(say(cli, &format!(r#"storage.db["rooms.objects"].count({{room:"{room}",type:"spawn"}})"#)), "1");
}

#[test]
fn a_bot_reads_what_happened_in_its_room() {
    let (_server, http, cli) = start("events");
    let (_, _, room) = join(http, cli, r#"module.exports.loop = () => { for (const r of Object.values(Game.rooms)) { const log = r.getEventLog(); if (log.length) Memory.log = log; } };"#);
    let creep = format!(
        r#"storage.db.users.findOne({{username:"alice"}}).then(u => storage.db["rooms.objects"].insert({{type:"creep",name:"old",user:u._id,room:"{room}",x:5,y:5,body:[{{type:"move",hits:100}}],hits:100,hitsMax:100,ageTime:1,fatigue:0,spawning:false,store:{{}},storeCapacity:0}}))"#
    );
    say(cli, &creep);
    let log = r#"storage.db.users.findOne({username:"alice"}).then(u => storage.env.get("memory:" + u._id)).then(m => JSON.stringify(JSON.parse(m).log))"#;
    eventually("the bot sees its creep die", || say(cli, log).contains(r#""event":2"#));
}

#[test]
fn the_game_port_does_not_answer_the_console() {
    let (_server, http, cli) = start("ports");
    assert!(ask(cli).unwrap().parse::<u32>().is_ok());
    assert!(ask(http).unwrap().contains("not found"));
    assert!(get(http, "/greeting", "").contains("not found"));
}

#[test]
fn the_console_places_a_stronghold_that_unfolds() {
    let (_server, _, cli) = start("stronghold");
    let count = |kind: &str| say(cli, &format!(r#"storage.db["rooms.objects"].count({{type:"{kind}",strongholdId:{{$ne:null}}}})"#));
    let rooms = say(cli, r#"storage.db["rooms.objects"].find({type:"source"}).then(s => s.map(o => o.room).join(" "))"#);
    let answer = say(cli, &format!("strongholds.spawn('{}', {{templateName:'nonsense'}})", rooms.split(' ').next().unwrap()));
    assert!(answer.contains("invalid template"), "{answer}");
    let room = rooms.split(' ').next().unwrap();
    assert!(say(cli, &format!("strongholds.spawn('{room}', {{x:'20', y:'20'}})")).contains("must be numbers"));
    let is_placed = |room: &str| !say(cli, &format!("strongholds.spawn('{room}', {{templateName:'bunker1', deployTime:5, user:null}})")).contains("rror");
    assert!(rooms.split(' ').any(is_placed), "{rooms}");
    assert_eq!(count("invaderCore"), "1");
    eventually("its towers stand", || count("tower") != "0");
    let core = say(cli, r#"storage.db["rooms.objects"].findOne({type:"invaderCore"}).then(c => c.room)"#);
    assert!(say(cli, &format!("strongholds.spawn('{core}')")).contains("room occupied"));
    // This map is all highway, where no small core settles.
    assert!(say(cli, &format!("strongholds.expand('{core}')")).contains("Could not expand"));
    assert_eq!(count("invaderCore"), "1");
    // Paused, or the job comes round by itself.
    assert_eq!(say(cli, "system.pauseSimulation()"), "OK");
    let left = r#"storage.db["users.power_creeps"].count()"#;
    let old = r#"storage.db.users.insert({_id:"u9",username:"Nine",power:1000}).then(() => storage.db["users.power_creeps"].insert({user:"u9",name:"old",className:"operator",level:0,deleteTime:1})).then(() => "OK")"#;
    assert_eq!((say(cli, old).as_str(), say(cli, left).as_str()), ("OK", "1"));
    assert_eq!(say(cli, "system.runCronjob('deletePowerCreeps')"), "OK");
    assert_eq!(say(cli, left), "0");
    assert!(say(cli, "system.runCronjob('nonsense')").contains("not found"));
}

/// A changed constant is the same for the rules of the game, a player's code and the console.
#[test]
fn a_server_plays_by_the_constants_in_its_settings() {
    let dir = std::env::temp_dir().join(format!("krebs-constants-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("data/bots/scout")).unwrap();
    std::fs::write(
        dir.join("data/bots/scout/main.js"),
        "module.exports.loop = () => { Memory.seen = [CREEP_LIFE_TIME, CONTROLLER_LEVELS[1], CONTROLLER_LEVELS[2], BODYPART_COST.move, \
         typeof __krebs_rules]; Game.spawns.Spawn1.spawnCreep([MOVE], 'a'); Memory.left = Game.creeps.a && Game.creeps.a.ticksToLive; };",
    )
    .unwrap();
    let rules = r#","constants":{"CREEP_LIFE_TIME":70,"CONTROLLER_LEVELS":{"1":50},"BODYPART_COST":{"move":20},"SPAWN_HITS":1234}"#;
    let (_server, http, cli) = start_with(dir, rules);
    let say = |command: &str| post(cli, "/cli", "", command).unwrap();
    say("system.setTickDuration(10)");
    let room = say("storage.db['rooms.objects'].findOne({type: 'controller'}).then(o => o.room)").trim_matches(['\'', '"']).to_string();
    let reply = say(&format!("bots.spawn('scout', '{room}', {{username: 'Scout', x: 25, y: 25}})"));
    assert!(reply.contains("spawned in"), "{reply}");
    let spawn = say("storage.db['rooms.objects'].findOne({type: 'spawn'}).then(o => JSON.stringify([o.hits, o.store.energy]))");
    assert!(spawn.contains("[1234,"), "{spawn}");
    let start = Instant::now();
    loop {
        let memory = say("storage.db.users.findOne({username: 'Scout'}).then(u => storage.env.get(storage.env.keys.MEMORY + u._id))");
        if memory.contains("left") {
            assert!(memory.contains(r#"[70,50,45000,20,"undefined"]"#), "{memory}");
            let left: u32 = memory.split("left\":").nth(1).unwrap().chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap();
            assert!((1..=70).contains(&left), "{memory}");
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "no creep came: {memory}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!request(http, "GET", "/api/version", "", "").unwrap().is_empty());
}
