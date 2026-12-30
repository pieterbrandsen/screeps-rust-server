//! Holds the documents to the code: every phase of the tick is described, and every name exists.

use std::fs;
use std::path::PathBuf;

fn read(path: &str) -> String {
    let full = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).join(path);
    fs::read_to_string(&full).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The numbers of the phases that `step` marks with a comment such as `// P3: ...`.
fn phases_of(code: &str) -> Vec<char> {
    let phase = |line: &str| {
        let mut rest = line.trim_start().strip_prefix("// P")?.chars();
        let number = rest.next().filter(char::is_ascii_digit)?;
        (rest.next() == Some(':')).then_some(number)
    };
    code.lines().filter_map(phase).collect()
}

/// Names such as `crates/engine/src/tick.rs::step` that point at nothing.
fn missing_names(document: &str) -> Vec<String> {
    let quoted = document.split('`').skip(1).step_by(2);
    let is_missing = |name: &&str| {
        let (path, item) = name.split_once("::").unwrap_or((name, ""));
        let full = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).join(path);
        let Ok(code) = fs::read_to_string(full) else { return true };
        let kinds = ["fn", "struct", "trait", "enum", "const"];
        !item.is_empty()
            && !kinds.iter().any(|kind| {
                code.match_indices(&format!("{kind} {item}"))
                    .any(|(at, found)| !code[at + found.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_'))
            })
    };
    quoted.filter(|q| q.starts_with("crates/") && q.contains(".rs")).filter(is_missing).map(String::from).collect()
}

#[test]
fn every_phase_of_the_tick_is_described() {
    let phases = phases_of(&read("crates/engine/src/tick.rs"));
    assert!(phases.len() >= 7, "the tick no longer marks its phases: {phases:?}");
    let document = read("docs/TICK.md");
    let missing: Vec<_> = phases.iter().filter(|p| !document.contains(&format!("\n## P{p}: "))).collect();
    assert!(missing.is_empty(), "docs/TICK.md has no heading for phase {missing:?}");
}

#[test]
fn the_documents_name_only_code_that_exists() {
    for path in ["docs/TICK.md", "ARCHITECTURE.md", "AGENTS.md"] {
        assert_eq!(missing_names(&read(path)), Vec::<String>::new(), "gone, but still in {path}");
    }
}

#[test]
fn a_name_that_is_gone_is_found() {
    let document = "`crates/engine/src/tick.rs::step` `crates/engine/src/tick.rs::ste` `crates/engine/src/gone.rs`";
    assert_eq!(missing_names(document), ["crates/engine/src/tick.rs::ste", "crates/engine/src/gone.rs"]);
    assert_eq!(phases_of("  // P3: rooms\n// P: no\n// Pick"), ['3']);
}
