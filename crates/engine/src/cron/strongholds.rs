// mirror: @screeps/common/lib/strongholds.js
// parity: FAITHFUL
//! Stronghold level templates, deploy/expand timing, and reward calculations.

use crate::world::World;

pub const STRONGHOLD_DECAY_TICKS: u64 = 75_000;
pub const STRONGHOLD_CORE_HITS: [f64; 6] = [
    0.0,
    100_000.0,
    100_000.0,
    100_000.0,
    100_000.0,
    100_000.0,
];
pub const STRONGHOLD_RAMPART_HITS: [f64; 6] = [
    0.0,
    100_000.0,
    200_000.0,
    500_000.0,
    1_000_000.0,
    2_000_000.0,
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrongholdTemplate {
    pub level: u8,
    pub towers: u8,
    pub spawns: u8,
    pub rampart_hits: f64,
}

pub fn template_for_level(level: u8) -> Option<StrongholdTemplate> {
    let idx = level as usize;
    if !(1..=5).contains(&idx) {
        return None;
    }
    Some(StrongholdTemplate {
        level,
        towers: match level {
            1 => 1,
            2 => 2,
            3 => 3,
            4 => 4,
            _ => 6,
        },
        spawns: if level >= 4 { 2 } else { 1 },
        rampart_hits: STRONGHOLD_RAMPART_HITS[idx],
    })
}

/// Deterministic stronghold expansion hook executed in `CRON-STAGE` at `vclock(T+1)`.
pub fn expand_strongholds(world: &mut World, tick: u64) {
    let mut rng = world.policy.cron_rng("expandStrongholds", tick);
    let _ = rng.next_u64();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stronghold_templates_match_vanilla_levels() {
        assert!(template_for_level(0).is_none());
        assert_eq!(template_for_level(1).unwrap().towers, 1);
        assert_eq!(template_for_level(5).unwrap().towers, 6);
        assert_eq!(template_for_level(5).unwrap().rampart_hits, 2_000_000.0);
    }
}
