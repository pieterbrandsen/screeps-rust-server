//! Replays searches recorded from the official native PathFinder (`tools/pf-gen-fixture.js`) and requires the
//! same path, work, cost, errors, and the same rooms asked for in the same order.

use pathfinder::{pack_terrain_from_row_major, Goal, LiveMatrix, MapPos, PathFinder, PfTerrain, RoomCbResult, SearchError, SearchOptions, WorldPos};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RoomXY {
    x: i32,
    y: i32,
}

#[derive(Clone, Copy)]
struct Pos {
    room: RoomXY,
    x: u8,
    y: u8,
}

fn map(r: RoomXY) -> MapPos {
    MapPos::new((r.x + 128) as u8, (r.y + 128) as u8)
}

fn world(p: Pos) -> WorldPos {
    let at = |room: u8, tile: u8| room as u32 * 50 + tile as u32;
    let room = map(p.room);
    WorldPos::new(at(room.xx, p.x), at(room.yy, p.y))
}

struct World {
    terrain: PfTerrain,
    matrices: Vec<Vec<u8>>,
    profiles: Vec<Profile>,
}

struct Profile {
    has_callback: bool,
    /// The callback writes every matrix in one and the same array.
    is_shared: bool,
    rooms: HashMap<RoomXY, Code>,
}

#[derive(Clone, Copy)]
enum Code {
    Matrix(usize),
    Blocked,
    Throw,
    WrongLength,
}

struct Case {
    line: usize,
    origin: Pos,
    goals: Vec<Goal>,
    opts: SearchOptions,
    profile: usize,
    calls: Vec<RoomXY>,
    expect: Expect,
}

#[derive(Debug, PartialEq)]
enum Expect {
    Ok { ops: u32, cost: u32, incomplete: bool, dirs: String },
    Err(String),
}

fn room(name: &str) -> RoomXY {
    let b = name.as_bytes();
    let split = name[1..].find(|c| c == 'N' || c == 'S').unwrap() + 1;
    let n = |s: &str| s.parse::<i32>().unwrap();
    let x = n(&name[1..split]);
    let y = n(&name[split + 1..]);
    RoomXY { x: if b[0] == b'W' { -x - 1 } else { x }, y: if b[split] == b'N' { -y - 1 } else { y } }
}

fn load_world(dir: &Path) -> World {
    let text = std::fs::read_to_string(dir.join("world.txt")).unwrap();
    let mut w = World { terrain: PfTerrain::new(), matrices: Vec::new(), profiles: Vec::new() };
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut t = line.split(' ');
        match t.next().unwrap() {
            "room" => {
                let r = room(t.next().unwrap());
                let mut tiles = [0u8; 2500];
                for (i, c) in t.next().unwrap().bytes().enumerate() {
                    tiles[i] = c - b'0';
                }
                w.terrain.set_room(map(r), Arc::new(pack_terrain_from_row_major(&tiles)));
            }
            "matrix" => {
                assert_eq!(t.next().unwrap().parse::<usize>().unwrap(), w.matrices.len());
                let hex = t.next().unwrap().as_bytes();
                let m = (0..2500)
                    .map(|i| u8::from_str_radix(std::str::from_utf8(&hex[i * 2..i * 2 + 2]).unwrap(), 16).unwrap())
                    .collect();
                w.matrices.push(m);
            }
            "profile" => {
                assert_eq!(t.next().unwrap().parse::<usize>().unwrap(), w.profiles.len());
                let kind = t.next().unwrap();
                let (has_callback, is_shared) = (kind != "none", kind == "shared");
                let mut rooms = HashMap::new();
                for entry in t.filter(|s| !s.is_empty()) {
                    let (r, c) = entry.split_once('=').unwrap();
                    let code = match c {
                        "F" => Code::Blocked,
                        "T" => Code::Throw,
                        "X" => Code::WrongLength,
                        m => Code::Matrix(m[1..].parse().unwrap()),
                    };
                    rooms.insert(room(r), code);
                }
                w.profiles.push(Profile { has_callback, is_shared, rooms });
            }
            other => panic!("unknown world line {other}"),
        }
    }
    w
}

fn load_cases(dir: &Path) -> Vec<Case> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_str().unwrap().starts_with("cases-"))
        .collect();
    files.sort();
    let mut cases = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for (i, line) in text.lines().enumerate() {
            cases.push(parse_case(i + 1, line));
        }
    }
    cases
}

fn parse_case(line: usize, s: &str) -> Case {
    let mut t = s.split(' ');
    let mut next = || t.next().unwrap();
    fn tag(got: &str, want: &str) {
        assert_eq!(got, want);
    }
    let pos = |r: &str, x: &str, y: &str| Pos { room: room(r), x: x.parse().unwrap(), y: y.parse().unwrap() };
    tag(next(), "O");
    let origin = pos(next(), next(), next());
    tag(next(), "G");
    let n: usize = next().parse().unwrap();
    let goals = (0..n)
        .map(|_| {
            let range = next().parse().unwrap();
            Goal { range, pos: world(pos(next(), next(), next())) }
        })
        .collect();
    tag(next(), "J");
    // What the bot asked for; the server runs the official code that turns it into the options that follow.
    for _ in 0..7 {
        next();
    }
    tag(next(), "N");
    let u = |s: &str| s.parse::<u32>().unwrap();
    let (plain_cost, swamp_cost, max_rooms, max_ops, max_cost) = (u(next()), u(next()), u(next()), u(next()), u(next()));
    let flee = next() == "1";
    let opts = SearchOptions {
        plain_cost,
        swamp_cost,
        max_rooms: max_rooms.try_into().unwrap(),
        max_ops,
        max_cost,
        flee,
        heuristic_weight: next().parse().unwrap(),
    };
    tag(next(), "P");
    let profile = next().parse().unwrap();
    tag(next(), "C");
    let n: usize = next().parse().unwrap();
    let calls = (0..n).map(|_| room(next())).collect();
    tag(next(), "=");
    let expect = match next() {
        "ok" => Expect::Ok {
            ops: u(next()),
            cost: u(next()),
            incomplete: next() == "1",
            dirs: match next() {
                "-" => String::new(),
                d => d.to_string(),
            },
        },
        _ => Expect::Err(next().to_string()),
    };
    Case { line, origin, goals, opts, profile, calls, expect }
}

/// Path as directions 1..8 (TOP..TOP_LEFT) from the origin, the fixture's encoding.
fn dirs(origin: WorldPos, path: &[WorldPos]) -> String {
    let mut prev = origin;
    let step = |to: &WorldPos| {
        let dir = prev.direction_to(*to).filter(|_| prev.range_to(*to) == 1).map_or('?', |d| (b'1' + d) as char);
        prev = *to;
        dir
    };
    path.iter().map(step).collect()
}

fn search(pf: &mut PathFinder, w: &World, c: &Case, calls: &mut Vec<MapPos>) -> Expect {
    let profile = &w.profiles[c.profile];
    let shared: Arc<[AtomicU8]> = (0..2500).map(|_| AtomicU8::new(0)).collect();
    let mut callback = |room: MapPos| {
        calls.push(room);
        let given = profile.rooms.iter().find(|(r, _)| map(**r) == room).map(|(_, code)| *code);
        match given {
            None => Ok(RoomCbResult::Default),
            Some(Code::WrongLength) => Ok(RoomCbResult::Default),
            Some(Code::Blocked) => Ok(RoomCbResult::Blocked),
            Some(Code::Throw) => Err("throw".into()),
            Some(Code::Matrix(i)) if profile.is_shared => {
                shared.iter().zip(&w.matrices[i]).for_each(|(tile, v)| tile.store(*v, Ordering::Relaxed));
                // SAFETY: the array lives as long as its reference, and there is one thread.
                Ok(RoomCbResult::LiveMatrix(unsafe { LiveMatrix::new(shared.as_ptr().cast(), Box::new(shared.clone())) }))
            }
            Some(Code::Matrix(i)) => Ok(RoomCbResult::CostMatrix(w.matrices[i].clone())),
        }
    };
    let origin = world(c.origin);
    let callback = profile.has_callback.then_some(&mut callback);
    match pf.search(&w.terrain, origin, &c.goals, c.opts, callback, || false) {
        Ok(r) => Expect::Ok { ops: r.ops, cost: r.cost, incomplete: r.incomplete, dirs: dirs(origin, &r.path) },
        Err(SearchError::MissingTerrain(_)) => Expect::Err("terrain".into()),
        Err(SearchError::CallbackError(what)) => Expect::Err(what),
        Err(e) => Expect::Err(format!("{e:?}")),
    }
}

#[test]
fn every_search_ends_as_in_the_official_pathfinder() {
    let dir = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"));
    let world = load_world(dir);
    let cases = load_cases(dir);
    assert!(cases.len() >= 1000, "expected thousands of cases, found {}", cases.len());
    // One instance for all, like the thread's own path finder on the official server.
    let mut pf = PathFinder::new();
    let mut failures = Vec::new();
    for c in &cases {
        let mut calls = Vec::new();
        let got = search(&mut pf, &world, c, &mut calls);
        if got != c.expect {
            failures.push(format!("case {}: {got:?}\n  official {:?}", c.line, c.expect));
        }
        let expected: Vec<MapPos> = c.calls.iter().map(|r| map(*r)).collect();
        if world.profiles[c.profile].has_callback && calls != expected {
            failures.push(format!("case {}: asked for {calls:?}\n  official {expected:?}", c.line));
        }
    }
    let shown: Vec<&str> = failures.iter().take(10).map(|f| f.get(..600).unwrap_or(f)).collect();
    assert!(failures.is_empty(), "{} of {} cases differ:\n{}", failures.len(), cases.len(), shown.join("\n"));
}
