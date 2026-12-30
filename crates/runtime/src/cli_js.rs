//! The admin console: the official console's own JavaScript (`js/cli`), run in an isolate of its own for
//! each request. It reaches the server through the calls of `CliHost`, which keeps `runtime` free of
//! the server's state.

/// What the console asks of the server.
pub trait CliHost {
    /// The documents of a collection as a JSON list, or nothing when there is no such collection.
    fn docs(&self, collection: &str) -> Option<String>;
    /// `[{op: 'insert', doc} | {op: 'replace', id, doc} | {op: 'remove', id}]`; answers the inserted documents.
    fn write(&self, collection: &str, writes: &str) -> Result<String, String>;
    /// Keeps the world as it is until `release`, so that what is read is still true when it is written back.
    fn hold(&self);
    fn release(&self);
    /// `storage.env[op](...args)`; nothing stands for `undefined`.
    fn env(&self, op: &str, args: &str) -> Result<Option<String>, String>;
    /// A command of the server by name, with a JSON answer.
    fn call(&self, name: &str, args: &str) -> Result<String, String>;
}

#[cfg(feature = "v8-runtime")]
mod imp {
    use super::CliHost;
    use std::cell::RefCell;
    use std::sync::OnceLock;

    const LOADER: &str = include_str!("../js/cli/loader.js");
    const MODULES: [(&str, &str); 12] = [
        ("cli/bots.js", include_str!("../js/cli/bots.js")),
        ("cli/common.js", include_str!("../js/cli/common.js")),
        ("cli/help.js", include_str!("../js/cli/help.js")),
        ("cli/inspect.js", include_str!("../js/cli/inspect.js")),
        ("cli/map.js", include_str!("../js/cli/map.js")),
        ("cli/sandbox.js", include_str!("../js/cli/sandbox.js")),
        ("cli/server.js", include_str!("../js/cli/server.js")),
        ("cli/storage.js", include_str!("../js/cli/storage.js")),
        ("cli/strongholds.js", include_str!("../js/cli/strongholds.js")),
        ("cli/system.js", include_str!("../js/cli/system.js")),
        ("cli/utils.js", include_str!("../js/cli/utils.js")),
        ("vendor/lodash.js", include_str!("../js/cli/lodash.js")),
    ];
    /// The commands that private servers add through mods, run once the console's own are in place.
    const MODS: [&str; 2] = [include_str!("../js/cli/admin.js"), include_str!("../js/cli/scenes.js")];

    thread_local! {
        /// The host and the output so far of the command that runs on this thread.
        static RUNNING: RefCell<Option<(*const dyn CliHost, String)>> = const { RefCell::new(None) };
    }

    /// Takes the host away again however the command ends.
    struct Running;

    impl Running {
        fn new(host: &dyn CliHost) -> Self {
            // SAFETY: only the lifetime is dropped, and `Running` is dropped before the borrow ends.
            let host: *const dyn CliHost = unsafe { std::mem::transmute::<&dyn CliHost, &'static dyn CliHost>(host) };
            RUNNING.with(|r| *r.borrow_mut() = Some((host, String::new())));
            Running
        }

        fn output(&self) -> String {
            RUNNING.with(|r| r.borrow_mut().as_mut().map(|(_, text)| std::mem::take(text)).unwrap_or_default())
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            RUNNING.with(|r| *r.borrow_mut() = None);
        }
    }

    fn print(text: &str) {
        RUNNING.with(|r| {
            if let Some((_, out)) = r.borrow_mut().as_mut() {
                out.push_str(text);
            }
        });
    }

    fn with_host<R>(ask: impl FnOnce(&dyn CliHost) -> R) -> Option<R> {
        let host = RUNNING.with(|r| r.borrow().as_ref().map(|(host, _)| *host))?;
        // SAFETY: `Running` keeps the pointer only while the command, and so the borrow, lasts.
        Some(ask(unsafe { &*host }))
    }

    fn bundle() -> &'static str {
        static BUNDLE: OnceLock<String> = OnceLock::new();
        BUNDLE.get_or_init(|| {
            let mut all = format!("{LOADER}\n");
            for (path, source) in MODULES {
                all.push_str(&format!("__chitinDefine('{path}', function(module, exports, require) {{\n{source}\n}});\n"));
            }
            let constants = include_str!("../js/cli/constants.json");
            let changed = engine::constants::changed_rules().unwrap_or("{}");
            all.push_str(&format!(
                "__chitinDefine('common/constants.js', function(module) {{ const change = (table, changes) => {{ \
                 for (const key of Object.keys(changes)) if (typeof changes[key] === 'object') change(table[key], changes[key]); \
                 else table[key] = changes[key]; return table; }}; module.exports = change({constants}, {changed}); }});\n"
            ));
            all
        })
    }

    fn text(scope: &mut v8::HandleScope, args: &v8::FunctionCallbackArguments, i: i32) -> String {
        args.get(i).to_rust_string_lossy(scope)
    }

    fn throw(scope: &mut v8::HandleScope, message: &str) {
        let message = v8::String::new(scope, message).unwrap_or_else(|| v8::String::empty(scope));
        let error = v8::Exception::error(scope, message);
        scope.throw_exception(error);
    }

    fn answer(scope: &mut v8::HandleScope, rv: &mut v8::ReturnValue, result: Option<Result<Option<String>, String>>) {
        match result {
            Some(Ok(Some(text))) => match v8::String::new(scope, &text) {
                Some(s) => rv.set(s.into()),
                None => throw(scope, "the answer is too large"),
            },
            Some(Ok(None)) => {}
            Some(Err(e)) => throw(scope, &e),
            None => throw(scope, "the console has no server"),
        }
    }

    fn docs(scope: &mut v8::HandleScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
        let collection = text(scope, &args, 0);
        answer(scope, &mut rv, with_host(|h| Ok(h.docs(&collection))));
    }

    fn write(scope: &mut v8::HandleScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
        let (collection, writes) = (text(scope, &args, 0), text(scope, &args, 1));
        answer(scope, &mut rv, with_host(|h| h.write(&collection, &writes).map(Some)));
    }

    fn env(scope: &mut v8::HandleScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
        let (op, values) = (text(scope, &args, 0), text(scope, &args, 1));
        answer(scope, &mut rv, with_host(|h| h.env(&op, &values)));
    }

    fn call(scope: &mut v8::HandleScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
        let (name, values) = (text(scope, &args, 0), text(scope, &args, 1));
        answer(scope, &mut rv, with_host(|h| h.call(&name, &values).map(Some)));
    }

    fn hold(_: &mut v8::HandleScope, _: v8::FunctionCallbackArguments, _: v8::ReturnValue) {
        with_host(|h| h.hold());
    }

    fn release(_: &mut v8::HandleScope, _: v8::FunctionCallbackArguments, _: v8::ReturnValue) {
        with_host(|h| h.release());
    }

    fn out(scope: &mut v8::HandleScope, args: v8::FunctionCallbackArguments, _: v8::ReturnValue) {
        let line = text(scope, &args, 0);
        print(&line);
    }

    /// Runs one command, which may be a whole expression over many lines, and answers what it wrote: its
    /// result once that is there, text as it is and anything else as Node shows it, each ending the line.
    pub fn run_console_command(command: &str, host: &dyn CliHost) -> String {
        crate::v8_host::init_v8(1);
        let running = Running::new(host);
        let mut isolate = v8::Isolate::new(v8::CreateParams::default());
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
        let scope = &mut v8::HandleScope::new(&mut isolate);
        let context = v8::Context::new(scope, Default::default());
        let scope = &mut v8::ContextScope::new(scope, context);
        let tc = &mut v8::TryCatch::new(scope);
        if evaluate(tc, context, command).is_none() {
            let error = tc.exception().map(|e| e.to_rust_string_lossy(tc));
            return format!("Error: {}\n", error.unwrap_or_else(|| "the console did not start".into()));
        }
        running.output()
    }

    fn evaluate(
        tc: &mut v8::TryCatch<v8::HandleScope>,
        context: v8::Local<v8::Context>,
        command: &str,
    ) -> Option<()> {
        let source = v8::String::new(tc, bundle())?;
        v8::Script::compile(tc, source, None)?.run(tc)?;
        let natives = v8::Object::new(tc);
        let functions: [(&str, v8::Local<v8::Function>); 7] = [
            ("docs", v8::Function::new(tc, docs)?),
            ("write", v8::Function::new(tc, write)?),
            ("env", v8::Function::new(tc, env)?),
            ("call", v8::Function::new(tc, call)?),
            ("hold", v8::Function::new(tc, hold)?),
            ("release", v8::Function::new(tc, release)?),
            ("out", v8::Function::new(tc, out)?),
        ];
        for (name, function) in functions {
            let name = v8::String::new(tc, name)?;
            natives.set(tc, name.into(), function.into())?;
        }
        // The console as screeps-launcher gives it over HTTP: one command, its result written once.
        let launcher = v8::String::new(tc, "launcher")?;
        let yes = v8::Boolean::new(tc, true);
        natives.set(tc, launcher.into(), yes.into())?;
        let mods = v8::Array::new(tc, MODS.len() as i32);
        for (i, source) in MODS.iter().enumerate() {
            let source = v8::String::new(tc, source)?;
            mods.set_index(tc, i as u32, source.into())?;
        }
        let key = v8::String::new(tc, "mods")?;
        natives.set(tc, key.into(), mods.into())?;

        let global = context.global(tc);
        let key = v8::String::new(tc, "__cliStart")?;
        let start = v8::Local::<v8::Function>::try_from(global.get(tc, key.into())?).ok()?;
        let run = v8::Local::<v8::Function>::try_from(start.call(tc, global.into(), &[natives.into()])?).ok()?;
        tc.perform_microtask_checkpoint();
        let command = v8::String::new(tc, command)?;
        run.call(tc, global.into(), &[command.into()])?;
        tc.perform_microtask_checkpoint();
        Some(())
    }
}

#[cfg(feature = "v8-runtime")]
pub use imp::run_console_command;

#[cfg(all(test, feature = "v8-runtime"))]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Recorder(RefCell<Vec<&'static str>>);

    impl CliHost for Recorder {
        fn docs(&self, _: &str) -> Option<String> {
            self.0.borrow_mut().push("docs");
            Some(r#"[{"_id":"a","n":1}]"#.into())
        }
        fn write(&self, _: &str, _: &str) -> Result<String, String> {
            self.0.borrow_mut().push("write");
            Err("refused".into())
        }
        fn hold(&self) {
            self.0.borrow_mut().push("hold");
        }
        fn release(&self) {
            self.0.borrow_mut().push("release");
        }
        fn env(&self, _: &str, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn call(&self, name: &str, _: &str) -> Result<String, String> {
            Ok(if name == "bots" || name == "strongholdTemplates" { "{}" } else { "null" }.into())
        }
    }

    /// A tick between the reading and the writing would be undone by the write.
    #[test]
    fn a_change_holds_the_world_from_its_reading_to_its_writing() {
        for change in ["users.update({_id:'a'},{$set:{n:2}})", "users.removeWhere({_id:'a'})", "users.bulk([{op:'update',id:'a',update:{$set:{n:2}}}])"] {
            let host = Recorder::default();
            let answer = run_console_command(&format!("storage.db.{change}"), &host);
            assert!(answer.contains("refused"), "{answer}");
            assert_eq!(*host.0.borrow(), ["hold", "docs", "write", "release"], "{change}");
        }
    }
}
