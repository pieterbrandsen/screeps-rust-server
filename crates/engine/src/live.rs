// mirror: lodash 3.10.1
// parity: FAITHFUL
//! `!Send` per-room / per-global live JS-like heap with identity (`Rc::ptr_eq`),
//! copy-on-write `Props::Doc`/`Props::Sub` overlays, `RoomObjects` with exact
//! JS key order + `near(x, y)` spatial index fallback, and lodash 3.10.1 helpers.

use crate::doc::{parse_array_index, Atom, Doc, DocRef, Obj, Val};
use std::cell::RefCell;
use std::rc::Rc;
use util::json;
use util::num::format_js_number;

// ---------------------------------------------------------------------------
// Live value graph (!Send)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub enum V {
    Undef,
    Null,
    Bool(bool),
    Num(f64),
    Str(Box<str>),
    Obj(Rc<Node>),
    Arr(Rc<RefCell<Vec<V>>>),
}

impl std::fmt::Debug for V {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            V::Undef => f.write_str("undefined"),
            V::Null => f.write_str("null"),
            V::Bool(b) => write!(f, "{b}"),
            V::Num(n) => write!(f, "{}", format_js_number(*n)),
            V::Str(s) => write!(f, "{s:?}"),
            V::Obj(_) => f.write_str("[Object]"),
            V::Arr(a) => write!(f, "[Array({})]", a.borrow().len()),
        }
    }
}

pub enum Props {
    /// Fresh mutable object with JS key ordering.
    Owned(Vec<(Atom, V)>),
    /// Immutable `DocRef` backing store with sparse copy-on-write overlay (`None` = deleted).
    Doc {
        base: DocRef,
        overlay: Vec<(Atom, Option<V>)>,
    },
    /// Lazy nested view into a parent `DocRef`'s sub-object path.
    Sub {
        base: DocRef,
        path: Vec<Atom>,
        overlay: Vec<(Atom, Option<V>)>,
    },
}

pub struct Node {
    props: RefCell<Props>,
}

/// A value that is read where it lies, without a copy.
#[derive(Clone, Copy, PartialEq)]
pub enum Seen<'a> {
    Undef,
    Null,
    Bool(bool),
    Num(f64),
    Str(&'a str),
    /// An object or a list.
    Nested,
}

/// `to_number` of what is seen, or nothing when it is an object or a list.
pub fn seen_number(v: Seen) -> Option<f64> {
    match v {
        Seen::Undef => Some(f64::NAN),
        Seen::Null => Some(0.0),
        Seen::Bool(b) => Some(b as u8 as f64),
        Seen::Num(n) => Some(n),
        Seen::Str(s) => Some(to_number(&V::str(s))),
        Seen::Nested => None,
    }
}

/// `truthy` of what is seen.
pub fn seen_truthy(v: Seen) -> bool {
    match v {
        Seen::Undef | Seen::Null => false,
        Seen::Bool(b) => b,
        Seen::Num(n) => n != 0.0 && !n.is_nan(),
        Seen::Str(s) => !s.is_empty(),
        Seen::Nested => true,
    }
}

impl Val {
    pub fn seen(&self) -> Seen<'_> {
        match self {
            Val::Undef => Seen::Undef,
            Val::Null => Seen::Null,
            Val::Bool(b) => Seen::Bool(*b),
            Val::Num(n) => Seen::Num(*n),
            Val::Str(s) => Seen::Str(s),
            Val::Arr(_) | Val::Obj(_) => Seen::Nested,
        }
    }
}

/// An object in a list, still in its document or already live.
#[derive(Clone, Copy)]
pub enum Item<'a> {
    Doc(&'a Obj),
    Live(&'a Node),
}

impl Item<'_> {
    pub fn look<R>(&self, key: &str, take: impl FnOnce(Seen) -> R) -> R {
        match self {
            Item::Doc(o) => take(o.get(key).map_or(Seen::Undef, Val::seen)),
            Item::Live(o) => o.look(key, take),
        }
    }

    pub fn is(&self, key: &str, text: &str) -> bool {
        self.look(key, |v| v == Seen::Str(text))
    }

    /// The number under `key`, and 0 for what is none.
    pub fn num(&self, key: &str) -> f64 {
        self.look(key, seen_number).filter(|n| !n.is_nan()).unwrap_or(0.0)
    }
}

impl Node {
    pub fn empty() -> Rc<Self> {
        Rc::new(Self {
            props: RefCell::new(Props::Owned(Vec::new())),
        })
    }

    pub fn from_entries(entries: Vec<(Atom, V)>) -> Rc<Self> {
        let node = Self::empty();
        for (k, v) in entries {
            node.set(k, v);
        }
        node
    }

    pub fn from_doc(doc: DocRef) -> Rc<Self> {
        Rc::new(Self {
            props: RefCell::new(Props::Doc {
                base: doc,
                overlay: Vec::new(),
            }),
        })
    }

    pub fn from_obj(obj: &Obj) -> Rc<Self> {
        let node = Self::empty();
        for (k, v) in &obj.entries {
            node.set(k.clone(), V::from_val(v));
        }
        node
    }

    /// Whether nothing in this object of a document was changed, or read as an object of its own.
    pub fn is_untouched(&self) -> bool {
        matches!(&*self.props.borrow(), Props::Doc { overlay, .. } if overlay.is_empty())
    }

    /// What is under `key`, for `take` to read in place. Unlike `get` it copies nothing, and an object
    /// that is still in the document stays there.
    pub fn look<R>(&self, key: &str, take: impl FnOnce(Seen) -> R) -> R {
        let p = self.props.borrow();
        let (base, overlay) = match &*p {
            Props::Owned(entries) => {
                return take(entries.iter().find(|(k, _)| k.as_str() == key).map_or(Seen::Undef, |(_, v)| v.seen()));
            }
            Props::Doc { base, overlay } => (Some(&base.obj), overlay),
            Props::Sub { base, path, overlay } => (follow_obj_path(&base.obj, path), overlay),
        };
        if let Some((_, changed)) = overlay.iter().find(|(k, _)| k.as_str() == key) {
            return take(changed.as_ref().map_or(Seen::Undef, V::seen));
        }
        take(base.and_then(|o| o.get(key)).map_or(Seen::Undef, Val::seen))
    }

    /// `look` at `inner` of the object under `key`. Nothing is there when `key` holds no object.
    pub fn look_inside<R>(&self, key: &str, inner: &str, take: impl FnOnce(Seen) -> R) -> R {
        let p = self.props.borrow();
        let (base, overlay) = match &*p {
            Props::Owned(entries) => {
                return match entries.iter().find(|(k, _)| k.as_str() == key) {
                    Some((_, V::Obj(o))) => o.look(inner, take),
                    _ => take(Seen::Undef),
                };
            }
            Props::Doc { base, overlay } => (Some(&base.obj), overlay),
            Props::Sub { base, path, overlay } => (follow_obj_path(&base.obj, path), overlay),
        };
        if let Some((_, changed)) = overlay.iter().find(|(k, _)| k.as_str() == key) {
            return match changed {
                Some(V::Obj(o)) => o.look(inner, take),
                _ => take(Seen::Undef),
            };
        }
        match base.and_then(|o| o.get(key)) {
            Some(Val::Obj(o)) => take(o.get(inner).map_or(Seen::Undef, Val::seen)),
            _ => take(Seen::Undef),
        }
    }

    /// The objects in the list under `key`, for `take` to read in place.
    pub fn look_at_list<R>(&self, key: &str, take: impl FnOnce(&mut dyn DoubleEndedIterator<Item = Item>) -> R) -> R {
        let of_doc = |v: Option<&Val>, take: &mut dyn FnMut(&mut dyn DoubleEndedIterator<Item = Item>)| match v {
            Some(Val::Arr(all)) => take(&mut all.iter().filter_map(Val::as_obj).map(Item::Doc)),
            _ => take(&mut std::iter::empty()),
        };
        let of_live = |v: Option<&V>, take: &mut dyn FnMut(&mut dyn DoubleEndedIterator<Item = Item>)| match v {
            Some(V::Arr(all)) => take(&mut all.borrow().iter().filter_map(V::as_obj).map(|o| Item::Live(o))),
            _ => take(&mut std::iter::empty()),
        };
        let mut take = Some(take);
        let mut found = None;
        let mut once = |items: &mut dyn DoubleEndedIterator<Item = Item>| found = take.take().map(|take| take(items));
        let p = self.props.borrow();
        let (base, overlay) = match &*p {
            Props::Owned(entries) => {
                of_live(entries.iter().find(|(k, _)| k.as_str() == key).map(|(_, v)| v), &mut once);
                return found.unwrap();
            }
            Props::Doc { base, overlay } => (Some(&base.obj), overlay),
            Props::Sub { base, path, overlay } => (follow_obj_path(&base.obj, path), overlay),
        };
        match overlay.iter().find(|(k, _)| k.as_str() == key) {
            Some((_, changed)) => of_live(changed.as_ref(), &mut once),
            None => of_doc(base.and_then(|o| o.get(key)), &mut once),
        }
        found.unwrap()
    }

    /// Whether the object is still `was`, without a name that only the tick uses. It may say no for one
    /// that is the same after all, never yes for one that differs.
    pub fn is_still(&self, was: &Obj) -> bool {
        self.is_like(was, true)
    }

    fn is_like(&self, was: &Obj, is_top: bool) -> bool {
        let p = self.props.borrow();
        let (base, overlay) = match &*p {
            Props::Owned(entries) => {
                let mut rest = was.entries.iter();
                let shown = entries.iter().filter(|(k, v)| is_shown(k, is_top) && !matches!(v, V::Undef));
                let is_same = |(k, v): &(Atom, V)| rest.next().is_some_and(|(wk, wv)| k.ptr_eq(wk) && v.is_like(wv));
                return shown.map(is_same).all(|is| is) && rest.next().is_none();
            }
            Props::Doc { base, overlay } => (&base.obj, overlay),
            Props::Sub { base, path, overlay } => match follow_obj_path(&base.obj, path) {
                Some(o) => (o, overlay),
                None => return false,
            },
        };
        if !std::ptr::eq(base, was) {
            return false;
        }
        let stays = base.entries.iter().all(|(k, v)| {
            is_shown(k, is_top)
                && match overlay.iter().find(|(ok, _)| ok.ptr_eq(k)) {
                    None => !v.is_undef() && !has_hidden(v),
                    Some((_, changed)) => changed.as_ref().is_some_and(|now| now.is_like(v)),
                }
        });
        stays
            && overlay.iter().all(|(k, v)| {
                !is_shown(k, is_top)
                    || matches!(v, None | Some(V::Undef))
                    || base.entries.iter().any(|(bk, _)| bk.ptr_eq(k))
            })
    }

    /// Returns own property keys in JS order (array indices ascending, then insertion order).
    pub fn keys(&self) -> Vec<Atom> {
        let p = self.props.borrow();
        let mut out: Vec<Atom> = Vec::new();
        match &*p {
            Props::Owned(entries) => {
                for (k, _) in entries {
                    out.push(k.clone());
                }
            }
            Props::Doc { base, overlay } => {
                for (k, _) in &base.obj.entries {
                    if matches!(overlay.iter().find(|(ok, _)| ok.as_str() == k.as_str()), Some((_, None))) {
                        continue;
                    }
                    out.push(k.clone());
                }
                for (k, ov) in overlay {
                    if ov.is_some() && !out.iter().any(|ek| ek.as_str() == k.as_str()) {
                        out.push(k.clone());
                    }
                }
            }
            Props::Sub { base, path, overlay } => {
                if let Some(sub) = follow_obj_path(&base.obj, path) {
                    for (k, _) in &sub.entries {
                        if matches!(overlay.iter().find(|(ok, _)| ok.as_str() == k.as_str()), Some((_, None))) {
                            continue;
                        }
                        out.push(k.clone());
                    }
                }
                for (k, ov) in overlay {
                    if ov.is_some() && !out.iter().any(|ek| ek.as_str() == k.as_str()) {
                        out.push(k.clone());
                    }
                }
            }
        }
        sort_js_keys(&mut out);
        out
    }

    pub fn has(&self, key: &str) -> bool {
        let p = self.props.borrow();
        match &*p {
            Props::Owned(entries) => entries.iter().any(|(k, _)| k.as_str() == key),
            Props::Doc { base, overlay } => {
                if let Some((_, ov)) = overlay.iter().find(|(k, _)| k.as_str() == key) {
                    return ov.is_some();
                }
                base.obj.get(key).is_some()
            }
            Props::Sub { base, path, overlay } => {
                if let Some((_, ov)) = overlay.iter().find(|(k, _)| k.as_str() == key) {
                    return ov.is_some();
                }
                follow_obj_path(&base.obj, path)
                    .and_then(|o| o.get(key))
                    .is_some()
            }
        }
    }

    /// Reads property `key`, materializing nested `Doc` sub-objects lazily into `overlay`
    /// so subsequent reads preserve JS identity (`Rc::ptr_eq`).
    pub fn get(&self, key: &str) -> V {
        let mut p = self.props.borrow_mut();
        match &mut *p {
            Props::Owned(entries) => entries
                .iter()
                .find(|(k, _)| k.as_str() == key)
                .map(|(_, v)| v.clone())
                .unwrap_or(V::Undef),
            Props::Doc { base, overlay } => read_through(base, &[], Some(&base.obj), overlay, key),
            Props::Sub { base, path, overlay } => {
                read_through(base, path, follow_obj_path(&base.obj, path), overlay, key)
            }
        }
    }

    pub fn set(&self, key: Atom, val: V) {
        let mut p = self.props.borrow_mut();
        match &mut *p {
            Props::Owned(entries) => {
                if let Some((_, slot)) = entries
                    .iter_mut()
                    .find(|(k, _)| k.ptr_eq(&key) || k.as_str() == key.as_str())
                {
                    *slot = val;
                    return;
                }
                if let Some(idx) = parse_array_index(key.as_str()) {
                    let pos = entries
                        .iter()
                        .position(|(k, _)| match parse_array_index(k.as_str()) {
                            Some(other) => other > idx,
                            None => true,
                        })
                        .unwrap_or(entries.len());
                    entries.insert(pos, (key, val));
                } else {
                    entries.push((key, val));
                }
            }
            Props::Doc { overlay, .. } | Props::Sub { overlay, .. } => {
                if let Some((_, slot)) = overlay
                    .iter_mut()
                    .find(|(k, _)| k.ptr_eq(&key) || k.as_str() == key.as_str())
                {
                    *slot = Some(val);
                } else {
                    overlay.push((key, Some(val)));
                }
            }
        }
    }

    pub fn delete(&self, key: &str) -> bool {
        let mut p = self.props.borrow_mut();
        match &mut *p {
            Props::Owned(entries) => {
                if let Some(pos) = entries.iter().position(|(k, _)| k.as_str() == key) {
                    entries.remove(pos);
                    true
                } else {
                    false
                }
            }
            Props::Doc { overlay, .. } | Props::Sub { overlay, .. } => {
                if let Some((_, slot)) = overlay.iter_mut().find(|(k, _)| k.as_str() == key) {
                    *slot = None;
                } else {
                    overlay.push((Atom::new(key), None));
                }
                true
            }
        }
    }

    pub fn to_obj(&self) -> Obj {
        self.copied(&mut Vec::new())
    }

    /// The whole object. What was never read or changed is copied from the document as it is.
    fn copied(&self, seen: &mut Vec<usize>) -> Obj {
        let p = self.props.borrow();
        let (base, overlay) = match &*p {
            Props::Owned(entries) => {
                // Already in key order, and no key is there twice.
                return Obj { entries: entries.iter().map(|(k, v)| (k.clone(), v.to_val_inner(seen))).collect() };
            }
            Props::Doc { base, overlay } => (Some(&base.obj), overlay),
            Props::Sub { base, path, overlay } => (follow_obj_path(&base.obj, path), overlay),
        };
        let base = base.map_or(&[][..], |o| o.entries.as_slice());
        let mut obj = Obj::with_capacity(base.len() + overlay.len());
        for (k, v) in base {
            match overlay.iter().find(|(ok, _)| ok.ptr_eq(k)) {
                None => obj.entries.push((k.clone(), v.clone())),
                Some((_, Some(changed))) => obj.entries.push((k.clone(), changed.to_val_inner(seen))),
                Some((_, None)) => {}
            }
        }
        for (k, v) in overlay {
            if let Some(v) = v.as_ref().filter(|_| !base.iter().any(|(bk, _)| bk.ptr_eq(k))) {
                obj.set(k.clone(), v.to_val_inner(seen));
            }
        }
        obj
    }

    pub fn to_doc(&self, seq: u64) -> DocRef {
        Doc::new(seq, self.to_obj())
    }
}

/// Whether a name outlives the tick. Those that start with `_` do not, but for the id of an object.
pub fn is_shown(key: &Atom, is_top: bool) -> bool {
    !key.as_str().starts_with('_') || is_top && key.as_str() == "_id"
}

/// Whether something inside does not outlive the tick.
fn has_hidden(v: &Val) -> bool {
    match v {
        Val::Obj(o) => o.entries.iter().any(|(k, v)| !is_shown(k, false) || v.is_undef() || has_hidden(v)),
        Val::Arr(all) => all.iter().any(has_hidden),
        _ => false,
    }
}

/// Reads `key` of the document's object at `path`. A nested value goes into `overlay`, so that the
/// next read gives the same one.
fn read_through(
    doc: &DocRef,
    path: &[Atom],
    obj: Option<&Obj>,
    overlay: &mut Vec<(Atom, Option<V>)>,
    key: &str,
) -> V {
    if let Some((_, ov)) = overlay.iter().find(|(k, _)| k.as_str() == key) {
        return ov.clone().unwrap_or(V::Undef);
    }
    let Some((name, val)) = obj.and_then(|o| o.entries.iter().find(|(k, _)| k.as_str() == key)) else {
        return V::Undef;
    };
    let v = match val {
        Val::Obj(_) => V::Obj(Rc::new(Node {
            props: RefCell::new(Props::Sub {
                base: doc.clone(),
                path: path.iter().chain([name]).cloned().collect(),
                overlay: Vec::new(),
            }),
        })),
        Val::Arr(_) => V::from_val(val),
        plain => return V::from_val(plain),
    };
    overlay.push((name.clone(), Some(v.clone())));
    v
}

fn follow_obj_path<'a>(mut cur: &'a Obj, path: &[Atom]) -> Option<&'a Obj> {
    for seg in path {
        match cur.get(seg.as_str()) {
            Some(Val::Obj(next)) => cur = next,
            _ => return None,
        }
    }
    Some(cur)
}

fn sort_js_keys(keys: &mut [Atom]) {
    // ECMA-262 OwnPropertyKeys: array indices ascending, then remaining keys in existing order.
    keys.sort_by(|a, b| match (parse_array_index(a.as_str()), parse_array_index(b.as_str())) {
        (Some(ia), Some(ib)) => ia.cmp(&ib),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
}

impl V {
    pub fn str(s: impl Into<Box<str>>) -> Self {
        V::Str(s.into())
    }

    pub fn obj(node: Rc<Node>) -> Self {
        V::Obj(node)
    }

    pub fn arr(items: Vec<V>) -> Self {
        V::Arr(Rc::new(RefCell::new(items)))
    }

    pub fn empty_obj() -> Self {
        V::Obj(Node::empty())
    }

    pub fn seen(&self) -> Seen<'_> {
        match self {
            V::Undef => Seen::Undef,
            V::Null => Seen::Null,
            V::Bool(b) => Seen::Bool(*b),
            V::Num(n) => Seen::Num(*n),
            V::Str(s) => Seen::Str(s),
            V::Obj(_) | V::Arr(_) => Seen::Nested,
        }
    }

    /// `Node::is_still` for any value.
    fn is_like(&self, was: &Val) -> bool {
        match (self, was) {
            (V::Null, Val::Null) => true,
            (V::Bool(a), Val::Bool(b)) => a == b,
            (V::Num(a), Val::Num(b)) => a.to_bits() == b.to_bits() || *a == 0.0 && *b == 0.0,
            (V::Str(a), Val::Str(b)) => a == b,
            (V::Obj(o), Val::Obj(was)) => o.is_like(was, false),
            (V::Arr(all), Val::Arr(was)) => {
                let all = all.borrow();
                all.len() == was.len() && all.iter().zip(was).all(|(now, was)| now.is_like(was))
            }
            _ => false,
        }
    }

    pub fn from_val(v: &Val) -> Self {
        match v {
            Val::Undef => V::Undef,
            Val::Null => V::Null,
            Val::Bool(b) => V::Bool(*b),
            Val::Num(n) => V::Num(*n),
            Val::Str(s) => V::Str(s.clone()),
            Val::Obj(o) => V::Obj(Node::from_obj(o)),
            Val::Arr(a) => V::Arr(Rc::new(RefCell::new(a.iter().map(V::from_val).collect()))),
        }
    }

    pub fn to_val(&self) -> Val {
        let mut seen = Vec::new();
        self.to_val_inner(&mut seen)
    }

    fn to_val_inner(&self, seen: &mut Vec<usize>) -> Val {
        match self {
            V::Undef => Val::Undef,
            V::Null => Val::Null,
            V::Bool(b) => Val::Bool(*b),
            V::Num(n) => Val::Num(*n),
            V::Str(s) => Val::Str(s.clone()),
            V::Obj(node) => {
                let ptr = Rc::as_ptr(node) as usize;
                if seen.contains(&ptr) {
                    return Val::Null;
                }
                seen.push(ptr);
                let o = node.copied(seen);
                seen.pop();
                Val::Obj(o)
            }
            V::Arr(a) => {
                let ptr = Rc::as_ptr(a) as usize;
                if seen.contains(&ptr) {
                    return Val::Null;
                }
                seen.push(ptr);
                let items = a
                    .borrow()
                    .iter()
                    .map(|x| x.to_val_inner(seen))
                    .collect();
                seen.pop();
                Val::Arr(items)
            }
        }
    }

    pub fn as_obj(&self) -> Option<&Rc<Node>> {
        match self {
            V::Obj(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&Rc<RefCell<Vec<V>>>> {
        match self {
            V::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            V::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            V::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn is_object_like(&self) -> bool {
        matches!(self, V::Obj(_) | V::Arr(_))
    }

    pub fn is_plain_obj(&self) -> bool {
        matches!(self, V::Obj(_))
    }

    pub fn is_array(&self) -> bool {
        matches!(self, V::Arr(_))
    }

    pub fn ptr_eq(&self, other: &V) -> bool {
        match (self, other) {
            (V::Obj(a), V::Obj(b)) => Rc::ptr_eq(a, b),
            (V::Arr(a), V::Arr(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub fn get(&self, key: &str) -> V {
        match self {
            V::Obj(n) => n.get(key),
            V::Arr(a) => {
                if let Some(i) = parse_array_index(key) {
                    a.borrow().get(i as usize).cloned().unwrap_or(V::Undef)
                } else {
                    V::Undef
                }
            }
            _ => V::Undef,
        }
    }

    pub fn set(&self, key: Atom, val: V) {
        match self {
            V::Obj(n) => n.set(key, val),
            V::Arr(a) => {
                if let Some(i) = parse_array_index(key.as_str()) {
                    let idx = i as usize;
                    let mut v = a.borrow_mut();
                    if idx >= v.len() {
                        v.resize(idx + 1, V::Undef);
                    }
                    v[idx] = val;
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// RoomObjects: JS-key-ordered collection with near(x, y) spatial index
// ---------------------------------------------------------------------------

pub struct RoomObjects {
    entries: Vec<(Atom, Rc<Node>)>,
    /// O(1) lookup from object ID -> index in `entries`.
    by_id: util::hash::FxHashMap<Atom, usize>,
    /// Per-tile index `[y * 50 + x]` -> indices into `entries`.
    /// Always there until the room is dropped.
    tiles: Option<Box<[Vec<u32>; 2500]>>,
    /// Indices of currently non-empty tile buckets (O(objects) clear/rebuild).
    dirty_tiles: Vec<u16>,
    /// When true (any object has non-integer / non-numeric / out-of-range x, y),
    /// `near(x, y)` falls back to full scan to preserve exact JS `==` semantics.
    index_poisoned: bool,
}

thread_local! {
    /// Making the lists of 2500 tiles takes longer than many a room, so the next one gets them.
    static EMPTY_TILES: std::cell::Cell<Option<Box<[Vec<u32>; 2500]>>> = const { std::cell::Cell::new(None) };
}

impl Drop for RoomObjects {
    fn drop(&mut self) {
        // After a panic nobody knows whether every list that is in use was noted.
        if std::thread::panicking() {
            return;
        }
        self.clear();
        let _ = EMPTY_TILES.try_with(|kept| kept.set(self.tiles.take()));
    }
}

impl Default for RoomObjects {
    fn default() -> Self {
        Self::new()
    }
}

impl RoomObjects {
    /// Without objects, on the tiles of the room that this thread worked out before.
    pub fn new() -> Self {
        let tiles = EMPTY_TILES.take().unwrap_or_else(|| {
            let tiles: Vec<Vec<u32>> = (0..2500).map(|_| Vec::new()).collect();
            tiles.into_boxed_slice().try_into().ok().unwrap()
        });
        Self {
            entries: Vec::new(),
            by_id: util::hash::FxHashMap::default(),
            tiles: Some(tiles),
            dirty_tiles: Vec::new(),
            index_poisoned: false,
        }
    }

    fn tiles(&self) -> &[Vec<u32>; 2500] {
        self.tiles.as_deref().expect("a room that was dropped")
    }

    fn tiles_mut(&mut self) -> &mut [Vec<u32>; 2500] {
        self.tiles.as_deref_mut().expect("a room that was dropped")
    }

    /// Clears all objects while retaining tile-grid and map heap capacity.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.by_id.clear();
        for tile in std::mem::take(&mut self.dirty_tiles) {
            self.tiles_mut()[tile as usize].clear();
        }
        self.index_poisoned = false;
    }

    /// Replaces contents with `docs` in O(N) while reusing existing allocations.
    pub fn load_docs(&mut self, docs: impl IntoIterator<Item = DocRef>) {
        self.clear();
        let docs = docs.into_iter();
        self.entries.reserve(docs.size_hint().0);
        self.by_id.reserve(docs.size_hint().0);
        for doc in docs {
            if let Some(id) = doc.facts().id.clone() {
                self.insert(id, Node::from_doc(doc));
            }
        }
    }

    pub fn from_docs(docs: impl IntoIterator<Item = DocRef>) -> Self {
        let mut ro = Self::new();
        ro.load_docs(docs);
        ro
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub fn get(&self, id: &str) -> Option<Rc<Node>> {
        self.by_id
            .get(id)
            .and_then(|&idx| self.entries.get(idx))
            .map(|(_, v)| v.clone())
    }

    #[inline]
    fn push_tile_index(&mut self, idx: usize, node: &Node) -> bool {
        match valid_tile_coords(node) {
            Some((x, y)) => {
                let ti = (y as usize) * 50 + (x as usize);
                let here = &mut self.tiles_mut()[ti];
                here.push(idx as u32);
                if here.len() == 1 {
                    self.dirty_tiles.push(ti as u16);
                }
                true
            }
            None => {
                self.index_poisoned = true;
                false
            }
        }
    }

    pub fn insert(&mut self, id: Atom, node: Rc<Node>) {
        if let Some(&idx) = self.by_id.get(id.as_str()) {
            self.entries[idx].1 = node;
            self.rebuild_index();
            return;
        }
        let idx = self.entries.len();
        if !self.index_poisoned {
            self.push_tile_index(idx, &node);
        }
        self.by_id.insert(id.clone(), idx);
        self.entries.push((id, node));
    }

    pub fn remove(&mut self, id: &str) -> Option<Rc<Node>> {
        let pos = self.by_id.remove(id)?;
        let (_, node) = self.entries.remove(pos);
        for (i, (k, _)) in self.entries.iter().enumerate().skip(pos) {
            if let Some(slot) = self.by_id.get_mut(k.as_str()) {
                *slot = i;
            }
        }
        self.rebuild_index();
        Some(node)
    }

    /// Lets `near` find an object on the tile it has just moved to.
    pub fn moved(&mut self, id: &str) {
        let Some(&idx) = self.by_id.get(id) else { return };
        if self.index_poisoned {
            return;
        }
        let node = self.entries[idx].1.clone();
        let is_known = valid_tile_coords(&node)
            .is_some_and(|(x, y)| self.tiles()[y as usize * 50 + x as usize].contains(&(idx as u32)));
        if !is_known {
            self.push_tile_index(idx, &node);
        }
    }

    /// Key-snapshot iteration matching JS `Object.keys(roomObjects)` ordering.
    pub fn keys_snapshot(&self) -> Vec<Atom> {
        let mut keys: Vec<Atom> = self.entries.iter().map(|(k, _)| k.clone()).collect();
        sort_js_keys(&mut keys);
        keys
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Atom, &Rc<Node>)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }

    pub fn rebuild_index(&mut self) {
        self.index_poisoned = false;
        for tile in std::mem::take(&mut self.dirty_tiles) {
            self.tiles_mut()[tile as usize].clear();
        }
        for idx in 0..self.entries.len() {
            let node = self.entries[idx].1.clone();
            if !self.push_tile_index(idx, &node) {
                break;
            }
        }
    }

    /// Returns objects at tile `(x, y)` in JS key order, falling back to full scan
    /// whenever any object has non-integer/non-numeric coordinates.
    pub fn near(&self, x: i32, y: i32) -> Vec<Rc<Node>> {
        if self.index_poisoned || !(0..50).contains(&x) || !(0..50).contains(&y) {
            return self
                .entries
                .iter()
                .filter(|(_, n)| {
                    to_number(&n.get("x")) == x as f64 && to_number(&n.get("y")) == y as f64
                })
                .map(|(_, n)| n.clone())
                .collect();
        }
        let bucket = &self.tiles()[(y as usize) * 50 + (x as usize)];
        let mut out = Vec::with_capacity(bucket.len());
        for &idx in bucket {
            if let Some((_, n)) = self.entries.get(idx as usize) {
                // Re-verify live coordinates in case the object moved in-place this tick.
                if to_number(&n.get("x")) == x as f64 && to_number(&n.get("y")) == y as f64 {
                    out.push(n.clone());
                }
            }
        }
        out
    }

    pub fn is_index_poisoned(&self) -> bool {
        self.index_poisoned
    }
}

fn valid_tile_coords(node: &Node) -> Option<(u8, u8)> {
    let at = |key| node.look(key, |v| if let Seen::Num(n) = v { Some(n) } else { None });
    match (at("x"), at("y")) {
        (Some(x), Some(y))
            if x.is_finite()
                && y.is_finite()
                && x.fract() == 0.0
                && y.fract() == 0.0
                && (0.0..50.0).contains(&x)
                && (0.0..50.0).contains(&y) =>
        {
            Some((x as u8, y as u8))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Lodash 3.10.1 semantic helpers
// ---------------------------------------------------------------------------

/// JS truthiness (`Boolean(v)`).
#[inline]
pub fn truthy(v: &V) -> bool {
    match v {
        V::Undef | V::Null => false,
        V::Bool(b) => *b,
        V::Num(n) => *n != 0.0 && !n.is_nan(),
        V::Str(s) => !s.is_empty(),
        V::Obj(_) | V::Arr(_) => true,
    }
}

/// JS `ToNumber(v)`.
pub fn to_number(v: &V) -> f64 {
    match v {
        V::Undef => f64::NAN,
        V::Null => 0.0,
        V::Bool(true) => 1.0,
        V::Bool(false) => 0.0,
        V::Num(n) => *n,
        V::Str(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                0.0
            } else if trimmed == "Infinity" || trimmed == "+Infinity" {
                f64::INFINITY
            } else if trimmed == "-Infinity" {
                f64::NEG_INFINITY
            } else if let Some(hex) = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
            {
                u64::from_str_radix(hex, 16)
                    .map(|n| n as f64)
                    .unwrap_or(f64::NAN)
            } else {
                trimmed.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        V::Obj(_) => f64::NAN,
        V::Arr(a) => {
            let b = a.borrow();
            match b.len() {
                0 => 0.0,
                1 => to_number(&b[0]),
                _ => f64::NAN,
            }
        }
    }
}

/// JS `ToString(v)`.
pub fn to_js_string(v: &V) -> String {
    match v {
        V::Undef => "undefined".to_string(),
        V::Null => "null".to_string(),
        V::Bool(true) => "true".to_string(),
        V::Bool(false) => "false".to_string(),
        V::Num(n) => format_js_number(*n),
        V::Str(s) => s.to_string(),
        V::Obj(_) => "[object Object]".to_string(),
        V::Arr(a) => a
            .borrow()
            .iter()
            .map(|el| match el {
                V::Undef | V::Null => String::new(),
                other => to_js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
    }
}

/// JS `parseInt(s, radix)`.
pub fn parse_int(s: &str, radix: i32) -> f64 {
    let trimmed = s.trim_start();
    if trimmed.is_empty() {
        return f64::NAN;
    }
    let (neg, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
    };
    let (base, digits) = if radix == 0 {
        if let Some(r) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            (16u32, r)
        } else {
            (10u32, rest)
        }
    } else if (2..=36).contains(&radix) {
        let r = if radix == 16 {
            rest.strip_prefix("0x")
                .or_else(|| rest.strip_prefix("0X"))
                .unwrap_or(rest)
        } else {
            rest
        };
        (radix as u32, r)
    } else {
        return f64::NAN;
    };
    let mut acc = 0.0f64;
    let mut found = false;
    for ch in digits.chars() {
        if let Some(d) = ch.to_digit(base) {
            acc = acc * (base as f64) + (d as f64);
            found = true;
        } else {
            break;
        }
    }
    if !found {
        f64::NAN
    } else if neg {
        -acc
    } else {
        acc
    }
}

/// `JSON.stringify(v)` preserving JS key order and omitting `undefined` object values.
pub fn stringify(v: &V) -> String {
    let mut out = String::new();
    write_v_json(&mut out, v);
    out
}

fn write_v_json(out: &mut String, v: &V) {
    match v {
        V::Undef | V::Null => out.push_str("null"),
        V::Bool(true) => out.push_str("true"),
        V::Bool(false) => out.push_str("false"),
        V::Num(n) => {
            if n.is_finite() {
                out.push_str(&format_js_number(*n));
            } else {
                out.push_str("null");
            }
        }
        V::Str(s) => json::write_json_string(out, s),
        V::Arr(a) => {
            out.push('[');
            for (i, item) in a.borrow().iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_v_json(out, item);
            }
            out.push(']');
        }
        V::Obj(n) => {
            out.push('{');
            let mut first = true;
            for k in n.keys() {
                let child = n.get(k.as_str());
                if matches!(child, V::Undef) {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                json::write_json_string(out, k.as_str());
                out.push(':');
                write_v_json(out, &child);
            }
            out.push('}');
        }
    }
}

/// lodash 3.10.1 `_.cloneDeep(value)`.
pub fn clone_deep(v: &V) -> V {
    match v {
        V::Obj(n) => {
            let copy = Node::empty();
            for k in n.keys() {
                copy.set(k.clone(), clone_deep(&n.get(k.as_str())));
            }
            V::Obj(copy)
        }
        V::Arr(a) => {
            let items: Vec<V> = a.borrow().iter().map(clone_deep).collect();
            V::Arr(Rc::new(RefCell::new(items)))
        }
        primitive => primitive.clone(),
    }
}

/// lodash 3.10.1 `_.assign(target, source)` (shallow copy of own keys).
pub fn assign(target: &Rc<Node>, source: &Rc<Node>) {
    for k in source.keys() {
        let v = source.get(k.as_str());
        target.set(k, v);
    }
}

/// lodash 3.10.1 `_.merge(target, source)`:
/// - Merges plain objects recursively in-place.
/// - Merges arrays **index-wise** (preserving untouched trailing elements of `target`!).
/// - Skips `undefined` source values when target already has a defined value.
pub fn merge(target: &V, source: &V) {
    match (target, source) {
        (V::Obj(t), V::Obj(s)) => {
            for k in s.keys() {
                let sv = s.get(k.as_str());
                let tv = t.get(k.as_str());
                match (&tv, &sv) {
                    (_, V::Undef) if !matches!(tv, V::Undef) => {}
                    (V::Obj(_), V::Obj(_)) | (V::Arr(_), V::Arr(_)) => {
                        merge(&tv, &sv);
                    }
                    (_, V::Obj(_)) | (_, V::Arr(_)) => {
                        t.set(k, clone_deep(&sv));
                    }
                    _ => {
                        t.set(k, sv);
                    }
                }
            }
        }
        (V::Arr(ta), V::Arr(sa)) => {
            let s_items: Vec<V> = sa.borrow().clone();
            let mut t_items = ta.borrow_mut();
            for (i, sv) in s_items.into_iter().enumerate() {
                if i < t_items.len() {
                    let tv = t_items[i].clone();
                    match (&tv, &sv) {
                        (_, V::Undef) if !matches!(tv, V::Undef) => {}
                        (V::Obj(_), V::Obj(_)) | (V::Arr(_), V::Arr(_)) => {
                            drop(t_items);
                            merge(&tv, &sv);
                            t_items = ta.borrow_mut();
                        }
                        (_, V::Obj(_)) | (_, V::Arr(_)) => {
                            t_items[i] = clone_deep(&sv);
                        }
                        _ => {
                            t_items[i] = sv;
                        }
                    }
                } else {
                    t_items.push(match &sv {
                        V::Obj(_) | V::Arr(_) => clone_deep(&sv),
                        _ => sv,
                    });
                }
            }
        }
        _ => {}
    }
}

/// lodash 3.10.1 `_.isEqual(a, b)` (deep structural equality).
pub fn is_equal(a: &V, b: &V) -> bool {
    match (a, b) {
        (V::Undef, V::Undef) | (V::Null, V::Null) => true,
        (V::Bool(x), V::Bool(y)) => x == y,
        (V::Num(x), V::Num(y)) => (x.is_nan() && y.is_nan()) || x == y,
        (V::Str(x), V::Str(y)) => x == y,
        (V::Arr(x), V::Arr(y)) => {
            if Rc::ptr_eq(x, y) {
                return true;
            }
            let xb = x.borrow();
            let yb = y.borrow();
            xb.len() == yb.len() && xb.iter().zip(yb.iter()).all(|(l, r)| is_equal(l, r))
        }
        (V::Obj(x), V::Obj(y)) => {
            if Rc::ptr_eq(x, y) {
                return true;
            }
            let xk = x.keys();
            let yk = y.keys();
            if xk.len() != yk.len() {
                return false;
            }
            for k in &xk {
                if !y.has(k.as_str()) {
                    return false;
                }
                if !is_equal(&x.get(k.as_str()), &y.get(k.as_str())) {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom;

    #[test]
    fn merge_handles_index_wise_arrays_and_undefined() {
        let target = V::empty_obj();
        let t_arr = V::arr(vec![V::Num(1.0), V::Num(2.0), V::Num(3.0)]);
        target.set(atom!("a"), t_arr);
        target.set(atom!("keep"), V::Num(10.0));

        let src = V::empty_obj();
        src.set(atom!("a"), V::arr(vec![V::Num(9.0), V::Undef]));
        src.set(atom!("keep"), V::Undef);
        merge(&target, &src);

        assert_eq!(stringify(&target), r#"{"a":[9,2,3],"keep":10}"#);
    }

    #[test]
    fn doc_overlay_preserves_identity_and_lazy_sub() {
        let mut inner = Obj::new();
        inner.set(atom!("energy"), Val::Num(300.0));
        let mut root = Obj::new();
        root.set(atom!("_id"), Val::str("abc"));
        root.set(atom!("store"), Val::Obj(inner));
        let doc = Doc::new(1, root);

        let node = Node::from_doc(doc.clone());
        assert!(node.is_untouched());
        let s1 = node.get("store");
        let s2 = node.get("store");
        assert!(s1.ptr_eq(&s2));
        s1.set(atom!("energy"), V::Num(250.0));
        assert_eq!(node.get("store").get("energy").as_f64(), Some(250.0));
        // Backing immutable Doc is unchanged!
        assert_eq!(
            doc.get("store").unwrap().as_obj().unwrap().get("energy"),
            Some(&Val::Num(300.0))
        );
    }

    #[test]
    fn a_changed_object_is_copied_in_key_order() {
        let text = r#"{"7":1,"_id":"abc","body":[{"hits":5}],"gone":1,"store":{"energy":3,"H":2},"back":4}"#;
        let Val::Obj(obj) = Val::from_json(&json::parse(text).unwrap()) else { panic!() };
        let node = Node::from_doc(Doc::new(1, obj));
        let store = node.get("store");
        store.set(atom!("H"), V::Undef);
        store.set(atom!("O"), V::Num(9.0));
        node.delete("gone");
        node.delete("back");
        node.set(atom!("back"), V::Num(5.0));
        node.set(atom!("new"), V::Bool(true));
        node.set(atom!("3"), V::Num(0.0));
        node.set(atom!("itself"), V::Obj(node.clone()));
        let copy = node.to_obj();
        let names: Vec<&str> = copy.keys().map(Atom::as_str).collect();
        assert_eq!(names, node.keys().iter().map(Atom::as_str).collect::<Vec<_>>());
        assert!(copy.to_json_string().starts_with(
            r#"{"3":0,"7":1,"_id":"abc","body":[{"hits":5}],"store":{"energy":3,"O":9},"back":5,"new":true,"itself":{"#
        ));
    }

    #[test]
    fn near_falls_back_on_non_integer_coords() {
        let mut ro = RoomObjects::new();
        let a = Node::empty();
        a.set(atom!("x"), V::Num(5.0));
        a.set(atom!("y"), V::Num(5.0));
        ro.insert(atom!("a"), a);
        assert!(!ro.is_index_poisoned());
        assert_eq!(ro.near(5, 5).len(), 1);

        let b = Node::empty();
        b.set(atom!("x"), V::str("5"));
        b.set(atom!("y"), V::Num(5.0));
        ro.insert(atom!("b"), b);
        assert!(ro.is_index_poisoned());
        assert_eq!(ro.near(5, 5).len(), 2);
    }

    #[test]
    fn lodash_helpers() {
        assert!(!truthy(&V::Undef));
        assert!(!truthy(&V::Null));
        assert!(!truthy(&V::Num(0.0)));
        assert!(!truthy(&V::Num(f64::NAN)));
        assert!(!truthy(&V::str("")));
        assert!(truthy(&V::empty_obj()));
        assert!(truthy(&V::arr(vec![])));
        assert_eq!(to_number(&V::str(" 42 ")), 42.0);
        assert_eq!(to_number(&V::Null), 0.0);
        assert!(to_number(&V::Undef).is_nan());
        assert_eq!(parse_int("0xff", 0), 255.0);
        assert_eq!(parse_int("  -17abc", 10), -17.0);
        assert_eq!(to_js_string(&V::Num(-0.0)), "0");
    }
}
