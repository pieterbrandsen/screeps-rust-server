//! Per-isolate unchanged-document reuse tracker (`Strict` exclusions + `docsOff()` bailout).

use engine::doc::DocRef;
use std::collections::HashSet;

pub const STRICT_EXCLUDED_TYPES: &[&str] = &[
    "creep",
    "powerCreep",
    "spawn",
    "invaderCore",
    "tombstone",
];

#[derive(Default, Debug)]
pub struct DocReuseState {
    disabled: bool,
    seen: HashSet<String>,
}

impl DocReuseState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn docs_off(&mut self) {
        self.disabled = true;
        self.seen.clear();
    }

    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    pub fn can_reuse(&self, doc: &DocRef, fast_js: bool) -> bool {
        if self.disabled {
            return false;
        }
        let Some(id) = doc.id() else { return false };
        if !self.seen.contains(id) {
            return false;
        }
        if fast_js {
            return true;
        }
        if doc.get("effects").is_some() {
            return false;
        }
        if let Some(t) = doc.get("type").and_then(|v| v.as_str()) {
            return !STRICT_EXCLUDED_TYPES.contains(&t);
        }
        false
    }

    pub fn mark_seen(&mut self, id: String) {
        if !self.disabled {
            self.seen.insert(id);
        }
    }
}
