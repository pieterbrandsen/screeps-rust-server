//! Picks what runs a player's tick: their own JavaScript, or a bot built into the server.

use engine::runner::{RunJob, RunOutput};
use engine::world::World;
use runtime::native_starter::StarterNativeBot;
use runtime::{BotRunner, NativeBotRunner};

/// The runner mode of a player who is played by the built-in starter bot.
#[cfg_attr(not(feature = "v8-runtime"), allow(dead_code))]
const STARTER_MODE: &str = "native:starter";

#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "v8-runtime"), allow(dead_code))]
pub struct BotsConfig {
    /// The game's own JavaScript, made by `tools/bundle-api.js`.
    pub api_bundle: String,
    pub timeout_ms: u64,
    pub heap_mb: usize,
    pub semi_space_mb: Option<usize>,
}

impl Default for BotsConfig {
    fn default() -> Self {
        Self {
            api_bundle: std::env::var("KREBS_API_BUNDLE")
                .unwrap_or_else(|_| "crates/runtime/js/api_bundle.js".into()),
            timeout_ms: 1500,
            heap_mb: 256,
            semi_space_mb: None,
        }
    }
}

pub struct Bots {
    #[cfg(feature = "v8-runtime")]
    js: runtime::js_host::JsHost,
}

impl Bots {
    #[cfg(feature = "v8-runtime")]
    pub fn new(cfg: &BotsConfig, shard_name: &str) -> Result<Self, String> {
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
            timeout: std::time::Duration::from_millis(cfg.timeout_ms),
            heap_limit_mb: cfg.heap_mb,
            semi_space_mb: cfg.semi_space_mb,
        });
        js.check().map_err(|e| format!("no bot can run with {}: {e}", cfg.api_bundle))?;
        Ok(Self { js })
    }

    #[cfg(not(feature = "v8-runtime"))]
    pub fn new(_cfg: &BotsConfig, _shard_name: &str) -> Result<Self, String> {
        eprintln!("warning: built without v8-runtime, so every player is played by the starter bot");
        Ok(Self {})
    }

    /// `places` are those of which somebody wants to see what the player draws.
    #[cfg_attr(not(feature = "v8-runtime"), allow(unused_variables))]
    pub fn run(&self, world: &World, job: &RunJob, places: &[String]) -> RunOutput {
        #[cfg(feature = "v8-runtime")]
        if job.runner_mode != STARTER_MODE {
            return self.js.run(world, job, places);
        }
        NativeBotRunner::new(StarterNativeBot).run(world, job)
    }

    /// Ends a player's bot, which starts afresh in the next tick.
    pub fn restart(&self, _user: &str) {
        #[cfg(feature = "v8-runtime")]
        self.js.restart(_user);
    }

    pub fn forget_missing(&self, _world: &World) {
        #[cfg(feature = "v8-runtime")]
        self.js.forget_missing(_world);
    }
}
