//! Intent routing types shared across runners (`Strict`, `FastJs`, `Native`) and P2/P3.

use crate::doc::Obj;
use std::collections::HashMap;

/// Structured user intents produced by any runner mode (P1 -> P2).
#[derive(Clone, Debug, Default)]
pub struct UserIntents {
    /// Object-level intents keyed by `object_id -> intent_name -> payload`.
    pub objects: HashMap<String, HashMap<String, Obj>>,
    /// Room-level intents keyed by `room_name -> intent_name -> payloads`; a bot may give the
    /// same order several times in one tick.
    pub rooms: HashMap<String, HashMap<String, Vec<Obj>>>,
    /// Global intents (market, power creeps, etc.) keyed by `intent_name -> payloads`.
    pub global: HashMap<String, Vec<Obj>>,
    /// Notifications requested via `Game.notify`.
    pub notify: Vec<(String, u32)>,
}

impl UserIntents {
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts billable intents (excludes `say` and `pull` per vanilla Screeps billing).
    pub fn billable_count(&self) -> usize {
        let mut count = 0usize;
        for intents in self.objects.values() {
            for name in intents.keys() {
                if name != "say" && name != "pull" {
                    count += 1;
                }
            }
        }
        for intents in self.rooms.values() {
            count += intents.values().map(Vec::len).sum::<usize>();
        }
        count += self.global.values().map(Vec::len).sum::<usize>();
        count
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
            && self.rooms.is_empty()
            && self.global.is_empty()
            && self.notify.is_empty()
    }
}
