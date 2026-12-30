//! Standard and URL-safe Base64 encoding/decoding (RFC 4648).

const STD_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn encode(input: &[u8]) -> String {
    encode_with(input, STD_ALPHABET, true)
}

pub fn encode_url_nopad(input: &[u8]) -> String {
    encode_with(input, URL_ALPHABET, false)
}

fn encode_with(input: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = Vec::with_capacity((input.len() + 2) / 3 * 4);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(alphabet[((n >> 18) & 63) as usize]);
        out.push(alphabet[((n >> 12) & 63) as usize]);
        out.push(alphabet[((n >> 6) & 63) as usize]);
        out.push(alphabet[(n & 63) as usize]);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(alphabet[((n >> 18) & 63) as usize]);
        out.push(alphabet[((n >> 12) & 63) as usize]);
        if pad {
            out.push(b'=');
            out.push(b'=');
        }
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(alphabet[((n >> 18) & 63) as usize]);
        out.push(alphabet[((n >> 12) & 63) as usize]);
        out.push(alphabet[((n >> 6) & 63) as usize]);
        if pad {
            out.push(b'=');
        }
    }
    // Safety: alphabet and '=' are pure ASCII.
    unsafe { String::from_utf8_unchecked(out) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError;

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid base64 input")
    }
}

impl std::error::Error for DecodeError {}

#[inline]
fn val_std(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// Decodes standard or URL-safe base64, tolerating optional whitespace and missing padding.
pub fn decode(input: &str) -> Result<Vec<u8>, DecodeError> {
    let mut clean = Vec::with_capacity(input.len());
    for b in input.bytes() {
        if matches!(b, b' ' | b'\n' | b'\r' | b'\t') {
            continue;
        }
        clean.push(b);
    }
    // Strip trailing '=' padding (at most 2).
    let mut pad = 0;
    while clean.last() == Some(&b'=') {
        clean.pop();
        pad += 1;
        if pad > 2 {
            return Err(DecodeError);
        }
    }
    if clean.len() % 4 == 1 {
        return Err(DecodeError);
    }
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    let mut i = 0;
    while i + 4 <= clean.len() {
        let a = val_std(clean[i]).ok_or(DecodeError)? as u32;
        let b = val_std(clean[i + 1]).ok_or(DecodeError)? as u32;
        let c = val_std(clean[i + 2]).ok_or(DecodeError)? as u32;
        let d = val_std(clean[i + 3]).ok_or(DecodeError)? as u32;
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push((n >> 16) as u8);
        out.push((n >> 8) as u8);
        out.push(n as u8);
        i += 4;
    }
    let rem = clean.len() - i;
    if rem == 2 {
        let a = val_std(clean[i]).ok_or(DecodeError)? as u32;
        let b = val_std(clean[i + 1]).ok_or(DecodeError)? as u32;
        out.push(((a << 2) | (b >> 4)) as u8);
    } else if rem == 3 {
        let a = val_std(clean[i]).ok_or(DecodeError)? as u32;
        let b = val_std(clean[i + 1]).ok_or(DecodeError)? as u32;
        let c = val_std(clean[i + 2]).ok_or(DecodeError)? as u32;
        out.push(((a << 2) | (b >> 4)) as u8);
        out.push((((b & 0x0f) << 4) | (c >> 2)) as u8);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4648_vectors() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (plain, enc) in cases {
            assert_eq!(encode(plain.as_bytes()), enc);
            assert_eq!(decode(enc).unwrap(), plain.as_bytes());
        }
        assert_eq!(encode_url_nopad(&[0xfb, 0xff, 0xfe]), "-__-");
        assert_eq!(decode("-__-").unwrap(), vec![0xfb, 0xff, 0xfe]);
        assert!(decode("a").is_err());
        assert!(decode("!!!").is_err());
    }
}
