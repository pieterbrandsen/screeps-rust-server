//! Deterministic seeded PRNGs for engine policy and RNG streams.
//!
//! Uses SplitMix64 for stream derivation and Xoshiro256++ for fast,
//! high-quality, reproducible generation.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rng {
    s: [u64; 4],
}

impl Rng {
    pub fn from_seed(seed: u64) -> Self {
        let mut sm = SplitMix64::new(seed);
        Self {
            s: [sm.next_u64(), sm.next_u64(), sm.next_u64(), sm.next_u64()],
        }
    }

    /// Derives an independent deterministic child stream from this seed and a tag.
    pub fn derive(seed: u64, tag: &str) -> Self {
        let h = crate::hash::fx_hash_str(tag);
        Self::from_seed(seed ^ h.rotate_left(17))
    }

    /// Derives an independent stream from seed + tag + numeric coordinates/tick.
    pub fn derive_keyed(seed: u64, tag: &str, a: u64, b: u64) -> Self {
        let mut sm = SplitMix64::new(seed ^ crate::hash::fx_hash_str(tag));
        let k = sm.next_u64() ^ a.wrapping_mul(0x9e3779b97f4a7c15) ^ b.rotate_left(31);
        Self::from_seed(k)
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let result = (self.s[0].wrapping_add(self.s[3]))
            .rotate_left(23)
            .wrapping_add(self.s[0]);
        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        result
    }

    /// Uniform `f64` in `[0.0, 1.0)` matching JS `Math.random()` precision (53 bits).
    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// Uniform integer in `[0, upper)`. Returns `0` if `upper == 0`.
    #[inline]
    pub fn gen_range_u64(&mut self, upper: u64) -> u64 {
        if upper <= 1 {
            return 0;
        }
        // Lemire's rejection sampling (unbiased).
        let mut x = self.next_u64();
        let mut m = (x as u128) * (upper as u128);
        let mut l = m as u64;
        if l < upper {
            let t = upper.wrapping_neg() % upper;
            while l < t {
                x = self.next_u64();
                m = (x as u128) * (upper as u128);
                l = m as u64;
            }
        }
        (m >> 64) as u64
    }

    #[inline]
    pub fn gen_range_usize(&mut self, upper: usize) -> usize {
        self.gen_range_u64(upper as u64) as usize
    }

    /// Inclusive range `[lo, hi]` for `i64`.
    #[inline]
    pub fn gen_range_i64_inclusive(&mut self, lo: i64, hi: i64) -> i64 {
        debug_assert!(lo <= hi);
        let span = (hi as i128 - lo as i128 + 1) as u64;
        (lo as i128 + self.gen_range_u64(span) as i128) as i64
    }

    /// Fisher-Yates shuffle matching deterministic stream ordering.
    pub fn shuffle<T>(&mut self, slice: &mut [T]) {
        let len = slice.len();
        if len <= 1 {
            return;
        }
        for i in (1..len).rev() {
            let j = self.gen_range_usize(i + 1);
            slice.swap(i, j);
        }
    }

    pub fn state(&self) -> [u64; 4] {
        self.s
    }

    pub fn from_state(s: [u64; 4]) -> Self {
        Self { s }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rng_is_reproducible_and_bounded() {
        let mut a = Rng::from_seed(42);
        let mut b = Rng::from_seed(42);
        for _ in 0..1000 {
            let va = a.next_u64();
            let vb = b.next_u64();
            assert_eq!(va, vb);
        }
        let mut c = Rng::from_seed(12345);
        for _ in 0..1000 {
            let f = c.next_f64();
            assert!((0.0..1.0).contains(&f));
            assert!(c.gen_range_u64(7) < 7);
        }
        // Known golden value for seed 1 (locks determinism across platforms).
        let mut g = Rng::from_seed(1);
        assert_eq!(g.next_u64(), 14_971_601_782_005_023_387);
    }

    #[test]
    fn derived_streams_differ() {
        let mut a = Rng::derive(100, "genPowerBanks");
        let mut b = Rng::derive(100, "genInvaders");
        assert_ne!(a.next_u64(), b.next_u64());
    }
}
