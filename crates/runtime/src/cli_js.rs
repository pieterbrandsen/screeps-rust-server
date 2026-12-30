//! Dedicated V8 JavaScript CLI evaluator supporting official Screeps CLI globals:
//! `storage.db.*`, `storage.env`, `system.*`, `utils.*`, `auth.*`, `bots.*`, `map.*`.
//!
//! Host operations cross a single callback `__krebs_cli_op(op, argsJson) -> resultJson`,
//! keeping `runtime` completely decoupled from server `AppState`.

#[cfg(feature = "v8-runtime")]
mod imp {
    use std::cell::RefCell;

    type HostHandler<'a> = &'a mut dyn FnMut(&str, &str) -> String;

    thread_local! {
        static TL_HOST_PTR: RefCell<usize> = const { RefCell::new(0) };
    }

    fn cb_cli_op(
        scope: &mut v8::HandleScope,
        args: v8::FunctionCallbackArguments,
        mut rv: v8::ReturnValue,
    ) {
        let op = args.get(0).to_rust_string_lossy(scope);
        let payload = args.get(1).to_rust_string_lossy(scope);
        let ptr = TL_HOST_PTR.with(|p| *p.borrow());
        let resp = if ptr != 0 {
            let handler_ptr = ptr as *mut *mut dyn FnMut(&str, &str) -> String;
            let handler = unsafe { &mut **handler_ptr };
            handler(&op, &payload)
        } else {
            r#"{"__err":"CLI host not attached"}"#.to_string()
        };
        if let Some(s) = v8::String::new(scope, &resp) {
            rv.set(s.into());
        } else {
            rv.set(v8::undefined(scope).into());
        }
    }

    const CLI_BOOTSTRAP_JS: &str = r#"
(function() {
  function call(op, args) {
    const raw = __krebs_cli_op(op, JSON.stringify(args === undefined ? null : args));
    if (raw === undefined || raw === '') return undefined;
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed === 'object' && parsed.__err !== undefined) {
      throw new Error(String(parsed.__err));
    }
    return parsed;
  }
  function asyncCall(op, args) {
    try {
      return Promise.resolve(call(op, args));
    } catch (e) {
      return Promise.reject(e);
    }
  }
  function makeCollection(name) {
    return {
      count(query) { return asyncCall('db.count', { col: name, query: query || {} }); },
      find(query) { return asyncCall('db.find', { col: name, query: query || {} }); },
      findOne(query) { return asyncCall('db.findOne', { col: name, query: query || {} }); },
      insert(doc) { return asyncCall('db.insert', { col: name, doc: doc || {} }); },
      update(query, upd, opts) { return asyncCall('db.update', { col: name, query: query || {}, update: upd || {}, opts: opts || {} }); },
      removeWhere(query) { return asyncCall('db.removeWhere', { col: name, query: query || {} }); },
      remove(query) { return asyncCall('db.removeWhere', { col: name, query: query || {} }); },
    };
  }
  globalThis.storage = {
    db: {
      users: makeCollection('users'),
      rooms: makeCollection('rooms'),
      'rooms.objects': makeCollection('rooms.objects'),
      'rooms.terrain': makeCollection('rooms.terrain'),
      'users.code': makeCollection('users.code'),
      'users.memory': makeCollection('users.memory'),
    },
    env: {
      keys: {
        GAMETIME: 'gameTime',
        MAIN_LOOP_PAUSED: 'mainLoopPaused',
        TICK_DURATION: 'tickDuration',
      },
      get(key) { return asyncCall('env.get', { key: String(key) }); },
      set(key, val) { return asyncCall('env.set', { key: String(key), value: val }); },
      del(key) { return asyncCall('env.del', { key: String(key) }); },
    },
  };
  globalThis.system = {
    pauseSimulation() { return call('system.pauseSimulation'); },
    resumeSimulation() { return call('system.resumeSimulation'); },
    getTickDuration() { return call('system.getTickDuration'); },
    setTickDuration(ms) { return call('system.setTickDuration', { ms: Number(ms) }); },
    save() { return call('system.save'); },
    resetAllData() { return call('system.resetAllData'); },
    runTicks(n) { return call('system.runTicks', { n: Number(n || 1) }); },
  };
  globalThis.utils = {
    setCPULimit(username, limit) { return asyncCall('utils.setCPULimit', { username: String(username), limit: Number(limit) }); },
    addWhitelistUser(username) { return asyncCall('utils.addWhitelistUser', { username: String(username) }); },
  };
  globalThis.auth = {
    createAuthToken(user) { return asyncCall('auth.createAuthToken', { user: String(user) }); },
  };
  globalThis.bots = {
    removeUser(user) { return asyncCall('bots.removeUser', { user: String(user) }); },
  };
  globalThis.map = {
    updateRoomImageAssets(room) { return asyncCall('map.updateRoomImageAssets', { room: String(room) }); },
  };
  globalThis.help = function() {
    return 'storage.db.{users,rooms,rooms.objects}, storage.env, system, utils, auth, bots, map';
  };
  globalThis.__krebs_format_cli = function(val) {
    if (val === undefined) return '';
    if (val === null) return 'null';
    if (typeof val === 'string') return val;
    if (typeof val === 'number' || typeof val === 'boolean') return String(val);
    try { return JSON.stringify(val); } catch (_) { return String(val); }
  };
})();
"#;

    /// Evaluates one JS CLI expression inside a fresh or reusable V8 isolate,
    /// draining Promise chains returned by `storage.db.*` / `storage.env.*`.
    pub fn eval_cli_js<F>(expr: &str, mut host: F) -> String
    where
        F: FnMut(&str, &str) -> String,
    {
        crate::v8_host::init_v8(1);
        let mut isolate = v8::Isolate::new(v8::CreateParams::default());
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);

        let mut handler_obj: HostHandler<'_> = &mut host;
        let handler_fat_ptr = (&mut handler_obj as *mut HostHandler<'_>) as usize;
        TL_HOST_PTR.with(|p| *p.borrow_mut() = handler_fat_ptr);

        let out = {
            let hs = &mut v8::HandleScope::new(&mut isolate);
            let global_tmpl = v8::ObjectTemplate::new(hs);
            let k_op = v8::String::new(hs, "__krebs_cli_op").unwrap();
            global_tmpl.set(k_op.into(), v8::FunctionTemplate::new(hs, cb_cli_op).into());
            let ctx = v8::Context::new(
                hs,
                v8::ContextOptions {
                    global_template: Some(global_tmpl),
                    ..Default::default()
                },
            );
            let scope = &mut v8::ContextScope::new(hs, ctx);
            let tc = &mut v8::TryCatch::new(scope);

            let boot_src = v8::String::new(tc, CLI_BOOTSTRAP_JS).unwrap();
            if let Some(s) = v8::Script::compile(tc, boot_src, None) {
                let _ = s.run(tc);
            }

            let src = match v8::String::new(tc, expr) {
                Some(s) => s,
                None => return "error: invalid UTF-8 in CLI expression".to_string(),
            };
            let Some(script) = v8::Script::compile(tc, src, None) else {
                return format_tc_err(tc);
            };
            let Some(val) = script.run(tc) else {
                return format_tc_err(tc);
            };
            tc.perform_microtask_checkpoint();

            let resolved = if let Ok(p) = v8::Local::<v8::Promise>::try_from(val) {
                match p.state() {
                    v8::PromiseState::Fulfilled => p.result(tc),
                    v8::PromiseState::Rejected => {
                        return format!("error: {}", p.result(tc).to_rust_string_lossy(tc));
                    }
                    v8::PromiseState::Pending => val,
                }
            } else {
                val
            };

            let g = ctx.global(tc);
            let k_fmt = v8::String::new(tc, "__krebs_format_cli").unwrap();
            if let Some(Ok(fmt_fn)) = g.get(tc, k_fmt.into()).map(v8::Local::<v8::Function>::try_from) {
                if let Some(s) = fmt_fn.call(tc, g.into(), &[resolved]) {
                    s.to_rust_string_lossy(tc)
                } else {
                    format_tc_err(tc)
                }
            } else {
                resolved.to_rust_string_lossy(tc)
            }
        };

        TL_HOST_PTR.with(|p| *p.borrow_mut() = 0);
        out
    }

    fn format_tc_err(tc: &mut v8::TryCatch<v8::HandleScope>) -> String {
        if let Some(ex) = tc.exception() {
            format!("error: {}", ex.to_rust_string_lossy(tc))
        } else {
            "error: unknown JS exception".to_string()
        }
    }
}

#[cfg(feature = "v8-runtime")]
pub use imp::eval_cli_js;
