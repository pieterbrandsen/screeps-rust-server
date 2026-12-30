//! Built-in `history` (chunked room history with gap fill & gzip) and `devtools` mods.

use crate::{Manifest, Mod};
use engine::hooks::{EngineHooks, HistoryChunk, ProcessorHooks};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use util::deflate;
use util::json::{self, Json};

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

/// Finished room history, gzipped: in files when it has a folder, else in memory.
#[derive(Default)]
pub struct HistoryStore {
    pub config: HistoryConfig,
    dir: Option<PathBuf>,
    /// The first tick, the room, and the history itself when it is not in a file.
    chunks: Mutex<BTreeMap<u64, HashMap<String, Option<Vec<u8>>>>>,
    /// How many finished pieces still wait to be written.
    waiting: AtomicUsize,
}

impl HistoryStore {
    pub fn new(config: HistoryConfig) -> Self {
        Self { config, ..Default::default() }
    }

    /// Keeps the history in `dir`, as `<room>/<first tick>.json.gz`, and finds what is there already.
    pub fn in_dir(config: HistoryConfig, dir: PathBuf) -> Self {
        let mut chunks: BTreeMap<u64, HashMap<String, Option<Vec<u8>>>> = BTreeMap::new();
        for room in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            for file in std::fs::read_dir(room.path()).into_iter().flatten().flatten() {
                let name = file.file_name();
                let base = name.to_str().and_then(|n| n.strip_suffix(".json.gz")).and_then(|n| n.parse().ok());
                if let (Some(base), Some(room)) = (base, room.file_name().to_str()) {
                    chunks.entry(base).or_default().insert(room.to_string(), None);
                }
            }
        }
        Self { config, dir: Some(dir), chunks: Mutex::new(chunks), waiting: AtomicUsize::new(0) }
    }

    fn path(dir: &Path, room: &str, base: u64) -> PathBuf {
        dir.join(room).join(format!("{base}.json.gz"))
    }

    pub fn store_chunk(&self, room: &str, base_tick: u64, json: &str) -> std::io::Result<()> {
        let mut gz = Some(deflate::gzip_compress(json.as_bytes()));
        if let Some(dir) = &self.dir {
            let path = Self::path(dir, room, base_tick);
            let part = path.with_extension("part");
            std::fs::create_dir_all(dir.join(room))?;
            std::fs::write(&part, gz.take().unwrap_or_default())?;
            std::fs::rename(part, path)?;
        }
        self.chunks.lock().unwrap().entry(base_tick).or_default().insert(room.to_string(), gz);
        Ok(())
    }

    /// Stores finished history. What the server wrote of these ticks before a restart comes first.
    fn store(&self, chunk: &HistoryChunk) -> std::io::Result<()> {
        let mut json = chunk.to_json();
        if chunk.first > chunk.base {
            let before = self.get_chunk_json(&chunk.room, chunk.base)?.and_then(|j| json::parse(&j).ok());
            if let (Some(before), Ok(mut all)) = (before, json::parse(&json)) {
                let ticks = |j: &Json| j.get("ticks").and_then(Json::as_obj).map_or_else(Vec::new, <[_]>::to_vec);
                let mut joined = ticks(&before);
                joined.retain(|(tick, _)| tick.parse().is_ok_and(|t: u64| t < chunk.first));
                joined.extend(ticks(&all));
                all.set("ticks", Json::Obj(joined));
                json = all.to_json_string();
            }
        }
        self.store_chunk(&chunk.room, chunk.base, &json)
    }

    pub fn get_chunk_gz(&self, room: &str, base_tick: u64) -> std::io::Result<Option<Vec<u8>>> {
        match self.chunks.lock().unwrap().get(&base_tick).and_then(|rooms| rooms.get(room)) {
            None => return Ok(None),
            Some(Some(gz)) => return Ok(Some(gz.clone())),
            Some(None) => {}
        }
        let Some(dir) = &self.dir else { return Ok(None) };
        std::fs::read(Self::path(dir, room, base_tick)).map(Some)
    }

    pub fn get_chunk_json(&self, room: &str, base_tick: u64) -> std::io::Result<Option<String>> {
        let Some(gz) = self.get_chunk_gz(room, base_tick)? else { return Ok(None) };
        let bad = |e: String| std::io::Error::new(std::io::ErrorKind::InvalidData, e);
        let bytes = deflate::gzip_decompress(&gz).map_err(|e| bad(format!("{e:?}")))?;
        String::from_utf8(bytes).map(Some).map_err(|e| bad(e.to_string()))
    }

    /// Whether finished history still waits to be written.
    pub fn is_writing(&self) -> bool {
        self.waiting.load(Ordering::Acquire) > 0
    }

    fn drop_where(&self, is_dropped: impl Fn(u64) -> bool) {
        let mut chunks = self.chunks.lock().unwrap();
        let bases: Vec<u64> = chunks.keys().copied().filter(|base| is_dropped(*base)).collect();
        for base in bases {
            for room in chunks.remove(&base).into_iter().flatten().map(|(room, _)| room) {
                if let Some(dir) = &self.dir {
                    let _ = std::fs::remove_file(Self::path(dir, &room, base));
                }
            }
        }
    }

    pub fn prune(&self, current_tick: u64) {
        let min_tick = current_tick.saturating_sub(self.config.keep_ticks);
        self.drop_where(|base| base < min_tick);
    }

    /// Forgets everything, for a world that starts anew.
    pub fn clear(&self) {
        self.drop_where(|_| true);
    }

    fn newest(&self) -> u64 {
        self.chunks.lock().unwrap().keys().next_back().copied().unwrap_or(0)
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
                let mut newest = store.newest();
                for chunk in waiting {
                    if chunk.base < newest {
                        // The world went back to an earlier save, and plays these ticks again.
                        store.drop_where(|base| base > chunk.base);
                    }
                    if let Err(e) = store.store(&chunk) {
                        eprintln!("warning: history of {} at {} is lost: {e}", chunk.room, chunk.base);
                    }
                    if chunk.base != newest {
                        newest = chunk.base;
                        store.prune(newest);
                    }
                    store.waiting.fetch_sub(1, Ordering::Release);
                }
            })
            .expect("spawn history thread");
        let store = self.store.clone();
        engine.history_buffered = Some(Arc::new(move |chunk| {
            store.waiting.fetch_add(1, Ordering::Acquire);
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
        hs.store_chunk("W0N0", 40, r#"{"ticks":{}}"#).unwrap();
        hs.store_chunk("W0N0", 200, r#"{"ticks":{"200":{}}}"#).unwrap();
        let gz = hs.get_chunk_gz("W0N0", 40).unwrap().unwrap();
        assert_eq!(deflate::gzip_decompress(&gz).unwrap(), br#"{"ticks":{}}"#);
        hs.prune(250);
        assert!(hs.get_chunk_gz("W0N0", 40).unwrap().is_none());
        assert!(hs.get_chunk_gz("W0N0", 200).unwrap().is_some());
    }

    #[test]
    fn finished_history_is_written_and_old_history_goes() {
        let store = Arc::new(HistoryStore::new(HistoryConfig { chunk_size: 20, keep_ticks: 100 }));
        let mut hooks = EngineHooks::default();
        HistoryMod { store: store.clone() }.register(&mut hooks, &mut ProcessorHooks::default());
        let finish = |base| {
            let chunk = HistoryChunk {
                room: "W0N0".into(),
                base,
                timestamp_ms: 7,
                first: base,
                start: Vec::new(),
                ticks: vec![(base + 1, vec![("c1".into(), None)])],
            };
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
        wait_for(&|| store.get_chunk_json("W0N0", 40).unwrap().is_some());
        let json = store.get_chunk_json("W0N0", 40).unwrap().unwrap();
        assert_eq!(json, r#"{"timestamp":7,"room":"W0N0","base":40,"ticks":{"40":{},"41":{}}}"#);
        finish(200);
        wait_for(&|| store.get_chunk_json("W0N0", 40).unwrap().is_none());
        assert!(store.get_chunk_json("W0N0", 200).unwrap().is_some());
    }

    #[test]
    fn history_in_a_folder_outlives_the_server_and_grows_together() {
        let dir = std::env::temp_dir().join(format!("krebs-history-{}", std::process::id()));
        let config = HistoryConfig { chunk_size: 20, keep_ticks: 100 };
        let open = || HistoryStore::in_dir(config.clone(), dir.clone());
        let part = |first, ticks: &[u64]| HistoryChunk {
            room: "W0N0".into(),
            base: 40,
            timestamp_ms: 7,
            first,
            start: Vec::new(),
            ticks: ticks.iter().map(|t| (*t, Vec::new())).collect(),
        };
        open().store(&part(40, &[41, 49, 50])).unwrap();
        // Saved at tick 49, killed after 50, and started again from the save.
        open().store(&part(49, &[52])).unwrap();
        let store = open();
        let json = store.get_chunk_json("W0N0", 40).unwrap().unwrap();
        assert_eq!(json, r#"{"timestamp":7,"room":"W0N0","base":40,"ticks":{"40":{},"41":{},"49":{},"52":{}}}"#);
        std::fs::write(HistoryStore::path(&dir, "W0N0", 40), "broken").unwrap();
        assert!(store.get_chunk_json("W0N0", 40).is_err());
        store.clear();
        assert!(!HistoryStore::path(&dir, "W0N0", 40).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
