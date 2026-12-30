//! Room history over HTTP: `/room-history?room=W1N1&time=100`, as on a private server, and
//! `/room-history/shard0/W1N1/100.json`, as on the official one. A refusal says why in the
//! `X-History-Status` header, so that a client knows whether it makes sense to ask again.

use backend::http::{HttpRequest, HttpResponse};
use backend::routes::query_param;
use modlist::builtins::HistoryStore;

/// Whether this request asks for history.
pub fn is_history(path: &str) -> bool {
    path == "/room-history" || path.starts_with("/room-history/")
}

fn refuse(status: u16, reason: &str) -> HttpResponse {
    let mut response = HttpResponse::json(status, format!(r#"{{"error":"{reason}"}}"#));
    response.headers.push(("X-History-Status".into(), reason.into()));
    response
}

/// The name becomes part of a file's path.
fn is_room_name(room: &str) -> bool {
    (1..=32).contains(&room.len()) && room.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn asked(req: &HttpRequest) -> (String, String) {
    let parts: Vec<&str> = req.path.split('/').skip(2).collect();
    if let [.., room, file] = parts[..] {
        return (room.into(), file.strip_suffix(".json").unwrap_or(file).into());
    }
    let param = |key| query_param(&req.query, key).unwrap_or("").to_string();
    (param("room"), param("time"))
}

pub fn answer(store: &HistoryStore, game_time: u64, req: &HttpRequest) -> HttpResponse {
    let (room, time) = asked(req);
    if room.is_empty() {
        return refuse(400, "missing_room");
    }
    if !is_room_name(&room) {
        return refuse(400, "bad_room");
    }
    let Ok(time) = time.parse::<u64>() else { return refuse(400, "bad_time") };
    let size = store.config.chunk_size.max(1);
    if time % size != 0 {
        return refuse(400, "misaligned");
    }
    if time.saturating_add(size) > game_time {
        return refuse(425, "window_open");
    }
    // Before the store is asked, as it can be written in between.
    let is_writing = store.is_writing();
    let takes_gzip = req.header("accept-encoding").is_some_and(|v| v.contains("gzip"));
    let found = if takes_gzip {
        store.get_chunk_gz(&room, time)
    } else {
        store.get_chunk_json(&room, time).map(|json| json.map(String::into_bytes))
    };
    match found {
        Err(_) => refuse(500, "read_failed"),
        Ok(None) if is_writing => refuse(425, "upload_pending"),
        Ok(None) if time.saturating_add(store.config.keep_ticks) < game_time => refuse(410, "expired"),
        Ok(None) => refuse(404, "no_record"),
        Ok(Some(body)) => {
            let mut response = HttpResponse::text(200, "application/json; charset=utf-8", body);
            response.headers.push(("X-History-Status".into(), "ok".into()));
            if takes_gzip {
                response.headers.push(("Content-Encoding".into(), "gzip".into()));
            }
            response
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use modlist::builtins::HistoryConfig;

    fn ask(store: &HistoryStore, target: &str, headers: &[(&str, &str)]) -> (u16, String, Vec<u8>) {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let req = HttpRequest {
            method: "GET".into(),
            path: path.into(),
            query: query.into(),
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body: Vec::new(),
        };
        assert!(is_history(path));
        let response = answer(store, 1000, &req);
        let status = response.headers.iter().find(|(k, _)| k == "X-History-Status").unwrap().1.clone();
        (response.status, status, response.body)
    }

    #[test]
    fn every_answer_says_whether_to_ask_again() {
        let store = HistoryStore::new(HistoryConfig { chunk_size: 20, keep_ticks: 500 });
        store.store_chunk("W1N1", 980, "{}").unwrap();
        let ok = (200, "ok".to_string(), b"{}".to_vec());
        assert_eq!(ask(&store, "/room-history?room=W1N1&time=980", &[]), ok);
        assert_eq!(ask(&store, "/room-history/shard0/W1N1/980.json", &[]), ok);
        let packed = ask(&store, "/room-history?room=W1N1&time=980", &[("Accept-Encoding", "br, gzip")]);
        assert_eq!(util::deflate::gzip_decompress(&packed.2).unwrap(), b"{}");
        for (target, status, reason) in [
            ("/room-history?time=980", 400, "missing_room"),
            ("/room-history?room=../x&time=980", 400, "bad_room"),
            ("/room-history?room=W1N1", 400, "bad_time"),
            ("/room-history?room=W1N1&time=-20", 400, "bad_time"),
            ("/room-history?room=W1N1&time=990", 400, "misaligned"),
            ("/room-history?room=W1N1&time=1000", 425, "window_open"),
            ("/room-history?room=W1N1&time=960", 404, "no_record"),
            ("/room-history?room=W1N1&time=480", 410, "expired"),
        ] {
            let (got, why, _) = ask(&store, target, &[]);
            assert_eq!((got, why.as_str()), (status, reason), "{target}");
        }
    }
}
