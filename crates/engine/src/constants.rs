// mirror: @screeps/common/lib/constants.js
// parity: FAITHFUL
//! Core Screeps game constants. A server may change some of them when it starts: the ones that are a `Rule`.

use std::sync::OnceLock;
use util::json::Json;

/// A constant that `constants` in the settings file may replace, once and before anything runs (`set_rules`).
pub struct Rule<T: 'static> {
    stock: T,
    set: OnceLock<T>,
}

impl<T> Rule<T> {
    pub const fn new(stock: T) -> Self {
        Self { stock, set: OnceLock::new() }
    }

    #[inline(always)]
    pub fn get_ref(&self) -> &T {
        self.set.get().unwrap_or(&self.stock)
    }
}

impl<T: Copy> Rule<T> {
    #[inline(always)]
    pub fn get(&self) -> T {
        *self.get_ref()
    }

    fn put(&self, value: T) -> Result<(), String> {
        self.set.set(value).map_err(|_| "already set".to_string())
    }
}

/// A rule's value from the settings over its stock one: a table names only the entries it changes.
trait FromRule: Sized {
    fn over(&self, v: &Json) -> Result<Self, String>;
}

impl FromRule for f64 {
    fn over(&self, v: &Json) -> Result<Self, String> {
        v.as_f64().filter(|n| n.is_finite() && *n >= 0.0).ok_or_else(|| "expected a number of 0 or more".to_string())
    }
}

macro_rules! whole_rules {
    ($($kind:ty),*) => {$(
        impl FromRule for $kind {
            fn over(&self, v: &Json) -> Result<Self, String> {
                let fits = |n: &f64| n.fract() == 0.0 && (0.0..=i32::MAX as f64).contains(n);
                v.as_f64().filter(fits).map(|n| n as $kind).ok_or_else(|| "expected a whole number from 0 to 2147483647".to_string())
            }
        }
    )*};
}
whole_rules!(u64, i32, usize);

/// Indexed by controller level; there is nothing to set for level 0.
impl<T: FromRule + Copy, const N: usize> FromRule for [T; N] {
    fn over(&self, v: &Json) -> Result<Self, String> {
        over_entries(self, v, |key| key.parse().ok().filter(|i| (1..N).contains(i)))
    }
}

fn over_entries<T: FromRule + Copy, const N: usize>(
    table: &[T; N],
    v: &Json,
    index: impl Fn(&str) -> Option<usize>,
) -> Result<[T; N], String> {
    let mut out = *table;
    for (key, v) in v.as_obj().ok_or("expected an object")? {
        let i = index(key).ok_or_else(|| format!("no entry {key}"))?;
        out[i] = table[i].over(v).map_err(|e| format!("{key}: {e}"))?;
    }
    Ok(out)
}

fn set_rule(name: &str, v: &Json) -> Result<(), String> {
    macro_rules! rules {
        ($($rule:ident),* $(,)?) => {
            match name {
                $(stringify!($rule) => $rule.put($rule.stock.over(v)?),)*
                "BODYPART_COST" => {
                    let part = |key: &str| BODYPARTS_ALL.iter().position(|p| *p == key);
                    BODYPART_COST.put(over_entries(&BODYPART_COST.stock, v, part)?)
                }
                "CONSTRUCTION_COST" => CONSTRUCTION_COST.put(over_entries(&CONSTRUCTION_COST.stock, v, buildable)?),
                "CONTROLLER_STRUCTURES" => {
                    CONTROLLER_STRUCTURES.put(over_entries(&CONTROLLER_STRUCTURES.stock, v, buildable)?)
                }
                _ => Err("not a constant that a server can change".to_string()),
            }
        };
    }
    rules!(
            CREEP_LIFE_TIME, CREEP_CLAIM_LIFE_TIME, CREEP_CORPSE_RATE, CARRY_CAPACITY, HARVEST_POWER,
            HARVEST_MINERAL_POWER, HARVEST_DEPOSIT_POWER, REPAIR_POWER, DISMANTLE_POWER, BUILD_POWER, ATTACK_POWER,
            UPGRADE_CONTROLLER_POWER, RANGED_ATTACK_POWER, HEAL_POWER, RANGED_HEAL_POWER, RAMPART_DECAY_AMOUNT,
            RAMPART_DECAY_TIME, ENERGY_REGEN_TIME, ENERGY_DECAY, SPAWN_HITS, SPAWN_ENERGY_START,
            SPAWN_ENERGY_CAPACITY, CREEP_SPAWN_TIME, SPAWN_RENEW_RATIO, SOURCE_ENERGY_CAPACITY,
            SOURCE_ENERGY_NEUTRAL_CAPACITY, SOURCE_ENERGY_KEEPER_CAPACITY, ROAD_DECAY_AMOUNT, ROAD_DECAY_TIME,
            LINK_CAPACITY, LINK_COOLDOWN, LINK_LOSS_RATIO, STORAGE_CAPACITY, CONTROLLER_RESERVE,
            CONTROLLER_RESERVE_MAX, CONTROLLER_MAX_UPGRADE_PER_TICK, SAFE_MODE_DURATION, SAFE_MODE_COOLDOWN,
            SAFE_MODE_COST, TOWER_HITS, TOWER_CAPACITY, TOWER_ENERGY_COST, TOWER_POWER_ATTACK, TOWER_POWER_HEAL,
            TOWER_POWER_REPAIR, TOWER_OPTIMAL_RANGE, TOWER_FALLOFF_RANGE, TOWER_FALLOFF, POWER_BANK_HITS,
            POWER_BANK_DECAY, EXTRACTOR_COOLDOWN, LAB_MINERAL_CAPACITY, LAB_ENERGY_CAPACITY, LAB_REACTION_AMOUNT,
            MINERAL_REGEN_TIME, DEPOSIT_DECAY_TIME, TERMINAL_CAPACITY, CONTAINER_HITS, CONTAINER_CAPACITY,
            CONTAINER_DECAY, CONTAINER_DECAY_TIME, CONTAINER_DECAY_TIME_OWNED, NUKER_COOLDOWN, NUKER_ENERGY_CAPACITY,
            NUKER_GHODIUM_CAPACITY, NUKE_LAND_TIME, NUKE_RANGE, FACTORY_CAPACITY, TOMBSTONE_DECAY_PER_PART,
            RUIN_DECAY, INVADERS_ENERGY_GOAL, POWER_BANK_RESPAWN_TIME, POWER_CREEP_LIFE_TIME, MAX_CONSTRUCTION_SITES,
            GCL_MULTIPLY, GCL_POW, TERMINAL_COOLDOWN, OBSERVER_RANGE,
            CONTROLLER_LEVELS, CONTROLLER_DOWNGRADE, EXTENSION_ENERGY_CAPACITY, RAMPART_HITS_MAX,
    )
}

static CHANGED: OnceLock<String> = OnceLock::new();

/// Takes `constants` from the settings file, before anything reads one. A name or value that cannot be used is an
/// error: a server that went on with the stock rules would only look changed.
pub fn set_rules(constants: &Json) -> Result<(), String> {
    let all = constants.as_obj().ok_or("constants: expected an object")?;
    for (name, v) in all {
        set_rule(name, v).map_err(|e| format!("constants.{name}: {e}"))?;
    }
    if !all.is_empty() {
        CHANGED.set(constants.to_json_string()).map_err(|_| "constants: already set")?;
    }
    Ok(())
}

/// The rules this server changed, as JSON, for the constants that players' code and the console see.
pub fn changed_rules() -> Option<&'static str> {
    CHANGED.get().map(String::as_str)
}

pub const OK: i32 = 0;
pub const ERR_NOT_OWNER: i32 = -1;
pub const ERR_NO_PATH: i32 = -2;
pub const ERR_NAME_EXISTS: i32 = -3;
pub const ERR_BUSY: i32 = -4;
pub const ERR_NOT_FOUND: i32 = -5;
pub const ERR_NOT_ENOUGH_RESOURCES: i32 = -6;
pub const ERR_INVALID_TARGET: i32 = -7;
pub const ERR_FULL: i32 = -8;
pub const ERR_NOT_IN_RANGE: i32 = -9;
pub const ERR_INVALID_ARGS: i32 = -10;
pub const ERR_TIRED: i32 = -11;
pub const ERR_NO_BODYPART: i32 = -12;
pub const ERR_RCL_NOT_ENOUGH: i32 = -14;
pub const ERR_GCL_NOT_ENOUGH: i32 = -15;

pub const TERRAIN_MASK_WALL: u8 = 1;
pub const TERRAIN_MASK_SWAMP: u8 = 2;
pub const TERRAIN_MASK_LAVA: u8 = 4;

pub static CREEP_LIFE_TIME: Rule<u64> = Rule::new(1500);
pub static CREEP_SPAWN_TIME: Rule<u64> = Rule::new(3);
pub static HARVEST_POWER: Rule<f64> = Rule::new(2.0);
pub static REPAIR_POWER: Rule<f64> = Rule::new(100.0);
pub const REPAIR_COST: f64 = 0.01;
pub static BUILD_POWER: Rule<f64> = Rule::new(5.0);
pub static UPGRADE_CONTROLLER_POWER: Rule<f64> = Rule::new(1.0);
pub static CARRY_CAPACITY: Rule<f64> = Rule::new(50.0);
pub static DISMANTLE_POWER: Rule<f64> = Rule::new(50.0);
pub const DISMANTLE_COST: f64 = 0.005;
pub static ATTACK_POWER: Rule<f64> = Rule::new(30.0);
pub static RANGED_ATTACK_POWER: Rule<f64> = Rule::new(10.0);
pub static HEAL_POWER: Rule<f64> = Rule::new(12.0);
pub static RANGED_HEAL_POWER: Rule<f64> = Rule::new(4.0);

pub static SOURCE_ENERGY_CAPACITY: Rule<f64> = Rule::new(3000.0);
pub static SOURCE_ENERGY_NEUTRAL_CAPACITY: Rule<f64> = Rule::new(1500.0);
pub static SOURCE_ENERGY_KEEPER_CAPACITY: Rule<f64> = Rule::new(4000.0);
pub static ENERGY_REGEN_TIME: Rule<u64> = Rule::new(300);
pub static ENERGY_DECAY: Rule<f64> = Rule::new(1000.0);

pub static SPAWN_HITS: Rule<f64> = Rule::new(5000.0);
pub static SPAWN_ENERGY_START: Rule<f64> = Rule::new(300.0);
pub static SPAWN_ENERGY_CAPACITY: Rule<f64> = Rule::new(300.0);
pub const EXTENSION_HITS: f64 = 1000.0;
pub const ROAD_HITS: f64 = 5000.0;
pub const ROAD_WEAROUT: f64 = 1.0;
pub const ROAD_WEAROUT_POWER_CREEP: f64 = 100.0;
pub static ROAD_DECAY_AMOUNT: Rule<f64> = Rule::new(100.0);
pub static ROAD_DECAY_TIME: Rule<u64> = Rule::new(1000);
pub static CONTAINER_HITS: Rule<f64> = Rule::new(250_000.0);
pub static CONTAINER_CAPACITY: Rule<f64> = Rule::new(2000.0);
pub static CONTAINER_DECAY: Rule<f64> = Rule::new(5000.0);
pub static CONTAINER_DECAY_TIME: Rule<u64> = Rule::new(100);
pub static CONTAINER_DECAY_TIME_OWNED: Rule<u64> = Rule::new(500);
pub const WALL_HITS: f64 = 1.0;
pub const WALL_HITS_MAX: f64 = 300_000_000.0;
pub const RAMPART_HITS: f64 = 1.0;
pub static RAMPART_DECAY_AMOUNT: Rule<f64> = Rule::new(300.0);
pub static RAMPART_DECAY_TIME: Rule<u64> = Rule::new(100);
pub const STORAGE_HITS: f64 = 10_000.0;
pub static STORAGE_CAPACITY: Rule<f64> = Rule::new(1_000_000.0);
pub static TOWER_HITS: Rule<f64> = Rule::new(3000.0);
pub static TOWER_CAPACITY: Rule<f64> = Rule::new(1000.0);
pub static TOWER_ENERGY_COST: Rule<f64> = Rule::new(10.0);
pub static TOWER_POWER_ATTACK: Rule<f64> = Rule::new(600.0);
pub static TOWER_POWER_HEAL: Rule<f64> = Rule::new(400.0);
pub static TOWER_POWER_REPAIR: Rule<f64> = Rule::new(800.0);
pub static TOWER_OPTIMAL_RANGE: Rule<i32> = Rule::new(5);
pub static TOWER_FALLOFF_RANGE: Rule<i32> = Rule::new(20);
pub static TOWER_FALLOFF: Rule<f64> = Rule::new(0.75);

pub const LINK_HITS: f64 = 1000.0;
pub static LINK_CAPACITY: Rule<f64> = Rule::new(800.0);
pub static LINK_COOLDOWN: Rule<f64> = Rule::new(1.0);
pub static LINK_LOSS_RATIO: Rule<f64> = Rule::new(0.03);

pub const LAB_HITS: f64 = 500.0;
pub static LAB_ENERGY_CAPACITY: Rule<f64> = Rule::new(2000.0);
pub static LAB_MINERAL_CAPACITY: Rule<f64> = Rule::new(3000.0);
pub const TERMINAL_HITS: f64 = 3000.0;
pub static TERMINAL_CAPACITY: Rule<f64> = Rule::new(300_000.0);
pub const FACTORY_HITS: f64 = 1000.0;
pub static FACTORY_CAPACITY: Rule<f64> = Rule::new(50_000.0);
pub const POWER_SPAWN_HITS: f64 = 5000.0;
pub const POWER_SPAWN_ENERGY_CAPACITY: f64 = 5000.0;
pub const POWER_SPAWN_POWER_CAPACITY: f64 = 100.0;
pub const NUKER_HITS: f64 = 1000.0;
pub static NUKER_ENERGY_CAPACITY: Rule<f64> = Rule::new(300_000.0);
pub static NUKER_GHODIUM_CAPACITY: Rule<f64> = Rule::new(5000.0);
pub static NUKER_COOLDOWN: Rule<u64> = Rule::new(100_000);
pub static NUKE_LAND_TIME: Rule<u64> = Rule::new(50_000);
pub const OBSERVER_HITS: f64 = 500.0;
pub const EXTRACTOR_HITS: f64 = 500.0;

pub static TOMBSTONE_DECAY_PER_PART: Rule<u64> = Rule::new(5);
pub static RUIN_DECAY: Rule<u64> = Rule::new(500);
pub const CONSTRUCTION_COST_ROAD_SWAMP_RATIO: f64 = 5.0;
pub const CONSTRUCTION_COST_ROAD_WALL_RATIO: f64 = 150.0;
pub const MAX_CREEP_SIZE: usize = 50;
pub static MAX_CONSTRUCTION_SITES: Rule<usize> = Rule::new(100);
pub const INTER_SHARD_MEMORY_LIMIT: usize = 102_400;

pub static CREEP_CLAIM_LIFE_TIME: Rule<u64> = Rule::new(600);
pub static CREEP_CORPSE_RATE: Rule<f64> = Rule::new(0.2);
pub const CREEP_PART_MAX_ENERGY: f64 = 125.0;
pub static SPAWN_RENEW_RATIO: Rule<f64> = Rule::new(1.2);
pub static HARVEST_MINERAL_POWER: Rule<f64> = Rule::new(1.0);
pub static HARVEST_DEPOSIT_POWER: Rule<f64> = Rule::new(1.0);
pub static EXTRACTOR_COOLDOWN: Rule<f64> = Rule::new(5.0);
pub const DEPOSIT_EXHAUST_MULTIPLY: f64 = 0.001;
pub const DEPOSIT_EXHAUST_POW: f64 = 1.2;
pub static DEPOSIT_DECAY_TIME: Rule<u64> = Rule::new(50_000);
pub static MINERAL_REGEN_TIME: Rule<u64> = Rule::new(50_000);
pub const MINERAL_DENSITY_CHANGE: f64 = 0.05;
pub const PORTAL_DECAY: u64 = 30_000;
pub const KEEPER_HITS: f64 = 5000.0;

pub const LAB_BOOST_MINERAL: f64 = 30.0;
pub const LAB_BOOST_ENERGY: f64 = 20.0;
pub const LAB_UNBOOST_MINERAL: f64 = 15.0;
pub static LAB_REACTION_AMOUNT: Rule<f64> = Rule::new(5.0);

pub static CONTROLLER_RESERVE: Rule<f64> = Rule::new(1.0);
pub static CONTROLLER_RESERVE_MAX: Rule<f64> = Rule::new(5000.0);
pub const CONTROLLER_CLAIM_DOWNGRADE: f64 = 300.0;
pub const CONTROLLER_ATTACK_BLOCKED_UPGRADE: u64 = 1000;
pub const CONTROLLER_NUKE_BLOCKED_UPGRADE: u64 = 200;
pub const CONTROLLER_DOWNGRADE_RESTORE: f64 = 100.0;
pub const CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD: f64 = 5000.0;
pub static CONTROLLER_MAX_UPGRADE_PER_TICK: Rule<f64> = Rule::new(15.0);
pub static SAFE_MODE_DURATION: Rule<u64> = Rule::new(20_000);
pub static SAFE_MODE_COOLDOWN: Rule<u64> = Rule::new(50_000);
pub static SAFE_MODE_COST: Rule<f64> = Rule::new(1000.0);

pub static NUKE_RANGE: Rule<i32> = Rule::new(10);
pub const NUKE_DAMAGE_CENTRE: f64 = 10_000_000.0;
pub const NUKE_DAMAGE_AROUND: f64 = 5_000_000.0;
pub const POWER_BANK_HIT_BACK: f64 = 0.5;
pub const POWER_SPAWN_ENERGY_RATIO: f64 = 50.0;

/// Transactions a player sees in each direction; older ones are thrown away.
pub const MARKET_TRANSACTIONS_KEPT: usize = 100;
pub static POWER_CREEP_LIFE_TIME: Rule<u64> = Rule::new(5000);
pub const POWER_CREEP_SPAWN_COOLDOWN_MS: u64 = 8 * 3600 * 1000;
pub const POWER_CREEP_DELETE_COOLDOWN_MS: u64 = 24 * 3600 * 1000;
pub const POWER_CREEP_MAX_LEVEL: f64 = 25.0;
pub const POWER_LEVEL_MULTIPLY: f64 = 1000.0;
pub const POWER_LEVEL_POW: f64 = 2.0;
pub const TOMBSTONE_DECAY_POWER_CREEP: u64 = 500;

pub const EFFECT_INVULNERABILITY: f64 = 1001.0;
pub const EFFECT_COLLAPSE_TIMER: f64 = 1002.0;

// The lists are per level of the invader core.
pub const INVADER_CORE_CREEP_SPAWN_TIME: [f64; 6] = [0.0, 0.0, 6.0, 3.0, 2.0, 1.0];
pub const INVADER_CORE_EXPAND_TIME: [u64; 6] = [0, 4000, 3500, 3000, 2500, 2000];
pub const STRONGHOLD_RAMPART_HITS: [f64; 6] = [0.0, 100_000.0, 200_000.0, 500_000.0, 1_000_000.0, 2_000_000.0];
pub const INVADER_CORE_HITS: f64 = 100_000.0;
pub const INVADER_CORE_CONTROLLER_POWER: f64 = 2.0;
pub const INVADER_CORE_CONTROLLER_DOWNGRADE: f64 = 5000.0;
pub const STRONGHOLD_DECAY_TICKS: f64 = 75_000.0;
pub static INVADERS_ENERGY_GOAL: Rule<f64> = Rule::new(100_000.0);
pub static POWER_BANK_HITS: Rule<f64> = Rule::new(2_000_000.0);
pub const POWER_BANK_CAPACITY_MIN: f64 = 500.0;
pub const POWER_BANK_CAPACITY_MAX: f64 = 5000.0;
pub const POWER_BANK_CAPACITY_CRIT: f64 = 0.3;
pub static POWER_BANK_DECAY: Rule<u64> = Rule::new(5000);
pub static POWER_BANK_RESPAWN_TIME: Rule<f64> = Rule::new(50_000.0);

pub const PWR_GENERATE_OPS: u32 = 1;
pub const PWR_OPERATE_SPAWN: u32 = 2;
pub const PWR_OPERATE_TOWER: u32 = 3;
pub const PWR_OPERATE_STORAGE: u32 = 4;
pub const PWR_OPERATE_LAB: u32 = 5;
pub const PWR_OPERATE_EXTENSION: u32 = 6;
pub const PWR_OPERATE_OBSERVER: u32 = 7;
pub const PWR_OPERATE_TERMINAL: u32 = 8;
pub const PWR_DISRUPT_SPAWN: u32 = 9;
pub const PWR_DISRUPT_TOWER: u32 = 10;
pub const PWR_DISRUPT_SOURCE: u32 = 11;
pub const PWR_SHIELD: u32 = 12;
pub const PWR_REGEN_SOURCE: u32 = 13;
pub const PWR_REGEN_MINERAL: u32 = 14;
pub const PWR_DISRUPT_TERMINAL: u32 = 15;
pub const PWR_OPERATE_POWER: u32 = 16;
pub const PWR_FORTIFY: u32 = 17;
pub const PWR_OPERATE_CONTROLLER: u32 = 18;
pub const PWR_OPERATE_FACTORY: u32 = 19;

pub const BODYPARTS_ALL: &[&str] = &[
    "move",
    "work",
    "carry",
    "attack",
    "ranged_attack",
    "tough",
    "heal",
    "claim",
];

pub const OBSTACLE_OBJECT_TYPES: &[&str] = &[
    "spawn",
    "creep",
    "powerCreep",
    "source",
    "mineral",
    "deposit",
    "controller",
    "constructedWall",
    "extension",
    "link",
    "storage",
    "tower",
    "observer",
    "powerSpawn",
    "powerBank",
    "lab",
    "terminal",
    "nuker",
    "factory",
    "invaderCore",
];

pub static CONTROLLER_LEVELS: Rule<[f64; 8]> = Rule::new([
    0.0,
    200.0,
    45_000.0,
    135_000.0,
    405_000.0,
    1_215_000.0,
    3_645_000.0,
    10_935_000.0,
]);

pub static CONTROLLER_DOWNGRADE: Rule<[u64; 9]> = Rule::new([
    0, 20_000, 10_000, 20_000, 40_000, 80_000, 120_000, 150_000, 200_000,
]);

/// In the order of `BODYPARTS_ALL`.
pub static BODYPART_COST: Rule<[f64; 8]> = Rule::new([50.0, 100.0, 50.0, 80.0, 150.0, 10.0, 250.0, 600.0]);

pub fn bodypart_cost(part: &str) -> Option<f64> {
    BODYPARTS_ALL.iter().position(|p| *p == part).map(|i| BODYPART_COST.get_ref()[i])
}

/// By controller level.
pub static EXTENSION_ENERGY_CAPACITY: Rule<[f64; 9]> = Rule::new([50.0, 50.0, 50.0, 50.0, 50.0, 50.0, 50.0, 100.0, 200.0]);

pub fn extension_energy_capacity(rcl: u8) -> f64 {
    EXTENSION_ENERGY_CAPACITY.get_ref()[(rcl as usize).min(8)]
}

/// Everything a player can build, in the order of the two tables below.
const BUILDABLE: [&str; 16] = [
    "spawn", "extension", "road", "constructedWall", "rampart", "link", "storage", "tower", "observer", "powerSpawn",
    "extractor", "lab", "terminal", "container", "nuker", "factory",
];

fn buildable(structure_type: &str) -> Option<usize> {
    BUILDABLE.iter().position(|kind| *kind == structure_type)
}

pub static CONSTRUCTION_COST: Rule<[f64; 16]> = Rule::new([
    15_000.0, 3000.0, 300.0, 1.0, 1.0, 5000.0, 30_000.0, 5000.0, 8000.0, 100_000.0, 5000.0, 50_000.0, 100_000.0, 5000.0,
    100_000.0, 100_000.0,
]);

pub fn construction_cost(structure_type: &str) -> Option<f64> {
    buildable(structure_type).map(|i| CONSTRUCTION_COST.get_ref()[i])
}

/// How many of each a controller level allows.
pub static CONTROLLER_STRUCTURES: Rule<[[usize; 9]; 16]> = Rule::new([
    [0, 1, 1, 1, 1, 1, 1, 2, 3],
    [0, 0, 5, 10, 20, 30, 40, 50, 60],
    [2500; 9],
    [0, 0, 2500, 2500, 2500, 2500, 2500, 2500, 2500],
    [0, 0, 2500, 2500, 2500, 2500, 2500, 2500, 2500],
    [0, 0, 0, 0, 0, 2, 3, 4, 6],
    [0, 0, 0, 0, 1, 1, 1, 1, 1],
    [0, 0, 0, 1, 1, 2, 2, 3, 6],
    [0, 0, 0, 0, 0, 0, 0, 0, 1],
    [0, 0, 0, 0, 0, 0, 0, 0, 1],
    [0, 0, 0, 0, 0, 0, 1, 1, 1],
    [0, 0, 0, 0, 0, 0, 3, 6, 10],
    [0, 0, 0, 0, 0, 0, 1, 1, 1],
    [5; 9],
    [0, 0, 0, 0, 0, 0, 0, 0, 1],
    [0, 0, 0, 0, 0, 0, 0, 1, 1],
]);

pub fn controller_structures(structure_type: &str, rcl: u8) -> usize {
    buildable(structure_type).map_or(0, |i| CONTROLLER_STRUCTURES.get_ref()[i][(rcl as usize).min(8)])
}

/// By controller level.
pub static RAMPART_HITS_MAX: Rule<[f64; 9]> = Rule::new([
    0.0, 0.0, 300_000.0, 1_000_000.0, 3_000_000.0, 10_000_000.0, 30_000_000.0, 100_000_000.0, 300_000_000.0,
]);

pub fn rampart_hits_max(rcl: u8) -> f64 {
    RAMPART_HITS_MAX.get_ref()[(rcl as usize).min(8)]
}

pub static GCL_MULTIPLY: Rule<f64> = Rule::new(1_000_000.0);
pub static GCL_POW: Rule<f64> = Rule::new(2.4);
pub static TERMINAL_COOLDOWN: Rule<u64> = Rule::new(10);
/// Only the game's own API in a player's bot looks at this one and at `MAX_CONSTRUCTION_SITES`.
pub static OBSERVER_RANGE: Rule<u64> = Rule::new(10);

pub fn is_obstacle_type(t: &str) -> bool {
    OBSTACLE_OBJECT_TYPES.contains(&t)
}

// What `Room.getEventLog` tells.
pub const EVENT_ATTACK: u32 = 1;
pub const EVENT_OBJECT_DESTROYED: u32 = 2;
pub const EVENT_ATTACK_CONTROLLER: u32 = 3;
pub const EVENT_BUILD: u32 = 4;
pub const EVENT_HARVEST: u32 = 5;
pub const EVENT_HEAL: u32 = 6;
pub const EVENT_REPAIR: u32 = 7;
pub const EVENT_RESERVE_CONTROLLER: u32 = 8;
pub const EVENT_UPGRADE_CONTROLLER: u32 = 9;
pub const EVENT_EXIT: u32 = 10;
pub const EVENT_POWER: u32 = 11;
pub const EVENT_TRANSFER: u32 = 12;
pub const EVENT_ATTACK_TYPE_MELEE: f64 = 1.0;
pub const EVENT_ATTACK_TYPE_RANGED: f64 = 2.0;
pub const EVENT_ATTACK_TYPE_RANGED_MASS: f64 = 3.0;
pub const EVENT_ATTACK_TYPE_DISMANTLE: f64 = 4.0;
pub const EVENT_ATTACK_TYPE_HIT_BACK: f64 = 5.0;
pub const EVENT_ATTACK_TYPE_NUKE: f64 = 6.0;
pub const EVENT_HEAL_TYPE_MELEE: f64 = 1.0;
pub const EVENT_HEAL_TYPE_RANGED: f64 = 2.0;
