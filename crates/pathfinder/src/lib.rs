// mirror: @screeps/driver/native/src/pf.cc
// mirror: @screeps/driver/native/src/pf.h
// mirror: @screeps/driver/lib/path-finder.js
// parity: FAITHFUL
//! Exact Rust port of the Screeps native weighted JPS/A* pathfinder.
//!
//! Preserves column-major 2-bit terrain packing (625 B/room), exact binary
//! heap tie-breaking (`<=` bubble-up, `>=` sink favoring right child,
//! reverse linear-scan update), `(u32)(h as f64 * w)` truncation, which wraps around, exact
//! neighbor push order, option clamping, and `roomCallback` semantics.

use std::any::Any;
use std::collections::HashSet;
use std::sync::Arc;

pub const K_WORLD_SIZE: i32 = 255;
pub const K_MAX_ROOMS: usize = 64;
const ROOM_TILES: usize = 2500;
const OBSTACLE: u32 = u32::MAX;
const MAP_TABLE_SIZE: usize = 65536;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MapPos {
    pub xx: u8,
    pub yy: u8,
}

impl MapPos {
    #[inline]
    pub const fn new(xx: u8, yy: u8) -> Self {
        Self { xx, yy }
    }

    #[inline]
    pub const fn id(self) -> usize {
        ((self.yy as usize) << 8) | (self.xx as usize)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorldPos {
    pub xx: u32,
    pub yy: u32,
}

impl WorldPos {
    pub const NULL: Self = Self { xx: 0, yy: 0 };

    #[inline]
    pub const fn new(xx: u32, yy: u32) -> Self {
        Self { xx, yy }
    }

    #[inline]
    pub const fn is_null(self) -> bool {
        self.xx == 0 && self.yy == 0
    }

    #[inline]
    pub fn range_to(self, other: WorldPos) -> u32 {
        let dx = self.xx.abs_diff(other.xx);
        let dy = self.yy.abs_diff(other.yy);
        dx.max(dy)
    }

    #[inline]
    pub const fn map_pos(self) -> MapPos {
        MapPos {
            xx: (self.xx / 50) as u8,
            yy: (self.yy / 50) as u8,
        }
    }

    #[inline]
    pub fn in_direction(self, dir: u8) -> WorldPos {
        match dir {
            0 => WorldPos::new(self.xx, self.yy.wrapping_sub(1)), // TOP
            1 => WorldPos::new(self.xx.wrapping_add(1), self.yy.wrapping_sub(1)), // TOP_RIGHT
            2 => WorldPos::new(self.xx.wrapping_add(1), self.yy), // RIGHT
            3 => WorldPos::new(self.xx.wrapping_add(1), self.yy.wrapping_add(1)), // BOTTOM_RIGHT
            4 => WorldPos::new(self.xx, self.yy.wrapping_add(1)), // BOTTOM
            5 => WorldPos::new(self.xx.wrapping_sub(1), self.yy.wrapping_add(1)), // BOTTOM_LEFT
            6 => WorldPos::new(self.xx.wrapping_sub(1), self.yy), // LEFT
            7 => WorldPos::new(self.xx.wrapping_sub(1), self.yy.wrapping_sub(1)), // TOP_LEFT
            _ => self,
        }
    }

    #[inline]
    pub fn direction_to(self, pos: WorldPos) -> Option<u8> {
        let dx = pos.xx as i64 - self.xx as i64;
        let dy = pos.yy as i64 - self.yy as i64;
        if dx > 0 {
            if dy > 0 {
                Some(3)
            } else if dy < 0 {
                Some(1)
            } else {
                Some(2)
            }
        } else if dx < 0 {
            if dy > 0 {
                Some(5)
            } else if dy < 0 {
                Some(7)
            } else {
                Some(6)
            }
        } else if dy > 0 {
            Some(4)
        } else if dy < 0 {
            Some(0)
        } else {
            None
        }
    }
}

/// Parses a Screeps room name (e.g. `"W7N3"`, `"E1N1"`) to pathfinder `MapPos`.
pub fn parse_room_name(room_name: &str) -> Result<MapPos, &'static str> {
    let b = room_name.as_bytes();
    if b.len() < 4 {
        return Err("Invalid room name");
    }
    let dir_x = b[0];
    if dir_x != b'W' && dir_x != b'E' {
        return Err("Invalid room name");
    }
    let mut i = 1;
    let x_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == x_start || i >= b.len() {
        return Err("Invalid room name");
    }
    let x_num: i32 = room_name[x_start..i]
        .parse()
        .map_err(|_| "Invalid room name")?;
    let dir_y = b[i];
    if dir_y != b'N' && dir_y != b'S' {
        return Err("Invalid room name");
    }
    i += 1;
    let y_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == y_start || i != b.len() {
        return Err("Invalid room name");
    }
    let y_num: i32 = room_name[y_start..i]
        .parse()
        .map_err(|_| "Invalid room name")?;

    let half = K_WORLD_SIZE >> 1;
    let rx = half + if dir_x == b'W' { -x_num } else { x_num + 1 };
    let ry = half + if dir_y == b'N' { -y_num } else { y_num + 1 };
    if !(0..=K_WORLD_SIZE).contains(&rx) || !(0..=K_WORLD_SIZE).contains(&ry) {
        return Err("Invalid room name");
    }
    Ok(MapPos::new(rx as u8, ry as u8))
}

pub fn generate_room_name(xx: u8, yy: u8) -> String {
    let half = K_WORLD_SIZE >> 1;
    let x = xx as i32;
    let y = yy as i32;
    let (dx, nx) = if x <= half {
        ('W', half - x)
    } else {
        ('E', x - half - 1)
    };
    let (dy, ny) = if y <= half {
        ('N', half - y)
    } else {
        ('S', y - half - 1)
    };
    format!("{dx}{nx}{dy}{ny}")
}

/// Packs row-major terrain string/slice (`y * 50 + x`, digits `'0'..='3'` or `0..=3`)
/// into Screeps column-major 2-bit packed representation (625 bytes).
pub fn pack_terrain_from_row_major(terrain: &[u8]) -> [u8; 625] {
    assert_eq!(terrain.len(), 2500);
    let mut pack = [0u8; 625];
    for xx in 0..50usize {
        for yy in 0..50usize {
            let raw = terrain[yy * 50 + xx];
            let bit = if raw >= b'0' { raw - b'0' } else { raw } & 0x03;
            let ii = xx * 50 + yy;
            let byte_idx = ii / 4;
            let shift = (ii % 4) * 2;
            pack[byte_idx] = (pack[byte_idx] & !(0x03 << shift)) | (bit << shift);
        }
    }
    pack
}

/// Column-major 2-bit terrain lookup for one room.
#[inline]
pub fn lookup_packed_terrain(bits: &[u8; 625], xx: u8, yy: u8) -> u8 {
    let index = (xx as usize) * 50 + (yy as usize);
    (bits[index / 4] >> ((index % 4) * 2)) & 0x03
}

/// Immutable terrain store shared across pathfinder instances.
#[derive(Clone, Default)]
pub struct PfTerrain {
    rooms: Vec<Option<Arc<[u8; 625]>>>,
}

impl PfTerrain {
    pub fn new() -> Self {
        Self {
            rooms: vec![None; MAP_TABLE_SIZE],
        }
    }

    pub fn set_room(&mut self, pos: MapPos, bits: Arc<[u8; 625]>) {
        self.rooms[pos.id()] = Some(bits);
    }

    pub fn get(&self, pos: MapPos) -> Option<&[u8; 625]> {
        self.rooms[pos.id()].as_deref()
    }
}

/// Callback return value matching Screeps `roomCallback(roomName)`.
pub enum RoomCbResult {
    /// Use default terrain only (`undefined` / falsy non-`false`).
    Default,
    /// Block room completely without counting toward `maxRooms` (`false`).
    Blocked,
    /// Column-major 2500-byte CostMatrix (`x * 50 + y`).
    CostMatrix(Vec<u8>),
    /// The same, read where the bot keeps it: what a later callback writes in it counts from then on.
    LiveMatrix(LiveMatrix),
}

/// A cost matrix that somebody else can change during the search. The official pathfinder reads a bot's matrix in
/// place, so a bot that uses one matrix for several rooms gets the values of the last one in all of them.
pub struct LiveMatrix {
    tiles: *const u8,
    _owner: Box<dyn Any + Send>,
}

// SAFETY: it is read only during the search it was given to, on the thread of that search. Until the next
// search lets go of it, only its owner moves along, and that may be dropped anywhere.
unsafe impl Send for LiveMatrix {}

impl LiveMatrix {
    /// # Safety
    /// `tiles` must point to 2500 bytes that stay there for as long as `owner` lives, and only the thread that
    /// searches may change them.
    pub unsafe fn new(tiles: *const u8, owner: Box<dyn Any + Send>) -> Self {
        Self { tiles, _owner: owner }
    }

    #[inline]
    fn get(&self, tile: usize) -> u8 {
        assert!(tile < ROOM_TILES);
        // SAFETY: within the 2500 bytes that `new` was promised.
        unsafe { *self.tiles.add(tile) }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Goal {
    pub pos: WorldPos,
    pub range: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct SearchOptions {
    pub plain_cost: u32,
    pub swamp_cost: u32,
    pub heuristic_weight: f64,
    pub max_ops: u32,
    pub max_cost: u32,
    pub max_rooms: u8,
    pub flee: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            plain_cost: 1,
            swamp_cost: 5,
            heuristic_weight: 1.2,
            max_ops: 2000,
            max_cost: u32::MAX,
            max_rooms: 16,
            flee: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchResult {
    pub path: Vec<WorldPos>,
    pub ops: u32,
    pub cost: u32,
    pub incomplete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchError {
    MissingTerrain(MapPos),
    CallbackError(String),
    Terminated,
}

#[inline]
const fn is_border_pos(val: u32) -> bool {
    (val + 1) % 50 < 2
}

#[inline]
const fn is_near_border_pos(val: u32) -> bool {
    (val + 2) % 50 < 4
}

struct OpenClosed {
    list: Vec<u32>,
    marker: u32,
}

impl OpenClosed {
    fn new(cap: usize) -> Self {
        Self {
            list: vec![0; cap],
            marker: 1,
        }
    }

    fn clear(&mut self) {
        if u32::MAX - 2 <= self.marker {
            self.list.fill(0);
            self.marker = 1;
        } else {
            self.marker += 2;
        }
    }

    #[inline]
    fn is_open(&self, idx: usize) -> bool {
        self.list[idx] == self.marker
    }

    #[inline]
    fn is_closed(&self, idx: usize) -> bool {
        self.list[idx] == self.marker + 1
    }

    #[inline]
    fn open(&mut self, idx: usize) {
        self.list[idx] = self.marker;
    }

    #[inline]
    fn close(&mut self, idx: usize) {
        self.list[idx] = self.marker + 1;
    }
}

struct BinaryHeap {
    priorities: Vec<u32>,
    heap: Vec<u32>,
    size: usize,
}

impl BinaryHeap {
    fn new(cap: usize) -> Self {
        Self {
            priorities: vec![0; cap],
            heap: vec![0; cap / 8 + 16],
            size: 0,
        }
    }

    #[inline]
    fn empty(&self) -> bool {
        self.size == 0
    }

    #[inline]
    fn priority(&self, idx: u32) -> u32 {
        self.priorities[idx as usize]
    }

    fn clear(&mut self) {
        self.size = 0;
    }

    fn pop(&mut self) -> (u32, u32) {
        let top = self.heap[1];
        let ret = (top, self.priorities[top as usize]);
        self.heap[1] = self.heap[self.size];
        self.size -= 1;
        let mut vv = 1usize;
        loop {
            let uu = vv;
            let left = uu << 1;
            let right = left + 1;
            if right <= self.size {
                if self.priorities[self.heap[uu] as usize]
                    >= self.priorities[self.heap[left] as usize]
                {
                    vv = left;
                }
                if self.priorities[self.heap[vv] as usize]
                    >= self.priorities[self.heap[right] as usize]
                {
                    vv = right;
                }
            } else if left <= self.size
                && self.priorities[self.heap[uu] as usize]
                    >= self.priorities[self.heap[left] as usize]
            {
                vv = left;
            }
            if uu != vv {
                self.heap.swap(uu, vv);
            } else {
                break;
            }
        }
        ret
    }

    fn insert(&mut self, idx: u32, priority: u32) {
        if self.size == self.heap.len() - 1 {
            self.heap.resize(self.heap.len() * 2, 0);
        }
        self.priorities[idx as usize] = priority;
        self.size += 1;
        self.heap[self.size] = idx;
        self.bubble_up(self.size);
    }

    fn update(&mut self, idx: u32, priority: u32) {
        let mut ii = self.size;
        while ii > 0 {
            if self.heap[ii] == idx {
                self.priorities[idx as usize] = priority;
                self.bubble_up(ii);
                return;
            }
            ii -= 1;
        }
    }

    #[inline]
    fn bubble_up(&mut self, mut ii: usize) {
        while ii != 1 {
            let parent = ii >> 1;
            if self.priorities[self.heap[ii] as usize]
                <= self.priorities[self.heap[parent] as usize]
            {
                self.heap.swap(ii, parent);
                ii = parent;
            } else {
                return;
            }
        }
    }
}

struct RoomInfo {
    terrain: Arc<[u8; 625]>,
    cost_matrix: Option<LiveMatrix>,
    pos: MapPos,
}

impl RoomInfo {
    #[inline]
    fn look_terrain(&self, xx: u8, yy: u8) -> u8 {
        if let Some(cm) = &self.cost_matrix {
            let v = cm.get((xx as usize) * 50 + (yy as usize));
            if v != 0 {
                return v;
            }
        }
        lookup_packed_terrain(&self.terrain, xx, yy)
    }
}

/// Reusable pathfinder workspace (one per runner worker thread).
pub struct PathFinder {
    room_table: Vec<RoomInfo>,
    reverse_room_table: Vec<u32>,
    blocked_rooms: HashSet<MapPos>,
    parents: Vec<u32>,
    open_closed: OpenClosed,
    heap: BinaryHeap,
    look_table: [u32; 4],
    heuristic_weight: f64,
    max_rooms: usize,
    flee: bool,
    goals: Vec<Goal>,
}

impl Default for PathFinder {
    fn default() -> Self {
        Self::new()
    }
}

impl PathFinder {
    pub fn new() -> Self {
        let cap = ROOM_TILES * K_MAX_ROOMS;
        Self {
            room_table: Vec::with_capacity(K_MAX_ROOMS),
            reverse_room_table: vec![0; MAP_TABLE_SIZE],
            blocked_rooms: HashSet::new(),
            parents: vec![0; cap],
            open_closed: OpenClosed::new(cap),
            heap: BinaryHeap::new(cap),
            look_table: [OBSTACLE; 4],
            heuristic_weight: 1.2,
            max_rooms: 16,
            flee: false,
            goals: Vec::new(),
        }
    }

    pub fn search<F, T>(
        &mut self,
        terrain: &PfTerrain,
        origin: WorldPos,
        goals: &[Goal],
        opts: SearchOptions,
        mut room_callback: Option<&mut F>,
        mut should_terminate: T,
    ) -> Result<SearchResult, SearchError>
    where
        F: FnMut(MapPos) -> Result<RoomCbResult, String>,
        T: FnMut() -> bool,
    {
        for ri in self.room_table.drain(..) {
            self.reverse_room_table[ri.pos.id()] = 0;
        }
        self.blocked_rooms.clear();
        self.goals.clear();
        self.goals.extend_from_slice(goals);
        self.open_closed.clear();
        self.heap.clear();

        self.look_table = [OBSTACLE, OBSTACLE, OBSTACLE, OBSTACLE];
        self.look_table[0] = opts.plain_cost;
        self.look_table[2] = opts.swamp_cost;
        self.max_rooms = (opts.max_rooms as usize).clamp(1, K_MAX_ROOMS);
        self.heuristic_weight = opts.heuristic_weight;
        self.flee = opts.flee;

        let mut ops_remaining = opts.max_ops;
        let mut min_node_h_cost = OBSTACLE;
        let mut min_node_g_cost = OBSTACLE;

        if self.heuristic(origin) == 0 {
            return Ok(SearchResult {
                path: Vec::new(),
                ops: 0,
                cost: 0,
                incomplete: false,
            });
        }

        if self.room_index_from_pos(terrain, origin.map_pos(), &mut room_callback)? == 0 {
            return Ok(SearchResult {
                path: Vec::new(),
                ops: 0,
                cost: 0,
                incomplete: true,
            });
        }

        let mut min_node = self.index_from_pos(terrain, origin, &mut room_callback)?;
        self.astar(terrain, min_node, origin, 0, &mut room_callback)?;

        while !self.heap.empty() && ops_remaining > 0 {
            let (cur_idx, cur_f) = self.heap.pop();
            self.open_closed.close(cur_idx as usize);

            let pos = self.pos_from_index(cur_idx);
            let h_cost = self.heuristic(pos);
            let hw_h = (h_cost as f64 * self.heuristic_weight) as i64 as u32;
            let g_cost = cur_f.wrapping_sub(hw_h);

            if h_cost == 0 {
                min_node = cur_idx;
                min_node_h_cost = 0;
                min_node_g_cost = g_cost;
                break;
            } else if h_cost < min_node_h_cost {
                min_node = cur_idx;
                min_node_h_cost = h_cost;
                min_node_g_cost = g_cost;
            }
            if g_cost.wrapping_add(h_cost) > opts.max_cost {
                break;
            }

            self.jps(terrain, cur_idx, pos, g_cost, &mut room_callback)?;
            ops_remaining -= 1;

            if should_terminate() {
                return Err(SearchError::Terminated);
            }
        }

        let mut path = Vec::new();
        let mut index = min_node;
        let mut pos = self.pos_from_index(index);
        while pos != origin {
            path.push(pos);
            index = self.parents[index as usize];
            let next = self.pos_from_index(index);
            if next.range_to(pos) > 1 {
                if let Some(dir) = pos.direction_to(next) {
                    loop {
                        pos = pos.in_direction(dir);
                        path.push(pos);
                        if pos.range_to(next) <= 1 {
                            break;
                        }
                    }
                }
            }
            pos = next;
        }
        path.reverse();

        Ok(SearchResult {
            path,
            ops: opts.max_ops - ops_remaining,
            cost: min_node_g_cost,
            incomplete: min_node_h_cost != 0,
        })
    }

    fn room_index_from_pos<F>(
        &mut self,
        terrain: &PfTerrain,
        map_pos: MapPos,
        room_callback: &mut Option<&mut F>,
    ) -> Result<u32, SearchError>
    where
        F: FnMut(MapPos) -> Result<RoomCbResult, String>,
    {
        let existing = self.reverse_room_table[map_pos.id()];
        if existing != 0 {
            return Ok(existing);
        }
        if self.room_table.len() >= self.max_rooms {
            return Ok(0);
        }
        if self.blocked_rooms.contains(&map_pos) {
            return Ok(0);
        }
        let Some(bits) = terrain.rooms[map_pos.id()].clone() else {
            return Err(SearchError::MissingTerrain(map_pos));
        };
        let mut cost_matrix = None;
        if let Some(cb) = room_callback.as_mut() {
            match cb(map_pos).map_err(SearchError::CallbackError)? {
                RoomCbResult::Default => {}
                RoomCbResult::Blocked => {
                    self.blocked_rooms.insert(map_pos);
                    return Ok(0);
                }
                RoomCbResult::CostMatrix(cm) => {
                    if cm.len() == ROOM_TILES {
                        let tiles = cm.as_ptr();
                        // SAFETY: the bytes of a `Vec` stay in place when it moves, and nobody can change this one.
                        cost_matrix = Some(unsafe { LiveMatrix::new(tiles, Box::new(cm)) });
                    }
                }
                RoomCbResult::LiveMatrix(live) => cost_matrix = Some(live),
            }
        }
        self.room_table.push(RoomInfo {
            terrain: bits,
            cost_matrix,
            pos: map_pos,
        });
        let idx = self.room_table.len() as u32;
        self.reverse_room_table[map_pos.id()] = idx;
        Ok(idx)
    }

    fn index_from_pos<F>(
        &mut self,
        terrain: &PfTerrain,
        pos: WorldPos,
        room_callback: &mut Option<&mut F>,
    ) -> Result<u32, SearchError>
    where
        F: FnMut(MapPos) -> Result<RoomCbResult, String>,
    {
        let ri = self.room_index_from_pos(terrain, pos.map_pos(), room_callback)?;
        debug_assert!(ri != 0);
        Ok((ri - 1) * (ROOM_TILES as u32) + (pos.xx % 50) * 50 + (pos.yy % 50))
    }

    #[inline]
    fn pos_from_index(&self, index: u32) -> WorldPos {
        let ri = (index / ROOM_TILES as u32) as usize;
        let info = &self.room_table[ri];
        let coord = index - (ri as u32) * (ROOM_TILES as u32);
        WorldPos::new(
            coord / 50 + (info.pos.xx as u32) * 50,
            coord % 50 + (info.pos.yy as u32) * 50,
        )
    }

    fn push_node<F>(
        &mut self,
        terrain: &PfTerrain,
        parent_index: u32,
        node: WorldPos,
        g_cost: u32,
        room_callback: &mut Option<&mut F>,
    ) -> Result<(), SearchError>
    where
        F: FnMut(MapPos) -> Result<RoomCbResult, String>,
    {
        let index = self.index_from_pos(terrain, node, room_callback)?;
        if self.open_closed.is_closed(index as usize) {
            return Ok(());
        }
        let h_cost = (self.heuristic(node) as f64 * self.heuristic_weight) as i64 as u32;
        let f_cost = h_cost.wrapping_add(g_cost);

        if self.open_closed.is_open(index as usize) {
            if self.heap.priority(index) > f_cost {
                self.heap.update(index, f_cost);
                self.parents[index as usize] = parent_index;
            }
        } else {
            self.heap.insert(index, f_cost);
            self.open_closed.open(index as usize);
            self.parents[index as usize] = parent_index;
        }
        Ok(())
    }

    fn look<F>(
        &mut self,
        terrain: &PfTerrain,
        pos: WorldPos,
        room_callback: &mut Option<&mut F>,
    ) -> Result<u32, SearchError>
    where
        F: FnMut(MapPos) -> Result<RoomCbResult, String>,
    {
        let ri = self.room_index_from_pos(terrain, pos.map_pos(), room_callback)?;
        if ri == 0 {
            return Ok(OBSTACLE);
        }
        let info = &self.room_table[(ri - 1) as usize];
        let lx = (pos.xx % 50) as u8;
        let ly = (pos.yy % 50) as u8;
        if let Some(cm) = &info.cost_matrix {
            let tmp = cm.get((lx as usize) * 50 + (ly as usize));
            if tmp != 0 {
                return Ok(if tmp == 0xff { OBSTACLE } else { tmp as u32 });
            }
        }
        let t = info.look_terrain(lx, ly);
        Ok(if (t as usize) < 4 {
            self.look_table[t as usize]
        } else {
            OBSTACLE
        })
    }

    fn heuristic(&self, pos: WorldPos) -> u32 {
        if self.flee {
            let mut ret = 0u32;
            for g in &self.goals {
                let dist = pos.range_to(g.pos);
                if dist < g.range {
                    ret = ret.max(g.range - dist);
                }
            }
            ret
        } else {
            let mut ret = OBSTACLE;
            for g in &self.goals {
                let dist = pos.range_to(g.pos);
                if dist > g.range {
                    ret = ret.min(dist - g.range);
                } else {
                    ret = 0;
                }
            }
            ret
        }
    }

    fn astar<F>(
        &mut self,
        terrain: &PfTerrain,
        index: u32,
        pos: WorldPos,
        g_cost: u32,
        room_callback: &mut Option<&mut F>,
    ) -> Result<(), SearchError>
    where
        F: FnMut(MapPos) -> Result<RoomCbResult, String>,
    {
        for dir in 0..8u8 {
            let neighbor = pos.in_direction(dir);
            if pos.xx % 50 == 0 {
                if (neighbor.xx % 50 == 49 && pos.yy != neighbor.yy) || pos.xx == neighbor.xx {
                    continue;
                }
            } else if pos.xx % 50 == 49 {
                if (neighbor.xx % 50 == 0 && pos.yy != neighbor.yy) || pos.xx == neighbor.xx {
                    continue;
                }
            } else if pos.yy % 50 == 0 {
                if (neighbor.yy % 50 == 49 && pos.xx != neighbor.xx) || pos.yy == neighbor.yy {
                    continue;
                }
            } else if pos.yy % 50 == 49
                && ((neighbor.yy % 50 == 0 && pos.xx != neighbor.xx) || pos.yy == neighbor.yy)
            {
                continue;
            }
            let n_cost = self.look(terrain, neighbor, room_callback)?;
            if n_cost == OBSTACLE {
                continue;
            }
            self.push_node(terrain, index, neighbor, g_cost + n_cost, room_callback)?;
        }
        Ok(())
    }

    fn jump_x<F>(
        &mut self,
        terrain: &PfTerrain,
        cost: u32,
        mut pos: WorldPos,
        dx: i32,
        room_callback: &mut Option<&mut F>,
    ) -> Result<WorldPos, SearchError>
    where
        F: FnMut(MapPos) -> Result<RoomCbResult, String>,
    {
        let mut prev_u = self.look(terrain, WorldPos::new(pos.xx, pos.yy - 1), room_callback)?;
        let mut prev_d = self.look(terrain, WorldPos::new(pos.xx, pos.yy + 1), room_callback)?;
        loop {
            if self.heuristic(pos) == 0 || is_near_border_pos(pos.xx) {
                break;
            }
            let nx = (pos.xx as i32 + dx) as u32;
            let cost_u = self.look(terrain, WorldPos::new(nx, pos.yy - 1), room_callback)?;
            let cost_d = self.look(terrain, WorldPos::new(nx, pos.yy + 1), room_callback)?;
            if (cost_u != OBSTACLE && prev_u != cost) || (cost_d != OBSTACLE && prev_d != cost) {
                break;
            }
            prev_u = cost_u;
            prev_d = cost_d;
            pos.xx = nx;

            let jc = self.look(terrain, pos, room_callback)?;
            if jc == OBSTACLE {
                return Ok(WorldPos::NULL);
            } else if jc != cost {
                break;
            }
        }
        Ok(pos)
    }

    fn jump_y<F>(
        &mut self,
        terrain: &PfTerrain,
        cost: u32,
        mut pos: WorldPos,
        dy: i32,
        room_callback: &mut Option<&mut F>,
    ) -> Result<WorldPos, SearchError>
    where
        F: FnMut(MapPos) -> Result<RoomCbResult, String>,
    {
        let mut prev_l = self.look(terrain, WorldPos::new(pos.xx - 1, pos.yy), room_callback)?;
        let mut prev_r = self.look(terrain, WorldPos::new(pos.xx + 1, pos.yy), room_callback)?;
        loop {
            if self.heuristic(pos) == 0 || is_near_border_pos(pos.yy) {
                break;
            }
            let ny = (pos.yy as i32 + dy) as u32;
            let cost_l = self.look(terrain, WorldPos::new(pos.xx - 1, ny), room_callback)?;
            let cost_r = self.look(terrain, WorldPos::new(pos.xx + 1, ny), room_callback)?;
            if (cost_l != OBSTACLE && prev_l != cost) || (cost_r != OBSTACLE && prev_r != cost) {
                break;
            }
            prev_l = cost_l;
            prev_r = cost_r;
            pos.yy = ny;

            let jc = self.look(terrain, pos, room_callback)?;
            if jc == OBSTACLE {
                return Ok(WorldPos::NULL);
            } else if jc != cost {
                break;
            }
        }
        Ok(pos)
    }

    fn jump_xy<F>(
        &mut self,
        terrain: &PfTerrain,
        cost: u32,
        mut pos: WorldPos,
        dx: i32,
        dy: i32,
        room_callback: &mut Option<&mut F>,
    ) -> Result<WorldPos, SearchError>
    where
        F: FnMut(MapPos) -> Result<RoomCbResult, String>,
    {
        let mut prev_x = self.look(
            terrain,
            WorldPos::new((pos.xx as i32 - dx) as u32, pos.yy),
            room_callback,
        )?;
        let mut prev_y = self.look(
            terrain,
            WorldPos::new(pos.xx, (pos.yy as i32 - dy) as u32),
            room_callback,
        )?;
        loop {
            if self.heuristic(pos) == 0
                || is_near_border_pos(pos.xx)
                || is_near_border_pos(pos.yy)
            {
                break;
            }
            let px_minus = (pos.xx as i32 - dx) as u32;
            let px_plus = (pos.xx as i32 + dx) as u32;
            let py_minus = (pos.yy as i32 - dy) as u32;
            let py_plus = (pos.yy as i32 + dy) as u32;
            if (self.look(terrain, WorldPos::new(px_minus, py_plus), room_callback)? != OBSTACLE
                && prev_x != cost)
                || (self.look(terrain, WorldPos::new(px_plus, py_minus), room_callback)?
                    != OBSTACLE
                    && prev_y != cost)
            {
                break;
            }
            prev_x = self.look(terrain, WorldPos::new(pos.xx, py_plus), room_callback)?;
            prev_y = self.look(terrain, WorldPos::new(px_plus, pos.yy), room_callback)?;
            if (prev_y != OBSTACLE
                && !self
                    .jump_x(terrain, cost, WorldPos::new(px_plus, pos.yy), dx, room_callback)?
                    .is_null())
                || (prev_x != OBSTACLE
                    && !self
                        .jump_y(terrain, cost, WorldPos::new(pos.xx, py_plus), dy, room_callback)?
                        .is_null())
            {
                break;
            }

            pos.xx = px_plus;
            pos.yy = py_plus;

            let jc = self.look(terrain, pos, room_callback)?;
            if jc == OBSTACLE {
                return Ok(WorldPos::NULL);
            } else if jc != cost {
                break;
            }
        }
        Ok(pos)
    }

    fn jump<F>(
        &mut self,
        terrain: &PfTerrain,
        cost: u32,
        pos: WorldPos,
        dx: i32,
        dy: i32,
        room_callback: &mut Option<&mut F>,
    ) -> Result<WorldPos, SearchError>
    where
        F: FnMut(MapPos) -> Result<RoomCbResult, String>,
    {
        if dx != 0 {
            if dy != 0 {
                self.jump_xy(terrain, cost, pos, dx, dy, room_callback)
            } else {
                self.jump_x(terrain, cost, pos, dx, room_callback)
            }
        } else {
            self.jump_y(terrain, cost, pos, dy, room_callback)
        }
    }

    fn jps<F>(
        &mut self,
        terrain: &PfTerrain,
        index: u32,
        pos: WorldPos,
        g_cost: u32,
        room_callback: &mut Option<&mut F>,
    ) -> Result<(), SearchError>
    where
        F: FnMut(MapPos) -> Result<RoomCbResult, String>,
    {
        let parent = self.pos_from_index(self.parents[index as usize]);
        let dx: i32 = if pos.xx > parent.xx {
            1
        } else if pos.xx < parent.xx {
            -1
        } else {
            0
        };
        let dy: i32 = if pos.yy > parent.yy {
            1
        } else if pos.yy < parent.yy {
            -1
        } else {
            0
        };

        let mut neighbors = [WorldPos::NULL; 3];
        let mut count = 0usize;
        if pos.xx % 50 == 0 {
            if dx == -1 {
                neighbors[0] = WorldPos::new(pos.xx - 1, pos.yy);
                count = 1;
            } else if dx == 1 {
                neighbors[0] = WorldPos::new(pos.xx + 1, pos.yy - 1);
                neighbors[1] = WorldPos::new(pos.xx + 1, pos.yy);
                neighbors[2] = WorldPos::new(pos.xx + 1, pos.yy + 1);
                count = 3;
            }
        } else if pos.xx % 50 == 49 {
            if dx == 1 {
                neighbors[0] = WorldPos::new(pos.xx + 1, pos.yy);
                count = 1;
            } else if dx == -1 {
                neighbors[0] = WorldPos::new(pos.xx - 1, pos.yy - 1);
                neighbors[1] = WorldPos::new(pos.xx - 1, pos.yy);
                neighbors[2] = WorldPos::new(pos.xx - 1, pos.yy + 1);
                count = 3;
            }
        } else if pos.yy % 50 == 0 {
            if dy == -1 {
                neighbors[0] = WorldPos::new(pos.xx, pos.yy - 1);
                count = 1;
            } else if dy == 1 {
                neighbors[0] = WorldPos::new(pos.xx - 1, pos.yy + 1);
                neighbors[1] = WorldPos::new(pos.xx, pos.yy + 1);
                neighbors[2] = WorldPos::new(pos.xx + 1, pos.yy + 1);
                count = 3;
            }
        } else if pos.yy % 50 == 49 {
            if dy == 1 {
                neighbors[0] = WorldPos::new(pos.xx, pos.yy + 1);
                count = 1;
            } else if dy == -1 {
                neighbors[0] = WorldPos::new(pos.xx - 1, pos.yy - 1);
                neighbors[1] = WorldPos::new(pos.xx, pos.yy - 1);
                neighbors[2] = WorldPos::new(pos.xx + 1, pos.yy - 1);
                count = 3;
            }
        }

        if count != 0 {
            for &n in &neighbors[..count] {
                let n_cost = self.look(terrain, n, room_callback)?;
                if n_cost == OBSTACLE {
                    continue;
                }
                self.push_node(terrain, index, n, g_cost + n_cost, room_callback)?;
            }
            return Ok(());
        }

        let border_dx: i32 = if pos.xx % 50 == 1 {
            -1
        } else if pos.xx % 50 == 48 {
            1
        } else {
            0
        };
        let border_dy: i32 = if pos.yy % 50 == 1 {
            -1
        } else if pos.yy % 50 == 48 {
            1
        } else {
            0
        };

        let cost = self.look(terrain, pos, room_callback)?;
        if dx != 0 {
            let neighbor = WorldPos::new((pos.xx as i32 + dx) as u32, pos.yy);
            let n_cost = self.look(terrain, neighbor, room_callback)?;
            if n_cost != OBSTACLE {
                if border_dy == 0 {
                    self.jump_neighbor(terrain, pos, index, neighbor, g_cost, cost, n_cost, room_callback)?;
                } else {
                    self.push_node(terrain, index, neighbor, g_cost + n_cost, room_callback)?;
                }
            }
        }
        if dy != 0 {
            let neighbor = WorldPos::new(pos.xx, (pos.yy as i32 + dy) as u32);
            let n_cost = self.look(terrain, neighbor, room_callback)?;
            if n_cost != OBSTACLE {
                if border_dx == 0 {
                    self.jump_neighbor(terrain, pos, index, neighbor, g_cost, cost, n_cost, room_callback)?;
                } else {
                    self.push_node(terrain, index, neighbor, g_cost + n_cost, room_callback)?;
                }
            }
        }

        if dx != 0 {
            if dy != 0 {
                let px_plus = (pos.xx as i32 + dx) as u32;
                let px_minus = (pos.xx as i32 - dx) as u32;
                let py_plus = (pos.yy as i32 + dy) as u32;
                let py_minus = (pos.yy as i32 - dy) as u32;

                let neighbor = WorldPos::new(px_plus, py_plus);
                let n_cost = self.look(terrain, neighbor, room_callback)?;
                if n_cost != OBSTACLE {
                    self.jump_neighbor(terrain, pos, index, neighbor, g_cost, cost, n_cost, room_callback)?;
                }
                if self.look(terrain, WorldPos::new(px_minus, pos.yy), room_callback)? != cost {
                    let nb = WorldPos::new(px_minus, py_plus);
                    let nc = self.look(terrain, nb, room_callback)?;
                    self.jump_neighbor(terrain, pos, index, nb, g_cost, cost, nc, room_callback)?;
                }
                if self.look(terrain, WorldPos::new(pos.xx, py_minus), room_callback)? != cost {
                    let nb = WorldPos::new(px_plus, py_minus);
                    let nc = self.look(terrain, nb, room_callback)?;
                    self.jump_neighbor(terrain, pos, index, nb, g_cost, cost, nc, room_callback)?;
                }
            } else {
                let px_plus = (pos.xx as i32 + dx) as u32;
                if border_dy == 1
                    || self.look(terrain, WorldPos::new(pos.xx, pos.yy + 1), room_callback)? != cost
                {
                    let nb = WorldPos::new(px_plus, pos.yy + 1);
                    let nc = self.look(terrain, nb, room_callback)?;
                    self.jump_neighbor(terrain, pos, index, nb, g_cost, cost, nc, room_callback)?;
                }
                if border_dy == -1
                    || self.look(terrain, WorldPos::new(pos.xx, pos.yy - 1), room_callback)? != cost
                {
                    let nb = WorldPos::new(px_plus, pos.yy - 1);
                    let nc = self.look(terrain, nb, room_callback)?;
                    self.jump_neighbor(terrain, pos, index, nb, g_cost, cost, nc, room_callback)?;
                }
            }
        } else {
            let py_plus = (pos.yy as i32 + dy) as u32;
            if border_dx == 1
                || self.look(terrain, WorldPos::new(pos.xx + 1, pos.yy), room_callback)? != cost
            {
                let nb = WorldPos::new(pos.xx + 1, py_plus);
                let nc = self.look(terrain, nb, room_callback)?;
                self.jump_neighbor(terrain, pos, index, nb, g_cost, cost, nc, room_callback)?;
            }
            if border_dx == -1
                || self.look(terrain, WorldPos::new(pos.xx - 1, pos.yy), room_callback)? != cost
            {
                let nb = WorldPos::new(pos.xx - 1, py_plus);
                let nc = self.look(terrain, nb, room_callback)?;
                self.jump_neighbor(terrain, pos, index, nb, g_cost, cost, nc, room_callback)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn jump_neighbor<F>(
        &mut self,
        terrain: &PfTerrain,
        pos: WorldPos,
        index: u32,
        mut neighbor: WorldPos,
        mut g_cost: u32,
        cost: u32,
        n_cost: u32,
        room_callback: &mut Option<&mut F>,
    ) -> Result<(), SearchError>
    where
        F: FnMut(MapPos) -> Result<RoomCbResult, String>,
    {
        if n_cost != cost || is_border_pos(neighbor.xx) || is_border_pos(neighbor.yy) {
            if n_cost == OBSTACLE {
                return Ok(());
            }
            g_cost += n_cost;
        } else {
            let dx = neighbor.xx as i32 - pos.xx as i32;
            let dy = neighbor.yy as i32 - pos.yy as i32;
            neighbor = self.jump(terrain, n_cost, neighbor, dx, dy, room_callback)?;
            if neighbor.is_null() {
                return Ok(());
            }
            let lc = self.look(terrain, neighbor, room_callback)?;
            // An impassable tile on the way costs so much that the sum wraps, as it does in the official pathfinder.
            g_cost = g_cost.wrapping_add(n_cost.wrapping_mul(pos.range_to(neighbor) - 1)).wrapping_add(lc);
        }
        self.push_node(terrain, index, neighbor, g_cost, room_callback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_room_terrain(map_pos: MapPos) -> PfTerrain {
        let mut t = PfTerrain::new();
        let mut raw = [0u8; 2500];
        for x in 0..50 {
            raw[x] = 1;
            raw[49 * 50 + x] = 1;
        }
        for y in 0..50 {
            raw[y * 50] = 1;
            raw[y * 50 + 49] = 1;
        }
        t.set_room(map_pos, Arc::new(pack_terrain_from_row_major(&raw)));
        t
    }

    #[test]
    fn room_name_roundtrip() {
        for name in ["W0N0", "E0S0", "W7N3", "E1N1", "W127N127", "E127S127"] {
            let mp = parse_room_name(name).unwrap();
            assert_eq!(generate_room_name(mp.xx, mp.yy), name);
        }
    }

    #[test]
    fn searches_open_room_and_respects_blocked_callback() {
        let mp = parse_room_name("W7N3").unwrap();
        let terrain = empty_room_terrain(mp);
        let mut pf = PathFinder::new();
        let origin = WorldPos::new(mp.xx as u32 * 50 + 10, mp.yy as u32 * 50 + 10);
        let goal = Goal {
            pos: WorldPos::new(mp.xx as u32 * 50 + 20, mp.yy as u32 * 50 + 10),
            range: 0,
        };
        let mut no_cb: Option<&mut fn(MapPos) -> Result<RoomCbResult, String>> = None;
        let res = pf
            .search(&terrain, origin, &[goal], SearchOptions::default(), no_cb.take(), || false)
            .unwrap();
        assert!(!res.incomplete);
        assert_eq!(res.path.len(), 10);
        assert_eq!(res.cost, 10);

        let mut block = |_: MapPos| Ok(RoomCbResult::Blocked);
        let cb = Some(&mut block);
        let blocked = pf
            .search(&terrain, origin, &[goal], SearchOptions::default(), cb, || false)
            .unwrap();
        assert!(blocked.incomplete);
        assert!(blocked.path.is_empty());
    }
}
