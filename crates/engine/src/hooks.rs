//! Frozen extension hooks for processor and engine lifecycle events.

use crate::doc::{parse_array_index, DocRef, Obj, Val};
use crate::live::seen_truthy;
use crate::world::World;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use util::hash::FxHashMap;
use util::json::write_json_string;

/// Hook callbacks fired inside P3 room processing.
#[derive(Default)]
pub struct ProcessorHooks {
    /// Records real energy/resource amounts for pickup, withdraw, drop, and transferEnergy
    /// (so history/tracker mods get exact amounts without altering vanilla `actionLog`).
    pub actionlog_amounts: Option<Arc<dyn Fn(&str, &str, &str, f64) + Send + Sync>>,
    /// Custom intent handlers registered by mods (`intent_name -> handler`).
    pub custom_intents: HashMap<String, Arc<dyn Fn(&str, &str, &Obj) + Send + Sync>>,
    /// What every throw of the dice in a room gives, for tests that need to know it.
    pub fixed_dice: Option<f64>,
}

/// One room's history of `history_chunk_size` ticks: how it was, and what changed in it.
#[derive(Clone, Debug)]
pub struct HistoryChunk {
    pub room: String,
    /// The first tick of these, a multiple of the chunk size.
    pub base: u64,
    pub timestamp_ms: u64,
    /// The tick that shows the whole room: `base`, or later when the server started later.
    pub first: u64,
    /// The room before the first of `ticks`.
    pub start: Vec<DocRef>,
    /// The tick, and every object that changed in it: its id, and what it became if it is still there.
    pub ticks: Vec<(u64, Vec<(String, Option<DocRef>)>)>,
}

impl HistoryChunk {
    /// The official layout (`driver/lib/history.js`): the whole room in the first tick, and in later
    /// ticks what differs from the tick before.
    pub fn to_json(&self) -> String {
        let mut order: Vec<&str> = self.start.iter().filter_map(|d| d.id()).collect();
        let mut now: FxHashMap<&str, &DocRef> = self.start.iter().filter_map(|d| Some((d.id()?, d))).collect();
        let (early, late) = self.ticks.split_at(self.ticks.partition_point(|(tick, _)| *tick <= self.first));
        for (id, doc) in early.iter().flat_map(|(_, changes)| changes) {
            match doc {
                Some(doc) => {
                    if now.insert(id, doc).is_none() && !order.contains(&id.as_str()) {
                        order.push(id);
                    }
                }
                None => {
                    now.remove(id.as_str());
                }
            }
        }
        let mut out = format!(
            r#"{{"timestamp":{},"room":"{}","base":{},"ticks":{{"{}":{{"#,
            self.timestamp_ms, self.room, self.base, self.first
        );
        let name = |out: &mut String, id: &str| {
            out.push_str(if out.ends_with('{') { "\"" } else { ",\"" });
            out.push_str(id);
            out.push_str("\":");
        };
        let entry = |out: &mut String, id: &str, value: &str| {
            name(out, id);
            out.push_str(value);
        };
        for id in order {
            if let Some(doc) = now.get(id) {
                entry(&mut out, id, doc.json());
            }
        }
        out.push('}');
        for (tick, changes) in late {
            out.push_str(&format!(r#","{tick}":{{"#));
            let last: FxHashMap<&str, usize> = changes.iter().enumerate().map(|(i, (id, _))| (id.as_str(), i)).collect();
            for (i, (id, doc)) in changes.iter().enumerate() {
                if last[id.as_str()] != i {
                    continue;
                }
                let Some(doc) = doc else {
                    if now.remove(id.as_str()).is_some() {
                        entry(&mut out, id, "null");
                    }
                    continue;
                };
                match now.insert(id, doc) {
                    None => entry(&mut out, id, doc.json()),
                    Some(before) => {
                        let diff = diff(&before.obj, &doc.obj);
                        if !diff.is_empty() {
                            name(&mut out, id);
                            diff.write_json(&mut out);
                        }
                    }
                }
            }
            out.push('}');
        }
        out.push_str("}}");
        out
    }
}

/// One change: the new value, or for an object or a list what changed inside it.
enum Change<'a> {
    Gone,
    To(&'a Val),
    Inside(Diff<'a>),
}

/// What changed in an object, by name, in the order in which JavaScript goes through names.
#[derive(Default)]
struct Diff<'a>(Vec<(Cow<'a, str>, Change<'a>)>);

impl<'a> Diff<'a> {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds a name that is not there yet.
    fn add(&mut self, key: Cow<'a, str>, change: Change<'a>) {
        let index = parse_array_index(&key);
        let is_after = |(other, _): &(Cow<str>, Change)| parse_array_index(other).is_none_or(|other| Some(other) > index);
        let at = index.and_then(|_| self.0.iter().position(is_after)).unwrap_or(self.0.len());
        self.0.insert(at, (key, change));
    }

    fn write_json(&self, out: &mut String) {
        out.push('{');
        let mut is_first = true;
        for (key, change) in &self.0 {
            if matches!(change, Change::To(Val::Undef)) {
                continue;
            }
            if !std::mem::take(&mut is_first) {
                out.push(',');
            }
            write_json_string(out, key);
            out.push(':');
            match change {
                Change::Gone => out.push_str("null"),
                Change::To(v) => v.write_json(out),
                Change::Inside(diff) => diff.write_json(out),
            }
        }
        out.push('}');
    }
}

/// What a reader has to change in `old` to get `new` (`@screeps/common` `getDiff`). The official game
/// leaves out a removed key of an inner object, which its readers then keep; here it becomes null.
fn diff<'a>(old: &'a Obj, new: &'a Obj) -> Diff<'a> {
    fn js_type(v: &Val) -> u8 {
        match v {
            Val::Undef => 0,
            Val::Null | Val::Arr(_) | Val::Obj(_) => 1,
            Val::Bool(_) => 2,
            Val::Num(_) => 3,
            Val::Str(_) => 4,
        }
    }
    /// The value at a place in a list or under a name in an object.
    fn inner<'v>(v: &'v Val, key: &str) -> Option<&'v Val> {
        match v {
            Val::Obj(o) => o.get(key),
            Val::Arr(all) => parse_array_index(key).and_then(|i| all.get(i as usize)),
            _ => None,
        }
    }
    fn names(v: &Val) -> Vec<(Cow<'_, str>, &Val)> {
        match v {
            Val::Obj(o) => o.entries.iter().map(|(k, v)| (Cow::Borrowed(k.as_str()), v)).collect(),
            Val::Arr(all) => all.iter().enumerate().map(|(i, v)| (Cow::Owned(i.to_string()), v)).collect(),
            _ => Vec::new(),
        }
    }
    fn inside<'a>(a: &'a Val, b: &'a Val) -> Diff<'a> {
        let mut changed = Diff::default();
        // By far the most lists are bodies, of which at most the hits of a few parts changed.
        if let (Val::Arr(was), Val::Arr(is)) = (a, b) {
            for i in 0..was.len().max(is.len()) {
                match (was.get(i), is.get(i)) {
                    (Some(a), Some(b)) if a == b => {}
                    (_, Some(b)) => changed.0.push((Cow::Owned(i.to_string()), Change::To(b))),
                    (_, None) => changed.0.push((Cow::Owned(i.to_string()), Change::Gone)),
                }
            }
            return changed;
        }
        for (k, v) in names(a) {
            match inner(b, &k) {
                Some(same) if same == v => {}
                Some(now) => changed.add(k, Change::To(now)),
                None => changed.add(k, Change::Gone),
            }
        }
        for (k, v) in names(b) {
            if inner(a, &k).is_none() {
                changed.add(k, Change::To(v));
            }
        }
        changed
    }
    let known = |o: &'a Obj, key: &str| o.get(key).filter(|v| !v.is_undef());
    let mut out = Diff::default();
    for (key, a) in &old.entries {
        if a.is_undef() {
            continue;
        }
        let name = Cow::Borrowed(key.as_str());
        let Some(b) = known(new, key.as_str()) else {
            out.add(name, Change::Gone);
            continue;
        };
        if js_type(a) != js_type(b) || seen_truthy(a.seen()) && !seen_truthy(b.seen()) {
            out.add(name, Change::To(b));
        } else if matches!(a, Val::Obj(_) | Val::Arr(_)) {
            let changed = inside(a, b);
            if !changed.is_empty() {
                out.add(name, Change::Inside(changed));
            }
        } else if *a != *b {
            out.add(name, Change::To(b));
        }
    }
    for (key, b) in &new.entries {
        if !b.is_undef() && known(old, key.as_str()).is_none() {
            out.add(Cow::Borrowed(key.as_str()), Change::To(b));
        }
    }
    out
}

/// Engine-level lifecycle hooks registered by compiled Rust mods or server host.
#[derive(Default)]
pub struct EngineHooks {
    pub init: Option<Arc<dyn Fn(&mut World) + Send + Sync>>,
    pub history_fill_gaps: Option<Arc<dyn Fn(&World, u64) + Send + Sync>>,
    /// Gets a room's history of `history_chunk_size` ticks. Runs inside the tick, so leave the writing
    /// of the text (`HistoryChunk::to_json`) to another thread.
    pub history_buffered: Option<Arc<dyn Fn(HistoryChunk) + Send + Sync>>,
    pub crons: Vec<(String, Arc<dyn Fn(&mut World, u64) + Send + Sync>)>,
    pub gen_room: Option<Arc<dyn Fn(&mut World, &str) + Send + Sync>>,
    pub main_loop_stage: Option<Arc<dyn Fn(&mut World, &str) + Send + Sync>>,
    pub next_tick_delay: Option<Arc<dyn Fn(&World, u64) -> u64 + Send + Sync>>,
}

impl std::fmt::Debug for ProcessorHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessorHooks")
            .field("actionlog_amounts", &self.actionlog_amounts.is_some())
            .field("custom_intents", &self.custom_intents.len())
            .finish()
    }
}

impl std::fmt::Debug for EngineHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineHooks")
            .field("crons", &self.crons.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Doc;

    fn doc(json: &str) -> DocRef {
        let Val::Obj(o) = Val::from_json(&util::json::parse(json).unwrap()) else { panic!("{json}") };
        Doc::new(1, o)
    }

    fn text(before: &DocRef, after: &DocRef) -> String {
        let mut out = String::new();
        diff(&before.obj, &after.obj).write_json(&mut out);
        out
    }

    #[test]
    fn a_difference_keeps_the_order_of_javascript() {
        let before = doc(r#"{"b":1,"7":1,"o":{"z":1,"9":1},"list":[1,2,3],"to":[1],"was":0,"same":[{"a":1}]}"#);
        let after = doc(r#"{"3":2,"b":2,"o":{"10":1,"9":2,"y":1},"list":[1,5],"to":{"0":1,"x":2},"was":null,"same":[{"a":1}]}"#);
        assert_eq!(
            text(&before, &after),
            r#"{"3":2,"7":null,"b":2,"o":{"9":2,"10":1,"z":null,"y":1},"list":{"1":5,"2":null},"to":{"x":2},"was":null}"#
        );
    }

    /// The answers of the official `getDiff` for the same objects, but for `gone`.
    #[test]
    fn a_later_tick_holds_only_what_differs() {
        let before = doc(
            r#"{"_id":"a","x":1,"y":2,"left":5,"log":{"move":null,"say":{"m":"hi"}},"body":[{"hits":100},{"hits":100}],"store":{"energy":5,"gone":1},"none":null,"same":{"a":1}}"#,
        );
        let after = doc(
            r#"{"_id":"a","x":0,"y":2,"log":{"move":{"x":1},"say":null},"body":[{"hits":100},{"hits":40}],"store":{"energy":9,"O":2},"none":{"b":1},"same":{"a":1},"new":true}"#,
        );
        assert_eq!(
            text(&before, &after),
            r#"{"x":0,"left":null,"log":{"move":{"x":1},"say":null},"body":{"1":{"hits":40}},"store":{"energy":9,"gone":null,"O":2},"none":{"b":1},"new":true}"#
        );
    }

    #[test]
    fn the_first_tick_shows_the_whole_room() {
        let (a, a2, b, c) = (doc(r#"{"_id":"a","x":1}"#), doc(r#"{"_id":"a","x":2}"#), doc(r#"{"_id":"b"}"#), doc(r#"{"_id":"c"}"#));
        let mut chunk = HistoryChunk {
            room: "W0N0".into(),
            base: 20,
            timestamp_ms: 7,
            first: 20,
            start: vec![a, b],
            ticks: vec![
                (20, vec![("b".into(), None)]),
                (22, vec![("a".into(), Some(a2.clone())), ("c".into(), Some(c))]),
                (23, vec![("a".into(), None), ("a".into(), Some(a2)), ("c".into(), None)]),
            ],
        };
        assert_eq!(
            chunk.to_json(),
            r#"{"timestamp":7,"room":"W0N0","base":20,"ticks":{"20":{"a":{"_id":"a","x":1}},"22":{"a":{"x":2},"c":{"_id":"c"}},"23":{"c":null}}}"#
        );
        // The server started in the middle of these ticks.
        chunk.first = 22;
        assert_eq!(
            chunk.to_json(),
            r#"{"timestamp":7,"room":"W0N0","base":20,"ticks":{"22":{"a":{"_id":"a","x":2},"c":{"_id":"c"}},"23":{"c":null}}}"#
        );
    }
}
