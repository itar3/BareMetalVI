//! Title memory for the native host: which physical-page pool a title address shows.
//!
//! On the native host a GPU buffer wraps a pool's own mapping (one `MTLBuffer` per pool, zero copy),
//! so title writes and GPU writes are the same bytes. There is no shadow copy, no write guard, no
//! copy-back: `shadow.rs`, `watch.rs` and the page bitmaps of `baremetal_shader::emit` are Windows
//! only and never reached from here. What is left is a table from title pages to
//! `(pool, offset)`, which the pool observer of `baremetal_hle::modules::xmem_physical` (branch
//! `native/host-mem`, merged by `native/xmem-rest`) keeps current. The types below have the
//! observer's shape, so the host implements `PoolObserver` for [`PoolTable`] with a one-line
//! forward per method; this crate does not depend on `baremetal-hle`.

use std::collections::BTreeMap;
use std::sync::Mutex;

/// The mapped prefix of `[addr, addr + len)` in [`PoolTable`].
#[derive(Debug, PartialEq, Eq)]
pub enum ResolvedPrefix {
    /// Every mapped byte of `[addr, addr + len)` up to `addr + len` (or the first unmapped gap)
    /// lies in one contiguous physical run of `PoolInfo`.
    Linear(PoolInfo, *const u8),
    /// The mapped prefix `[addr, addr + covered)` crosses non-adjacent pool pages or multiple
    /// pools without an unmapped gap.
    Scattered(u64),
}

/// `xmem_physical::PoolInfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolInfo {
    pub id: usize,
    /// The pool's own read-write mapping, 16 KiB aligned, never moved until `pool_released`.
    pub base: usize,
    pub len: usize,
    pub memory_entry: Option<u32>,
}

/// `xmem_physical::Observer`.
pub trait PoolObserver: Send + Sync {
    fn pool_created(&self, pool: &PoolInfo);
    fn pool_released(&self, pool: &PoolInfo);
    fn mapped(&self, at: usize, len: usize, pool: &PoolInfo, offset: usize);
    fn unmapped(&self, at: usize, len: usize);
}

/// Called with a released pool's id once the GPU work submitted before the host heard of the
/// release has finished: the runtime then unmaps the pool's own mapping, which it kept until now
/// (`xmem_physical::let_go_of_pool`). The runtime sets it with the pool observer; without one,
/// pools are unmapped when the title releases them.
static POOL_HOOK: std::sync::OnceLock<fn(usize)> = std::sync::OnceLock::new();

pub fn set_pool_release_hook(hook: fn(usize)) {
    let _ = POOL_HOOK.set(hook);
}

#[cfg(test)]
thread_local! {
    /// The pools let go on this thread, for tests.
    pub(crate) static LET_GO: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn let_go_of_pool(id: usize) {
    #[cfg(test)]
    LET_GO.with(|l| l.borrow_mut().push(id));
    if let Some(hook) = POOL_HOOK.get() {
        hook(id);
    }
}

#[derive(Clone, Copy)]
struct Map {
    len: usize,
    pool: usize,
    offset: usize,
    mapped_at: u64,
}

#[derive(Default)]
struct Inner {
    pools: BTreeMap<usize, PoolInfo>,
    /// Title address of a mapping to what it shows; mappings never overlap.
    maps: BTreeMap<usize, Map>,
    /// Pools released since the last [`PoolTable::take_released`]: their GPU buffers must go.
    released: Vec<usize>,
    /// Counts every change to pools and mappings ([`PoolTable::generation`]).
    generation: u64,
    /// [`PoolTable::signature`]s computed at generation `.0`, by range: a world frame asks for
    /// the same large views' signatures thousands of times between two changes of the table, and
    /// each walks every mapping the view spans (`mir_resolve` about 50 ms a frame).
    signatures: (u64, baremetal_core::fast_hash::HashMap<(usize, usize), Option<u64>>),
    /// The title ranges mappings changed over, with the generation of each change, oldest first
    /// ([`PoolTable::changed_since`]); at most [`CHANGES_KEPT`]. `changes_floor`: the generation
    /// from which the log is whole.
    changes: std::collections::VecDeque<(u64, usize, usize)>,
    changes_floor: u64,
}

const CHANGES_KEPT: usize = 16_384;

impl Inner {
    fn note_change(&mut self, start: usize, end: usize) {
        if self.changes.len() == CHANGES_KEPT
            && let Some((g, ..)) = self.changes.pop_front()
        {
            self.changes_floor = g;
        }
        self.changes.push_back((self.generation, start, end));
    }

    /// Removes `[at, at + len)` from the mappings, keeping what is left of any it cuts.
    fn cut(&mut self, at: usize, len: usize) {
        self.generation += 1;
        let end = at + len;
        // Only the immediate predecessor can overlap the start of the cut.
        let mut preceding = self
            .maps
            .range(..at)
            .next_back()
            .filter(|&(&a, m)| a + m.len > at)
            .map(|(&a, _)| a);
        while let Some(a) = preceding
            .take()
            .or_else(|| self.maps.range(at..end).next().map(|(&a, _)| a))
        {
            let m = self.maps.remove(&a).expect("overlapping mapping");
            if a < at {
                self.maps.insert(a, Map { len: at - a, ..m });
            }
            if a + m.len > end {
                let cut = end - a;
                self.maps.insert(
                    end,
                    Map {
                        len: m.len - cut,
                        offset: m.offset + cut,
                        ..m
                    },
                );
                break;
            }
        }
    }
}

/// A pool table's own number, from a process-wide count: a thread's cached windows
/// ([`PoolTable::read_plain`]) name the table by it, not by its address, which a later table may
/// take with the same generation.
#[derive(Debug)]
struct TableId(u64);

impl Default for TableId {
    fn default() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        TableId(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

thread_local! {
    /// The last mappings [`PoolTable::read_plain`] read through on this thread: (table, generation,
    /// title start, title end, the address of the start in the pool's own mapping). Used only
    /// while that table's generation is still the one recorded (every map, unmap, pool creation and
    /// release moves it).
    static PLAIN_WINDOWS: std::cell::Cell<[(u64, u64, usize, usize, usize); 4]> =
        const { std::cell::Cell::new([(0, 0, 0, 0, 0); 4]) };
    /// Where the next window goes in [`PLAIN_WINDOWS`].
    static PLAIN_NEXT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Plain reads served from a thread's cached windows (tests).
#[cfg(test)]
pub(crate) static PLAIN_WINDOW_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The title page to pool table. Thread safe: the observer is called from title threads.
#[derive(Default)]
pub struct PoolTable {
    id: TableId,
    inner: Mutex<Inner>,
    /// Held shared by [`Self::read_mapped_plain`] while it copies out of pools' own mappings, and
    /// exclusively by `pool_released`: the runtime unmaps a pool's own mapping only after that
    /// returns, so those copies run without `inner`, on several texture-read threads at once.
    release_guard: std::sync::RwLock<()>,
    published_generation: std::sync::atomic::AtomicU64,
    #[cfg(target_os = "macos")]
    mapping_hull: [std::sync::atomic::AtomicUsize; 2],
}

impl PoolTable {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(target_os = "macos")]
    pub(super) fn may_intersect_mapping(&self, at: usize, len: usize) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        at < self.mapping_hull[1].load(Relaxed)
            && at.saturating_add(len) > !self.mapping_hull[0].load(Relaxed)
    }

    /// The pool `[addr, addr + len)` lies in, and the pool-mapping address of `addr`. The range may
    /// run over several mappings when each follows the one before it both in title memory and in
    /// the same pool (the pages of one allocation are reported one mapping at a time, and titles
    /// build buffer views across them). A range over a gap, over two pools, or over mappings that
    /// are not next to each other in the pool is refused: one pointer cannot show it.
    pub fn resolve(&self, addr: u64, len: u64) -> Option<(PoolInfo, *const u8)> {
        self.with_linear_mapping(addr, len, |pool, ptr, _| (pool.clone(), ptr))
    }

    /// Whether the table holds pool `id` (tests: a test pool is released once, as the runtime does).
    #[cfg(test)]
    pub(crate) fn knows_pool(&self, id: usize) -> bool {
        self.lock().pools.contains_key(&id)
    }

    /// The one mapping over title address `addr` as a window: (title start, title end, the address
    /// of its first byte in the pool's own mapping). For a caller that reads many ranges in a few
    /// places while it holds [`Self::hold_pools`] (the parallel bake scan's workers): a read inside
    /// the window then needs no lock. None where nothing is mapped.
    pub(crate) fn linear_window(&self, addr: u64) -> Option<(usize, usize, usize)> {
        let addr = usize::try_from(addr).ok()?;
        let g = self.lock();
        let (&at, m) = g.maps.range(..=addr).next_back()?;
        if m.len == 0 || addr >= at + m.len {
            return None;
        }
        let pool = g.pools.get(&m.pool)?;
        // A pool with no mapping of its own has nothing to read through (as in `read_plain`).
        if pool.base == 0 {
            return None;
        }
        Some((at, at + m.len, pool.base + m.offset))
    }

    /// Keeps every pool's own mapping mapped while held (`pool_released` waits for it), as
    /// [`Self::read_mapped_plain`] does over its copies: the windows of [`Self::linear_window`]
    /// stay readable meanwhile.
    pub(crate) fn hold_pools(&self) -> std::sync::RwLockReadGuard<'_, ()> {
        self.release_guard.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs with the mapped pool held stable against observer changes. The mapping version
    /// changes when any byte in the range is remapped, even to the same physical pages.
    pub(super) fn with_linear_mapping<T>(
        &self, addr: u64, len: u64, use_mapping: impl FnOnce(&PoolInfo, *const u8, u64) -> T,
    ) -> Option<T> {
        let (addr, len) = (
            usize::try_from(addr).ok()?,
            usize::try_from(len.max(1)).ok()?,
        );
        let g = self.lock();
        let (&at, m) = g.maps.range(..=addr).next_back()?;
        if addr >= at + m.len {
            return None;
        }
        let end = addr.checked_add(len)?;
        let (mut title_end, mut pool_end) = (at + m.len, m.offset + m.len);
        let mut mapped_at = m.mapped_at;
        while end > title_end {
            let next = g.maps.get(&title_end)?;
            // An empty mapping continues nothing: without this the walk would not advance.
            if next.len == 0 || next.pool != m.pool || next.offset != pool_end {
                return None;
            }
            title_end += next.len;
            pool_end += next.len;
            mapped_at = mapped_at.max(next.mapped_at);
        }
        let pool = g.pools.get(&m.pool)?;
        Some(use_mapping(pool, (pool.base + m.offset + (addr - at)) as *const u8, mapped_at))
    }

    /// The mappings over `[start, end)`, cut to it, in title order: `(title address, length,
    /// pool id, the address of those bytes in the pool's own mapping)`. Mappings of pools the
    /// table does not know are left out, as are empty ones.
    pub fn covering(&self, start: usize, end: usize) -> Vec<(usize, usize, usize, usize)> {
        let g = self.lock();
        let first = g
            .maps
            .range(..start)
            .next_back()
            .filter(|&(&at, m)| at + m.len > start)
            .map(|(&at, _)| at)
            .unwrap_or(start);
        g.maps
            .range(first..end)
            .filter_map(|(&at, m)| {
                let pool = g.pools.get(&m.pool)?;
                let (from, to) = (at.max(start), (at + m.len).min(end));
                (from < to).then(|| (from, to - from, m.pool, pool.base + m.offset + (from - at)))
            })
            .collect()
    }

    /// Mapped `(pool.id, offset, len)` chunks covering `[addr, addr + len)`, coalescing adjacent
    /// contiguous chunks in the same pool. Unmapped gaps are skipped cleanly.
    pub fn pool_ranges(&self, addr: u64, len: u64) -> Vec<(usize, u64, u64)> {
        let Ok(addr) = usize::try_from(addr) else {
            return Vec::new();
        };
        let Ok(len) = usize::try_from(len) else {
            return Vec::new();
        };
        let Some(end) = addr.checked_add(len) else {
            return Vec::new();
        };
        if len == 0 {
            return Vec::new();
        }
        #[cfg(test)]
        POOL_RANGES_ASKED.with(|n| n.set(n.get() + 1));
        let g = self.lock();
        let start_map = g
            .maps
            .range(..addr)
            .next_back()
            .filter(|&(&a, m)| a + m.len > addr)
            .map(|(&a, _)| a)
            .unwrap_or(addr);
        let mut out: Vec<(usize, u64, u64)> = Vec::new();
        for (&a, m) in g.maps.range(start_map..end) {
            if !g.pools.contains_key(&m.pool) {
                continue;
            }
            let lo = addr.max(a);
            let hi = end.min(a + m.len);
            if lo < hi {
                let off = (m.offset + (lo - a)) as u64;
                let clen = (hi - lo) as u64;
                if let Some((pid, last_off, last_len)) = out.last_mut()
                    && *pid == m.pool
                    && *last_off + *last_len == off
                {
                    *last_len += clen;
                } else {
                    out.push((m.pool, off, clen));
                }
            }
        }
        out
    }

    /// Whether any byte in `[addr, addr + len)` is currently mapped in a pool.
    pub fn any_mapped(&self, addr: u64, len: u64) -> bool {
        let Ok(addr) = usize::try_from(addr) else {
            return false;
        };
        let Ok(len) = usize::try_from(len) else {
            return false;
        };
        let Some(end) = addr.checked_add(len) else {
            return false;
        };
        if len == 0 {
            return false;
        }
        let g = self.lock();
        if g.maps
            .range(..addr)
            .next_back()
            .is_some_and(|(&a, m)| a + m.len > addr && g.pools.contains_key(&m.pool))
        {
            return true;
        }
        g.maps
            .range(addr..end)
            .any(|(_, m)| g.pools.contains_key(&m.pool))
    }

    /// Resolves the contiguous mapped prefix of `[addr, addr + len)`: returns
    /// [`ResolvedPrefix::Linear`] when all mapped pages up to `addr + len` (or the first unmapped
    /// gap) follow linearly in one pool, or [`ResolvedPrefix::Scattered`] with the mapped prefix
    /// byte length when they cross non-adjacent pool offsets or multiple pools without a gap.
    pub fn resolve_prefix(&self, addr: u64, len: u64) -> Option<ResolvedPrefix> {
        let (addr, len) = (
            usize::try_from(addr).ok()?,
            usize::try_from(len.max(1)).ok()?,
        );
        let g = self.lock();
        let (&at, m) = g.maps.range(..=addr).next_back()?;
        if addr >= at + m.len {
            return None;
        }
        let pool = g.pools.get(&m.pool)?;
        let end = addr.saturating_add(len);
        let (mut title_end, mut pool_end) = (at + m.len, m.offset + m.len);
        let mut linear = true;
        while end > title_end {
            let Some(next) = g
                .maps
                .get(&title_end)
                .filter(|n| n.len > 0 && g.pools.contains_key(&n.pool))
            else {
                break;
            };
            if next.pool != m.pool || next.offset != pool_end {
                linear = false;
            }
            title_end += next.len;
            pool_end = next.offset + next.len;
        }
        if linear {
            Some(ResolvedPrefix::Linear(
                pool.clone(),
                (pool.base + m.offset + (addr - at)) as *const u8,
            ))
        } else {
            Some(ResolvedPrefix::Scattered((title_end.min(end) - addr) as u64))
        }
    }

    /// What the title maps at `[addr, addr + len)`, as a number that changes when any mapping in
    /// it does: a hash of the mappings it crosses (title address, length, pool, offset), which
    /// must follow one another in title addresses. `None` where part of it is not mapped.
    pub fn signature(&self, addr: u64, len: u64) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let (addr, len) = (usize::try_from(addr).ok()?, usize::try_from(len.max(1)).ok()?);
        let end = addr.checked_add(len)?;
        let mut g = self.lock();
        let generation = g.generation;
        if g.signatures.0 != generation {
            g.signatures = (generation, Default::default());
        }
        if let Some(&known) = g.signatures.1.get(&(addr, len)) {
            return known;
        }
        let walk = |g: &Inner| -> Option<u64> {
            let (&at, m) = g.maps.range(..=addr).next_back()?;
            if addr >= at + m.len {
                return None;
            }
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (at, m.len, m.pool, m.offset).hash(&mut h);
            let mut title_end = at + m.len;
            while end > title_end {
                let next = g.maps.get(&title_end).filter(|n| n.len > 0)?;
                (title_end, next.len, next.pool, next.offset).hash(&mut h);
                title_end += next.len;
            }
            Some(h.finish())
        };
        let signature = walk(&g);
        if g.signatures.1.len() < 1 << 16 {
            g.signatures.1.insert((addr, len), signature);
        }
        signature
    }

    /// A number that changes whenever a pool or a mapping does: what a table built from
    /// [`PoolTable::mappings`] is current for.
    pub fn generation(&self) -> u64 {
        self.generation_published()
    }

    /// The title ranges whose mappings changed after generation `since` (merged, sorted), or
    /// `None` when the log no longer reaches back that far.
    pub fn changed_since(&self, since: u64) -> Option<Vec<(usize, usize)>> {
        let g = self.lock();
        if since < g.changes_floor {
            return None;
        }
        let mut r: Vec<(usize, usize)> = g.changes.iter().filter(|c| c.0 > since).map(|c| (c.1, c.2)).collect();
        drop(g);
        r.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(r.len());
        for (a, b) in r {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        Some(merged)
    }

    fn generation_published(&self) -> u64 {
        self.published_generation.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The mapping containing title address `addr`, if any, without copying the table.
    pub(super) fn mapping_at(&self, addr: u64) -> Option<super::addr::Mapping> {
        let addr_usize = usize::try_from(addr).ok()?;
        let g = self.lock();
        let (&at, m) = g.maps.range(..=addr_usize).next_back()?;
        if addr_usize - at >= m.len {
            return None;
        }
        let pool = g.pools.get(&m.pool)?;
        Some(super::addr::Mapping {
            at: at as u64,
            len: m.len as u64,
            pool: pool.id,
            base: pool.base,
            pool_len: pool.len as u64,
            offset: m.offset as u64,
        })
    }

    /// Every mapping, by title address: `(at, len, pool, offset in the pool)`.
    pub fn mappings(&self) -> (u64, Vec<(usize, usize, PoolInfo, usize)>) {
        let g = self.lock();
        let maps = g
            .maps
            .iter()
            .filter_map(|(&at, m)| Some((at, m.len, g.pools.get(&m.pool)?.clone(), m.offset)))
            .collect();
        (g.generation, maps)
    }

    /// For a diagnostic: the mapping holding `addr` as (start, length, pool, offset in the pool,
    /// generation it was mapped at, the pool's length as the table has it).
    pub fn debug_at(&self, addr: usize) -> Option<(usize, usize, usize, usize, u64, usize)> {
        let g = self.lock();
        let (&at, m) = g.maps.range(..=addr).next_back().filter(|&(&a, m)| addr < a + m.len)?;
        Some((at, m.len, m.pool, m.offset, m.mapped_at, g.pools.get(&m.pool).map_or(0, |p| p.len)))
    }

    /// What changed after generation `since`, read at one moment: the generation now, the title
    /// ranges whose mappings changed (merged, sorted), and the mappings that overlap those ranges
    /// (in title-address order, as [`Self::mappings`] gives them). `None` when the change log no
    /// longer reaches back to `since`. An incremental page-table build needs no more than this.
    #[allow(clippy::type_complexity)]
    pub fn delta_since(&self, since: u64) -> Option<(u64, Vec<(usize, usize)>, Vec<(usize, usize, PoolInfo, usize)>)> {
        let g = self.lock();
        if since < g.changes_floor {
            return None;
        }
        let mut r: Vec<(usize, usize)> = g.changes.iter().filter(|c| c.0 > since).map(|c| (c.1, c.2)).collect();
        r.sort_unstable();
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(r.len());
        for (a, b) in r {
            match ranges.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => ranges.push((a, b)),
            }
        }
        let mut maps = Vec::new();
        // Ranges are sorted and mappings come in address order: one over two ranges is listed once.
        let mut last_at: Option<usize> = None;
        for &(lo, hi) in &ranges {
            let before = g.maps.range(..lo).next_back().filter(|&(&a, m)| a + m.len > lo);
            for (&at, m) in before.into_iter().chain(g.maps.range(lo..hi)) {
                if last_at.is_some_and(|l| at <= l) {
                    continue;
                }
                last_at = Some(at);
                if let Some(pool) = g.pools.get(&m.pool) {
                    maps.push((at, m.len, pool.clone(), m.offset));
                }
            }
        }
        Some((g.generation, ranges, maps))
    }

    /// Whether a pool was released that [`Self::take_released`] has not handed out yet.
    pub fn released_pending(&self) -> bool {
        !self.lock().released.is_empty()
    }

    /// Pools released since the last call; the host drops their buffers.
    pub fn take_released(&self) -> Vec<usize> {
        std::mem::take(&mut self.lock().released)
    }

    /// Reads `[addr, addr + out.len())` across the title-address spans mapped in this table,
    /// coalescing adjacent mappings (even across different pools or out-of-order physical pages)
    /// into one `read_span` call each and zeroing unmapped gaps without calling `read_span` or
    /// querying VM regions. Returns `None` when no mapping overlaps `[addr, addr + out.len())`,
    /// `Some(true)` when the entire range was mapped and read cleanly, and `Some(false)` when part
    /// of the range was unmapped or `read_span` reported a partial/failed span.
    pub fn read_mapped_with(
        &self,
        addr: usize,
        out: &mut [u8],
        mut read_span: impl FnMut(usize, &mut [u8]) -> bool,
    ) -> Option<bool> {
        if out.is_empty() {
            return Some(true);
        }
        let end = addr.checked_add(out.len())?;
        let mut inline = [(0usize, 0usize); 8];
        let mut inline_len = 0usize;
        let mut extra: Vec<(usize, usize)> = Vec::new();
        {
            let g = self.lock();
            let before = g
                .maps
                .range(..addr)
                .next_back()
                .filter(|&(&a, m)| a.saturating_add(m.len) > addr);
            for (&a, m) in before.into_iter().chain(g.maps.range(addr..end)) {
                if m.len == 0 || !g.pools.contains_key(&m.pool) {
                    continue;
                }
                let start = addr.max(a);
                let stop = end.min(a.saturating_add(m.len));
                if start >= stop {
                    continue;
                }
                let merged = if !extra.is_empty() {
                    extra.last_mut()
                } else if inline_len > 0 {
                    Some(&mut inline[inline_len - 1])
                } else {
                    None
                };
                if let Some(last) = merged.filter(|last| last.1 == start) {
                    last.1 = stop;
                } else if inline_len < inline.len() {
                    inline[inline_len] = (start, stop);
                    inline_len += 1;
                } else {
                    extra.push((start, stop));
                }
            }
            if inline_len == 0 {
                return None;
            }
        }
        let mut cur = addr;
        let mut whole = true;
        for &(start, stop) in inline[..inline_len].iter().chain(extra.iter()) {
            if cur < start {
                out[cur - addr..start - addr].fill(0);
                whole = false;
            }
            if !read_span(start, &mut out[start - addr..stop - addr]) {
                whole = false;
            }
            cur = stop;
        }
        if cur < end {
            out[cur - addr..].fill(0);
            whole = false;
        }
        Some(whole)
    }

    /// Reads `[addr, addr + out.len())` out of the pools' own mappings of every mapping over it
    /// (scattered pages and several pools alike), with zeros where nothing is mapped: `Some(whole)`;
    /// `None` when no mapping overlaps it, or one that does lies in a pool without a mapping of its
    /// own (the caller then reads the kernel's way). Unlike [`Self::read_plain`] it copies without
    /// `inner`, under `release_guard` shared: whole textures, on several threads at once, at a
    /// plain copy's speed. The kernel read it replaces for texture reads ran ~4x slower and once
    /// per span (3 Dec: ~3 GB/s per texture-read thread in the intro's loading bursts).
    ///
    /// The bytes are those the pool held at the copy, as [`Self::read_plain`] gives them.
    pub fn read_mapped_plain(&self, addr: usize, out: &mut [u8]) -> Option<bool> {
        if out.is_empty() {
            return Some(true);
        }
        let end = addr.checked_add(out.len())?;
        let _reading = self.release_guard.read().unwrap_or_else(|e| e.into_inner());
        // (title start, title stop, the same bytes in the pool's own mapping)
        let mut pieces: Vec<(usize, usize, usize)> = Vec::new();
        {
            let g = self.lock();
            let before = g.maps.range(..addr).next_back().filter(|&(&a, m)| a.saturating_add(m.len) > addr);
            for (&a, m) in before.into_iter().chain(g.maps.range(addr..end)) {
                let Some(pool) = g.pools.get(&m.pool).filter(|_| m.len != 0) else { continue };
                let (start, stop) = (addr.max(a), end.min(a.saturating_add(m.len)));
                if start >= stop {
                    continue;
                }
                let (from, to) = (m.offset + (start - a), m.offset + (stop - a));
                if pool.base == 0 || to > pool.len {
                    return None;
                }
                pieces.push((start, stop, pool.base + from));
            }
        }
        if pieces.is_empty() {
            return None;
        }
        let (mut cur, mut whole) = (addr, true);
        for (start, stop, src) in pieces {
            if cur < start {
                out[cur - addr..start - addr].fill(0);
                whole = false;
            }
            // SAFETY: `src` is `stop - start` bytes inside the pool's own mapping (checked against
            // its length above), which stays mapped while `release_guard` is held shared:
            // `pool_released` takes it exclusively, and the runtime unmaps that mapping only after
            // `pool_released` returns.
            unsafe { copy_volatile(src as *const u8, &mut out[start - addr..stop - addr]) };
            cur = stop;
        }
        if cur < end {
            out[cur - addr..].fill(0);
            whole = false;
        }
        Some(whole)
    }

    /// Copies `[addr, addr + out.len())` of title memory out of the pool's own mapping when one
    /// pool shows all of it in one contiguous run ([`Self::with_linear_mapping`]); false when it
    /// does not (unmapped bytes, two pools, a gap), when `out` is empty or longer than
    /// [`PLAIN_READ_MAX`], or when the pool has no mapping of its own. The caller then reads the
    /// way it did before (`safe_read`'s kernel call), so a refusal changes nothing.
    ///
    /// Why it is safe without a kernel check: the copy runs while `inner` is held. A pool's own
    /// mapping is never moved, protected or unmapped before `pool_released`, which needs `inner`,
    /// and the runtime unmaps it only after that call returns (or later, at `let_go_of_pool`). So
    /// the bytes stay mapped and readable for the whole copy. The title's view of the pool at
    /// `addr` may change meanwhile; then the copy shows the bytes it showed a moment before, as a
    /// kernel read that ran a moment earlier would.
    ///
    /// What differs from the kernel read: a title view the title protected against reads (none is
    /// known) reads as its bytes here, which is what the GPU sees through the pool's buffer.
    pub fn read_plain(&self, addr: usize, out: &mut [u8]) -> bool {
        if out.is_empty() || out.len() > PLAIN_READ_MAX {
            return false;
        }
        // Inside a mapping this thread read through while the table has not changed since: no
        // lock of `inner`, which the texture probes waited for while other threads held it (~0.7%
        // of the host thread, SA5, 9 Dec). `release_guard` shared keeps the pool's own mapping as
        // a release would (it changes the generation, checked under the guard).
        if let Some(end) = addr.checked_add(out.len()) {
            let windows = PLAIN_WINDOWS.with(std::cell::Cell::get);
            if let Some(&(_, generation, start, _, host)) = windows
                .iter()
                .find(|&&(id, generation, start, stop, _)| id == self.id.0 && generation != 0 && start <= addr && end <= stop)
            {
                let _pools = self.hold_pools();
                if self.published_generation.load(std::sync::atomic::Ordering::Acquire) == generation {
                    #[cfg(test)]
                    PLAIN_WINDOW_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    // SAFETY: inside one mapping of a pool not released since the window was
                    // recorded (the generation would have moved), whose own mapping stays mapped
                    // while `release_guard` is held shared. Volatile, as below.
                    unsafe { copy_volatile((host + (addr - start)) as *const u8, out) };
                    return true;
                }
            }
        }
        // A read inside one mapping (most): copied and its window recorded under one lock.
        {
            let g = self.lock();
            if let Some((&at, m)) = g.maps.range(..=addr).next_back()
                && m.len != 0
                && addr >= at
                && addr.checked_add(out.len()).is_some_and(|end| end <= at + m.len)
                && let Some(pool) = g.pools.get(&m.pool)
            {
                if pool.base == 0 {
                    return false;
                }
                let host = pool.base + m.offset;
                // SAFETY: inside the pool's own read-write mapping (one mapping covers the range),
                // which stays mapped while `inner` is held. Volatile, as below.
                unsafe { copy_volatile((host + (addr - at)) as *const u8, out) };
                let window = (self.id.0, g.generation, at, at + m.len, host);
                drop(g);
                Self::remember_plain_window(window);
                return true;
            }
        }
        let read = self.with_linear_mapping(addr as u64, out.len() as u64, |pool, src, _| {
            if pool.base == 0 {
                return false;
            }
            // SAFETY: `src` points into the pool's own read-write mapping for `out.len()` bytes
            // (`with_linear_mapping` walked mappings covering the whole range in that pool), and
            // the mapping stays mapped while `inner` is held (see above). Title threads and the
            // GPU may store into those bytes concurrently: volatile reads take whatever is there
            // and never let the compiler assume the memory is unchanged. `[u8; N]` has alignment 1.
            unsafe { copy_volatile(src, out) };
            true
        }) == Some(true);
        read
    }

    /// Keeps `window` (table, generation, title start, end, pool address) for [`Self::read_plain`].
    fn remember_plain_window(window: (u64, u64, usize, usize, usize)) {
        let slot = PLAIN_NEXT.with(|n| {
            let i = n.get();
            n.set((i + 1) % 4);
            i
        });
        PLAIN_WINDOWS.with(|w| {
            let mut all = w.get();
            all[slot] = window;
            w.set(all);
        });
    }

    /// Bytes of `[addr, addr + len)` currently mapped in a live pool, coalescing adjacent
    /// mappings like [`Self::read_mapped_with`]. 0 when no mapping overlaps the range.
    pub fn mapped_len(&self, addr: usize, len: usize) -> usize {
        let Some(end) = addr.checked_add(len) else { return 0 };
        if len == 0 {
            return 0;
        }
        let g = self.lock();
        let before = g
            .maps
            .range(..addr)
            .next_back()
            .filter(|&(&a, m)| a.saturating_add(m.len) > addr);
        let mut total = 0usize;
        for (&a, m) in before.into_iter().chain(g.maps.range(addr..end)) {
            if m.len == 0 || !g.pools.contains_key(&m.pool) {
                continue;
            }
            let start = addr.max(a);
            let stop = end.min(a.saturating_add(m.len));
            if start < stop {
                total += stop - start;
            }
        }
        total
    }
}

/// The longest read [`PoolTable::read_plain`] serves. It copies while holding the pool table's
/// lock, which title threads take to map and unmap memory: 64 KiB is a few microseconds. Longer
/// reads (whole textures, in 1 MiB chunks) pay one kernel call per chunk, which is little next to
/// the copy itself.
pub const PLAIN_READ_MAX: usize = 64 << 10;

/// Copies `out.len()` bytes from `src` with volatile 8-byte (then 1-byte) loads.
///
/// # Safety
/// `src..src + out.len()` must be mapped and readable for the whole call.
unsafe fn copy_volatile(src: *const u8, out: &mut [u8]) {
    let (words, tail) = out.as_chunks_mut::<8>();
    for (i, dst) in words.iter_mut().enumerate() {
        // SAFETY: in range by the caller's contract; `[u8; 8]` has alignment 1.
        *dst = unsafe { src.add(i * 8).cast::<[u8; 8]>().read_volatile() };
    }
    let base = words.len() * 8;
    for (j, b) in tail.iter_mut().enumerate() {
        // SAFETY: in range by the caller's contract.
        *b = unsafe { src.add(base + j).read_volatile() };
    }
}

#[cfg(test)]
thread_local! {
    /// [`PoolTable::pool_ranges`] questions asked on this thread (tests: what a check costs).
    pub(crate) static POOL_RANGES_ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

impl PoolObserver for PoolTable {
    fn pool_created(&self, pool: &PoolInfo) {
        let mut g = self.lock();
        g.generation += 1;
        g.pools.insert(pool.id, pool.clone());
        self.published_generation.store(g.generation, std::sync::atomic::Ordering::Release);
    }

    fn pool_released(&self, pool: &PoolInfo) {
        // BAREMETAL_NATIVE_UNMAP_DRAIN: before the pool table forgets the pool, and before its
        // pages go (unlocked: the GPU's completions do not take the table).
        super::drain::leaving("pool release", pool.base, pool.len);
        // No copy out of the pool's own mapping is running past this point ([`Self::read_mapped_plain`]).
        let _releasing = self.release_guard.write().unwrap_or_else(|e| e.into_inner());
        let mut g = self.lock();
        g.generation += 1;
        g.pools.remove(&pool.id);
        let gone: Vec<(usize, usize)> = g.maps.iter().filter(|(_, m)| m.pool == pool.id).map(|(&at, m)| (at, at + m.len)).collect();
        for (a, b) in gone {
            g.note_change(a, b);
        }
        g.maps.retain(|_, m| m.pool != pool.id);
        g.released.push(pool.id);
        self.published_generation.store(g.generation, std::sync::atomic::Ordering::Release);
    }

    fn mapped(&self, at: usize, len: usize, pool: &PoolInfo, offset: usize) {
        #[cfg(target_os = "macos")]
        if super::textures::write_watch::mode() != super::textures::write_watch::Mode::Off {
            use std::sync::atomic::Ordering::Relaxed;
            // Store the complemented lower bound so Default is an empty hull.
            self.mapping_hull[0].fetch_max(!at, Relaxed);
            self.mapping_hull[1].fetch_max(at.saturating_add(len), Relaxed);
        }
        let mut g = self.lock();
        g.pools.entry(pool.id).or_insert_with(|| pool.clone());
        g.cut(at, len);
        g.note_change(at, at + len);
        let mapped_at = g.generation;
        g.maps.insert(
            at,
            Map {
                len,
                pool: pool.id,
                offset,
                mapped_at,
            },
        );
        self.published_generation.store(g.generation, std::sync::atomic::Ordering::Release);
    }

    fn unmapped(&self, at: usize, len: usize) {
        // BAREMETAL_NATIVE_UNMAP_DRAIN: called before the view goes; GPU work committed before
        // may still use it.
        super::drain::leaving("unmap", at, len);
        let mut g = self.lock();
        g.cut(at, len);
        g.note_change(at, at + len);
        self.published_generation.store(g.generation, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(id: usize) -> PoolInfo {
        PoolInfo {
            id,
            base: 0x1000_0000 * id,
            len: 0x100_0000,
            memory_entry: None,
        }
    }

    /// A cached signature is never served after the table changed: remapping or unmapping what a
    /// range shows gives a freshly walked value.
    #[test]
    fn linear_mapping_version_changes_only_for_remapped_bytes() {
        let table = PoolTable::default();
        let pool = PoolInfo { id: 1, base: 0x8000, len: 0x4000, memory_entry: None };
        table.pool_created(&pool);
        table.mapped(0x10000, 0x3000, &pool, 0);
        let version = || table.with_linear_mapping(0x11000, 0x2000, |_, _, mapped_at| mapped_at);
        let initial = version().unwrap();

        table.mapped(0x10000, 0x1000, &pool, 0);
        assert_eq!(version(), Some(initial), "remapping adjacent bytes preserves the version");

        table.unmapped(0x12000, 0x1000);
        assert_eq!(version(), None, "part of the range is unmapped");
        table.mapped(0x12000, 0x1000, &pool, 0x2000);
        assert_ne!(version().unwrap(), initial, "the same physical offset is a fresh mapping");
    }

    #[test]
    fn a_signature_follows_every_change_of_the_table() {
        let t = PoolTable::default();
        let (p, q) = (pool(1), pool(2));
        t.pool_created(&p);
        t.pool_created(&q);
        t.mapped(0x7000_0000, 0x20_0000, &p, 0);
        let first = t.signature(0x7000_0000, 0x20_0000);
        assert!(first.is_some());
        assert_eq!(t.signature(0x7000_0000, 0x20_0000), first, "unchanged table: the same value");
        // Another pool's pages under part of the range.
        t.mapped(0x7010_0000, 0x1000, &q, 0);
        let remapped = t.signature(0x7000_0000, 0x20_0000);
        assert!(remapped.is_some() && remapped != first, "a remap changes it");
        // The same pages again (now in three mappings, so a value of its own): not the stale
        // remapped one.
        t.mapped(0x7010_0000, 0x1000, &p, 0x10_0000);
        let back = t.signature(0x7000_0000, 0x20_0000);
        assert!(back.is_some() && back != remapped, "a cached value is not served after a change");
        t.unmapped(0x7010_0000, 0x1000);
        assert_eq!(t.signature(0x7000_0000, 0x20_0000), None, "a hole gives none");
    }

    #[test]
    fn every_observer_mutation_publishes_the_snapshot_generation() {
        let t = PoolTable::default();
        let p = pool(1);
        let check = |previous| {
            let generation = t.generation();
            assert!(generation > previous);
            assert_eq!(generation, t.mappings().0);
            generation
        };
        t.pool_created(&p);
        let generation = check(0);
        t.mapped(0x7000_0000, 65536, &p, 0);
        let generation = check(generation);
        t.unmapped(0x7000_0000, 32768);
        let generation = check(generation);
        t.pool_released(&p);
        check(generation);
    }

    #[test]
    fn maps_cut_and_resolve() {
        let t = PoolTable::default();
        let p = pool(1);
        t.pool_created(&p);
        t.mapped(0x7000_0000, 0x40_0000, &p, 0x1_0000);
        let (info, ptr) = t.resolve(0x7000_0100, 16).unwrap();
        assert_eq!((info.id, ptr as usize), (1, p.base + 0x1_0100));
        // Unmapping the middle leaves both ends, still showing the right offsets.
        t.unmapped(0x7010_0000, 0x10_0000);
        assert!(t.resolve(0x7010_0000, 1).is_none());
        let (_, ptr) = t.resolve(0x7020_0000, 4).unwrap();
        assert_eq!(ptr as usize, p.base + 0x1_0000 + 0x20_0000);
        // A range across the hole is refused; a remap over it replaces what it showed.
        assert!(t.resolve(0x700F_FFF0, 0x20).is_none());
        let q = pool(2);
        t.mapped(0x7000_0000, 0x1000, &q, 0);
        assert_eq!(t.resolve(0x7000_0010, 1).unwrap().0.id, 2);
        assert_eq!(t.resolve(0x7000_1000, 1).unwrap().0.id, 1);
        t.pool_released(&p);
        assert!(t.resolve(0x7000_1000, 1).is_none());
        assert_eq!(t.take_released(), vec![1]);
    }

    #[test]
    fn a_range_over_adjacent_mappings_resolves_when_the_pool_continues() {
        let t = PoolTable::default();
        let (p, q) = (pool(1), pool(2));
        t.pool_created(&p);
        t.pool_created(&q);
        // Three 64 KiB pages of one allocation, reported one at a time, in pool order.
        for i in 0..3 {
            t.mapped(0x7000_0000 + i * 0x1_0000, 0x1_0000, &p, 0x4_0000 + i * 0x1_0000);
        }
        // Over one boundary, and over all three.
        let (info, ptr) = t.resolve(0x7000_fff0, 0x20).unwrap();
        assert_eq!((info.id, ptr as usize), (1, p.base + 0x4_fff0));
        let (_, ptr) = t.resolve(0x7000_8000, 0x2_0000).unwrap();
        assert_eq!(ptr as usize, p.base + 0x4_8000);
        // Up to the last byte, not past it.
        assert!(t.resolve(0x7000_0000, 0x3_0000).is_some());
        assert!(t.resolve(0x7000_0000, 0x3_0001).is_none());
        // The next title page shows the same pool, but not the bytes that follow in it.
        t.mapped(0x7003_0000, 0x1_0000, &p, 0x9_0000);
        assert!(t.resolve(0x7002_fff0, 0x20).is_none());
        assert!(t.resolve(0x7003_0000, 0x10).is_some());
        // The next title page shows another pool at the offset that would follow.
        t.mapped(0x7003_0000, 0x1_0000, &q, 0x7_0000);
        assert!(t.resolve(0x7002_fff0, 0x20).is_none());
        // A length that wraps is refused, not followed.
        assert!(t.resolve(0x7000_0000, u64::MAX).is_none());
    }

    #[test]
    fn an_empty_mapping_ends_the_walk() {
        let t = PoolTable::default();
        let p = pool(1);
        t.pool_created(&p);
        t.mapped(0x7000_0000, 0x1_0000, &p, 0x4_0000);
        // Empty, at the next address, with the pool and offset that would continue the first.
        t.mapped(0x7001_0000, 0, &p, 0x5_0000);
        assert!(t.resolve(0x7000_fff0, 0x20).is_none());
        // What lies wholly in the first mapping still resolves.
        assert_eq!(t.resolve(0x7000_fff0, 0x10).unwrap().1 as usize, p.base + 0x4_fff0);
        // An address in the empty mapping is in no mapping.
        t.unmapped(0x7000_0000, 0x1_0000);
        assert!(t.resolve(0x7001_0000, 1).is_none());
    }

    #[test]
    fn changed_since_lists_the_ranges_changed_after_a_generation_merged() {
        let t = PoolTable::default();
        let pool = pool(1);
        t.mapped(0x10000, 0x1000, &pool, 0);
        let g = t.generation();
        t.mapped(0x20000, 0x1000, &pool, 0x1000);
        t.unmapped(0x20800, 0x1000);
        t.mapped(0x40000, 0x1000, &pool, 0x2000);
        assert_eq!(t.changed_since(g), Some(vec![(0x20000, 0x21800), (0x40000, 0x41000)]));
        assert_eq!(t.changed_since(t.generation()), Some(vec![]));
    }

    /// What an incremental page table is given: the generation, the ranges changed after `since`,
    /// and the mappings over them (one over two ranges listed once; a released pool's ranges are
    /// changes with no mapping left).
    #[test]
    fn delta_since_gives_the_changed_ranges_and_the_mappings_over_them() {
        let t = PoolTable::default();
        let (a, b) = (pool(1), pool(2));
        t.pool_created(&a);
        t.pool_created(&b);
        t.mapped(0x10000, 0x30000, &a, 0);
        t.mapped(0x80000, 0x10000, &b, 0);
        let g = t.generation();
        // Two holes in the first mapping, a page of it mapped again, and a new mapping far away.
        t.unmapped(0x18000, 0x1000);
        t.unmapped(0x28000, 0x1000);
        t.mapped(0x20000, 0x1000, &a, 0x20000);
        t.mapped(0xa0000, 0x10000, &b, 0x10000);
        let (now, ranges, maps) = t.delta_since(g).unwrap();
        assert_eq!(now, t.generation());
        assert_eq!(ranges, vec![(0x18000, 0x19000), (0x20000, 0x21000), (0x28000, 0x29000), (0xa0000, 0xb0000)]);
        // Only mappings over a changed range: the pieces beside a hole do not reach into it.
        let starts: Vec<usize> = maps.iter().map(|m| m.0).collect();
        assert_eq!(starts, vec![0x20000, 0xa0000]);
        // Released: its mappings' ranges are changes, and no mapping is left over them.
        let g = t.generation();
        t.pool_released(&b);
        let (_, ranges, maps) = t.delta_since(g).unwrap();
        assert_eq!(ranges, vec![(0x80000, 0x90000), (0xa0000, 0xb0000)]);
        assert!(maps.is_empty());
        // Nothing since now.
        assert_eq!(t.delta_since(t.generation()).map(|d| d.1), Some(vec![]));
    }

    #[test]
    fn cut_spans_multiple_mappings_and_keeps_their_edges() {
        let t = PoolTable::default();
        let p = pool(1);
        for (base, offset) in [(0x1000, 0), (0x3000, 0x4000), (0x6000, 0x8000)] {
            t.mapped(base, 0x2000, &p, offset);
        }
        let before = t.generation();
        t.unmapped(0x2000, 0x5000);
        assert_eq!(t.generation(), before + 1);
        assert_eq!(t.resolve(0x1fff, 1).unwrap().1 as usize, p.base + 0xfff);
        for addr in [0x2000, 0x3000, 0x6000, 0x6fff] {
            assert!(t.resolve(addr, 1).is_none());
        }
        assert_eq!(t.resolve(0x7000, 1).unwrap().1 as usize, p.base + 0x9000);
    }

    #[test]
    fn mapped_len_sums_overlaps_and_ignores_gaps_and_dead_pools() {
        let t = PoolTable::default();
        let (p, q) = (pool(1), pool(2));
        t.pool_created(&p);
        t.pool_created(&q);
        t.mapped(0x2000, 0x1000, &p, 0x400);
        t.mapped(0x5000, 0x2000, &q, 0x800);
        // Whole ranges, partial overlaps at both edges, the gap, and outside.
        assert_eq!(t.mapped_len(0x2000, 0x1000), 0x1000);
        assert_eq!(t.mapped_len(0x2800, 0x1000), 0x800);
        assert_eq!(t.mapped_len(0x1000, 0x1800), 0x800);
        assert_eq!(t.mapped_len(0x3000, 0x2000), 0);
        assert_eq!(t.mapped_len(0x5800, 0x1000), 0x1000);
        assert_eq!(t.mapped_len(0x1000, 0x6000), 0x3000);
        assert_eq!(t.mapped_len(0x9000, 0x1000), 0);
        assert_eq!(t.mapped_len(0x2000, 0), 0);
        // A mapping whose pool was released counts nothing.
        t.pool_released(&q);
        assert_eq!(t.mapped_len(0x5000, 0x2000), 0);
        assert_eq!(t.mapped_len(0x2000, 0x1000), 0x1000);
    }

    #[test]
    fn mapping_at_finds_single_address_without_snapshot() {
        let t = PoolTable::default();
        let (p, q) = (pool(1), pool(2));
        t.mapped(0x2000, 0x1000, &p, 0x400);
        t.mapped(0x5000, 0x2000, &q, 0x800);
        assert!(t.mapping_at(0x1fff).is_none());
        let first = t.mapping_at(0x2000).unwrap();
        assert_eq!((first.at, first.len, first.pool, first.offset), (0x2000, 0x1000, 1, 0x400));
        assert!(t.mapping_at(0x2fff).is_some());
        assert!(t.mapping_at(0x3000).is_none());
        let second = t.mapping_at(0x6fff).unwrap();
        assert_eq!((second.at, second.len, second.pool, second.offset), (0x5000, 0x2000, 2, 0x800));
        assert!(t.mapping_at(0x7000).is_none());
    }

    #[test]
    fn read_mapped_with_coalesces_adjacent_pages_across_pools_and_zeroes_gaps() {
        let t = PoolTable::default();
        let (pa, pb) = (pool(1), pool(2));
        t.pool_created(&pa);
        t.pool_created(&pb);

        // No mapping yet: returns None so callers can fall back to non-pool memory reads.
        let mut out = vec![0xffu8; 6 * 0x1_0000];
        assert_eq!(
            t.read_mapped_with(0x9000_0000, &mut out, |_, _| panic!("should not be called")),
            None
        );
        assert!(out.iter().all(|&b| b == 0xff));

        // Map scattered pages in descending pool order across two pools, leaving page 1 and pages
        // 4..6 unmapped (mip-streamed texture with an unmapped hole and unmapped fine mips).
        t.mapped(0x9000_0000, 0x1_0000, &pa, 5 * 0x1_0000);
        t.mapped(0x9002_0000, 0x1_0000, &pb, 2 * 0x1_0000);
        t.mapped(0x9003_0000, 0x1_0000, &pa, 0x1_0000);

        let mut spans_seen = Vec::new();
        assert_eq!(
            t.read_mapped_with(0x9000_0000, &mut out, |at, dst| {
                spans_seen.push((at, dst.len()));
                dst.fill(((at - 0x9000_0000) >> 16) as u8 + 0x21);
                true
            }),
            Some(false)
        );
        // Pages 2 and 3 come from different pools (`pb` then `pa`) at out-of-order pool offsets,
        // yet coalesce into one contiguous title-address span `(0x9002_0000, 0x2_0000)`.
        assert_eq!(
            spans_seen,
            vec![(0x9000_0000, 0x1_0000), (0x9002_0000, 0x2_0000)]
        );
        assert!(out[..0x1_0000].iter().all(|&b| b == 0x21));
        assert!(out[0x1_0000..0x2_0000].iter().all(|&b| b == 0));
        assert!(out[0x2_0000..0x4_0000].iter().all(|&b| b == 0x23));
        assert!(out[0x4_0000..].iter().all(|&b| b == 0));

        // Mapping the remaining pages coalesces all 6 pages into a single whole read (`Some(true)`).
        t.mapped(0x9001_0000, 0x1_0000, &pa, 7 * 0x1_0000);
        t.mapped(0x9004_0000, 0x2_0000, &pb, 0);
        out.fill(0xff);
        spans_seen.clear();
        assert_eq!(
            t.read_mapped_with(0x9000_0000, &mut out, |at, dst| {
                spans_seen.push((at, dst.len()));
                dst.fill(0x5a);
                true
            }),
            Some(true)
        );
        assert_eq!(spans_seen, vec![(0x9000_0000, 6 * 0x1_0000)]);
        assert!(out.iter().all(|&b| b == 0x5a));
    }

    #[test]
    fn resolve_prefix_handles_linear_descending_and_partially_mapped_spans() {
        let t = PoolTable::default();
        let (p, q) = (pool(1), pool(2));
        t.pool_created(&p);
        t.pool_created(&q);

        // Two contiguous pages in pool 1, then a descending page in pool 1, then a page in pool 2,
        // followed by an unmapped gap.
        t.mapped(0x7000_0000, 0x1_0000, &p, 0x4_0000);
        t.mapped(0x7001_0000, 0x1_0000, &p, 0x5_0000);
        t.mapped(0x7002_0000, 0x1_0000, &p, 0x2_0000);
        t.mapped(0x7003_0000, 0x1_0000, &q, 0x1_0000);

        // Linear span inside the first two pages stays on the pool buffer.
        assert_eq!(
            t.resolve_prefix(0x7000_8000, 0x1_8000),
            Some(ResolvedPrefix::Linear(p.clone(), (p.base + 0x4_8000) as *const u8))
        );
        // Crossing into the descending page reports Scattered with the requested length.
        assert_eq!(
            t.resolve_prefix(0x7001_FFF0, 0x40),
            Some(ResolvedPrefix::Scattered(0x40))
        );
        // Partially mapped reserved range stops cleanly at the unmapped gap (0x7004_0000).
        assert_eq!(
            t.resolve_prefix(0x7000_1000, 0x10_0000),
            Some(ResolvedPrefix::Scattered(0x3_F000))
        );
        // Partially mapped range whose mapped prefix is linear stays Linear.
        t.unmapped(0x7002_0000, 0x2_0000);
        assert_eq!(
            t.resolve_prefix(0x7000_1000, 0x10_0000),
            Some(ResolvedPrefix::Linear(p, (0x1000_0000 + 0x4_1000) as *const u8))
        );
        assert_eq!(t.resolve_prefix(0x7002_0000, 0x100), None);
    }
}

/// A regression measure, run by hand (`cargo test --release -p baremetal-gpu --lib
/// signature_walks_of_a_follow_pass -- --ignored --nocapture`): `PoolTable::signature` over the
/// ranges `NativeHost::follow_title_pages` checks at each look, in a pool table laid out like the
/// world's (synthetic addresses and sizes, no title data). M5 Pro, 27 November: 36-78 us for the
/// 174 MiB view; a look over the entries a world run had (one range per entry) 2.7-3.1 ms; the
/// same look walking each distinct range once, as `follow_title_pages` does, 60-90 us.
#[cfg(test)]
mod signature_timing {
    use super::*;

    const PAGE: usize = 1 << 16;

    /// A table of `others` scattered one-page mappings, plus the world's three large views as
    /// one-page mappings from pools in descending page order (the 174 MiB one over three runs
    /// of pool pages apart).
    fn world(others: usize) -> (PoolTable, [(u64, u64); 3]) {
        let t = PoolTable::default();
        let pool = |id: usize, len: usize| PoolInfo { id, base: 0x1000_0000_0000 + id * (1 << 34), len, memory_entry: None };
        let views = [(0x2000_0000u64, 182_452_224u64), (0xd_0000_0000, 52_428_800), (0xd_4000_0000, 25_165_824)];
        for (k, &(at, len)) in views.iter().enumerate() {
            let pages = (len as usize).div_ceil(PAGE);
            let p = pool(1 + k, 4 * pages * PAGE);
            t.pool_created(&p);
            for n in 0..pages {
                // Three runs of descending pool pages, apart from one another.
                let run = n * 3 / pages;
                let offset = (run * 2 * pages + (pages - n)) * PAGE;
                t.mapped(at as usize + n * PAGE, PAGE, &p, offset);
            }
        }
        let p = pool(9, others * PAGE);
        t.pool_created(&p);
        for n in 0..others {
            t.mapped(0x8_0000_0000 + 2 * n * PAGE, PAGE, &p, n * PAGE);
        }
        (t, views)
    }

    fn time(what: &str, n: u32, mut f: impl FnMut()) -> f64 {
        f();
        let start = std::time::Instant::now();
        for _ in 0..n {
            f();
        }
        let us = start.elapsed().as_secs_f64() * 1e6 / f64::from(n);
        println!("{what}: {us:.1} us");
        us
    }

    #[test]
    #[ignore]
    fn signature_walks_of_a_follow_pass() {
        for others in [1_000, 10_000, 100_000] {
            let (t, [big, mid, small]) = world(others);
            println!("-- {others} other mappings");
            let sig = |(a, l): (u64, u64)| std::hint::black_box(t.signature(a, l));
            time("174 MiB view", 200, || { sig(big); });
            time("50 MiB view", 200, || { sig(mid); });
            time("24 MiB view", 200, || { sig(small); });
            time("a range in no pool (host memory)", 2_000, || { sig((0x7f00_0000_0000, 21_045_760)); });
            // The entries a look at 1,000 checked in a world run: 54 of the 174 MiB range, 12 of
            // the 50 MiB one, 59 of the 24 MiB one, 571 outside every pool.
            time("a look, one walk per entry (54 + 12 + 59 + 571 entries)", 20, || {
                for _ in 0..54 { sig(big); }
                for _ in 0..12 { sig(mid); }
                for _ in 0..59 { sig(small); }
                for _ in 0..571 { sig((0x7f00_0000_0000, 21_045_760)); }
            });
            time("the same look, each distinct range walked once", 20, || {
                let mut walked = std::collections::HashMap::new();
                let entries = [(big, 54), (mid, 12), (small, 59), ((0x7f00_0000_0000, 21_045_760), 571)];
                for (range, copies) in entries {
                    for _ in 0..copies {
                        std::hint::black_box(*walked.entry(range).or_insert_with(|| sig(range)));
                    }
                }
            });
        }
    }

    #[test]
    fn pool_ranges_and_any_mapped_handle_coalescing_and_gaps() {
        let t = PoolTable::default();
        let p1 = PoolInfo { id: 1, base: 0x1000_0000, len: 4 * PAGE, memory_entry: None };
        let p2 = PoolInfo { id: 2, base: 0x2000_0000, len: 4 * PAGE, memory_entry: None };
        t.pool_created(&p1);
        t.pool_created(&p2);
        // Two contiguous mappings in p1 at [0x10_0000, 0x12_0000), a 1-page gap, then p2.
        t.mapped(0x10_0000, PAGE, &p1, 0);
        t.mapped(0x10_0000 + PAGE, PAGE, &p1, PAGE);
        t.mapped(0x10_0000 + 3 * PAGE, PAGE, &p2, 2 * PAGE);

        assert_eq!(t.pool_ranges(0x10_0000, 0), vec![]);
        assert!(!t.any_mapped(0x10_0000, 0));
        assert!(!t.any_mapped((0x10_0000 + 2 * PAGE) as u64, PAGE as u64));
        assert!(t.any_mapped((0x10_0000 + 2 * PAGE) as u64, (PAGE + 1) as u64));

        assert_eq!(
            t.pool_ranges((0x10_0000 + 0x1000) as u64, (4 * PAGE - 0x1000) as u64),
            vec![
                (1, 0x1000, (2 * PAGE - 0x1000) as u64),
                (2, (2 * PAGE) as u64, PAGE as u64),
            ]
        );
    }
}

/// [`PoolTable::read_plain`]: what it serves from the pool's own mapping, and what it leaves to the
/// kernel read (FoxHound's lesson: no kernel call on the hot path where our own table already
/// knows the answer).
#[cfg(test)]
mod plain_read_tests {
    use super::*;

    /// A table with one pool over `pool_bytes`, whose first `len` bytes the title sees at
    /// `title_bytes` (a different buffer, so a read shows which one it came from).
    fn table_over(pool_bytes: &[u8], title_bytes: &[u8], len: usize) -> (PoolTable, PoolInfo) {
        let t = PoolTable::default();
        let pool = PoolInfo { id: 7, base: pool_bytes.as_ptr() as usize, len: pool_bytes.len(), memory_entry: None };
        t.pool_created(&pool);
        t.mapped(title_bytes.as_ptr() as usize, len, &pool, 0);
        (t, pool)
    }

    #[test]
    fn a_mapped_range_reads_the_pool_s_own_bytes() {
        let pool_bytes: Vec<u8> = (0..8192u32).map(|i| (i * 7 + 3) as u8).collect();
        let title_bytes = vec![0xAAu8; 8192];
        let (t, _) = table_over(&pool_bytes, &title_bytes, 8192);
        let at = title_bytes.as_ptr() as usize;
        // Lengths with and without a tail after the 8-byte words, at an odd offset.
        for (off, len) in [(0usize, 256usize), (5, 100), (4093, 13), (1, 8191)] {
            let mut out = vec![0u8; len];
            assert!(t.read_plain(at + off, &mut out), "offset {off}, length {len}");
            assert_eq!(out, pool_bytes[off..off + len], "offset {off}, length {len}");
        }
    }

    #[test]
    fn what_one_pool_cannot_show_in_one_run_is_left_to_the_kernel_read() {
        let pool_bytes = vec![1u8; 0x4000];
        let title_bytes = vec![2u8; 0x4000];
        let (t, pool) = table_over(&pool_bytes, &title_bytes, 0x1000);
        let at = title_bytes.as_ptr() as usize;
        let mut out = [9u8; 64];
        // Past the mapped prefix.
        assert!(!t.read_plain(at + 0x1000, &mut out));
        // Over the end of the mapping.
        assert!(!t.read_plain(at + 0x1000 - 32, &mut out));
        assert_eq!(out, [9u8; 64], "a refused read leaves `out` alone");
        // The next mapping continues the pool: one run again.
        t.mapped(at + 0x1000, 0x1000, &pool, 0x1000);
        assert!(t.read_plain(at + 0x1000 - 32, &mut out));
        // A mapping that does not continue the pool's run: two runs, refused.
        t.mapped(at + 0x2000, 0x1000, &pool, 0x3000);
        assert!(!t.read_plain(at + 0x2000 - 32, &mut out));
        // Empty and over-long reads.
        assert!(!t.read_plain(at, &mut []));
        let mut long = vec![0u8; PLAIN_READ_MAX + 1];
        assert!(!t.read_plain(at, &mut long));
    }

    /// A whole read over scattered pages of two pools, with a gap, copies each page from where its
    /// pool holds it and zeros the gap, as a kernel read over the title's views would show it.
    #[test]
    fn a_mapped_plain_read_follows_scattered_pages_and_zeros_gaps() {
        let a_bytes: Vec<u8> = (0..0x4000u32).map(|i| (i % 251) as u8).collect();
        let b_bytes: Vec<u8> = (0..0x2000u32).map(|i| (i % 13 + 100) as u8).collect();
        let title = vec![0xEEu8; 0x5000];
        let at = title.as_ptr() as usize;
        let t = PoolTable::default();
        let a = PoolInfo { id: 1, base: a_bytes.as_ptr() as usize, len: a_bytes.len(), memory_entry: None };
        let b = PoolInfo { id: 2, base: b_bytes.as_ptr() as usize, len: b_bytes.len(), memory_entry: None };
        t.pool_created(&a);
        t.pool_created(&b);
        // Title pages: a's 3rd page, a's 1st, b's 2nd, nothing, a's 4th.
        t.mapped(at, 0x1000, &a, 0x2000);
        t.mapped(at + 0x1000, 0x1000, &a, 0);
        t.mapped(at + 0x2000, 0x1000, &b, 0x1000);
        t.mapped(at + 0x4000, 0x1000, &a, 0x3000);
        let mut expected = Vec::new();
        expected.extend_from_slice(&a_bytes[0x2000..0x3000]);
        expected.extend_from_slice(&a_bytes[0..0x1000]);
        expected.extend_from_slice(&b_bytes[0x1000..0x2000]);
        expected.extend_from_slice(&[0u8; 0x1000]);
        expected.extend_from_slice(&a_bytes[0x3000..0x4000]);
        let mut out = vec![0x55u8; 0x5000];
        assert_eq!(t.read_mapped_plain(at, &mut out), Some(false), "a gap: not whole");
        assert_eq!(out, expected);
        // Inside the mapped pages only, from odd offsets: whole.
        let mut out = vec![0u8; 0x2000 - 7];
        assert_eq!(t.read_mapped_plain(at + 5, &mut out), Some(true));
        assert_eq!(out, expected[5..0x2000 - 2]);
        // Nothing mapped there, and an empty read.
        assert_eq!(t.read_mapped_plain(at + 0x3000, &mut [0u8; 64]), None);
        assert_eq!(t.read_mapped_plain(at, &mut []), Some(true));
    }

    /// A plain read inside a mapping this thread read through before comes from its cached window
    /// (no lock); a remap, a release or another table is never read through an old window.
    #[test]
    fn plain_reads_reuse_a_window_only_while_the_table_is_unchanged() {
        use std::sync::atomic::Ordering::Relaxed;
        let pool_bytes: Vec<u8> = (0..0x4000u32).map(|i| (i % 239) as u8).collect();
        let title = vec![0u8; 0x2000];
        let at = title.as_ptr() as usize;
        let t = PoolTable::default();
        let own = PoolInfo { id: 1, base: pool_bytes.as_ptr() as usize, len: pool_bytes.len(), memory_entry: None };
        t.pool_created(&own);
        t.mapped(at, 0x2000, &own, 0);
        let mut out = [0u8; 16];
        assert!(t.read_plain(at + 0x100, &mut out));
        assert_eq!(out[..], pool_bytes[0x100..0x110]);
        let hits = PLAIN_WINDOW_HITS.load(Relaxed);
        assert!(t.read_plain(at + 0x1F00, &mut out), "inside the same mapping");
        assert_eq!(out[..], pool_bytes[0x1F00..0x1F10]);
        assert_eq!(PLAIN_WINDOW_HITS.load(Relaxed), hits + 1, "read through the cached window");
        // The same pages remapped to another part of the pool: the old window is not used.
        t.mapped(at, 0x2000, &own, 0x2000);
        assert!(t.read_plain(at + 0x100, &mut out));
        assert_eq!(out[..], pool_bytes[0x2100..0x2110], "the new mapping's bytes");
        assert_eq!(PLAIN_WINDOW_HITS.load(Relaxed), hits + 1);
        // Another table with the same layout never reads through this table's windows.
        let other_bytes = vec![0x5Au8; 0x4000];
        let other = PoolTable::default();
        let pool2 = PoolInfo { id: 1, base: other_bytes.as_ptr() as usize, len: other_bytes.len(), memory_entry: None };
        other.pool_created(&pool2);
        other.mapped(at, 0x2000, &pool2, 0x2000);
        assert!(other.read_plain(at + 0x100, &mut out));
        assert_eq!(out, [0x5A; 16], "its own pool's bytes");
        // Released: nothing to read, cached window or not.
        t.pool_released(&own);
        assert!(!t.read_plain(at + 0x100, &mut out), "released");
        drop(title);
    }

    /// A window is the one mapping over an address, as the parallel bake scan's workers read it
    /// without the table's lock: its bytes are the pool's; a pool with no mapping of its own and an
    /// address nothing maps have none; and a release waits while a worker holds the pools.
    #[test]
    fn a_linear_window_shows_one_mapping_and_holding_the_pools_holds_a_release_back() {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        let pool_bytes: Vec<u8> = (0..0x3000u32).map(|i| (i % 241) as u8).collect();
        let title = vec![0u8; 0x4000];
        let at = title.as_ptr() as usize;
        let t = std::sync::Arc::new(PoolTable::default());
        let own = PoolInfo { id: 1, base: pool_bytes.as_ptr() as usize, len: pool_bytes.len(), memory_entry: None };
        let none = PoolInfo { id: 2, base: 0, len: 0x1000, memory_entry: None };
        t.pool_created(&own);
        t.pool_created(&none);
        t.mapped(at, 0x2000, &own, 0x1000);
        t.mapped(at + 0x2000, 0x1000, &none, 0);
        let (start, end, host) = t.linear_window(at as u64 + 0x10).unwrap();
        assert_eq!((start, end), (at, at + 0x2000), "the whole mapping");
        assert_eq!(host, own.base + 0x1000);
        let mut plain = [0u8; 64];
        assert!(t.read_plain(at + 0x10, &mut plain));
        assert_eq!(pool_bytes[0x1010..0x1050], plain, "the window's bytes are what a read under the lock gives");
        assert_eq!(t.linear_window(at as u64 + 0x2010), None, "a pool with no mapping of its own");
        assert_eq!(t.linear_window(at as u64 + 0x3010), None, "nothing mapped");
        let released = std::sync::Arc::new(AtomicBool::new(false));
        let held = t.hold_pools();
        let releaser = {
            let (t, released, own) = (t.clone(), released.clone(), own.clone());
            std::thread::spawn(move || {
                t.pool_released(&own);
                released.store(true, SeqCst);
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!released.load(SeqCst), "the release waits for the holder");
        drop(held);
        releaser.join().unwrap();
        assert!(released.load(SeqCst));
        assert_eq!(t.linear_window(at as u64 + 0x10), None, "released");
        drop(title);
    }

    /// A pool without a mapping of its own, or a released one, is left to the kernel's read.
    #[test]
    fn a_mapped_plain_read_leaves_pools_it_cannot_copy_from() {
        let pool_bytes = vec![3u8; 0x2000];
        let title = vec![4u8; 0x2000];
        let at = title.as_ptr() as usize;
        let t = PoolTable::default();
        let own = PoolInfo { id: 1, base: pool_bytes.as_ptr() as usize, len: pool_bytes.len(), memory_entry: None };
        let none = PoolInfo { id: 2, base: 0, len: 0x1000, memory_entry: None };
        t.pool_created(&own);
        t.pool_created(&none);
        t.mapped(at, 0x1000, &own, 0);
        t.mapped(at + 0x1000, 0x1000, &none, 0);
        assert_eq!(t.read_mapped_plain(at, &mut [0u8; 0x2000]), None, "a pool with no mapping of its own");
        let mut out = [0u8; 16];
        assert_eq!(t.read_mapped_plain(at, &mut out), Some(true));
        assert_eq!(out, [3u8; 16]);
        t.pool_released(&own);
        assert_eq!(t.read_mapped_plain(at, &mut out), None, "released");
    }

    #[test]
    fn a_released_pool_is_not_read() {
        let pool_bytes = vec![3u8; 0x1000];
        let title_bytes = vec![4u8; 0x1000];
        let (t, pool) = table_over(&pool_bytes, &title_bytes, 0x1000);
        let at = title_bytes.as_ptr() as usize;
        let mut out = [0u8; 16];
        assert!(t.read_plain(at, &mut out));
        t.unmapped(at, 0x1000);
        assert!(!t.read_plain(at, &mut out), "unmapped");
        t.mapped(at, 0x1000, &pool, 0);
        t.pool_released(&pool);
        assert!(!t.read_plain(at, &mut out), "released");
    }

    #[test]
    fn a_pool_without_its_own_mapping_is_not_read() {
        let title_bytes = vec![5u8; 0x1000];
        let t = PoolTable::default();
        let pool = PoolInfo { id: 9, base: 0, len: 0x1000, memory_entry: None };
        t.pool_created(&pool);
        t.mapped(title_bytes.as_ptr() as usize, 0x1000, &pool, 0);
        let mut out = [0u8; 16];
        assert!(!t.read_plain(title_bytes.as_ptr() as usize, &mut out));
    }

    /// Title threads map and unmap while the host reads: a read sees the bytes before or after
    /// a change, never a fault, and the table stays consistent.
    #[test]
    fn reads_race_mapping_changes_safely() {
        let pool_bytes = vec![6u8; 0x10000];
        let title_bytes = vec![0u8; 0x10000];
        let (t, pool) = table_over(&pool_bytes, &title_bytes, 0x10000);
        let at = title_bytes.as_ptr() as usize;
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..2000usize {
                    let page = (i % 16) * 0x1000;
                    t.unmapped(at + page, 0x1000);
                    t.mapped(at + page, 0x1000, &pool, page);
                }
            });
            let mut out = [0u8; 256];
            for i in 0..20_000usize {
                let off = (i * 4096 + 64) % (0x10000 - 256);
                if t.read_plain(at + off, &mut out) {
                    assert!(out.iter().all(|&b| b == 6));
                }
            }
        });
    }
}

/// A cost measure, run by hand (`cargo test --release -p baremetal-gpu --lib
/// plain_read_cost -- --ignored --nocapture`, with `--target x86_64-apple-darwin` for the Rosetta
/// figure the game runs at): 256-byte reads spread over 64 MiB of a pool, through
/// [`PoolTable::read_plain`] (table walk + copy) and through the kernel read `safe_read` makes
/// without `BAREMETAL_PLAIN_READS`.
#[cfg(all(test, target_os = "macos"))]
mod plain_read_cost {
    use super::*;

    #[test]
    #[ignore = "a timing, run by hand"]
    fn plain_read_cost() {
        const LEN: usize = 64 << 20;
        const PAGE: usize = 1 << 16;
        let pool_bytes = vec![1u8; LEN];
        let title_bytes = vec![0u8; LEN];
        let t = PoolTable::default();
        let pool = PoolInfo { id: 1, base: pool_bytes.as_ptr() as usize, len: LEN, memory_entry: None };
        t.pool_created(&pool);
        // One mapping a 64 KiB page, as the title maps them, in reverse pool order.
        for p in 0..LEN / PAGE {
            t.mapped(title_bytes.as_ptr() as usize + p * PAGE, PAGE, &pool, LEN - (p + 1) * PAGE);
        }
        let at = title_bytes.as_ptr() as usize;
        let n = 200_000usize;
        let mut out = [0u8; 256];
        let offset = |i: usize| (i * 4096 * 7) % LEN + 64;
        let started = std::time::Instant::now();
        for i in 0..n {
            assert!(t.read_plain(at + offset(i), &mut out));
        }
        let plain = started.elapsed();
        let started = std::time::Instant::now();
        for i in 0..n {
            assert!(super::super::kernel_read((at + offset(i)) as *const u8, &mut out));
        }
        let kernel = started.elapsed();
        println!(
            "256-byte reads: plain {:.3} us each, kernel {:.3} us each ({} mappings)",
            plain.as_secs_f64() * 1e6 / n as f64,
            kernel.as_secs_f64() * 1e6 / n as f64,
            LEN / PAGE,
        );
    }
}
