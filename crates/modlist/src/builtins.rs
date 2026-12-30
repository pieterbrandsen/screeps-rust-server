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
}

impl HistoryStore {
    pub fn new(config: HistoryConfig) -> Self {
        Self {
            config,
            chunks: Mutex::new(HashMap::new()),
        }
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

    fn register(&self, engine: &mut EngineHooks, _processor: &mut ProcessorHooks) {
        let store = self.store.clone();
        engine.history_buffered = Some(Arc::new(move |_world, room, base, json| {
            store.store_chunk(room, base, json);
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
}
