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
}
