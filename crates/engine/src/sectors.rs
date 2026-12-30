// mirror: @screeps/backend-local/lib/cli/map.js
// parity: FAITHFUL
//! Worlds of whole sectors, made as the official `map.generateRoom` makes a room.
//!
//! `generate_room` draws its chances in the order of map.js, so the official code on the same stream of chances gives the
//! same room (`tests/fixtures/mapgen/rooms.ndjson`). Where map.js would never end because no tile fits, it returns an
//! error and the room is made again. The layout of a world has no official counterpart: every exit is drawn once for
//! both rooms, and the outer edge is closed.

use crate::atom;
use crate::common::{get_room_name_from_xy, is_center, room_number};
use crate::constants::{ENERGY_REGEN_TIME, SOURCE_ENERGY_NEUTRAL_CAPACITY};
use crate::doc::{Atom, Doc, Obj, Val};
use crate::world::{RoomSnapshot, RoomTerrain, RoomsMeta, TerrainStore, World};
use std::ops::Range;
use std::sync::Arc;
use util::pool::Pool;

/// xoshiro256**. A stream of its own: a seed keeps its map when the rest of the game draws differently.
struct Rng([u64; 4]);

impl Rng {
    fn new(seed: u64) -> Self {
        let mut stream = util::rng::SplitMix64::new(seed);
        Self([stream.next_u64(), stream.next_u64(), stream.next_u64(), stream.next_u64()])
    }

    /// The stream that belongs to one room or exit.
    fn of(seed: u64, tag: &str, parts: &[u64]) -> Self {
        Self::new(parts.iter().fold(mix(seed ^ fnv1a(tag)), |h, p| mix(h ^ p)))
    }

    fn next_f64(&mut self) -> f64 {
        let s = &mut self.0;
        let result = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        (result >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }
}

fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf29ce484222325, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

/// `_.shuffle` of lodash 3.
fn shuffle<T>(rng: &mut Rng, mut items: Vec<T>) -> Vec<T> {
    let last = items.len() as f64 - 1.0;
    for i in 0..items.len() {
        let from = i as f64;
        items.swap(i, (from + (rng.next_f64() * (last - from + 1.0)).floor()) as usize);
    }
    items
}

/// A room's place in the world: west and north are negative, W0 is -1.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct RoomXY {
    pub x: i32,
    pub y: i32,
}

impl RoomXY {
    const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    fn name(self) -> String {
        get_room_name_from_xy(self.x, self.y)
    }
}

/// What a tile is, row by row: 1 wall, 2 swamp, 3 both.
#[derive(Clone, Debug, PartialEq)]
pub struct Tiles(Vec<u8>);

impl Tiles {
    fn is_wall(&self, x: i32, y: i32) -> bool {
        self.0[at(x, y)] & 1 != 0
    }
}

/// Amount and chance of each density of a mineral, from 1.
const DENSITIES: [(f64, f64); 4] = [(15_000.0, 0.1), (35_000.0, 0.5), (70_000.0, 0.9), (100_000.0, 1.0)];

/// Indexes of `edges`, `GenRoomOpts::exits` and `neighbors` (map.js checks the sides in this order).
pub const TOP: usize = 0;
pub const RIGHT: usize = 1;
pub const BOTTOM: usize = 2;
pub const LEFT: usize = 3;

/// One generated room: what generateRoom inserts (GEN-INSERT), before ids are assigned.
#[derive(Clone, Debug, PartialEq)]
pub struct GeneratedRoom {
    pub xy: RoomXY,
    pub terrain: Tiles,
    /// `rooms` doc `{_id, status, sourceKeepers}` (+ `bus`/`depositType` from the world layout).
    pub info: Obj,
    /// `rooms.objects` in insert order, without `_id`.
    pub objects: Vec<Obj>,
}

/// map.js generateRoom `opts`. `None` = the key is undefined (drawn at random where map.js draws).
#[derive(Clone, Debug)]
pub struct GenRoomOpts {
    /// `opts.exits.{top,right,bottom,left}`: exit tiles given by the caller.
    pub exits: [Option<Vec<u8>>; 4],
    /// Whether the top/right/bottom/left neighbour room exists; its facing edge is then `edges[side]`.
    pub neighbors: [bool; 4],
    /// `opts.terrainType` (1..=28).
    pub terrain_type: Option<u32>,
    /// `opts.swampType` (0..=14).
    pub swamp_type: Option<u32>,
    pub sources: Option<u32>,
    /// `opts.mineral`: `None` = undefined (random type), `Some(None)` = `false`, `Some(Some(t))` = type `t`.
    pub mineral: Option<Option<Box<str>>>,
    /// `opts.controller` (undefined = true).
    pub controller: bool,
    /// `opts.keeperLairs` (undefined = false).
    pub keeper_lairs: bool,
}

impl GenRoomOpts {
    /// map.js `opts` (CLI-MAP-GENERATEROOM): `exits`, `terrainType`, `swampType`, `sources`, `mineral` (a type or
    /// `false`), `controller`, `keeperLairs`; neighbour flags come from the world.
    pub fn from_json(o: &util::json::Json) -> GenRoomOpts {
        use util::json::Json;
        let mut opts = GenRoomOpts::default();
        let num = |k| o.get(k).and_then(Json::as_f64).map(|n| n as u32);
        opts.terrain_type = num("terrainType");
        opts.swamp_type = num("swampType");
        opts.sources = num("sources");
        opts.mineral = o.get("mineral").map(|m| m.as_str().map(Box::from));
        opts.controller = o.get("controller").and_then(Json::as_bool).unwrap_or(true);
        opts.keeper_lairs = o.get("keeperLairs").and_then(Json::as_bool).unwrap_or(false);
        for (side, key) in ["top", "right", "bottom", "left"].iter().enumerate() {
            opts.exits[side] = o.get("exits").and_then(|e| e.get(key)).and_then(Json::as_arr).map(|a| a.iter().filter_map(Json::as_f64).map(|x| x as u8).collect());
        }
        opts
    }
}

impl Default for GenRoomOpts {
    fn default() -> Self {
        GenRoomOpts {
            exits: [None, None, None, None],
            neighbors: [false; 4],
            terrain_type: None,
            swamp_type: None,
            sources: None,
            mineral: None,
            controller: true,
            keeper_lairs: false,
        }
    }
}

// ---- generateRoom (map.js:23-565) ----

/// One terrain cell of `_genTerrain`; map.js keeps these flags as properties of a plain object.
#[derive(Clone, Copy, Default)]
struct Cell {
    wall: bool,
    swamp: bool,
    force_open: bool,
    exit: bool,
    source: bool,
    controller: bool,
    keeper_lair: bool,
}

type Grid = Vec<Cell>;

fn at(x: i32, y: i32) -> usize {
    (y * 50 + x) as usize
}

fn in_room(x: i32, y: i32) -> bool {
    (0..50).contains(&x) && (0..50).contains(&y)
}

/// `Math.floor(Math.random() * n)`.
fn rand_floor(rng: &mut Rng, n: f64) -> i32 {
    (rng.next_f64() * n).floor() as i32
}

/// `{fill, smooth, factor}` of wall types 1..=28 (map.js:204-236).
const WALL_TYPES: [(f64, u32, u32); 28] = [
    (0.4, 10, 5),
    (0.2, 20, 4),
    (0.2, 20, 4),
    (0.3, 18, 4),
    (0.3, 10, 4),
    (0.3, 10, 4),
    (0.3, 10, 4),
    (0.35, 15, 4),
    (0.3, 2, 4),
    (0.35, 2, 4),
    (0.35, 5, 4),
    (0.35, 5, 4),
    (0.25, 5, 4),
    (0.4, 3, 5),
    (0.5, 3, 5),
    (0.45, 4, 5),
    (0.45, 6, 5),
    (0.45, 10, 5),
    (0.5, 10, 5),
    (0.4, 3, 5),
    (0.5, 2, 5),
    (0.45, 4, 5),
    (0.45, 6, 5),
    (0.45, 10, 5),
    (0.5, 10, 5),
    (0.45, 10, 5),
    (0.45, 6, 5),
    (0.2, 20, 4),
];

/// `{fill, smooth, factor}` of swamp types 1..=14 (map.js:238-254).
const SWAMP_TYPES: [(f64, u32, u32); 14] = [
    (0.3, 3, 5),
    (0.35, 3, 5),
    (0.45, 3, 5),
    (0.25, 1, 5),
    (0.25, 30, 4),
    (0.52, 30, 5),
    (0.45, 3, 5),
    (0.3, 1, 5),
    (0.3, 1, 4),
    (0.3, 3, 5),
    (0.3, 3, 5),
    (0.3, 1, 5),
    (0.25, 1, 5),
    (0.35, 3, 5),
];

/// `types[wallType]` / `swampTypes[swampType]`; an unknown key reads `undefined.fill` (a TypeError).
fn table(t: &[(f64, u32, u32)], k: u32) -> Result<(f64, u32, u32), String> {
    (k as usize).checked_sub(1).and_then(|i| t.get(i)).copied().ok_or_else(|| "TypeError: Cannot read properties of undefined (reading 'fill')".to_string())
}

/// ponytail: map.js loops without a limit where no tile qualifies and would hang the CLI forever; we give up
/// after this many draws so the world generator can redraw the room. No room vanilla can finish is affected.
const HANG: u32 = 1_000_000;

/// `_exitsArray(neighbor.terrain, x, y)` (map.js:32-40): open tiles of the edge that faces a room on `side` of
/// it, i.e. the neighbour's row y=49 for a top neighbour, column x=0 for a right one, and so on.
pub fn facing_edge(neighbor: &Tiles, side: usize) -> Vec<u8> {
    (0..50i32)
        .filter(|&i| {
            let (x, y) = match side {
                TOP => (i, 49),
                RIGHT => (0, i),
                BOTTOM => (i, 0),
                _ => (49, i),
            };
            !neighbor.is_wall(x, y)
        })
        .map(|i| i as u8)
        .collect()
}

/// `_genExit` (map.js:42-79).
#[allow(clippy::needless_range_loop)] // map.js's `for(var j=0; j<intervalsCnt; j++)`
fn gen_exit(rng: &mut Rng) -> Vec<u8> {
    let exit_length = rand_floor(rng, 43.0) + 1;
    let intervals_cnt = [0, 0, 1, 1, 2][rand_floor(rng, 5.0) as usize];
    let mut exit = Vec::new();
    let exit_start = rand_floor(rng, (46 - exit_length) as f64) + 2;
    let mut intervals = [(0, 0); 2];
    let mut cur_start = exit_start;

    for j in 0..intervals_cnt {
        cur_start += rand_floor(rng, exit_length as f64 / (intervals_cnt * 2) as f64) + 5;
        let mut length = rand_floor(rng, exit_length as f64 / (intervals_cnt * 2) as f64) + 5;
        if length + cur_start >= exit_start + exit_length - 5 {
            length = exit_start + exit_length - cur_start - 5;
        }
        intervals[j] = (cur_start, length);
        cur_start += length + 1;
    }

    for x in exit_start..=exit_start + exit_length {
        if intervals_cnt > 0 {
            let (start, length) = intervals[0];
            if length > 0 && x >= start && x <= start + length {
                continue;
            }
            let (start, length) = intervals[1];
            if intervals_cnt > 1 && length > 0 && x >= start && x <= start + length {
                continue;
            }
        }
        if !(2..=47).contains(&x) {
            continue;
        }
        exit.push(x as u8);
    }

    exit
}

/// `_checkFlood` (map.js:115-169): every open cell 8-connected to the first one found.
fn check_flood(terrain: &Grid) -> Result<bool, String> {
    let (mut start_x, mut start_y) = (None, None);

    for x in 0..50 {
        for y in 0..50 {
            if !terrain[at(x, y)].wall {
                start_x = Some(x);
                start_y = Some(y);
                break;
            }
        }
        // `if(startX && startY) break;`: a start in column or row 0 keeps scanning.
        if start_x.is_some_and(|x| x != 0) && start_y.is_some_and(|y| y != 0) {
            break;
        }
    }

    // No open cell: `visited[undefined][undefined] = true` throws.
    let (Some(start_x), Some(start_y)) = (start_x, start_y) else {
        return Err("TypeError: Cannot set properties of undefined (setting 'undefined')".into());
    };

    let mut visited = [false; 2500];
    let mut list = vec![(start_x, start_y)];
    while let Some((x, y)) = list.pop() {
        visited[at(x, y)] = true;
        for dx in -1..=1 {
            for dy in -1..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let (nx, ny) = (x + dx, y + dy);
                if in_room(nx, ny) && !terrain[at(nx, ny)].wall && !visited[at(nx, ny)] {
                    visited[at(nx, ny)] = true;
                    list.push((nx, ny));
                }
            }
        }
    }

    Ok((0..2500).all(|i| terrain[i].wall || visited[i]))
}

/// `_smoothTerrain` (map.js:171-200) for key `'wall'` (`wall == true`) or `'swamp'`: double-buffered, every new
/// cell a shallow clone of the old one.
fn smooth_terrain(terrain: &Grid, factor: u32, wall: bool) -> Grid {
    // `key` of every tile with a one-tile frame: out-of-room positions count for 'wall', not for 'swamp'.
    let mut key = [wall as u8; 52 * 52];
    for (i, cell) in terrain.iter().enumerate() {
        key[(i / 50 + 1) * 52 + i % 50 + 1] = if wall { cell.wall } else { cell.swamp } as u8;
    }
    let mut new_terrain = terrain.clone();
    for y in 0..50 {
        for x in 0..50 {
            let c = (y as usize + 1) * 52 + x as usize + 1;
            let cnt: u32 = [c - 53, c - 52, c - 51, c - 1, c, c + 1, c + 51, c + 52, c + 53].iter().map(|&i| key[i] as u32).sum();
            let cell = &mut new_terrain[at(x, y)];
            if wall {
                cell.wall = cnt >= factor;
                if x == 0 || x == 49 || y == 0 || y == 49 {
                    cell.wall = true;
                }
                if terrain[at(x, y)].force_open {
                    cell.wall = false;
                }
            } else {
                cell.swamp = cnt >= factor;
            }
        }
    }
    new_terrain
}

/// Any in-room tile of the 3×3 block around (x, y) open (the `passNearby` loops; their `break` only leaves
/// the inner loop, which changes nothing).
fn pass_nearby(terrain: &Grid, x: i32, y: i32) -> bool {
    (-1..=1).any(|dx| (-1..=1).any(|dy| in_room(x + dx, y + dy) && !terrain[at(x + dx, y + dy)].wall))
}

/// The keeper-lair search of map.js:352-378: depth of first discovery in a LIFO walk from (x, y) over open
/// tiles; walls at depth 3..=5 inside 1..=48 that are not sources, in discovery order.
fn lair_spots(terrain: &Grid, x: i32, y: i32) -> Vec<(i32, i32)> {
    let mut lair_spots = Vec::new();
    let mut list = vec![(x, y)];
    // `visited` keyed "x,y"; -1 = undefined. Out-of-room keys are never set, so the bounds test may go first.
    let mut visited = [-1i32; 2500];
    visited[at(x, y)] = 0;

    while let Some((cx, cy)) = list.pop() {
        for dx in -1..=1 {
            for dy in -1..=1 {
                let (nx, ny) = (cx + dx, cy + dy);
                if dx == 0 && dy == 0 || !in_room(nx, ny) || visited[at(nx, ny)] >= 0 {
                    continue;
                }
                let distance = visited[at(cx, cy)] + 1;
                visited[at(nx, ny)] = distance;
                let cell = terrain[at(nx, ny)];
                if (3..=5).contains(&distance) && cell.wall && !cell.source && nx > 0 && nx < 49 && ny > 0 && ny < 49 {
                    lair_spots.push((nx, ny));
                }
                if !cell.wall && distance < 5 {
                    list.push((nx, ny));
                }
            }
        }
    }
    lair_spots
}

/// `_genTerrain` (map.js:202-415). Its self-recursion on a failed source/lair placement restarts the
/// whole function with a fresh wall type; here that is `continue 'gen`.
fn gen_terrain(
    rng: &mut Rng,
    mut wall_type: u32,
    swamp_type: u32,
    exits: &[Vec<u8>; 4],
    sources: u32,
    controller: bool,
    keeper_lair: bool,
) -> Result<Grid, String> {
    // `_.contains(exits[side], i)` for i in 0..50.
    let member = exits.each_ref().map(|e| {
        let mut m = [false; 50];
        e.iter().filter(|&&i| i < 50).for_each(|&i| m[i as usize] = true);
        m
    });
    let has = |side: usize, i: i32| member[side][i as usize];
    'gen: loop {
        let mut terrain: Grid;
        let mut tries = 0;

        loop {
            tries += 1;

            if tries > 100 {
                wall_type = rand_floor(rng, 27.0) as u32 + 1;
                tries = 0;
            }

            terrain = vec![Cell::default(); 2500];
            for y in 0..50 {
                for x in 0..50 {
                    if y == 0 && has(TOP, x) {
                        terrain[at(x, y)].force_open = true;
                        terrain[at(x, y + 1)].force_open = true;
                        terrain[at(x, y)].exit = true;
                        continue;
                    }
                    if y == 49 && has(BOTTOM, x) {
                        terrain[at(x, y)].force_open = true;
                        terrain[at(x, y - 1)].force_open = true;
                        terrain[at(x, y)].exit = true;
                        continue;
                    }
                    if x == 0 && has(LEFT, y) {
                        terrain[at(x, y)].force_open = true;
                        terrain[at(x + 1, y)].force_open = true;
                        terrain[at(x, y)].exit = true;
                        continue;
                    }
                    if x == 49 && has(RIGHT, y) {
                        terrain[at(x, y)].force_open = true;
                        terrain[at(x - 1, y)].force_open = true;
                        terrain[at(x, y)].exit = true;
                        continue;
                    }
                    terrain[at(x, y)].wall = rng.next_f64() < table(&WALL_TYPES, wall_type)?.0;
                    terrain[at(x, y)].swamp = if swamp_type != 0 { rng.next_f64() < table(&SWAMP_TYPES, swamp_type)?.0 } else { false };
                }
            }

            let (_, smooth, factor) = table(&WALL_TYPES, wall_type)?;
            for _ in 0..smooth {
                terrain = smooth_terrain(&terrain, factor, true);
            }
            if check_flood(&terrain)? {
                break;
            }
        }

        if swamp_type != 0 {
            let (_, smooth, factor) = table(&SWAMP_TYPES, swamp_type)?;
            for _ in 0..smooth {
                terrain = smooth_terrain(&terrain, factor, false);
            }
        }

        for _ in 0..sources {
            let (mut x, mut y);
            let mut tries = 0;

            loop {
                tries += 1;

                x = rand_floor(rng, 44.0) + 3;
                y = rand_floor(rng, 44.0) + 3;

                let pass = pass_nearby(&terrain, x, y);

                if tries > 1000 {
                    wall_type = rand_floor(rng, 27.0) as u32 + 1;
                    continue 'gen;
                }
                if terrain[at(x, y)].wall && pass {
                    break;
                }
            }

            terrain[at(x, y)].source = true;

            if keeper_lair {
                let spots = lair_spots(&terrain, x, y);
                if !spots.is_empty() {
                    terrain[at(x, y)].source = true;
                    let spots = shuffle(rng, spots);
                    terrain[at(spots[0].0, spots[0].1)].keeper_lair = true;
                } else {
                    wall_type = rand_floor(rng, 27.0) as u32 + 1;
                    continue 'gen;
                }
            }
        }

        if controller {
            let (mut x, mut y);
            let mut tries = 0;
            loop {
                x = rand_floor(rng, 40.0) + 5;
                y = rand_floor(rng, 40.0) + 5;
                let pass = pass_nearby(&terrain, x, y);
                let cell = terrain[at(x, y)];
                if cell.wall && pass && !cell.source && !cell.keeper_lair {
                    break;
                }
                tries += 1;
                if tries > HANG {
                    return Err("no controller spot".into());
                }
            }
            terrain[at(x, y)].controller = true;
        }

        return Ok(terrain);
    }
}

fn s(v: &str) -> Val {
    Val::Str(v.into())
}

fn n(v: impl Into<f64>) -> Val {
    Val::Num(v.into())
}

fn obj(kv: &[(Atom, Val)]) -> Obj {
    let mut o = Obj::new();
    for (k, v) in kv {
        o.set(k.clone(), v.clone());
    }
    o
}

/// The neighbour on `side` (map.js:420-426).
fn neighbor(xy: RoomXY, side: usize) -> RoomXY {
    match side {
        TOP => RoomXY::new(xy.x, xy.y - 1),
        RIGHT => RoomXY::new(xy.x + 1, xy.y),
        BOTTOM => RoomXY::new(xy.x, xy.y + 1),
        _ => RoomXY::new(xy.x - 1, xy.y),
    }
}

/// map.js generateRoom from the neighbour lookup on (map.js:419-560). The caller has checked the name and that
/// the room does not exist yet; `edges[side]` is `facing_edge` of the neighbour when `opts.neighbors[side]`.
/// Returns what the three inserts write, or the rejection text.
fn generate_room(rng: &mut Rng, xy: RoomXY, edges: [&[u8]; 4], opts: &GenRoomOpts) -> Result<GeneratedRoom, String> {
    let room_name = xy.name();

    // `_matchExitWithNeighbors` for top, right, bottom, left (map.js:81-113, 428-440).
    let mut exits = opts.exits.clone();
    for side in [TOP, RIGHT, BOTTOM, LEFT] {
        let neighbor_exits = opts.neighbors[side].then_some(edges[side]);
        match (&exits[side], neighbor_exits) {
            (Some(given), Some(theirs)) => {
                // `_.intersection` keeps the unique values of the first array; `_exitsArray` has no duplicates.
                if !(theirs.len() == given.len() && theirs.iter().filter(|e| given.contains(e)).count() == theirs.len()) {
                    return Err(format!("Exits in room {} don't match", neighbor(xy, side).name()));
                }
            }
            (Some(_), None) => {}
            (None, Some(theirs)) => exits[side] = Some(theirs.to_vec()),
            (None, None) => exits[side] = Some(gen_exit(rng)),
        }
    }
    let exits = exits.map(Option::unwrap_or_default);

    let terrain_type = match opts.terrain_type {
        Some(t) => t,
        None => rand_floor(rng, 27.0) as u32 + 1,
    };
    let swamp_type = match opts.swamp_type {
        Some(t) => t,
        None => rand_floor(rng, 14.0) as u32,
    };
    let sources = match opts.sources {
        Some(n) => n,
        None => {
            if rng.next_f64() > 0.5 {
                1
            } else {
                2
            }
        }
    };

    let room_data = gen_terrain(rng, terrain_type, swamp_type, &exits, sources, opts.controller, opts.keeper_lairs)?;

    // GEN-EMIT (map.js:465-512): tile order, per tile source → controller → lair.
    let mut objects = Vec::new();
    // Positions of the sources and controllers in `objects` (the mineral's `hasObjects` test).
    let mut near = Vec::new();
    let mut terrain = Tiles(vec![0; 2500]);
    let mut source_keepers = false;
    let room = s(&room_name);
    for y in 0..50 {
        for x in 0..50 {
            let cell = room_data[at(x, y)];
            let mut code = 0;
            if cell.wall {
                code |= 1;
            }
            if cell.source || cell.controller {
                near.push((x, y));
            }
            if cell.source {
                objects.push(obj(&[
                    (atom!("room"), room.clone()),
                    (atom!("type"), s("source")),
                    (atom!("x"), n(x)),
                    (atom!("y"), n(y)),
                    (atom!("energy"), n(SOURCE_ENERGY_NEUTRAL_CAPACITY.get())),
                    (atom!("energyCapacity"), n(SOURCE_ENERGY_NEUTRAL_CAPACITY.get())),
                    (atom!("ticksToRegeneration"), n(ENERGY_REGEN_TIME.get() as f64)),
                ]));
            }
            if cell.controller {
                objects.push(obj(&[(atom!("room"), room.clone()), (atom!("type"), s("controller")), (atom!("x"), n(x)), (atom!("y"), n(y)), (atom!("level"), n(0))]));
            }
            if cell.keeper_lair {
                objects.push(obj(&[(atom!("room"), room.clone()), (atom!("type"), s("keeperLair")), (atom!("x"), n(x)), (atom!("y"), n(y))]));
                source_keepers = true;
            }
            if cell.swamp && pass_nearby(&room_data, x, y) {
                code |= 2;
            }
            terrain.0[at(x, y)] = code;
        }
    }

    // GEN-MINERAL (map.js:514-554).
    const TYPES: [&str; 25] = ["H", "H", "H", "H", "H", "H", "O", "O", "O", "O", "O", "O", "Z", "Z", "Z", "K", "K", "K", "U", "U", "U", "L", "L", "L", "X"];
    let mineral: Option<Box<str>> = match &opts.mineral {
        Some(m) => m.clone(),
        None => Some(TYPES[rand_floor(rng, TYPES.len() as f64) as usize].into()),
    };

    if let Some(mineral) = mineral.filter(|m| !m.is_empty()) {
        let (mut mx, mut my);
        let mut tries = 0;
        loop {
            mx = 4 + rand_floor(rng, 42.0);
            my = 4 + rand_floor(rng, 42.0);
            let is_wall = terrain.is_wall(mx, my);
            let has_spot = (-1..=1).any(|dx| (-1..=1).any(|dy| !terrain.is_wall(mx + dx, my + dy)));
            let has_objects = near.iter().any(|&(x, y)| (x - mx).abs() < 5 && (y - my).abs() < 5);
            if is_wall && has_spot && !has_objects {
                break;
            }
            tries += 1;
            if tries > HANG {
                return Err("no mineral spot".into());
            }
        }

        let random = rng.next_f64();
        let density = (1..=4).find(|&d| random <= DENSITIES[d - 1].1).unwrap_or(4);

        objects.push(obj(&[
            (atom!("type"), s("mineral")),
            (atom!("mineralType"), s(&mineral)),
            (atom!("density"), n(density as u32)),
            (atom!("mineralAmount"), n(DENSITIES[density - 1].0)),
            (atom!("x"), n(mx)),
            (atom!("y"), n(my)),
            (atom!("room"), room.clone()),
        ]));
    }

    // GEN-INSERT (map.js:556-560).
    let info = obj(&[(atom!("_id"), room), (atom!("status"), s("normal")), (atom!("sourceKeepers"), Val::Bool(source_keepers))]);
    Ok(GeneratedRoom { xy, terrain, info, objects })
}

// ---- World layout (ARCHITECTURE §11, 11 §10) ----

/// What a room is, by position.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RoomKind {
    /// Either axis number ≡ 0 (mod 10), crossroads included: no objects, `bus: true` + `depositType`.
    Highway,
    /// The sector centre 3×3 minus the centre: keeper lairs, 3 sources, mineral, unowned extractor.
    Keeper,
    /// Both numbers ≡ 5 (mod 10): 3 sources, mineral, unowned extractor, no controller.
    Center,
    /// Controller, 1–2 sources, mineral.
    Normal,
}

pub fn room_kind(xy: RoomXY) -> RoomKind {
    if room_number(xy.x) % 10 == 0 || room_number(xy.y) % 10 == 0 {
        RoomKind::Highway
    } else if room_number(xy.x) % 10 == 5 && room_number(xy.y) % 10 == 5 {
        RoomKind::Center
    } else if is_center(xy.x, xy.y) {
        RoomKind::Keeper
    } else {
        RoomKind::Normal
    }
}

/// generateRoom `opts` of each kind; every side has a neighbour edge (the edge pass or a closed border).
fn kind_opts(kind: RoomKind) -> GenRoomOpts {
    let mut opts = GenRoomOpts { neighbors: [true; 4], ..GenRoomOpts::default() };
    match kind {
        RoomKind::Highway => {
            opts.sources = Some(0);
            opts.controller = false;
            opts.mineral = Some(None);
        }
        RoomKind::Keeper | RoomKind::Center => {
            opts.sources = Some(3);
            opts.controller = false;
            opts.keeper_lairs = kind == RoomKind::Keeper;
        }
        RoomKind::Normal => {}
    }
    opts
}

/// Engine coordinates covered by whole sectors `s` along one axis, each with both of its highway lines:
/// sector s ≥ 0 is E/S(10s..=10s+10), sector s < 0 is W/N(-10s-11..=-10s-1), so a range crossing 0 gets the
/// W0/E0 (N0/S0) double highway.
pub fn sector_axis(sectors: &Range<i32>) -> std::ops::RangeInclusive<i32> {
    let lo = |s: i32| if s >= 0 { 10 * s } else { 10 * s - 1 };
    let hi = |s: i32| if s >= 0 { 10 * s + 10 } else { 10 * s + 9 };
    lo(sectors.start)..=hi(sectors.end - 1)
}

/// SECTOR-DEPOSIT-TYPE (storage/lib/db.js:55-63): `depositTypes[(longitude+latitude)%4]` where both numbers
/// are regex strings, so `+` concatenates (W10N5 → "105" % 4 = 1 → metal).
pub fn deposit_type(xy: RoomXY) -> &'static str {
    let shown = |c: i64| if c < 0 { -c - 1 } else { c };
    // `"105" % 4`: ToNumber of the concatenation (a double, as JS), then `%`.
    let concat: f64 = format!("{}{}", shown(xy.x as i64), shown(xy.y as i64)).parse().unwrap();
    ["silicon", "metal", "biomass", "mist"][(concat % 4.0) as usize]
}

fn num(o: &Obj, k: Atom) -> i32 {
    o.get_atom(&k).and_then(Val::as_f64).unwrap_or(-1.0) as i32
}

fn kind_of(o: &Obj) -> Option<&str> {
    o.get("type").and_then(Val::as_str)
}

/// The post-steps generateRoom leaves out (11 GEN-POST), shaped like the default world (GEN-DEFAULT-WORLD):
/// highway `bus`/`depositType`; keeper and centre rooms get 4000-energy sources (what sources/tick.js sets in
/// rooms without a controller) and an unowned extractor on the mineral; keeper rooms a fourth lair guarding
/// the mineral, placed by map.js's own lair search from the mineral tile; closed worlds `out of borders`.
fn layout_post(kind: RoomKind, room: &mut GeneratedRoom, rng: &mut Rng) {
    use crate::constants::SOURCE_ENERGY_KEEPER_CAPACITY;
    match kind {
        RoomKind::Highway => {
            room.info.set(atom!("bus"), Val::Bool(true));
            room.info.set(atom!("depositType"), s(deposit_type(room.xy)));
        }
        RoomKind::Keeper | RoomKind::Center => {
            for o in room.objects.iter_mut().filter(|o| kind_of(o) == Some("source")) {
                o.set(atom!("energy"), n(SOURCE_ENERGY_KEEPER_CAPACITY.get()));
                o.set(atom!("energyCapacity"), n(SOURCE_ENERGY_KEEPER_CAPACITY.get()));
            }
            let mineral = room.objects.iter().find(|o| kind_of(o) == Some("mineral")).map(|o| (num(o, atom!("x")), num(o, atom!("y"))));
            if let Some((mx, my)) = mineral {
                if kind == RoomKind::Keeper {
                    let mut grid = vec![Cell::default(); 2500];
                    for (i, cell) in grid.iter_mut().enumerate() {
                        cell.wall = room.terrain.is_wall((i % 50) as i32, (i / 50) as i32);
                    }
                    // The search skips `source` tiles; the source lairs are skipped too, or a second lair doc could
                    // land on a tile that already has one (map.js's per-tile flag never makes two).
                    for o in room.objects.iter().filter(|o| matches!(kind_of(o), Some("source" | "keeperLair"))) {
                        grid[at(num(o, atom!("x")), num(o, atom!("y")))].source = true;
                    }
                    let spots = lair_spots(&grid, mx, my);
                    if !spots.is_empty() {
                        let (lx, ly) = shuffle(rng, spots)[0];
                        let lair = obj(&[(atom!("room"), s(&room.xy.name())), (atom!("type"), s("keeperLair")), (atom!("x"), n(lx)), (atom!("y"), n(ly))]);
                        // In tile order among the GEN-EMIT objects, as if generateRoom had placed it.
                        let after = |o: &Obj| kind_of(o) == Some("mineral") || (num(o, atom!("y")), num(o, atom!("x"))) > (ly, lx);
                        let at = room.objects.iter().position(after).unwrap_or(room.objects.len());
                        room.objects.insert(at, lair);
                    }
                }
                let extractor = obj(&[(atom!("type"), s("extractor")), (atom!("x"), n(mx)), (atom!("y"), n(my)), (atom!("room"), s(&room.xy.name()))]);
                room.objects.push(extractor);
            }
        }
        RoomKind::Normal => {}
    }
}

/// One room of the world: generateRoom on `seed("gen-room", name)` with its four edges, the layout post-steps,
/// then the mods' `gen_room` hooks on the same stream. A rejection (only where map.js would hang or throw)
/// redraws the room from `seed("gen-room", name, attempt)`.
fn world_room(seed: u64, xy: RoomXY, edges: [&[u8]; 4]) -> GeneratedRoom {
    let kind = room_kind(xy);
    let opts = kind_opts(kind);
    let name_hash = fnv1a(&xy.name());
    let mut attempt = 0u64;
    loop {
        let parts: &[u64] = if attempt == 0 { &[name_hash] } else { &[name_hash, attempt] };
        let mut rng = Rng::of(seed, "gen-room", parts);
        match generate_room(&mut rng, xy, edges, &opts) {
            Ok(mut room) => {
                layout_post(kind, &mut room, &mut rng);
                return room;
            }
            Err(e) => eprintln!("mapgen: {} attempt {attempt}: {e}; made again", xy.name()),
        }
        attempt += 1;
    }
}

/// Every room of the world in creation order (row-major over the bounding box: y, then x), generated in two
/// parallel passes. Pass 1 draws every shared edge once with `_genExit` on `seed("gen-edge", "<a>|<b>")`
/// (a = the top/left room), so each room's exits equal its neighbours' (map.js's "neighbour exists ⇒ copy"
/// rule); outward edges of the bounding box are closed. Pass 2 generates the rooms.
fn generate_rooms(sectors_x: &Range<i32>, sectors_y: &Range<i32>, seed: u64, pool: &Pool) -> Vec<GeneratedRoom> {
    let (xs, ys) = (sector_axis(sectors_x), sector_axis(sectors_y));
    let (x0, y0) = (*xs.start(), *ys.start());
    let (w, h) = ((xs.end() - x0 + 1) as usize, (ys.end() - y0 + 1) as usize);
    let xy_of = |i: usize| RoomXY::new(x0 + (i % w) as i32, y0 + (i / w) as i32);

    // [right edge, bottom edge] of each room.
    let edges: Vec<[Vec<u8>; 2]> = pool.map_dyn(w * h, |i| {
        let xy = xy_of(i);
        let edge = |inside: bool, other: RoomXY| match inside {
            true => gen_exit(&mut Rng::of(seed, "gen-edge", &[fnv1a(&format!("{}|{}", xy.name(), other.name()))])),
            false => Vec::new(),
        };
        [edge(i % w + 1 < w, neighbor(xy, RIGHT)), edge(i / w + 1 < h, neighbor(xy, BOTTOM))]
    });

    pool.map_dyn(w * h, |i| {
        let top: &[u8] = if i >= w { &edges[i - w][1] } else { &[] };
        let left: &[u8] = if i % w > 0 { &edges[i - 1][0] } else { &[] };
        world_room(seed, xy_of(i), [top, &edges[i][0], &edges[i][1], left])
    })
}

/// Fills an empty world with `width` by `height` whole sectors around its middle; 3 is one west and two east.
pub fn generate_sectors(world: &mut World, width: u32, height: u32, seed: u64, threads: usize) -> Result<(), String> {
    // The most that fits in the names of an official world, W127 to E127.
    if !(1..=24).contains(&width) || !(1..=24).contains(&height) {
        return Err("a world has 1 to 24 sectors on each side".into());
    }
    let around = |count: u32| -(count as i32 / 2)..count as i32 - count as i32 / 2;
    let rooms = generate_rooms(&around(width), &around(height), seed, &Pool::new(threads.max(1)));
    let (first, last) = (rooms[0].xy, rooms[rooms.len() - 1].xy);
    world.meta = RoomsMeta::new(first.x, last.x, first.y, last.y, world.policy.wide_coords);
    let mut terrain = TerrainStore::new();
    for room in rooms {
        let name = room.xy.name();
        crate::db::put_room_doc(world, &name, &room.info)?;
        terrain.insert(name.clone(), Arc::new(RoomTerrain::from_row_major_digits(&room.terrain.0)));
        let mut docs = Vec::with_capacity(room.objects.len());
        for mut object in room.objects {
            let id = world.ids.next_id();
            object.set(atom!("_id"), Val::str(id.as_str()));
            world.index.object_room.insert(id.to_string(), name.clone());
            docs.push(Doc::new(world.ids.next_seq(), object));
        }
        world.install_room(Arc::new(RoomSnapshot::new(name, docs)));
    }
    world.terrain = Arc::new(terrain);
    let _ = world.publish_view();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{Compat, Policy};
    use std::collections::{HashMap, HashSet};
    use util::json::{self, Json};

    const ROOMS: &str = include_str!("../tests/fixtures/mapgen/rooms.ndjson");

    fn json_of(v: Val) -> String {
        let mut s = String::new();
        s.push_str(&v.to_json_string());
        s
    }

    /// The fixture's map.js `opts` → `GenRoomOpts` (neighbour flags set by the caller).
    fn opts_of(o: &Json) -> GenRoomOpts {
        GenRoomOpts::from_json(o)
    }

    /// map.js on the same stream gives the same room, rejection or crash (tools/oracle/gen/mapgen-check.js).
    #[test]
    fn matches_map_js() {
        let mut terrains: Vec<Tiles> = Vec::new();
        let (mut ok, mut err) = (0, 0);
        for line in ROOMS.lines() {
            let c = json::parse(line).unwrap();
            let mut opts = opts_of(c.get("opts").unwrap());
            let mut edges: [Vec<u8>; 4] = Default::default();
            for (side, key) in ["top", "right", "bottom", "left"].iter().enumerate() {
                if let Some(k) = c.get("neighbours").unwrap().get(key) {
                    opts.neighbors[side] = true;
                    edges[side] = facing_edge(&terrains[k.as_f64().unwrap() as usize], side);
                }
            }
            let h = u64::from_str_radix(c.get("h").unwrap().as_str().unwrap(), 16).unwrap();
            let xy = at_name(c.get("room").unwrap().as_str().unwrap());
            let got = generate_room(&mut Rng::new(h), xy, [&edges[0], &edges[1], &edges[2], &edges[3]], &opts);
            match (got, c.get("out")) {
                (Ok(room), Some(out)) => {
                    assert_eq!(room.terrain.0.iter().map(|t| (b'0' + t) as char).collect::<String>(), out.get("terrain").unwrap().as_str().unwrap(), "terrain of {line:.200}");
                    assert_eq!(json_of(Val::Obj(room.info)), out.get("room").unwrap().to_json_string(), "{line:.200}");
                    let objects = Val::Arr(room.objects.into_iter().map(Val::Obj).collect());
                    assert_eq!(json_of(objects), out.get("objects").unwrap().to_json_string(), "{line:.200}");
                    terrains.push(room.terrain);
                    ok += 1;
                }
                (Err(e), None) => {
                    match c.get("err").unwrap().as_str().unwrap() {
                        // map.js loops forever; the oracle stops it after 50M draws, we after HANG tries.
                        "Error: hang" => assert!(e.starts_with("no "), "{e}"),
                        theirs => assert_eq!(e, theirs, "{line:.200}"),
                    }
                    err += 1;
                }
                (got, _) => panic!("{line:.300}: got {:?}", got.map(|r| r.xy)),
            }
        }
        assert!(ok > 100 && err > 5, "{ok} ok, {err} rejected");
    }

    fn world_rooms(sx: Range<i32>, sy: Range<i32>, seed: u64, threads: usize) -> Vec<GeneratedRoom> {
        generate_rooms(&sx, &sy, seed, &Pool::new(threads))
    }

    fn at_name(name: &str) -> RoomXY {
        let (x, y) = crate::common::room_name_to_xy(name).unwrap();
        RoomXY::new(x, y)
    }

    /// Every open tile 8-connected (GEN-FLOOD on the stored terrain).
    fn connected(t: &Tiles) -> bool {
        let open: Vec<bool> = (0..2500).map(|i| !t.is_wall(i % 50, i / 50)).collect();
        let Some(start) = open.iter().position(|&o| o) else { return true };
        let mut seen = vec![false; 2500];
        let (mut stack, mut reached) = (vec![start], 0);
        seen[start] = true;
        while let Some(i) = stack.pop() {
            reached += 1;
            let (x, y) = ((i % 50) as i32, (i / 50) as i32);
            for (dx, dy) in [(-1, -1), (-1, 0), (-1, 1), (0, -1), (0, 1), (1, -1), (1, 0), (1, 1)] {
                if in_room(x + dx, y + dy) && open[at(x + dx, y + dy)] && !seen[at(x + dx, y + dy)] {
                    seen[at(x + dx, y + dy)] = true;
                    stack.push(at(x + dx, y + dy));
                }
            }
        }
        reached == open.iter().filter(|&&o| o).count()
    }

    fn count(r: &GeneratedRoom, kind: &str) -> usize {
        r.objects.iter().filter(|o| kind_of(o) == Some(kind)).count()
    }

    /// Sectors -1..0 × -1..0 are W10..W0 × N10..N0, the default world's shape (GEN-DEFAULT-WORLD).
    #[test]
    fn world_like_default_world() {
        let rooms = world_rooms(-1..0, -1..0, 1, 4);
        assert_eq!(rooms.len(), 121);
        assert_eq!((rooms[0].xy.name(), rooms[120].xy.name()), ("W10N10".into(), "W0N0".into()));
        let kinds = |k| rooms.iter().filter(|r| room_kind(r.xy) == k).count();
        assert_eq!([kinds(RoomKind::Highway), kinds(RoomKind::Keeper), kinds(RoomKind::Center), kinds(RoomKind::Normal)], [40, 8, 1, 72]);
        let by_xy: HashMap<String, &GeneratedRoom> = rooms.iter().map(|r| (r.xy.name(), r)).collect();
        for r in &rooms {
            let info = |k| r.info.get(k).cloned();
            assert!(connected(&r.terrain), "{} not connected", r.xy.name());
            assert_eq!(info("status"), Some(s("normal")));
            match room_kind(r.xy) {
                RoomKind::Highway => {
                    assert!(r.objects.is_empty() && info("bus") == Some(Val::Bool(true)), "{}", r.xy.name());
                    assert_eq!(info("depositType"), Some(s(deposit_type(r.xy))));
                }
                kind => {
                    assert_eq!(info("bus"), None);
                    assert_eq!((count(r, "mineral"), count(r, "controller")), (1, (kind == RoomKind::Normal) as usize), "{}", r.xy.name());
                    let sources: Vec<_> = r.objects.iter().filter(|o| kind_of(o) == Some("source")).collect();
                    let cap = if kind == RoomKind::Normal { 1500.0 } else { 4000.0 };
                    assert!(sources.iter().all(|o| o.get("energyCapacity") == Some(&Val::Num(cap)) && o.get("energy") == Some(&Val::Num(cap))));
                    // Two draws may land on the same tile (GEN-SOURCES GOTCHA), so counts can fall short.
                    assert!((1..=if kind == RoomKind::Normal { 2 } else { 3 }).contains(&sources.len()), "{}", r.xy.name());
                    assert_eq!(count(r, "extractor"), (kind != RoomKind::Normal) as usize);
                    assert_eq!(info("sourceKeepers"), Some(Val::Bool(kind == RoomKind::Keeper)));
                    if kind == RoomKind::Keeper {
                        assert!((2..=4).contains(&count(r, "keeperLair")), "{}", r.xy.name());
                    }
                }
            }
            // Exits equal the neighbour's facing edge; the bounding box is closed.
            for side in [TOP, RIGHT, BOTTOM, LEFT] {
                let mine = facing_edge(&r.terrain, (side + 2) % 4);
                match by_xy.get(&neighbor(r.xy, side).name()) {
                    Some(other) => assert_eq!(mine, facing_edge(&other.terrain, side), "{} side {side}", r.xy.name()),
                    None => assert!(mine.is_empty(), "{} border side {side} open", r.xy.name()),
                }
                assert!(mine.iter().all(|e| (2..=47).contains(e)));
            }
        }
        // W10N5 → "105" % 4 = 1 → metal; W0N0 → "00" → silicon (as in the default world).
        assert_eq!((deposit_type(at_name("W10N5")), deposit_type(at_name("W0N0"))), ("metal", "silicon"));
        // Keeper rooms carry the mineral lair in tile order before the mineral.
        let w6n6 = by_xy["W6N6"];
        let kinds: Vec<_> = w6n6.objects.iter().map(|o| kind_of(o).unwrap()).collect();
        assert_eq!(&kinds[kinds.len() - 2..], ["mineral", "extractor"]);
    }

    /// Regression: the mineral lair search ignored the source lairs, so seeds 13 and 30 put two keeperLair docs
    /// on one tile of W4N6.
    #[test]
    fn keeper_lairs_never_share_a_tile() {
        for seed in [13, 30] {
            for r in world_rooms(-1..0, -1..0, seed, 4).iter().filter(|r| room_kind(r.xy) == RoomKind::Keeper) {
                let lairs: Vec<_> = r.objects.iter().filter(|o| kind_of(o) == Some("keeperLair")).map(|o| (num(o, atom!("x")), num(o, atom!("y")))).collect();
                assert_eq!(lairs.iter().collect::<HashSet<_>>().len(), lairs.len(), "seed {seed} {}: {lairs:?}", r.xy.name());
            }
        }
    }

    #[test]
    fn deterministic_by_seed_not_by_threads() {
        let a = world_rooms(0..1, -1..0, 7, 1);
        assert!(a == world_rooms(0..1, -1..0, 7, 8));
        assert!(a != world_rooms(0..1, -1..0, 8, 8));
    }

    /// Checked against the maps that Krebs made before: a server's seed keeps its map.
    #[test]
    fn a_world_has_whole_sectors_and_keeps_its_seed() {
        for (width, rooms, first, last) in [(1, 121, "E0S0", "E10S10"), (2, 484, "W10N10", "E10S10"), (3, 1024, "W10N10", "E20S20")] {
            let mut world = World::new(Policy::new(1, Compat::Private));
            generate_sectors(&mut world, width, width, 1, 4).unwrap();
            let names = &world.meta.names;
            assert_eq!((names.len(), names[0].as_str(), names[rooms - 1].as_str()), (rooms, first, last));
            assert_eq!(world.terrain.iter().count(), rooms);
        }
        assert!(generate_sectors(&mut World::new(Policy::new(1, Compat::Private)), 0, 1, 1, 1).is_err());
        let all: String = world_rooms(-1..2, -1..2, 1, 4).iter().flat_map(|r| r.terrain.0.iter().map(|t| (b'0' + t) as char)).collect();
        assert_eq!(fnv1a(&all), TERRAIN_3X3_SEED_1);
    }

    const TERRAIN_3X3_SEED_1: u64 = 0x15f643fa12b50123;
}
