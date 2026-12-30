//! Server configuration (`krebs.json` + companion `<data>/ucs.json`) and CLI arg helpers.

#[derive(Clone, Debug)]
pub struct KrebsConfig {
    pub http_host: String,
    pub http_port: u16,
    pub cli_cfg: backend::cli::CliConfig,
    pub data_dir: Option<String>,
    pub world_original: Option<String>,
    pub history_chunk_size: u64,
    pub history_keep_ticks: u64,
    pub disabled_cronjobs: Vec<String>,
    pub tick_rate_ms: u64,
    pub runner_threads: usize,
    pub shard_name: Option<String>,
    pub client_dir: Option<String>,
}

impl Default for KrebsConfig {
    fn default() -> Self {
        Self {
            http_host: "127.0.0.1".into(),
            http_port: 21025,
            cli_cfg: backend::cli::CliConfig::default(),
            data_dir: None,
            world_original: None,
            history_chunk_size: 20,
            history_keep_ticks: 100_000,
            disabled_cronjobs: Vec::new(),
            tick_rate_ms: 100,
            runner_threads: util::sys::physical_cores(),
            shard_name: None,
            client_dir: None,
        }
    }
}


pub fn load_krebs_config(path: &std::path::Path) -> Result<KrebsConfig, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("read config {}: {e}", path.display()))?;
    let root = util::json::parse(&raw)
        .map_err(|e| format!("parse config {}: {e}", path.display()))?;
    let mut cfg = KrebsConfig::default();

    if let Some(http) = root.get("http") {
        if let Some(h) = http.get("host").and_then(|v| v.as_str()) {
            cfg.http_host = h.to_string();
        }
        if let Some(p) = http.get("port").and_then(|v| v.as_f64()) {
            cfg.http_port = p as u16;
        }
    }
    if let Some(cli) = root.get("cli") {
        if let Some(p) = cli.get("port").and_then(|v| v.as_f64()) {
            cfg.cli_cfg.port = p as u16;
        }
        if let Some(c) = cli.get("container").and_then(|v| v.as_bool()) {
            cfg.cli_cfg.container = c;
        }
        if let Some(h) = cli.get("http").and_then(|v| v.as_bool()) {
            cfg.cli_cfg.http_enabled = h;
        }
    }
    if let Some(d) = root.get("data").and_then(|v| v.as_str()) {
        cfg.data_dir = Some(d.to_string());
    }
    if let Some(orig) = root
        .get("world")
        .and_then(|w| w.get("original"))
        .and_then(|v| v.as_str())
    {
        cfg.world_original = Some(orig.to_string());
    }
    if let Some(eng) = root.get("engine") {
        if let Some(cs) = eng.get("historyChunkSize").and_then(|v| v.as_f64()) {
            if cs >= 1.0 {
                cfg.history_chunk_size = cs as u64;
            }
        }
        if let Some(tr) = eng.get("tickRateMs").and_then(|v| v.as_f64()) {
            if tr >= 0.0 {
                cfg.tick_rate_ms = tr as u64;
            }
        }
        if let Some(arr) = eng.get("disabledCronjobs").and_then(|v| v.as_arr()) {
            cfg.disabled_cronjobs = arr
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
        }
    }
    if let Some(threads) = root
        .get("runner")
        .and_then(|r| r.get("threads"))
        .and_then(|v| v.as_f64())
    {
        if threads >= 1.0 {
            cfg.runner_threads = threads as usize;
        }
    }

    // Load companion `<data>/ucs.json` when present (shard name, history retention, clientDir).
    if let Some(data_dir) = &cfg.data_dir {
        let ucs_path = std::path::Path::new(data_dir).join("ucs.json");
        if let Ok(ucs_raw) = std::fs::read_to_string(&ucs_path) {
            if let Ok(ucs) = util::json::parse(&ucs_raw) {
                if let Some(sn) = ucs.get("shardName").and_then(|v| v.as_str()) {
                    cfg.shard_name = Some(sn.to_string());
                }
                if let Some(cd) = ucs.get("clientDir").and_then(|v| v.as_str()) {
                    cfg.client_dir = Some(cd.to_string());
                }
                if let Some(hist) = ucs.get("history") {
                    if let Some(cs) = hist.get("chunkSize").and_then(|v| v.as_f64()) {
                        if cs >= 1.0 {
                            cfg.history_chunk_size = cs as u64;
                        }
                    }
                    if let Some(kt) = hist.get("keepTicks").and_then(|v| v.as_f64()) {
                        if kt >= 1.0 {
                            cfg.history_keep_ticks = kt as u64;
                        }
                    }
                }
            }
        }
    }
    Ok(cfg)
}


pub fn parse_dims(s: &str) -> (u32, u32) {
    if let Some((a, b)) = s.split_once('x').or_else(|| s.split_once('X')) {
        (a.parse().unwrap_or(2), b.parse().unwrap_or(2))
    } else {
        (2, 2)
    }
}


pub fn arg_val<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let mut i = 0;
    while i + 1 < args.len() {
        if args[i] == flag {
            return Some(args[i + 1].as_str());
        }
        i += 1;
    }
    None
}


pub fn parse_shards(s: Option<&str>) -> Vec<String> {
    match s {
        Some(raw) => {
            let list: Vec<String> = raw
                .split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect();
            if list.is_empty() {
                vec!["shard0".to_string()]
            } else {
                list
            }
        }
        None => vec!["shard0".to_string()],
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_krebs_lane_config_and_handles_cli_commands() {
        let dir = std::env::temp_dir().join(format!("krebs_cfg_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("krebs.json");
        std::fs::write(
            &cfg_path,
            r#"{
                "http": {"host": "0.0.0.0", "port": 21025},
                "cli": {"host": "0.0.0.0", "port": 21026, "http": true, "container": true},
                "data": "/nonexistent_test_data",
                "world": {"original": "/krebs/seed-db.json"},
                "engine": {"historyChunkSize": 100, "disabledCronjobs": ["genInvaders"], "tickRateMs": 0},
                "runner": {"threads": 4}
            }"#,
        )
        .unwrap();
        let cfg = load_krebs_config(&cfg_path).unwrap();
        assert_eq!(cfg.http_host, "0.0.0.0");
        assert_eq!(cfg.http_port, 21025);
        assert!(cfg.cli_cfg.http_enabled);
        assert!(cfg.cli_cfg.container);
        assert_eq!(cfg.cli_cfg.bind_addr(), ("0.0.0.0", 21026));
        assert_eq!(cfg.history_chunk_size, 100);
        assert_eq!(cfg.disabled_cronjobs, vec!["genInvaders"]);
        assert_eq!(cfg.tick_rate_ms, 0);
        assert_eq!(cfg.runner_threads, 4);
        assert_eq!(cfg.world_original.as_deref(), Some("/krebs/seed-db.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
