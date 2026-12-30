//! A source's energy, capacity and refill timer: the one rule both the vanilla and the hot path run
//! (official engine, `processor/intents/sources/tick.js`).

use crate::constants::{
    ENERGY_REGEN_TIME, SOURCE_ENERGY_CAPACITY, SOURCE_ENERGY_KEEPER_CAPACITY, SOURCE_ENERGY_NEUTRAL_CAPACITY,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SourceState {
    pub energy: f64,
    pub capacity: f64,
    /// `nextRegenerationTime`; `None` while the source is full.
    pub timer: Option<u64>,
}

/// What a source holds in a room: `held` is whether its controller is owned or reserved, `None` in a
/// room without a controller.
pub fn room_capacity(held: Option<bool>) -> f64 {
    match held {
        None => SOURCE_ENERGY_KEEPER_CAPACITY.get(),
        Some(true) => SOURCE_ENERGY_CAPACITY.get(),
        Some(false) => SOURCE_ENERGY_NEUTRAL_CAPACITY.get(),
    }
}

impl SourceState {
    /// The source after this tick's harvests. The timer starts when energy is missing, and the refill
    /// comes on the tick before the time it shows.
    pub fn tick(mut self, room_capacity: f64, game_time: u64) -> Self {
        if self.energy < self.capacity {
            let due = self.timer.unwrap_or(game_time + ENERGY_REGEN_TIME.get());
            self.timer = Some(due);
            if game_time + 1 >= due {
                self.timer = None;
                self.energy = self.capacity;
            }
        }
        if self.capacity != room_capacity {
            self.capacity = room_capacity;
            if room_capacity == SOURCE_ENERGY_NEUTRAL_CAPACITY.get() {
                self.energy = self.energy.min(room_capacity);
            }
        }
        self
    }
}
