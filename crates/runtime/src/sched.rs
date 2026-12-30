//! LPT initial cursor + home-worker affinity + steal-largest runner scheduler (Phase 5).

use std::collections::HashMap;

#[derive(Default, Debug)]
pub struct RunnerScheduler {
    home_worker: HashMap<String, usize>,
}

impl RunnerScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn assign_home(&mut self, user_id: String, worker: usize) {
        self.home_worker.insert(user_id, worker);
    }

    pub fn home_of(&self, user_id: &str) -> Option<usize> {
        self.home_worker.get(user_id).copied()
    }

    /// Orders job indices by descending estimated cost (Longest Processing Time first).
    pub fn lpt_order(costs_ns: &[u64]) -> Vec<usize> {
        let mut order: Vec<usize> = (0..costs_ns.len()).collect();
        order.sort_by(|&a, &b| costs_ns[b].cmp(&costs_ns[a]).then_with(|| a.cmp(&b)));
        order
    }

    /// Selects the next job for `worker`: prefers the heaviest job already homed on
    /// `worker` (cache/JIT warmth), otherwise steals the heaviest remaining job.
    pub fn next_job_for_worker(
        &mut self,
        worker: usize,
        queue: &mut Vec<(usize, u64)>,
        user_ids: &[String],
    ) -> Option<usize> {
        if queue.is_empty() {
            return None;
        }
        let mut best_home: Option<(usize, u64)> = None;
        let mut best_any: (usize, u64) = (0, queue[0].1);
        for (pos, &(job_idx, cost)) in queue.iter().enumerate() {
            if cost > best_any.1 {
                best_any = (pos, cost);
            }
            if let Some(uid) = user_ids.get(job_idx) {
                if self.home_of(uid) == Some(worker) {
                    if best_home.is_none_or(|(_, bc)| cost > bc) {
                        best_home = Some((pos, cost));
                    }
                }
            }
        }
        let pick_pos = best_home.map(|(p, _)| p).unwrap_or(best_any.0);
        let (job_idx, _) = queue.swap_remove(pick_pos);
        if let Some(uid) = user_ids.get(job_idx) {
            self.assign_home(uid.clone(), worker);
        }
        Some(job_idx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduler_prefers_home_worker_then_steals_largest() {
        let users = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let mut sched = RunnerScheduler::new();
        sched.assign_home("b".into(), 1);
        let mut q = vec![(0, 100), (1, 50), (2, 200)];
        // Worker 1 prefers its homed job `b` even though `c` is larger.
        assert_eq!(sched.next_job_for_worker(1, &mut q, &users), Some(1));
        // Worker 0 has no homed job left, so it steals the largest (`c`).
        assert_eq!(sched.next_job_for_worker(0, &mut q, &users), Some(2));
        assert_eq!(sched.home_of("c"), Some(0));
    }
}
