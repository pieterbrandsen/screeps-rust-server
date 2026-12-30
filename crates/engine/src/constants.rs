// mirror: @screeps/common/lib/constants.js
// parity: FAITHFUL
//! Core Screeps game constants.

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

pub const CREEP_LIFE_TIME: u64 = 1500;
pub const CREEP_SPAWN_TIME: u64 = 3;
pub const HARVEST_POWER: f64 = 2.0;
pub const REPAIR_POWER: f64 = 100.0;
pub const REPAIR_COST: f64 = 0.01;
pub const BUILD_POWER: f64 = 5.0;
pub const UPGRADE_CONTROLLER_POWER: f64 = 1.0;
pub const CARRY_CAPACITY: f64 = 50.0;
pub const DISMANTLE_POWER: f64 = 50.0;
pub const DISMANTLE_COST: f64 = 0.005;
pub const ATTACK_POWER: f64 = 30.0;
pub const RANGED_ATTACK_POWER: f64 = 10.0;
pub const HEAL_POWER: f64 = 12.0;
pub const RANGED_HEAL_POWER: f64 = 4.0;

pub const SOURCE_ENERGY_CAPACITY: f64 = 3000.0;
pub const SOURCE_ENERGY_NEUTRAL_CAPACITY: f64 = 1500.0;
pub const SOURCE_ENERGY_KEEPER_CAPACITY: f64 = 4000.0;
pub const ENERGY_REGEN_TIME: u64 = 300;
pub const ENERGY_DECAY: f64 = 1000.0;

pub const SPAWN_HITS: f64 = 5000.0;
pub const SPAWN_ENERGY_START: f64 = 300.0;
pub const SPAWN_ENERGY_CAPACITY: f64 = 300.0;
pub const EXTENSION_HITS: f64 = 1000.0;
pub const ROAD_HITS: f64 = 5000.0;
pub const ROAD_WEAROUT: f64 = 1.0;
pub const ROAD_WEAROUT_POWER_CREEP: f64 = 100.0;
pub const ROAD_DECAY_AMOUNT: f64 = 100.0;
pub const ROAD_DECAY_TIME: u64 = 1000;
pub const CONTAINER_HITS: f64 = 250_000.0;
pub const CONTAINER_CAPACITY: f64 = 2000.0;
pub const CONTAINER_DECAY: f64 = 5000.0;
pub const CONTAINER_DECAY_TIME: u64 = 100;
pub const CONTAINER_DECAY_TIME_OWNED: u64 = 500;
pub const WALL_HITS: f64 = 1.0;
pub const WALL_HITS_MAX: f64 = 300_000_000.0;
pub const RAMPART_HITS: f64 = 1.0;
pub const RAMPART_DECAY_AMOUNT: f64 = 300.0;
pub const RAMPART_DECAY_TIME: u64 = 100;
pub const STORAGE_HITS: f64 = 10_000.0;
pub const STORAGE_CAPACITY: f64 = 1_000_000.0;
pub const TOWER_HITS: f64 = 3000.0;
pub const TOWER_CAPACITY: f64 = 1000.0;
pub const TOWER_ENERGY_COST: f64 = 10.0;
pub const TOWER_POWER_ATTACK: f64 = 600.0;
pub const TOWER_POWER_HEAL: f64 = 400.0;
pub const TOWER_POWER_REPAIR: f64 = 800.0;
pub const TOWER_OPTIMAL_RANGE: i32 = 5;
pub const TOWER_FALLOFF_RANGE: i32 = 20;
pub const TOWER_FALLOFF: f64 = 0.75;

pub const LINK_HITS: f64 = 1000.0;
pub const LINK_CAPACITY: f64 = 800.0;
pub const LINK_COOLDOWN: f64 = 1.0;
pub const LINK_LOSS_RATIO: f64 = 0.03;

pub const LAB_HITS: f64 = 500.0;
pub const LAB_ENERGY_CAPACITY: f64 = 2000.0;
pub const LAB_MINERAL_CAPACITY: f64 = 3000.0;
pub const TERMINAL_HITS: f64 = 3000.0;
pub const TERMINAL_CAPACITY: f64 = 300_000.0;
pub const FACTORY_HITS: f64 = 1000.0;
pub const FACTORY_CAPACITY: f64 = 50_000.0;
pub const POWER_SPAWN_HITS: f64 = 5000.0;
pub const POWER_SPAWN_ENERGY_CAPACITY: f64 = 5000.0;
pub const POWER_SPAWN_POWER_CAPACITY: f64 = 100.0;
pub const NUKER_HITS: f64 = 1000.0;
pub const NUKER_ENERGY_CAPACITY: f64 = 300_000.0;
pub const NUKER_GHODIUM_CAPACITY: f64 = 5000.0;
pub const NUKER_COOLDOWN: u64 = 100_000;
pub const NUKE_LAND_TIME: u64 = 50_000;
pub const OBSERVER_HITS: f64 = 500.0;
pub const EXTRACTOR_HITS: f64 = 500.0;

pub const TOMBSTONE_DECAY_PER_PART: u64 = 5;
pub const RUIN_DECAY: u64 = 500;
pub const CONSTRUCTION_COST_ROAD_SWAMP_RATIO: f64 = 5.0;
pub const CONSTRUCTION_COST_ROAD_WALL_RATIO: f64 = 150.0;
pub const MAX_CREEP_SIZE: usize = 50;
pub const MAX_CONSTRUCTION_SITES: usize = 100;
pub const INTER_SHARD_MEMORY_LIMIT: usize = 102_400;

pub const CREEP_CLAIM_LIFE_TIME: u64 = 600;
pub const CREEP_CORPSE_RATE: f64 = 0.2;
pub const CREEP_PART_MAX_ENERGY: f64 = 125.0;
pub const SPAWN_RENEW_RATIO: f64 = 1.2;
pub const HARVEST_MINERAL_POWER: f64 = 1.0;
pub const HARVEST_DEPOSIT_POWER: f64 = 1.0;
pub const EXTRACTOR_COOLDOWN: f64 = 5.0;
pub const DEPOSIT_EXHAUST_MULTIPLY: f64 = 0.001;
pub const DEPOSIT_EXHAUST_POW: f64 = 1.2;
pub const DEPOSIT_DECAY_TIME: u64 = 50_000;
pub const MINERAL_REGEN_TIME: u64 = 50_000;
pub const MINERAL_DENSITY_CHANGE: f64 = 0.05;
pub const PORTAL_DECAY: u64 = 30_000;
pub const KEEPER_HITS: f64 = 5000.0;

pub const LAB_BOOST_MINERAL: f64 = 30.0;
pub const LAB_BOOST_ENERGY: f64 = 20.0;
pub const LAB_UNBOOST_MINERAL: f64 = 15.0;
pub const LAB_REACTION_AMOUNT: f64 = 5.0;

pub const CONTROLLER_RESERVE: f64 = 1.0;
pub const CONTROLLER_RESERVE_MAX: f64 = 5000.0;
pub const CONTROLLER_CLAIM_DOWNGRADE: f64 = 300.0;
pub const CONTROLLER_ATTACK_BLOCKED_UPGRADE: u64 = 1000;
pub const CONTROLLER_NUKE_BLOCKED_UPGRADE: u64 = 200;
pub const CONTROLLER_DOWNGRADE_RESTORE: f64 = 100.0;
pub const CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD: f64 = 5000.0;
pub const CONTROLLER_MAX_UPGRADE_PER_TICK: f64 = 15.0;
pub const SAFE_MODE_DURATION: u64 = 20_000;
pub const SAFE_MODE_COOLDOWN: u64 = 50_000;
pub const SAFE_MODE_COST: f64 = 1000.0;

pub const NUKE_RANGE: i32 = 10;
pub const NUKE_DAMAGE_CENTRE: f64 = 10_000_000.0;
pub const NUKE_DAMAGE_AROUND: f64 = 5_000_000.0;
pub const POWER_BANK_HIT_BACK: f64 = 0.5;
pub const POWER_SPAWN_ENERGY_RATIO: f64 = 50.0;

/// Transactions a player sees in each direction; older ones are thrown away.
pub const MARKET_TRANSACTIONS_KEPT: usize = 100;
pub const POWER_CREEP_LIFE_TIME: u64 = 5000;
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
pub const INVADERS_ENERGY_GOAL: f64 = 100_000.0;
pub const POWER_BANK_HITS: f64 = 2_000_000.0;
pub const POWER_BANK_CAPACITY_MIN: f64 = 500.0;
pub const POWER_BANK_CAPACITY_MAX: f64 = 5000.0;
pub const POWER_BANK_CAPACITY_CRIT: f64 = 0.3;
pub const POWER_BANK_DECAY: u64 = 5000;
pub const POWER_BANK_RESPAWN_TIME: f64 = 50_000.0;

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

pub const CONTROLLER_LEVELS: [f64; 8] = [
    0.0,
    200.0,
    45_000.0,
    135_000.0,
    405_000.0,
    1_215_000.0,
    3_645_000.0,
    10_935_000.0,
];

pub const CONTROLLER_DOWNGRADE: [u64; 9] = [
    0, 20_000, 10_000, 20_000, 40_000, 80_000, 120_000, 150_000, 200_000,
];

pub const CONTROLLER_STRUCTURES_SPAWN: [usize; 9] = [0, 1, 1, 1, 1, 1, 1, 2, 3];
pub const CONTROLLER_STRUCTURES_EXTENSION: [usize; 9] = [0, 0, 5, 10, 20, 30, 40, 50, 60];
pub const CONTROLLER_STRUCTURES_TOWER: [usize; 9] = [0, 0, 0, 1, 1, 2, 2, 3, 6];
pub const CONTROLLER_STRUCTURES_STORAGE: [usize; 9] = [0, 0, 0, 0, 1, 1, 1, 1, 1];
pub const CONTROLLER_STRUCTURES_LINK: [usize; 9] = [0, 0, 0, 0, 0, 2, 3, 4, 6];
pub const CONTROLLER_STRUCTURES_TERMINAL: [usize; 9] = [0, 0, 0, 0, 0, 0, 1, 1, 1];
pub const CONTROLLER_STRUCTURES_LAB: [usize; 9] = [0, 0, 0, 0, 0, 0, 3, 6, 10];
pub const CONTROLLER_STRUCTURES_FACTORY: [usize; 9] = [0, 0, 0, 0, 0, 0, 0, 1, 1];
pub const CONTROLLER_STRUCTURES_OBSERVER: [usize; 9] = [0, 0, 0, 0, 0, 0, 0, 0, 1];
pub const CONTROLLER_STRUCTURES_POWER_SPAWN: [usize; 9] = [0, 0, 0, 0, 0, 0, 0, 0, 1];
pub const CONTROLLER_STRUCTURES_NUKER: [usize; 9] = [0, 0, 0, 0, 0, 0, 0, 0, 1];
pub const CONTROLLER_STRUCTURES_EXTRACTOR: [usize; 9] = [0, 0, 0, 0, 0, 0, 1, 1, 1];

pub fn bodypart_cost(part: &str) -> Option<f64> {
    match part {
        "move" => Some(50.0),
        "work" => Some(100.0),
        "attack" => Some(80.0),
        "carry" => Some(50.0),
        "heal" => Some(250.0),
        "ranged_attack" => Some(150.0),
        "tough" => Some(10.0),
        "claim" => Some(600.0),
        _ => None,
    }
}

pub fn extension_energy_capacity(rcl: u8) -> f64 {
    match rcl {
        0..=6 => 50.0,
        7 => 100.0,
        _ => 200.0,
    }
}

pub fn construction_cost(structure_type: &str) -> Option<f64> {
    match structure_type {
        "spawn" => Some(15_000.0),
        "extension" => Some(3000.0),
        "road" => Some(300.0),
        "constructedWall" => Some(1.0),
        "rampart" => Some(1.0),
        "link" => Some(5000.0),
        "storage" => Some(30_000.0),
        "tower" => Some(5000.0),
        "observer" => Some(8000.0),
        "powerSpawn" => Some(100_000.0),
        "extractor" => Some(5000.0),
        "lab" => Some(50_000.0),
        "terminal" => Some(100_000.0),
        "container" => Some(5000.0),
        "nuker" => Some(100_000.0),
        "factory" => Some(100_000.0),
        _ => None,
    }
}

pub fn controller_structures(structure_type: &str, rcl: u8) -> usize {
    let idx = (rcl as usize).min(8);
    match structure_type {
        "spawn" => CONTROLLER_STRUCTURES_SPAWN[idx],
        "extension" => CONTROLLER_STRUCTURES_EXTENSION[idx],
        "tower" => CONTROLLER_STRUCTURES_TOWER[idx],
        "storage" => CONTROLLER_STRUCTURES_STORAGE[idx],
        "link" => CONTROLLER_STRUCTURES_LINK[idx],
        "terminal" => CONTROLLER_STRUCTURES_TERMINAL[idx],
        "lab" => CONTROLLER_STRUCTURES_LAB[idx],
        "factory" => CONTROLLER_STRUCTURES_FACTORY[idx],
        "observer" => CONTROLLER_STRUCTURES_OBSERVER[idx],
        "powerSpawn" => CONTROLLER_STRUCTURES_POWER_SPAWN[idx],
        "nuker" => CONTROLLER_STRUCTURES_NUKER[idx],
        "extractor" => CONTROLLER_STRUCTURES_EXTRACTOR[idx],
        "road" => 2500,
        "container" => 5,
        "constructedWall" | "rampart" if idx >= 2 => 2500,
        _ => 0,
    }
}

pub fn rampart_hits_max(rcl: u8) -> f64 {
    match rcl {
        0 | 1 => 0.0,
        2 => 300_000.0,
        3 => 1_000_000.0,
        4 => 3_000_000.0,
        5 => 10_000_000.0,
        6 => 30_000_000.0,
        7 => 100_000_000.0,
        _ => 300_000_000.0,
    }
}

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
