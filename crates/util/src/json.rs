//! Order-preserving JSON parser and serializer (zero deps).
//!
//! Preserves exact object key insertion order, duplicate-key last-write-wins
//! semantics (in original position if already present, matching JS objects),
//! ECMAScript number formatting, and lone-surrogate-safe string escaping.

use crate::num::format_json_number;
use std::collections::HashMap;
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_obj(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Obj(o) => Some(o),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(o) => o.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Json> {
        match self {
            Json::Obj(o) => o.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn set(&mut self, key: impl Into<String>, val: Json) {
        if let Json::Obj(o) = self {
            let k = key.into();
            if let Some((_, slot)) = o.iter_mut().find(|(ek, _)| ek == &k) {
                *slot = val;
            } else {
                o.push((k, val));
            }
        }
    }

    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }

    pub fn write_to(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(true) => out.push_str("true"),
            Json::Bool(false) => out.push_str("false"),
            Json::Num(n) => out.push_str(&format_json_number(*n)),
            Json::Str(s) => write_json_string(out, s),
            Json::Arr(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_to(out);
                }
                out.push(']');
            }
            Json::Obj(entries) => {
                out.push('{');
                for (i, (k, v)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_string(out, k);
                    out.push(':');
                    v.write_to(out);
                }
                out.push('}');
            }
        }
    }
}

pub fn write_json_string(out: &mut String, s: &str) {
    out.push('"');
    let mut from = 0;
    for (i, b) in s.bytes().enumerate() {
        if b >= 0x20 && b != b'"' && b != b'\\' {
            continue;
        }
        out.push_str(&s[from..i]);
        from = i + 1;
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            _ => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{b:04x}");
            }
        }
    }
    out.push_str(&s[from..]);
    out.push('"');
}

/// Writes a UTF-16 sequence as a JSON string literal, preserving lone surrogates as `\uXXXX`.
pub fn write_json_utf16(out: &mut String, units: &[u16]) {
    out.push('"');
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        match u {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            0x0a => out.push_str("\\n"),
            0x0d => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x00..=0x1f => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{u:04x}");
            }
            0xd800..=0xdbff => {
                if i + 1 < units.len() && (0xdc00..=0xdfff).contains(&units[i + 1]) {
                    let hi = (u - 0xd800) as u32;
                    let lo = (units[i + 1] - 0xdc00) as u32;
                    let cp = 0x10000 + ((hi << 10) | lo);
                    out.push(char::from_u32(cp).unwrap());
                    i += 2;
                    continue;
                }
                use std::fmt::Write;
                let _ = write!(out, "\\u{u:04x}");
            }
            0xdc00..=0xdfff => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{u:04x}");
            }
            _ => out.push(char::from_u32(u as u32).unwrap()),
        }
        i += 1;
    }
    out.push('"');
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub pos: usize,
    pub msg: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JSON parse error at byte {}: {}", self.pos, self.msg)
    }
}

impl std::error::Error for ParseError {}

const MAX_DEPTH: usize = 256;

pub fn parse(input: &str) -> Result<Json, ParseError> {
    let mut p = Parser {
        b: input.as_bytes(),
        s: input,
        pos: 0,
    };
    p.skip_ws();
    let v = p.parse_value(0)?;
    p.skip_ws();
    if p.pos != p.b.len() {
        return Err(p.err("trailing characters"));
    }
    Ok(v)
}

struct Parser<'a> {
    b: &'a [u8],
    s: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn err(&self, msg: impl Into<String>) -> ParseError {
        ParseError {
            pos: self.pos,
            msg: msg.into(),
        }
    }

    #[inline]
    fn skip_ws(&mut self) {
        while self.pos < self.b.len() {
            match self.b[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<Json, ParseError> {
        if depth > MAX_DEPTH {
            return Err(self.err("maximum nesting depth exceeded"));
        }
        match self.peek() {
            Some(b'"') => Ok(Json::Str(self.parse_string()?)),
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b't') => {
                self.expect_bytes(b"true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.expect_bytes(b"false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.expect_bytes(b"null")?;
                Ok(Json::Null)
            }
            Some(b'-') | Some(b'0'..=b'9') => Ok(Json::Num(self.parse_number()?)),
            Some(c) => Err(self.err(format!("unexpected byte 0x{c:02x}"))),
            None => Err(self.err("unexpected end of input")),
        }
    }

    fn expect_bytes(&mut self, expected: &[u8]) -> Result<(), ParseError> {
        if self.b[self.pos..].starts_with(expected) {
            self.pos += expected.len();
            Ok(())
        } else {
            Err(self.err("unexpected token"))
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<Json, ParseError> {
        self.pos += 1; // '{'
        let mut entries: Vec<(String, Json)> = Vec::new();
        // Where each key is, kept once a search through all of them would get slow.
        let mut places: HashMap<String, usize> = HashMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(self.err("expected string key"));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(self.err("expected ':'"));
            }
            self.pos += 1;
            self.skip_ws();
            let val = self.parse_value(depth)?;
            let known = if entries.len() < 16 {
                entries.iter().position(|(k, _)| k == &key)
            } else {
                if places.is_empty() {
                    places = entries.iter().enumerate().map(|(i, (k, _))| (k.clone(), i)).collect();
                }
                places.get(&key).copied()
            };
            if let Some(i) = known {
                entries[i].1 = val;
            } else {
                if !places.is_empty() {
                    places.insert(key.clone(), entries.len());
                }
                entries.push((key, val));
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(entries));
                }
                _ => return Err(self.err("expected ',' or '}'")),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<Json, ParseError> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            self.skip_ws();
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err(self.err("expected ',' or ']'")),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, ParseError> {
        self.pos += 1; // opening '"'
        let start = self.pos;
        // Fast path: no escapes
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            if c == b'"' {
                let s = self.s[start..self.pos].to_string();
                self.pos += 1;
                return Ok(s);
            }
            if c == b'\\' || c < 0x20 {
                break;
            }
            self.pos += 1;
        }
        let mut out = String::from(&self.s[start..self.pos]);
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            if c == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if c < 0x20 {
                return Err(self.err("unescaped control character in string"));
            }
            if c == b'\\' {
                self.pos += 1;
                match self.peek() {
                    Some(b'"') => out.push('"'),
                    Some(b'\\') => out.push('\\'),
                    Some(b'/') => out.push('/'),
                    Some(b'b') => out.push('\x08'),
                    Some(b'f') => out.push('\x0c'),
                    Some(b'n') => out.push('\n'),
                    Some(b'r') => out.push('\r'),
                    Some(b't') => out.push('\t'),
                    Some(b'u') => {
                        self.pos += 1;
                        let u1 = self.parse_hex4()?;
                        if (0xd800..=0xdbff).contains(&u1)
                            && self.b.len() >= self.pos + 6
                            && &self.b[self.pos..self.pos + 2] == b"\\u"
                        {
                            let saved = self.pos;
                            self.pos += 2;
                            if let Ok(u2) = self.parse_hex4() {
                                if (0xdc00..=0xdfff).contains(&u2) {
                                    let cp = 0x10000
                                        + (((u1 - 0xd800) as u32) << 10)
                                        + ((u2 - 0xdc00) as u32);
                                    out.push(char::from_u32(cp).unwrap());
                                    continue;
                                }
                            }
                            self.pos = saved;
                        }
                        match char::from_u32(u1 as u32) {
                            Some(ch) => out.push(ch),
                            None => out.push('\u{FFFD}'),
                        }
                        continue;
                    }
                    _ => return Err(self.err("invalid escape sequence")),
                }
                self.pos += 1;
            } else {
                let ch = self.s[self.pos..].chars().next().unwrap();
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(self.err("unterminated string"))
    }

    fn parse_hex4(&mut self) -> Result<u16, ParseError> {
        if self.pos + 4 > self.b.len() {
            return Err(self.err("incomplete \\u escape"));
        }
        let mut val = 0u16;
        for i in 0..4 {
            let b = self.b[self.pos + i];
            let d = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => return Err(self.err("invalid hex digit")),
            };
            val = (val << 4) | d as u16;
        }
        self.pos += 4;
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<f64, ParseError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(self.err("invalid number")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.err("expected digit after decimal point"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.err("expected digit in exponent"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        self.s[start..self.pos]
            .parse::<f64>()
            .map_err(|_| self.err("invalid floating point literal"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_key_order_and_roundtrips() {
        let src = r#"{"z":1,"a":2,"m":[true,null,"hi\n\uD83D\uDE00",1e21],"10":3,"2":4}"#;
        let parsed = parse(src).unwrap();
        let keys: Vec<&str> = parsed
            .as_obj()
            .unwrap()
            .iter()
            .map(|(k, _)| k.as_str())
            .collect();
        assert_eq!(keys, vec!["z", "a", "m", "10", "2"]);
        assert_eq!(
            parsed.to_json_string(),
            r#"{"z":1,"a":2,"m":[true,null,"hi\n😀",1e+21],"10":3,"2":4}"#
        );
    }

    #[test]
    fn duplicate_key_keeps_first_position() {
        let p = parse(r#"{"a":1,"b":2,"a":3}"#).unwrap();
        assert_eq!(p.to_json_string(), r#"{"a":3,"b":2}"#);
    }

    #[test]
    fn rejects_invalid_inputs() {
        assert!(parse("{bad}").is_err());
        assert!(parse("[1,]").is_err());
        assert!(parse("01").is_err());
        assert!(parse("\"unterminated").is_err());
        assert!(parse("true false").is_err());
    }

    #[test]
    fn an_object_with_very_many_keys_is_read_quickly_and_the_last_value_wins() {
        let mut text = String::from("{");
        for i in 0..200_000 {
            text.push_str(&format!("\"{i}\":0,"));
        }
        text.push_str("\"7\":1,\"199999\":2}");
        let started = std::time::Instant::now();
        let Json::Obj(entries) = parse(&text).unwrap() else { panic!() };
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
        assert_eq!(entries.len(), 200_000);
        assert_eq!((&entries[7].1, &entries[199_999].1), (&Json::Num(1.0), &Json::Num(2.0)));
    }
}
