//! Built-in `history` (chunked room history with gap fill & gzip) and `devtools` mods.

use crate::{Manifest, Mod};
use engine::hooks::{EngineHooks, HistoryChunk, ProcessorHooks};
use std::collections::HashMap;
use std::sync::mpsc::sync_channel;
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

/// How many finished pieces of history may wait to be written.
const QUEUED_CHUNKS: usize = 1024;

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
        // Writing and compressing takes longer than many a tick. The queue is short, so a game that
        // runs faster than that waits instead of filling the memory.
        let (chunks, waiting) = sync_channel::<HistoryChunk>(QUEUED_CHUNKS);
        let store = self.store.clone();
        std::thread::Builder::new()
            .name("history".into())
            .spawn(move || {
                let mut newest = 0;
                for chunk in waiting {
                    store.store_chunk(&chunk.room, chunk.base, &chunk.to_json());
                    if chunk.base > newest {
                        newest = chunk.base;
                        store.prune(newest);
                    }
                }
            })
            .expect("spawn history thread");
        engine.history_buffered = Some(Arc::new(move |chunk| {
            let _ = chunks.send(chunk);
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
    fn finished_history_is_written_and_old_history_goes() {
        let store = Arc::new(HistoryStore::new(HistoryConfig { chunk_size: 20, keep_ticks: 100 }));
        let mut hooks = EngineHooks::default();
        HistoryMod { store: store.clone() }.register(&mut hooks, &mut ProcessorHooks::default());
        let finish = |base| {
            let chunk = HistoryChunk { room: "W0N0".into(), base, timestamp_ms: 7, ticks: vec![(base, vec![("c1".into(), None)])] };
            hooks.history_buffered.as_ref().unwrap()(chunk);
        };
        let wait_for = |done: &dyn Fn() -> bool| {
            let start = std::time::Instant::now();
            while !done() {
                assert!(start.elapsed().as_secs() < 10, "the history thread did not get to it");
                std::thread::yield_now();
            }
        };
        finish(40);
        wait_for(&|| store.get_chunk_json("W0N0", 40).is_some());
        let json = store.get_chunk_json("W0N0", 40).unwrap();
        assert_eq!(json, r#"{"timestamp":7,"room":"W0N0","base":40,"ticks":{"40":{"c1":null}}}"#);
        finish(200);
        wait_for(&|| store.get_chunk_json("W0N0", 40).is_none());
        assert!(store.get_chunk_json("W0N0", 200).is_some());
    }
}
