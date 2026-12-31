//! The ranking lists of the game's page: who earned the most this month, and in the months before it, by upgrading
//! controllers (`world`) and by processing power (`power`). The open source server has the routes but never fills them;
//! the answers have the shape of the official game's.

use crate::client_api::{no, Answer, Ask, Refusal, INVALID};
use crate::tools_api::{briefs, object};
use engine::world::{Score, World};
use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};
use util::date::{month_name, month_of_ms};
use util::json::Json;

/// The most rows in one answer.
const PAGE_LIMIT: usize = 100;
const NOT_RANKED: Refusal = no("result not found");

/// Lets scores count for the month it really is.
pub fn follow_calendar(world: &mut World) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    world.begin_season(&month_of_ms(now));
}

/// One player's place in one month; the best is 0.
struct Place<'a> {
    user: &'a str,
    score: f64,
    rank: usize,
}

type Points = fn(&Score) -> f64;

fn points_of(mode: &str) -> Result<Points, Refusal> {
    match mode {
        "" | "world" => Ok(|score| score.control),
        "power" => Ok(|score| score.power),
        _ => Err(INVALID),
    }
}

/// Everybody who earned something in a month, the best first.
fn ranking<'a>(world: &'a World, points: Points, season: &str) -> Vec<Place<'a>> {
    let mut all: Vec<(f64, &str, &str)> = world
        .users
        .values()
        .filter_map(|u| {
            let score = if season == world.season { &u.score } else { u.past_scores.get(season)? };
            Some((points(score), u.username.as_str(), u.id.as_str())).filter(|(score, ..)| *score > 0.0)
        })
        .collect();
    all.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(b.1)));
    all.into_iter().enumerate().map(|(rank, (score, _, user))| Place { user, score, rank }).collect()
}

fn row(place: &Place, season: &str) -> Json {
    object(vec![
        ("_id", Json::Str(format!("{season}:{}", place.user))),
        ("season", Json::Str(season.into())),
        ("user", Json::Str(place.user.into())),
        ("score", Json::Num(place.score)),
        ("rank", Json::Num(place.rank as f64)),
    ])
}

/// This month and every month somebody has a score in, the newest first.
fn months(world: &World) -> Vec<&str> {
    let mut all: BTreeSet<&str> = world.users.values().flat_map(|u| u.past_scores.keys()).map(String::as_str).collect();
    all.insert(&world.season);
    all.into_iter().rev().collect()
}

pub fn seasons(world: &World) -> Json {
    let season = |month: &str| {
        let date = Json::Str(format!("{month}-01T00:00:00.000Z"));
        object(vec![("_id", Json::Str(month.into())), ("name", Json::Str(month_name(month))), ("date", date)])
    };
    object(vec![("seasons", Json::Arr(months(world).into_iter().map(season).collect()))])
}

/// `GET /api/leaderboard/list?mode=&season=&limit=&offset=`
pub fn page(ask: &Ask, world: &World) -> Answer {
    let number = |key: &str, usual: usize| match ask.query(key).as_str() {
        "" => Ok(usual),
        text => text.parse().map_err(|_| INVALID),
    };
    let (limit, offset) = (number("limit", 10)?.min(PAGE_LIMIT), number("offset", 0)?);
    let points = points_of(&ask.query("mode"))?;
    let asked = ask.query("season");
    let season = if asked.is_empty() { &world.season } else { &asked };
    let all = ranking(world, points, season);
    let shown = || all.iter().skip(offset).take(limit);
    let mut users = briefs(world, &shown().map(|place| place.user.to_string()).collect());
    for place in shown() {
        if let Some(user) = users.get_mut(place.user) {
            user.set("gcl", Json::Num(world.users[place.user].gcl));
        }
    }
    Ok(object(vec![
        ("list", Json::Arr(shown().map(|place| row(place, season)).collect())),
        ("count", Json::Num(all.len() as f64)),
        ("users", users),
    ]))
}

/// `GET /api/leaderboard/find?mode=&username=&season=`: the place in one month, or without a month in all of them.
pub fn find(ask: &Ask, world: &World) -> Answer {
    let points = points_of(&ask.query("mode"))?;
    let (name, season) = (ask.query("username"), ask.query("season"));
    let user = world.users.values().find(|u| u.username.eq_ignore_ascii_case(&name)).ok_or(NOT_RANKED)?;
    let place = |month: &str| ranking(world, points, month).iter().find(|place| place.user == user.id).map(|place| row(place, month));
    if season.is_empty() {
        return Ok(object(vec![("list", Json::Arr(months(world).into_iter().filter_map(place).collect()))]));
    }
    place(&season).ok_or(NOT_RANKED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player_api::tests::{ask, join, server};
    use crate::shared::Shared;
    use std::sync::Arc;

    fn get(state: &Arc<Shared>, path: &str) -> Json {
        let (status, answer, _) = ask(state, "GET", &format!("/api/leaderboard/{path}"), "", "");
        assert_eq!(status, 200, "{path}");
        answer
    }

    fn earn(state: &Arc<Shared>, name: &str, control: f64, power: f64) {
        let mut g = state.lock().unwrap();
        let u = g.world.users.values_mut().find(|u| u.username == name).unwrap();
        u.earn_control(control);
        u.earn_power(power);
    }

    /// The names and scores on a list, in its order.
    fn rows(answer: &Json) -> Vec<(String, f64, f64)> {
        let num = |row: &Json, key: &str| row.get(key).and_then(Json::as_f64).unwrap();
        let name = |row: &Json| {
            let id = row.get("user").and_then(Json::as_str).unwrap();
            answer.get("users").and_then(|u| u.get(id)).and_then(|u| u.get("username")).and_then(Json::as_str).unwrap().to_string()
        };
        answer.get("list").and_then(Json::as_arr).unwrap().iter().map(|row| (name(row), num(row, "score"), num(row, "rank"))).collect()
    }

    fn error(answer: &Json) -> &str {
        answer.get("error").and_then(Json::as_str).unwrap_or("")
    }

    /// Alice, Bob and Carol, who earned nothing.
    fn ranked() -> Arc<Shared> {
        let (state, _) = server();
        for name in ["Alice", "Bob", "Carol"] {
            join(&state, name);
        }
        earn(&state, "Alice", 100.0, 7.0);
        earn(&state, "Bob", 250.0, 0.0);
        state
    }

    #[test]
    fn each_list_ranks_those_who_earned_its_points() {
        let state = ranked();
        let control = get(&state, "list?mode=world&limit=20&offset=0");
        assert_eq!(rows(&control), [("Bob".into(), 250.0, 0.0), ("Alice".into(), 100.0, 1.0)]);
        assert_eq!(rows(&get(&state, "list?mode=power")), [("Alice".into(), 7.0, 0.0)]);
        let second = get(&state, "list?mode=world&limit=1&offset=1");
        assert_eq!((rows(&second), second.get("count").and_then(Json::as_f64)), (vec![("Alice".into(), 100.0, 1.0)], Some(2.0)));
        for wrong in ["list?mode=other", "list?limit=x", "list?offset=-1", "find?username=Alice&mode=other"] {
            assert_eq!(error(&get(&state, wrong)), "invalid params", "{wrong}");
        }
    }

    #[test]
    fn a_player_is_found_by_name() {
        let state = ranked();
        get(&state, "seasons");
        let season = state.lock().unwrap().world.season.clone();
        let place = get(&state, &format!("find?username=alice&mode=world&season={season}"));
        assert_eq!((place.get("rank").and_then(Json::as_f64), place.get("score").and_then(Json::as_f64)), (Some(1.0), Some(100.0)));
        let all = get(&state, "find?username=Alice&mode=power");
        assert_eq!(all.get("list").and_then(Json::as_arr).map(<[Json]>::len), Some(1));
        for name in ["Carol", "Nobody"] {
            assert_eq!(error(&get(&state, &format!("find?username={name}&season={season}"))), "result not found", "{name}");
        }
    }

    #[test]
    fn a_new_month_starts_at_nothing_and_keeps_the_one_before() {
        let state = ranked();
        state.lock().unwrap().world.season = "2026-01".into();
        assert_eq!(rows(&get(&state, "list?mode=world")), [], "the calendar moved on, also without a tick");
        earn(&state, "Alice", 5.0, 0.0);
        assert_eq!(rows(&get(&state, "list?mode=world")), [("Alice".into(), 5.0, 0.0)]);
        assert_eq!(rows(&get(&state, "list?mode=world&season=2026-01")).len(), 2);
        let answer = get(&state, "seasons");
        let names: Vec<_> = answer.get("seasons").and_then(Json::as_arr).unwrap().iter().map(|s| s.get("name").and_then(Json::as_str).unwrap()).collect();
        assert_eq!((names.len(), names[1]), (2, "January 2026"));
        let alice = state.lock().unwrap().world.users.values().find(|u| u.username == "Alice").unwrap().gcl;
        assert_eq!(alice, 105.0, "the level of the player keeps everything");
    }
}
