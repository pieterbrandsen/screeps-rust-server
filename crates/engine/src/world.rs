//! Core world state structures: `World`, `RoomsMeta`, `TerrainStore`,
//! `AccessSnapshot`, `RoomSnapshot`, `UserState`, `MarketState`, `ActiveSet`,
//! `WorldIndex`, `Command`, and lock-free `WorldView`.

use crate::doc::{DocRef, Obj, Val};
use crate::ids::IdGen;
use crate::policy::Policy;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::cmp::Reverse;
use std::sync::{Arc, OnceLock};
use util::jsstr::JsStr;

pub const ROOM_SIZE: usize = 50;
pub const ROOM_TILES: usize = ROOM_SIZE * ROOM_SIZE;
pub const TERRAIN_PACKED_LEN: usize = ROOM_TILES / 4; // 625 bytes

/// Dense `i32` bounding-box room grid (4 bytes/cell), with `wide_coords` opt-in.
#[derive(Clone, Debug)]
pub struct RoomsMeta {
    pub min_x: i32,
    pub max_x: i32,
    pub min_y: i32,
    pub max_y: i32,
    pub width: usize,
    pub height: usize,
    pub wide_coords: bool,
    /// Dense grid storing index into `names` (or `-1` for absent).
    grid: Vec<i32>,
    pub names: Vec<String>,
    pub statuses: Vec<RoomStatus>,
    pub open_times: Vec<Option<u64>>,
    pub novice: Vec<Option<u64>>,
    pub respawn_area: Vec<Option<u64>>,
    by_name: HashMap<String, usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RoomStatus {
    #[default]
    Normal,
    OutOfBorders,
}

impl RoomsMeta {
    pub fn new(min_x: i32, max_x: i32, min_y: i32, max_y: i32, wide_coords: bool) -> Self {
        let width = (max_x - min_x + 1).max(0) as usize;
        let height = (max_y - min_y + 1).max(0) as usize;
        Self {
            min_x,
            max_x,
            min_y,
            max_y,
            width,
            height,
            wide_coords,
            grid: vec![-1; width * height],
            names: Vec::new(),
            statuses: Vec::new(),
            open_times: Vec::new(),
            novice: Vec::new(),
            respawn_area: Vec::new(),
            by_name: HashMap::new(),
        }
    }

    pub fn insert(&mut self, name: String, x: i32, y: i32, status: RoomStatus) -> usize {
        if let Some(&idx) = self.by_name.get(&name) {
            self.statuses[idx] = status;
            return idx;
        }
        let idx = self.names.len();
        if x >= self.min_x && x <= self.max_x && y >= self.min_y && y <= self.max_y {
            let cell = ((y - self.min_y) as usize) * self.width + ((x - self.min_x) as usize);
            self.grid[cell] = idx as i32;
        }
        self.by_name.insert(name.clone(), idx);
        self.names.push(name);
        self.statuses.push(status);
        self.open_times.push(None);
        self.novice.push(None);
        self.respawn_area.push(None);
        idx
    }

    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }

    pub fn at_xy(&self, x: i32, y: i32) -> Option<usize> {
        if x < self.min_x || x > self.max_x || y < self.min_y || y > self.max_y {
            return None;
        }
        let cell = ((y - self.min_y) as usize) * self.width + ((x - self.min_x) as usize);
        let v = self.grid[cell];
        if v >= 0 {
            Some(v as usize)
        } else {
            None
        }
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// Static terrain data per room: packed 625 B + lazy unpacked 2500 B + exit counts.
#[derive(Debug)]
pub struct RoomTerrain {
    pub packed: Arc<[u8; TERRAIN_PACKED_LEN]>,
    unpacked: OnceLock<Box<[u8; ROOM_TILES]>>,
    pub exit_counts: [u8; 4], // top, right, bottom, left
}

impl RoomTerrain {
    pub fn from_row_major_digits(raw: &[u8]) -> Self {
        assert_eq!(raw.len(), ROOM_TILES);
        let packed = Arc::new(pathfinder::pack_terrain_from_row_major(raw));
        let mut unpacked = [0u8; ROOM_TILES];
        for (i, &b) in raw.iter().enumerate() {
            unpacked[i] = if b >= b'0' { b - b'0' } else { b } & 0x03;
        }
        let exit_counts = compute_exit_counts(&unpacked);
        let cell = OnceLock::new();
        let _ = cell.set(Box::new(unpacked));
        Self {
            packed,
            unpacked: cell,
            exit_counts,
        }
    }

    pub fn from_packed(packed: Arc<[u8; TERRAIN_PACKED_LEN]>) -> Self {
        let mut u = [0u8; ROOM_TILES];
        for x in 0..50u8 {
            for y in 0..50u8 {
                u[(y as usize) * 50 + (x as usize)] = pathfinder::lookup_packed_terrain(&packed, x, y);
            }
        }
        let exit_counts = compute_exit_counts(&u);
        Self {
            packed,
            unpacked: OnceLock::new(),
            exit_counts,
        }
    }

    pub fn unpacked(&self) -> &[u8; ROOM_TILES] {
        self.unpacked.get_or_init(|| {
            let mut u = Box::new([0u8; ROOM_TILES]);
            for x in 0..50u8 {
                for y in 0..50u8 {
                    u[(y as usize) * 50 + (x as usize)] =
                        pathfinder::lookup_packed_terrain(&self.packed, x, y);
                }
            }
            u
        })
    }

    #[inline]
    pub fn at(&self, x: usize, y: usize) -> u8 {
        if let Some(u) = self.unpacked.get() {
            u[y * ROOM_SIZE + x]
        } else {
            pathfinder::lookup_packed_terrain(&self.packed, x as u8, y as u8)
        }
    }

    pub fn to_digits_string(&self) -> String {
        let u = self.unpacked();
        let mut s = String::with_capacity(ROOM_TILES);
        for &b in u.iter() {
            s.push((b'0' + (b & 0x03)) as char);
        }
        s
    }
}

fn compute_exit_counts(u: &[u8; ROOM_TILES]) -> [u8; 4] {
    let mut top = 0u8;
    let mut right = 0u8;
    let mut bottom = 0u8;
    let mut left = 0u8;
    for i in 0..ROOM_SIZE {
        if u[i] & 1 == 0 {
            top += 1;
        }
        if u[i * ROOM_SIZE + 49] & 1 == 0 {
            right += 1;
        }
        if u[49 * ROOM_SIZE + i] & 1 == 0 {
            bottom += 1;
        }
        if u[i * ROOM_SIZE] & 1 == 0 {
            left += 1;
        }
    }
    [top, right, bottom, left]
}

#[derive(Default, Debug)]
pub struct TerrainStore {
    rooms: HashMap<String, Arc<RoomTerrain>>,
}

impl TerrainStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, room: String, terrain: Arc<RoomTerrain>) {
        self.rooms.insert(room, terrain);
    }

    pub fn get(&self, room: &str) -> Option<&Arc<RoomTerrain>> {
        self.rooms.get(room)
    }

    pub fn len(&self) -> usize {
        self.rooms.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rooms.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Arc<RoomTerrain>)> {
        self.rooms.iter()
    }

    pub fn to_pf_terrain(&self) -> pathfinder::PfTerrain {
        let mut pf = pathfinder::PfTerrain::new();
        for (name, t) in &self.rooms {
            if let Ok(mp) = pathfinder::parse_room_name(name) {
                pf.set_room(mp, t.packed.clone());
            }
        }
        pf
    }
}

/// Serialized JSON blob for a room snapshot + element byte offsets for fast slicing.
#[derive(Debug)]
pub struct RoomBlob {
    pub json: Arc<[u8]>,
    pub offsets: Vec<(usize, usize)>,
}

/// Immutable snapshot of one room's state at a tick barrier.
#[derive(Debug)]
pub struct RoomSnapshot {
    pub name: String,
    pub objects: Vec<DocRef>,
    pub event_log: Option<Arc<str>>,
    pub map_view: Option<Arc<str>>,
    pub controller_user: Option<String>,
    pub controller_level: u8,
    /// Earliest tick at which any object in this room can mutate without intents
    /// (`0` = ticks every tick, `u64::MAX` = permanently static without intents).
    pub next_wake_tick: u64,
    pub last_active: u64,
    blob: OnceLock<Arc<RoomBlob>>,
}

/// Computes the earliest tick at which any object in `objects` can mutate without intents.
pub fn compute_next_wake_tick(objects: &[DocRef]) -> u64 {
    let mut wake = u64::MAX;
    for d in objects {
        let w = object_next_wake_tick(d);
        if w == 0 {
            return 0;
        }
        wake = wake.min(w);
    }
    wake
}

/// Computes the earliest tick at which a single `DocRef` can mutate without intents.
/// Matches the exact rules of `processor::room_tick` conservatively.
fn object_next_wake_tick(d: &DocRef) -> u64 {
    if let Some(v) = d.get("actionLog") {
        if !matches!(v, Val::Null | Val::Bool(false)) {
            return 0;
        }
    }
    if d.get("_damageToApply").and_then(Val::as_f64).unwrap_or(0.0) > 0.0
        || d.get("_healToApply").and_then(Val::as_f64).unwrap_or(0.0) > 0.0
    {
        return 0;
    }
    let Some(t) = d.get("type").and_then(Val::as_str) else {
        return 0;
    };
    let finite_pos = |key: &str| -> u64 {
        d.get(key)
            .and_then(Val::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v as u64)
            .unwrap_or(u64::MAX)
    };
    match t {
        "creep" => {
            if matches!(d.get("spawning"), Some(Val::Bool(true) | Val::Obj(_))) {
                return 0;
            }
            if d.get("fatigue").and_then(Val::as_f64).is_some_and(|f| f.is_finite() && f > 0.0) {
                return 0;
            }
            finite_pos("ageTime")
        }
        "source" => finite_pos("nextRegenerationTime"),
        "spawn" => {
            if matches!(d.get("spawning"), Some(Val::Bool(true) | Val::Obj(_))) {
                return 0;
            }
            let energy = d
                .get("store")
                .and_then(Val::as_obj)
                .and_then(|s| s.get("energy"))
                .and_then(Val::as_f64)
                .unwrap_or(0.0);
            if energy < crate::constants::SPAWN_ENERGY_START {
                0
            } else {
                u64::MAX
            }
        }
        "controller" => {
            let has_user = match d.get("user") {
                Some(Val::Str(s)) => !s.is_empty(),
                Some(Val::Null | Val::Bool(false)) | None => false,
                _ => true,
            };
            if has_user {
                finite_pos("downgradeTime")
            } else if matches!(d.get("reservation"), Some(Val::Obj(_))) {
                0
            } else {
                u64::MAX
            }
        }
        "link" => {
            if d.get("cooldown").and_then(Val::as_f64).unwrap_or(0.0) > 0.0 {
                0
            } else {
                u64::MAX
            }
        }
        "tombstone" | "ruin" => d
            .get("deathTime")
            .and_then(Val::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v as u64)
            .unwrap_or(0),
        "road" | "container" => d
            .get("nextDecayTime")
            .and_then(Val::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v as u64)
            .unwrap_or(0),
        "keeperLair" => finite_pos("nextSpawnTime"),
        "energy" => 0,
        "mineral" | "constructedWall" | "rampart" | "storage" | "terminal" | "extension"
        | "tower" | "lab" | "factory" | "powerSpawn" | "nuker" | "observer" | "portal"
        | "deposit" | "constructionSite" => u64::MAX,
        _ => 0,
    }
}

impl RoomSnapshot {
    pub fn new(name: String, objects: Vec<DocRef>) -> Self {
        let mut controller_user = None;
        let mut controller_level = 0u8;
        let mut next_wake_tick = u64::MAX;
        for d in &objects {
            if controller_user.is_none() && d.get("type").and_then(Val::as_str) == Some("controller") {
                controller_user = d.get("user").and_then(Val::as_str).map(String::from);
                controller_level = d.get("level").and_then(Val::as_f64).unwrap_or(0.0) as u8;
            }
            if next_wake_tick != 0 {
                let obj_wake = object_next_wake_tick(d);
                if obj_wake < next_wake_tick {
                    next_wake_tick = obj_wake;
                }
            }
        }
        Self {
            name,
            objects,
            event_log: None,
            map_view: None,
            controller_user,
            controller_level,
            next_wake_tick,
            last_active: 0,
            blob: OnceLock::new(),
        }
    }

    /// Lazily builds the room JSON array blob + per-object byte offsets.
    pub fn blob(&self) -> &Arc<RoomBlob> {
        self.blob.get_or_init(|| {
            let mut buf = String::with_capacity(self.objects.len() * 128 + 2);
            let mut offsets = Vec::with_capacity(self.objects.len());
            buf.push('[');
            for (i, doc) in self.objects.iter().enumerate() {
                if i > 0 {
                    buf.push(',');
                }
                let start = buf.len();
                buf.push_str(doc.json());
                let end = buf.len();
                offsets.push((start, end));
            }
            buf.push(']');
            Arc::new(RoomBlob {
                json: Arc::from(buf.into_bytes()),
                offsets,
            })
        })
    }
}

/// Public-safe user metadata plus isolated private `auth` state (never leaked to clients).
#[derive(Clone, Debug, Default)]
pub struct UserAuth {
    pub password_hash: Option<String>,
    pub password_salt: Option<String>,
    pub password_algo: Option<String>, // "pbkdf2-sha1" | "pbkdf2-sha256"
    pub auth_tokens: Vec<String>,
    pub steam_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct UserState {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub badge: Option<Obj>,
    pub cpu: u32,
    pub cpu_available: i64,
    pub gcl: f64,
    pub power: f64,
    pub money: f64,
    pub active: u32,
    pub registered_date: u64,
    pub last_used_cpu: u32,
    pub last_used_dirty_time: u64,
    pub runner_mode: String, // "strict" | "fast_js" | "native:<bot_id>"
    pub memory: JsStr,
    pub segments: HashMap<u8, JsStr>,
    pub inter_shard_memory: JsStr,
    pub code_branch: String,
    pub code_modules: crate::runner::CodeModules,
    pub code_timestamp: u64,
    pub notify_prefs: Obj,
    pub skip_ticks_penalty: u32,
    pub auth: UserAuth,
}

impl UserState {
    pub fn new(id: String, username: String, cpu: u32, now_ms: u64) -> Self {
        Self {
            id,
            username,
            email: None,
            badge: None,
            cpu,
            cpu_available: 10_000,
            gcl: 0.0,
            power: 0.0,
            money: 0.0,
            active: 10_000,
            registered_date: now_ms,
            last_used_cpu: 0,
            last_used_dirty_time: 0,
            runner_mode: "strict".to_string(),
            memory: JsStr::from_utf8("{}"),
            segments: HashMap::new(),
            inter_shard_memory: JsStr::empty(),
            code_branch: "default".to_string(),
            code_modules: Default::default(),
            code_timestamp: now_ms,
            notify_prefs: Obj::new(),
            skip_ticks_penalty: 0,
            auth: UserAuth::default(),
        }
    }
}

impl UserState {
    /// Replaces the player's code. The timestamp always grows, so a running bot is restarted.
    pub fn set_code(&mut self, modules: HashMap<String, crate::runner::CodeModule>, now_ms: u64) {
        self.code_modules = Arc::new(modules);
        self.code_timestamp = now_ms.max(self.code_timestamp + 1);
    }
}

#[derive(Clone, Debug, Default)]
pub struct MarketState {
    pub orders: Vec<DocRef>,
    pub stats: HashMap<String, Vec<Obj>>,
    pub money_history: HashMap<String, Vec<Obj>>,
}

/// Bitset + dense Vec tracking rooms active for the current tick.
#[derive(Clone, Debug, Default)]
pub struct ActiveSet {
    bits: Vec<u64>,
    pub list: Vec<usize>,
}

impl ActiveSet {
    pub fn with_capacity(num_rooms: usize) -> Self {
        let words = (num_rooms + 63) / 64;
        Self {
            bits: vec![0u64; words],
            list: Vec::new(),
        }
    }

    pub fn clear(&mut self) {
        for &idx in &self.list {
            let w = idx / 64;
            if w < self.bits.len() {
                self.bits[w] = 0;
            }
        }
        self.list.clear();
    }

    pub fn insert(&mut self, idx: usize) -> bool {
        let w = idx / 64;
        if w >= self.bits.len() {
            self.bits.resize(w + 1, 0);
        }
        let mask = 1u64 << (idx % 64);
        if self.bits[w] & mask != 0 {
            return false;
        }
        self.bits[w] |= mask;
        self.list.push(idx);
        true
    }

    #[inline]
    pub fn contains(&self, idx: usize) -> bool {
        let w = idx / 64;
        w < self.bits.len() && (self.bits[w] & (1u64 << (idx % 64))) != 0
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.list.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

/// Cached access snapshot rebuilt on a 21-tick cadence when dirty.
#[derive(Clone, Debug, Default)]
pub struct AccessSnapshot {
    pub built_at: u64,
    pub dirty: bool,
    pub accessible_rooms: HashMap<String, Vec<String>>, // room -> userIds
}

/// The player who sees the room because of this object. A construction site gives no vision.
pub fn vision_owner(obj: &Obj) -> Option<&str> {
    if obj.get("type").and_then(Val::as_str) == Some("constructionSite") {
        return None;
    }
    obj.get("user").and_then(Val::as_str)
}

/// Cross-room indexes maintained incrementally via P3 deltas.
#[derive(Clone, Debug, Default)]
pub struct WorldIndex {
    pub presence: HashMap<String, HashSet<String>>,      // userId -> rooms
    pub object_room: HashMap<String, String>,            // objId -> room
    pub movers: Vec<String>,
    pub terminal_sends: Vec<(String, String)>,
    pub power_creep_rooms: HashMap<String, String>,
    pub force_update: BinaryHeap<Reverse<(u64, String)>>,
    pub room_cost_ns: HashMap<String, u64>,
}

/// External commands enqueued into P0.
#[derive(Debug)]
pub enum Command {
    Pause,
    Resume,
    SetTickRateMs(u64),
    RunTicks(u64),
    Save,
    ResetUserRuntime(String),
    Custom { name: String, payload: Val },
}

/// Immutable read-only world view published at P6 for broadcaster/HTTP threads.
/// Replaced snapshots are sent to the dedicated `snapshot-drop` thread.
#[derive(Debug)]
pub struct WorldView {
    pub game_time: u64,
    pub rooms: Arc<HashMap<String, Arc<RoomSnapshot>>>,
    pub users: HashMap<String, Arc<UserPublicView>>,
    pub market_orders: Arc<Vec<DocRef>>,
}

#[derive(Clone, Debug)]
pub struct UserPublicView {
    pub id: String,
    pub username: String,
    pub badge: Option<Obj>,
    pub gcl: f64,
    pub power: f64,
    pub money: f64,
    pub cpu: u32,
    pub cpu_available: i64,
    pub active: u32,
    pub runner_mode: String,
}

/// Single-process in-memory authoritative Screeps world.
pub struct World {
    pub policy: Policy,
    pub ids: IdGen,
    pub meta: RoomsMeta,
    pub terrain: Arc<TerrainStore>,
    pub rooms: HashMap<String, Arc<RoomSnapshot>>,
    /// Optional cache of typed SoA hot-room state for native-only rooms without subscribers/history.
    pub hot_rooms: HashMap<String, crate::processor::hot_room::HotRoomState>,
    pub users: HashMap<String, UserState>,
    pub market: MarketState,
    pub flags: crate::flags::PlayerFlags,
    pub active: ActiveSet,
    pub access: AccessSnapshot,
    pub index: WorldIndex,
    pub mods: Vec<String>,
    pub custom_data: HashMap<String, Val>,
    pub latest_view: Arc<WorldView>,
    pub rooms_dirty: bool,
}

impl World {
    pub fn new(policy: Policy) -> Self {
        let ids = IdGen::new(policy.seed, policy.compat);
        let meta = RoomsMeta::new(-10, 10, -10, 10, policy.wide_coords);
        let latest_view = Arc::new(WorldView {
            game_time: policy.vclock.game_time,
            rooms: Arc::new(HashMap::new()),
            users: HashMap::new(),
            market_orders: Arc::new(Vec::new()),
        });
        Self {
            policy,
            ids,
            meta,
            terrain: Arc::new(TerrainStore::new()),
            rooms: HashMap::new(),
            hot_rooms: HashMap::new(),
            users: HashMap::new(),
            market: MarketState::default(),
            flags: crate::flags::PlayerFlags::default(),
            active: ActiveSet::default(),
            access: AccessSnapshot::default(),
            index: WorldIndex::default(),
            mods: Vec::new(),
            custom_data: HashMap::new(),
            latest_view,
            rooms_dirty: true,
        }
    }

    pub fn game_time(&self) -> u64 {
        self.policy.vclock.game_time
    }

    /// Materializes one room's resident `HotRoomState` back into `self.rooms`.
    pub fn flush_hot_room(&mut self, room_name: &str) {
        if let Some(mut hot) = self.hot_rooms.remove(room_name) {
            if hot.dirty {
                let snap = hot.flush_to_snapshot(room_name);
                self.rooms.insert(room_name.to_string(), Arc::new(snap));
                self.rooms_dirty = true;
                self.access.dirty = true;
            }
        }
    }

    /// Materializes all resident `HotRoomState` entries back into `self.rooms`.
    pub fn flush_all_hot_rooms(&mut self) {
        if self.hot_rooms.is_empty() {
            return;
        }
        let drained: Vec<(String, crate::processor::hot_room::HotRoomState)> =
            self.hot_rooms.drain().collect();
        for (room_name, mut hot) in drained {
            if hot.dirty {
                let snap = hot.flush_to_snapshot(&room_name);
                self.rooms.insert(room_name, Arc::new(snap));
                self.rooms_dirty = true;
                self.access.dirty = true;
            }
        }
    }

    pub fn publish_view(&mut self) -> Arc<WorldView> {
        let mut users = HashMap::with_capacity(self.users.len());
        for (id, u) in &self.users {
            users.insert(
                id.clone(),
                Arc::new(UserPublicView {
                    id: u.id.clone(),
                    username: u.username.clone(),
                    badge: u.badge.clone(),
                    gcl: u.gcl,
                    power: u.power,
                    money: u.money,
                    cpu: u.cpu,
                    cpu_available: u.cpu_available,
                    active: u.active,
                    runner_mode: u.runner_mode.clone(),
                }),
            );
        }
        let rooms = if self.rooms_dirty || self.latest_view.rooms.len() != self.rooms.len() {
            self.rooms_dirty = false;
            Arc::new(self.rooms.clone())
        } else {
            self.latest_view.rooms.clone()
        };
        let view = Arc::new(WorldView {
            game_time: self.game_time(),
            rooms,
            users,
            market_orders: Arc::new(self.market.orders.clone()),
        });
        let old = std::mem::replace(&mut self.latest_view, view);
        old
    }
}
