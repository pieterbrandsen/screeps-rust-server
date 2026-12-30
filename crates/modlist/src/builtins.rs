//! Built-in `history` (chunked room history with gap fill & gzip) and `devtools` mods.

use crate::{Manifest, Mod};
use engine::hooks::{EngineHooks, ProcessorHooks};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use util::deflate;

#[derive(Clone, Debug)]
pub struct HistoryConfig {
    pub chunk_size: u64,
    pub keep_ticks: u64,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            chunk_size: 20,
            keep_ticks: 100_000,
        }
    }
}

/// Chunked gzipped room history store with explicit gap-fill tracking.
#[derive(Default)]
pub struct HistoryStore {
    pub config: HistoryConfig,
    /// `(room_name, base_tick)` -> gzipped chunk JSON bytes.
    chunks: Mutex<HashMap<(String, u64), Vec<u8>>>,
    /// Real resource amounts recorded by `processor.actionlog_amounts`.
    amounts: Mutex<Vec<(String, String, String, f64)>>,
}

impl HistoryStore {
    pub fn new(config: HistoryConfig) -> Self {
        Self {
            config,
            chunks: Mutex::new(HashMap::new()),
            amounts: Mutex::new(Vec::new()),
        }
    }

    pub fn record_amount(&self, room: &str, obj_id: &str, action: &str, amount: f64) {
        self.amounts
            .lock()
            .unwrap()
            .push((room.to_string(), obj_id.to_string(), action.to_string(), amount));
    }

    pub fn take_amounts(&self) -> Vec<(String, String, String, f64)> {
        std::mem::take(&mut *self.amounts.lock().unwrap())
    }

    pub fn store_chunk(&self, room: &str, base_tick: u64, json: &str) {
        let gz = deflate::gzip_compress(json.as_bytes());
        self.chunks
            .lock()
            .unwrap()
            .insert((room.to_string(), base_tick), gz);
    }

    pub fn get_chunk_gz(&self, room: &str, base_tick: u64) -> Option<Vec<u8>> {
        self.chunks
            .lock()
            .unwrap()
            .get(&(room.to_string(), base_tick))
            .cloned()
    }

    pub fn get_chunk_json(&self, room: &str, base_tick: u64) -> Option<String> {
        let gz = self.get_chunk_gz(room, base_tick)?;
        let bytes = deflate::gzip_decompress(&gz).ok()?;
        String::from_utf8(bytes).ok()
    }

    pub fn prune(&self, current_tick: u64) {
        let min_tick = current_tick.saturating_sub(self.config.keep_ticks);
        self.chunks
            .lock()
            .unwrap()
            .retain(|(_, base), _| *base >= min_tick);
    }
}

pub struct HistoryMod {
    pub store: Arc<HistoryStore>,
}

impl Mod for HistoryMod {
    fn manifest(&self) -> Manifest {
        Manifest {
            name: "history",
            version: "1.0.0",
            dependencies: &[],
        }
    }

    fn register(&self, engine: &mut EngineHooks, processor: &mut ProcessorHooks) {
        let store = self.store.clone();
        engine.history_buffered = Some(Arc::new(move |_world, room, base, json| {
            store.store_chunk(room, base, json);
        }));
        let store_amt = self.store.clone();
        processor.actionlog_amounts = Some(Arc::new(move |room, obj_id, action, amount| {
            store_amt.record_amount(room, obj_id, action, amount);
        }));
    }
}

pub struct DevtoolsMod;

impl Mod for DevtoolsMod {
    fn manifest(&self) -> Manifest {
        Manifest {
            name: "devtools",
            version: "1.0.0",
            dependencies: &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_stores_gz_chunks_and_prunes() {
        let hs = HistoryStore::new(HistoryConfig {
            chunk_size: 20,
            keep_ticks: 100,
        });
        hs.store_chunk("W0N0", 40, r#"{"ticks":{}}"#);
        hs.store_chunk("W0N0", 200, r#"{"ticks":{"200":{}}}"#);
        let gz = hs.get_chunk_gz("W0N0", 40).unwrap();
        assert_eq!(deflate::gzip_decompress(&gz).unwrap(), br#"{"ticks":{}}"#);
        hs.prune(250);
        assert!(hs.get_chunk_gz("W0N0", 40).is_none());
        assert!(hs.get_chunk_gz("W0N0", 200).is_some());
    }

    #[test]
    fn history_mod_registers_buffered_and_amounts_hooks() {
        let store = Arc::new(HistoryStore::new(HistoryConfig::default()));
        let hmod = HistoryMod {
            store: store.clone(),
        };
        let mut eh = EngineHooks::default();
        let mut ph = ProcessorHooks::default();
        hmod.register(&mut eh, &mut ph);
        assert!(eh.history_buffered.is_some());
        assert!(ph.actionlog_amounts.is_some());
        (ph.actionlog_amounts.unwrap())("W0N0", "c1", "withdraw", 50.0);
        assert_eq!(
            store.take_amounts(),
            vec![("W0N0".into(), "c1".into(), "withdraw".into(), 50.0)]
        );
    }
}
