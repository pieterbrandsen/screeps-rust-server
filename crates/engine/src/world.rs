//! Core world state structures: `World`, `RoomsMeta`, `TerrainStore`,
//! `AccessSnapshot`, `RoomSnapshot`, `UserState`, `MarketState`, `ActiveSet`,
//! `WorldIndex`, `Command`, and lock-free `WorldView`.

use crate::constants::{
    CONTROLLER_RESERVE_MAX, EFFECT_COLLAPSE_TIMER, EFFECT_INVULNERABILITY, INVADER_CORE_CONTROLLER_DOWNGRADE, TOWER_ENERGY_COST,
};
use crate::doc::{Atom, DocRef, Obj, Val};
use crate::ids::IdGen;
use crate::policy::Policy;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};
use std::cmp::Reverse;
use std::sync::atomic::{AtomicBool, Ordering};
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
    pub plans: Vec<RoomPlans>,
    by_name: HashMap<String, usize>,
}

/// What the jobs of `cron` have in mind for a room.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoomPlans {
    pub is_highway: bool,
    pub deposit_type: Option<String>,
    /// How much has to be harvested before a raid comes.
    pub invader_goal: Option<f64>,
    /// The ticks of the next power bank and of the next orders of a terminal that is nobody's.
    pub power_bank_time: Option<u64>,
    pub next_npc_order: Option<u64>,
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
            plans: Vec::new(),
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
        self.plans.push(RoomPlans::default());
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

/// Immutable snapshot of one room's state at a tick barrier.
#[derive(Debug)]
pub struct RoomSnapshot {
    pub name: String,
    pub objects: Vec<DocRef>,
    pub event_log: Option<Arc<str>>,
    pub map_view: Option<Arc<str>>,
    pub controller_user: Option<String>,
    pub controller_level: u8,
    /// The first tick on which one of the room's timers runs out.
    next_timer: u64,
    /// Whether a tick without orders left everything as it was. Until then the room has to run,
    /// because one change can lead to the next.
    settled: AtomicBool,
    pub last_active: u64,
    /// `(player, room)` for every room an observer here looks into.
    pub observed: Vec<(String, String)>,
}

/// The kinds of objects that say something about their whole room.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DocKind {
    Core,
    Controller,
    Site,
    Other,
}

/// What a room looks up in each of its objects whenever one of them changed (`Doc::facts`).
#[derive(Debug)]
pub struct DocFacts {
    pub id: Option<Atom>,
    /// The action log of the object is not empty.
    pub has_actions: bool,
    user: Option<Atom>,
    kind: DocKind,
    is_observing: bool,
    /// The earliest tick on which a timer of this object runs out by itself. Every rule acts on the
    /// tick before the time that its timer shows.
    next_timer: u64,
}

impl DocFacts {
    pub fn of(obj: &Obj) -> Self {
        let time = |v: Option<&Val>| match v.and_then(Val::as_f64) {
            Some(t) if t > 0.0 => (t as u64).saturating_sub(1),
            _ => u64::MAX,
        };
        let mut facts = DocFacts {
            id: None,
            has_actions: false,
            user: None,
            kind: DocKind::Other,
            is_observing: false,
            next_timer: u64::MAX,
        };
        // Some things follow the clock or a period instead of one moment.
        let mut is_always_due = false;
        for (key, val) in &obj.entries {
            let inner = |timer: &str| time(val.as_obj().and_then(|o| o.get(timer)));
            let next = match key.as_str() {
                "_id" => {
                    facts.id = val.as_str().map(Atom::new);
                    continue;
                }
                "user" => {
                    facts.user = val.as_str().map(Atom::new);
                    continue;
                }
                "type" => {
                    facts.kind = match val.as_str() {
                        Some("invaderCore") => DocKind::Core,
                        Some("controller") => DocKind::Controller,
                        Some("constructionSite") => DocKind::Site,
                        _ => DocKind::Other,
                    };
                    continue;
                }
                "actionLog" => {
                    facts.has_actions = val.as_obj().is_some_and(|all| all.entries.iter().any(|(_, action)| !action.is_null()));
                    continue;
                }
                "observeRoom" => {
                    facts.is_observing = val.as_str().is_some();
                    is_always_due |= facts.is_observing;
                    continue;
                }
                "unstableDate" => {
                    is_always_due |= val.as_f64().is_some();
                    continue;
                }
                "decayTime" => {
                    is_always_due |= val.as_obj().is_some();
                    time(Some(val))
                }
                "ageTime" | "nextRegenerationTime" | "downgradeTime" | "nextDecayTime" | "nextSpawnTime" | "landTime"
                | "deployTime" => time(Some(val)),
                "spawning" => inner("spawnTime"),
                "reservation" => inner("endTime"),
                "effects" => {
                    let effects: Vec<&Val> = match val {
                        Val::Arr(all) => all.iter().collect(),
                        Val::Obj(all) => all.entries.iter().map(|(_, e)| e).collect(),
                        _ => Vec::new(),
                    };
                    let mut next = u64::MAX;
                    for e in effects.into_iter().filter_map(Val::as_obj) {
                        match e.get("effect").and_then(Val::as_f64) {
                            Some(EFFECT_COLLAPSE_TIMER) => next = next.min(time(e.get("endTime"))),
                            // Nothing happens when it runs out.
                            Some(EFFECT_INVULNERABILITY) => {}
                            _ => is_always_due = true,
                        }
                    }
                    next
                }
                _ => continue,
            };
            facts.next_timer = facts.next_timer.min(next);
        }
        if is_always_due {
            facts.next_timer = 0;
        }
        facts
    }
}

impl RoomSnapshot {
    pub fn new(name: String, objects: Vec<DocRef>) -> Self {
        let mut controller_user = None;
        let mut controller_level = 0u8;
        let mut timer = u64::MAX;
        let mut observed = Vec::new();
        let mut core = None;
        for d in &objects {
            let facts = d.facts();
            if facts.kind == DocKind::Core {
                core = Some(d);
            }
            if controller_user.is_none() && facts.kind == DocKind::Controller {
                controller_user = facts.user.as_ref().map(Atom::to_string);
                controller_level = d.get("level").and_then(Val::as_f64).unwrap_or(0.0) as u8;
            }
            timer = timer.min(facts.next_timer);
            if let (true, Some(user), Some(room)) =
                (facts.is_observing, &facts.user, d.get("observeRoom").and_then(Val::as_str))
            {
                observed.push((user.to_string(), room.to_string()));
            }
        }
        if let Some(core) = core {
            timer = timer.min(core_timer(&objects, core));
        }
        Self {
            name,
            objects,
            event_log: None,
            map_view: None,
            controller_user,
            controller_level,
            next_timer: timer,
            settled: AtomicBool::new(false),
            last_active: 0,
            observed,
        }
    }

    /// The first tick from `next` on in which something can change here without orders.
    pub fn due(&self, next: u64) -> u64 {
        if self.settled.load(Ordering::Relaxed) { self.next_timer.max(next) } else { next }
    }

    /// Records that a tick without orders changed nothing.
    pub fn settle(&self) {
        self.settled.store(true, Ordering::Relaxed);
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

/// What a player earned in one month, for the ranking lists.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Score {
    /// Points for upgrading controllers.
    pub control: f64,
    /// Power processed in power spawns.
    pub power: f64,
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
    /// What `gcl` and `power` grew by in the month of `World::season`.
    pub score: Score,
    /// The months before it in which the player earned something, by name as in `2026-12`.
    pub past_scores: BTreeMap<String, Score>,
    pub money: f64,
    /// Goods that belong to the player instead of a terminal, such as pixels.
    pub resources: std::collections::BTreeMap<String, f64>,
    /// The player's power creeps, whether they are spawned or not.
    pub power_creeps: Vec<Obj>,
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
    /// Expressions to run after the player's own code of the next tick, and whether to hide their result.
    pub console_commands: Vec<(String, bool)>,
    /// What was written to the player's memory from outside, which their running bot has yet to be told.
    pub outside_memory: OutsideMemory,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutsideMemory {
    pub is_memory_new: bool,
    pub new_segments: BTreeSet<u8>,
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
            score: Score::default(),
            past_scores: BTreeMap::new(),
            money: 0.0,
            resources: Default::default(),
            power_creeps: Vec::new(),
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
            console_commands: Vec::new(),
            outside_memory: OutsideMemory::default(),
        }
    }
}

impl UserState {
    /// Whether something plays for this player: their own code, or a bot that is built into the server.
    pub fn has_bot(&self) -> bool {
        !self.code_modules.is_empty() || self.runner_mode.starts_with("native:")
    }

    pub fn earn_control(&mut self, amount: f64) {
        self.gcl += amount;
        self.score.control += amount;
    }

    pub fn earn_power(&mut self, amount: f64) {
        self.power += amount;
        self.score.power += amount;
    }

    /// Replaces `Memory` from outside the bot.
    pub fn set_memory(&mut self, memory: JsStr) {
        self.memory = memory;
        self.outside_memory.is_memory_new = true;
    }

    /// Replaces one memory segment from outside the bot.
    pub fn set_segment(&mut self, id: u8, text: JsStr) {
        self.segments.insert(id, text);
        self.outside_memory.new_segments.insert(id);
    }

    /// Replaces the player's code. The timestamp always grows, so a running bot is restarted.
    pub fn set_code(&mut self, modules: HashMap<String, crate::runner::CodeModule>, now_ms: u64) {
        self.code_modules = Arc::new(modules);
        self.code_timestamp = now_ms.max(self.code_timestamp + 1);
    }
}

#[derive(Clone, Debug, Default)]
pub struct MarketState {
    pub orders: Vec<DocRef>,
    pub transactions: Vec<Obj>,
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

/// When the invader core here has something to do again, after a tick in which it did nothing.
fn core_timer(objects: &[DocRef], core: &DocRef) -> u64 {
    let num = |o: &Obj, key: &str| o.get(key).and_then(Val::as_f64).unwrap_or(0.0);
    let Some(user) = core.get("user").and_then(Val::as_str) else { return u64::MAX };
    let mut next = u64::MAX;
    for o in objects {
        let owner = o.get("user").and_then(Val::as_str);
        match o.get("type").and_then(Val::as_str) {
            Some("controller") if owner == Some(user) => {
                let kept = num(&o.obj, "downgradeTime") - INVADER_CORE_CONTROLLER_DOWNGRADE;
                next = next.min((kept + 25.0).max(0.0) as u64);
            }
            Some("controller") if owner.is_some() => return 0,
            Some("controller") => {
                // A room where nothing happens runs once in about a hundred ticks in the official game,
                // so that is how far the reservation runs down before the core tops it up.
                let reservation = o.get("reservation").and_then(Val::as_obj);
                next = next.min(reservation.map_or(0.0, |r| num(r, "endTime") - CONTROLLER_RESERVE_MAX.get() + 100.0).max(0.0) as u64);
            }
            // The core throws the dice to fill this tower.
            Some("tower") if owner == Some(user) => {
                let energy = o.get("store").and_then(Val::as_obj).map_or(0.0, |store| num(store, "energy"));
                if energy <= 2.0 * TOWER_ENERGY_COST.get() {
                    return 0;
                }
            }
            Some("nuke") => return 0,
            _ => {}
        }
    }
    next
}

/// Cached access snapshot rebuilt on a 21-tick cadence when dirty.
#[derive(Clone, Debug, Default)]
pub struct AccessSnapshot {
    pub built_at: u64,
    pub dirty: bool,
    pub accessible_rooms: HashMap<String, Vec<String>>, // room -> userIds
}

/// Brings up to date which players have something in this room: construction sites, or with
/// `is_site` false anything else, which shows them the room. Returns whether there is such a player.
fn index_owners(index: &mut HashMap<String, HashSet<String>>, room: &RoomSnapshot, is_site: bool) -> bool {
    let mut owners: Vec<&Atom> = Vec::new();
    for facts in room.objects.iter().map(|d| d.facts()).filter(|facts| (facts.kind == DocKind::Site) == is_site) {
        if let Some(user) = &facts.user {
            if !owners.iter().any(|known| known.ptr_eq(user)) {
                owners.push(user);
            }
        }
    }
    for user in &owners {
        if !index.get(user.as_str()).is_some_and(|rooms| rooms.contains(&room.name)) {
            index.entry(user.to_string()).or_default().insert(room.name.clone());
        }
    }
    index.retain(|user, rooms| {
        if !owners.iter().any(|known| known.as_str() == user) {
            rooms.remove(&room.name);
        }
        !rooms.is_empty()
    });
    !owners.is_empty()
}

/// Cross-room indexes maintained incrementally via P3 deltas.
#[derive(Clone, Debug, Default)]
pub struct WorldIndex {
    pub presence: HashMap<String, HashSet<String>>,      // userId -> rooms
    /// The rooms with a construction site of the player. A site does not show its room to its owner.
    pub sites: HashMap<String, HashSet<String>>,
    pub object_room: HashMap<String, String>,            // objId -> room
    /// Creeps that wait to cross into another room.
    pub movers: Vec<String>,
    pub terminal_sends: Vec<(String, String)>,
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
    /// Orders a player gave by hand on the game's page. The next tick carries them out beside those of their code.
    pub manual_orders: BTreeMap<String, crate::intents::UserIntents>,
    pub active: ActiveSet,
    pub access: AccessSnapshot,
    pub index: WorldIndex,
    pub mods: Vec<String>,
    pub custom_data: HashMap<String, Val>,
    /// The month that scores count for now, as in `2026-12`. It follows the real calendar, which only the server knows;
    /// the clock of the world runs with the ticks. Empty until the server names it.
    pub season: String,
    pub latest_view: Arc<WorldView>,
    pub rooms_dirty: bool,
    /// Objects changed between two ticks, for the room history: the room, the object's id and what it became.
    pub outside_changes: Vec<(String, String, Option<DocRef>)>,
    /// The objects of rooms before a change that the room history has yet to record.
    pub rooms_before: BTreeMap<String, Vec<DocRef>>,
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
            manual_orders: BTreeMap::new(),
            active: ActiveSet::default(),
            access: AccessSnapshot::default(),
            index: WorldIndex::default(),
            mods: Vec::new(),
            custom_data: HashMap::new(),
            season: String::new(),
            latest_view,
            rooms_dirty: true,
            outside_changes: Vec::new(),
            rooms_before: BTreeMap::new(),
        }
    }

    pub fn game_time(&self) -> u64 {
        self.policy.vclock.game_time
    }

    /// Lets scores count for this month, and puts those of the month before it away. A month that is over never comes back.
    pub fn begin_season(&mut self, month: &str) {
        if month <= self.season.as_str() {
            return;
        }
        let before = std::mem::replace(&mut self.season, month.to_string());
        if before.is_empty() {
            return;
        }
        for u in self.users.values_mut() {
            let score = std::mem::take(&mut u.score);
            if score != Score::default() {
                u.past_scores.insert(before.clone(), score);
            }
        }
    }

    /// Keeps the objects of a room as they are now, for a history that starts with the change that follows.
    pub fn remember_room(&mut self, name: &str) {
        if !self.rooms_before.contains_key(name) {
            let objects = self.rooms.get(name).map_or_else(Vec::new, |r| r.objects.clone());
            self.rooms_before.insert(name.to_string(), objects);
        }
    }

    /// Notes that a tick without orders changed nothing in this room, which sleeps until its next timer.
    pub fn settle_room(&mut self, name: &str) {
        let Some(room) = self.rooms.get(name) else { return };
        room.settle();
        let due = room.due(self.game_time() + 1);
        if due != u64::MAX && !self.index.presence.values().any(|rooms| rooms.contains(name)) {
            self.index.force_update.push(Reverse((due, name.to_string())));
        }
    }

    /// The rooms a player sees: those with something of theirs, and those they observe.
    pub fn visible_rooms(&self, user: &str) -> BTreeSet<&str> {
        let present = self.index.presence.get(user).into_iter().flatten();
        present.map(String::as_str).chain(self.observed_rooms(user)).collect()
    }

    /// A player's objects in every room, oldest first, each with its room.
    pub fn objects_of<'a>(&'a self, user: &str) -> Vec<(&'a str, &'a DocRef)> {
        let index = &self.index;
        let rooms: BTreeSet<&String> = [&index.presence, &index.sites].iter().filter_map(|i| i.get(user)).flatten().collect();
        let mut own: Vec<_> = rooms
            .into_iter()
            .filter_map(|name| self.rooms.get(name))
            .flat_map(|room| room.objects.iter().map(|d| (room.name.as_str(), d)))
            .filter(|(_, d)| d.get("user").and_then(Val::as_str) == Some(user))
            .collect();
        own.sort_by_key(|(_, d)| d.seq);
        own
    }

    pub fn is_visible(&self, user: &str, room: &str) -> bool {
        self.index.presence.get(user).is_some_and(|own| own.contains(room))
            || self.observed_rooms(user).any(|r| r == room)
    }

    /// Every room of the world can be observed, also one that holds nothing and so has no entry in `rooms`.
    fn observed_rooms<'a, 'u>(&'a self, user: &'u str) -> impl Iterator<Item = &'a str> + use<'a, 'u> {
        let own = self.index.presence.get(user).into_iter().flatten();
        let observed = own.filter_map(|r| self.rooms.get(r)).flat_map(|r| &r.observed);
        let observed = observed.filter(move |(u, room)| u == user && self.meta.index_of(room).is_some());
        observed.map(|(_, room)| room.as_str())
    }

    /// Puts a room's new state in place, and brings up to date who sees it and when it is due.
    pub fn install_room(&mut self, snap: Arc<RoomSnapshot>) {
        let name = snap.name.clone();
        let is_seen = index_owners(&mut self.index.presence, &snap, false);
        index_owners(&mut self.index.sites, &snap, true);
        // Nobody's presence wakes this room, so its own timers have to.
        if !is_seen {
            self.index.force_update.push(Reverse((snap.due(self.game_time() + 1), name.clone())));
        }
        self.rooms.insert(name, snap);
        self.rooms_dirty = true;
        self.access.dirty = true;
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
