// SPDX-License-Identifier: GPL-3.0-or-later
//! Free-space map with best-fit allocation, used while relocating blocks.

use std::collections::{BTreeMap, BTreeSet};

/// A simple bitset over block numbers.
#[derive(Clone)]
pub struct Bitset {
    words: Vec<u64>,
    len: u64,
}

impl Bitset {
    pub fn new(len: u64) -> Self {
        Bitset {
            words: vec![0; len.div_ceil(64) as usize],
            len,
        }
    }
    pub fn len(&self) -> u64 {
        self.len
    }
    #[inline]
    pub fn get(&self, i: u64) -> bool {
        i < self.len && self.words[(i >> 6) as usize] & (1 << (i & 63)) != 0
    }
    #[inline]
    pub fn set(&mut self, i: u64) {
        self.words[(i >> 6) as usize] |= 1 << (i & 63);
    }
    #[inline]
    pub fn clear(&mut self, i: u64) {
        self.words[(i >> 6) as usize] &= !(1 << (i & 63));
    }
    pub fn set_range(&mut self, s: u64, n: u64) {
        for i in s..s + n {
            self.set(i);
        }
    }
    pub fn clear_range(&mut self, s: u64, n: u64) {
        for i in s..s + n {
            self.clear(i);
        }
    }
    pub fn count_range(&self, s: u64, e: u64) -> u64 {
        let mut c = 0;
        let mut i = s;
        while i < e {
            if i & 63 == 0 && i + 64 <= e {
                c += self.words[(i >> 6) as usize].count_ones() as u64;
                i += 64;
            } else {
                if self.get(i) {
                    c += 1;
                }
                i += 1;
            }
        }
        c
    }
    /// Iterate maximal runs of clear bits in [s, e).
    pub fn free_runs(&self, s: u64, e: u64) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        let mut i = s;
        while i < e {
            // skip set bits quickly
            if i & 63 == 0 && i + 64 <= e && self.words[(i >> 6) as usize] == u64::MAX {
                i += 64;
                continue;
            }
            if self.get(i) {
                i += 1;
                continue;
            }
            let start = i;
            while i < e {
                if i & 63 == 0 && i + 64 <= e && self.words[(i >> 6) as usize] == 0 {
                    i += 64;
                    continue;
                }
                if self.get(i) {
                    break;
                }
                i += 1;
            }
            out.push((start, i - start));
        }
        out
    }
}

/// Best-fit free extent allocator over a fixed block range.
pub struct FreeSpace {
    by_start: BTreeMap<u64, u64>,
    by_len: BTreeSet<(u64, u64)>,
    total: u64,
}

impl FreeSpace {
    pub fn from_bitset(used: &Bitset, s: u64, e: u64) -> Self {
        let mut f = FreeSpace {
            by_start: BTreeMap::new(),
            by_len: BTreeSet::new(),
            total: 0,
        };
        for (st, n) in used.free_runs(s, e) {
            f.insert(st, n);
        }
        f
    }
    fn insert(&mut self, s: u64, n: u64) {
        self.by_start.insert(s, n);
        self.by_len.insert((n, s));
        self.total += n;
    }
    fn remove(&mut self, s: u64) -> u64 {
        let n = self.by_start.remove(&s).expect("free run");
        self.by_len.remove(&(n, s));
        self.total -= n;
        n
    }
    pub fn total(&self) -> u64 {
        self.total
    }
    pub fn largest(&self) -> u64 {
        self.by_len.iter().next_back().map(|x| x.0).unwrap_or(0)
    }
    /// Allocate up to `need` contiguous blocks: best fit if a run is big enough,
    /// otherwise the largest available run. Returns (start, len).
    pub fn alloc(&mut self, need: u64) -> Option<(u64, u64)> {
        let pick = self
            .by_len
            .range((need, 0)..)
            .next()
            .copied()
            .or_else(|| self.by_len.iter().next_back().copied())?;
        let (n, s) = pick;
        self.remove(s);
        let take = n.min(need);
        if n > take {
            self.insert(s + take, n - take);
        }
        Some((s, take))
    }
    /// Allocate exactly `need` contiguous blocks or nothing.
    pub fn alloc_contig(&mut self, need: u64) -> Option<u64> {
        let (n, s) = self.by_len.range((need, 0)..).next().copied()?;
        self.remove(s);
        if n > need {
            self.insert(s + need, n - need);
        }
        Some(s)
    }
    pub fn alloc_one(&mut self) -> Option<u64> {
        self.alloc(1).map(|x| x.0)
    }
    /// Allocate the lowest-addressed free block.
    pub fn alloc_lowest(&mut self) -> Option<u64> {
        let (&s, &n) = self.by_start.iter().next()?;
        self.remove(s);
        if n > 1 {
            self.insert(s + 1, n - 1);
        }
        Some(s)
    }
    /// Return a run to the pool, coalescing with neighbours.
    pub fn free(&mut self, mut s: u64, mut n: u64) {
        if n == 0 {
            return;
        }
        if let Some((&ps, &pn)) = self.by_start.range(..s).next_back() {
            debug_assert!(ps + pn <= s, "double free at {s}");
            if ps + pn == s {
                self.remove(ps);
                s = ps;
                n += pn;
            }
        }
        if let Some((&ns, _)) = self.by_start.range(s + n..).next() {
            if ns == s + n {
                let nn = self.remove(ns);
                n += nn;
            }
        }
        self.insert(s, n);
    }
    /// Remove a specific block range from the free pool (it must be free).
    pub fn take(&mut self, s: u64, n: u64) -> bool {
        let Some((&rs, &rn)) = self.by_start.range(..=s).next_back() else {
            return false;
        };
        if rs + rn < s + n {
            return false;
        }
        self.remove(rs);
        if s > rs {
            self.insert(rs, s - rs);
        }
        if rs + rn > s + n {
            self.insert(s + n, rs + rn - (s + n));
        }
        true
    }
}

/// Free-space pool over [lo, limit) plus a usage bitmap over the whole device.
pub struct Allocator {
    pub free: FreeSpace,
    pub used: Bitset,
    pub lo: u64,
    pub limit: u64,
}

impl Allocator {
    pub fn new(used: Bitset, lo: u64, limit: u64) -> Self {
        let free = FreeSpace::from_bitset(&used, lo, limit);
        Allocator {
            free,
            used,
            lo,
            limit,
        }
    }
    pub fn alloc(&mut self, need: u64) -> Option<(u64, u64)> {
        let r = self.free.alloc(need)?;
        self.used.set_range(r.0, r.1);
        Some(r)
    }
    pub fn alloc_contig(&mut self, need: u64) -> Option<u64> {
        let s = self.free.alloc_contig(need)?;
        self.used.set_range(s, need);
        Some(s)
    }
    pub fn alloc_one(&mut self) -> Option<u64> {
        let s = self.free.alloc_one()?;
        self.used.set(s);
        Some(s)
    }
    pub fn alloc_lowest(&mut self) -> Option<u64> {
        let s = self.free.alloc_lowest()?;
        self.used.set(s);
        Some(s)
    }
    /// Release blocks. Blocks outside [lo, limit) are only unmarked.
    pub fn release(&mut self, s: u64, n: u64) {
        for b in s..s + n {
            if b < self.used.len() {
                self.used.clear(b);
            }
        }
        let a = s.max(self.lo);
        let e = (s + n).min(self.limit);
        if a < e {
            self.free.free(a, e - a);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn alloc_free() {
        let mut b = Bitset::new(1000);
        b.set_range(0, 10);
        b.set_range(100, 50);
        let mut f = FreeSpace::from_bitset(&b, 0, 1000);
        assert_eq!(f.total(), 940);
        let (s, n) = f.alloc(90).unwrap();
        assert_eq!((s, n), (10, 90));
        f.free(10, 90);
        assert_eq!(f.total(), 940);
        assert_eq!(f.alloc_contig(850), Some(150));
        assert!(f.take(20, 5));
        assert_eq!(f.total(), 940 - 850 - 5);
    }
}
