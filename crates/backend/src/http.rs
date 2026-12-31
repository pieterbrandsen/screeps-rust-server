//! Zero-dependency HTTP/1.1 parser & writer (Content-Length + chunked + CORS + loopback Host guard).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;

pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
/// A player's code is the one thing that may be larger. It leaves room above the limit the server sets on code, so that
/// code a little over it gets an answer that says so.
pub const MAX_CODE_BODY_BYTES: usize = 22 * 1024 * 1024;

fn body_limit(method: &str, path: &str) -> usize {
    if method == "POST" && path == "/api/user/code" {
        MAX_CODE_BODY_BYTES
    } else {
        MAX_BODY_BYTES
    }
}

#[derive(Clone, Debug)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn is_websocket_upgrade(&self) -> bool {
        self.header("upgrade")
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
    }
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub reason: &'static str,
    pub content_type: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn json(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            reason: status_reason(status),
            content_type: "application/json; charset=utf-8".to_string(),
            headers: Vec::new(),
            body: body.into().into_bytes(),
        }
    }

    pub fn text(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            reason: status_reason(status),
            content_type: content_type.to_string(),
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn empty(status: u16) -> Self {
        Self::text(status, "text/plain", Vec::new())
    }

    pub fn write_to(&self, w: &mut impl Write, keep_alive: bool) -> std::io::Result<()> {
        write!(
            w,
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: {}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Content-Type, X-Token, X-Username, Authorization\r\nAccess-Control-Allow-Methods: GET, POST, PUT, DELETE, OPTIONS\r\n",
            self.status,
            self.reason,
            self.content_type,
            self.body.len(),
            if keep_alive { "keep-alive" } else { "close" }
        )?;
        for (k, v) in &self.headers {
            write!(w, "{k}: {v}\r\n")?;
        }
        w.write_all(b"\r\n")?;
        w.write_all(&self.body)?;
        w.flush()
    }
}

pub fn status_reason(status: u16) -> &'static str {
    match status {
        101 => "Switching Protocols",
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        410 => "Gone",
        413 => "Payload Too Large",
        425 => "Too Early",
        500 => "Internal Server Error",
        _ => "OK",
    }
}

pub fn read_request(reader: &mut BufReader<&mut TcpStream>) -> std::io::Result<Option<HttpRequest>> {
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Ok(None);
    }
    let mut parts = trimmed.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/");
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };

    let mut headers = Vec::new();
    let mut content_length = 0usize;
    let mut chunked = false;
    loop {
        line.clear();
        let m = reader.read_line(&mut line)?;
        if m == 0 {
            break;
        }
        let h = line.trim_end_matches(['\r', '\n']);
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse().unwrap_or(0);
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
            headers.push((key, val));
        }
    }

    let limit = body_limit(&method, &path);
    let mut body = Vec::new();
    if chunked {
        loop {
            line.clear();
            reader.read_line(&mut line)?;
            let sz_str = line.trim().split(';').next().unwrap_or("0");
            let sz = usize::from_str_radix(sz_str, 16).unwrap_or(0);
            if sz == 0 {
                line.clear();
                let _ = reader.read_line(&mut line);
                break;
            }
            if body.len() + sz > limit {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "request body too large",
                ));
            }
            let start = body.len();
            body.resize(start + sz, 0);
            reader.read_exact(&mut body[start..])?;
            line.clear();
            let _ = reader.read_line(&mut line);
        }
    } else if content_length > 0 {
        if content_length > limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request body too large",
            ));
        }
        body.resize(content_length, 0);
        reader.read_exact(&mut body)?;
    }

    Ok(Some(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_response_writes_headers_and_body() {
        let resp = HttpResponse::json(200, r#"{"ok":1}"#);
        let mut buf = Vec::new();
        resp.write_to(&mut buf, true).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(s.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(s.contains("Content-Length: 8\r\n"));
        assert!(s.ends_with(r#"{"ok":1}"#));
    }

    /// Whether a request with a body of this size is read, sent with its length or in chunks.
    fn is_read(path: &str, size: usize, chunked: bool) -> bool {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let path = path.to_string();
        let sender = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(address).unwrap();
            let body = vec![b'x'; size];
            let head = if chunked { "Transfer-Encoding: chunked".to_string() } else { format!("Content-Length: {size}") };
            // A refused request is closed while it is still being sent.
            let _ = write!(stream, "POST {path} HTTP/1.1\r\n{head}\r\n\r\n");
            if chunked {
                let _ = write!(stream, "{size:x}\r\n");
            }
            let _ = stream.write_all(&body);
            if chunked {
                let _ = stream.write_all(b"\r\n0\r\n\r\n");
            }
        });
        let (mut stream, _) = listener.accept().unwrap();
        let read = read_request(&mut BufReader::new(&mut stream));
        drop(stream);
        sender.join().unwrap();
        read.is_ok_and(|r| r.unwrap().body.len() == size)
    }

    #[test]
    fn only_code_may_be_larger_than_other_requests() {
        for chunked in [false, true] {
            assert!(is_read("/api/user/code", MAX_BODY_BYTES + 1, chunked));
            assert!(is_read("/api/user/code", MAX_CODE_BODY_BYTES, chunked));
            assert!(!is_read("/api/user/code", MAX_CODE_BODY_BYTES + 1, chunked));
            assert!(is_read("/api/user/memory", MAX_BODY_BYTES, chunked));
            assert!(!is_read("/api/user/memory", MAX_BODY_BYTES + 1, chunked));
        }
    }
}
