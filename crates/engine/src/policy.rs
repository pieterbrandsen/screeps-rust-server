//! Determinism, ordering, PRNG stream, virtual clock, and compatibility policy isolation.
//!
//! Nothing outside `engine::policy` may read wall-clock time (`SystemTime::now()`)
//! or unseeded randomness for game state (enforced by automated grep tests).

use util::rng::Rng;

/// Compatibility mode selecting vanilla private-server vs MMO quirks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Compat {
    /// Vanilla private server (`@screeps/engine` 4.x): 15-hex IDs, private-server quirks.
    #[default]
    Private,
    /// MMO-like semantics: 24-hex ObjectId-shaped IDs and MMO rules where applicable.
    Mmo,
}

impl Compat {
    pub fn id_hex_len(self) -> usize {
        match self {
            Compat::Private => 15,
            Compat::Mmo => 24,
        }
    }
}

/// Deterministic virtual clock advancing strictly with simulation ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VClock {
    /// Base epoch milliseconds (fixed seedable constant, never SystemTime).
    pub epoch_ms: u64,
    /// Simulated milliseconds per game tick.
    pub ms_per_tick: u64,
    /// Current game time (tick counter).
    pub game_time: u64,
}

impl VClock {
    pub const DEFAULT_EPOCH_MS: u64 = 1_700_000_000_000;
    pub const DEFAULT_MS_PER_TICK: u64 = 1_000;

    pub const fn new(game_time: u64) -> Self {
        Self {
            epoch_ms: Self::DEFAULT_EPOCH_MS,
            ms_per_tick: Self::DEFAULT_MS_PER_TICK,
            game_time,
        }
    }

    #[inline]
    pub const fn now_ms(&self) -> u64 {
        self.epoch_ms.saturating_add(self.game_time.saturating_mul(self.ms_per_tick))
    }

    #[inline]
    pub const fn at_tick(&self, tick: u64) -> u64 {
        self.epoch_ms.saturating_add(tick.saturating_mul(self.ms_per_tick))
    }

    #[inline]
    pub fn advance(&mut self) {
        self.game_time += 1;
    }
}

/// Explicit game-ordering policy (`ORD-POLICY`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum OrderPolicy {
    /// Canonical deterministic ordering (sorted by userId / roomName / seq).
    #[default]
    Deterministic,
    /// Recorded replay ordering override (for golden differential replays).
    Override {
        users: Vec<String>,
        room_objects: Vec<(String, Vec<String>)>,
    },
}

/// Centralized simulation policy stored on `World`.
#[derive(Clone, Debug)]
pub struct Policy {
    pub compat: Compat,
    pub seed: u64,
    pub vclock: VClock,
    pub order: OrderPolicy,
    pub wide_coords: bool,
    pub disabled_cronjobs: Vec<String>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            compat: Compat::Private,
            seed: 1,
            vclock: VClock::new(1),
            order: OrderPolicy::Deterministic,
            wide_coords: false,
            disabled_cronjobs: Vec::new(),
        }
    }
}

impl Policy {
    pub fn new(seed: u64, compat: Compat) -> Self {
        Self {
            compat,
            seed,
            ..Default::default()
        }
    }

    /// Derives a deterministic RNG stream scoped to `(phase, room_or_unit, tick)`.
    pub fn rng_for(&self, scope: &str, tick: u64, unit_key: u64) -> Rng {
        Rng::derive_keyed(self.seed, scope, tick, unit_key)
    }

    /// Derives a deterministic RNG stream scoped to a room name at the current tick.
    pub fn room_rng(&self, room_name: &str) -> Rng {
        let h = util::hash::fx_hash_str(room_name);
        Rng::derive_keyed(self.seed, "room", self.vclock.game_time, h)
    }

    /// Derives a deterministic RNG stream for a named cron job at `tick`.
    pub fn cron_rng(&self, cron_name: &str, tick: u64) -> Rng {
        Rng::derive_keyed(self.seed, cron_name, tick, 0xC20B_5EED)
    }

    /// Returns whether a cron job is enabled under this policy.
    pub fn cron_enabled(&self, name: &str) -> bool {
        !self.disabled_cronjobs.iter().any(|d| d == name)
    }

    /// Orders user IDs according to `ORD-POLICY`.
    pub fn order_users(&self, users: &mut [String]) {
        match &self.order {
            OrderPolicy::Deterministic => users.sort(),
            OrderPolicy::Override { users: order, .. } => {
                users.sort_by_key(|u| order.iter().position(|x| x == u).unwrap_or(usize::MAX));
            }
        }
    }

    /// Orders room names deterministically.
    pub fn order_rooms(&self, rooms: &mut [String]) {
        rooms.sort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_rng_and_vclock_are_deterministic() {
        let p1 = Policy::new(99, Compat::Private);
        let p2 = Policy::new(99, Compat::Private);
        assert_eq!(p1.vclock.now_ms(), p2.vclock.now_ms());
        assert_eq!(
            p1.room_rng("W7N3").next_u64(),
            p2.room_rng("W7N3").next_u64()
        );
        assert_ne!(
            p1.room_rng("W7N3").next_u64(),
            p1.room_rng("W7N4").next_u64()
        );
        assert_eq!(Compat::Private.id_hex_len(), 15);
        assert_eq!(Compat::Mmo.id_hex_len(), 24);
    }
}
