//! JS mod manifest discovery (`<data>/mods/<name>/mod.json` for `game.js`, `server.js`, `intentTypes`).

use std::fs;
use std::path::{Path, PathBuf};
use util::json;

#[derive(Clone, Debug)]
pub struct JsModManifest {
    pub name: String,
    pub version: String,
    pub dependencies: Vec<String>,
    pub game_js: Option<PathBuf>,
    pub server_js: Option<PathBuf>,
    pub intent_types: Vec<String>,
}

/// Discovers JS mods under `<data>/mods/<name>/mod.json`, sorted deterministically by name.
pub fn discover_js_mods(data_dir: &Path) -> Result<Vec<JsModManifest>, String> {
    let mods_dir = data_dir.join("mods");
    if !mods_dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<_> = fs::read_dir(&mods_dir)
        .map_err(|e| format!("read mods dir: {e}"))?
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .collect();
    entries.sort_by_key(|e| e.file_name());

    let mut out = Vec::new();
    for ent in entries {
        let dir = ent.path();
        let manifest_path = dir.join("mod.json");
        if !manifest_path.exists() {
            continue;
        }
        let raw = fs::read_to_string(&manifest_path)
            .map_err(|e| format!("read {}: {e}", manifest_path.display()))?;
        let j = json::parse(&raw)
            .map_err(|e| format!("parse {}: {e}", manifest_path.display()))?;
        let name = j
            .get("name")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| ent.file_name().to_string_lossy().into_owned());
        let version = j
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("0.0.0")
            .to_string();
        let dependencies = j
            .get("dependencies")
            .and_then(|v| v.as_arr())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let game_js = j.get("game").and_then(|v| v.as_str()).map(|p| dir.join(p));
        let server_js = j.get("server").and_then(|v| v.as_str()).map(|p| dir.join(p));
        let intent_types = j
            .get("intentTypes")
            .and_then(|v| v.as_obj())
            .map(|o| o.iter().map(|(k, _)| k.clone()).collect())
            .unwrap_or_default();
        out.push(JsModManifest {
            name,
            version,
            dependencies,
            game_js,
            server_js,
            intent_types,
        });
    }
    Ok(out)
}
