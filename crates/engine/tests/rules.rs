//! `constants` in the settings file. One test sets them, as they are set once for a process.
use engine::constants::*;
use util::json;

#[test]
fn a_server_changes_only_the_rules_it_names() {
    for (text, problem) in [
        (r#"{"CREEP_LIFETIME":3000}"#, "constants.CREEP_LIFETIME: not a constant that a server can change"),
        (r#"{"CREEP_LIFE_TIME":1.5}"#, "constants.CREEP_LIFE_TIME: expected a whole number from 0 to 2147483647"),
        (r#"{"CONTROLLER_LEVELS":{"8":1}}"#, "constants.CONTROLLER_LEVELS: no entry 8"),
        (r#"{"CONSTRUCTION_COST":{"controller":1}}"#, "constants.CONSTRUCTION_COST: no entry controller"),
    ] {
        assert_eq!(set_rules(&json::parse(text).unwrap()), Err(problem.to_string()));
    }
    assert_eq!((changed_rules(), CREEP_LIFE_TIME.get()), (None, 1500), "a refused rule changes nothing");

    let rules = r#"{"CREEP_LIFE_TIME":3000,"LINK_LOSS_RATIO":0,"CONTROLLER_LEVELS":{"1":100},"CONTROLLER_STRUCTURES":{"tower":{"3":6}},"CONSTRUCTION_COST":{"tower":50},"BODYPART_COST":{"claim":60},"RAMPART_HITS_MAX":{"2":7}}"#;
    set_rules(&json::parse(rules).unwrap()).unwrap();
    assert_eq!((CREEP_LIFE_TIME.get(), LINK_LOSS_RATIO.get(), CONTROLLER_LEVELS.get()[1], CONTROLLER_LEVELS.get()[2]), (3000, 0.0, 100.0, 45_000.0));
    assert_eq!((controller_structures("tower", 3), controller_structures("tower", 5)), (6, 2));
    assert_eq!((construction_cost("tower"), bodypart_cost("claim"), bodypart_cost("move")), (Some(50.0), Some(60.0), Some(50.0)));
    assert_eq!((rampart_hits_max(2), rampart_hits_max(3)), (7.0, 1_000_000.0));
    assert_eq!(changed_rules(), Some(rules));
}

/// A rule nobody reads would only look changed.
#[test]
fn the_engine_reads_every_rule_it_lets_a_server_change() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let rules = std::fs::read_to_string(src.join("constants.rs")).unwrap();
    let (mut code, mut folders) = (rules.clone(), vec![src]);
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
            if entry.is_dir() {
                folders.push(entry);
            } else if !entry.ends_with("constants.rs") {
                code += &std::fs::read_to_string(entry).unwrap();
            }
        }
    }
    // The server reads the first when a player places a spawn, the game's API in a bot the others.
    let elsewhere = ["SPAWN_ENERGY_START", "MAX_CONSTRUCTION_SITES", "OBSERVER_RANGE"];
    let names = rules.split("pub static ").skip(1).map(|rest| rest.split(':').next().unwrap());
    let unread: Vec<_> = names
        .filter(|n| !elsewhere.contains(n) && !code.contains(&format!("{n}.get()")) && !code.contains(&format!("{n}.get_ref()")))
        .collect();
    assert!(unread.is_empty(), "{unread:?}");
}
