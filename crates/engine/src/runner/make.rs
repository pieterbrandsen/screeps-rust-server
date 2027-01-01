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
        .filter(|u| u.active > 0 && u.cpu > 0 && u.has_bot())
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
    // A command gets one try, also when it is what broke the tick. A bot that rests has not seen it yet.
    if !out.is_resting {
        user.console_commands.clear();
    }
    if out.wall_reset || out.total_error {
        return;
    }
    // Nor what was written from outside.
    if !out.is_resting {
        user.outside_memory = Default::default();
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use util::jsstr::JsStr;

    #[test]
    fn a_command_and_new_memory_wait_for_a_bot_that_rests() {
        let mut world = World::new(crate::policy::Policy::default());
        let mut user = crate::world::UserState::new("u".into(), "u".into(), 20, 0);
        user.console_commands.push(("1".into(), false));
        user.set_memory(JsStr::from_utf8("new"));
        world.users.insert("u".into(), user);
        let mut out = RunOutput { user_id: "u".into(), is_resting: true, ..Default::default() };
        save_run(&mut world, &out);
        assert_eq!(world.users["u"].console_commands.len(), 1);
        assert!(world.users["u"].outside_memory.is_memory_new);
        out.is_resting = false;
        save_run(&mut world, &out);
        assert!(world.users["u"].console_commands.is_empty());
        assert!(!world.users["u"].outside_memory.is_memory_new);
    }
}
