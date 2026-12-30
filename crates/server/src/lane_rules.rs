//! The rules of our own lanes, from `ucs.json`: CPU by control level, the list of players who may
//! play, and a world without the bots it came with.

use engine::db;
use engine::doc::Val;
use crate::AppState;
use engine::world::World;
use util::json::{self, Json};
use util::jsstr::JsStr;

/// The official `GCL_MULTIPLY` and `GCL_POW`.
const GCL_MULTIPLY: f64 = 1_000_000.0;
const GCL_POW: f64 = 2.4;
const WHITELIST: &str = "whitelist";
const WATCHED_SEGMENT: u8 = 98;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LaneRules {
    /// The most, the least and the step of a player's CPU, when it follows their control level.
    pub gcl_to_cpu: Option<(f64, f64, f64)>,
    /// Players from the settings file, beside the ones added on the console.
    pub whitelist: Vec<String>,
    /// Takes the bots of the seed world away, as a speedrun wants it.
    pub removes_bots: bool,
    /// A recording follows more rooms at once than a player may.
    pub any_number_of_rooms: bool,
    /// Tells a player's bot in memory segment 98 which rooms its player has open.
    pub notes_watched_rooms: bool,
}

impl LaneRules {
    pub fn read(ucs: &Json) -> Self {
        let gcl_to_cpu = ucs.get("gclToCPU").filter(|g| g.as_obj().is_some()).map(|g| {
            let num = |key: &str, or: f64| g.get(key).and_then(Json::as_f64).unwrap_or(or);
            (num("maxCPU", 300.0), num("baseCPU", 20.0), num("stepCPU", 10.0))
        });
        let names = ucs.get("whitelist").and_then(Json::as_arr).into_iter().flatten();
        Self {
            gcl_to_cpu,
            whitelist: names.filter_map(|n| n.as_str().map(String::from)).collect(),
            removes_bots: ucs.get("speedrun").and_then(Json::as_bool) == Some(true),
            any_number_of_rooms: ucs.get("recordingRooms").and_then(Json::as_bool) == Some(true),
            notes_watched_rooms: true,
        }
    }
}

/// What has to happen to a world before the server's first tick with it. A saved world keeps its bots: the
/// lane's own player is one.
pub fn at_start(rules: &LaneRules, world: &mut World, is_new: bool) {
    if rules.notes_watched_rooms {
        // Nobody has a room open yet, whatever was noted before the restart.
        for u in world.users.values_mut() {
            if u.segments.get(&WATCHED_SEGMENT).is_some_and(|s| is_watched_note(&s.to_utf8_lossy())) {
                u.set_segment(WATCHED_SEGMENT, JsStr::empty());
            }
        }
    }
    if rules.removes_bots && is_new {
        let is_bot = |id: &&String| db::extra(world, "users", id, "bot").is_some();
        let bots: Vec<String> = world.users.keys().filter(is_bot).cloned().collect();
        for id in bots {
            println!("removing the bot {}", world.users[&id].username);
            db::respawn(world, &id);
            let _ = db::write(world, "users", vec![db::Write::Remove(id)]);
        }
    }
}

/// What has to happen before every tick.
pub fn before_tick(rules: &LaneRules, world: &mut World) {
    let Some((most, least, step)) = rules.gcl_to_cpu else { return };
    for id in world.users.values().filter(|u| u.active >= 10_000).map(|u| u.id.clone()).collect::<Vec<_>>() {
        let fixed = db::extra(world, "users", &id, "fixedCPU").and_then(Val::as_f64).filter(|n| *n > 0.0);
        let Some(u) = world.users.get_mut(&id) else { continue };
        let level = (u.gcl / GCL_MULTIPLY).powf(1.0 / GCL_POW).floor() + 1.0;
        u.cpu = fixed.unwrap_or((level * step + least).min(most)) as u32;
    }
}

fn added(world: &World) -> Vec<String> {
    let list = world.custom_data.get(WHITELIST).and_then(Val::as_arr).into_iter().flatten();
    list.filter_map(|v| v.as_str().map(String::from)).collect()
}

fn store(world: &mut World, names: Vec<String>) {
    world.custom_data.insert(WHITELIST.into(), Val::Arr(names.into_iter().map(Val::str).collect()));
}

pub fn whitelist(rules: &LaneRules, world: &World) -> Vec<String> {
    let mut all = rules.whitelist.clone();
    all.extend(added(world));
    all
}

pub fn whitelist_add(world: &mut World, name: &str) {
    let mut names = added(world);
    let name = name.to_lowercase();
    if !names.contains(&name) {
        names.push(name);
        store(world, names);
    }
}

pub fn whitelist_remove(rules: &mut LaneRules, world: &mut World, name: &str) {
    rules.whitelist.retain(|n| !n.eq_ignore_ascii_case(name));
    let mut names = added(world);
    names.retain(|n| !n.eq_ignore_ascii_case(name));
    store(world, names);
}

/// Whether the list keeps this player out. Without a list everybody may play.
pub fn is_kept_out(rules: &LaneRules, world: &World, id: &str) -> bool {
    let all = whitelist(rules, world);
    let Some(u) = world.users.get(id) else { return false };
    !all.is_empty()
        && !all.iter().any(|n| n.eq_ignore_ascii_case(&u.username))
        && db::extra(world, "users", id, "bot").is_none()
}

fn is_watched_note(text: &str) -> bool {
    let Ok(note) = json::parse(text) else { return false };
    note.as_obj().is_some_and(|o| o.len() == 2)
        && note.get("r").is_some_and(|r| r.as_arr().is_some())
        && note.get("m").is_some_and(|m| m.as_bool().is_some())
}

/// Notes the rooms a client's player has open now.
pub fn note_watched(state: &mut AppState, client: u64) {
    if let Some(user) = state.broadcaster.user_of(client) {
        write_watched(state, &user);
    }
}

pub fn write_watched(state: &mut AppState, user: &str) {
    if !state.rules.notes_watched_rooms {
        return;
    }
    let (rooms, is_map_open) = state.broadcaster.watched_by(user);
    let note = if rooms.is_empty() && !is_map_open {
        String::new()
    } else {
        let rooms = Json::Arr(rooms.into_iter().map(Json::Str).collect());
        Json::Obj(vec![("r".into(), rooms), ("m".into(), Json::Bool(is_map_open))]).to_json_string()
    };
    let Some(u) = state.world.users.get_mut(user) else { return };
    let old = u.segments.get(&WATCHED_SEGMENT).map(|s| s.to_utf8_lossy()).unwrap_or_default();
    // Without a room open, only a note of ours goes away and not what the bot keeps there.
    if old != note && (!note.is_empty() || is_watched_note(&old)) {
        u.set_segment(WATCHED_SEGMENT, JsStr::from_utf8(&note));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::policy::Policy;

    fn world_with(users: &str) -> World {
        let mut world = World::new(Policy::default());
        let users = util::json::parse(users).unwrap();
        let docs = users.as_arr().unwrap().iter().map(|u| match Val::from_json(u) {
            Val::Obj(o) => db::Write::Insert(o),
            other => panic!("{other:?}"),
        });
        db::write(&mut world, "users", docs.collect()).unwrap();
        world
    }

    #[test]
    fn cpu_follows_the_control_level_unless_it_is_fixed() {
        let rules = LaneRules::read(&util::json::parse(r#"{"gclToCPU":{"maxCPU":100,"baseCPU":20,"stepCPU":10}}"#).unwrap());
        let mut world = world_with(
            r#"[{"_id":"a","username":"a","active":10000,"gcl":0},{"_id":"b","username":"b","active":10000,"gcl":1000000},
                {"_id":"c","username":"c","active":10000,"gcl":1e12},{"_id":"d","username":"d","active":10000,"fixedCPU":45},
                {"_id":"e","username":"e","active":0,"cpu":7}]"#,
        );
        before_tick(&rules, &mut world);
        assert_eq!(["a", "b", "c", "d", "e"].map(|id| world.users[id].cpu), [30, 40, 100, 45, 7]);
    }

    #[test]
    fn a_speedrun_starts_without_the_bots_of_the_seed_world() {
        let mut world = world_with(r#"[{"_id":"a","username":"a","bot":"simplebot"},{"_id":"b","username":"b"}]"#);
        at_start(&LaneRules::default(), &mut world, true);
        assert_eq!(world.users.len(), 2);
        let rules = LaneRules { removes_bots: true, ..Default::default() };
        at_start(&rules, &mut world, false);
        assert_eq!(world.users.len(), 2, "a restart keeps the lane's own bot");
        at_start(&rules, &mut world, true);
        assert_eq!(world.users.keys().collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn the_list_keeps_out_who_is_not_on_it() {
        let mut rules = LaneRules::default();
        let mut world = world_with(r#"[{"_id":"a","username":"Alice"},{"_id":"b","username":"bob"},{"_id":"c","username":"c","bot":"x"}]"#);
        assert!(!is_kept_out(&rules, &world, "b"));
        whitelist_add(&mut world, "Alice");
        assert_eq!(["a", "b", "c"].map(|id| is_kept_out(&rules, &world, id)), [false, true, false]);
        whitelist_remove(&mut rules, &mut world, "ALICE");
        assert!(whitelist(&rules, &world).is_empty());
    }
}
