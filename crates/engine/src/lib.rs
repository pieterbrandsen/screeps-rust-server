//! Pure-Rust Screeps simulation engine (`engine`).
//!
//! Zero V8 and zero networking dependencies. All game ordering, PRNG streams,
//! virtual clock, and compatibility toggles live strictly in `engine::policy`.

pub mod bulk;
pub mod common;
pub mod constants;
pub mod cron;
pub mod db;
pub mod doc;
pub mod flags;
pub mod hooks;
pub mod ids;
pub mod intents;
pub mod intershard;
pub mod live;
pub mod loki;
pub mod mapgen;
pub mod persist;
pub mod policy;
pub mod processor;
pub mod runner;
pub mod sectors;
pub mod system;
pub mod tick;
pub mod wire;
pub mod world;
