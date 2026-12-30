// mirror: @screeps/driver/lib/bulk.js
// parity: FAITHFUL
//! Exact Rust port of `@screeps/driver/lib/bulk.js`.
//!
//! Key fidelity rules:
//! - Holds live `V` references in update payloads and serializes ONLY at `execute()`,
//!   so existing truthy sub-object aliases vs new-object snapshots match vanilla.
//! - Strips keys starting with `_` recursively and deletes truthy `$loki` at
//!   update/insert time only.
//! - Throws (`Err(BulkError)`) when updating an object-valued property by ID without
//!   a live object reference.
//! - Monotonic temp insert counter (never reused on remove).
//! - Emits ops in exact vanilla order:
//!   `remove`/`inc`/`addToSet`/`pull` (call order) -> `$set` (first-touch order) -> `insert` (counter order).

use crate::doc::{Atom, Obj, Val};
use crate::live::{clone_deep, merge, truthy, Node, V};
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq)]
pub enum BulkError {
    ObjectDiffWithoutRef(String),
}

impl std::fmt::Display for BulkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BulkError::ObjectDiffWithoutRef(k) => {
                write!(f, "can not update an object diff property '{k}' without object reference")
            }
        }
    }
}

impl std::error::Error for BulkError {}

pub enum Target {
    Obj(Rc<Node>),
    Id(String),
    Temp(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub enum DbOp {
    Remove {
        id: String,
    },
    Inc {
        id: String,
        key: Atom,
        amount: f64,
    },
    AddToSet {
        id: String,
        key: Atom,
        value: Val,
    },
    Pull {
        id: String,
        key: Atom,
        value: Val,
    },
    Set {
        id: String,
        data: Obj,
    },
    Insert {
        temp_id: u64,
        data: Obj,
    },
}

pub struct Bulk {
    ops_cnt: usize,
    immediate: Vec<DbOp>,
    /// First-touch ordered pending `$set` updates holding live `V` references.
    updates: Vec<(String, Rc<Node>)>,
    /// Monotonic temp-ID inserts (never reused).
    inserts: Vec<(u64, Rc<Node>)>,
    next_temp: u64,
}

impl Default for Bulk {
    fn default() -> Self {
        Self::new()
    }
}

impl Bulk {
    pub fn new() -> Self {
        Self {
            ops_cnt: 0,
            immediate: Vec::new(),
            updates: Vec::new(),
            inserts: Vec::new(),
            next_temp: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.ops_cnt == 0
    }

    pub fn update(&mut self, target: Target, data: &V) -> Result<(), BulkError> {
        let cloned = clone_deep(data);
        let Some(data_node) = cloned.as_obj().cloned() else {
            return Ok(());
        };

        let resolved_id = match target {
            Target::Obj(obj) => {
                for k in data_node.keys() {
                    let val = data_node.get(k.as_str());
                    if val.is_object_like() {
                        let existing = obj.get(k.as_str());
                        let original = if truthy(&existing) {
                            existing
                        } else {
                            V::empty_obj()
                        };
                        merge(&original, &val);
                        data_node.set(k, original);
                    }
                }
                let target_v = V::Obj(obj.clone());
                merge(&target_v, &V::Obj(data_node.clone()));
                match obj.get("_id") {
                    V::Str(s) => s.to_string(),
                    V::Num(n) => util::num::format_js_number(n),
                    _ => return Ok(()),
                }
            }
            Target::Id(id) => {
                if id.is_empty() {
                    return Ok(());
                }
                for k in data_node.keys() {
                    let val = data_node.get(k.as_str());
                    if val.is_object_like() {
                        return Err(BulkError::ObjectDiffWithoutRef(k.to_string()));
                    }
                }
                id
            }
            Target::Temp(temp_id) => {
                for k in data_node.keys() {
                    let val = data_node.get(k.as_str());
                    if val.is_object_like() {
                        return Err(BulkError::ObjectDiffWithoutRef(k.to_string()));
                    }
                }
                self.ops_cnt += 1;
                remove_hidden(&V::Obj(data_node.clone()));
                if let Some((_, ins)) = self.inserts.iter().find(|(t, _)| *t == temp_id) {
                    extend_shallow(ins, &data_node);
                } else {
                    let slot = self.get_or_insert_update(&temp_id.to_string());
                    extend_shallow(&slot, &data_node);
                }
                return Ok(());
            }
        };

        self.ops_cnt += 1;
        remove_hidden(&V::Obj(data_node.clone()));

        if let Ok(temp_num) = resolved_id.parse::<u64>() {
            if let Some((_, ins)) = self.inserts.iter().find(|(t, _)| *t == temp_num) {
                extend_shallow(ins, &data_node);
                return Ok(());
            }
        }
        let slot = self.get_or_insert_update(&resolved_id);
        extend_shallow(&slot, &data_node);
        Ok(())
    }

    pub fn insert(&mut self, data: &V, id: Option<&str>) -> u64 {
        let cloned = clone_deep(data);
        let node = cloned.as_obj().cloned().unwrap_or_else(Node::empty);
        remove_hidden(&V::Obj(node.clone()));
        if let Some(id_str) = id {
            if !id_str.is_empty() {
                node.set(crate::atom!("_id"), V::str(id_str));
            }
        }
        self.ops_cnt += 1;
        self.next_temp += 1;
        let temp_id = self.next_temp;
        self.inserts.push((temp_id, node));
        temp_id
    }

    pub fn remove(&mut self, target: Target) {
        self.ops_cnt += 1;
        match target {
            Target::Temp(temp_id) => {
                // Monotonic temp counter: NEVER decrement `next_temp`.
                self.inserts.retain(|(t, _)| *t != temp_id);
            }
            Target::Id(id) => {
                if id.is_empty() {
                    self.ops_cnt -= 1;
                    return;
                }
                self.immediate.push(DbOp::Remove { id });
            }
            Target::Obj(obj) => {
                if let V::Str(id) = obj.get("_id") {
                    self.immediate.push(DbOp::Remove { id: id.to_string() });
                } else {
                    self.ops_cnt -= 1;
                }
            }
        }
    }

    pub fn inc(&mut self, target: Target, key: Atom, amount: f64) {
        let id = match target {
            Target::Obj(obj) => {
                let cur = match obj.get(key.as_str()) {
                    V::Num(n) => n,
                    other if truthy(&other) => crate::live::to_number(&other),
                    _ => 0.0,
                };
                obj.set(key.clone(), V::Num(cur + amount));
                match obj.get("_id") {
                    V::Str(s) => s.to_string(),
                    _ => return,
                }
            }
            Target::Id(s) if !s.is_empty() => s,
            Target::Temp(t) => t.to_string(),
            _ => return,
        };
        self.ops_cnt += 1;
        self.immediate.push(DbOp::Inc { id, key, amount });
    }

    pub fn add_to_set(&mut self, target: Target, key: Atom, value: Val) {
        let id = match target {
            Target::Obj(obj) => match obj.get("_id") {
                V::Str(s) => s.to_string(),
                _ => return,
            },
            Target::Id(s) if !s.is_empty() => s,
            Target::Temp(t) => t.to_string(),
            _ => return,
        };
        self.ops_cnt += 1;
        self.immediate.push(DbOp::AddToSet { id, key, value });
    }

    pub fn pull(&mut self, target: Target, key: Atom, value: Val) {
        let id = match target {
            Target::Obj(obj) => match obj.get("_id") {
                V::Str(s) => s.to_string(),
                _ => return,
            },
            Target::Id(s) if !s.is_empty() => s,
            Target::Temp(t) => t.to_string(),
            _ => return,
        };
        self.ops_cnt += 1;
        self.immediate.push(DbOp::Pull { id, key, value });
    }

    /// Serializes all pending operations at execute time in exact vanilla order.
    pub fn execute(mut self) -> Vec<DbOp> {
        if self.ops_cnt == 0 {
            return Vec::new();
        }
        let mut ops = std::mem::take(&mut self.immediate);
        for (id, node) in self.updates {
            ops.push(DbOp::Set {
                id,
                data: node.to_obj(),
            });
        }
        for (temp_id, node) in self.inserts {
            ops.push(DbOp::Insert {
                temp_id,
                data: node.to_obj(),
            });
        }
        ops
    }

    fn get_or_insert_update(&mut self, id: &str) -> Rc<Node> {
        if let Some((_, existing)) = self.updates.iter().find(|(k, _)| k == id) {
            return existing.clone();
        }
        let node = Node::empty();
        self.updates.push((id.to_string(), node.clone()));
        node
    }
}

fn extend_shallow(dst: &Rc<Node>, src: &Rc<Node>) {
    for k in src.keys() {
        let v = src.get(k.as_str());
        dst.set(k, v);
    }
}

fn remove_hidden(v: &V) {
    match v {
        V::Obj(node) => {
            for k in node.keys() {
                let ks = k.as_str();
                if ks.starts_with('_') {
                    node.delete(ks);
                    continue;
                }
                let child = node.get(ks);
                if child.is_object_like() {
                    remove_hidden(&child);
                }
            }
            if truthy(&node.get("$loki")) {
                node.delete("$loki");
            }
        }
        V::Arr(a) => {
            let items: Vec<V> = a.borrow().clone();
            for item in items {
                remove_hidden(&item);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom;

    #[test]
    fn bulk_alias_serializes_at_execute_and_strips_hidden() {
        let live = Node::empty();
        live.set(atom!("_id"), V::str("obj1"));
        let store = V::empty_obj();
        store.set(atom!("energy"), V::Num(100.0));
        live.set(atom!("store"), store);

        let mut bulk = Bulk::new();
        let patch = V::empty_obj();
        let p_store = V::empty_obj();
        p_store.set(atom!("energy"), V::Num(50.0));
        p_store.set(atom!("_secret"), V::Num(999.0));
        patch.set(atom!("store"), p_store);
        patch.set(atom!("$loki"), V::Num(7.0));
        bulk.update(Target::Obj(live.clone()), &patch).unwrap();

        // Mutate the live aliased sub-object BEFORE execute()!
        live.get("store").set(atom!("energy"), V::Num(25.0));

        let ops = bulk.execute();
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            DbOp::Set { id, data } => {
                assert_eq!(id, "obj1");
                assert!(data.get("$loki").is_none());
                let s = data.get("store").unwrap().as_obj().unwrap();
                assert_eq!(s.get("energy"), Some(&Val::Num(25.0)));
                assert!(s.get("_secret").is_none());
            }
            other => panic!("expected Set, got {other:?}"),
        }
    }

    #[test]
    fn bulk_ordering_temp_monotonic_and_id_object_error() {
        let mut bulk = Bulk::new();
        let patch = V::empty_obj();
        patch.set(atom!("store"), V::empty_obj());
        assert!(bulk.update(Target::Id("obj1".into()), &patch).is_err());

        let t1 = bulk.insert(&V::empty_obj(), None);
        let t2 = bulk.insert(&V::empty_obj(), None);
        bulk.remove(Target::Temp(t1));
        let t3 = bulk.insert(&V::empty_obj(), None);
        assert_eq!(t1, 1);
        assert_eq!(t2, 2);
        assert_eq!(t3, 3); // Never reused!

        bulk.inc(Target::Id("a".into()), atom!("hits"), -10.0);
        bulk.remove(Target::Id("b".into()));
        let set_p = V::empty_obj();
        set_p.set(atom!("progress"), V::Num(5.0));
        bulk.update(Target::Id("c".into()), &set_p).unwrap();

        let ops = bulk.execute();
        assert!(matches!(ops[0], DbOp::Inc { .. }));
        assert!(matches!(ops[1], DbOp::Remove { .. }));
        assert!(matches!(ops[2], DbOp::Set { ref id, .. } if id == "c"));
        assert!(matches!(ops[3], DbOp::Insert { temp_id: 2, .. }));
        assert!(matches!(ops[4], DbOp::Insert { temp_id: 3, .. }));
    }
}
