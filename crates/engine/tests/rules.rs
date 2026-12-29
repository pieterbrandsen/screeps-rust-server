//! `constants` in krebs.json. One test, as rules are set once per process.
use engine::constants::*;
use util::json::Json;

#[test]
fn a_server_sets_its_rules_for_the_simulation_and_the_players() {
    let stock = Json::parse(&constants_json()).unwrap();
    for (text, problem) in [
        (r#"{"CREEP_LIFETIME": 3000}"#, "constants.CREEP_LIFETIME: not a constant a server can set"),
        (r#"{"CARRY_CAPACITY": 1.5}"#, "constants.CARRY_CAPACITY: expected a whole number from 0 to 4294967295"),
        (r#"{"CONTROLLER_LEVELS": {"8": 1}}"#, "constants.CONTROLLER_LEVELS: no entry 8"),
        (r#"{"CONTROLLER_STRUCTURES": {"tower": {"0": 1}}}"#, "constants.CONTROLLER_STRUCTURES: tower: 0: no such entry"),
        (r#"{"CONSTRUCTION_COST": {"controller": 1}}"#, "constants.CONSTRUCTION_COST: controller: no such entry"),
    ] {
        assert_eq!(set_rules(&Json::parse(text).unwrap()), Err(problem.to_string()));
    }
    assert_eq!(Json::parse(&constants_json()).unwrap(), stock, "a refused rule changes nothing");

    let rules = r#"{"CREEP_LIFE_TIME": 3000, "LINK_LOSS_RATIO": 0, "CONTROLLER_LEVELS": {"1": 100},
        "CONTROLLER_STRUCTURES": {"tower": {"3": 6}}, "CONSTRUCTION_COST": {"tower": 50}, "BODYPART_COST": {"claim": 60}}"#;
    set_rules(&Json::parse(rules).unwrap()).unwrap();
    assert_eq!((CREEP_LIFE_TIME.get(), LINK_LOSS_RATIO.get(), CONTROLLER_LEVELS.get()[1], CONTROLLER_LEVELS.get()[2]), (3000, 0.0, Some(100), Some(45000)));
    assert_eq!((controller_structures(StructureType::Tower, 3), controller_structures(StructureType::Tower, 5)), (Some(6), Some(2)));
    assert_eq!((construction_cost(StructureType::Tower), BodyPart::Claim.cost(), BodyPart::Move.cost()), (Some(50), 60, 50));

    let players = Json::parse(&constants_json()).unwrap();
    let at = |path: &str| path.split('.').try_fold(&players, |o, k| o.get(k)).and_then(Json::as_f64);
    assert_eq!((at("CREEP_LIFE_TIME"), at("LINK_LOSS_RATIO"), at("CONTROLLER_LEVELS.1"), at("CONTROLLER_LEVELS.2")), (Some(3000.0), Some(0.0), Some(100.0), Some(45000.0)));
    assert_eq!((at("CONTROLLER_STRUCTURES.tower.3"), at("CONSTRUCTION_COST.tower"), at("BODYPART_COST.claim")), (Some(6.0), Some(50.0), Some(60.0)));
}
