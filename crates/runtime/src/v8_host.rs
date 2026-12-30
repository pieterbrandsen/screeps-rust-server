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
}

impl Default for V8RuntimeConfig {
    fn default() -> Self {
        Self {
            watchdog_poll_us: 500,
            semi_space_mb: 8,
            heap_growing_percent: 100,
            max_out_message_bytes: 32 * 1024 * 1024,
            max_console_bytes: 1024 * 1024,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct V8TickStats {
    pub ns_parse: f64,
    pub ns_setup: f64,
    pub ns_loop: f64,
    pub ns_mem: f64,
    pub ns_build_input: f64,
    pub ns_extract: f64,
    pub intents_cpu: f64,
    pub inter_shard_memory: Option<String>,
    pub error: Option<String>,
    pub log_count: usize,
    pub first_log: Option<String>,
}

#[cfg(feature = "v8-runtime")]
mod imp {
    use super::V8TickStats;
    use engine::doc::{Atom, Obj, Val};
    use engine::intents::UserIntents;
    use engine::world::World;
    use pathfinder::{Goal, MapPos, PathFinder, PfTerrain, RoomCbResult, SearchOptions, WorldPos};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::Arc;
    use util::json;

    // Thread-local pathfinder workspace, goal buffer & terrain shared by native callback during a tick.
    thread_local! {
        static TL_PF: RefCell<PathFinder> = RefCell::new(PathFinder::new());
        static TL_GOALS: RefCell<Vec<Goal>> = RefCell::new(Vec::with_capacity(16));
        static TL_TERRAIN: RefCell<Arc<PfTerrain>> = RefCell::new(Arc::new(PfTerrain::new()));
    }

    pub fn init_v8(platform_threads: u32) {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            std::env::set_var("TZ", "UTC");
            // Apply GC flags matching V8RuntimeConfig defaults before V8::initialize().
            let flags = std::env::var("KREBS_V8_FLAGS")
                .unwrap_or_else(|_| "--max-semi-space-size=16 --no-lazy".to_string());
            v8::V8::set_flags_from_string(&flags);
            let platform = v8::new_default_platform(platform_threads, false).make_shared();
            v8::V8::initialize_platform(platform);
            v8::V8::initialize();
        });
    }

    fn cb_cpu_ns(
        scope: &mut v8::HandleScope,
        _args: v8::FunctionCallbackArguments,
        mut rv: v8::ReturnValue,
    ) {
        let ns = util::sys::thread_cpu_time_ns() as f64;
        rv.set(v8::Number::new(scope, ns).into());
    }

    fn cb_b64_decode(
        scope: &mut v8::HandleScope,
        args: v8::FunctionCallbackArguments,
        mut rv: v8::ReturnValue,
    ) {
        let s = args.get(0).to_rust_string_lossy(scope);
        let bytes = util::base64::decode(&s).unwrap_or_default();
        let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
        let ab = v8::ArrayBuffer::with_backing_store(scope, &store);
        let len = ab.byte_length();
        let u8arr = v8::Uint8Array::new(scope, ab, 0, len).unwrap();
        rv.set(u8arr.into());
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
        let tc = &mut v8::TryCatch::new(scope);
        let Some(script) = v8::Script::compile(tc, code_v8, Some(&origin)) else {
            if let Some(ex) = tc.exception() {
                tc.throw_exception(ex);
            }
            return;
        };
        match script.run(tc) {
            Some(val) => rv.set(val),
            None => {
                if let Some(ex) = tc.exception() {
                    tc.throw_exception(ex);
                }
            }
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

        let mut goals = TL_GOALS.with(|g| {
            let mut v = g.borrow_mut();
            v.clear();
            std::mem::take(&mut *v)
        });
        if let Ok(arr) = v8::Local::<v8::Array>::try_from(args.get(2)) {
            let k_range = v8::String::new(scope, "range").unwrap();
            let k_pos = v8::String::new(scope, "pos").unwrap();
            let k_xx = v8::String::new(scope, "xx").unwrap();
            let k_yy = v8::String::new(scope, "yy").unwrap();
            for i in 0..arr.length() {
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
                                goals.push(Goal {
                                    pos: WorldPos::new(xx, yy),
                                    range,
                                });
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
        let search_res = TL_PF.with(|pf_cell| {
            let mut pf = pf_cell.borrow_mut();
            if let Some(func) = js_cb {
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
                            let mut buf = Vec::with_capacity(2500);
                            unsafe { buf.set_len(2500); }
                            u8a.copy_contents(&mut buf);
                            return Ok(RoomCbResult::CostMatrix(buf));
                        }
                    }
                    Ok(RoomCbResult::Default)
                };
                pf.search(&terrain, origin, &goals, opts, Some(&mut rust_cb), || false)
            } else {
                let mut none_cb: Option<&mut fn(MapPos) -> Result<RoomCbResult, String>> = None;
                pf.search(&terrain, origin, &goals, opts, none_cb.take(), || false)
            }
        });
        goals.clear();
        TL_GOALS.with(|g| *g.borrow_mut() = goals);

        match search_res {
            Ok(res) => {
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
                    let ptr = store.data().map(|p| p.as_ptr() as *mut i32);
                    if let Some(dst) = ptr {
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
            Err(_) => {
                rv.set(v8::Integer::new(scope, -1).into());
            }
        }
    }

    pub struct V8BotRunner {
        isolate: v8::OwnedIsolate,
        context: v8::Global<v8::Context>,
        run_tick_fn: Option<v8::Global<v8::Function>>,
        pf_terrain: Arc<PfTerrain>,
        data_json_buf: String,
        api_loaded: bool,
        shard_name: String,
    }

    impl V8BotRunner {
        pub fn new(api_bundle_js: &str, world: &World, code_modules: &HashMap<String, String>) -> Result<Self, String> {
            Self::new_with_shard(api_bundle_js, world, code_modules, "shard0")
        }

        pub fn new_with_shard(
            api_bundle_js: &str,
            world: &World,
            code_modules: &HashMap<String, String>,
            shard_name: &str,
        ) -> Result<Self, String> {
            let mut params = v8::CreateParams::default();
            // Larger initial heap reduces young-gen scavenge storms on 4+ MB bot bundles.
            params = params.heap_limits(32 * 1024 * 1024, 512 * 1024 * 1024);
            let mut isolate = v8::Isolate::new(params);
            isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);

            let pf_terrain = Arc::new(world.terrain.to_pf_terrain());
            TL_TERRAIN.with(|t| *t.borrow_mut() = pf_terrain.clone());

            let context = {
                let hs = &mut v8::HandleScope::new(&mut isolate);
                let global_tmpl = v8::ObjectTemplate::new(hs);
                let k_cpu = v8::String::new(hs, "__krebs_cpu_ns").unwrap();
                global_tmpl.set(k_cpu.into(), v8::FunctionTemplate::new(hs, cb_cpu_ns).into());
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
                let accessible: Vec<String> = world.meta.names.clone();
                let acc_json = json_string_array(&accessible);
                let mut terr_json = String::from("{");
                let mut first = true;
                let mut rnames: Vec<&String> = world.terrain.iter().map(|(k, _)| k).collect();
                rnames.sort();
                for rn in rnames {
                    if !first {
                        terr_json.push(',');
                    }
                    first = false;
                    json::write_json_string(&mut terr_json, rn);
                    terr_json.push(':');
                    let digits = world.terrain.get(rn).unwrap().to_digits_string();
                    json::write_json_string(&mut terr_json, &digits);
                }
                terr_json.push('}');

                let g = ctx.global(tc);
                let k_init_w = v8::String::new(tc, "__krebs_init_world").unwrap();
                let init_w: v8::Local<v8::Function> = g.get(tc, k_init_w.into()).unwrap().try_into().unwrap();
                let a_ws = v8::Integer::new(tc, 255).into();
                let a_acc = v8::String::new(tc, &acc_json).unwrap().into();
                let a_terr_src = v8::String::new(tc, &terr_json).unwrap();
                let a_terr = v8::json::parse(tc, a_terr_src).unwrap();
                let a_shard = v8::String::new(tc, shard_name).unwrap().into();
                init_w.call(tc, g.into(), &[a_ws, a_acc, a_terr, a_shard]).ok_or_else(|| tc_err(tc, "init_world"))?;

                // Push user code bundle once.
                let code_obj = v8::Object::new(tc);
                for (mname, msrc) in code_modules {
                    let km = v8::String::new(tc, mname).unwrap();
                    let vm = v8::String::new(tc, msrc).unwrap();
                    code_obj.set(tc, km.into(), vm.into());
                }
                let k_set_c = v8::String::new(tc, "__krebs_set_code").unwrap();
                let set_c: v8::Local<v8::Function> = g.get(tc, k_set_c.into()).unwrap().try_into().unwrap();
                let a_ts = v8::Number::new(tc, 1.0).into();
                set_c.call(tc, g.into(), &[code_obj.into(), a_ts]).ok_or_else(|| tc_err(tc, "set_code"))?;

                let k_run = v8::String::new(tc, "__krebs_run_tick").unwrap();
                let run_fn = g
                    .get(tc, k_run.into())
                    .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                    .map(|f| v8::Global::new(tc, f));
                (v8::Global::new(tc, ctx), run_fn)
            };
            let (context, run_tick_fn) = context;
            unsafe { isolate.exit(); }

            Ok(Self {
                isolate,
                context,
                run_tick_fn,
                pf_terrain,
                data_json_buf: String::with_capacity(64 * 1024),
                api_loaded: true,
                shard_name: shard_name.to_string(),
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
            let _ = self.api_loaded;
            TL_TERRAIN.with(|t| *t.borrow_mut() = self.pf_terrain.clone());

            let t_in0 = util::sys::thread_cpu_time_ns();
            build_runtime_data_json_into(world, user_id, &mut self.data_json_buf);
            let t_in1 = util::sys::thread_cpu_time_ns();

            let mut stats = V8TickStats {
                ns_build_input: (t_in1 - t_in0) as f64,
                ..Default::default()
            };

            unsafe { self.isolate.enter(); }
            let mut intents = UserIntents::new();
            'run: {
                let hs = &mut v8::HandleScope::new(&mut self.isolate);
                let ctx = v8::Local::new(hs, &self.context);
                let scope = &mut v8::ContextScope::new(hs, ctx);
                let tc = &mut v8::TryCatch::new(scope);

                let g = ctx.global(tc);
                let run_fn_opt: Option<v8::Local<v8::Function>> = self
                    .run_tick_fn
                    .as_ref()
                    .map(|f| v8::Local::new(tc, f));
                let Some(run_fn) = run_fn_opt else {
                    stats.error = Some("missing __krebs_run_tick".into());
                    break 'run;
                };
                let arg_str = v8::String::new(tc, &self.data_json_buf).unwrap();
                let arg = v8::json::parse(tc, arg_str)
                    .map(|v| v.into())
                    .unwrap_or_else(|| arg_str.into());
                let Some(ret) = run_fn.call(tc, g.into(), &[arg]) else {
                    stats.error = Some(tc_err(tc, "run_tick"));
                    break 'run;
                };
                let t_ext0 = util::sys::thread_cpu_time_ns();
                let out_str = ret.to_rust_string_lossy(tc);
                tc.perform_microtask_checkpoint();

                if let Ok(parsed) = json::parse(&out_str) {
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

                    if let Some(list) = parsed.get("intents").and_then(|v| v.as_obj()) {
                        for (id, iv) in list {
                            if let Some(imap) = iv.as_obj() {
                                if id == "room" {
                                    for (iname, ip) in imap {
                                        if let Some(arr) = ip.as_arr() {
                                            for item in arr {
                                                if let Some(rn) = item.get("roomName").and_then(|v| v.as_str()) {
                                                    if let Val::Obj(obj) = Val::from_json(item) {
                                                        intents.rooms.entry(rn.to_string()).or_default().insert(iname.clone(), obj);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    let entry = intents.objects.entry(id.clone()).or_default();
                                    for (iname, ip) in imap {
                                        let obj = match Val::from_json(ip) {
                                            Val::Obj(o) => o,
                                            other => {
                                                let mut o = Obj::new();
                                                o.set(Atom::new("value"), other);
                                                o
                                            }
                                        };
                                        entry.insert(iname.clone(), obj);
                                    }
                                }
                            }
                        }
                    }
                }
                let t_ext1 = util::sys::thread_cpu_time_ns();
                stats.ns_extract = (t_ext1 - t_ext0) as f64;
            }
            unsafe { self.isolate.exit(); }
            (intents, stats)
        }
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

    fn build_runtime_data_json_into(world: &World, user_id: &str, out: &mut String) {
        use std::fmt::Write;
        out.clear();
        let u = world.users.get(user_id);
        let (username, cpu, cpu_avail, gcl, power, money) = match u {
            Some(u) => (u.username.as_str(), u.cpu, u.cpu_available, u.gcl, u.power, u.money),
            None => (user_id, 20, 10_000, 0.0, 0.0, 0.0),
        };

        let mut visible: Vec<&String> = world
            .index
            .presence
            .get(user_id)
            .map(|s| s.iter().collect())
            .unwrap_or_default();
        visible.sort();

        let _ = write!(
            out,
            r#"{{"time":{},"cpu":{},"cpuBucket":{},"user":{{"_id":"#,
            world.game_time(),
            (cpu as i64 + cpu_avail).min(500),
            cpu_avail
        );
        json::write_json_string(out, user_id);
        out.push_str(r#","username":"#);
        json::write_json_string(out, username);
        let _ = write!(
            out,
            r#","cpu":{},"gcl":{},"power":{},"money":{}}},"rooms":{{"#,
            cpu, gcl, power, money
        );
        for (i, rn) in visible.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json::write_json_string(out, rn);
            out.push_str(r#":{"_id":"#);
            json::write_json_string(out, rn);
            out.push_str(r#","status":"normal"}"#);
        }
        out.push_str(r#"},"roomObjects":{"#);
        let mut first_obj = true;
        for rn in &visible {
            if let Some(snap) = world.rooms.get(*rn) {
                for doc in &snap.objects {
                    let Some(id) = doc.id() else { continue };
                    if !first_obj {
                        out.push(',');
                    }
                    first_obj = false;
                    json::write_json_string(out, id);
                    out.push(':');
                    out.push_str(doc.json());
                }
            }
        }
        // Populate `userObjects` inside JS from `roomObjects` to avoid serializing every
        // player object twice on every tick.
        out.push_str(r#"},"flags":[],"userPowerCreeps":{},"roomEventLog":{},"transactions":{"incoming":[],"outgoing":[]},"market":{"orders":{"my":{},"all":{"sell":{},"buy":{}}},"incomingTransactions":[],"outgoingTransactions":[]},"users":{"#);
        json::write_json_string(out, user_id);
        out.push_str(r#":{"_id":"#);
        json::write_json_string(out, user_id);
        out.push_str(r#","username":"#);
        json::write_json_string(out, username);
        out.push_str(r#"}},"roomHistory":{}}"#);
    }
}

#[cfg(feature = "v8-runtime")]
pub use imp::{init_v8, V8BotRunner};
