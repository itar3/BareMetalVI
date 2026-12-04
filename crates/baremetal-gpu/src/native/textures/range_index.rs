//! The title textures by the ranges they cover, so a sync that looks for the textures a few
//! changed ranges touch (the write-watch audit, the pool-origin refresh) visits those and not all
//! of them: ~30k textures in the cell, walked for nearly every submission (pC profile: ~7% of the
//! submission thread). A query answers a superset (every texture whose range overlaps, maybe a
//! few that do not, or keys since released); callers test each texture exactly, as before.
use baremetal_core::fast_hash::HashMap;
use std::collections::BTreeMap;

/// Where a range lies: title addresses, or offsets in one pool.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub(in crate::native) enum Space {
    Title,
    Pool(usize),
}

/// A key's range: its space, start and length in bytes.
type Range = (Space, usize, usize);

#[derive(Default)]
pub(in crate::native) struct RangeIndex {
    /// Keys by `(space, size class, start)`. Class `c` holds lengths of at most `1 << c`
    /// ([`class`]), so a range overlapping `[lo, hi)` starts in `[lo - (1 << c) + 1, hi)`.
    starts: BTreeMap<(Space, u32, usize), Vec<usize>>,
    /// The ranges each key is indexed under (its title range, its pool range if any).
    keys: HashMap<usize, [Option<Range>; 2]>,
    /// The size classes each space holds a range of, as bits (a class stays set once used).
    classes: HashMap<Space, u64>,
}

/// The size class of a range of `len` bytes: the least `c` with `len <= 1 << c`.
fn class(len: usize) -> u32 {
    if len <= 1 { 0 } else { usize::BITS - (len - 1).leading_zeros() }
}

impl RangeIndex {
    /// Indexes `key` under title range `title` (start, length) and pool range `pool` (id, offset,
    /// length), in place of what it was indexed under.
    pub(in crate::native) fn set(&mut self, key: usize, title: (usize, usize), pool: Option<(usize, usize, usize)>) {
        self.remove(key);
        let ranges = [Some((Space::Title, title.0, title.1)), pool.map(|(id, at, len)| (Space::Pool(id), at, len))];
        for &(space, start, len) in ranges.iter().flatten() {
            let c = class(len);
            self.starts.entry((space, c, start)).or_default().push(key);
            *self.classes.entry(space).or_default() |= 1 << c;
        }
        self.keys.insert(key, ranges);
    }

    /// Drops `key` from the index.
    pub(in crate::native) fn remove(&mut self, key: usize) {
        let Some(ranges) = self.keys.remove(&key) else { return };
        for &(space, start, len) in ranges.iter().flatten() {
            let at = (space, class(len), start);
            if let Some(keys) = self.starts.get_mut(&at) {
                keys.retain(|&k| k != key);
                if keys.is_empty() {
                    self.starts.remove(&at);
                }
            }
        }
    }

    /// The keys indexed.
    pub(in crate::native) fn len(&self) -> usize {
        self.keys.len()
    }

    pub(in crate::native) fn clear(&mut self) {
        self.starts.clear();
        self.keys.clear();
        self.classes.clear();
    }

    /// Adds to `out` every key with a range in `space` that overlaps `[lo, hi)` (a range of
    /// length 0 at `start` counts when `lo < start < hi`), and maybe others near it.
    pub(in crate::native) fn touching(&self, space: Space, lo: usize, hi: usize, out: &mut Vec<usize>) {
        let Some(&classes) = self.classes.get(&space) else { return };
        if lo >= hi {
            return;
        }
        for c in (0..64).filter(|c| classes >> c & 1 != 0) {
            let reach = if c >= usize::BITS - 1 { usize::MAX } else { (1usize << c) - 1 };
            let from = lo.saturating_sub(reach);
            for (_, keys) in self.starts.range((space, c, from)..(space, c, hi)) {
                out.extend_from_slice(keys);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every key whose range overlaps the query, by brute force (the semantics of
    /// `write_watch::Writes::overlap`: a span `[a, b)` touches `[start, start + len)` when
    /// `a < start + len` and `b > start`).
    fn brute(ranges: &[(usize, Range)], space: Space, lo: usize, hi: usize) -> Vec<usize> {
        let mut keys: Vec<usize> = ranges
            .iter()
            .filter(|(_, (s, start, len))| *s == space && lo < start + len && hi > *start)
            .map(|&(k, _)| k)
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    #[test]
    fn a_query_finds_every_overlapping_range_of_any_size() {
        let mut index = RangeIndex::default();
        let mut ranges = Vec::new();
        // Lengths from 0 to 64 MiB, starts spread over a few MiB, two pools.
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        for key in 1..=2000usize {
            let len = match key % 5 { 0 => 0, 1 => next() % 256, 2 => next() % 65_536, 3 => next() % (4 << 20), _ => next() % (64 << 20) };
            let start = 0x1000_0000 + next() % (8 << 20);
            let pool = (key % 3 != 0).then(|| (key % 2, next() % (16 << 20), len));
            index.set(key, (start, len), pool);
            ranges.push((key, (Space::Title, start, len)));
            if let Some((id, at, len)) = pool {
                ranges.push((key, (Space::Pool(id), at, len)));
            }
        }
        for _ in 0..500 {
            let space = match next() % 3 { 0 => Space::Title, n => Space::Pool(n - 1) };
            let base = if space == Space::Title { 0x1000_0000 } else { 0 };
            let lo = base + next() % (16 << 20);
            let hi = lo + 1 + next() % (1 << 20);
            let mut found = Vec::new();
            index.touching(space, lo, hi, &mut found);
            found.sort_unstable();
            found.dedup();
            let want = brute(&ranges, space, lo, hi);
            assert!(want.iter().all(|k| found.binary_search(k).is_ok()), "missed some of {want:?} in [{lo:#x}, {hi:#x}) of {space:?}");
        }
    }

    #[test]
    fn set_moves_a_key_and_remove_forgets_it() {
        let mut index = RangeIndex::default();
        index.set(7, (0x1000, 0x100), Some((3, 0x40, 0x100)));
        let found = |index: &RangeIndex, space, lo, hi| {
            let mut out = Vec::new();
            index.touching(space, lo, hi, &mut out);
            out
        };
        assert_eq!(found(&index, Space::Title, 0x10ff, 0x1100), vec![7]);
        assert_eq!(found(&index, Space::Pool(3), 0, 0x41), vec![7]);
        assert!(found(&index, Space::Pool(2), 0, 0x1000).is_empty());
        // Moved: the old ranges no longer answer.
        index.set(7, (0x8000, 0x10), None);
        assert!(found(&index, Space::Title, 0x1000, 0x1100).is_empty());
        assert!(found(&index, Space::Pool(3), 0, 0x1000).is_empty());
        assert_eq!(found(&index, Space::Title, 0x8000, 0x8001), vec![7]);
        assert_eq!(index.len(), 1);
        index.remove(7);
        assert!(found(&index, Space::Title, 0, usize::MAX).is_empty());
        assert_eq!(index.len(), 0);
        // A zero-length range answers a span strictly around its start.
        index.set(9, (0x2000, 0), None);
        assert_eq!(found(&index, Space::Title, 0x1fff, 0x2001), vec![9]);
    }
}
