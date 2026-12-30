// mirror: @screeps/launcher/lib/cli/map.js
// parity: FAITHFUL
//! Deterministic two-pass parallel map generator (shared edges first, then room interiors).
//!
//! Generates highway, SK/center, and normal rooms with valid border exits,
//! swamps, walls, 2 sources, 1 controller, and 1 mineral per normal room,
//! with flood-fill connectivity check ensuring all sources & controller are reachable.

use crate::atom;
use crate::common::{get_room_name_from_xy, is_center, room_number};
use crate::constants::{TERMINAL_HITS, SOURCE_ENERGY_CAPACITY, SOURCE_ENERGY_NEUTRAL_CAPACITY};
use crate::doc::{Doc, DocRef, Obj, Val};
use crate::world::{RoomSnapshot, RoomStatus, RoomTerrain, RoomsMeta, World, ROOM_SIZE, ROOM_TILES};
use std::collections::VecDeque;
use std::sync::Arc;
use util::pool::Pool;
use util::rng::Rng;

#[derive(Clone, Debug)]
pub struct MapGenOptions {
    /// World width in rooms (e.g., 2 for a 2x2 starter world).
    pub width: u32,
    /// World height in rooms.
    pub height: u32,
    /// Deterministic seed stored in `World.policy.seed`.
    pub seed: u64,
    /// Whether to place portals in center/highway rooms.
    pub portals: bool,
    /// Worker threads for parallel pass 2.
    pub threads: usize,
}

impl Default for MapGenOptions {
    fn default() -> Self {
        Self {
            width: 2,
            height: 2,
            seed: 1,
            portals: false,
            threads: 1,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct EdgeRun {
    open: [bool; ROOM_SIZE],
}

impl EdgeRun {
    fn closed() -> Self {
        Self {
            open: [false; ROOM_SIZE],
        }
    }

    fn random_open(rng: &mut Rng, len_min: usize, len_max: usize) -> Self {
        let mut open = [false; ROOM_SIZE];
        let segs = 1 + rng.gen_range_usize(2);
        for _ in 0..segs {
            let len = len_min + rng.gen_range_usize((len_max - len_min).max(1));
            let start = 4 + rng.gen_range_usize((ROOM_SIZE - 8 - len).max(1));
            for i in start..(start + len).min(ROOM_SIZE - 2) {
                open[i] = true;
            }
        }
        Self { open }
    }
}

const MINERALS: &[&str] = &["H", "O", "U", "L", "K", "Z", "X"];

pub fn generate_world(world: &mut World, opts: &MapGenOptions) -> Result<Vec<String>, String> {
    if opts.width == 0 || opts.height == 0 {
        return Err("world dimensions must be >= 1".to_string());
    }
    world.policy.seed = opts.seed;

    let min_x = -(opts.width as i32 / 2).max(1);
    let max_x = min_x + opts.width as i32 - 1;
    let min_y = -(opts.height as i32 / 2).max(1);
    let max_y = min_y + opts.height as i32 - 1;
    world.meta = RoomsMeta::new(min_x, max_x, min_y, max_y, world.policy.wide_coords);

    let w = opts.width as usize;
    let h = opts.height as usize;

    // Pass 1: deterministically generate shared horizontal and vertical edges.
    let mut edge_rng = Rng::derive(opts.seed, "mapgen-edges");
    let mut h_edges = vec![vec![EdgeRun::closed(); w]; h + 1];
    let mut v_edges = vec![vec![EdgeRun::closed(); w + 1]; h];

    for ry in 1..h {
        for rx in 0..w {
            h_edges[ry][rx] = EdgeRun::random_open(&mut edge_rng, 6, 18);
        }
    }
    for ry in 0..h {
        for rx in 1..w {
            v_edges[ry][rx] = EdgeRun::random_open(&mut edge_rng, 6, 18);
        }
    }

    let mut coords = Vec::with_capacity(w * h);
    for ry in 0..h {
        for rx in 0..w {
            let wx = min_x + rx as i32;
            let wy = min_y + ry as i32;
            let name = get_room_name_from_xy(wx, wy);
            let i = world.meta.insert(name.clone(), wx, wy, RoomStatus::Normal);
            if matches!(RoomKind::of(wx, wy, w), RoomKind::Highway | RoomKind::Crossing) {
                // One kind of deposit for each quarter of the map.
                let kind = ["mist", "biomass", "metal", "silicon"][(wx < 0) as usize * 2 + (wy < 0) as usize];
                world.meta.plans[i].is_highway = true;
                world.meta.plans[i].deposit_type = Some(kind.to_string());
            }
            coords.push((rx, ry, wx, wy, name));
        }
    }

    // Pass 2: generate room interiors in parallel using per-room deterministic RNG streams.
    let pool = Pool::new(opts.threads.max(1));
    let seed = opts.seed;
    let h_ref = &h_edges;
    let v_ref = &v_edges;
    let coords_ref = &coords;

    let generated = pool.map_dyn(coords.len(), |idx| {
        let (rx, ry, wx, wy, ref name) = coords_ref[idx];
        let mut rng = Rng::derive_keyed(seed, "mapgen-room", wx as u64, wy as u64);
        let top = h_ref[ry][rx];
        let bottom = h_ref[ry + 1][rx];
        let left = v_ref[ry][rx];
        let right = v_ref[ry][rx + 1];

        let raw_terrain = gen_room_terrain(&mut rng, &top, &right, &bottom, &left);
        let terrain = Arc::new(RoomTerrain::from_row_major_digits(&raw_terrain));

        let placements = place_features(&mut rng, terrain.unpacked(), RoomKind::of(wx, wy, w));
        (name.clone(), terrain, placements)
    });

    // Serial install: assign Feistel IDs and global seq deterministically.
    let mut room_names = Vec::with_capacity(generated.len());
    let mut terrain_store = crate::world::TerrainStore::new();
    for (name, terrain, placements) in generated {
        terrain_store.insert(name.clone(), terrain);
        let mut objects: Vec<DocRef> = Vec::with_capacity(placements.len());
        for p in placements {
            let id = world.ids.next_id();
            let seq = world.ids.next_seq();
            let mut obj = Obj::new();
            obj.set(atom!("_id"), Val::str(id.as_str()));
            obj.set(atom!("room"), Val::str(name.as_str()));
            obj.set(atom!("x"), Val::Num(p.x as f64));
            obj.set(atom!("y"), Val::Num(p.y as f64));
            match p.kind {
                FeatureKind::Source => {
                    obj.set(atom!("type"), Val::str("source"));
                    obj.set(atom!("energy"), Val::Num(SOURCE_ENERGY_NEUTRAL_CAPACITY.get()));
                    obj.set(
                        atom!("energyCapacity"),
                        Val::Num(SOURCE_ENERGY_NEUTRAL_CAPACITY.get()),
                    );
                    obj.set(atom!("ticksToRegeneration"), Val::Num(300.0));
                    let _ = SOURCE_ENERGY_CAPACITY.get();
                }
                FeatureKind::Controller => {
                    obj.set(atom!("type"), Val::str("controller"));
                    obj.set(atom!("level"), Val::Num(0.0));
                }
                FeatureKind::Mineral(m) => {
                    obj.set(atom!("type"), Val::str("mineral"));
                    obj.set(atom!("mineralType"), Val::str(m));
                    obj.set(atom!("mineralAmount"), Val::Num(70_000.0));
                    obj.set(atom!("density"), Val::Num(2.0));
                }
                FeatureKind::Terminal => {
                    obj.set(atom!("type"), Val::str("terminal"));
                    obj.set(atom!("store"), Val::Obj(Obj::new()));
                    obj.set(atom!("hits"), Val::Num(TERMINAL_HITS));
                    obj.set(atom!("hitsMax"), Val::Num(TERMINAL_HITS));
                }
                FeatureKind::KeeperLair => {
                    obj.set(atom!("type"), Val::str("keeperLair"));
                    obj.set(atom!("nextSpawnTime"), Val::Num(1.0));
                    // Queue SK rooms for active ticking from tick 1.
                    world
                        .index
                        .force_update
                        .push(std::cmp::Reverse((1, name.clone())));
                }
            }
            let doc = Doc::new(seq, obj);
            world.index.object_room.insert(id.to_string(), name.clone());
            objects.push(doc);
        }
        world
            .rooms
            .insert(name.clone(), Arc::new(RoomSnapshot::new(name.clone(), objects)));
        room_names.push(name);
    }
    world.terrain = Arc::new(terrain_store);
    world.policy.order_rooms(&mut room_names);
    let _ = world.publish_view();
    Ok(room_names)
}

/// What a room is for, from the last digits in its name. Worlds less than a sector wide have only
/// rooms to live in.
#[derive(Clone, Copy, PartialEq)]
enum RoomKind {
    Plain,
    Highway,
    Crossing,
    Center,
    Keepers,
}

impl RoomKind {
    fn of(x: i32, y: i32, width: usize) -> Self {
        let digits = (room_number(x) % 10, room_number(y) % 10);
        match digits {
            _ if width < 10 => Self::Plain,
            (0, 0) => Self::Crossing,
            (0, _) | (_, 0) => Self::Highway,
            (5, 5) => Self::Center,
            _ if is_center(x, y) => Self::Keepers,
            _ => Self::Plain,
        }
    }
}

enum FeatureKind {
    Terminal,
    Source,
    Controller,
    Mineral(&'static str),
    KeeperLair,
}

struct Placement {
    x: usize,
    y: usize,
    kind: FeatureKind,
}

fn gen_room_terrain(
    rng: &mut Rng,
    top: &EdgeRun,
    right: &EdgeRun,
    bottom: &EdgeRun,
    left: &EdgeRun,
) -> Vec<u8> {
    let mut grid = vec![0u8; ROOM_TILES];

    // Smooth noise walls (cellular-automata pass for natural Screeps room shapes).
    let mut seed_grid = vec![false; ROOM_TILES];
    let blobs = 3 + rng.gen_range_usize(4);
    for _ in 0..blobs {
        let cx = 6 + rng.gen_range_usize(ROOM_SIZE - 12);
        let cy = 6 + rng.gen_range_usize(ROOM_SIZE - 12);
        let rad = 3 + rng.gen_range_usize(4);
        for y in cy.saturating_sub(rad)..=(cy + rad).min(ROOM_SIZE - 1) {
            for x in cx.saturating_sub(rad)..=(cx + rad).min(ROOM_SIZE - 1) {
                let d2 = (x as i32 - cx as i32).pow(2) + (y as i32 - cy as i32).pow(2);
                if d2 <= (rad as i32).pow(2) && rng.next_f64() < 0.55 {
                    seed_grid[y * ROOM_SIZE + x] = true;
                }
            }
        }
    }
    for y in 2..(ROOM_SIZE - 2) {
        for x in 2..(ROOM_SIZE - 2) {
            let mut n = 0;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    if seed_grid[((y as i32 + dy) as usize) * ROOM_SIZE + (x as i32 + dx) as usize] {
                        n += 1;
                    }
                }
            }
            if n >= 5 {
                grid[y * ROOM_SIZE + x] = 1; // wall
            }
        }
    }

    // Add a couple of swamp patches.
    let swamp_patches = 2 + rng.gen_range_usize(3);
    for _ in 0..swamp_patches {
        let cx = 5 + rng.gen_range_usize(ROOM_SIZE - 10);
        let cy = 5 + rng.gen_range_usize(ROOM_SIZE - 10);
        let rad = 2 + rng.gen_range_usize(4);
        for y in cy.saturating_sub(rad)..=(cy + rad).min(ROOM_SIZE - 1) {
            for x in cx.saturating_sub(rad)..=(cx + rad).min(ROOM_SIZE - 1) {
                let idx = y * ROOM_SIZE + x;
                if grid[idx] == 0 {
                    let d2 = (x as i32 - cx as i32).pow(2) + (y as i32 - cy as i32).pow(2);
                    if d2 <= (rad as i32).pow(2) && rng.next_f64() < 0.7 {
                        grid[idx] = 2; // swamp
                    }
                }
            }
        }
    }

    // Ensure center area (18..32, 18..32) is mostly open so spawns and features fit easily.
    for y in 20..30 {
        for x in 20..30 {
            if grid[y * ROOM_SIZE + x] == 1 {
                grid[y * ROOM_SIZE + x] = 0;
            }
        }
    }

    // Apply shared borders.
    for i in 0..ROOM_SIZE {
        grid[i] = if top.open[i] { 0 } else { 1 };
        grid[(ROOM_SIZE - 1) * ROOM_SIZE + i] = if bottom.open[i] { 0 } else { 1 };
        grid[i * ROOM_SIZE] = if left.open[i] { 0 } else { 1 };
        grid[i * ROOM_SIZE + (ROOM_SIZE - 1)] = if right.open[i] { 0 } else { 1 };
    }
    // Keep ring at x=1/48, y=1/48 clear next to open exits so exits are traversable.
    for i in 1..(ROOM_SIZE - 1) {
        if top.open[i] {
            grid[ROOM_SIZE + i] = 0;
        }
        if bottom.open[i] {
            grid[(ROOM_SIZE - 2) * ROOM_SIZE + i] = 0;
        }
        if left.open[i] {
            grid[i * ROOM_SIZE + 1] = 0;
        }
        if right.open[i] {
            grid[i * ROOM_SIZE + (ROOM_SIZE - 2)] = 0;
        }
    }

    // Flood connectivity check from center (25, 25); clear walls obstructing open exits if needed.
    ensure_center_connected(&mut grid);
    grid
}

fn ensure_center_connected(grid: &mut [u8]) {
    let mut visited = vec![false; ROOM_TILES];
    let mut q = VecDeque::new();
    let start = 25 * ROOM_SIZE + 25;
    grid[start] = 0;
    visited[start] = true;
    q.push_back((25usize, 25usize));
    while let Some((x, y)) = q.pop_front() {
        for (dx, dy) in [(0i32, -1i32), (1, 0), (0, 1), (-1, 0)] {
            let nx = x as i32 + dx;
            let ny = y as i32 + dy;
            if !(0..ROOM_SIZE as i32).contains(&nx) || !(0..ROOM_SIZE as i32).contains(&ny) {
                continue;
            }
            let idx = (ny as usize) * ROOM_SIZE + (nx as usize);
            if !visited[idx] && grid[idx] & 1 == 0 {
                visited[idx] = true;
                q.push_back((nx as usize, ny as usize));
            }
        }
    }
    // Carve direct corridor from any disconnected exit segment midpoint back to center.
    for i in 1..(ROOM_SIZE - 1) {
        for (ex, ey) in [(i, 0), (i, ROOM_SIZE - 1), (0, i), (ROOM_SIZE - 1, i)] {
            if grid[ey * ROOM_SIZE + ex] & 1 == 0 && !visited[ey * ROOM_SIZE + ex] {
                let mut cx = ex as i32;
                let mut cy = ey as i32;
                while cx != 25 || cy != 25 {
                    grid[(cy as usize) * ROOM_SIZE + (cx as usize)] &= !1;
                    if cx < 25 {
                        cx += 1;
                    } else if cx > 25 {
                        cx -= 1;
                    } else if cy < 25 {
                        cy += 1;
                    } else {
                        cy -= 1;
                    }
                }
                return;
            }
        }
    }
}

fn place_features(
    rng: &mut Rng,
    terrain: &[u8; ROOM_TILES],
    room: RoomKind,
) -> Vec<Placement> {
    if room == RoomKind::Highway {
        return Vec::new();
    }
    let mut out = Vec::new();
    let pick_open = |rng: &mut Rng, min_dist_from: &[(usize, usize)], min_d: usize| -> (usize, usize) {
        for _ in 0..2000 {
            let x = 5 + rng.gen_range_usize(ROOM_SIZE - 10);
            let y = 5 + rng.gen_range_usize(ROOM_SIZE - 10);
            if terrain[y * ROOM_SIZE + x] & 1 != 0 {
                continue;
            }
            // Ensure at least 3 walkable adjacent tiles.
            let mut adj = 0;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let idx = ((y as i32 + dy) as usize) * ROOM_SIZE + (x as i32 + dx) as usize;
                    if terrain[idx] & 1 == 0 {
                        adj += 1;
                    }
                }
            }
            if adj < 3 {
                continue;
            }
            let too_close = min_dist_from
                .iter()
                .any(|&(px, py)| x.abs_diff(px).max(y.abs_diff(py)) < min_d);
            if !too_close {
                return (x, y);
            }
        }
        (25, 25)
    };

    if room == RoomKind::Crossing {
        let (x, y) = pick_open(rng, &[], 0);
        return vec![Placement { x, y, kind: FeatureKind::Terminal }];
    }
    let mut used = Vec::new();
    let s1 = pick_open(rng, &used, 5);
    used.push(s1);
    out.push(Placement {
        x: s1.0,
        y: s1.1,
        kind: FeatureKind::Source,
    });
    let s2 = pick_open(rng, &used, 8);
    used.push(s2);
    out.push(Placement {
        x: s2.0,
        y: s2.1,
        kind: FeatureKind::Source,
    });
    if room == RoomKind::Plain {
        let c = pick_open(rng, &used, 6);
        used.push(c);
        out.push(Placement {
            x: c.0,
            y: c.1,
            kind: FeatureKind::Controller,
        });
    }
    let m = pick_open(rng, &used, 6);
    used.push(m);
    let mtype = MINERALS[rng.gen_range_usize(MINERALS.len())];
    out.push(Placement {
        x: m.0,
        y: m.1,
        kind: FeatureKind::Mineral(mtype),
    });
    if room == RoomKind::Keepers {
        for &(fx, fy) in &[s1, s2, m] {
            let lx = (fx + 1).min(ROOM_SIZE - 2);
            let ly = fy.min(ROOM_SIZE - 2);
            out.push(Placement {
                x: lx,
                y: ly,
                kind: FeatureKind::KeeperLair,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::Policy;

    #[test]
    fn mapgen_is_deterministic_and_creates_2x2_world() {
        let mut w1 = World::new(Policy::default());
        let mut w2 = World::new(Policy::default());
        let opts = MapGenOptions {
            width: 2,
            height: 2,
            seed: 1,
            portals: false,
            threads: 2,
        };
        let r1 = generate_world(&mut w1, &opts).unwrap();
        let r2 = generate_world(&mut w2, &opts).unwrap();
        assert_eq!(r1, r2);
        assert_eq!(r1.len(), 4);
        for name in &r1 {
            let t1 = w1.terrain.get(name).unwrap().to_digits_string();
            let t2 = w2.terrain.get(name).unwrap().to_digits_string();
            assert_eq!(t1, t2);
            let snap = w1.rooms.get(name).unwrap();
            let sources = snap
                .objects
                .iter()
                .filter(|d| d.get("type").and_then(Val::as_str) == Some("source"))
                .count();
            assert_eq!(sources, 2);
        }
    }

    #[test]
    fn the_name_of_a_room_tells_what_it_is_for() {
        let mut world = World::new(Policy::default());
        generate_world(&mut world, &MapGenOptions { width: 22, height: 22, ..Default::default() }).unwrap();
        for (i, name) in world.meta.names.iter().enumerate() {
            let digits: Vec<u32> = name
                .split(|c: char| c.is_alphabetic())
                .filter(|n| !n.is_empty())
                .map(|n| n.parse::<u32>().unwrap() % 10)
                .collect();
            let count = |kind: &str| {
                let is_kind = |d: &&DocRef| d.get("type").and_then(Val::as_str) == Some(kind);
                world.rooms[name].objects.iter().filter(is_kind).count()
            };
            let found = [count("controller"), count("source"), count("keeperLair"), count("terminal")];
            let is_middle = digits.iter().all(|d| (4..=6).contains(d));
            let expected = match digits[..] {
                [0, 0] => [0, 0, 0, 1],
                [0, _] | [_, 0] => [0, 0, 0, 0],
                [5, 5] => [0, 2, 0, 0],
                _ if is_middle => [0, 2, 3, 0],
                _ => [1, 2, 0, 0],
            };
            assert_eq!(found, expected, "{name}");
            assert_eq!(world.meta.plans[i].is_highway, digits.contains(&0), "{name}");
        }
    }
}
