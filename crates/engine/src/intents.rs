//! Intent routing types shared across runners (`Strict`, `FastJs`, `Native`) and P2/P3.

use crate::doc::{Atom, Id, Obj};
use std::collections::HashMap;

/// Zero-heap-string typed intent enum for high-density native Rust bots.
#[derive(Clone, Debug, PartialEq)]
pub enum TypedIntent {
    Move { actor: Id, direction: u8 },
    Harvest { actor: Id, target: Id },
    Transfer { actor: Id, target: Id, resource: Atom, amount: f64 },
    Withdraw { actor: Id, target: Id, resource: Atom, amount: f64 },
    Pickup { actor: Id, target: Id },
    Drop { actor: Id, resource: Atom, amount: f64 },
    UpgradeController { actor: Id, target: Id },
    Build { actor: Id, target: Id },
    Repair { actor: Id, target: Id },
    Attack { actor: Id, target: Id },
    RangedAttack { actor: Id, target: Id },
    Heal { actor: Id, target: Id },
    RangedHeal { actor: Id, target: Id },
}

impl TypedIntent {
    #[inline]
    pub fn actor_id(&self) -> Id {
        match *self {
            Self::Move { actor, .. }
            | Self::Harvest { actor, .. }
            | Self::Transfer { actor, .. }
            | Self::Withdraw { actor, .. }
            | Self::Pickup { actor, .. }
            | Self::Drop { actor, .. }
            | Self::UpgradeController { actor, .. }
            | Self::Build { actor, .. }
            | Self::Repair { actor, .. }
            | Self::Attack { actor, .. }
            | Self::RangedAttack { actor, .. }
            | Self::Heal { actor, .. }
            | Self::RangedHeal { actor, .. } => actor,
        }
    }

    #[inline]
    pub fn intent_name(&self) -> &'static str {
        match self {
            Self::Move { .. } => "move",
            Self::Harvest { .. } => "harvest",
            Self::Transfer { .. } => "transfer",
            Self::Withdraw { .. } => "withdraw",
            Self::Pickup { .. } => "pickup",
            Self::Drop { .. } => "drop",
            Self::UpgradeController { .. } => "upgradeController",
            Self::Build { .. } => "build",
            Self::Repair { .. } => "repair",
            Self::Attack { .. } => "attack",
            Self::RangedAttack { .. } => "rangedAttack",
            Self::Heal { .. } => "heal",
            Self::RangedHeal { .. } => "rangedHeal",
        }
    }
}

/// Structured user intents produced by any runner mode (P1 -> P2).
#[derive(Clone, Debug, Default)]
pub struct UserIntents {
    /// Object-level intents keyed by `object_id -> intent_name -> payload`.
    pub objects: HashMap<String, HashMap<String, Obj>>,
    /// Zero-allocation flat typed intents (used by high-density `Native` bots).
    pub typed: Vec<TypedIntent>,
    /// Room-level intents keyed by `room_name -> intent_name -> payloads`; a bot may give the
    /// same order several times in one tick.
    pub rooms: HashMap<String, HashMap<String, Vec<Obj>>>,
    /// Orders for the market and power creeps, keyed by `intent_name -> payloads`.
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
        let mut count = self.typed.len();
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
            && self.typed.is_empty()
            && self.rooms.is_empty()
            && self.global.is_empty()
            && self.notify.is_empty()
    }
}
