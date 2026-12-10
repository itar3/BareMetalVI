//! Clean tables are valid only while preparing one submission. Plain title stores have no
//! notification; the next submission must read the records again, even with unchanged epochs.
//!
//! With ranges ([`CleanTables::with_ranges`], `BAREMETAL_TABLE_CLEAN_RANGES=1`, from the contact's
//! tree on upstream f45c0066, #681/#23 work; 10 Dec) the entries found clean are kept as merged
//! ranges per heap, so a table overlapping earlier ones reads only the rest ([`CleanTables::gaps`]).
//! Without, a table is clean only where that very table was marked, as before.
use std::{cell::{Cell, RefCell}, collections::{BTreeMap, HashMap}, ops::Range};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Dependencies {
    pub memory: u64,
    pub resources: u64,
    pub spans: u64,
}

pub(super) type Table = (u64, *const (), usize, usize); // title address, heap identity, first, end

enum Coverage {
    Full,
    Partial(Range<usize>),
}

type Heap = (u64, *const ());

/// With ranges: the entries of one heap found clean under one set of dependencies, as disjoint
/// merged ranges `start -> end`. A mark under other dependencies replaces them.
#[derive(Default)]
struct Clean {
    dependencies: Option<Dependencies>,
    ranges: BTreeMap<usize, usize>,
}

#[derive(Default)]
pub(super) struct CleanTables {
    active: Cell<bool>,
    /// Entries kept as ranges ([`Self::with_ranges`]).
    ranges: bool,
    /// Without ranges: each table marked, whole or in part.
    entries: RefCell<baremetal_core::fast_hash::HashMap<Table, (Dependencies, Coverage)>>,
    /// With ranges: each heap's clean ranges.
    clean: RefCell<HashMap<Heap, Clean>>,
    /// With ranges: tables the ordered (batched) path read only in part, and the slots it still
    /// has to settle.
    partial: RefCell<HashMap<Table, (Dependencies, Range<usize>)>>,
    scratch: RefCell<Vec<(usize, usize)>>,
}

pub(super) struct Preparation<'a>(&'a CleanTables);

impl Drop for Preparation<'_> {
    fn drop(&mut self) {
        self.0.active.set(false);
        self.0.clear();
    }
}

impl CleanTables {
    /// With `ranges`, entries found clean are kept as ranges, so overlapping tables share them.
    pub fn with_ranges(ranges: bool) -> Self {
        Self { ranges, ..Self::default() }
    }

    fn clear(&self) {
        self.entries.borrow_mut().clear();
        self.clean.borrow_mut().clear();
        self.partial.borrow_mut().clear();
    }

    pub fn begin(&self, enabled: bool) -> Preparation<'_> {
        self.clear();
        self.active.set(enabled);
        Preparation(self)
    }

    pub fn contains(&self, table: Table, dependencies: Dependencies) -> bool {
        if self.ranges {
            let gaps = self.gaps(table, dependencies);
            let clean = gaps.is_empty();
            self.recycle(gaps);
            return clean;
        }
        self.active.get() && self.entries.borrow().get(&table).is_some_and(
            |(saved, coverage)| *saved == dependencies && matches!(coverage, Coverage::Full),
        )
    }

    /// The parts of `table` not known clean under `dependencies`, in order: all of it or none
    /// without ranges. Give the vector back to [`Self::recycle`] when done.
    pub fn gaps(&self, table: Table, dependencies: Dependencies) -> Vec<(usize, usize)> {
        let (addr, id, first, end) = table;
        let mut gaps = std::mem::take(&mut *self.scratch.borrow_mut());
        gaps.clear();
        // Without ranges, as before: a table not marked whole is read whole, an empty one too.
        if !self.ranges {
            if !self.contains(table, dependencies) {
                gaps.push((first, end));
            }
            return gaps;
        }
        if first >= end {
            return gaps;
        }
        let clean = self.clean.borrow();
        let Some(clean) = clean.get(&(addr, id)).filter(|c| self.active.get() && c.dependencies == Some(dependencies)) else {
            gaps.push((first, end));
            return gaps;
        };
        let mut from = first;
        // The range starting at or before `first` may reach into the table; then those after it.
        let before = clean.ranges.range(..=first).next_back().map(|(&a, &b)| (a, b));
        for (a, b) in before.into_iter().chain(clean.ranges.range(first + 1..end).map(|(&a, &b)| (a, b))) {
            if from >= end {
                break;
            }
            if a > from {
                gaps.push((from, a.min(end)));
            }
            from = from.max(b);
        }
        if from < end {
            gaps.push((from, end));
        }
        gaps
    }

    pub fn recycle(&self, gaps: Vec<(usize, usize)>) {
        *self.scratch.borrow_mut() = gaps;
    }

    pub fn mark(&self, table: Table, dependencies: Dependencies) {
        if !self.active.get() {
            return;
        }
        if !self.ranges {
            self.entries.borrow_mut().insert(table, (dependencies, Coverage::Full));
            return;
        }
        let (addr, id, first, end) = table;
        if first >= end {
            return;
        }
        self.partial.borrow_mut().remove(&table);
        let mut heaps = self.clean.borrow_mut();
        let clean = heaps.entry((addr, id)).or_default();
        if clean.dependencies != Some(dependencies) {
            clean.ranges.clear();
            clean.dependencies = Some(dependencies);
        }
        let (mut a, mut b) = (first, end);
        // Merge every range that overlaps or touches [a, b).
        let touching: Vec<usize> =
            clean.ranges.range(..=b).rev().take_while(|&(_, &e)| e >= a).map(|(&s, _)| s).collect();
        for s in touching {
            let e = clean.ranges.remove(&s).expect("listed");
            a = a.min(s);
            b = b.max(e);
        }
        clean.ranges.insert(a, b);
    }

    pub fn mark_partial(&self, table: Table, dependencies: Dependencies, ordered: Range<usize>) {
        if !self.active.get() {
            return;
        }
        if !self.ranges {
            self.entries.borrow_mut().insert(table, (dependencies, Coverage::Partial(ordered)));
            return;
        }
        // Out of the clean ranges: its other slots are read again.
        let (addr, id, first, end) = table;
        if let Some(clean) = self.clean.borrow_mut().get_mut(&(addr, id)) {
            Self::cut(clean, first, end);
        }
        self.partial.borrow_mut().insert(table, (dependencies, ordered));
    }

    pub fn ordered_slots(&self, table: Table, dependencies: Dependencies) -> Option<Range<usize>> {
        if self.ranges {
            return match self.partial.borrow().get(&table) {
                Some((saved, ordered)) if self.active.get() && *saved == dependencies => Some(ordered.clone()),
                _ => None,
            };
        }
        let entries = self.entries.borrow();
        match entries.get(&table) {
            Some((saved, Coverage::Partial(ordered))) if *saved == dependencies => Some(ordered.clone()),
            _ => None,
        }
    }

    pub fn invalidate(&self, heap: u64, first: usize, end: usize) {
        if !self.active.get() {
            return;
        }
        if !self.ranges {
            self.entries.borrow_mut().retain(|&(h, _, a, b), _| h != heap || end <= a || b <= first);
            return;
        }
        for (&(addr, _), clean) in self.clean.borrow_mut().iter_mut() {
            if addr == heap {
                Self::cut(clean, first, end);
            }
        }
        self.partial.borrow_mut().retain(|&(h, _, a, b), _| h != heap || end <= a || b <= first);
    }

    /// [`Self::invalidate`] of each entry in `sorted` (ascending), in one walk of the tables: the
    /// eager scan (`NativeHost::mirror_changed_records`) invalidated entry by entry, a walk of
    /// every clean table per changed entry (~1.5% of the host thread in the story scene, 8 Dec).
    /// With ranges, runs of adjacent entries are cut at once and the rest of a range stays clean.
    pub fn invalidate_indices(&self, heap: u64, sorted: &[usize]) {
        if !self.active.get() || sorted.is_empty() {
            return;
        }
        let hits = |a: usize, b: usize| {
            let k = sorted.partition_point(|&i| i < a);
            k < sorted.len() && sorted[k] < b
        };
        if !self.ranges {
            self.entries.borrow_mut().retain(|&(h, _, a, b), _| h != heap || !hits(a, b));
            return;
        }
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for &i in sorted {
            match runs.last_mut() {
                Some(last) if last.1 == i => last.1 = i + 1,
                Some(last) if last.1 > i => {}
                _ => runs.push((i, i + 1)),
            }
        }
        for (&(addr, _), clean) in self.clean.borrow_mut().iter_mut() {
            if addr == heap {
                for &(first, end) in &runs {
                    Self::cut(clean, first, end);
                }
            }
        }
        self.partial.borrow_mut().retain(|&(h, _, a, b), _| h != heap || !hits(a, b));
    }

    /// Takes `[first, end)` out of `clean`'s ranges.
    fn cut(clean: &mut Clean, first: usize, end: usize) {
        let hit: Vec<(usize, usize)> =
            clean.ranges.range(..end).rev().take_while(|&(_, &e)| e > first).map(|(&s, &e)| (s, e)).collect();
        for (s, e) in hit {
            clean.ranges.remove(&s);
            if s < first {
                clean.ranges.insert(s, first);
            }
            if end < e {
                clean.ranges.insert(end, e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boundaries_dependencies_and_overlapping_writes() {
        let clean = CleanTables::default();
        let deps = Dependencies { memory: 1, resources: 2, spans: 3 };
        let heap = std::ptr::dangling::<()>();
        let table = (100, heap, 4, 16);
        clean.mark(table, deps);
        assert!(!clean.contains(table, deps));
        {
            let _scope = clean.begin(true);
            clean.mark(table, deps);
            assert!(clean.contains(table, deps));
            assert!(!clean.contains((100, heap, 4, 17), deps));
            assert!(!clean.contains((101, heap, 4, 16), deps));
            assert!(!clean.contains((100, std::ptr::null(), 4, 16), deps));
            for changed in [Dependencies { memory: 2, ..deps }, Dependencies { resources: 3, ..deps }, Dependencies { spans: 4, ..deps }] {
                assert!(!clean.contains(table, changed));
            }
            for range in [(100, 0, 4), (100, 16, 20), (101, 4, 16)] {
                clean.invalidate(range.0, range.1, range.2);
                assert!(clean.contains(table, deps));
            }
            for range in [(3, 5), (15, 17), (5, 6), (0, 20)] {
                clean.mark(table, deps);
                clean.invalidate(100, range.0, range.1);
                assert!(!clean.contains(table, deps));
            }
            clean.mark(table, deps);
            clean.mark_partial(table, deps, 2..3);
            assert!(!clean.contains(table, deps));
            assert_eq!(clean.ordered_slots(table, deps), Some(2..3));
            assert_eq!(clean.ordered_slots(table, Dependencies { memory: 2, ..deps }), None);
            clean.invalidate(100, 8, 9);
            assert_eq!(clean.ordered_slots(table, deps), None);
            clean.mark(table, deps);
        }
        assert!(!clean.contains(table, deps));
        let _scope = clean.begin(true);
        assert!(!clean.contains(table, deps));
    }

    #[test]
    fn invalidating_sorted_indices_drops_what_one_call_per_index_drops() {
        let deps = Dependencies { memory: 1, resources: 2, spans: 3 };
        let heap = std::ptr::dangling::<()>();
        let tables = [(100, heap, 0, 4), (100, heap, 4, 16), (100, heap, 16, 17), (100, heap, 20, 40), (101, heap, 4, 16), (100, heap, 50, 51)];
        for indices in [vec![], vec![3], vec![4], vec![15, 16], vec![17, 18, 19], vec![0, 39, 50], vec![5, 6, 7, 8, 30], vec![60]] {
            let (one, batch) = (CleanTables::default(), CleanTables::default());
            let (_a, _b) = (one.begin(true), batch.begin(true));
            for t in tables {
                one.mark(t, deps);
                batch.mark(t, deps);
            }
            for &i in &indices {
                one.invalidate(100, i, i + 1);
            }
            batch.invalidate_indices(100, &indices);
            for t in tables {
                assert_eq!(batch.contains(t, deps), one.contains(t, deps), "table {:?} after {indices:?}", (t.0, t.2, t.3));
            }
        }
        // Outside a preparation nothing is held, and nothing fails.
        let idle = CleanTables::default();
        idle.invalidate_indices(100, &[1, 2]);
        assert!(!idle.contains((100, heap, 0, 4), deps));
    }

    /// With ranges (the contact's test, `BAREMETAL_TABLE_CLEAN_RANGES`): a table overlapping
    /// tables found clean reads only the part none of them covered; writes cut the ranges.
    #[test]
    fn overlapping_tables_leave_only_the_unread_part() {
        let clean = CleanTables::with_ranges(true);
        let deps = Dependencies { memory: 1, resources: 2, spans: 3 };
        let _scope = clean.begin(true);
        let h = std::ptr::dangling::<()>();
        assert_eq!(clean.gaps((7, h, 10, 26), deps), [(10, 26)]);
        clean.mark((7, h, 10, 26), deps);
        assert_eq!(clean.gaps((7, h, 14, 30), deps), [(26, 30)]);
        assert_eq!(clean.gaps((7, h, 4, 12), deps), [(4, 10)]);
        assert_eq!(clean.gaps((7, h, 4, 40), deps), [(4, 10), (26, 40)]);
        assert!(clean.gaps((7, h, 12, 20), deps).is_empty());
        assert_eq!(clean.gaps((8, h, 12, 20), deps), [(12, 20)]);
        clean.mark((7, h, 30, 40), deps);
        clean.mark((7, h, 26, 30), deps);
        assert!(clean.gaps((7, h, 10, 40), deps).is_empty());
        clean.invalidate(7, 20, 22);
        assert_eq!(clean.gaps((7, h, 10, 40), deps), [(20, 22)]);
        assert!(clean.gaps((7, h, 10, 20), deps).is_empty() && clean.gaps((7, h, 22, 40), deps).is_empty());
        clean.invalidate_indices(7, &[11, 12, 30]);
        assert_eq!(clean.gaps((7, h, 10, 40), deps), [(11, 13), (20, 22), (30, 31)]);
        let other = Dependencies { spans: 4, ..deps };
        assert_eq!(clean.gaps((7, h, 10, 12), other), [(10, 12)]);
        clean.mark((7, h, 10, 12), other);
        assert_eq!(clean.gaps((7, h, 10, 40), deps), [(10, 40)], "marks under other dependencies replace the old");
    }

    /// With ranges, the exact checks of the table-at-a-time rules hold too: boundaries, other
    /// dependencies, writes, partial tables and their ordered slots, and nothing past a preparation.
    #[test]
    fn ranges_keep_the_rules_of_whole_tables() {
        let clean = CleanTables::with_ranges(true);
        let deps = Dependencies { memory: 1, resources: 2, spans: 3 };
        let heap = std::ptr::dangling::<()>();
        let table = (100, heap, 4, 16);
        clean.mark(table, deps);
        assert!(!clean.contains(table, deps));
        {
            let _scope = clean.begin(true);
            clean.mark(table, deps);
            assert!(clean.contains(table, deps));
            assert!(!clean.contains((100, heap, 4, 17), deps));
            assert!(!clean.contains((101, heap, 4, 16), deps));
            assert!(!clean.contains((100, std::ptr::null(), 4, 16), deps));
            for changed in [Dependencies { memory: 2, ..deps }, Dependencies { resources: 3, ..deps }, Dependencies { spans: 4, ..deps }] {
                assert!(!clean.contains(table, changed));
            }
            for range in [(100, 0, 4), (100, 16, 20), (101, 4, 16)] {
                clean.invalidate(range.0, range.1, range.2);
                assert!(clean.contains(table, deps));
            }
            for range in [(3, 5), (15, 17), (5, 6), (0, 20)] {
                clean.mark(table, deps);
                clean.invalidate(100, range.0, range.1);
                assert!(!clean.contains(table, deps));
            }
            clean.mark(table, deps);
            clean.mark_partial(table, deps, 2..3);
            assert!(!clean.contains(table, deps));
            assert_eq!(clean.ordered_slots(table, deps), Some(2..3));
            assert_eq!(clean.ordered_slots(table, Dependencies { memory: 2, ..deps }), None);
            clean.invalidate(100, 8, 9);
            assert_eq!(clean.ordered_slots(table, deps), None);
            clean.mark(table, deps);
        }
        assert!(!clean.contains(table, deps));
        let _scope = clean.begin(true);
        assert!(!clean.contains(table, deps));
    }

    #[test]
    fn disabled_never_skips() {
        let clean = CleanTables::default();
        let _scope = clean.begin(false);
        let deps = Dependencies { memory: 1, resources: 1, spans: 1 };
        clean.mark((1, std::ptr::dangling::<()>(), 0, 16), deps);
        assert!(!clean.contains((1, std::ptr::dangling::<()>(), 0, 16), deps));
    }
}
