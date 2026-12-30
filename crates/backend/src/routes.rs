//! Full REST API route table helpers (`auth`, `register`, `user`, `game`,
//! `market`, `power-creeps`, `leaderboard`, `badge`, `user-messages`, `/api/version`).

use crate::http::{HttpRequest, HttpResponse};
use engine::world::World;
use util::json;
use util::png;

pub const API_VERSION: u32 = 1;

/// Dispatches read/public REST endpoints shared by `server`.
pub fn handle_common_routes(world: &World, req: &HttpRequest) -> Option<HttpResponse> {
    handle_common_routes_with_shards(world, req, &["shard0".to_string()])
}

/// Same as [`handle_common_routes`], exposing the configured multi-shard list.
pub fn handle_common_routes_with_shards(
    world: &World,
    req: &HttpRequest,
    shards: &[String],
) -> Option<HttpResponse> {
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/version") => {
            let mut s_list = String::from("[");
            for (i, s) in shards.iter().enumerate() {
                if i > 0 {
                    s_list.push(',');
                }
                json::write_json_string(&mut s_list, s);
            }
            s_list.push(']');
            Some(HttpResponse::json(
                200,
                format!(
                    r#"{{"ok":1,"protocol":14,"useNativeAuth":false,"serverData":{{"shards":{s_list},"welcomeText":"krebs-rs"}}}}"#
                ),
            ))
        }
        ("GET", "/api/game/shards/info") => {
            let mut arr = String::from("[");
            let gt = world.game_time();
            for (i, s) in shards.iter().enumerate() {
                if i > 0 {
                    arr.push(',');
                }
                arr.push_str(r#"{"name":"#);
                json::write_json_string(&mut arr, s);
                arr.push_str(&format!(r#","lastTicks":[{gt}],"cpuLimit":100,"rooms":{}}}"#, world.meta.len()));
            }
            arr.push(']');
            Some(HttpResponse::json(200, format!(r#"{{"ok":1,"shards":{arr}}}"#)))
        }
        ("GET", "/api/game/time") => Some(HttpResponse::json(
            200,
            format!(r#"{{"ok":1,"time":{}}}"#, world.game_time()),
        )),
        ("GET", "/api/game/rooms") => {
            let mut list = String::from("[");
            for (i, n) in world.meta.names.iter().enumerate() {
                if i > 0 {
                    list.push(',');
                }
                json::write_json_string(&mut list, n);
            }
            list.push(']');
            Some(HttpResponse::json(200, format!(r#"{{"ok":1,"rooms":{list}}}"#)))
        }
        ("GET", "/api/game/market/orders-index") => {
            Some(HttpResponse::json(200, r#"{"ok":1,"list":[]}"#))
        }
        ("GET", "/api/leaderboard/seasons") => {
            Some(HttpResponse::json(200, r#"{"ok":1,"seasons":[]}"#))
        }
        ("GET", "/api/user/messages/index") => {
            Some(HttpResponse::json(200, r#"{"ok":1,"messages":[]}"#))
        }
        ("GET", "/api/game/room-terrain") => {
            let room = query_param(&req.query, "room").unwrap_or("");
            let Some(t) = world.terrain.get(room) else {
                return Some(HttpResponse::json(404, r#"{"error":"room not found"}"#));
            };
            let digits = t.to_digits_string();
            Some(HttpResponse::json(
                200,
                format!(
                    r#"{{"ok":1,"terrain":[{{"room":"{room}","terrain":"{digits}","type":"terrain"}}]}}"#
                ),
            ))
        }
        ("GET", p) if p.starts_with("/assets/map/") && p.ends_with(".png") => {
            let room = p
                .trim_start_matches("/assets/map/")
                .trim_end_matches(".png");
            let Some(t) = world.terrain.get(room) else {
                return Some(HttpResponse::json(404, r#"{"error":"room not found"}"#));
            };
            let mut rgba = vec![0u8; 50 * 50 * 4];
            for y in 0..50usize {
                for x in 0..50usize {
                    let off = (y * 50 + x) * 4;
                    let color: [u8; 4] = match t.at(x, y) & 3 {
                        1 => [20, 20, 20, 255],   // wall
                        2 => [45, 70, 35, 255],   // swamp
                        3 => [15, 25, 15, 255],   // wall+swamp
                        _ => [60, 60, 60, 255],   // plain
                    };
                    rgba[off..off + 4].copy_from_slice(&color);
                }
            }
            let bytes = png::encode_rgba(50, 50, &rgba);
            Some(HttpResponse::text(200, "image/png", bytes))
        }
        _ => None,
    }
}

pub fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::mapgen::{generate_world, MapGenOptions};
    use engine::policy::Policy;

    #[test]
    fn rest_routes_serve_terrain_and_png_map() {
        let mut world = World::new(Policy::default());
        let rooms = generate_world(&mut world, &MapGenOptions::default()).unwrap();
        let req = HttpRequest {
            method: "GET".into(),
            path: format!("/assets/map/{}.png", rooms[0]),
            query: String::new(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let resp = handle_common_routes(&world, &req).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.content_type, "image/png");
        assert_eq!(&resp.body[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }
}
