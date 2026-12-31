//! Dynamic JS-ordered document model: `Atom`, inline `Id`, `Val`, `Obj`, `Doc`, `DocRef`.
//!
//! Preserves exact ECMAScript property key order (array-index keys ascending,
//! then string keys in insertion order), `undefined` vs `null`, and lazy JSON
//! serialization cached on immutable `Doc` snapshots.

use std::fmt;
use std::hash::{Hash, Hasher};
use crate::world::DocFacts;
use std::sync::{Arc, Mutex, OnceLock};
use util::hash::{FxHashMap, FxHasher};
use util::json::{self, Json};
use util::num::write_json_number;

// ---------------------------------------------------------------------------
// Atom: globally interned property key string
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Atom(Arc<str>);

/// Split up, because rooms are worked out at the same time and all look names up here.
type InternerPart = Mutex<FxHashMap<Arc<str>, Atom>>;
static INTERNER: OnceLock<[InternerPart; 64]> = OnceLock::new();

impl Atom {
    pub fn new(s: &str) -> Self {
        let parts = INTERNER.get_or_init(|| std::array::from_fn(|_| Mutex::default()));
        let mut hasher = FxHasher::default();
        s.hash(&mut hasher);
        // The map itself uses the other end of the same hash.
        let mut g = parts[(hasher.finish() >> 40) as usize % parts.len()].lock().unwrap();
        if let Some(existing) = g.get(s) {
            return existing.clone();
        }
        let arc: Arc<str> = Arc::from(s);
        let atom = Atom(arc.clone());
        g.insert(arc, atom.clone());
        atom
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[inline]
    pub fn ptr_eq(&self, other: &Atom) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::borrow::Borrow<str> for Atom {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Atom").field(&self.0).finish()
    }
}

impl fmt::Display for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for Atom {
    fn from(s: &str) -> Self {
        Atom::new(s)
    }
}

impl From<String> for Atom {
    fn from(s: String) -> Self {
        Atom::new(&s)
    }
}

/// Zero-overhead interned `Atom` literal cached in a `OnceLock`.
#[macro_export]
macro_rules! atom {
    ($s:literal) => {{
        static A: ::std::sync::OnceLock<$crate::doc::Atom> = ::std::sync::OnceLock::new();
        A.get_or_init(|| $crate::doc::Atom::new($s)).clone()
    }};
}

// ---------------------------------------------------------------------------
// Id: inline <= 24 ASCII byte identifier (heap fallback never needed for valid IDs)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Id {
    len: u8,
    bytes: [u8; 24],
}

impl Id {
    pub const EMPTY: Self = Self {
        len: 0,
        bytes: [0u8; 24],
    };

    pub fn from_str_exact(s: &str) -> Self {
        let b = s.as_bytes();
        assert!(b.len() <= 24, "Id exceeds 24 bytes: {s}");
        let mut bytes = [0u8; 24];
        bytes[..b.len()].copy_from_slice(b);
        Self {
            len: b.len() as u8,
            bytes,
        }
    }

    pub fn try_from_str(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.len() > 24 || !b.is_ascii() {
            return None;
        }
        let mut bytes = [0u8; 24];
        bytes[..b.len()].copy_from_slice(b);
        Some(Self {
            len: b.len() as u8,
            bytes,
        })
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        unsafe { std::str::from_utf8_unchecked(&self.bytes[..self.len as usize]) }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Hash for Id {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.bytes[..self.len as usize].hash(state);
    }
}

impl Ord for Id {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl PartialOrd for Id {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Debug for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Id").field(&self.as_str()).finish()
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// JS array-index key rule (ECMA-262 §6.1.7)
// ---------------------------------------------------------------------------

/// Parses a JS canonical array index (`"0"`, `"1"`, ..., `"4294967294"`).
#[inline]
pub fn parse_array_index(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 10 {
        return None;
    }
    let b = s.as_bytes();
    if b[0] == b'0' && b.len() > 1 {
        return None;
    }
    if !b.iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n: u64 = s.parse().ok()?;
    if n < (u32::MAX as u64) {
        Some(n as u32)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Val & Obj: ordered immutable-friendly document values
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum Val {
    Undef,
    Null,
    Bool(bool),
    Num(f64),
    Str(Box<str>),
    Arr(Vec<Val>),
    Obj(Obj),
}

impl PartialEq for Val {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Val::Undef, Val::Undef) => true,
            (Val::Null, Val::Null) => true,
            (Val::Bool(a), Val::Bool(b)) => a == b,
            (Val::Num(a), Val::Num(b)) => a.to_bits() == b.to_bits() || (*a == 0.0 && *b == 0.0),
            (Val::Str(a), Val::Str(b)) => a == b,
            (Val::Arr(a), Val::Arr(b)) => a == b,
            (Val::Obj(a), Val::Obj(b)) => a == b,
            _ => false,
        }
    }
}

impl Val {
    pub fn str(s: impl Into<Box<str>>) -> Self {
        Val::Str(s.into())
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Val::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Val::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Val::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_obj(&self) -> Option<&Obj> {
        match self {
            Val::Obj(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&[Val]> {
        match self {
            Val::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn is_undef(&self) -> bool {
        matches!(self, Val::Undef)
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Val::Null)
    }

    pub fn from_json(j: &Json) -> Self {
        match j {
            Json::Null => Val::Null,
            Json::Bool(b) => Val::Bool(*b),
            Json::Num(n) => Val::Num(*n),
            Json::Str(s) => Val::Str(s.as_str().into()),
            Json::Arr(a) => Val::Arr(a.iter().map(Val::from_json).collect()),
            Json::Obj(entries) => {
                let mut obj = Obj::with_capacity(entries.len());
                for (k, v) in entries {
                    obj.set(Atom::new(k), Val::from_json(v));
                }
                Val::Obj(obj)
            }
        }
    }

    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    pub fn write_json(&self, out: &mut String) {
        match self {
            Val::Undef | Val::Null => out.push_str("null"),
            Val::Bool(true) => out.push_str("true"),
            Val::Bool(false) => out.push_str("false"),
            Val::Num(n) => write_json_number(out, *n),
            Val::Str(s) => json::write_json_string(out, s),
            Val::Arr(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            Val::Obj(o) => o.write_json(out),
        }
    }
}

/// JS-key-ordered object: canonical array-index keys ascending, then string keys in insertion order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Obj {
    pub entries: Vec<(Atom, Val)>,
}

impl Obj {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            entries: Vec::with_capacity(cap),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&Val> {
        self.entries
            .iter()
            .find(|(k, _)| k.as_str() == key)
            .map(|(_, v)| v)
    }

    pub fn get_atom(&self, key: &Atom) -> Option<&Val> {
        self.entries
            .iter()
            .find(|(k, _)| k.ptr_eq(key) || k.as_str() == key.as_str())
            .map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Val> {
        self.entries
            .iter_mut()
            .find(|(k, _)| k.as_str() == key)
            .map(|(_, v)| v)
    }

    /// Sets key preserving JS OwnPropertyKeys order (array indices ascending, then insertion order).
    pub fn set(&mut self, key: Atom, val: Val) {
        if let Some((_, slot)) = self
            .entries
            .iter_mut()
            .find(|(k, _)| k.ptr_eq(&key) || k.as_str() == key.as_str())
        {
            *slot = val;
            return;
        }
        if let Some(idx) = parse_array_index(key.as_str()) {
            let insert_pos = self
                .entries
                .iter()
                .position(|(k, _)| match parse_array_index(k.as_str()) {
                    Some(other) => other > idx,
                    None => true,
                })
                .unwrap_or(self.entries.len());
            self.entries.insert(insert_pos, (key, val));
        } else {
            self.entries.push((key, val));
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<Val> {
        let pos = self.entries.iter().position(|(k, _)| k.as_str() == key)?;
        Some(self.entries.remove(pos).1)
    }

    pub fn keys(&self) -> impl Iterator<Item = &Atom> {
        self.entries.iter().map(|(k, _)| k)
    }

    pub fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut first = true;
        for (k, v) in &self.entries {
            if matches!(v, Val::Undef) {
                continue;
            }
            if !first {
                out.push(',');
            }
            first = false;
            json::write_json_string(out, k.as_str());
            out.push(':');
            v.write_json(out);
        }
        out.push('}');
    }

    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }
}

// ---------------------------------------------------------------------------
// Doc & DocRef: immutable world document snapshot with lazy cached JSON
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Doc {
    pub seq: u64,
    pub obj: Obj,
    json: OnceLock<Box<str>>,
    facts: OnceLock<DocFacts>,
}

pub type DocRef = Arc<Doc>;

impl Doc {
    pub fn new(seq: u64, obj: Obj) -> DocRef {
        Arc::new(Self {
            seq,
            obj,
            json: OnceLock::new(),
            facts: OnceLock::new(),
        })
    }

    #[inline]
    pub fn id(&self) -> Option<&str> {
        self.obj.get("_id").and_then(Val::as_str)
    }

    #[inline]
    pub fn get(&self, key: &str) -> Option<&Val> {
        self.obj.get(key)
    }

    /// What the world looks up in this object again and again, read from it once.
    pub fn facts(&self) -> &DocFacts {
        self.facts.get_or_init(|| DocFacts::of(&self.obj))
    }

    /// Returns cached ASCII/UTF-8 JSON representation, computing lazily on first access.
    pub fn json(&self) -> &str {
        self.json
            .get_or_init(|| self.obj.to_json_string().into_boxed_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obj_orders_array_indices_then_insertion_order() {
        let mut o = Obj::new();
        o.set(atom!("z"), Val::Num(1.0));
        o.set(atom!("10"), Val::Num(2.0));
        o.set(atom!("a"), Val::Num(3.0));
        o.set(atom!("2"), Val::Num(4.0));
        o.set(atom!("0"), Val::Num(5.0));
        o.set(atom!("u"), Val::Undef);
        o.set(atom!("n"), Val::Null);

        let keys: Vec<&str> = o.keys().map(Atom::as_str).collect();
        assert_eq!(keys, vec!["0", "2", "10", "z", "a", "u", "n"]);
        // undefined omitted in JSON, null preserved
        assert_eq!(
            o.to_json_string(),
            r#"{"0":5,"2":4,"10":2,"z":1,"a":3,"n":null}"#
        );
    }

    #[test]
    fn atom_interning_and_id_inline() {
        let a1 = atom!("energy");
        let a2 = Atom::new("energy");
        assert!(a1.ptr_eq(&a2));
        let id = Id::from_str_exact("507f1f77bcf86cd799439011");
        assert_eq!(id.len(), 24);
        assert_eq!(id.as_str(), "507f1f77bcf86cd799439011");
    }
}
