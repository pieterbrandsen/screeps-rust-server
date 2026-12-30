//! Deterministic ID generator (bijective 4-round Feistel permutation of a
//! monotonic counter) and single global creation-order `seq: u64`.
//!
//! - `Compat::Private`: 15 hex chars (60-bit Feistel domain).
//! - `Compat::Mmo`: 24 hex chars (96-bit Feistel domain).
//! - Skips any imported IDs registered via `reserve_imported`.

use crate::doc::Id;
use crate::policy::Compat;
use std::collections::HashSet;
use util::hash::FxBuildHasher;

#[derive(Clone, Debug)]
pub struct IdGen {
    compat: Compat,
    keys: [u64; 4],
    counter: u64,
    seq: u64,
    imported: HashSet<Id, FxBuildHasher>,
}

impl IdGen {
    pub fn new(seed: u64, compat: Compat) -> Self {
        let mut rng = util::rng::Rng::derive(seed, "id-feistel-keys");
        Self {
            compat,
            keys: [
                rng.next_u64(),
                rng.next_u64(),
                rng.next_u64(),
                rng.next_u64(),
            ],
            counter: 0,
            seq: 0,
            imported: HashSet::default(),
        }
    }

    pub fn compat(&self) -> Compat {
        self.compat
    }

    pub fn counter(&self) -> u64 {
        self.counter
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn set_state(&mut self, counter: u64, seq: u64) {
        self.counter = counter;
        self.seq = seq;
    }

    /// Allocates the next global creation sequence number.
    #[inline]
    pub fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// Records an imported ID so future generated IDs never collide with it.
    pub fn reserve_imported(&mut self, id: Id) {
        self.imported.insert(id);
    }

    /// Generates the next unique deterministic ID (serial passes ONLY).
    pub fn next_id(&mut self) -> Id {
        loop {
            let c = self.counter;
            self.counter += 1;
            let id = self.encode_counter(c);
            if !self.imported.contains(&id) {
                return id;
            }
        }
    }

    fn encode_counter(&self, c: u64) -> Id {
        match self.compat {
            Compat::Private => {
                // 60-bit balanced 4-round Feistel: two 30-bit halves.
                let mask: u64 = (1u64 << 30) - 1;
                let mut l = (c >> 30) & mask;
                let mut r = c & mask;
                for &k in &self.keys {
                    let f = feistel_round(r, k) & mask;
                    let nl = r;
                    let nr = l ^ f;
                    l = nl;
                    r = nr;
                }
                let val = (l << 30) | r;
                let hex = format!("{val:015x}");
                Id::from_str_exact(&hex)
            }
            Compat::Mmo => {
                // 96-bit balanced 4-round Feistel: two 48-bit halves.
                let mask: u64 = (1u64 << 48) - 1;
                let mut l = 0u64;
                let mut r = c & mask;
                for &k in &self.keys {
                    let f = feistel_round(r, k) & mask;
                    let nl = r;
                    let nr = l ^ f;
                    l = nl;
                    r = nr;
                }
                let hex = format!("{l:012x}{r:012x}");
                Id::from_str_exact(&hex)
            }
        }
    }
}

#[inline]
fn feistel_round(x: u64, k: u64) -> u64 {
    let mut z = x.wrapping_add(k).wrapping_add(0x9e3779b97f4a7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feistel_ids_are_unique_hex_and_skip_imported() {
        let mut g = IdGen::new(7, Compat::Private);
        let mut seen = HashSet::new();
        for _ in 0..500 {
            let id = g.next_id();
            assert_eq!(id.len(), 15);
            assert!(id.as_str().bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(seen.insert(id));
        }

        // Importing the first ID from a fresh generator must cause it to skip.
        let mut a = IdGen::new(7, Compat::Private);
        let first = a.next_id();
        let second = a.next_id();

        let mut b = IdGen::new(7, Compat::Private);
        b.reserve_imported(first);
        assert_eq!(b.next_id(), second);

        let mut m = IdGen::new(7, Compat::Mmo);
        let mid = m.next_id();
        assert_eq!(mid.len(), 24);
    }
}
