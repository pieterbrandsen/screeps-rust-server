//! CLI server protocol: TCP line server (`127.0.0.1:21026`, `0.0.0.0` only if
//! `cli.container: true`) and opt-in `cli.http` (`POST /cli`, `GET /greeting`,
//! refusing any request carrying an `Origin` header).

use crate::http::{HttpRequest, HttpResponse};

#[derive(Clone, Debug)]
pub struct CliConfig {
    pub port: u16,
    pub container: bool,
    pub http_enabled: bool,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            port: 21026,
            container: false,
            http_enabled: false,
        }
    }
}

impl CliConfig {
    pub fn bind_addr(&self) -> (&'static str, u16) {
        let host = if self.container {
            "0.0.0.0"
        } else {
            "127.0.0.1"
        };
        (host, self.port)
    }
}

/// Handles opt-in HTTP CLI requests (`POST /cli`, `GET /greeting`).
/// Strictly rejects requests carrying an `Origin` header to block browser CSRF.
pub fn handle_http_cli<F>(cfg: &CliConfig, req: &HttpRequest, eval: F) -> HttpResponse
where
    F: FnOnce(&str) -> String,
{
    if !cfg.http_enabled {
        return HttpResponse::json(404, r#"{"error":"cli.http disabled"}"#);
    }
    if req.header("origin").is_some() {
        return HttpResponse::json(403, r#"{"error":"Origin header refused on CLI endpoint"}"#);
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/greeting") => HttpResponse::text(200, "text/plain", "krebs-rs CLI\n"),
        ("POST", "/cli") => {
            let cmd = std::str::from_utf8(&req.body).unwrap_or("").trim();
            let out = eval(cmd);
            HttpResponse::text(200, "text/plain", out)
        }
        _ => HttpResponse::json(404, r#"{"error":"not found"}"#),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_http_refuses_origin_and_defaults_to_loopback() {
        let cfg = CliConfig {
            http_enabled: true,
            ..Default::default()
        };
        assert_eq!(cfg.bind_addr(), ("127.0.0.1", 21026));
        let container_cfg = CliConfig {
            container: true,
            ..Default::default()
        };
        assert_eq!(container_cfg.bind_addr(), ("0.0.0.0", 21026));

        let csrf_req = HttpRequest {
            method: "POST".into(),
            path: "/cli".into(),
            query: String::new(),
            headers: vec![("Origin".into(), "https://evil.example".into())],
            body: b"system.save()".to_vec(),
        };
        assert_eq!(handle_http_cli(&cfg, &csrf_req, |_| "ok".into()).status, 403);

        let ok_req = HttpRequest {
            method: "POST".into(),
            path: "/cli".into(),
            query: String::new(),
            headers: Vec::new(),
            body: b"1+1".to_vec(),
        };
        let resp = handle_http_cli(&cfg, &ok_req, |cmd| format!("eval:{cmd}"));
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"eval:1+1");
    }
}
