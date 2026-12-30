//! SockJS 0.3.24 protocol framing with `gz:` deflation support.

use util::base64;
use util::deflate;
use util::json;

pub const SOCKJS_VERSION: &str = "0.3.24";
pub const MAX_WS_QUEUE_BYTES: usize = 4 * 1024 * 1024;

pub fn info_json() -> String {
    r#"{"websocket":true,"origins":["*:*"],"cookie_needed":false,"entropy":123456789}"#.to_string()
}

/// Formats a SockJS array message frame (`a["..."]`).
pub fn frame_array_msg(inner_json: &str) -> String {
    let mut out = String::with_capacity(inner_json.len() + 8);
    out.push('a');
    out.push('[');
    json::write_json_string(&mut out, inner_json);
    out.push(']');
    out
}

/// Compresses large payloads with Screeps `gz:<base64>` framing.
pub fn maybe_gzip_payload(json: &str, use_gz: bool) -> String {
    if !use_gz || json.len() < 1024 {
        return json.to_string();
    }
    let gz = deflate::gzip_compress(json.as_bytes());
    format!("gz:{}", base64::encode(&gz))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sockjs_framing_and_gz() {
        let f = frame_array_msg(r#"["room:W0N0",{}]"#);
        assert!(f.starts_with("a[") && f.ends_with(']'));
        let big = "x".repeat(2048);
        let g = maybe_gzip_payload(&big, true);
        assert!(g.starts_with("gz:"));
        let raw = base64::decode(&g[3..]).unwrap();
        assert_eq!(deflate::gzip_decompress(&raw).unwrap(), big.as_bytes());
    }
}
