//! Picks what runs a player's tick: their own JavaScript, or a bot built into the server.

use engine::runner::{RunJob, RunOutput};
use engine::world::World;
use runtime::native_host::{NativeHost, NATIVE_MODE};
use runtime::{native_starter, NativeBotKind};
use std::collections::HashMap;
use std::time::Duration;

#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "v8-runtime"), allow(dead_code))]
pub struct BotsConfig {
    /// The game's own JavaScript, made by `tools/bundle-api.js`.
    pub api_bundle: String,
    pub timeout_ms: u64,
    pub heap_mb: usize,
    pub semi_space_mb: Option<usize>,
    /// The players who are played by a Rust bot, each with the name of that bot.
    pub native: HashMap<String, String>,
}

impl Default for BotsConfig {
    fn default() -> Self {
        Self {
            api_bundle: std::env::var("KREBS_API_BUNDLE")
                .unwrap_or_else(|_| "crates/runtime/js/api_bundle.js".into()),
            timeout_ms: 1500,
            heap_mb: 256,
            semi_space_mb: None,
            native: HashMap::new(),
        }
    }
}

pub struct Bots {
    native: NativeHost,
    /// The mode of each player in `runner.nativeBots`, by their username.
    native_modes: HashMap<String, String>,
    #[cfg(feature = "v8-runtime")]
    js: runtime::js_host::JsHost,
}

impl Bots {
    /// `kinds` are the Rust bots that came with this program.
    pub fn new(cfg: &BotsConfig, shard_name: &str, kinds: Vec<NativeBotKind>) -> Result<Self, String> {
        let native = NativeHost::new(kinds.into_iter().chain([native_starter::kind()]), Duration::from_millis(cfg.timeout_ms))?;
        for (player, bot) in &cfg.native {
            let known = native.names();
            if !known.contains(&bot.as_str()) {
                return Err(format!("runner.nativeBots.{player}: this server has no bot called {bot}, only {}", known.join(", ")));
            }
        }
        let native_modes = cfg.native.iter().map(|(player, bot)| (player.clone(), format!("{NATIVE_MODE}{bot}"))).collect();
        #[cfg(feature = "v8-runtime")]
        return Ok(Self { native, native_modes, js: Self::js_host(cfg, shard_name)? });
        #[cfg(not(feature = "v8-runtime"))]
        {
            let _ = shard_name;
            eprintln!("warning: built without v8-runtime, so the starter bot plays for everyone who is not in runner.nativeBots");
            Ok(Self { native, native_modes })
        }
    }

    #[cfg(feature = "v8-runtime")]
    fn js_host(cfg: &BotsConfig, shard_name: &str) -> Result<runtime::js_host::JsHost, String> {
        let mut bundle = std::fs::read_to_string(&cfg.api_bundle).map_err(|e| {
            format!(
                "cannot read {}: {e}. Make it with tools/bundle-api.js and name it in runner.apiBundle or KREBS_API_BUNDLE",
                cfg.api_bundle
            )
        })?;
        if let Some(rules) = engine::constants::changed_rules() {
            if !bundle.contains("__krebs_rules") {
                return Err(format!("{} knows no changed constants, make it again with tools/bundle-api.js", cfg.api_bundle));
            }
            bundle.insert_str(0, &format!("globalThis.__krebs_rules = {rules};\n"));
        }
        let js = runtime::js_host::JsHost::new(runtime::js_host::JsHostConfig {
            program: std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?,
            api_bundle: bundle.into(),
            shard_name: shard_name.to_string(),
            timeout: Duration::from_millis(cfg.timeout_ms),
            heap_limit_mb: cfg.heap_mb,
            semi_space_mb: cfg.semi_space_mb,
        });
        js.check().map_err(|e| format!("no bot can run with {}: {e}", cfg.api_bundle))?;
        Ok(js)
    }

    /// The settings decide who is played by a Rust bot. A player who is no longer in them goes on with their own code.
    pub fn before_tick(&self, world: &mut World) {
        for user in world.users.values_mut() {
            match self.native_modes.get(&user.username) {
                Some(mode) if *mode != user.runner_mode => user.runner_mode = mode.clone(),
                None if user.runner_mode.starts_with(NATIVE_MODE) => user.runner_mode = "strict".into(),
                _ => {}
            }
        }
    }

    /// `places` are those of which somebody wants to see what the player draws.
    pub fn run(&self, world: &World, job: &RunJob, places: &[String]) -> RunOutput {
        if let Some(bot) = job.runner_mode.strip_prefix(NATIVE_MODE) {
            return self.native.run(bot, world, job, places);
        }
        #[cfg(feature = "v8-runtime")]
        return self.js.run(world, job, places);
        #[cfg(not(feature = "v8-runtime"))]
        self.native.run(native_starter::NAME, world, job, places)
    }

    /// Ends a player's bot, which starts afresh in the next tick.
    pub fn restart(&self, user: &str) {
        self.native.restart(user);
        #[cfg(feature = "v8-runtime")]
        self.js.restart(user);
    }

    pub fn forget_missing(&self, world: &World) {
        self.native.forget_missing(world);
        #[cfg(feature = "v8-runtime")]
        self.js.forget_missing(world);
    }
}
