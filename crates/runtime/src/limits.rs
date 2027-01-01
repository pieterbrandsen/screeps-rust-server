//! What one tick of a bot may take, whatever language the bot is written in.

use engine::runner::RunJob;
use std::time::Duration;

/// A bot that starts has more to do than in other ticks: a large one in JavaScript compiles for seconds.
pub const FIRST_RUN: Duration = Duration::from_secs(10);
/// How many ticks apart one player may have such a start.
pub const LONG_START_EVERY: u64 = 100;
/// The most a tick may cost, as `Game.cpu.tickLimit` says.
pub const TICK_LIMIT_MS: i64 = 500;
pub const ERROR_CHARS: usize = 10_000;
/// The official limit on `InterShardMemory`.
pub const INTER_SHARD_BYTES: usize = 100 * 1024;
pub const TIMED_OUT: &str = "Script execution timed out: CPU time limit reached";

/// How long a tick may take on the clock, where `longest` is for one of `TICK_LIMIT_MS`. A player with an empty CPU bucket
/// gets less time, so an endless loop soon costs little.
pub fn tick_timeout(longest: Duration, job: &RunJob) -> Duration {
    let allowed_ms = (job.cpu_limit as i64 + job.cpu_bucket).clamp(20, TICK_LIMIT_MS);
    longest.mul_f64(allowed_ms as f64 / TICK_LIMIT_MS as f64)
}
