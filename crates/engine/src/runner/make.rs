// mirror: @screeps/driver/lib/runtime/make.js
// parity: FAITHFUL
//! Runner selection (`users_to_run`) and P2 billing/save (`save_run`).

use crate::runner::{CodeBundle, RunJob, RunOutput};
use crate::world::World;
use std::sync::Arc;

pub fn users_to_run(world: &World) -> Vec<RunJob> {
    let mut ids: Vec<String> = world
        .users
        .values()
        .filter(|u| u.active > 0 && u.cpu > 0 && !u.code_modules.is_empty())
        .map(|u| u.id.clone())
        .collect();
    world.policy.order_users(&mut ids);

    let mut jobs = Vec::with_capacity(ids.len());
    for user_id in ids {
        let u = &world.users[&user_id];
        if u.skip_ticks_penalty > 0 {
            continue;
        }
        let code = Arc::new(CodeBundle {
            branch: u.code_branch.clone(),
            timestamp: u.code_timestamp,
            modules: u.code_modules.clone(),
        });
        jobs.push(RunJob {
            user_id: user_id.clone(),
            game_time: world.game_time(),
            cpu_limit: u.cpu,
            cpu_bucket: u.cpu_available,
            runner_mode: u.runner_mode.clone(),
            code,
            input: crate::runner::data::build_input(world, &user_id),
        });
    }
    jobs
}

pub fn save_run(world: &mut World, out: &RunOutput) {
    let Some(user) = world.users.get_mut(&out.user_id) else {
        return;
    };
    // A command gets one try, also when it is what broke the tick.
    user.console_commands.clear();
    if out.wall_reset || out.total_error {
        return;
    }
    user.outside_memory = Default::default();
    if let Some(mem) = &out.memory {
        user.memory = mem.clone();
    }
    for (seg, data) in &out.memory_segments {
        user.segments.insert(*seg, data.clone());
    }
    if let Some(ism) = &out.inter_shard_memory {
        user.inter_shard_memory = ism.clone();
    }
    let billed = out.billed_cpu() as i64;
    user.last_used_cpu = billed.max(0) as u32;
    let delta = user.cpu as i64 - billed;
    user.cpu_available = (user.cpu_available + delta).clamp(0, 10_000);
}
