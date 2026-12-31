//! Embedded V8 runtime host (`Strict` & `FastJs`), gated by `--features v8-runtime`.
//!
//! Architecture invariants enforced here:
//! - `init_v8()` sets `TZ=UTC` and initializes V8 on main before ANY worker thread spawns.
//! - Uses the official bundled Screeps Game API (`crates/runtime/js/api_bundle.js`).
//! - Wires `PathFinder.search` directly to our Rust `pathfinder::PathFinder`.
//! - Watchdog / heap / metering config live in `V8RuntimeConfig`.

#[derive(Clone, Debug)]
pub struct V8RuntimeConfig {
    pub watchdog_poll_us: u64,
    pub semi_space_mb: usize,
    pub heap_growing_percent: usize,
    pub max_out_message_bytes: usize,
    pub max_console_bytes: usize,
    /// Drawings beyond this are left out; unlike too many orders they cost the bot nothing.
    pub max_drawing_bytes: usize,
}

impl Default for V8RuntimeConfig {
    fn default() -> Self {
        Self {
            watchdog_poll_us: 500,
            semi_space_mb: 8,
            heap_growing_percent: 100,
            max_out_message_bytes: 8 * 1024 * 1024,
            max_console_bytes: 1024 * 1024,
            max_drawing_bytes: 16 * 1024 * 1024,
        }
    }
}

/// One tick of a bot as it comes out of V8.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawRun {
    /// What `__krebs_run_tick` returned, empty when the run did not get that far.
    pub result: String,
    /// `Memory`, only when it changed.
    pub memory: Option<util::jsstr::JsStr>,
    /// What the bot drew, each with its place, of the places that were asked for.
    pub drawings: Vec<(String, String)>,
    pub error: Option<String>,
    pub terminated: bool,
    pub out_of_memory: bool,
    pub ns_billed: u64,
}

#[derive(Clone, Debug, Default)]
pub struct V8TickStats {
    pub ns_parse: f64,
    pub ns_setup: f64,
    pub ns_loop: f64,
    /// The time the player pays for.
    pub ns_billed: f64,
    pub ns_mem: f64,
    pub ns_build_input: f64,
    pub ns_extract: f64,
    pub intents_cpu: f64,
    pub inter_shard_memory: Option<String>,
    pub error: Option<String>,
    pub log_count: usize,
    pub first_log: Option<String>,
    /// Console lines of this tick, each with whether the client must escape its HTML.
    pub logs: Vec<(String, bool)>,
    /// What the player's console commands came to.
    pub results: Vec<String>,
    /// The bot asked for a fresh start with `Game.cpu.halt()`.
    pub halted: bool,
    /// `Memory` as text, only when it changed this tick.
    pub memory: Option<util::jsstr::JsStr>,
    /// Memory segments that changed this tick.
    pub segments: Vec<(u8, util::jsstr::JsStr)>,
    /// The run was stopped from outside: it took too long or used too much memory.
    pub terminated: bool,
    /// The bot reached its memory limit, so the runner must not be used again.
    pub out_of_memory: bool,
}

#[cfg(feature = "v8-runtime")]
mod imp {
    use super::{RawRun, V8TickStats};
    use engine::intents::UserIntents;
    use engine::doc::{DocRef, Obj, Val};
    use engine::runner::CodeModule;
    use engine::world::{RoomStatus, RoomTerrain, TerrainStore, World};
    use pathfinder::{Goal, LiveMatrix, MapPos, PathFinder, PfTerrain, RoomCbResult, SearchOptions, WorldPos};
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeSet, HashMap};
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use util::json;
    use util::jsstr::JsStr;

    // Thread-local pathfinder workspace & terrain shared by native callback during a tick.
    thread_local! {
        static TL_PF: RefCell<Option<PathFinder>> = const { RefCell::new(None) };
        /// How many searches are under way: a room callback may start another one.
        static TL_PF_DEPTH: Cell<u32> = const { Cell::new(0) };
        /// Set from outside to end the run of this thread's bot.
        static TL_STOP: RefCell<Arc<AtomicBool>> = RefCell::default();
        static TL_LOOP_START: Cell<u64> = const { Cell::new(0) };
        /// The memory this thread's bot was given, in bytes.
        static TL_HEAP_LIMIT: Cell<usize> = const { Cell::new(0) };
        static TL_BUFFER_BYTES: RefCell<Arc<AtomicUsize>> = RefCell::default();
        static TL_TERRAIN: RefCell<Arc<PfTerrain>> = RefCell::new(Arc::new(PfTerrain::new()));
    }

    pub fn flags_with_semi_space(mb: usize) -> String {
        format!("--max-semi-space-size={mb} --no-lazy --wasm-max-mem-pages=4096")
    }

    /// Call this on the main thread before it starts others: only threads that come after it may
    /// touch V8's code pages, on processors that guard those.
    pub fn init_v8(platform_threads: u32) {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            std::env::set_var("TZ", "UTC");
            // Apply GC flags matching V8RuntimeConfig defaults before V8::initialize().
            let flags = std::env::var("KREBS_V8_FLAGS")
                .unwrap_or_else(|_| flags_with_semi_space(16));
            v8::V8::set_flags_from_string(&flags);
            // V8 13.0 leaves the stop check out of an endless loop that has a short loop inside it,
            // so such a bot could never be stopped.
            v8::V8::set_flags_from_string("--no-turboshaft-loop-unrolling");
            let platform = v8::new_default_platform(platform_threads, false).make_shared();
            v8::V8::initialize_platform(platform);
            v8::V8::initialize();
        });
    }

    /// `Game.cpu.getHeapStatistics()`, with every number `isolated-vm` gives on the official server. V8's own limit has
    /// room on top of what the bot was given, and like there that is left out. The memory of WebAssembly is not in any of
    /// them, there neither: V8's `external_memory` has it, and a .NET bot that counts it thinks its heap is full.
    fn cb_heap_statistics(scope: &mut v8::HandleScope, _args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
        let mut heap = v8::HeapStatistics::default();
        scope.get_heap_statistics(&mut heap);
        let given = TL_HEAP_LIMIT.with(Cell::get);
        let extra = heap.heap_size_limit() as f64 - given as f64;
        let numbers = [
            ("total_heap_size", heap.total_heap_size() as f64),
            ("total_heap_size_executable", heap.total_heap_size_executable() as f64),
            ("total_physical_size", heap.total_physical_size() as f64),
            ("total_available_size", heap.total_available_size() as f64 - extra),
            ("used_heap_size", heap.used_heap_size() as f64),
            ("heap_size_limit", given as f64),
            ("malloced_memory", heap.malloced_memory() as f64),
            ("peak_malloced_memory", heap.peak_malloced_memory() as f64),
            ("does_zap_garbage", heap.does_zap_garbage() as f64),
            ("externally_allocated_size", TL_BUFFER_BYTES.with(|b| b.borrow().load(Ordering::Relaxed)) as f64),
        ];
        let result = v8::Object::new(scope);
        for (name, number) in numbers {
            let key = v8::String::new(scope, name).unwrap();
            let value = v8::Number::new(scope, number);
            result.create_data_property(scope, key.into(), value.into());
        }
        rv.set(result.into());
    }

    fn cb_cpu_ns(
        scope: &mut v8::HandleScope,
        _args: v8::FunctionCallbackArguments,
        mut rv: v8::ReturnValue,
    ) {
        let ns = util::sys::thread_cpu_time_ns() as f64;
        rv.set(v8::Number::new(scope, ns).into());
    }

    /// The bot's own part of the tick begins; what it is billed for counts from here.
    fn cb_loop_started(_: &mut v8::HandleScope, _: v8::FunctionCallbackArguments, _: v8::ReturnValue) {
        TL_LOOP_START.with(|t| t.set(util::sys::thread_cpu_time_ns()));
    }

    /// Native code has to look for a stop order itself; V8 only does so between its own steps.
    fn stop_asked() -> bool {
        TL_STOP.with(|s| s.borrow().load(Ordering::Relaxed))
    }

    fn cb_b64_decode(
        scope: &mut v8::HandleScope,
        args: v8::FunctionCallbackArguments,
        mut rv: v8::ReturnValue,
    ) {
        let text = args.get(0).to_rust_string_lossy(scope);
        let bytes = util::base64::decode(&text).unwrap_or_default();
        // Without a place to put them, only how many there are: the bot makes that place itself,
        // so it counts towards its limit.
        let Ok(target) = v8::Local::<v8::Uint8Array>::try_from(args.get(1)) else {
            rv.set(v8::Number::new(scope, bytes.len() as f64).into());
            return;
        };
        let start = target.byte_offset();
        if let Some(store) = target.buffer(scope).map(|b| b.get_backing_store()) {
            for (cell, byte) in store.iter().skip(start).take(target.byte_length()).zip(&bytes) {
                cell.set(*byte);
            }
        }
    }

    fn cb_eval_code(
        scope: &mut v8::HandleScope,
        args: v8::FunctionCallbackArguments,
        mut rv: v8::ReturnValue,
    ) {
        let code_str = args.get(0).to_rust_string_lossy(scope);
        let name_str = if args.length() >= 2 {
            args.get(1).to_rust_string_lossy(scope)
        } else {
            "main".to_string()
        };
        let Some(code_v8) = v8::String::new(scope, &code_str) else {
            return;
        };
        let name_v8 = v8::String::new(scope, &name_str).unwrap();
        let origin = v8::ScriptOrigin::new(
            scope,
            name_v8.into(),
            0,
            0,
            false,
            0,
            None,
            false,
            false,
            false,
            None,
        );
        // An error of the script goes on to whoever called, so the player gets to see it.
        let script = v8::Script::compile(scope, code_v8, Some(&origin));
        if let Some(value) = script.and_then(|s| s.run(scope)) {
            rv.set(value);
        }
    }

    fn cb_pf_search(
        scope: &mut v8::HandleScope,
        args: v8::FunctionCallbackArguments,
        mut rv: v8::ReturnValue,
    ) {
        let ox = args.get(0).uint32_value(scope).unwrap_or(0);
        let oy = args.get(1).uint32_value(scope).unwrap_or(0);
        let origin = WorldPos::new(ox, oy);
        // The path finder counts rooms in one byte; past that a search would never end.
        let on_map = |p: WorldPos| p.xx < 256 * 50 && p.yy < 256 * 50;
        if !on_map(origin) || TL_PF_DEPTH.with(Cell::get) >= 8 {
            rv.set(v8::Integer::new(scope, -1).into());
            return;
        }

        let mut goals = Vec::new();
        if let Ok(arr) = v8::Local::<v8::Array>::try_from(args.get(2)) {
            let k_range = v8::String::new(scope, "range").unwrap();
            let k_pos = v8::String::new(scope, "pos").unwrap();
            let k_xx = v8::String::new(scope, "xx").unwrap();
            let k_yy = v8::String::new(scope, "yy").unwrap();
            for i in 0..arr.length() {
                if stop_asked() {
                    return;
                }
                if let Some(gv) = arr.get_index(scope, i) {
                    if let Ok(gobj) = v8::Local::<v8::Object>::try_from(gv) {
                        let range = gobj
                            .get(scope, k_range.into())
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        if let Some(pv) = gobj.get(scope, k_pos.into()) {
                            if let Ok(pobj) = v8::Local::<v8::Object>::try_from(pv) {
                                let xx = pobj
                                    .get(scope, k_xx.into())
                                    .and_then(|v| v.uint32_value(scope))
                                    .unwrap_or(0);
                                let yy = pobj
                                    .get(scope, k_yy.into())
                                    .and_then(|v| v.uint32_value(scope))
                                    .unwrap_or(0);
                                let pos = WorldPos::new(xx, yy);
                                if on_map(pos) {
                                    goals.push(Goal { pos, range });
                                }
                            }
                        }
                    }
                }
            }
        }

        let js_cb: Option<v8::Local<v8::Function>> = v8::Local::<v8::Function>::try_from(args.get(3)).ok();
        let plain_cost = args.get(4).uint32_value(scope).unwrap_or(1);
        let swamp_cost = args.get(5).uint32_value(scope).unwrap_or(5);
        let max_rooms = args.get(6).uint32_value(scope).unwrap_or(16).clamp(1, 64) as u8;
        let max_ops = args.get(7).uint32_value(scope).unwrap_or(2000);
        let max_cost = args.get(8).uint32_value(scope).unwrap_or(u32::MAX);
        let flee = args.get(9).boolean_value(scope);
        let heuristic_weight = args.get(10).number_value(scope).unwrap_or(1.2);

        let opts = SearchOptions {
            plain_cost,
            swamp_cost,
            heuristic_weight,
            max_ops,
            max_cost,
            max_rooms,
            flee,
        };

        let terrain = TL_TERRAIN.with(|t| t.borrow().clone());
        // Taken out for the search, because a room callback may start a search of its own. A panic
        // must not cross into V8, which would end the whole server.
        TL_PF_DEPTH.with(|d| d.set(d.get() + 1));
        let search_res = catch_unwind(AssertUnwindSafe(|| {
            let mut pf = TL_PF.with(|cell| cell.borrow_mut().take()).unwrap_or_else(PathFinder::new);
            let found = if let Some(func) = js_cb {
                let recv = v8::undefined(scope).into();
                let mut rust_cb = |mp: MapPos| -> Result<RoomCbResult, String> {
                    let a0 = v8::Integer::new(scope, mp.xx as i32).into();
                    let a1 = v8::Integer::new(scope, mp.yy as i32).into();
                    let Some(ret) = func.call(scope, recv, &[a0, a1]) else {
                        return Err("roomCallback threw".to_string());
                    };
                    if ret.is_boolean() && !ret.boolean_value(scope) {
                        return Ok(RoomCbResult::Blocked);
                    }
                    if let Ok(u8a) = v8::Local::<v8::Uint8Array>::try_from(ret) {
                        if u8a.byte_length() == 2500 {
                            let store = u8a.buffer(scope).map(|buffer| buffer.get_backing_store());
                            if let Some((start, store)) = store.and_then(|s| Some((s.data()?, s))) {
                                // SAFETY: V8 keeps the view within its buffer, the reference keeps the buffer
                                // alive, and a bot has no other thread.
                                let live = unsafe {
                                    let tiles = start.as_ptr().cast::<u8>().add(u8a.byte_offset());
                                    LiveMatrix::new(tiles, Box::new(store))
                                };
                                return Ok(RoomCbResult::LiveMatrix(live));
                            }
                        }
                    }
                    Ok(RoomCbResult::Default)
                };
                pf.search(&terrain, origin, &goals, opts, Some(&mut rust_cb), stop_asked)
            } else {
                let mut none_cb: Option<&mut fn(MapPos) -> Result<RoomCbResult, String>> = None;
                pf.search(&terrain, origin, &goals, opts, none_cb.take(), stop_asked)
            };
            TL_PF.with(|cell| *cell.borrow_mut() = Some(pf));
            found
        }));
        TL_PF_DEPTH.with(|d| d.set(d.get() - 1));

        match search_res {
            Ok(Ok(res)) => {
                if res.ops == 0 && !res.incomplete && res.path.is_empty() {
                    rv.set(v8::undefined(scope).into());
                    return;
                }
                if res.incomplete && res.path.is_empty() && res.ops == 0 {
                    rv.set(v8::Integer::new(scope, -1).into());
                    return;
                }
                let out = v8::Object::new(scope);
                let byte_len = res.path.len() * 2 * std::mem::size_of::<i32>();
                let ab = v8::ArrayBuffer::new(scope, byte_len);
                let ta = v8::Int32Array::new(scope, ab, 0, res.path.len() * 2).unwrap();
                {
                    let store = ab.get_backing_store();
                    if let Some(dst) = store.data().map(|p| p.as_ptr() as *mut i32) {
                        for (i, wp) in res.path.iter().enumerate() {
                            unsafe {
                                *dst.add(i * 2) = wp.xx as i32;
                                *dst.add(i * 2 + 1) = wp.yy as i32;
                            }
                        }
                    }
                }
                let k_path = v8::String::new(scope, "path").unwrap();
                let k_ops = v8::String::new(scope, "ops").unwrap();
                let k_cost = v8::String::new(scope, "cost").unwrap();
                let k_inc = v8::String::new(scope, "incomplete").unwrap();
                let v_ops = v8::Integer::new_from_unsigned(scope, res.ops);
                let v_cost = v8::Integer::new_from_unsigned(scope, res.cost);
                let v_inc = v8::Boolean::new(scope, res.incomplete);
                out.set(scope, k_path.into(), ta.into());
                out.set(scope, k_ops.into(), v_ops.into());
                out.set(scope, k_cost.into(), v_cost.into());
                out.set(scope, k_inc.into(), v_inc.into());
                rv.set(out.into());
            }
            _ => {
                rv.set(v8::Integer::new(scope, -1).into());
            }
        }
    }

    /// What every bot is told about the world once, when it starts.
    pub struct WorldFacts {
        pub accessible_json: String,
        pub terrain_json: String,
        pf_terrain: Arc<PfTerrain>,
        source: Arc<TerrainStore>,
    }

    impl WorldFacts {
        pub fn of(world: &World) -> Self {
            let mut terrain_json = String::from("{");
            let mut names: Vec<&String> = world.terrain.iter().map(|(k, _)| k).collect();
            names.sort();
            for (i, name) in names.into_iter().enumerate() {
                if i > 0 {
                    terrain_json.push(',');
                }
                json::write_json_string(&mut terrain_json, name);
                terrain_json.push(':');
                let digits = world.terrain.get(name).unwrap().to_digits_string();
                json::write_json_string(&mut terrain_json, &digits);
            }
            terrain_json.push('}');
            Self {
                accessible_json: json_string_array(&world.meta.names),
                terrain_json,
                pf_terrain: Arc::new(world.terrain.to_pf_terrain()),
                source: world.terrain.clone(),
            }
        }

        /// The same facts on the other side of a pipe.
        pub fn from_json(accessible_json: String, terrain_json: String) -> Option<Self> {
            let mut store = TerrainStore::new();
            for (room, digits) in json::parse(&terrain_json).ok()?.as_obj()? {
                let digits = digits.as_str().filter(|d| d.len() == 2500)?.as_bytes();
                store.insert(room.clone(), Arc::new(RoomTerrain::from_row_major_digits(digits)));
            }
            let pf_terrain = Arc::new(store.to_pf_terrain());
            Some(Self { accessible_json, terrain_json, pf_terrain, source: Arc::new(store) })
        }

        /// Whether these facts are about this world, and not one it has replaced.
        pub fn fits(&self, world: &World) -> bool {
            Arc::ptr_eq(&self.source, &world.terrain)
        }
    }

    /// Everything one bot starts with.
    pub struct BotStart<'a> {
        pub code: &'a HashMap<String, CodeModule>,
        pub shard_name: &'a str,
        pub memory: &'a JsStr,
        pub segments: &'a HashMap<u8, JsStr>,
        pub inter_shard_memory: &'a JsStr,
        pub heap_limit_bytes: usize,
    }

    /// Buffers live outside the heap, so they have a limit of their own of the same size. A bot
    /// that asks for more gets the usual `RangeError`.
    struct BufferQuota {
        limit: usize,
        used: Arc<AtomicUsize>,
    }

    const BUFFER_ALIGN: usize = 16;

    impl BufferQuota {
        fn allocator(limit: usize, used: Arc<AtomicUsize>) -> v8::UniqueRef<v8::Allocator> {
            static VTABLE: v8::RustAllocatorVtable<BufferQuota> = v8::RustAllocatorVtable {
                allocate: BufferQuota::allocate,
                allocate_uninitialized: BufferQuota::allocate,
                free: BufferQuota::free,
                reallocate: BufferQuota::reallocate,
                drop: BufferQuota::drop,
            };
            let quota = Box::into_raw(Box::new(BufferQuota { limit, used }));
            // SAFETY: V8 owns the quota from here and gives it back once, to `drop`.
            unsafe { v8::new_rust_allocator(quota, &VTABLE) }
        }

        fn layout(len: usize) -> Option<std::alloc::Layout> {
            std::alloc::Layout::from_size_align(len.max(1), BUFFER_ALIGN).ok()
        }

        unsafe extern "C" fn allocate(&self, len: usize) -> *mut std::ffi::c_void {
            let null = std::ptr::null_mut();
            let Some(layout) = Self::layout(len) else { return null };
            if self.used.fetch_add(len, Ordering::Relaxed).saturating_add(len) > self.limit {
                self.used.fetch_sub(len, Ordering::Relaxed);
                return null;
            }
            let data = std::alloc::alloc_zeroed(layout);
            if data.is_null() {
                self.used.fetch_sub(len, Ordering::Relaxed);
            }
            data.cast()
        }

        unsafe extern "C" fn free(&self, data: *mut std::ffi::c_void, len: usize) {
            if let (false, Some(layout)) = (data.is_null(), Self::layout(len)) {
                std::alloc::dealloc(data.cast(), layout);
                self.used.fetch_sub(len, Ordering::Relaxed);
            }
        }

        unsafe extern "C" fn reallocate(
            &self,
            data: *mut std::ffi::c_void,
            old_len: usize,
            new_len: usize,
        ) -> *mut std::ffi::c_void {
            let moved = self.allocate(new_len);
            if !moved.is_null() && !data.is_null() {
                std::ptr::copy_nonoverlapping(data.cast::<u8>(), moved.cast::<u8>(), old_len.min(new_len));
                self.free(data, old_len);
            }
            moved
        }

        unsafe extern "C" fn drop(quota: *const BufferQuota) {
            std::mem::drop(Box::from_raw(quota as *mut BufferQuota));
        }
    }

    /// Making `Game` is not billed. A bot could slip work of its own into it, so that has a limit.
    const FREE_SETUP_NS: u64 = 100_000_000;

    struct HeapGuard {
        isolate: v8::IsolateHandle,
        hit: AtomicBool,
    }

    /// Without this V8 ends the whole process when one bot fills its heap.
    extern "C" fn on_near_heap_limit(data: *mut std::ffi::c_void, current: usize, _initial: usize) -> usize {
        // SAFETY: `data` is the boxed guard of the runner whose isolate is calling, which owns it.
        let guard = unsafe { &*(data as *const HeapGuard) };
        if guard.hit.swap(true, Ordering::AcqRel) {
            // It went on all the same. Without more room V8 now ends this bot's process.
            return current;
        }
        guard.isolate.terminate_execution();
        // The script stops at its next step; this is room to get there.
        current * 2
    }

    pub struct V8BotRunner {
        isolate: v8::OwnedIsolate,
        context: v8::Global<v8::Context>,
        // Held here because a bot can overwrite the globals of its own context.
        run_fn: v8::Global<v8::Function>,
        memory_fn: v8::Global<v8::Function>,
        drawn_fn: v8::Global<v8::Function>,
        pf_terrain: Arc<PfTerrain>,
        shard_name: String,
        heap_limit_bytes: usize,
        heap_guard: Box<HeapGuard>,
        /// What its buffers take now, outside its heap.
        buffer_bytes: Arc<AtomicUsize>,
        stop_asked: Arc<AtomicBool>,
        /// Whether the last tick counted, so that what it saved is saved.
        accepted: bool,
        market: MarketText,
    }

    /// Ends the current run of a bot, from any thread.
    pub struct StopHandle {
        isolate: v8::IsolateHandle,
        asked: Arc<AtomicBool>,
    }

    impl StopHandle {
        pub fn stop(&self) {
            self.asked.store(true, Ordering::Relaxed);
            self.isolate.terminate_execution();
        }
    }

    impl V8BotRunner {
        pub fn new(api_bundle_js: &str, world: &World, code_modules: &HashMap<String, CodeModule>) -> Result<Self, String> {
            Self::new_with_shard(api_bundle_js, world, code_modules, "shard0")
        }

        pub fn new_with_shard(
            api_bundle_js: &str,
            world: &World,
            code: &HashMap<String, CodeModule>,
            shard_name: &str,
        ) -> Result<Self, String> {
            let start = BotStart {
                code,
                shard_name,
                memory: &JsStr::empty(),
                segments: &HashMap::new(),
                inter_shard_memory: &JsStr::empty(),
                heap_limit_bytes: 512 * 1024 * 1024,
            };
            Self::start(api_bundle_js, &WorldFacts::of(world), &start)
        }

        pub fn start(api_bundle_js: &str, facts: &WorldFacts, bot: &BotStart) -> Result<Self, String> {
            let shard_name = bot.shard_name;
            let buffer_bytes = Arc::new(AtomicUsize::new(0));
            let mut params = v8::CreateParams::default()
                .array_buffer_allocator(BufferQuota::allocator(bot.heap_limit_bytes, buffer_bytes.clone()));
            // Larger initial heap reduces young-gen scavenge storms on 4+ MB bot bundles.
            params = params.heap_limits(32 * 1024 * 1024, bot.heap_limit_bytes.max(64 * 1024 * 1024));
            let mut isolate = v8::Isolate::new(params);
            isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);

            let heap_guard = Box::new(HeapGuard {
                isolate: isolate.thread_safe_handle(),
                hit: AtomicBool::new(false),
            });
            let guard_ptr = &*heap_guard as *const HeapGuard as *mut std::ffi::c_void;
            isolate.add_near_heap_limit_callback(on_near_heap_limit, guard_ptr);

            let pf_terrain = facts.pf_terrain.clone();
            TL_TERRAIN.with(|t| *t.borrow_mut() = pf_terrain.clone());

            let (context, run_fn, memory_fn, drawn_fn) = {
                let hs = &mut v8::HandleScope::new(&mut isolate);
                let global_tmpl = v8::ObjectTemplate::new(hs);
                let k_cpu = v8::String::new(hs, "__krebs_cpu_ns").unwrap();
                global_tmpl.set(k_cpu.into(), v8::FunctionTemplate::new(hs, cb_cpu_ns).into());
                let k_heap = v8::String::new(hs, "__krebs_heap_statistics").unwrap();
                global_tmpl.set(k_heap.into(), v8::FunctionTemplate::new(hs, cb_heap_statistics).into());
                let k_started = v8::String::new(hs, "__krebs_loop_started").unwrap();
                global_tmpl.set(k_started.into(), v8::FunctionTemplate::new(hs, cb_loop_started).into());
                let k_b64 = v8::String::new(hs, "__krebs_b64_decode").unwrap();
                global_tmpl.set(k_b64.into(), v8::FunctionTemplate::new(hs, cb_b64_decode).into());
                let k_eval = v8::String::new(hs, "__krebs_eval_code").unwrap();
                global_tmpl.set(k_eval.into(), v8::FunctionTemplate::new(hs, cb_eval_code).into());
                let k_pf = v8::String::new(hs, "__krebs_pf_search").unwrap();
                global_tmpl.set(k_pf.into(), v8::FunctionTemplate::new(hs, cb_pf_search).into());

                let ctx = v8::Context::new(
                    hs,
                    v8::ContextOptions {
                        global_template: Some(global_tmpl),
                        ..Default::default()
                    },
                );
                let scope = &mut v8::ContextScope::new(hs, ctx);
                let tc = &mut v8::TryCatch::new(scope);

                let src = v8::String::new(tc, api_bundle_js).ok_or("api_bundle string alloc failed")?;
                let name = v8::String::new(tc, "api_bundle.js").unwrap();
                let origin = v8::ScriptOrigin::new(tc, name.into(), 0, 0, false, 0, None, false, false, false, None);
                let script = v8::Script::compile(tc, src, Some(&origin))
                    .ok_or_else(|| tc_err(tc, "compile api_bundle.js"))?;
                script.run(tc).ok_or_else(|| tc_err(tc, "run api_bundle.js"))?;

                // Push world metadata & terrain once.
                let g = ctx.global(tc);
                let k_init_w = v8::String::new(tc, "__krebs_init_world").unwrap();
                let init_w: v8::Local<v8::Function> = g.get(tc, k_init_w.into()).unwrap().try_into().unwrap();
                let a_ws = v8::Integer::new(tc, 255).into();
                let a_acc = v8::String::new(tc, &facts.accessible_json).unwrap().into();
                let a_terr_src = v8::String::new(tc, &facts.terrain_json).unwrap();
                let a_terr = v8::json::parse(tc, a_terr_src).unwrap();
                let a_shard = v8::String::new(tc, shard_name).unwrap().into();
                init_w.call(tc, g.into(), &[a_ws, a_acc, a_terr, a_shard]).ok_or_else(|| tc_err(tc, "init_world"))?;

                // Push user code bundle once.
                let code_obj = v8::Object::new(tc);
                for (name, module) in bot.code {
                    let key = v8::String::new(tc, name).ok_or("module name is too long")?;
                    let (CodeModule::Text(text) | CodeModule::Binary(text)) = module;
                    let text = v8::String::new(tc, text).ok_or("module is too long")?;
                    let value: v8::Local<v8::Value> = if matches!(module, CodeModule::Text(_)) {
                        text.into()
                    } else {
                        let binary = v8::Object::new(tc);
                        let k_binary = v8::String::new(tc, "binary").unwrap();
                        binary.set(tc, k_binary.into(), text.into());
                        binary.into()
                    };
                    code_obj.create_data_property(tc, key.into(), value);
                }
                let k_set_c = v8::String::new(tc, "__krebs_set_code").unwrap();
                let set_c: v8::Local<v8::Function> = g.get(tc, k_set_c.into()).unwrap().try_into().unwrap();
                let a_ts = v8::Number::new(tc, 1.0).into();
                set_c.call(tc, g.into(), &[code_obj.into(), a_ts]).ok_or_else(|| tc_err(tc, "set_code"))?;

                let function = |tc: &mut v8::TryCatch<v8::HandleScope>, name: &str| -> Result<v8::Global<v8::Function>, String> {
                    let key = v8::String::new(tc, name).unwrap();
                    let value = g.get(tc, key.into()).ok_or("api_bundle.js is out of date")?;
                    let f = v8::Local::<v8::Function>::try_from(value)
                        .map_err(|_| format!("api_bundle.js has no {name}, generate it again with tools/bundle-api.js"))?;
                    Ok(v8::Global::new(tc, f))
                };
                let load_fn = function(tc, "__krebs_load_user")?;
                let load_fn = v8::Local::new(tc, load_fn);
                let a_memory = js_string(tc, bot.memory).ok_or("memory is too long")?.into();
                let a_segments = v8::Object::new(tc);
                for (id, text) in bot.segments {
                    let value = js_string(tc, text).ok_or("segment is too long")?;
                    a_segments.set_index(tc, *id as u32, value.into());
                }
                let a_shared = js_string(tc, bot.inter_shard_memory).ok_or("inter-shard memory is too long")?;
                load_fn
                    .call(tc, g.into(), &[a_memory, a_segments.into(), a_shared.into()])
                    .ok_or_else(|| tc_err(tc, "load_user"))?;
                let run_fn = function(tc, "__krebs_run_tick")?;
                let memory_fn = function(tc, "__krebs_changed_memory")?;
                let drawn_fn = function(tc, "__krebs_drawn_in")?;
                for name in ["init_world", "set_code", "load_user", "run_tick", "changed_memory", "drawn_in"] {
                    let key = v8::String::new(tc, &format!("__krebs_{name}")).unwrap();
                    g.delete(tc, key.into());
                }
                (v8::Global::new(tc, ctx), run_fn, memory_fn, drawn_fn)
            };
            unsafe { isolate.exit(); }

            Ok(Self {
                isolate,
                context,
                run_fn,
                memory_fn,
                drawn_fn,
                pf_terrain,
                shard_name: shard_name.to_string(),
                heap_limit_bytes: bot.heap_limit_bytes,
                heap_guard,
                buffer_bytes,
                stop_asked: Arc::default(),
                accepted: true,
                market: MarketText::default(),
            })
        }

        pub fn shard_name(&self) -> &str {
            &self.shard_name
        }

        pub fn set_remote_intershard(&mut self, remotes: &HashMap<String, String>) {
            unsafe { self.isolate.enter(); }
            {
                let hs = &mut v8::HandleScope::new(&mut self.isolate);
                let ctx = v8::Local::new(hs, &self.context);
                let scope = &mut v8::ContextScope::new(hs, ctx);
                let g = ctx.global(scope);
                let obj = v8::Object::new(scope);
                for (shard, val) in remotes {
                    let k = v8::String::new(scope, shard).unwrap();
                    let v = v8::String::new(scope, val).unwrap();
                    obj.set(scope, k.into(), v.into());
                }
                let k_fn = v8::String::new(scope, "__krebs_set_remote_intershard").unwrap();
                if let Some(Ok(func)) = g.get(scope, k_fn.into()).map(v8::Local::<v8::Function>::try_from) {
                    let _ = func.call(scope, g.into(), &[obj.into()]);
                }
            }
            unsafe { self.isolate.exit(); }
        }

        pub fn set_fast_js(&mut self, enabled: bool) {
            unsafe { self.isolate.enter(); }
            {
                let hs = &mut v8::HandleScope::new(&mut self.isolate);
                let ctx = v8::Local::new(hs, &self.context);
                let scope = &mut v8::ContextScope::new(hs, ctx);
                let g = ctx.global(scope);
                let k_vis = v8::String::new(scope, "__krebs_skip_visuals").unwrap();
                let k_fast = v8::String::new(scope, "__krebs_fast_js").unwrap();
                let v = v8::Boolean::new(scope, enabled);
                g.set(scope, k_vis.into(), v.into());
                g.set(scope, k_fast.into(), v.into());
            }
            unsafe { self.isolate.exit(); }
        }

        pub fn run_tick(&mut self, world: &World, user_id: &str) -> (UserIntents, V8TickStats) {
            let t0 = util::sys::thread_cpu_time_ns();
            let data_json = build_runtime_data_json(world, user_id, &self.market.of(world));
            let ns_build_input = (util::sys::thread_cpu_time_ns() - t0) as f64;
            let run = self.run_raw(&data_json, &[]);
            let t0 = util::sys::thread_cpu_time_ns();
            let (intents, mut stats) = read_run(run);
            stats.ns_extract = (util::sys::thread_cpu_time_ns() - t0) as f64;
            (intents, V8TickStats { ns_build_input, ..stats })
        }

        /// Lets another thread stop a run that takes too long.
        pub fn stop_handle(&self) -> StopHandle {
            StopHandle { isolate: self.isolate.thread_safe_handle(), asked: self.stop_asked.clone() }
        }

        /// Runs one tick on the output of `build_runtime_data_json`, and tells what the bot drew in `places`.
        pub fn run_raw(&mut self, data_json: &str, places: &[String]) -> RawRun {
            TL_TERRAIN.with(|t| *t.borrow_mut() = self.pf_terrain.clone());

            let mut run = RawRun::default();
            let accepted = std::mem::replace(&mut self.accepted, false);
            // A stop that came just after the previous run ended must not hit this one.
            self.isolate.cancel_terminate_execution();
            self.stop_asked.store(false, Ordering::Relaxed);
            TL_STOP.with(|s| *s.borrow_mut() = self.stop_asked.clone());
            TL_LOOP_START.with(|t| t.set(0));
            TL_HEAP_LIMIT.with(|t| t.set(self.heap_limit_bytes));
            TL_BUFFER_BYTES.with(|b| *b.borrow_mut() = self.buffer_bytes.clone());
            let run_start = util::sys::thread_cpu_time_ns();
            let mut run_end = None;

            unsafe { self.isolate.enter(); }
            'run: {
                let hs = &mut v8::HandleScope::new(&mut self.isolate);
                let ctx = v8::Local::new(hs, &self.context);
                let scope = &mut v8::ContextScope::new(hs, ctx);
                let tc = &mut v8::TryCatch::new(scope);

                let g = ctx.global(tc);
                let run_fn = v8::Local::new(tc, &self.run_fn);
                let Some(arg) = v8::String::new(tc, data_json) else {
                    run.error = Some("the tick data is too long".into());
                    break 'run;
                };
                let accepted = v8::Boolean::new(tc, accepted);
                let Some(ret) = run_fn.call(tc, g.into(), &[arg.into(), accepted.into()]) else {
                    run.terminated = tc.has_terminated();
                    if !run.terminated {
                        run.error = Some(tc_err(tc, "run_tick"));
                    }
                    break 'run;
                };
                // Promise callbacks are part of the run: they cost time, and may not end either.
                tc.perform_microtask_checkpoint();
                if tc.has_terminated() || tc.is_execution_terminating() || stop_asked() {
                    run.terminated = true;
                    break 'run;
                }
                let limit = super::V8RuntimeConfig::default().max_out_message_bytes;
                let Some(ret) = v8::Local::<v8::String>::try_from(ret).ok().filter(|s| s.length() <= limit) else {
                    run.error = Some("The orders and console output of this tick are too large".into());
                    break 'run;
                };
                let result = ret.to_rust_string_lossy(tc);
                let memory_fn = v8::Local::new(tc, &self.memory_fn);
                let changed = memory_fn.call(tc, g.into(), &[]);
                // The last look: from here on the tick counts.
                if stop_asked() || self.heap_guard.hit.load(Ordering::Acquire) {
                    run.terminated = true;
                    break 'run;
                }
                if let Some(Ok(text)) = changed.map(v8::Local::<v8::String>::try_from) {
                    run.memory = Some(rust_string(tc, text));
                }
                run.result = result;
                self.accepted = true;
                // Whether somebody looks on may not cost the player anything.
                run_end = Some(util::sys::thread_cpu_time_ns());
                let mut left = super::V8RuntimeConfig::default().max_drawing_bytes;
                let drawn_fn = v8::Local::new(tc, &self.drawn_fn);
                for place in places {
                    let Some(name) = v8::String::new(tc, place) else { continue };
                    let Some(text) = drawn_fn.call(tc, g.into(), &[name.into()]) else { break };
                    let Ok(text) = v8::Local::<v8::String>::try_from(text) else { continue };
                    let size = text.utf8_length(tc);
                    if size > left {
                        break;
                    }
                    if size == 0 {
                        continue;
                    }
                    left -= size;
                    run.drawings.push((place.clone(), text.to_rust_string_lossy(tc)));
                }
            }
            unsafe { self.isolate.exit(); }
            // Measured here, because a bot can change every figure that comes out of its own world.
            let now = run_end.unwrap_or_else(util::sys::thread_cpu_time_ns);
            let total = now.saturating_sub(run_start);
            let own_part = match TL_LOOP_START.with(Cell::get) {
                0 => total,
                start => now.saturating_sub(start),
            };
            run.ns_billed = own_part.max(total.saturating_sub(FREE_SETUP_NS));
            if self.heap_guard.hit.load(Ordering::Acquire) {
                run.out_of_memory = true;
                run.terminated = true;
            }
            run
        }
    }

    /// Reads what one tick of a bot came to.
    pub fn read_run(run: RawRun) -> (UserIntents, V8TickStats) {
        let mut stats = V8TickStats {
            memory: run.memory,
            terminated: run.terminated,
            out_of_memory: run.out_of_memory,
            ns_billed: run.ns_billed as f64,
            ..Default::default()
        };
        let mut intents = UserIntents::new();
        if let Ok(parsed) = json::parse(&run.result) {
            stats.ns_parse = parsed.get("nsParse").and_then(|v| v.as_f64()).unwrap_or(0.0);
            stats.ns_setup = parsed.get("nsSetup").and_then(|v| v.as_f64()).unwrap_or(0.0);
            stats.ns_loop = parsed.get("nsLoop").and_then(|v| v.as_f64()).unwrap_or(0.0);
            stats.ns_mem = parsed.get("nsMem").and_then(|v| v.as_f64()).unwrap_or(0.0);
            stats.intents_cpu = parsed.get("intentsCpu").and_then(|v| v.as_f64()).unwrap_or(0.0);
            stats.inter_shard_memory = parsed
                .get("interShardMemory")
                .and_then(|v| v.as_str())
                .map(String::from);
            stats.log_count = parsed.get("logCount").and_then(|v| v.as_f64()).unwrap_or(0.0) as usize;
            stats.first_log = parsed.get("firstLog").and_then(|v| v.as_str()).map(String::from);
            stats.error = parsed.get("error").and_then(|v| v.as_str()).map(String::from);

            for line in parsed.get("logs").and_then(|v| v.as_arr()).into_iter().flatten() {
                let Some([message, escape]) = line.as_arr() else { continue };
                if let Some(message) = message.as_str() {
                    stats.logs.push((message.to_string(), escape.as_bool() != Some(false)));
                }
            }
            let results = parsed.get("results").and_then(|v| v.as_arr()).into_iter().flatten();
            stats.results = results.filter_map(|r| r.as_str().map(String::from)).collect();
            stats.halted = parsed.get("halted").and_then(|v| v.as_bool()) == Some(true);
            for (id, text) in parsed.get("segments").and_then(|v| v.as_obj()).into_iter().flatten() {
                if let (Ok(id @ 0..=99), Some(text)) = (id.parse::<u8>(), text.as_str()) {
                    stats.segments.push((id, JsStr::from_utf8(text)));
                }
            }
            intents = crate::read_intents(&parsed);
        }
        stats.error = run.error.or(stats.error);
        (intents, stats)
    }

    impl Drop for V8BotRunner {
        fn drop(&mut self) {
            unsafe { self.isolate.enter(); }
        }
    }

    fn tc_err(tc: &mut v8::TryCatch<v8::HandleScope>, label: &str) -> String {
        if let Some(st) = tc.stack_trace() {
            return format!("{label}: {}", st.to_rust_string_lossy(tc));
        }
        if let Some(ex) = tc.exception() {
            return format!("{label}: {}", ex.to_rust_string_lossy(tc));
        }
        format!("{label}: unknown JS error")
    }

    fn js_string<'s>(scope: &mut v8::HandleScope<'s, ()>, s: &JsStr) -> Option<v8::Local<'s, v8::String>> {
        match s {
            JsStr::Latin1(b) => v8::String::new_from_one_byte(scope, b, v8::NewStringType::Normal),
            JsStr::Utf16(u) => v8::String::new_from_two_byte(scope, u, v8::NewStringType::Normal),
        }
    }

    fn rust_string(scope: &mut v8::HandleScope, s: v8::Local<v8::String>) -> JsStr {
        if s.contains_only_onebyte() {
            let mut buf = vec![0u8; s.length()];
            s.write_one_byte(scope, &mut buf, 0, v8::WriteOptions::NO_NULL_TERMINATION);
            JsStr::from_latin1(buf)
        } else {
            let mut buf = vec![0u16; s.length()];
            s.write(scope, &mut buf, 0, v8::WriteOptions::NO_NULL_TERMINATION);
            JsStr::from_utf16(buf)
        }
    }

    fn json_string_array(items: &[String]) -> String {
        let mut s = String::from("[");
        for (i, it) in items.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            json::write_json_string(&mut s, it);
        }
        s.push(']');
        s
    }

    /// The objects a bot is given, in the order of the official driver: first what others or nobody owns, room by
    /// room as the player's oldest objects lie, then the player's own over all rooms, oldest first. A bot that
    /// goes through `Game.creeps` or picks the first of equals depends on it. The player's sites are there even
    /// in a room they do not see.
    fn objects_in_order<'a>(world: &'a World, user_id: &str, visible: &BTreeSet<&'a str>) -> Vec<&'a DocRef> {
        let own = world.objects_of(user_id);
        let mut rooms: Vec<&str> = Vec::new();
        let mut listed = BTreeSet::new();
        for (room, doc) in &own {
            if doc.get("type").and_then(Val::as_str) == Some("constructionSite") {
                continue;
            }
            let observed = doc.get("observeRoom").and_then(Val::as_str);
            for name in [Some(*room), observed].into_iter().flatten() {
                if let Some(name) = visible.get(name) {
                    if listed.insert(*name) {
                        rooms.push(name);
                    }
                }
            }
        }
        let others = rooms.into_iter().filter_map(|name| world.rooms.get(name)).flat_map(|room| &room.objects);
        let others = others.filter(|d| d.get("user").and_then(Val::as_str) != Some(user_id));
        others.chain(own.into_iter().map(|(_, d)| d)).filter(|d| d.id().is_some()).collect()
    }

    /// The other players whose names the game shows on the objects in these rooms.
    fn others_in_sight<'a>(world: &'a World, user_id: &str, rooms: &BTreeSet<&str>) -> BTreeSet<&'a str> {
        let mut ids = BTreeSet::new();
        for room in rooms {
            let objects = world.rooms.get(*room).map_or(&[][..], |r| &r.objects);
            for d in objects {
                ids.extend(d.get("user").and_then(Val::as_str));
                for key in ["reservation", "sign", "structure", "creep"] {
                    let inner = d.get(key).and_then(Val::as_obj);
                    ids.extend(inner.and_then(|o| o.get("user")).and_then(Val::as_str));
                }
            }
        }
        ids.remove(user_id);
        ids
    }

    /// What every bot sees of the market: the orders for sale and the history. It is most of what
    /// a small bot is given and rarely changes, so the text is the same one until it does.
    #[derive(Default)]
    pub struct MarketText {
        orders: Vec<DocRef>,
        stats: HashMap<String, Vec<Obj>>,
        text: Option<Arc<str>>,
    }

    impl MarketText {
        pub fn of(&mut self, world: &World) -> Arc<str> {
            let market = &world.market;
            let is_same_order = |(a, b): (&DocRef, &DocRef)| Arc::ptr_eq(a, b) || a.obj == b.obj;
            let is_same = self.orders.len() == market.orders.len()
                && self.orders.iter().zip(&market.orders).all(is_same_order)
                && self.stats == market.stats;
            if let Some(text) = self.text.as_ref().filter(|_| is_same) {
                return text.clone();
            }
            let text = market_json(world);
            self.orders.clone_from(&market.orders);
            self.stats.clone_from(&market.stats);
            // An order that is not for sale leaves the text as it was.
            match &self.text {
                Some(old) if **old == *text => old.clone(),
                _ => self.text.insert(text.into()).clone(),
            }
        }
    }

    fn market_json(world: &World) -> String {
        let mut out = String::from(r#""orders":{"#);
        let mut by_resource: std::collections::BTreeMap<&str, Vec<String>> = Default::default();
        by_resource.insert("all", Vec::new());
        for order in world.market.orders.iter().filter(|o| o.get("active").and_then(Val::as_bool) == Some(true)) {
            let mut shown = order.obj.clone();
            let Some(id) = shown.remove("_id") else { continue };
            shown.set(engine::atom!("id"), id.clone());
            let entry = format!("{}:{}", id.to_json_string(), shown.to_json_string());
            let resource = order.get("resourceType").and_then(Val::as_str).unwrap_or("");
            by_resource.entry(resource).or_default().push(entry.clone());
            by_resource.entry("all").or_default().push(entry);
        }
        for (i, (resource, entries)) in by_resource.iter().enumerate() {
            out.push_str(if i > 0 { "," } else { "" });
            json::write_json_string(&mut out, resource);
            out.push_str(&format!(":{{{}}}", entries.join(",")));
        }
        out.push_str(r#"},"history":{"all":["#);
        let days = |days: &[Obj]| days.iter().map(Obj::to_json_string).collect::<Vec<_>>().join(",");
        let all: Vec<String> = world.market.stats.values().filter(|d| !d.is_empty()).map(|d| days(d)).collect();
        out.push_str(&all.join(","));
        out.push(']');
        for (resource, stats) in &world.market.stats {
            out.push(',');
            json::write_json_string(&mut out, resource);
            out.push_str(&format!(":[{}]", days(stats)));
        }
        out.push_str("},");
        out
    }

    /// The market and the player's last transactions, as the official driver hands them to a bot.
    /// Returns the players they traded with.
    fn write_trade_json<'a>(world: &'a World, user_id: &str, market: &str, out: &mut String) -> Vec<&'a str> {
        let is = |o: &Obj, key: &str, value: &str| o.get(key).and_then(Val::as_str) == Some(value);
        let mut partners = Vec::new();
        out.push_str(r#""transactions":{"#);
        for (name, me, other) in [("outgoing", "sender", "recipient"), ("incoming", "recipient", "sender")] {
            out.push_str(if name == "incoming" { "]," } else { "" });
            out.push_str(&format!(r#""{name}":["#));
            let mine = world.market.transactions.iter().rev().filter(|t| is(t, me, user_id));
            for (i, sent) in mine.take(engine::constants::MARKET_TRANSACTIONS_KEPT).enumerate() {
                out.push_str(if i > 0 { "," } else { "" });
                sent.write_json(out);
                partners.extend(sent.get(other).and_then(Val::as_str));
            }
        }
        out.push_str(r#"]},"market":{"#);
        out.push_str(market);
        out.push_str(r#""myOrders":["#);
        for (i, order) in world.market.orders.iter().filter(|o| is(&o.obj, "user", user_id)).enumerate() {
            out.push_str(if i > 0 { "," } else { "" });
            out.push_str(order.json());
        }
        out.push_str("]}");
        partners
    }

    /// The rooms that are not open to everyone, as `Game.map.getRoomStatus` reads them.
    fn write_room_status_json(world: &World, out: &mut String) {
        let now = world.policy.vclock.now_ms();
        let meta = &world.meta;
        let until = |times: &[Option<u64>], i: usize| times[i].filter(|t| *t > now);
        let (mut novice, mut respawn, mut closed) = (String::new(), String::new(), String::new());
        for (i, name) in meta.names.iter().enumerate() {
            let (group, time) = if let Some(t) = until(&meta.novice, i) {
                (&mut novice, Some(t))
            } else if let Some(t) = until(&meta.respawn_area, i) {
                (&mut respawn, Some(t))
            } else if let Some(t) = until(&meta.open_times, i) {
                (&mut closed, Some(t))
            } else if meta.statuses[i] == RoomStatus::OutOfBorders {
                (&mut closed, None)
            } else {
                continue;
            };
            if !group.is_empty() {
                group.push(',');
            }
            json::write_json_string(group, name);
            group.push(':');
            group.push_str(&time.map_or("null".to_string(), |t| t.to_string()));
        }
        out.push_str(&format!(r#"{{"novice":{{{novice}}},"respawn":{{{respawn}}},"closed":{{{closed}}}}}"#));
    }

    /// Console commands, and memory that was written from outside since the bot's last tick.
    fn write_outside_json(u: &engine::world::UserState, out: &mut String) {
        if !u.console_commands.is_empty() {
            out.push_str(r#","consoleCommands":["#);
            for (i, (expression, hidden)) in u.console_commands.iter().enumerate() {
                out.push_str(if i > 0 { r#",{"expression":"# } else { r#"{"expression":"# });
                json::write_json_string(out, expression);
                out.push_str(&format!(r#","hidden":{hidden}}}"#));
            }
            out.push(']');
        }
        if u.outside_memory.is_memory_new {
            out.push_str(r#","outsideMemory":"#);
            json::write_json_utf16(out, &u.memory.to_utf16_vec());
        }
        if !u.outside_memory.new_segments.is_empty() {
            out.push_str(r#","outsideSegments":{"#);
            for (i, id) in u.outside_memory.new_segments.iter().enumerate() {
                out.push_str(&format!(r#"{}"{id}":"#, if i > 0 { "," } else { "" }));
                json::write_json_utf16(out, &u.segments.get(id).map(JsStr::to_utf16_vec).unwrap_or_default());
            }
            out.push('}');
        }
    }

    /// Everything the player sees. `market` is the `MarketText`, or nothing when the bot still has it.
    pub fn build_runtime_data_json(world: &World, user_id: &str, market: &str) -> String {
        let u = world.users.get(user_id);
        let (username, cpu, cpu_avail, gcl, power, money) = match u {
            Some(u) => (u.username.as_str(), u.cpu, u.cpu_available, u.gcl, u.power, u.money),
            None => (user_id, 20, 10_000, 0.0, 0.0, 0.0),
        };

        let visible = world.visible_rooms(user_id);

        let mut out = String::with_capacity(64 * 1024);
        out.push_str(&format!(
            r#"{{"time":{},"cpu":{},"cpuBucket":{},"user":{{"_id":"#,
            world.game_time(),
            (cpu as i64 + cpu_avail).min(500),
            cpu_avail
        ));
        json::write_json_string(&mut out, user_id);
        out.push_str(r#","username":"#);
        json::write_json_string(&mut out, username);
        out.push_str(&format!(
            r#","cpu":{},"gcl":{},"power":{},"money":{},"resources":{{"#,
            cpu, gcl, power, money
        ));
        for (i, (resource, amount)) in u.iter().flat_map(|u| &u.resources).enumerate() {
            out.push_str(if i > 0 { "," } else { "" });
            json::write_json_string(&mut out, resource);
            out.push_str(&format!(":{amount}"));
        }
        // `Creep.claimController` counts these against the player's level.
        out.push_str(r#"},"rooms":["#);
        let mut owned: Vec<&str> = world.rooms.values().filter(|r| r.controller_user.as_deref() == Some(user_id)).map(|r| r.name.as_str()).collect();
        owned.sort_unstable();
        for (i, name) in owned.into_iter().enumerate() {
            out.push_str(if i > 0 { "," } else { "" });
            json::write_json_string(&mut out, name);
        }
        out.push_str(r#"]},"rooms":{"#);
        let mut shown: Vec<&str> = visible.iter().copied().collect();
        shown.sort_by_key(|name| world.meta.index_of(name));
        for (i, rn) in shown.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json::write_json_string(&mut out, rn);
            out.push_str(r#":{"_id":"#);
            json::write_json_string(&mut out, rn);
            out.push_str(r#","status":"normal"}"#);
        }
        out.push_str(r#"},"roomObjects":{"#);
        for (i, doc) in objects_in_order(world, user_id, &visible).into_iter().enumerate() {
            out.push_str(if i > 0 { "," } else { "" });
            json::write_json_string(&mut out, doc.id().unwrap_or(""));
            out.push(':');
            out.push_str(doc.json());
        }
        // Populate `userObjects` inside JS from `roomObjects` to avoid serializing every
        // player object twice on every tick.
        out.push_str(r#"},"flags":"#);
        world.flags.write_user_json(user_id, &mut out);
        out.push_str(r#","userPowerCreeps":{"#);
        for (i, creep) in u.iter().flat_map(|u| &u.power_creeps).enumerate() {
            out.push_str(if i > 0 { "," } else { "" });
            json::write_json_string(&mut out, creep.get("_id").and_then(Val::as_str).unwrap_or(""));
            out.push(':');
            creep.write_json(&mut out);
        }
        out.push_str(r#"},"roomEventLog":{"#);
        let logs = visible.iter().filter_map(|rn| Some((*rn, world.rooms.get(*rn)?.event_log.as_deref()?)));
        for (i, (rn, log)) in logs.enumerate() {
            out.push_str(if i > 0 { "," } else { "" });
            json::write_json_string(&mut out, rn);
            out.push(':');
            json::write_json_string(&mut out, log);
        }
        out.push_str("},");
        let partners = write_trade_json(world, user_id, market, &mut out);
        out.push_str(r#","users":{"#);
        json::write_json_string(&mut out, user_id);
        out.push_str(r#":{"_id":"#);
        json::write_json_string(&mut out, user_id);
        out.push_str(r#","username":"#);
        json::write_json_string(&mut out, username);
        out.push('}');
        let mut others = others_in_sight(world, user_id, &visible);
        others.extend(partners);
        others.remove(user_id);
        for id in others {
            let name = match (world.users.get(id), id) {
                (Some(u), _) => u.username.as_str(),
                (None, "2") => "Invader",
                (None, "3") => "Source Keeper",
                (None, id) => id,
            };
            out.push(',');
            json::write_json_string(&mut out, id);
            out.push_str(r#":{"_id":"#);
            json::write_json_string(&mut out, id);
            out.push_str(r#","username":"#);
            json::write_json_string(&mut out, name);
            out.push('}');
        }
        out.push_str(r#"},"roomHistory":{},"roomStatusData":"#);
        write_room_status_json(world, &mut out);
        if let Some(u) = u {
            write_outside_json(u, &mut out);
        }
        out.push('}');
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_bot_is_given_its_market_and_power_creeps() {
            let object = |text: &str| match Val::from_json(&json::parse(text).unwrap()) {
                Val::Obj(o) => o,
                _ => unreachable!(),
            };
            let mut world = World::new(engine::policy::Policy::default());
            let mut user = engine::world::UserState::new("u1".into(), "alice".into(), 20, 0);
            user.resources.insert("pixel".into(), 3.0);
            user.power_creeps.push(object(r#"{"_id":"p1","name":"Op","level":0}"#));
            world.users.insert("u1".into(), user);
            for (id, owner, active) in [("o1", "u1", false), ("o2", "u2", true)] {
                let order = format!(r#"{{"_id":"{id}","user":"{owner}","active":{active},"resourceType":"H","price":5}}"#);
                world.market.orders.push(engine::doc::Doc::new(1, object(&order)));
            }
            world.market.transactions.push(object(r#"{"_id":"t1","time":1,"sender":"u2","recipient":"u1"}"#));
            let data = json::parse(&build_runtime_data_json(&world, "u1", &MarketText::default().of(&world))).unwrap();
            let at = |path: &[&str]| path.iter().try_fold(&data, |j, key| j.get(key)).map(|j| j.to_json_string());
            assert_eq!(at(&["user", "resources", "pixel"]).as_deref(), Some("3"));
            assert_eq!(at(&["userPowerCreeps", "p1", "name"]).as_deref(), Some("\"Op\""));
            assert_eq!(at(&["market", "orders", "H", "o2", "id"]).as_deref(), Some("\"o2\""));
            assert!(at(&["market", "orders", "all", "o1"]).is_none(), "an inactive order is not for sale");
            assert!(at(&["market", "myOrders"]).unwrap().contains("o1"));
            assert!(at(&["transactions", "incoming"]).unwrap().contains("t1"));
            assert!(at(&["users", "u2"]).is_some(), "the other party has a name");
        }

        #[test]
        fn the_market_text_is_made_again_only_when_the_market_changed() {
            let object = |text: &str| match Val::from_json(&json::parse(text).unwrap()) {
                Val::Obj(o) => o,
                _ => unreachable!(),
            };
            let order = |price: u32| engine::doc::Doc::new(1, object(&format!(r#"{{"_id":"o1","active":true,"resourceType":"H","price":{price}}}"#)));
            let mut world = World::new(engine::policy::Policy::default());
            let mut market = MarketText::default();
            let mut last = market.of(&world);
            let mut is_kept = |world: &World| {
                let now = market.of(world);
                assert_eq!(*now, *MarketText::default().of(world));
                let same = Arc::ptr_eq(&now, &last);
                last = now;
                same
            };
            assert!(is_kept(&world));
            world.market.orders.push(order(5));
            assert!(!is_kept(&world) && is_kept(&world));
            world.market.orders[0] = order(5);
            assert!(is_kept(&world), "the same order written again");
            world.market.orders[0] = order(6);
            assert!(!is_kept(&world), "another price");
            world.market.stats.insert("H".into(), vec![object(r#"{"volume":1}"#)]);
            assert!(!is_kept(&world), "another history");
            world.market.orders.push(engine::doc::Doc::new(2, object(r#"{"_id":"o2","active":false,"resourceType":"H"}"#)));
            assert!(is_kept(&world), "an inactive order is not for sale");
            world.market.orders.clear();
            assert!(!is_kept(&world), "no order left");
        }

        #[test]
        fn a_bot_is_given_its_objects_as_the_official_server_orders_them() {
            let object = |id: &str, kind: &str, user: &str, more: &str| {
                let user = if user.is_empty() { String::new() } else { format!(r#","user":"{user}""#) };
                match Val::from_json(&json::parse(&format!(r#"{{"_id":"{id}","type":"{kind}"{user}{more}}}"#)).unwrap()) {
                    Val::Obj(o) => o,
                    _ => unreachable!(),
                }
            };
            let mut world = World::new(engine::policy::Policy::default());
            let rooms = [
                ("E1N1", vec![(1, "s1", "source", "", ""), (6, "c6", "creep", "u1", ""), (9, "c9", "creep", "u1", "")]),
                ("E2N1", vec![
                    (2, "s2", "source", "", ""), (3, "o3", "observer", "u1", r#","observeRoom":"E9N9""#),
                    (4, "x4", "creep", "u2", ""), (7, "c7", "creep", "u1", ""),
                ]),
                ("E3N1", vec![(5, "s5", "source", "", ""), (8, "b8", "constructionSite", "u1", "")]),
                ("E9N9", vec![(10, "sa", "source", "", "")]),
            ];
            for (room, docs) in rooms {
                let (x, y) = engine::common::room_name_to_xy(room).unwrap();
                world.meta.insert(room.into(), x, y, engine::world::RoomStatus::Normal);
                let docs = docs.into_iter().map(|(seq, id, kind, user, more)| engine::doc::Doc::new(seq, object(id, kind, user, more)));
                world.install_room(std::sync::Arc::new(engine::world::RoomSnapshot::new(room.into(), docs.collect())));
            }
            let data = json::parse(&build_runtime_data_json(&world, "u1", &MarketText::default().of(&world))).unwrap();
            let keys = |key: &str| data.get(key).and_then(|v| v.as_obj()).unwrap().iter().map(|(k, _)| k.to_string()).collect::<Vec<_>>();
            // The site in E3N1 is there, the source beside it is not, because that room is out of sight.
            assert_eq!(keys("roomObjects"), ["s2", "x4", "sa", "s1", "o3", "c6", "c7", "b8", "c9"]);
            assert_eq!(keys("rooms").len(), 3);
        }

        #[test]
        fn a_bot_is_told_which_rooms_it_owns_as_claiming_one_counts_them() {
            let mut world = World::new(engine::policy::Policy::default());
            world.users.insert("u1".into(), engine::world::UserState::new("u1".into(), "alice".into(), 20, 0));
            for (seq, (room, owner)) in [("E1N1", "u1"), ("E2N1", "u2"), ("E3N1", "u1"), ("E4N1", "")].into_iter().enumerate() {
                let (x, y) = engine::common::room_name_to_xy(room).unwrap();
                world.meta.insert(room.into(), x, y, engine::world::RoomStatus::Normal);
                let user = if owner.is_empty() { String::new() } else { format!(r#","user":"{owner}""#) };
                let Val::Obj(doc) = Val::from_json(&json::parse(&format!(r#"{{"_id":"k{seq}","type":"controller"{user}}}"#)).unwrap()) else { unreachable!() };
                let docs = vec![engine::doc::Doc::new(seq as u64 + 1, doc)];
                world.install_room(std::sync::Arc::new(engine::world::RoomSnapshot::new(room.into(), docs)));
            }
            let owned = |id: &str| {
                let data = json::parse(&build_runtime_data_json(&world, id, "")).unwrap();
                data.get("user").and_then(|u| u.get("rooms")).map(|r| r.to_json_string())
            };
            assert_eq!(owned("u1").as_deref(), Some(r#"["E1N1","E3N1"]"#));
            assert_eq!(owned("u3").as_deref(), Some("[]"));
        }

        #[test]
        fn a_bot_is_given_its_own_flags() {
            let mut world = World::new(engine::policy::Policy::default());
            world.flags.import("u1", "E1N1", "home~1~2~3~4");
            world.flags.import("u2", "E1N1", "theirs~1~2~3~4");
            let data = json::parse(&build_runtime_data_json(&world, "u1", &MarketText::default().of(&world))).unwrap();
            let flags = data.get("flags").and_then(|v| v.as_arr()).unwrap();
            assert_eq!(flags.len(), 1);
            assert_eq!(flags[0].get("room").and_then(|v| v.as_str()), Some("E1N1"));
            assert_eq!(flags[0].get("data").and_then(|v| v.as_str()), Some("home~1~2~3~4"));
        }
    }
}

#[cfg(feature = "v8-runtime")]
pub use imp::{flags_with_semi_space, build_runtime_data_json, init_v8, read_run, BotStart, MarketText, StopHandle, V8BotRunner, WorldFacts};
