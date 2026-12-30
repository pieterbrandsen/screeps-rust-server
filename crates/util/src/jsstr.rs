//! JS-compatible string representation preserving Latin-1 fast paths,
//! UTF-16 code-unit lengths, and lone surrogates for `Memory`, segments,
//! and `InterShardMemory`.

use std::fmt;
use std::sync::Arc;

#[derive(Clone, PartialEq, Eq, Hash)]
pub enum JsStr {
    /// Each byte is a UTF-16 code unit in `0x00..=0xFF` (ISO-8859-1 / V8 one-byte).
    Latin1(Arc<[u8]>),
    /// Arbitrary UTF-16 code units, including lone surrogates.
    Utf16(Arc<[u16]>),
}

impl Default for JsStr {
    fn default() -> Self {
        JsStr::empty()
    }
}

impl JsStr {
    pub fn empty() -> Self {
        static EMPTY: std::sync::OnceLock<Arc<[u8]>> = std::sync::OnceLock::new();
        JsStr::Latin1(EMPTY.get_or_init(|| Arc::from(&[][..])).clone())
    }

    pub fn from_latin1(bytes: Vec<u8>) -> Self {
        JsStr::Latin1(Arc::from(bytes))
    }

    pub fn from_utf16(units: Vec<u16>) -> Self {
        if units.iter().all(|&u| u <= 0xFF) {
            let bytes: Vec<u8> = units.into_iter().map(|u| u as u8).collect();
            JsStr::Latin1(Arc::from(bytes))
        } else {
            JsStr::Utf16(Arc::from(units))
        }
    }

    /// Encodes a Rust UTF-8 string into Latin-1 when all code points fit in
    /// `0x00..=0xFF`, otherwise UTF-16.
    pub fn from_utf8(s: &str) -> Self {
        if s.chars().all(|c| (c as u32) <= 0xFF) {
            let bytes: Vec<u8> = s.chars().map(|c| c as u8).collect();
            JsStr::Latin1(Arc::from(bytes))
        } else {
            let units: Vec<u16> = s.encode_utf16().collect();
            JsStr::Utf16(Arc::from(units))
        }
    }

    /// Length in UTF-16 code units (matching JS `str.length`).
    #[inline]
    pub fn len_utf16(&self) -> usize {
        match self {
            JsStr::Latin1(b) => b.len(),
            JsStr::Utf16(u) => u.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len_utf16() == 0
    }

    /// Returns the UTF-16 code unit at `index`.
    #[inline]
    pub fn unit_at(&self, index: usize) -> Option<u16> {
        match self {
            JsStr::Latin1(b) => b.get(index).map(|&x| x as u16),
            JsStr::Utf16(u) => u.get(index).copied(),
        }
    }

    /// True if all code units are ASCII (`<= 0x7F`).
    pub fn is_ascii(&self) -> bool {
        match self {
            JsStr::Latin1(b) => b.is_ascii(),
            JsStr::Utf16(u) => u.iter().all(|&x| x <= 0x7F),
        }
    }

    /// Lossy conversion to Rust `String` (replaces lone surrogates with U+FFFD).
    pub fn to_utf8_lossy(&self) -> String {
        match self {
            JsStr::Latin1(b) => {
                if b.is_ascii() {
                    return String::from_utf8_lossy(b).into_owned();
                }
                let mut s = String::with_capacity(b.len() * 2);
                for &byte in b.iter() {
                    s.push(byte as char);
                }
                s
            }
            JsStr::Utf16(u) => String::from_utf16_lossy(u),
        }
    }

    /// Serializes as UTF-8 bytes replacing lone surrogates with U+FFFD, or
    /// preserves Latin-1 bytes when already ASCII.
    pub fn to_utf16_vec(&self) -> Vec<u16> {
        match self {
            JsStr::Latin1(b) => b.iter().map(|&x| x as u16).collect(),
            JsStr::Utf16(u) => u.to_vec(),
        }
    }

    /// Byte size in UTF-8 representation (for `Memory` / segment limits matching V8 `Buffer.byteLength`).
    pub fn utf8_byte_len(&self) -> usize {
        match self {
            JsStr::Latin1(b) => {
                let mut n = 0;
                for &x in b.iter() {
                    n += if x <= 0x7F { 1 } else { 2 };
                }
                n
            }
            JsStr::Utf16(u) => {
                let mut n = 0;
                let mut i = 0;
                while i < u.len() {
                    let c = u[i];
                    if (0xD800..=0xDBFF).contains(&c)
                        && i + 1 < u.len()
                        && (0xDC00..=0xDFFF).contains(&u[i + 1])
                    {
                        n += 4;
                        i += 2;
                        continue;
                    }
                    n += if c <= 0x7F {
                        1
                    } else if c <= 0x7FF {
                        2
                    } else {
                        3
                    };
                    i += 1;
                }
                n
            }
        }
    }

    /// Equality across Latin1/Utf16 representations.
    pub fn eq_units(&self, other: &JsStr) -> bool {
        if self.len_utf16() != other.len_utf16() {
            return false;
        }
        match (self, other) {
            (JsStr::Latin1(a), JsStr::Latin1(b)) => a == b,
            (JsStr::Utf16(a), JsStr::Utf16(b)) => a == b,
            _ => (0..self.len_utf16()).all(|i| self.unit_at(i) == other.unit_at(i)),
        }
    }
}

impl From<&str> for JsStr {
    fn from(s: &str) -> Self {
        JsStr::from_utf8(s)
    }
}

impl From<String> for JsStr {
    fn from(s: String) -> Self {
        JsStr::from_utf8(&s)
    }
}

impl fmt::Debug for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("JsStr").field(&self.to_utf8_lossy()).finish()
    }
}

impl fmt::Display for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_utf8_lossy())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_lone_surrogates_and_utf16_len() {
        let s = JsStr::from_utf16(vec![b'a' as u16, 0xD800, b'b' as u16]);
        assert_eq!(s.len_utf16(), 3);
        assert_eq!(s.unit_at(1), Some(0xD800));
        assert_eq!(s.to_utf8_lossy(), "a\u{FFFD}b");
        assert_eq!(s.utf8_byte_len(), 5);

        let emoji = JsStr::from_utf8("😀");
        assert_eq!(emoji.len_utf16(), 2);
        assert_eq!(emoji.utf8_byte_len(), 4);

        let latin = JsStr::from_utf8("café");
        assert!(matches!(latin, JsStr::Latin1(_)));
        assert_eq!(latin.len_utf16(), 4);
        assert_eq!(latin.utf8_byte_len(), 5);
    }
}
