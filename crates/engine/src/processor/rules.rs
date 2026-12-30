//! The official game's tables (`@screeps/common/lib/constants.js`): boosts, reactions, commodities
//! and powers. `rules.json` is written by `tools/oracle/tables.js`.

use std::sync::OnceLock;
use util::json::{self, Json};

fn tables() -> &'static Json {
    static TABLES: OnceLock<Json> = OnceLock::new();
    TABLES.get_or_init(|| json::parse(include_str!("rules.json")).expect("rules.json is valid"))
}

fn table(name: &str) -> &'static Json {
    tables().get(name).unwrap_or(&Json::Null)
}

/// How many times stronger a boosted part does `action`, when the boost touches that action.
pub fn boost(part: &str, boost: &str, action: &str) -> Option<f64> {
    table("BOOSTS").get(part)?.get(boost)?.get(action)?.as_f64()
}

pub fn can_boost(part: &str, boost: &str) -> bool {
    table("BOOSTS").get(part).and_then(|t| t.get(boost)).is_some()
}

fn is_listed(table_name: &str, resource: &str) -> bool {
    table(table_name).as_arr().is_some_and(|all| all.iter().any(|r| r.as_str() == Some(resource)))
}

pub fn is_resource(resource: &str) -> bool {
    resource == "energy" || is_listed("RESOURCES_ALL", resource)
}

/// Resources that belong to the player rather than to a terminal.
pub fn is_intershard(resource: &str) -> bool {
    is_listed("INTERSHARD_RESOURCES", resource)
}

pub fn resources() -> impl Iterator<Item = &'static str> {
    table("RESOURCES_ALL").as_arr().into_iter().flatten().filter_map(|r| r.as_str())
}

pub fn reaction(first: &str, second: &str) -> Option<&'static str> {
    table("REACTIONS").get(first)?.get(second)?.as_str()
}

/// Every pair of reagents that makes `product`, in the order of the official table.
pub fn reagents(product: &str) -> Vec<(&'static str, &'static str)> {
    let mut pairs = Vec::new();
    for (first, seconds) in table("REACTIONS").as_obj().into_iter().flatten() {
        for (second, made) in seconds.as_obj().into_iter().flatten() {
            if made.as_str() == Some(product) {
                pairs.push((first.as_str(), second.as_str()));
            }
        }
    }
    pairs
}

pub fn reaction_time(product: &str) -> f64 {
    table("REACTION_TIME").get(product).and_then(|t| t.as_f64()).unwrap_or(0.0)
}

/// Lab time spent on a compound, counted down to the base minerals.
pub fn total_reaction_time(product: &str) -> f64 {
    let own = reaction_time(product);
    match reagents(product).last() {
        Some((first, second)) if own > 0.0 => own + total_reaction_time(first) + total_reaction_time(second),
        _ => 0.0,
    }
}

pub struct Commodity {
    pub level: f64,
    pub amount: f64,
    pub cooldown: f64,
    pub components: Vec<(&'static str, f64)>,
}

pub fn commodity(resource: &str) -> Option<Commodity> {
    let c = table("COMMODITIES").get(resource)?;
    let field = |k: &str| c.get(k).and_then(|v| v.as_f64()).filter(|v| *v > 0.0);
    let parts = c.get("components").and_then(|p| p.as_obj()).into_iter().flatten();
    Some(Commodity {
        level: field("level").unwrap_or(0.0),
        amount: field("amount").unwrap_or(1.0),
        cooldown: field("cooldown").unwrap_or(0.0),
        components: parts.filter_map(|(k, v)| Some((k.as_str(), v.as_f64()?))).collect(),
    })
}

/// A field of a power's rules, for the level of the power where it differs per level.
pub fn power(power: u32, field: &str, level: f64) -> Option<f64> {
    match table("POWER_INFO").get(&power.to_string())?.get(field)? {
        Json::Arr(by_level) => by_level.get((level - 1.0).max(0.0) as usize)?.as_f64(),
        one => one.as_f64(),
    }
}

pub fn is_power(power_id: u32) -> bool {
    table("POWER_INFO").get(&power_id.to_string()).is_some()
}

pub fn power_class(power_id: u32) -> Option<&'static str> {
    table("POWER_INFO").get(&power_id.to_string())?.get("className")?.as_str()
}

pub fn ruin_decay(structure: &str) -> Option<f64> {
    table("RUIN_DECAY_STRUCTURES").get(structure)?.as_f64()
}

pub fn mineral_density(density: f64) -> f64 {
    table("MINERAL_DENSITY").get(&(density as u32).to_string()).and_then(|v| v.as_f64()).unwrap_or(0.0)
}

/// One object of a stronghold, seen from its core.
pub struct Part {
    pub kind: &'static str,
    pub dx: i32,
    pub dy: i32,
}

pub struct Stronghold {
    pub level: usize,
    pub behavior: &'static str,
    pub reward_level: usize,
    pub structures: Vec<Part>,
}

pub fn stronghold_names() -> Vec<&'static str> {
    table("STRONGHOLDS").as_obj().into_iter().flatten().map(|(name, _)| name.as_str()).collect()
}

pub fn stronghold(name: &str) -> Option<Stronghold> {
    let plan = table("STRONGHOLDS").get(name)?;
    let number = |o: &Json, key: &str| o.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
    let structures = plan.get("structures")?.as_arr()?;
    let core = structures.iter().find(|o| o.get("level").is_some())?;
    let part = |o: &'static Json| {
        Some(Part { kind: o.get("type")?.as_str()?, dx: number(o, "dx") as i32, dy: number(o, "dy") as i32 })
    };
    Some(Stronghold {
        level: number(core, "level") as usize,
        behavior: core.get("strongholdBehavior")?.as_str()?,
        reward_level: number(plan, "rewardLevel") as usize,
        structures: structures.iter().filter_map(part).collect(),
    })
}

/// Goods with what one of them counts for, and how much there is to be had of them together.
pub type Rewards = (Vec<(&'static str, f64)>, f64);

fn numbers(name: &str) -> Vec<f64> {
    table(name).as_arr().into_iter().flatten().filter_map(|v| v.as_f64()).collect()
}

pub fn deposit_types() -> Vec<&'static str> {
    table("STRONGHOLD_CORE_REWARDS").as_obj().into_iter().flatten().map(|(name, _)| name.as_str()).collect()
}

pub fn core_rewards(deposit_type: &str, level: usize) -> Option<Rewards> {
    let goods = table("STRONGHOLD_CORE_REWARDS").get(deposit_type)?.as_arr()?;
    let goods = goods.iter().filter_map(|r| r.as_str()).zip(numbers("STRONGHOLD_CORE_DENSITIES")).take(level + 1);
    Some((goods.collect(), *numbers("STRONGHOLD_CORE_AMOUNTS").get(level)?))
}

pub fn container_rewards(level: usize) -> Rewards {
    let goods = table("STRONGHOLD_CONTAINER_REWARDS").as_obj().into_iter().flatten();
    let goods = goods.filter_map(|(name, worth)| Some((name.as_str(), worth.as_f64()?))).collect();
    (goods, numbers("STRONGHOLD_CONTAINER_AMOUNTS").get(level).copied().unwrap_or(0.0))
}

/// The density for a throw of the dice between 0 and 1.
pub fn density_for(dice: f64) -> f64 {
    for density in 1..=4u32 {
        let up_to = table("MINERAL_DENSITY_PROBABILITY").get(&density.to_string()).and_then(|v| v.as_f64());
        if up_to.is_some_and(|p| dice <= p) {
            return density as f64;
        }
    }
    4.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_answer_as_the_official_constants_do() {
        assert_eq!(boost("work", "XUHO2", "harvest"), Some(7.0));
        assert_eq!(boost("work", "XUHO2", "build"), None);
        assert_eq!(reaction("H", "O"), Some("OH"));
        assert_eq!(reagents("OH"), [("H", "O"), ("O", "H")]);
        assert_eq!(total_reaction_time("H"), 0.0);
        assert_eq!(total_reaction_time("UH2O"), reaction_time("UH2O") + reaction_time("UH") + reaction_time("OH"));
        assert_eq!(power(PWR_FACTORY, "duration", 1.0), Some(1000.0));
        assert!(is_resource("energy") && is_resource("ops") && !is_resource("gold"));
    }

    const PWR_FACTORY: u32 = crate::constants::PWR_OPERATE_FACTORY;
}
