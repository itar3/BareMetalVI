//! The pool-offset contract: title memory at addresses a shader computes, on the native host.
//!
//! A translated shader reads a pointer it computed (`global_load`, `s_load` from a loaded address,
//! stores, atomics, BVH nodes) by looking its 40-bit title address up in a page table, the root SRV
//! `t0` in `baremetal_shader::emit::MEMORY_SPACE` (translator notes, "Title memory"): per 64 KiB title
//! page a resource-heap index of a raw buffer view and the low dword of the title address that view
//! starts at, so that the byte offset in the view is `address low dword - start`. DXIL has no way to
//! dereference a 64-bit address, and the converter's raw buffers are views `{GPU address, size}`
//! read from the descriptor heap, so this is also what Metal can express; the translator stays as
//! it is, and the host fills the table differently:
//!
//! * D3D12: views of host *copies* of title memory, refreshed per submission and copied back.
//! * Here: views of the pools themselves. A mapping `(title address, length, pool, offset)` of the
//!   pool table gives each of its 64 KiB pages `(pair of views of the pool buffer, start)`. There
//!   is one SRV/UAV pair of descriptors (two identical entries) per `(pool, 2 GiB chunk)`, a
//!   [`CHUNK`] plus a page long, because a view's size is 32 bits. The pairs live at fixed
//!   resource-heap indices just past the title's own entries of the heap the shader runs with
//!   (a heap is [`RESERVED`] entries longer than the title made it, and has a table of its own,
//!   whose view indices say where). Pair 0 is the null view (size 0, bounds-checked by the
//!   converter): what a page no pool shows reads as, with its writes dropped.
//! * `Options::zero_copy_memory`: the shader marks no pages and binds no bitmap, so the table is
//!   all the host binds besides the heap.
//!
//! The table is rebuilt (into a new buffer: the GPU may still read the old one) when the pool table
//! changed since it was made. shortcut: whole, not incrementally; at 64 KiB a page and 8 bytes an
//! entry, 16 GiB of mappings is 2 MiB of words. A 64 KiB title page that is not wholly inside one
//! mapping of one pool (mappings of 16 KiB granularity, or a pool boundary) is a null page.

use std::rc::Rc;
use baremetal_backend::backend::ComputeBackend;

/// Bytes of a title page of the table (the console's allocation granularity).
pub const PAGE: u64 = 1 << 16;
/// How much of a pool one view pair covers before the next one starts: `size` is 32 bits.
pub const CHUNK: u64 = 1 << 31;
/// Pairs of views the host writes into every resource heap (pair 0 is the null view). 256 ran
/// out about 45 s into the world with `BAREMETAL_POOL_WINDOWS` (32 MiB windows: ~250 for the
/// title's big pool alone, plus every other pool): from then on the pages of further pools read
/// as zero and dropped their writes, so models drew nothing, textures and lights came out black
/// and GPU results the title reads back (streaming feedback) were lost, differently each run. A
/// pair costs two heap entries in every resource heap (each is `HEAP_VIEWS` long anyway); the
/// translator clamps heap indices at `NULL_BUFFER_VIEW` (2^21 - 2), far above the title's heaps
/// plus 2 x 16384. 16384 leaves room for 1 MiB windows (`BAREMETAL_POOL_WINDOW_MIB=1`: about
/// 7,800 over a Series S title's pools).
pub const PAIRS: usize = 16384;

/// Pairs a heap may use: [`PAIRS`], or fewer with `BAREMETAL_VIEW_PAIRS=<n>` (for A/B runs against the
/// old 256; at least 2).
fn pair_limit() -> usize {
    #[cfg(test)]
    return PAIRS;
    #[cfg(not(test))]
    {
        static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        *N.get_or_init(|| {
            std::env::var("BAREMETAL_VIEW_PAIRS").ok().and_then(|v| v.trim().parse::<usize>().ok()).map_or(PAIRS, |n| n.clamp(2, PAIRS))
        })
    }
}
/// Entries the host adds to every resource heap, for the view pairs.
pub const RESERVED: usize = 2 * PAIRS;

/// Whether a resource heap of `count` entries has its pairs below the translator's clamp of heap
/// indices (and its own null view).
pub fn fits(count: usize) -> bool {
    count + RESERVED < baremetal_shader::emit::NULL_BUFFER_VIEW as usize
}

/// Level 1 of the table: 4096 dwords (address bits 28-39), a level-2 block number.
const LEVEL_1: usize = 4096;
/// A level-2 block: 4096 entries of two dwords (address bits 16-27).
const BLOCK: usize = 4096 * 2;

/// What a view pair shows: `[chunk * unit, ..)` of pool `pool` (whose mapping is at `base`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PairKey {
    pub pool: usize,
    pub base: usize,
    /// The pool's length.
    pub len: u64,
    pub chunk: u64,
    /// What the pool is cut by: [`CHUNK`], or a window (`BAREMETAL_POOL_WINDOWS`, `super::windows`),
    /// whose pair shows the window and the next one (the window's buffer).
    pub unit: u64,
}

/// [`PairKey::chunk`] of a pool's trap pair (`BAREMETAL_POOL_WINDOWS_TEXTURES_OUT`): the pages of
/// windows left out of the table show it, a zeroed page of the host's own, so the GPU reads zeros
/// there and its writes land where the host can see them.
pub const TRAP: u64 = u64::MAX;

impl PairKey {
    /// The trap pair of pool `pool` (its own mapping at `base`, `len` bytes).
    pub fn trap(pool: usize, base: usize, len: u64) -> PairKey {
        PairKey { pool, base, len, chunk: TRAP, unit: PAGE }
    }

    pub fn is_trap(&self) -> bool {
        self.chunk == TRAP
    }
}

/// A mapping of the pool table, as the table builder reads it.
#[derive(Clone, Copy, Debug)]
pub struct Mapping {
    pub at: u64,
    pub len: u64,
    pub pool: usize,
    pub base: usize,
    pub pool_len: u64,
    pub offset: u64,
}

/// The view pairs made so far: pair `n` (n >= 1) is `keys[n - 1]`, `None` once its pool was
/// released (the slot is free for the next pool). `epoch` changes whenever a slot that existed
/// changes (released or reused), so a heap whose pairs were written in another epoch writes them
/// all again; otherwise it only needs the ones after those it has.
#[derive(Default, Debug)]
pub struct Pairs {
    pub keys: Vec<Option<PairKey>>,
    pub epoch: u64,
    /// Where each live key is in `keys` (a lookup per mapping of every table rebuild: up to
    /// [`PAIRS`] keys, too many to search).
    index: std::collections::HashMap<PairKey, usize>,
    /// The released slots of `keys`, given again lowest first.
    free: std::collections::BTreeSet<usize>,
}

#[cfg(test)]
thread_local! {
    /// Searches of the pair list ([`Pairs::pair`]) this thread made.
    static SEARCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Pairs {
    fn pair(&mut self, key: PairKey) -> Option<u32> {
        #[cfg(test)]
        SEARCHES.with(|n| n.set(n.get() + 1));
        let n = match self.index.get(&key) {
            Some(&n) => n,
            None => match self.free.pop_first() {
                Some(n) => {
                    self.keys[n] = Some(key);
                    self.index.insert(key, n);
                    self.epoch += 1;
                    n
                }
                None if self.keys.len() + 1 < pair_limit() => {
                    self.keys.push(Some(key));
                    let n = self.keys.len();
                    if n.is_power_of_two() && n >= 256 {
                        tracing::info!(pairs = n, limit = pair_limit() - 1, "title memory view pairs in use");
                    }
                    self.index.insert(key, n - 1);
                    n - 1
                }
                None => {
                    static FULL: std::sync::Once = std::sync::Once::new();
                    FULL.call_once(|| {
                        tracing::warn!(pairs = pair_limit() - 1, "every title memory view pair is taken: pages of further pools read as zero and drop their writes (first time)");
                    });
                    return None;
                }
            },
        };
        Some(n as u32 + 1)
    }

    /// Pool `pool` was released: its pairs are free for other pools.
    /// Returns the 1-based pair indices that were cleared.
    pub fn release(&mut self, pool: usize) -> Vec<u32> {
        let mut freed = Vec::new();
        for (idx, k) in self.keys.iter_mut().enumerate() {
            if let Some(key) = *k
                && key.pool == pool
            {
                *k = None;
                self.index.remove(&key);
                self.free.insert(idx);
                self.epoch += 1;
                freed.push(idx as u32 + 1);
            }
        }
        freed
    }

    /// Window `chunk` (of `unit` bytes) of pool `pool` left the table: its pair is free.
    /// Returns the 1-based pair indices that were cleared.
    pub fn release_window(&mut self, pool: usize, chunk: u64, unit: u64) -> Vec<u32> {
        let mut freed = Vec::new();
        for (idx, k) in self.keys.iter_mut().enumerate() {
            if let Some(key) = *k
                && key.pool == pool
                && key.chunk == chunk
                && key.unit == unit
            {
                *k = None;
                self.index.remove(&key);
                self.free.insert(idx);
                self.epoch += 1;
                freed.push(idx as u32 + 1);
            }
        }
        freed
    }

    /// The bytes of the pool a pair shows: from `chunk * unit`, a chunk and a page long (a window:
    /// the window), as far as the pool goes. A trap pair shows its trap page.
    pub fn span(key: &PairKey) -> (u64, u32) {
        if key.is_trap() {
            return (0, PAGE as u32);
        }
        let from = key.chunk * key.unit;
        let reach = if key.unit == CHUNK { CHUNK + PAGE } else { key.unit };
        (from, (key.len - from).min(reach) as u32)
    }
}

/// Heap index of the SRV of pair `n` in a heap whose pairs start at `first` (its title entries).
pub fn pair_index(first: u32, n: u32) -> u32 {
    first + 2 * n
}

/// The page table, in dwords: level 1, then the null block 0, then the blocks the mappings reach.
pub fn build(maps: &[Mapping], pairs: &mut Pairs, first: u32) -> Vec<u32> {
    build_in(maps, pairs, first, CHUNK, &|_, _| true)
}

/// [`build`] with pools cut by `unit`; a page whose cut `live(pool, chunk)` says is not in use stays
/// the null page (`BAREMETAL_POOL_WINDOWS`: its window has no buffer, and the title never wrote it).
pub fn build_in(maps: &[Mapping], pairs: &mut Pairs, first: u32, unit: u64, live: &dyn Fn(usize, u64) -> bool) -> Vec<u32> {
    build_traps_in(maps, pairs, first, unit, live, &|_, _| false)
}

/// [`build_in`] where a cut `live` leaves out but `trap(pool, chunk)` names shows the pool's trap
/// page ([`PairKey::trap`]) instead of the null page.
pub fn build_traps_in(
    maps: &[Mapping],
    pairs: &mut Pairs,
    first: u32,
    unit: u64,
    live: &dyn Fn(usize, u64) -> bool,
    trap: &dyn Fn(usize, u64) -> bool,
) -> Vec<u32> {
    let null = pair_index(first, 0);
    let mut words = vec![0u32; LEVEL_1];
    for _ in 0..BLOCK / 2 {
        words.extend([null, 0]);
    }
    // The pages of a mapping share their pair a chunk (2 GiB) at a time: the last key's pair is
    // kept instead of searching the list again for every 64 KiB page (a rebuild walks every mapped
    // page; ~3.7 ms a world frame before). `Pairs::pair` changes nothing for a key it has.
    let mut last: Option<(PairKey, Option<u32>)> = None;
    for m in maps {
        let from = m.at.next_multiple_of(PAGE);
        let end = (m.at + m.len) & !(PAGE - 1);
        for page in (from..end).step_by(PAGE as usize) {
            // Addresses of 40 bits only; the translator sends the rest to block 0.
            if page >> 40 != 0 {
                break;
            }
            let pool_at = m.offset + (page - m.at);
            if pool_at + PAGE > m.pool_len {
                continue;
            }
            let key = PairKey {
                pool: m.pool,
                base: m.base,
                len: m.pool_len,
                chunk: pool_at / unit,
                unit,
            };
            let (key, in_view) = if live(key.pool, key.chunk) {
                (key, pool_at - key.chunk * unit)
            } else if trap(key.pool, key.chunk) {
                (PairKey::trap(m.pool, m.base, m.pool_len), 0)
            } else {
                continue;
            };
            let pair = match last {
                Some((k, pair)) if k == key => pair,
                _ => {
                    let pair = pairs.pair(key);
                    last = Some((key, pair));
                    pair
                }
            };
            let Some(pair) = pair else { continue };
            let l1 = (page >> 28) as usize;
            if words[l1] == 0 {
                words[l1] = (words.len() - LEVEL_1) as u32 / BLOCK as u32;
                words.extend((0..BLOCK / 2).flat_map(|_| [null, 0]));
            }
            let at = LEVEL_1 + words[l1] as usize * BLOCK + 2 * ((page >> 16) as usize & 0xFFF);
            words[at] = pair_index(first, pair);
            words[at + 1] = (page as u32).wrapping_sub(in_view as u32);
        }
    }
    words
}

/// [`build_in`] for only what changed: `words` (a table [`build_in`] or this made) is brought up to
/// date for the title ranges `changed` (sorted, merged) given `maps`, the mappings that overlap
/// them. Every page a range touches goes back to the null page, then the mappings' whole pages
/// inside it are written again; pages outside the ranges keep their words (their mappings and
/// pairs did not change: a released pool's mappings are changes too). New level-1 blocks go at the
/// end, so the words can differ from a full build's while every page reads the same
/// ([`page_entry`]). Whether any word changed.
pub fn update_in(
    words: &mut Vec<u32>,
    changed: &[(u64, u64)],
    maps: &[Mapping],
    pairs: &mut Pairs,
    first: u32,
    unit: u64,
    live: &dyn Fn(usize, u64) -> bool,
) -> bool {
    update_traps_in(words, changed, maps, pairs, first, unit, live, &|_, _| false)
}

/// [`update_in`] with trap pages, as [`build_traps_in`].
#[allow(clippy::too_many_arguments)]
pub fn update_traps_in(
    words: &mut Vec<u32>,
    changed: &[(u64, u64)],
    maps: &[Mapping],
    pairs: &mut Pairs,
    first: u32,
    unit: u64,
    live: &dyn Fn(usize, u64) -> bool,
    trap: &dyn Fn(usize, u64) -> bool,
) -> bool {
    let null = pair_index(first, 0);
    // A new block is a change; otherwise the words of the pages reset are compared at the end.
    let mut differs = false;
    let mut touched: Vec<(usize, u32, u32)> = Vec::new();
    // Reset: the pages each range touches, where a block holds them.
    for &(lo, hi) in changed {
        let mut page = lo & !(PAGE - 1);
        while page < hi && page >> 40 == 0 {
            let l1 = (page >> 28) as usize;
            if words[l1] == 0 {
                // A block not made: none of its pages is mapped; skip to the next block.
                page = ((page >> 28) + 1) << 28;
                continue;
            }
            let at = LEVEL_1 + words[l1] as usize * BLOCK + 2 * ((page >> 16) as usize & 0xFFF);
            touched.push((at, words[at], words[at + 1]));
            words[at] = null;
            words[at + 1] = 0;
            page += PAGE;
        }
    }
    let mut last: Option<(PairKey, Option<u32>)> = None;
    for m in maps {
        let from = m.at.next_multiple_of(PAGE);
        let end = (m.at + m.len) & !(PAGE - 1);
        // The ranges this mapping's whole pages meet; each widened to the pages it touches.
        let first_range = changed.partition_point(|&(_, hi)| hi <= from);
        for &(lo, hi) in &changed[first_range..] {
            let (lo, hi) = (lo & !(PAGE - 1), hi.next_multiple_of(PAGE));
            if lo >= end {
                break;
            }
            let (a, b) = (from.max(lo), end.min(hi));
            for page in (a..b).step_by(PAGE as usize) {
                if page >> 40 != 0 {
                    break;
                }
                let pool_at = m.offset + (page - m.at);
                if pool_at + PAGE > m.pool_len {
                    continue;
                }
                let key = PairKey { pool: m.pool, base: m.base, len: m.pool_len, chunk: pool_at / unit, unit };
                let (key, in_view) = if live(key.pool, key.chunk) {
                    (key, pool_at - key.chunk * unit)
                } else if trap(key.pool, key.chunk) {
                    (PairKey::trap(m.pool, m.base, m.pool_len), 0)
                } else {
                    continue;
                };
                let pair = match last {
                    Some((k, pair)) if k == key => pair,
                    _ => {
                        let pair = pairs.pair(key);
                        last = Some((key, pair));
                        pair
                    }
                };
                let Some(pair) = pair else { continue };
                let l1 = (page >> 28) as usize;
                if words[l1] == 0 {
                    words[l1] = (words.len() - LEVEL_1) as u32 / BLOCK as u32;
                    words.extend((0..BLOCK / 2).flat_map(|_| [null, 0]));
                    differs = true;
                }
                let at = LEVEL_1 + words[l1] as usize * BLOCK + 2 * ((page >> 16) as usize & 0xFFF);
                words[at] = pair_index(first, pair);
                words[at + 1] = (page as u32).wrapping_sub(in_view as u32);
            }
        }
    }
    differs || touched.iter().any(|&(at, a, b)| words[at] != a || words[at + 1] != b)
}

/// What a table's words say for title page `page`: the view pair's SRV index and the page's start
/// in the view (the null page when no block holds it).
pub fn page_entry(words: &[u32], first: u32, page: u64) -> (u32, u32) {
    let l1 = (page >> 28) as usize;
    if page >> 40 != 0 || words[l1] == 0 {
        return (pair_index(first, 0), 0);
    }
    let at = LEVEL_1 + words[l1] as usize * BLOCK + 2 * ((page >> 16) as usize & 0xFFF);
    (words[at], words[at + 1])
}

/// A root SRV or UAV address as the translator's root views want it (`emit`, "Root SRVs and root
/// UAVs"): the heap index of the view pair's SRV (the UAV is the next entry) and the byte offset of
/// the address in the view. The first containing mapping wins. An unmapped address gets the null
/// view at offset 0.
pub fn root_view(maps: &[Mapping], pairs: &mut Pairs, first: u32, address: u64) -> (u32, u32) {
    let mapping = maps.iter().find(|m| address >= m.at && address - m.at < m.len);
    mapped_root_view(mapping, pairs, first, address)
}

/// Root view in a pool-table snapshot: starts are strictly increasing and no range extends
/// past the next start, so only the last mapping starting at or before the address can contain it.
#[cfg(test)]
fn sorted_root_view(maps: &[Mapping], pairs: &mut Pairs, first: u32, address: u64) -> (u32, u32) {
    let end = maps.partition_point(|m| m.at <= address);
    let mapping = maps[..end].last().filter(|m| address - m.at < m.len);
    mapped_root_view(mapping, pairs, first, address)
}

pub(super) fn mapped_root_view(mapping: Option<&Mapping>, pairs: &mut Pairs, first: u32, address: u64) -> (u32, u32) {
    mapped_root_view_in(mapping, pairs, first, address, CHUNK)
}

/// [`mapped_root_view`] with pools cut by `unit` (the caller has made the cut live).
pub(super) fn mapped_root_view_in(mapping: Option<&Mapping>, pairs: &mut Pairs, first: u32, address: u64, unit: u64) -> (u32, u32) {
    let null = (pair_index(first, 0), 0);
    let Some(m) = mapping else { return null };
    let pool_at = m.offset + (address - m.at);
    let key = PairKey {
        pool: m.pool,
        base: m.base,
        len: m.pool_len,
        chunk: pool_at / unit,
        unit,
    };
    match pairs.pair(key) {
        Some(pair) => (pair_index(first, pair), (pool_at - key.chunk * unit) as u32),
        None => null,
    }
}

/// `BAREMETAL_TRACE_ROOT_SPAN`: how far from `address` the title's range stays linear in the pool the
/// mapping holding it shows (the next mappings start where the last ended, in the same pool, at the
/// pool offset that follows), up to `limit` bytes; the mapping holding `address`, and the one the
/// title has at the end of the run (`None`: nothing mapped there). `None` if nothing holds `address`.
/// `sorted`: indices of `maps` by address.
pub fn linear_run(
    maps: &[Mapping],
    sorted: &[usize],
    address: u64,
    limit: u64,
) -> Option<(u64, Mapping, Option<Mapping>)> {
    let m = *maps.iter().find(|m| address >= m.at && address - m.at < m.len)?;
    let (mut end, mut pool_end) = (m.at + m.len, m.offset + m.len);
    loop {
        let from = sorted.partition_point(|&i| maps[i].at < end);
        let mut at_end = sorted[from..].iter().map(|&i| maps[i]).take_while(|n| n.at == end);
        let first = at_end.clone().next();
        match at_end.find(|n| n.pool == m.pool && n.offset == pool_end) {
            Some(n) if end - address < limit => (end, pool_end) = (end + n.len, pool_end + n.len),
            _ => return Some((end - address, m, first)),
        }
    }
}

/// What the translated shader does with `words` for the address `va` (the lookup of
/// `emit::lower::memory_entry`): the heap index of the view and the offset in it, or `None` for the
/// null view.
pub fn lookup(words: &[u32], va: u64) -> Option<(u32, u32)> {
    let block = if va >> 40 == 0 {
        words[(va >> 28) as usize] as usize
    } else {
        0
    };
    let at = LEVEL_1 + block * BLOCK + 2 * ((va >> 16) as usize & 0xFFF);
    let (view, start) = (words[at], words[at + 1]);
    (view != words[LEVEL_1]).then(|| (view, (va as u32).wrapping_sub(start)))
}

/// A zeroed GPU buffer of the host's own: the table, the null view. The backend owns its memory,
/// so work submitted with it keeps it after the host replaced it (a table is replaced whenever a
/// mapping changed, and the GPU may run work submitted with the old one much later: a queue held
/// behind a wait).
pub struct Pages<B: ComputeBackend> {
    pub buf: Rc<B::Buffer>,
    ptr: *mut u8,
    len: usize,
    /// `HEAP_COPIES` ([`Self::count_writes`]): per 16 KiB page, the write count when it last
    /// changed (empty: not counted), and the count.
    page_writes: std::cell::RefCell<Vec<u64>>,
    writes: std::cell::Cell<u64>,
}

/// `HEAP_COPIES`: one queue's copy of a heap's side table (`which`: 0 the view strides, 1 the view
/// addresses), which that queue's work reads: the queue's key, the table it copies, the copy and the
/// write count it was brought up to ([`Pages::writes`]).
pub struct SideCopy<B: ComputeBackend> {
    pub queue: usize,
    pub which: usize,
    pub master: Rc<Pages<B>>,
    pub pages: Rc<Pages<B>>,
    pub synced: u64,
    /// `HEAP_LIVE_RANGE`: the byte ranges of the copy that are the table's own pages, never staged.
    pub live: Vec<(usize, usize)>,
}

impl<B: ComputeBackend> Pages<B> {
    pub fn new(backend: &B, bytes: usize) -> Result<Pages<B>, String> {
        let len = bytes.max(1).next_multiple_of(1 << 14);
        let (buf, ptr) = backend.host_buffer(len)?;
        Ok(Pages {
            buf: Rc::new(buf),
            ptr,
            len,
            page_writes: Default::default(),
            writes: Default::default(),
        })
    }

    /// A table of `len` bytes at `ptr`, which `buf` holds ([`ComputeBackend::shared_copy`]).
    pub fn from_wrapped(buf: B::Buffer, ptr: *mut u8, len: usize) -> Pages<B> {
        Pages { buf: Rc::new(buf), ptr, len, page_writes: Default::default(), writes: Default::default() }
    }

    pub fn ptr(&self) -> *mut u8 { self.ptr }

    /// The buffer's length in bytes.
    pub fn len(&self) -> usize { self.len }

    /// From now on, writes are counted per 16 KiB page ([`Self::written_since`]).
    pub fn count_writes(&self) {
        let mut w = self.page_writes.borrow_mut();
        if w.is_empty() {
            w.resize(self.len.div_ceil(1 << 14), 0);
        }
    }

    fn note_written(&self, from: usize, to: usize) {
        let mut w = self.page_writes.borrow_mut();
        if w.is_empty() || to <= from {
            return;
        }
        let n = self.writes.get() + 1;
        self.writes.set(n);
        let last = ((to - 1) >> 14).min(w.len() - 1);
        for p in (from >> 14)..=last {
            w[p] = n;
        }
    }

    /// The write count ([`Self::count_writes`]).
    pub fn writes(&self) -> u64 { self.writes.get() }

    /// The byte ranges written since write count `synced` (whole pages, adjacent ones merged).
    pub fn written_since(&self, synced: u64) -> Vec<(usize, usize)> {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for (p, &n) in self.page_writes.borrow().iter().enumerate() {
            if n <= synced {
                continue;
            }
            let at = p << 14;
            let end = (at + (1 << 14)).min(self.len);
            match runs.last_mut() {
                Some((a, l)) if *a + *l == at => *l = end - *a,
                _ => runs.push((at, end - at)),
            }
        }
        runs
    }

    /// Writes `words` from dword `at` on. The GPU may be reading the buffer: a reader sees the old
    /// Writes `words` from dword `at` on. The GPU may be reading the buffer: a reader sees each
    /// dword old or new (one aligned store a dword), not the words all old or all new.
    pub fn write_at(&self, at: usize, words: &[u32]) {
        assert!((at + words.len()) * 4 <= self.len);
        for (i, &w) in words.iter().enumerate() {
            // SAFETY: inside the buffer `buf` keeps, which is dword aligned.
            unsafe { self.ptr.cast::<u32>().add(at + i).write_volatile(w) };
        }
        self.note_written(at * 4, (at + words.len()) * 4);
    }

    /// Writes `words` from the start.
    pub fn write(&self, words: &[u32]) {
        assert!(words.len() * 4 <= self.len);
        // SAFETY: inside the buffer `buf` keeps; the GPU does not read a table before it is bound.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), self.ptr.cast(), words.len()) };
        self.note_written(0, words.len() * 4);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny pool table for [`update_in`]: mappings by start, cut like the host's, with the ranges
    /// each change touched.
    #[derive(Default)]
    struct Sim {
        maps: std::collections::BTreeMap<u64, (u64, usize, u64)>,
        pools: std::collections::HashMap<usize, u64>,
        changes: Vec<(u64, u64)>,
    }

    impl Sim {
        fn cut(&mut self, at: u64, len: u64) {
            let end = at + len;
            let hit: Vec<u64> = self.maps.iter().filter(|&(&a, m)| a < end && a + m.0 > at).map(|(&a, _)| a).collect();
            for a in hit {
                let (l, pool, off) = self.maps.remove(&a).unwrap();
                if a < at {
                    self.maps.insert(a, (at - a, pool, off));
                }
                if a + l > end {
                    self.maps.insert(end, (a + l - end, pool, off + (end - a)));
                }
            }
            self.changes.push((at, end));
        }
        fn map(&mut self, at: u64, len: u64, pool: usize, off: u64) {
            self.cut(at, len);
            self.maps.insert(at, (len, pool, off));
        }
        fn release(&mut self, pool: usize) {
            let gone: Vec<(u64, u64)> = self.maps.iter().filter(|(_, m)| m.1 == pool).map(|(&a, m)| (a, a + m.0)).collect();
            self.changes.extend(gone);
            self.maps.retain(|_, m| m.1 != pool);
        }
        fn mapping(&self, a: u64, m: &(u64, usize, u64)) -> Mapping {
            map(a, m.0, m.1, self.pools[&m.1], m.2)
        }
        fn all(&self) -> Vec<Mapping> {
            self.maps.iter().map(|(&a, m)| self.mapping(a, m)).collect()
        }
        /// The changes since the last call, merged, and the mappings over them.
        fn delta(&mut self) -> (Vec<(u64, u64)>, Vec<Mapping>) {
            let mut r = std::mem::take(&mut self.changes);
            r.sort_unstable();
            let mut merged: Vec<(u64, u64)> = Vec::new();
            for (a, b) in r {
                match merged.last_mut() {
                    Some(last) if a <= last.1 => last.1 = last.1.max(b),
                    _ => merged.push((a, b)),
                }
            }
            let maps = self
                .maps
                .iter()
                .filter(|&(&a, m)| merged.iter().any(|&(lo, hi)| a < hi && a + m.0 > lo))
                .map(|(&a, m)| self.mapping(a, m))
                .collect();
            (merged, maps)
        }
    }

    /// Random maps (4 KiB aligned too, so pages are partly covered), unmaps and pool releases: after
    /// each step, every page reads the same in a table brought up to date by [`update_in`] as in a
    /// whole [`build_in`] of the mappings (for the 2 GiB chunk and for a small window unit).
    #[test]
    fn an_incremental_table_reads_as_a_whole_build() {
        for unit in [CHUNK, 4 * PAGE] {
            let mut seed = 0x2545_f491_4f6c_dd1du64;
            let mut rnd = move |n: u64| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed % n
            };
            let base = 0x10_0000_0000u64;
            // Three 256 MiB blocks' worth of title addresses, so blocks are made as it goes.
            let space = 3 << 28;
            let mut sim = Sim::default();
            let mut pairs = Pairs::default();
            let first = 5000;
            let mut next_pool = 1;
            let mut live_pools: Vec<usize> = Vec::new();
            let mut words = build_in(&[], &mut pairs, first, unit, &|_, _| true);
            for step in 0..400 {
                match rnd(10) {
                    0..=5 => {
                        let pool = if live_pools.is_empty() || rnd(4) == 0 {
                            let p = next_pool;
                            next_pool += 1;
                            sim.pools.insert(p, 64 * PAGE);
                            live_pools.push(p);
                            p
                        } else {
                            live_pools[rnd(live_pools.len() as u64) as usize]
                        };
                        let grain = if rnd(3) == 0 { 0x1000 } else { PAGE };
                        let len = grain * (1 + rnd(24));
                        let off = grain * rnd((64 * PAGE - len) / grain + 1);
                        let at = base + grain * rnd((space - len) / grain);
                        sim.map(at, len, pool, off);
                    }
                    6..=8 => {
                        let len = 0x1000 * (1 + rnd(200));
                        let at = base + 0x1000 * rnd((space - len) / 0x1000);
                        sim.cut(at, len);
                    }
                    _ => {
                        if let Some(i) = (!live_pools.is_empty()).then(|| rnd(live_pools.len() as u64) as usize) {
                            let pool = live_pools.swap_remove(i);
                            sim.release(pool);
                            pairs.release(pool);
                        }
                    }
                }
                let (ranges, over) = sim.delta();
                update_in(&mut words, &ranges, &over, &mut pairs, first, unit, &|_, _| true);
                let whole = build_in(&sim.all(), &mut pairs, first, unit, &|_, _| true);
                for page in (base..base + space).step_by(PAGE as usize) {
                    assert_eq!(
                        page_entry(&words, first, page),
                        page_entry(&whole, first, page),
                        "unit {unit:#x} step {step} page {page:#x}"
                    );
                }
            }
        }
    }

    /// Nothing changed in the ranges given (a range unmapped and mapped again as it was): the words
    /// say so, and stay as they were.
    #[test]
    fn an_update_that_restores_the_same_mapping_changes_no_word() {
        let mut pairs = Pairs::default();
        let maps = [map(0x10_0000_0000, 8 * PAGE, 3, 8 * PAGE, 0)];
        let mut words = build(&maps, &mut pairs, 100);
        let before = words.clone();
        assert!(!update_in(&mut words, &[(0x10_0000_0000, 0x10_0000_0000 + 8 * PAGE)], &maps, &mut pairs, 100, CHUNK, &|_, _| true));
        assert_eq!(words, before);
        // Half of it gone: a change.
        let half = [map(0x10_0000_0000, 4 * PAGE, 3, 8 * PAGE, 0)];
        assert!(update_in(&mut words, &[(0x10_0000_0000, 0x10_0000_0000 + 8 * PAGE)], &half, &mut pairs, 100, CHUNK, &|_, _| true));
        assert_eq!(page_entry(&words, 100, 0x10_0000_0000 + 5 * PAGE), (pair_index(100, 0), 0));
    }

    #[test]
    fn a_root_view_is_a_pair_and_an_offset_in_it() {
        let maps = [
            map(0x10_0000_0000, 3 * CHUNK, 7, 3 * CHUNK, 0),
            map(0x20_0000_0000, PAGE, 8, PAGE, 0),
        ];
        let mut pairs = Pairs::default();
        let first = 1000;
        // The second chunk of pool 7, 0x123 bytes in.
        let a = 0x10_0000_0000 + CHUNK + 0x123;
        assert_eq!(root_view(&maps, &mut pairs, first, a), (pair_index(first, 1), 0x123));
        // The same pool and chunk is the same pair; another pool is the next.
        assert_eq!(root_view(&maps, &mut pairs, first, a + 8), (pair_index(first, 1), 0x12b));
        assert_eq!(root_view(&maps, &mut pairs, first, 0x20_0000_0010).0, pair_index(first, 2));
        // Nothing mapped: the null view.
        assert_eq!(root_view(&maps, &mut pairs, first, 0x30_0000_0000), (pair_index(first, 0), 0));
    }

    #[test]
    fn sorted_root_views_match_linear_lookup_at_mapping_and_chunk_boundaries() {
        let start = (1 << 32) + 100;
        let maps = [
            map(start, 0, 1, 16, 0),
            map(start + 2, 8, 2, CHUNK + 4, CHUNK - 4),
            map(start + 10, 3, 3, 32, 17),
            map(start + 14, 0, 4, 16, 0),
            map(start + 17, 2, 2, CHUNK + 4, 1),
        ];
        // Try every prefix so each mapping is also tested as the final entry, and the table can be empty.
        for len in 0..=maps.len() {
            let maps = &maps[..len];
            let (mut sorted, mut linear) = (Pairs::default(), Pairs::default());
            for address in (start - 1..=start + 20).chain([0, u64::MAX]) {
                assert_eq!(
                    sorted_root_view(maps, &mut sorted, FIRST, address),
                    root_view(maps, &mut linear, FIRST, address),
                    "len {len}, address {address:#x}"
                );
                assert_eq!(sorted.keys, linear.keys);
            }
        }
    }

    #[test]
    fn root_view_uses_the_first_match_in_an_unsorted_slice() {
        let maps = [map(12, 4, 1, 32, 23), map(10, 10, 2, 16, 0)];
        let mut pairs = Pairs::default();
        assert_eq!(root_view(&maps, &mut pairs, FIRST, 13), (pair_index(FIRST, 1), 24));
        assert_eq!(pairs.keys[0].unwrap().pool, 1);
    }

    #[test]
    fn a_linear_run_follows_mappings_that_continue_the_pool() {
        // 64 KiB of pool 10 at its offset 0x10000, the next 64 KiB continuing it, then a 64 KiB
        // that is pool 10 elsewhere (an alias), then pool 11.
        let maps = [
            map(0x8_0000_0000, PAGE, 10, 1 << 30, 0x1_0000),
            map(0x8_0002_0000, PAGE, 10, 1 << 30, 0x9_0000),
            map(0x8_0001_0000, PAGE, 10, 1 << 30, 0x2_0000),
            map(0x8_0003_0000, PAGE, 11, PAGE, 0),
        ];
        let mut sorted: Vec<usize> = (0..maps.len()).collect();
        sorted.sort_by_key(|&i| maps[i].at);
        let (run, m, next) = linear_run(&maps, &sorted, 0x8_0000_0100, 1 << 20).unwrap();
        assert_eq!((run, m.offset), (2 * PAGE - 0x100, 0x1_0000));
        assert_eq!(next.map(|n| n.offset), Some(0x9_0000));
        // Stops once the limit is reached; nothing mapped is None.
        assert_eq!(linear_run(&maps, &sorted, 0x8_0000_0100, 0x100).unwrap().0, PAGE - 0x100);
        let (run, _, next) = linear_run(&maps, &sorted, 0x8_0003_0000, 1 << 20).unwrap();
        assert_eq!((run, next.is_none()), (PAGE, true));
        assert!(linear_run(&maps, &sorted, 0x9_0000_0000, 1 << 20).is_none());
    }

    /// Where a heap of a thousand title entries has its pairs.
    const FIRST: u32 = 1000;

    fn map(at: u64, len: u64, pool: usize, pool_len: u64, offset: u64) -> Mapping {
        Mapping {
            at,
            len,
            pool,
            base: 0x1_0000_0000 * pool,
            pool_len,
            offset,
        }
    }

    /// `BAREMETAL_POOL_WINDOWS`: pools cut by windows. A page of a window that is not live stays
    /// the null page; a page of a live window names that window's pair, at its offset from the
    /// window's start; the pair shows the window and the next one. A mapping that starts inside a
    /// pool counts windows from the pool's start, not the mapping's.
    #[test]
    fn windows_put_only_live_windows_in_the_table_at_their_offsets() {
        let unit = 1u64 << 25;
        let len = 4 * unit;
        let at = 0x10_0000_0000u64;
        // The mapping shows the pool from offset 0x10_0000 on.
        let maps = [map(at, len - 0x10_0000, 7, len, 0x10_0000)];
        let live = |pool: usize, w: u64| pool == 7 && w == 1;
        let mut pairs = Pairs::default();
        let words = build_in(&maps, &mut pairs, FIRST, unit, &live);
        // Pool offset 0x10_0000 + 0x1234: window 0, not live.
        assert_eq!(lookup(&words, at + 0x1234), None);
        // Pool offset unit + 0x5_0040 (title address unit - 0x10_0000 + 0x5_0040 past `at`): window 1.
        let va = at + unit - 0x10_0000 + 0x5_0040;
        let (view, off) = lookup(&words, va).expect("a live window");
        assert_eq!(view, pair_index(FIRST, 1));
        assert_eq!(u64::from(off), 0x5_0040);
        assert_eq!(resolve(&words, &pairs, va), Some((7, unit + 0x5_0040)));
        // Window 2 is not live either.
        assert_eq!(lookup(&words, at + 2 * unit), None);
        let key = pairs.keys[0].expect("one pair");
        assert_eq!((key.pool, key.chunk, key.unit), (7, 1, unit));
        assert_eq!(Pairs::span(&key), (unit, unit as u32));
        // The last window's pair stops at the pool's end.
        let last = PairKey { chunk: 3, ..key };
        assert_eq!(Pairs::span(&last), (3 * unit, unit as u32));
        // A root view in a live window: its pair and offset (the host marks the window first).
        let (view, off) = mapped_root_view_in(Some(&maps[0]), &mut pairs, FIRST, va, unit);
        assert_eq!((view, u64::from(off)), (pair_index(FIRST, 1), 0x5_0040));
    }

    /// `BAREMETAL_POOL_WINDOWS_TEXTURES_OUT`: a window left out shows its pool's trap pair, each
    /// page at offset 0 of the trap page (any address in it lands inside the page); the windows
    /// shown keep their pairs; an incremental update over the window says the same; releasing the
    /// window's pair frees that pair alone.
    #[test]
    fn a_window_left_out_shows_the_pools_trap_page() {
        let unit = 1u64 << 20;
        let len = 4 * unit;
        let at = 0x10_0000_0000u64;
        let maps = [map(at, len, 7, len, 0)];
        let live = |_: usize, w: u64| w != 2;
        let trap = |pool: usize, w: u64| pool == 7 && w == 2;
        let mut pairs = Pairs::default();
        let words = build_traps_in(&maps, &mut pairs, FIRST, unit, &live, &trap);
        let va = at + unit + 0x1_2340;
        assert_eq!(resolve(&words, &pairs, va), Some((7, unit + 0x1_2340)), "a window shown: its own pair");
        let va = at + 2 * unit + 3 * PAGE + 0x40;
        let (view, off) = lookup(&words, va).expect("the trap page");
        let key = pairs.keys[((view - FIRST) / 2 - 1) as usize].unwrap();
        assert!(key.is_trap() && key.pool == 7, "{key:?}");
        assert_eq!(off, 0x40, "the page's own offset in the trap page");
        assert_eq!(Pairs::span(&key), (0, PAGE as u32));
        let mut again = build_traps_in(&maps, &mut pairs, FIRST, unit, &|_, _| true, &|_, _| false);
        assert!(update_traps_in(&mut again, &[(at + 2 * unit, at + 3 * unit)], &maps, &mut pairs, FIRST, unit, &live, &trap));
        assert_eq!(lookup(&again, va), lookup(&words, va), "an update over the window agrees with a whole build");
        let freed = pairs.release_window(7, 2, unit);
        assert_eq!(freed.len(), 1);
        assert!(pairs.keys.iter().flatten().all(|k| !(k.chunk == 2 && k.unit == unit)));
        assert!(pairs.keys.iter().flatten().any(|k| k.is_trap()), "the trap pair stays");
    }

    /// What the lookup says an address of the title is: the pair's view and where in the pool.
    fn resolve(words: &[u32], pairs: &Pairs, va: u64) -> Option<(usize, u64)> {
        let (view, offset) = lookup(words, va)?;
        let key = pairs.keys[((view - FIRST) / 2 - 1) as usize].unwrap();
        Some((key.pool, key.chunk * key.unit + u64::from(offset)))
    }

    /// A rebuild searches the pair list once a run of pages sharing a pair, not once a page, and
    /// resolves the same: across a chunk boundary, and back to an earlier chunk.
    #[test]
    fn the_table_searches_the_pairs_once_a_chunk_run() {
        let mut pairs = Pairs::default();
        let maps = [
            // 64 pages of chunk 0, then 2 pages either side of the 2 GiB boundary, then chunk 0 again.
            map(0x10_0000_0000, 64 * PAGE, 1, 0x1_0000_0000, 0),
            map(0x20_0000_0000, 2 * PAGE, 1, 0x1_0000_0000, CHUNK - PAGE),
            map(0x30_0000_0000, PAGE, 1, 0x1_0000_0000, 0x10_0000),
        ];
        let before = SEARCHES.with(|n| n.get());
        let words = build(&maps, &mut pairs, FIRST);
        assert_eq!(SEARCHES.with(|n| n.get()) - before, 3, "a search a run of one pair (67 pages)");
        assert_eq!(resolve(&words, &pairs, 0x10_0000_0000 + 63 * PAGE + 8), Some((1, 63 * PAGE + 8)));
        assert_eq!(resolve(&words, &pairs, 0x20_0000_0000 + 4), Some((1, CHUNK - PAGE + 4)));
        assert_eq!(resolve(&words, &pairs, 0x20_0000_0000 + PAGE + 4), Some((1, CHUNK + 4)));
        assert_eq!(resolve(&words, &pairs, 0x30_0000_0000), Some((1, 0x10_0000)));
    }

    #[test]
    fn a_page_resolves_to_its_pool_offset() {
        let mut pairs = Pairs::default();
        // A pool of 4 MiB shown at two addresses: one above 4 GiB, one below, at an offset.
        let maps = [
            map(0x12_3450_0000, 0x40_0000, 1, 0x40_0000, 0),
            map(0x7000_0000, 0x10_0000, 1, 0x40_0000, 0x2_0000),
            map(0x20_0000_0000, 0x2_0000, 2, 0x2_0000, 0),
        ];
        let words = build(&maps, &mut pairs, FIRST);
        assert_eq!(resolve(&words, &pairs, 0x12_3450_0000), Some((1, 0)));
        assert_eq!(resolve(&words, &pairs, 0x12_3450_1234), Some((1, 0x1234)));
        assert_eq!(resolve(&words, &pairs, 0x12_347F_FFFC), Some((1, 0x2F_FFFC)));
        assert_eq!(resolve(&words, &pairs, 0x7000_0010), Some((1, 0x2_0010)));
        assert_eq!(resolve(&words, &pairs, 0x7000_0000 + 0xF_FFFC), Some((1, 0x2_0000 + 0xF_FFFC)));
        assert_eq!(resolve(&words, &pairs, 0x20_0001_0000), Some((2, 0x1_0000)));
        // Nothing past the mappings, nor in another 256 MiB region, nor above 40 bits.
        for va in [0x12_3490_0000, 0x7010_0000, 0x6FFF_0000, 0x55_0000_0040, 1 << 41, 0] {
            assert_eq!(resolve(&words, &pairs, va), None, "{va:#x}");
        }
        // Two views of the pool: one pair.
        assert_eq!(pairs.keys.len(), 2);
    }

    #[test]
    fn a_pool_bigger_than_a_chunk_has_a_pair_per_chunk_and_offsets_stay_in_the_view() {
        let mut pairs = Pairs::default();
        let len = 3 * CHUNK + 0x3_0000;
        let at = 0x40_0000_0000u64;
        let words = build(&[map(at, len, 5, len, 0)], &mut pairs, FIRST);
        for off in [0, CHUNK - 4, CHUNK, CHUNK + 4, 2 * CHUNK + 0x1234, 3 * CHUNK + 0x2_FFFC] {
            let r = resolve(&words, &pairs, at + off).unwrap();
            assert_eq!(r, (5, off), "{off:#x}");
            // The offset is inside the view of that pair (a chunk and a page long, to the pool's end).
            let (view, o) = lookup(&words, at + off).unwrap();
            let key = pairs.keys[((view - FIRST) / 2 - 1) as usize].unwrap();
            let (_, size) = Pairs::span(&key);
            assert!(u64::from(o) + 4 <= u64::from(size), "{off:#x}");
        }
        assert_eq!(pairs.keys.len(), 4);
    }

    #[test]
    fn mappings_off_the_64k_grid_leave_null_pages() {
        let mut pairs = Pairs::default();
        // From 16 KiB past a 64 KiB boundary, to a 16 KiB-aligned pool offset: the first partial
        // page is null, the four whole ones after it are not, and the last partial one is null.
        let words = build(&[map(0x1000_4000, 0x4_C000, 1, 0x10_0000, 0x4000)], &mut pairs, FIRST);
        assert_eq!(resolve(&words, &pairs, 0x1000_4000), None);
        for va in [0x1001_0000u64, 0x1004_FFFC] {
            assert_eq!(resolve(&words, &pairs, va), Some((1, 0x4000 + va - 0x1000_4000)));
        }
        assert_eq!(resolve(&words, &pairs, 0x1005_0000), None);
        assert_eq!(resolve(&words, &pairs, 0x1010_0000), None);
        // A mapping whose last page runs past the pool is null there.
        let mut pairs = Pairs::default();
        let words = build(&[map(0x2000_0000, 0x2_0000, 1, 0x1_8000, 0)], &mut pairs, FIRST);
        assert_eq!(resolve(&words, &pairs, 0x2000_0000), Some((1, 0)));
        assert_eq!(resolve(&words, &pairs, 0x2001_0000), None);
    }

    #[test]
    fn views_are_stable_and_bounded() {
        let mut pairs = Pairs::default();
        let a = map(0x1000_0000, 0x1_0000, 1, 0x1_0000, 0);
        build(&[a], &mut pairs, FIRST);
        let first = pairs.keys.clone();
        // The same pool at another address, and one more pool: earlier pairs keep their numbers.
        build(&[a, map(0x2000_0000, 0x1_0000, 2, 0x1_0000, 0)], &mut pairs, FIRST);
        assert_eq!(pairs.keys[..1], first[..]);
        assert_eq!(pairs.keys.len(), 2);
        // Past the heap's reserved entries pages are null, not another pair's.
        let many: Vec<Mapping> = (0..PAIRS as u64 * 2)
            .map(|i| map(0x10_0000_0000 + i * PAGE, PAGE, 100 + i as usize, PAGE, 0))
            .collect();
        let words = build(&many, &mut pairs, FIRST);
        assert_eq!(pairs.keys.len(), PAIRS - 1);
        assert_eq!(resolve(&words, &pairs, 0x10_0000_0000 + 2 * PAGE).unwrap().0, 102);
        assert_eq!(resolve(&words, &pairs, 0x10_0000_0000 + (PAIRS as u64 * 2 - 1) * PAGE), None);
        // The pairs and the translator's own null views fit below the clamp.
        assert!(fits(1_000_000) && !fits(baremetal_shader::emit::NULL_BUFFER_VIEW as usize));
    }

    #[test]
    fn a_released_pools_pairs_go_to_the_next_pools() {
        let mut pairs = Pairs::default();
        // Every pair taken.
        let many: Vec<Mapping> = (0..PAIRS as u64)
            .map(|i| map(0x10_0000_0000 + i * PAGE, PAGE, 100 + i as usize, PAGE, 0))
            .collect();
        build(&many, &mut pairs, FIRST);
        assert_eq!(pairs.keys.len(), PAIRS - 1);
        // A pool number past those of the full set (`PAIRS` pools from 100).
        let fresh = map(0x20_0000_0000, PAGE, 100_000, PAGE, 0);
        assert_eq!(resolve(&build(&[fresh], &mut pairs, FIRST), &pairs, 0x20_0000_0000), None);
        // Pool 105 goes: its pair (6) is the new pool's, and heaps must write their pairs again.
        let epoch = pairs.epoch;
        pairs.release(105);
        assert_ne!(pairs.epoch, epoch);
        let words = build(&[fresh], &mut pairs, FIRST);
        assert_eq!(resolve(&words, &pairs, 0x20_0000_0010), Some((100_000, 0x10)));
        assert_eq!(lookup(&words, 0x20_0000_0000).unwrap().0, pair_index(FIRST, 6));
        assert_eq!(pairs.keys.len(), PAIRS - 1);
    }
}
