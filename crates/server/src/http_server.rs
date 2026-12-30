//! HTTP/1.1, SockJS, WebSocket, and static `clientDir` handler.

use crate::cli_server::eval_cli_command;
use crate::AppState;
use backend::auth;
use backend::broadcaster::Subscriber;
use backend::http::{read_request, HttpRequest, HttpResponse};
use backend::sockjs;
use backend::ws::{self, WsFrame};
use engine::atom;
use engine::doc::{Doc, Obj, Val};
use engine::world::{RoomSnapshot, UserState};
use std::collections::HashSet;
use std::io::{BufReader, Write};
use std::net::TcpStream;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub fn serve_client_static(client_dir: &str, req_path: &str) -> Option<HttpResponse> {
    if req_path.starts_with("/api/") || req_path.starts_with("/socket/") || req_path.starts_with("/assets/") {
        return None;
    }
    let rel = req_path.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    if rel.contains("..") || rel.contains('\\') {
        return Some(HttpResponse::text(403, "text/plain", "forbidden"));
    }
    let full = std::path::Path::new(client_dir).join(rel);
    let data = std::fs::read(&full).ok()?;
    let ctype = match full.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    };
    Some(HttpResponse::text(200, ctype, data))
}


pub fn handle_conn(mut stream: TcpStream, state: Arc<Mutex<AppState>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let mut reader = BufReader::new(&mut stream);
    let req = match read_request(&mut reader) {
        Ok(Some(r)) => r,
        _ => return,
    };
    drop(reader);

    if req.is_websocket_upgrade() {
        let Some(key) = req.header("sec-websocket-key").map(String::from) else {
            return;
        };
        if ws::write_handshake(&mut stream, &key).is_err() {
            return;
        }
        let is_sockjs = req.path.contains("/socket/") && !req.path.ends_with("/socket/websocket");
        if is_sockjs {
            let _ = ws::write_text(&mut stream, "o");
        }
        let (tx, rx) = channel::<String>();
        let sub_id = {
            let mut g = state.lock().unwrap();
            let id = g.next_sub_id;
            g.next_sub_id += 1;
            g.broadcaster.add_subscriber(Subscriber {
                id,
                user_id: None,
                rooms: HashSet::new(),
                tx,
            });
            id
        };
        let mut writer = stream.try_clone().expect("clone ws stream");
        let w_handle = thread::spawn(move || {
            while let Ok(msg) = rx.recv() {
                let frame = if is_sockjs {
                    sockjs::frame_array_msg(&msg)
                } else {
                    msg
                };
                if ws::write_text(&mut writer, &frame).is_err() {
                    break;
                }
            }
        });
        while let Ok(Some(frame)) = ws::read_frame(&mut stream) {
            match frame {
                WsFrame::Close => break,
                WsFrame::Ping(p) => {
                    let _ = ws::write_frame(&mut stream, 0x0a, &p);
                }
                WsFrame::Text(t) => {
                    let _ = t;
                }
                _ => {}
            }
        }
        state.lock().unwrap().broadcaster.remove_subscriber(sub_id);
        let _ = w_handle.join();
        return;
    }

    let resp = route_http(&req, &state);
    let _ = resp.write_to(&mut stream, false);
    let _ = stream.flush();
}

fn route_http(req: &HttpRequest, state: &Arc<Mutex<AppState>>) -> HttpResponse {
    if req.method == "OPTIONS" {
        return HttpResponse::empty(204);
    }
    if req.path == "/greeting" || req.path == "/cli" {
        let cli_cfg = state.lock().unwrap().cli_cfg.clone();
        return backend::cli::handle_http_cli(&cli_cfg, req, |cmd| eval_cli_command(state, cmd));
    }
    if req.path == "/socket/info" {
        return HttpResponse::json(200, sockjs::info_json());
    }
    if let Some(resp) = {
        let g = state.lock().unwrap();
        backend::routes::handle_common_routes_with_shards(&g.world, req, &g.shards)
    } {
        return resp;
    }
    let body_json = std::str::from_utf8(&req.body)
        .ok()
        .and_then(|s| util::json::parse(s).ok());

    match req.path.as_str() {
        "/api/version" => HttpResponse::json(
            200,
            r#"{"ok":1,"protocol":14,"useNativeAuth":false,"serverData":{"shards":["shard0"],"welcomeText":"krebs-rs"}}"#,
        ),
        "/api/game/time" => {
            let gt = state.lock().unwrap().world.game_time();
            HttpResponse::json(200, format!(r#"{{"ok":1,"time":{gt}}}"#))
        }
        "/api/game/rooms" => {
            let names: Vec<String> = state.lock().unwrap().world.meta.names.clone();
            let list = names
                .iter()
                .map(|n| format!(r#""{n}""#))
                .collect::<Vec<_>>()
                .join(",");
            HttpResponse::json(200, format!(r#"{{"ok":1,"rooms":[{list}]}}"#))
        }
        "/api/register/submit" => {
            let Some(j) = body_json else {
                return HttpResponse::json(400, r#"{"error":"invalid json"}"#);
            };
            let username = j.get("username").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let password = j.get("password").and_then(|v| v.as_str()).unwrap_or("");
            if username.is_empty() || password.is_empty() {
                return HttpResponse::json(400, r#"{"error":"missing username or password"}"#);
            }
            let mut g = state.lock().unwrap();
            let uid = g.world.ids.next_id().to_string();
            let now = g.world.policy.vclock.now_ms();
            let mut user = UserState::new(uid.clone(), username, 20, now);
            user.auth.password_salt = Some(uid.clone());
            user.auth.password_algo = Some("pbkdf2-sha256".into());
            user.auth.password_hash = Some(auth::hash_password_sha256(password, &uid, 4096));
            g.world.users.insert(uid.clone(), user);
            let tok = auth::issue_token(&g.secret, &uid, now / 1000);
            HttpResponse::json(200, format!(r#"{{"ok":1,"token":"{tok}"}}"#))
        }
        "/api/auth/signin" => {
            let Some(j) = body_json else {
                return HttpResponse::json(400, r#"{"error":"invalid json"}"#);
            };
            let email = j.get("email").and_then(|v| v.as_str()).unwrap_or("");
            let password = j.get("password").and_then(|v| v.as_str()).unwrap_or("");
            let g = state.lock().unwrap();
            let found = g
                .world
                .users
                .values()
                .find(|u| u.username == email || u.email.as_deref() == Some(email));
            if let Some(u) = found {
                if let (Some(salt), Some(algo), Some(hash)) = (
                    u.auth.password_salt.as_deref(),
                    u.auth.password_algo.as_deref(),
                    u.auth.password_hash.as_deref(),
                ) {
                    if auth::verify_password(password, salt, algo, hash, 4096) {
                        let tok = auth::issue_token(
                            &g.secret,
                            &u.id,
                            g.world.policy.vclock.now_ms() / 1000,
                        );
                        return HttpResponse::json(200, format!(r#"{{"ok":1,"token":"{tok}"}}"#));
                    }
                }
            }
            HttpResponse::json(401, r#"{"error":"invalid credentials"}"#)
        }
        "/api/game/place-spawn" => {
            let Some(j) = body_json else {
                return HttpResponse::json(400, r#"{"error":"invalid json"}"#);
            };
            let room = j.get("room").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let x = j.get("x").and_then(|v| v.as_f64()).unwrap_or(25.0);
            let y = j.get("y").and_then(|v| v.as_f64()).unwrap_or(25.0);
            let name = j.get("name").and_then(|v| v.as_str()).unwrap_or("Spawn1").to_string();
            let mut g = state.lock().unwrap();
            let Some(uid) = g.world.users.keys().next().cloned() else {
                return HttpResponse::json(401, r#"{"error":"no user"}"#);
            };
            let Some(prev) = g.world.rooms.get(&room).cloned() else {
                return HttpResponse::json(404, r#"{"error":"room not found"}"#);
            };
            let mut docs = prev.objects.clone();
            for d in &mut docs {
                if d.get("type").and_then(Val::as_str) == Some("controller") {
                    let mut o = d.obj.clone();
                    o.set(atom!("user"), Val::str(uid.as_str()));
                    o.set(atom!("level"), Val::Num(1.0));
                    o.set(atom!("progress"), Val::Num(0.0));
                    o.set(atom!("downgradeTime"), Val::Num(20_000.0));
                    *d = Doc::new(d.seq, o);
                }
            }
            let sid = g.world.ids.next_id();
            let sseq = g.world.ids.next_seq();
            let mut sp = Obj::new();
            sp.set(atom!("_id"), Val::str(sid.as_str()));
            sp.set(atom!("type"), Val::str("spawn"));
            sp.set(atom!("name"), Val::str(name.as_str()));
            sp.set(atom!("user"), Val::str(uid.as_str()));
            sp.set(atom!("room"), Val::str(room.as_str()));
            sp.set(atom!("x"), Val::Num(x));
            sp.set(atom!("y"), Val::Num(y));
            sp.set(atom!("hits"), Val::Num(5000.0));
            sp.set(atom!("hitsMax"), Val::Num(5000.0));
            let mut store = Obj::new();
            store.set(atom!("energy"), Val::Num(300.0));
            sp.set(atom!("store"), Val::Obj(store));
            let mut cap = Obj::new();
            cap.set(atom!("energy"), Val::Num(300.0));
            sp.set(atom!("storeCapacityResource"), Val::Obj(cap));
            docs.push(Doc::new(sseq, sp));
            g.world.index.object_room.insert(sid.to_string(), room.clone());
            g.world.index.presence.entry(uid).or_default().insert(room.clone());
            g.world.rooms.insert(room.clone(), Arc::new(RoomSnapshot::new(room, docs)));
            let _ = g.world.publish_view();
            HttpResponse::json(200, r#"{"ok":1}"#)
        }
        _ => {
            if req.method == "GET" {
                let cdir = state.lock().unwrap().client_dir.clone();
                if let Some(dir) = cdir {
                    if let Some(resp) = serve_client_static(&dir, &req.path) {
                        return resp;
                    }
                }
            }
            HttpResponse::json(404, r#"{"error":"not found"}"#)
        }
    }
}

