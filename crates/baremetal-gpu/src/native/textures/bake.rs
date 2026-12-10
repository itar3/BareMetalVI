//! Textures a draw takes from the resource heap at indices in its constants or material buffers
//! (`BAREMETAL_BAKE_SOURCES`, on unless `0`; `docs/outfit-notes.md`, `docs/native-host-2.md`,
//! #230). Both the decoration bakes (`PS_BakeDecorations_*`, `PS_DecorationBlend_*`) and world
//! G-buffer / ped material passes (`111c1918f26146c4`, `a30d2697f0a0f0b7`, character skin/cloth)
//! load texture views from the shader-visible resource heap at 32-bit indices stored in root
//! constants, root constant buffers, bound-table constant buffers (`t1.*`, `t2.*`), or small
//! bound-table parameter SRV buffers (`sbuf1.1`, `sbuf1.3`), outside any bound descriptor table
//! range. Because `remirror_tables` and `keep_named` only visit bound table spans, such bindless
//! entries can otherwise be cleared to null by `BAREMETAL_COVERED_CLEAR`, left unmirrored after a
//! raw CPU byte copy into the descriptor heap, or left pointing at a stale resource version.
//!
//! Guess (marked, not console behaviour): before each submission syncs its textures
//! ([`Title::keep_heap_draw_sources`]), every 32-bit word of a heap-reading draw's root constants,
//! the first [`CBV_BYTES`] of its `View::Cbv` root constant buffers and bound-table constant
//! buffers, and any read-only `StageHeapElem::Table` SRV parameter buffer up to [`CBV_BYTES`]
//! bytes is treated as a candidate heap index. Words naming a texture record in the draw's
//! bound resource heap are checked once per submission: a missing or stale entry (covered,
//! evicted, never mirrored, or out-of-date record/resource stamp) has its texture realized and its
//! heap slot mirrored, and any unloaded sampled texture is queued in `Title::unloaded` so the
//! submission uploads its texels before encoding the draw. Named textures count as read
//! ([`Title::heap_read`]) for [`super::HEAP_READ_KEEP`] submissions so neither covered-clear nor
//! the texture budget gives them up meanwhile.
//!
//! Compute dispatches whose shader indexes the heap are scanned the same way from their compute
//! root parameters (#696): with `BAREMETAL_COLD_HEAP_EVICT` the budget clears entries that only a
//! dispatch may read. Their indices are made after the draws', so [`BAKE_DISPATCH`] counts the
//! entries no draw named.

use crate::descriptor::View;
use crate::native::host::DescriptorBackend;
use crate::native::list::{
    Binding, Cmd, NativeHeap, NativeList, Root, StageHeapElem, StageTextureIndex, TEXTURE_INDEX_SLOTS,
};
use crate::native::memory::PoolTable;
use crate::native::title::Title;
use baremetal_backend::resources::{GraphicsBackend, HeapKind, PresentBackend};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Maximum bytes of a constant buffer scanned for candidate indices.
const CBV_BYTES: usize = 4096;
/// Maximum bytes of a fragment-stage parameter SRV buffer (`sbuf1.1` = 68 B, `sbuf1.3` = 288 B)
/// scanned for candidate indices; skips larger geometry/instance buffers.
const SBUF_BYTES: usize = 512;

/// An Fx-style hasher for the scan's sets: their keys are small integers, and the default SipHash
/// was a large part of the scan's time (thousands of buffers and their words a frame).
#[derive(Default)]
pub(crate) struct Fx(u64);
impl std::hash::Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}
type FxBuild = std::hash::BuildHasherDefault<Fx>;

/// Counters: heap-indexed draws looked at, texture entries their words named, of those null or
/// stale at the submission, not yet uploaded before the submission sync, made/mirrored again, and
/// still null after the attempt.
pub(crate) static BAKE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// [`BAKE`] for heap-indexing compute dispatches: the entries their words name that no draw of
/// the same submission named first.
pub(crate) static BAKE_DISPATCH: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// [`BAKE`] for entries shaders marked as read (`read_marks.rs`) that showed no texture.
pub(crate) static BAKE_MARKS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// The heap-indexing work a scan's indices came from, for its counters and logs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Work {
    Draws,
    Dispatches,
    /// Entries shaders marked as read (`read_marks.rs`).
    Marks,
}

impl Work {
    fn counters(self) -> &'static [AtomicU64; 6] {
        match self {
            Work::Draws => &BAKE,
            Work::Dispatches => &BAKE_DISPATCH,
            Work::Marks => &BAKE_MARKS,
        }
    }
}

/// Nanoseconds spent scanning and reviving heap-indexed draw sources.
pub(crate) static BAKE_NS: AtomicU64 = AtomicU64::new(0);
/// `BAKE_PARALLEL` counts for the summary line: submissions scanned in parallel, left serial for too
/// few commands, left serial with the helpers busy; heap-indexing commands and nanoseconds of the
/// list scans, parallel and serial.
static PAR_RAN: AtomicU64 = AtomicU64::new(0);
static PAR_SMALL: AtomicU64 = AtomicU64::new(0);
static PAR_BUSY: AtomicU64 = AtomicU64::new(0);
static PAR_CMDS: AtomicU64 = AtomicU64::new(0);
static PAR_NS: AtomicU64 = AtomicU64::new(0);
static SER_CMDS: AtomicU64 = AtomicU64::new(0);
static SER_NS: AtomicU64 = AtomicU64::new(0);
/// Buffers read, their words searched and table spans visited by every scan (all threads), for
/// the summary line: a parallel scan's workers that read what another worker read show here.
static BUF_READS: AtomicU64 = AtomicU64::new(0);
static BUF_WORDS: AtomicU64 = AtomicU64::new(0);
static TABLE_SPANS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// This thread's share of [`BUF_READS`], [`BUF_WORDS`] and [`TABLE_SPANS`] not yet added in
    /// ([`flush_scan_counts`]): counted without an atomic per read.
    static SCAN_COUNTS: std::cell::Cell<[u64; 3]> = const { std::cell::Cell::new([0; 3]) };
}

fn count_scan(i: usize, n: u64) {
    SCAN_COUNTS.with(|c| {
        let mut v = c.get();
        v[i] += n;
        c.set(v);
    });
}

fn flush_scan_counts() {
    let v = SCAN_COUNTS.with(|c| c.replace([0; 3]));
    for (total, n) in [&BUF_READS, &BUF_WORDS, &TABLE_SPANS].into_iter().zip(v) {
        if n != 0 {
            total.fetch_add(n, Relaxed);
        }
    }
}

/// `BAREMETAL_BAKE_RESCAN_AGE`: `N` (submissions) or `verify` (32, scanning anyway); unset, `0` or `off` is off.
fn rescan_age() -> Option<(u64, bool)> {
    static AGE: std::sync::OnceLock<Option<(u64, bool)>> = std::sync::OnceLock::new();
    *AGE.get_or_init(|| match std::env::var("BAREMETAL_BAKE_RESCAN_AGE").as_deref() {
        Ok("verify") => Some((32, true)),
        Ok(n) => n.parse().ok().filter(|&n| (1..64).contains(&n)).map(|n| (n, false)),
        Err(_) => None,
    })
}

/// `BAREMETAL_BAKE_HELD_ONCE`: `1` or `verify` (cached segments are scanned anyway and misses counted); unset or `off` is off.
fn held_once() -> Option<bool> {
    static ONCE: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ONCE.get_or_init(|| match std::env::var("BAREMETAL_BAKE_HELD_ONCE").as_deref() {
        Ok("1") => Some(false),
        Ok("verify") => Some(true),
        _ => None,
    })
}

/// `BAREMETAL_ENSURE_MEMO`: `1` or `verify` (the full pass runs anyway and the misses are counted); unset or `off` is off.
fn ensure_memo_mode() -> Option<bool> {
    static MEMO: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *MEMO.get_or_init(|| match std::env::var("BAREMETAL_ENSURE_MEMO").as_deref() {
        Ok("1") => Some(false),
        Ok("verify") => Some(true),
        _ => None,
    })
}

/// Submissions a held segment's cached scan is trusted for with `BAREMETAL_BAKE_HELD_ONCE`.
const HELD_ONCE_KEEP: u64 = 64;
/// Submissions an entry's memo is trusted for: well inside [`super::HEAP_READ_KEEP`], which the
/// full pass's stamp lasts for, so the entry's texture is not given up meanwhile.
const MEMO_KEEP: u64 = 16;

/// What the last full pass over one heap entry left, for `BAREMETAL_ENSURE_MEMO`: the title's
/// record, the texture it showed with the version it was mirrored at (`None`: it names no
/// texture), and the submission.
pub(crate) struct EnsureMemo {
    record: [u8; 12],
    shown: Option<(usize, u64)>,
    serial: u64,
}

/// What [`Title::heap_draw_sources`] found for one batch of candidate indices.
#[derive(Default, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct Sources {
    pub textures: usize,
    pub null: usize,
    pub not_uploaded: usize,
    pub made: usize,
    pub still_null: usize,
    /// Entries a memo answered without the full pass.
    pub memo_hits: usize,
}

/// Whether `b` belongs to a draw whose vertex/mesh or fragment stage indexes the resource heap
/// dynamically (`ps_heap_access.unbounded` remains populated even when `b.ps` was filtered to
/// `None` because the fragment shader has zero user-data dwords and no root views).
pub(crate) fn is_heap_draw(b: &Binding) -> bool {
    b.heap
        || b.ps.as_ref().is_some_and(|p| p.heap)
        || b.ps_heap_access.as_ref().is_some_and(|a| a.unbounded)
}

fn is_root_cbv(b: &Binding, slot: usize) -> bool {
    let Ok(s) = u8::try_from(slot) else { return false };
    b.views.iter().any(|&(vs, vk)| vs == s && vk == crate::native::list::View::Cbv)
        || b.ps.as_ref().is_some_and(|p| {
            p.views.iter().any(|&(vs, vk)| vs == s && vk == crate::native::list::View::Cbv)
        })
}

fn is_ps_bounded_table_sbuf(b: &Binding, slot: usize, offset: usize) -> bool {
    b.ps_heap_access.as_ref().is_some_and(|a| {
        a.bounded.iter().any(|el| {
            matches!(
                el,
                StageHeapElem::Table { slot: s, offset: o, writes: false }
                    if usize::from(*s) == slot && *o as usize == offset
            )
        })
    })
}

/// [`is_ps_bounded_table_sbuf`] for entry `offset` of a span whose first 64 offsets' answers
/// `mask` holds ([`ps_sbuf_mask_for_slot`] over the span's length): a bit test there, the list of
/// bounded accesses only past it.
fn is_sbuf_offset(b: &Binding, slot: usize, offset: usize, mask: u64) -> bool {
    if offset < 64 { mask >> offset & 1 != 0 } else { is_ps_bounded_table_sbuf(b, slot, offset) }
}

fn ps_sbuf_mask_for_slot(b: &Binding, slot: usize, max_len: usize) -> u64 {
    let mut mask = 0u64;
    if let Some(a) = &b.ps_heap_access {
        for el in &a.bounded {
            if let StageHeapElem::Table { slot: s, offset, writes: false } = el
                && usize::from(*s) == slot
                && (*offset as usize) < max_len
                && *offset < 64
            {
                mask |= 1u64 << *offset;
            }
        }
    }
    mask
}

fn texture_index_address<'a, B: PresentBackend + DescriptorBackend + 'a>(
    host: &crate::native::host::NativeHost<B>,
    resources: Option<&ResourceMap<B>>,
    memory: &PoolTable,
    source: StageTextureIndex,
    roots: impl Iterator<Item = (usize, &'a Root<B>)> + Clone,
    deps: Option<&mut HeldDeps<B>>,
) -> Option<u64> {
    if source.wide && !super::switch::on(super::switch::TABLE_TEXTURE_INDICES_FROM_VIEWS) {
        return None;
    }
    let root = |slot| roots.clone().find_map(|(i, r)| (i == usize::from(slot)).then_some(r));
    // A bound table's buffer view (a constant buffer one only when `constant`, as a stage may
    // read one as raw words): its title address and size. Its record goes in `deps`.
    let raw_view = |slot: u8, entry: u32, constant: bool, deps: &mut Option<&mut HeldDeps<B>>| {
        let Root::Table(table, start) = root(slot)? else { return None };
        if table.kind != HeapKind::Resource {
            return None;
        }
        let entry = start.checked_add(entry as usize)?;
        let record = host.entry_record(table, entry);
        if let Some(d) = deps.as_deref_mut() {
            d.records.push((table.clone(), entry, entry + 1, hash_records(std::iter::once(&record))));
        }
        match crate::descriptor::view_record(record)? {
            View::Constant(address, size) if constant && address != 0 && size != 0 => Some((address, size)),
            view @ (View::Shader(..) | View::Placed(false, ..)) => buffer_of(host, resources, &view),
            _ => None,
        }
    };
    let mut deps = deps;
    let base = match source.base_view {
        None => {
            let Root::Constants(words) = root(source.constants)? else { return None };
            *words.get(source.dword as usize)?
        }
        // A dword of another raw view, in title memory (a character's per-figure block, #230).
        Some((slot, entry)) => {
            let (address, size) = raw_view(slot, entry, true, &mut deps)?;
            let at = source.dword.checked_mul(4)?;
            if at.checked_add(4)? > size {
                return None;
            }
            let address = address.checked_add(u64::from(at))?;
            let mut word = [0; 4];
            let read = read_title_bytes(memory, address, &mut word);
            if let Some(d) = deps.as_deref_mut() {
                d.words.push((address, read.then_some(word)));
            }
            if !read {
                return None;
            }
            u32::from_le_bytes(word)
        }
    } & source.mask;
    let (address, size) = raw_view(source.table, source.entry, false, &mut deps)?;
    let offset = base.wrapping_add(source.byte_offset);
    if offset.checked_add(4)? > size {
        return None;
    }
    address.checked_add(u64::from(offset))
}

/// The title addresses of the index dwords `source` names for a draw: one, or one per material
/// slot inside the view when its offset adds a slot stride (#230).
fn texture_index_addresses<'a, B: PresentBackend + DescriptorBackend + 'a>(
    host: &crate::native::host::NativeHost<B>,
    resources: Option<&ResourceMap<B>>,
    memory: &PoolTable,
    source: StageTextureIndex,
    roots: impl Iterator<Item = (usize, &'a Root<B>)> + Clone,
    mut deps: Option<&mut HeldDeps<B>>,
) -> Vec<u64> {
    let slots = if source.stride == 0 { 1 } else { TEXTURE_INDEX_SLOTS };
    let mut out = Vec::new();
    for slot in 0..slots {
        let byte_offset = source.byte_offset.wrapping_add(slot * source.stride);
        let source = StageTextureIndex { byte_offset, ..source };
        let Some(address) = texture_index_address(host, resources, memory, source, roots.clone(), deps.as_deref_mut()) else { break };
        out.push(address);
    }
    out
}

fn texture_index(word: [u8; 4]) -> usize {
    // The translated handle is (word << 5) >> 5. It discards the five high bits.
    ((u32::from_le_bytes(word) << 5) >> 5) as usize
}

fn texture_index_sources(b: &Binding) -> impl Iterator<Item = (&'static str, StageTextureIndex)> + '_ {
    let first = b.texture_indices.iter().map(|&index| ("first", index));
    let pixel = b.ps.iter().flat_map(|p| &p.texture_indices).map(|&index| ("pixel", index));
    first.chain(pixel)
}

fn table_span_end<B: GraphicsBackend>(b: &Binding, slot: usize, at: usize, th: &NativeHeap<B>) -> usize {
    let max_e = b
        .table_entries
        .iter()
        .chain(b.ps.iter().flat_map(|p| p.table_entries.iter()))
        .filter(|&&(s, _)| usize::from(s) == slot)
        .map(|&(_, n)| n)
        .max()
        .unwrap_or(16)
        .max(16);
    (at + max_e).min(th.count)
}

thread_local! {
    /// A parallel scan's worker ([`Title::scan_in_parallel`]): the pool mappings it found
    /// ([`PoolTable::linear_window`]), read without the pool table's lock while the worker holds
    /// [`PoolTable::hold_pools`]. The lock over every read made the workers wait for each other
    /// (SA4, 9 Dec: the scan ran slower on five threads than on one). None outside such a scan.
    static WINDOWS: std::cell::RefCell<Option<Vec<(usize, usize, usize)>>> = const { std::cell::RefCell::new(None) };
}

/// Reads made through a worker's windows (tests: the windows were used).
#[cfg(test)]
pub(crate) static WINDOW_READS: AtomicU64 = AtomicU64::new(0);

/// A worker's windows for as long as it lives: none again when it drops, also when the worker
/// panics (a helper outlives a panic, and windows without the pools held must not be read).
struct WindowsHeld;

impl WindowsHeld {
    fn start() -> Self {
        WINDOWS.with(|w| *w.borrow_mut() = Some(Vec::new()));
        WindowsHeld
    }
}

impl Drop for WindowsHeld {
    fn drop(&mut self) {
        WINDOWS.with(|w| *w.borrow_mut() = None);
    }
}

/// [`read_title_bytes`] through a worker's windows: `Some(true)` read; `None` for the lock path
/// (not a worker, a range no one mapping holds, or nothing mapped there).
fn read_in_window(memory: &PoolTable, addr: u64, out: &mut [u8]) -> Option<bool> {
    WINDOWS.with(|w| {
        let mut w = w.borrow_mut();
        let windows = w.as_mut()?;
        let at = usize::try_from(addr).ok()?;
        let end = at.checked_add(out.len())?;
        let (start, _, host) = match windows.iter().find(|&&(s, e, _)| s <= at && end <= e) {
            Some(&window) => window,
            None => {
                let window = memory.linear_window(addr)?;
                if !(window.0 <= at && end <= window.1) {
                    return None;
                }
                if windows.len() >= 16 {
                    windows.remove(0);
                }
                windows.push(window);
                window
            }
        };
        let ptr = (host + (at - start)) as *const u8;
        #[cfg(test)]
        WINDOW_READS.fetch_add(1, Relaxed);
        // SAFETY: inside one mapping of a pool whose own mapping stays mapped while the worker holds
        // `hold_pools`. Volatile reads, as on the lock path.
        let (words, tail) = out.as_chunks_mut::<4>();
        for (i, dst) in words.iter_mut().enumerate() {
            *dst = unsafe { ptr.add(i * 4).cast::<[u8; 4]>().read_volatile() };
        }
        let base = words.len() * 4;
        for (j, b) in tail.iter_mut().enumerate() {
            *b = unsafe { ptr.add(base + j).read_volatile() };
        }
        Some(true)
    })
}

fn read_title_bytes(memory: &PoolTable, addr: u64, out: &mut [u8]) -> bool {
    if out.is_empty() || addr == 0 {
        return false;
    }
    if let Some(read) = read_in_window(memory, addr, out) {
        return read;
    }
    if memory
        .with_linear_mapping(addr, out.len() as u64, |_, ptr, _| {
            // SAFETY: `with_linear_mapping` holds `PoolTable::inner` over `PoolInfo::base`, which
            // stays mapped read-write until `let_go_of_pool` after `take_released` under `TITLE`.
            // `[u8; 4]` has alignment 1; volatile reads avoid assuming title stores are absent.
            let (words, tail) = out.as_chunks_mut::<4>();
            for (i, dst) in words.iter_mut().enumerate() {
                *dst = unsafe { ptr.add(i * 4).cast::<[u8; 4]>().read_volatile() };
            }
            let base = words.len() * 4;
            for (j, b) in tail.iter_mut().enumerate() {
                *b = unsafe { ptr.add(base + j).read_volatile() };
            }
        })
        .is_some()
    {
        return true;
    }
    #[cfg(target_os = "macos")]
    let _read = baremetal_metal::frame_time::Timer::counted(
        baremetal_metal::frame_time::Metric::SafeRead,
        baremetal_metal::frame_time::Metric::SafeReads,
    );
    crate::native::safe_read(addr as *const u8, out)
}

/// The candidate heap indices in the words a draw's root parameters give it (sorted, once each):
/// below `count`, the heap's size. `read` fills a buffer from title memory at an address (false:
/// not readable).
#[cfg(test)]
pub(crate) fn candidates<B: GraphicsBackend>(
    root: &[Option<Root<B>>],
    count: usize,
    read: impl Fn(u64, &mut [u8]) -> bool,
) -> Vec<usize> {
    let mut out = Vec::new();
    let mut take = |w: u32| {
        if (w as usize) < count {
            out.push(w as usize);
        }
    };
    let mut buf = Vec::new();
    for r in root.iter().flatten() {
        match r {
            Root::Constants(c) => c.iter().copied().for_each(&mut take),
            Root::View(a) if *a != 0 => {
                buf.resize(CBV_BYTES, 0);
                // A buffer near the end of its mapping: the first 256 bytes then.
                let n = if read(*a, &mut buf) {
                    CBV_BYTES
                } else if read(*a, &mut buf[..256]) {
                    256
                } else {
                    0
                };
                buf[..n].as_chunks::<4>().0.iter().for_each(|c| take(u32::from_le_bytes(*c)));
            }
            _ => {}
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

const HASH_MUL: u64 = 0x517c_c1b7_2722_0a95;

fn fold(h: u64, w: u64) -> u64 {
    (h.rotate_left(5) ^ w).wrapping_mul(HASH_MUL)
}

/// A hash of the `n` bytes read from a buffer (and of `n`).
fn hash_bytes(bytes: &[u8], n: usize) -> u64 {
    let h = bytes.as_chunks::<4>().0.iter().fold(0, |h, c| fold(h, u64::from(u32::from_le_bytes(*c))));
    fold(h, n as u64)
}

fn hash_records<'a>(records: impl Iterator<Item = &'a [u8; 12]>) -> u64 {
    records.fold(0, |h, r| r.as_chunks::<4>().0.iter().fold(h, |h, c| fold(h, u64::from(u32::from_le_bytes(*c)))))
}

/// Reads a buffer the way a scan does (`max_len` bytes, else the first 256 when `fallback_256`),
/// returning the bytes read and their hash.
fn read_buffer(memory: &PoolTable, buf: &mut Vec<u8>, addr: u64, max_len: usize, fallback_256: bool, hash: bool) -> (usize, u64) {
    if buf.len() < max_len {
        buf.resize(max_len, 0);
    }
    let n = if read_title_bytes(memory, addr, &mut buf[..max_len]) {
        max_len
    } else if fallback_256 && max_len > 256 && read_title_bytes(memory, addr, &mut buf[..256]) {
        256
    } else {
        0
    };
    (n, if hash { hash_bytes(&buf[..n], n) } else { 0 })
}

/// What besides the buffers decides what a held segment's scan finds
/// (`BAREMETAL_BAKE_HELD_ONCE`): the table records it read (heap, first entry, end, hash) and the
/// texture-index words it read (address, the word, `None` if unreadable).
pub(crate) struct HeldDeps<B: PresentBackend + DescriptorBackend> {
    records: Vec<(Rc<NativeHeap<B>>, usize, usize, u64)>,
    words: Vec<(u64, Option<[u8; 4]>)>,
}

/// A buffer a bound table's record names for the scan: a constant buffer's address and the bytes
/// scanned, or a parameter buffer's view (decoded once the view table is unlocked).
enum TableSource {
    Constant(u64, usize),
    Parameters(View),
}

/// What a scan found for each heap: the heap, its candidate indices, the pipeline name, the draws.
pub(crate) type HeapFound<B> = Vec<(Rc<NativeHeap<B>>, Vec<usize>, Rc<str>, u64)>;
/// What one kind of heap-indexing work named in a scan: the buffers, words, tables and indices
/// seen, and the candidate indices by heap (its first entry's address).
struct ScanPart<B: PresentBackend + DescriptorBackend> {
    seen_buffers: HashSet<(u64, u64, usize), FxBuild>,
    seen_texture_words: HashSet<(u64, u64), FxBuild>,
    seen_tables: HashSet<(u64, u64, usize, usize, u64), FxBuild>,
    seen_indices: SeenIndices,
    /// Per heap (its first entry's address): the heap and the pipeline name, as the pointers of
    /// the `Rc`s the scanned lists, held segments and memo keep alive until the scan is finished
    /// (a parallel scan's workers must not touch an `Rc`'s count: [`heap_rc`] and [`name_rc`]
    /// make them `Rc`s again on the calling thread), the candidate indices and the draws.
    by_heap: HashMap<u64, (*const NativeHeap<B>, Vec<usize>, *const str, u64), FxBuild>,
}

/// The registered resources a parallel scan's worker reads ([`crate::native::host::NativeHost::resource_map`],
/// borrowed once by the calling thread).
type ResourceMap<B> = baremetal_core::fast_hash::HashMap<usize, crate::native::descriptors::Res<Rc<<B as baremetal_backend::resources::ResourceBackend>::Texture>>>;

/// The title address and length of the buffer `view` shows: the host's answer, or on a parallel
/// scan's worker the same answer from the map the calling thread borrowed.
fn buffer_of<B: PresentBackend + DescriptorBackend>(
    host: &crate::native::host::NativeHost<B>,
    resources: Option<&ResourceMap<B>>,
    view: &View,
) -> Option<(u64, u32)> {
    match resources {
        Some(map) => crate::native::host::buffer_of_view(view, map),
        None => host.view_buffer(view),
    }
}

/// A worker's scan on its way to the calling thread ([`Title::scan_in_parallel`]): it holds no
/// `Rc` (its parts keep pointers, its held-segment records are unset).
struct WorkerScan<B: PresentBackend + DescriptorBackend>(HeapDrawScan<B>);

// SAFETY: as said above: nothing in it is shared with another thread once it is handed over.
unsafe impl<B: PresentBackend + DescriptorBackend> Send for WorkerScan<B> {}

/// `BAKE_PARALLEL`: the fewest heap-indexing commands a submission's scan is spread over threads for.
fn bake_parallel_min() -> Option<usize> {
    static N: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *N.get_or_init(|| baremetal_core::switches::BAKE_PARALLEL.var().ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|&n| n > 0))
}

/// Runs `work` on the texture helpers and this thread at once ([`super::helpers::run`]); in the
/// tests, without helpers, on three threads of a scope and this one.
fn run_parallel(work: &(dyn Fn() + Sync)) -> bool {
    if super::helpers::run(work) {
        return true;
    }
    if cfg!(test) {
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| work());
            }
            work();
        });
        return true;
    }
    false
}

/// The `Rc` behind a scan's heap pointer ([`ScanPart::by_heap`]), counted once more.
///
/// # Safety
/// `p` came from `Rc::as_ptr` of an `Rc` still alive.
unsafe fn heap_rc<B: PresentBackend + DescriptorBackend>(p: *const NativeHeap<B>) -> Rc<NativeHeap<B>> {
    // SAFETY: the caller's.
    unsafe {
        Rc::increment_strong_count(p);
        Rc::from_raw(p)
    }
}

/// [`heap_rc`] for a pipeline name.
///
/// # Safety
/// As [`heap_rc`].
unsafe fn name_rc(p: *const str) -> Rc<str> {
    // SAFETY: the caller's.
    unsafe {
        Rc::increment_strong_count(p);
        Rc::from_raw(p)
    }
}

/// The heap indices a scan found, per heap, as bits: a scan sets one for every word of every
/// constant buffer it reads, and a hash set insert per word cost about a third of the scan.
#[derive(Default)]
struct SeenIndices(HashMap<u64, Vec<u64>, FxBuild>);

impl SeenIndices {
    /// Heap `heap`'s bits, for [`Self::set`] in a loop.
    fn bits(&mut self, heap: u64) -> &mut Vec<u64> {
        self.0.entry(heap).or_default()
    }

    /// Sets `index`'s bit; whether it was clear (as `HashSet::insert` answers).
    fn set(bits: &mut Vec<u64>, index: usize) -> bool {
        let (word, bit) = (index / 64, 1u64 << (index % 64));
        if word >= bits.len() {
            bits.resize(word + 1, 0);
        }
        let new = bits[word] & bit == 0;
        bits[word] |= bit;
        new
    }

    fn insert(&mut self, heap: u64, index: usize) -> bool {
        Self::set(self.bits(heap), index)
    }

    fn contains(&self, heap: u64, index: usize) -> bool {
        self.0.get(&heap).and_then(|bits| bits.get(index / 64)).is_some_and(|w| w & (1 << (index % 64)) != 0)
    }
}

impl<B: PresentBackend + DescriptorBackend> Default for ScanPart<B> {
    fn default() -> Self {
        Self {
            seen_buffers: HashSet::default(),
            seen_texture_words: HashSet::default(),
            seen_tables: HashSet::default(),
            seen_indices: SeenIndices::default(),
            by_heap: HashMap::default(),
        }
    }
}

pub(crate) struct HeapDrawScan<B: PresentBackend + DescriptorBackend> {
    memory: std::sync::Arc<PoolTable>,
    buf: Vec<u8>,
    /// Scratch of a bound table's span: its records and the buffers they name.
    records: Vec<[u8; 12]>,
    found: Vec<TableSource>,
    draws: ScanPart<B>,
    /// Heap-indexing compute dispatches, kept apart so that the entries only they name are
    /// counted on their own ([`BAKE_DISPATCH`]); made after the draws' (`finish_heap_draw_scan`).
    dispatches: ScanPart<B>,
    /// Hash of every table record and buffer byte the scan read; with `probe_only` the buffers'
    /// words are hashed instead of searched for indices (`BAREMETAL_BAKE_RESCAN_AGE`).
    fp: std::cell::Cell<u64>,
    probe_only: bool,
    /// With `BAREMETAL_BAKE_HELD_ONCE=verify`: every buffer read, for the miss details.
    bufs: Option<Vec<BufRec>>,
    /// With `bufs`: the records and words read besides.
    deps: Option<HeldDeps<B>>,
    since: Option<std::time::Instant>,
    /// A parallel scan's worker: the registered resources the calling thread borrowed for the
    /// whole parallel part (the host's cells are not read from a worker).
    resources: Option<*const ResourceMap<B>>,
}

/// A buffer a held segment's scan read: where, how big, whether the first 256 bytes stood in for
/// an unreadable whole, what read it, a hash of its bytes, and the pool its memory is in.
#[derive(Clone, Debug)]
pub(crate) struct BufRec {
    addr: u64,
    len: usize,
    fallback: bool,
    hash: u64,
    src: &'static str,
    pool: Option<usize>,
}

impl<B: PresentBackend + DescriptorBackend> HeapDrawScan<B> {
    pub(crate) fn new(memory: std::sync::Arc<PoolTable>) -> Self {
        Self {
            memory,
            buf: Vec::new(),
            records: Vec::new(),
            found: Vec::new(),
            draws: ScanPart::default(),
            dispatches: ScanPart::default(),
            fp: std::cell::Cell::new(0),
            probe_only: false,
            bufs: None,
            deps: None,
            since: None,
            resources: None,
        }
    }

    pub(crate) fn visit_draw<'a>(
        &mut self,
        title: &Title<B>,
        b: &Binding,
        heap: &Rc<NativeHeap<B>>,
        roots: impl Iterator<Item = (usize, &'a Root<B>)> + Clone,
        draw_record: Option<u64>,
    ) where
        B: 'a,
    {
        self.visit(title, b, heap, roots, draw_record, Work::Draws);
    }

    /// [`Self::visit_draw`] for a compute dispatch: `b` is its pipeline's binding and `roots`
    /// its compute root parameters.
    pub(crate) fn visit_dispatch<'a>(
        &mut self,
        title: &Title<B>,
        b: &Binding,
        heap: &Rc<NativeHeap<B>>,
        roots: impl Iterator<Item = (usize, &'a Root<B>)> + Clone,
        record: Option<u64>,
    ) where
        B: 'a,
    {
        self.visit(title, b, heap, roots, record, Work::Dispatches);
    }

    fn visit<'a>(
        &mut self,
        title: &Title<B>,
        b: &Binding,
        heap: &Rc<NativeHeap<B>>,
        roots: impl Iterator<Item = (usize, &'a Root<B>)> + Clone,
        draw_record: Option<u64>,
        work: Work,
    ) where
        B: 'a,
    {
        if !is_heap_draw(b) {
            return;
        }
        if self.since.is_none() {
            self.since = Some(std::time::Instant::now());
            title.host.begin_mirror_scope();
        }
        let Self { memory, buf, records, found, draws, dispatches, fp, probe_only, bufs, deps, resources, .. } = self;
        let probe_only = *probe_only;
        // SAFETY: set only for a worker of a parallel scan, whose caller holds the borrow it points
        // to until every worker is done.
        let resources = resources.map(|r| unsafe { &*r });
        // The table records' hash: read only by held-segment checks and probes.
        let hashing = probe_only || held_once().is_some() || rescan_age().is_some();
        let ScanPart { seen_buffers, seen_texture_words, seen_tables, seen_indices, by_heap } =
            if work == Work::Draws { draws } else { dispatches };
        let entry = by_heap
            .entry(heap.start)
            .or_insert_with(|| (Rc::as_ptr(heap), Vec::new(), Rc::as_ptr(&b.name), 0));
        entry.3 += 1;
        let count = heap.count;
        let heap_start = heap.start;
        let trace = heap_draw_trace_spec().is_some_and(|(hashes, _)| {
            hashes.iter().any(|h| b.name.contains(h)) && crate::frame::current().is_multiple_of(17)
        });
        let prepare = super::switch::on(super::switch::TABLE_TEXTURE_INDICES);
        if prepare || trace {
            for source in texture_index_sources(b) {
                for address in texture_index_addresses(&title.host, resources, memory, source.1, roots.clone(), deps.as_mut()) {
                    if !seen_texture_words.insert((heap_start, address)) {
                        continue;
                    }
                    let mut word = [0; 4];
                    if read_title_bytes(memory, address, &mut word) {
                        let index = texture_index(word);
                        if trace {
                            title.trace_table_texture_index("before_sync", b, heap, source, (address, index), draw_record);
                        }
                        if prepare && index < count && seen_indices.insert(heap_start, index) {
                            entry.1.push(index);
                        }
                    }
                }
            }
        }
        let mut scan_bytes = |indices: &mut Vec<usize>,
                              seen_indices: &mut SeenIndices,
                              addr: u64,
                              max_len: usize,
                              fallback_256: bool,
                              src: &'static str| {
            if addr == 0 || max_len == 0 || !seen_buffers.insert((heap_start, addr, max_len)) {
                return;
            }
            let (n, hash) = read_buffer(memory, buf, addr, max_len, fallback_256, bufs.is_some());
            count_scan(0, 1);
            count_scan(1, (n / 4) as u64);
            if let Some(bufs) = bufs.as_mut() {
                let pool = memory.resolve(addr, n as u64).map(|(p, _)| p.id);
                bufs.push(BufRec { addr, len: max_len, fallback: fallback_256, hash, src, pool });
            }
            if probe_only {
                for c in buf[..n].as_chunks::<4>().0 {
                    fp.set((fp.get().rotate_left(5) ^ u64::from(u32::from_le_bytes(*c))).wrapping_mul(0x517c_c1b7_2722_0a95));
                }
                fp.set((fp.get().rotate_left(5) ^ (addr ^ n as u64)).wrapping_mul(0x517c_c1b7_2722_0a95));
                return;
            }
            let bits = seen_indices.bits(heap_start);
            for c in buf[..n].as_chunks::<4>().0 {
                let idx = u32::from_le_bytes(*c) as usize;
                // Skip zero padding words in constant/parameter buffers.
                if idx > 0 && idx < count && SeenIndices::set(bits, idx) {
                    indices.push(idx);
                }
            }
        };

        let host = &title.host;
        for (slot, r) in roots {
            match r {
                Root::Constants(c) => {
                    for &w in c {
                        let idx = w as usize;
                        if idx < count && seen_indices.insert(heap_start, idx) {
                            entry.1.push(idx);
                        }
                    }
                }
                Root::View(a) if *a != 0 && is_root_cbv(b, slot) => {
                    scan_bytes(&mut entry.1, seen_indices, *a, CBV_BYTES, true, "root_cbv");
                }
                Root::Table(th, at) if th.kind == HeapKind::Resource => {
                    let end = table_span_end(b, slot, *at, th);
                    let span_len = end.saturating_sub(*at);
                    let sbuf_mask = ps_sbuf_mask_for_slot(b, slot, span_len);
                    if !seen_tables.insert((heap_start, th.start, *at, end, sbuf_mask)) {
                        continue;
                    }
                    count_scan(2, 1);
                    // The span's records, then their views under one lock of the view table, as
                    // `NativeHost::classify` reads a bound table's: a lock and a copy of the view
                    // for each record were most of this loop's time (#345). Buffers are read
                    // after the lock is dropped.
                    records.clear();
                    records.extend((*at..end).map(|e| host.entry_record(th, e)));
                    // The hash is read only by the held-segment checks and probes
                    // (`BAREMETAL_BAKE_HELD_ONCE`, `BAREMETAL_BAKE_RESCAN_AGE`): skipped without them.
                    if hashing {
                        for r in records.iter() {
                            for c in r.as_chunks::<4>().0 {
                                fp.set((fp.get().rotate_left(5) ^ u64::from(u32::from_le_bytes(*c))).wrapping_mul(HASH_MUL));
                            }
                        }
                    }
                    if let Some(d) = deps.as_mut() {
                        d.records.push((th.clone(), *at, end, hash_records(records.iter())));
                    }
                    found.clear();
                    {
                        let views = crate::descriptor::view_records();
                        for (k, rec) in records.iter().enumerate() {
                            let Ok(view) = views.get(*rec) else { continue };
                            match &*view {
                                View::Constant(cb_addr, cb_size) if *cb_addr != 0 && *cb_size != 0 => {
                                    found.push(TableSource::Constant(*cb_addr, (*cb_size as usize).min(CBV_BYTES)));
                                }
                                _ if is_sbuf_offset(b, slot, k, sbuf_mask) => {
                                    found.push(TableSource::Parameters(view.clone().into_owned()));
                                }
                                _ => {}
                            }
                        }
                    }
                    for source in found.drain(..) {
                        match source {
                            TableSource::Constant(cb_addr, len) => {
                                scan_bytes(&mut entry.1, seen_indices, cb_addr, len, false, "table_cbv");
                            }
                            TableSource::Parameters(view) => {
                                if let Some((sb_addr, sb_size)) = buffer_of(host, resources, &view)
                                    && (sb_size as usize) <= SBUF_BYTES
                                {
                                    scan_bytes(&mut entry.1, seen_indices, sb_addr, sb_size as usize, false, "table_params");
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// The candidate indices found so far, sorted, and the buffers read for them (address and
    /// bytes asked for), sorted.
    #[cfg(test)]
    pub(crate) fn found(&self) -> (Vec<usize>, Vec<(u64, usize)>) {
        let parts = [&self.draws, &self.dispatches];
        let mut indices: Vec<usize> =
            parts.iter().flat_map(|p| p.by_heap.values()).flat_map(|e| e.1.iter().copied()).collect();
        indices.sort_unstable();
        indices.dedup();
        let mut buffers: Vec<(u64, usize)> =
            parts.iter().flat_map(|p| &p.seen_buffers).map(|&(_, a, n)| (a, n)).collect();
        buffers.sort_unstable();
        buffers.dedup();
        (indices, buffers)
    }

    /// Adds what a parallel scan's worker found ([`Title::scan_in_parallel`]): the union of the
    /// indices and the sum of the draws (in tests also the buffers, words and tables it read).
    fn absorb_worker(&mut self, other: HeapDrawScan<B>) {
        for (into, from) in [(&mut self.draws, other.draws), (&mut self.dispatches, other.dispatches)] {
            for (start, (heap, indices, name, draws)) in from.by_heap {
                let entry = into.by_heap.entry(start).or_insert((heap, Vec::new(), name, 0));
                entry.3 += draws;
                for i in indices {
                    if into.seen_indices.insert(start, i) {
                        entry.1.push(i);
                    }
                }
            }
            // The game finishes the scan right after a parallel part (`keep_heap_draw_sources`):
            // nothing visits it again, so the seen sets are merged for the tests' `found` only
            // (merging them was most of the merge's time, SA5).
            if cfg!(test) {
                into.seen_buffers.extend(from.seen_buffers);
                into.seen_texture_words.extend(from.seen_texture_words);
                into.seen_tables.extend(from.seen_tables);
            }
        }
    }

    /// Adds what an earlier scan found.
    pub(crate) fn absorb(&mut self, title: &Title<B>, found: &HeapFound<B>) {
        if found.is_empty() {
            return;
        }
        if self.since.is_none() {
            self.since = Some(std::time::Instant::now());
            title.host.begin_mirror_scope();
        }
        for (heap, indices, name, draws) in found {
            // A held segment's memo keeps draws and dispatches together: both made as draws'.
            let entry = self
                .draws
                .by_heap
                .entry(heap.start)
                .or_insert_with(|| (Rc::as_ptr(heap), Vec::new(), Rc::as_ptr(name), 0));
            entry.3 += draws;
            for &i in indices {
                if self.draws.seen_indices.insert(heap.start, i) {
                    entry.1.push(i);
                }
            }
        }
    }

    pub(crate) fn visit_native_list(&mut self, title: &Title<B>, list: &NativeList<B>) {
        for cmd in &list.cmds {
            self.visit_cmd(title, cmd);
        }
    }

    /// One command of a list ([`Self::visit_native_list`]): a heap-indexing draw or dispatch.
    fn visit_cmd(&mut self, title: &Title<B>, cmd: &Cmd<B>) {
        {
            match cmd {
                Cmd::Draw { binding: Some(b), root, heaps: (Some(heap), _), indirect, .. } => {
                    self.visit_draw(
                        title,
                        b,
                        heap,
                        root.iter().enumerate().filter_map(|(i, r)| Some((i, r.as_ref()?))),
                        *indirect,
                    );
                }
                Cmd::Dispatch { pso, root, heaps: (Some(heap), _), indirect, .. } => {
                    let Some(b) = &pso.binding else { return };
                    self.visit_dispatch(
                        title,
                        b,
                        heap,
                        root.iter().enumerate().filter_map(|(i, r)| Some((i, r.as_ref()?))),
                        *indirect,
                    );
                }
                _ => {}
            }
        }
    }
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    pub(crate) fn finish_heap_draw_scan(&mut self, scan: HeapDrawScan<B>) {
        let Some(since) = scan.since else { return };
        // Draws first: an entry a draw named too is shown by the time the dispatches' turn comes.
        for (part, work) in [(scan.draws, Work::Draws), (scan.dispatches, Work::Dispatches)] {
            for (_, (heap, mut indices, pipeline, draws)) in part.by_heap {
                indices.sort_unstable();
                // SAFETY: the scan's lists, held segments and memo keep both alive until here.
                let (heap, pipeline) = unsafe { (heap_rc(heap), name_rc(pipeline)) };
                self.ensure_heap_draw_sources(&heap, &indices, &pipeline, draws, work);
            }
        }
        BAKE_NS.fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
    }

    /// Submission-sync pass (`BAREMETAL_BAKE_SOURCES`, on unless `0`): scans `lists` and any
    /// already-held segments for heap-reading draws, deduplicating constant/parameter buffer reads
    /// and candidate heap indices across the submission so every referenced bindless texture is
    /// resident, mirrored and queued for upload before `probe_jobs` / `sync_dirty` runs (#230).
    pub(crate) fn keep_heap_draw_sources<'a>(&mut self, lists: impl Iterator<Item = &'a NativeList<B>>)
    where
        B: 'a,
    {
        if !super::switch::on(super::switch::BAKE_SOURCES) {
            return;
        }
        let mut scan = HeapDrawScan::new(self.host.memory());
        let lists: Vec<&NativeList<B>> = lists.collect();
        let started = std::time::Instant::now();
        if self.scan_in_parallel(&mut scan, &lists, bake_parallel_min()) {
            PAR_NS.fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        } else {
            for list in &lists {
                scan.visit_native_list(self, list);
            }
            SER_NS.fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
            flush_scan_counts();
            let heap_cmds = lists.iter().flat_map(|l| l.cmds.iter()).filter(|c| matches!(c, Cmd::Draw { binding: Some(_), heaps: (Some(_), _), .. } | Cmd::Dispatch { heaps: (Some(_), _), .. })).count();
            SER_CMDS.fetch_add(heap_cmds as u64, Relaxed);
        }
        self.scan_held(&mut scan);
        self.finish_heap_draw_scan(scan);
    }

    /// `BAKE_PARALLEL=N`: `lists` scanned by the texture helpers and this thread at once when they
    /// hold at least `min` heap-indexing commands: each thread takes chunks of commands into a scan
    /// of its own, merged here in thread order ([`HeapDrawScan::absorb_worker`]): the same indices
    /// and draws as the serial scan (only which command's pipeline names a heap may differ). The
    /// workers read the host only where nothing writes while they run: the records through the
    /// readability answers this thread caches first, the views through the view table's read lock,
    /// the buffers a view shows from the resource map this thread borrows for the whole part, title
    /// memory through the pool table's lock; they clone no `Rc` (a scan keeps pointers: [`ScanPart`]).
    /// False (nothing scanned): the switch off, a trace or the held-segment checks on (they read
    /// what a worker must not), too few commands, or no thread free to help.
    pub(crate) fn scan_in_parallel(&self, scan: &mut HeapDrawScan<B>, lists: &[&NativeList<B>], min: Option<usize>) -> bool {
        let Some(min) = min else { return false };
        if heap_draw_trace_spec().is_some() || held_once().is_some() || rescan_age().is_some() || scan.bufs.is_some() || scan.deps.is_some() {
            return false;
        }
        let cmds: Vec<&Cmd<B>> = lists
            .iter()
            .flat_map(|l| l.cmds.iter())
            .filter(|c| match c {
                Cmd::Draw { binding: Some(_), heaps: (Some(_), _), .. } => true,
                Cmd::Dispatch { pso, heaps: (Some(_), _), .. } => pso.binding.is_some(),
                _ => false,
            })
            .collect();
        if cmds.len() < min.max(1) {
            PAR_SMALL.fetch_add(1, Relaxed);
            return false;
        }
        // The scope the first visit opens, opened here: the workers only read it.
        if scan.since.is_none() {
            scan.since = Some(std::time::Instant::now());
            self.host.begin_mirror_scope();
        }
        // Every heap a worker may read records of, asked once in this scope: the workers then take
        // the cached answer, which writes nothing.
        let mut asked: HashSet<usize, FxBuild> = HashSet::default();
        for c in &cmds {
            let (root, heap) = match c {
                Cmd::Draw { root, heaps: (Some(h), _), .. } | Cmd::Dispatch { root, heaps: (Some(h), _), .. } => (root, h),
                _ => continue,
            };
            let tables = root.iter().flatten().filter_map(|r| match r {
                Root::Table(th, _) => Some(th),
                _ => None,
            });
            for h in std::iter::once(heap).chain(tables) {
                if asked.insert(Rc::as_ptr(h) as usize) {
                    self.host.records_readable(h);
                }
            }
        }
        let resources = self.host.resource_map();
        let threads = super::helpers::threads().max(if cfg!(test) { 4 } else { 1 });
        let outs: Vec<std::sync::Mutex<Option<WorkerScan<B>>>> = (0..threads).map(|_| std::sync::Mutex::new(None)).collect();
        let (next, slot) = (std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0));
        struct Shared<'s, B: PresentBackend + DescriptorBackend> {
            title: &'s Title<B>,
            cmds: &'s [&'s Cmd<B>],
            outs: &'s [std::sync::Mutex<Option<WorkerScan<B>>>],
            map: *const ResourceMap<B>,
            memory: std::sync::Arc<PoolTable>,
            since: Option<std::time::Instant>,
        }
        // SAFETY: while the work runs this thread runs it too and changes nothing it shares: the
        // workers read the title, the commands and the map as said above and write only their own
        // scans and slots.
        unsafe impl<B: PresentBackend + DescriptorBackend> Sync for Shared<'_, B> {}
        let shared = Shared { title: self, cmds: &cmds, outs: &outs, map: &*resources, memory: self.host.memory(), since: scan.since };
        // Guided pieces: each claim takes a share of what is left (at least `MIN_PIECE`), so the first
        // pieces are long runs of neighbouring commands (which name the same buffers and tables: a
        // worker reads each once) and the last ones short (the workers end together). 32-command
        // pieces dealt round the workers had each read what the others read (9 Dec, SA5: ~2.5x
        // the serial work per command).
        const MIN_PIECE: usize = 16;
        let share = 2 * threads;
        let (shared, next, slot) = (&shared, &next, &slot);
        let work = move || {
            let me = slot.fetch_add(1, Relaxed);
            // The pools stay mapped while this worker reads them through its windows.
            // Dropped in reverse order: the windows go before the pools are let go.
            let _pools = shared.memory.hold_pools();
            let _windows = WindowsHeld::start();
            let mut part = HeapDrawScan::new(shared.memory.clone());
            part.since = shared.since;
            part.resources = Some(shared.map);
            let total = shared.cmds.len();
            let mut at = next.load(Relaxed);
            while at < total {
                let piece = ((total - at) / share).max(MIN_PIECE).min(total - at);
                if let Err(now) = next.compare_exchange_weak(at, at + piece, Relaxed, Relaxed) {
                    at = now;
                    continue;
                }
                for c in &shared.cmds[at..at + piece] {
                    part.visit_cmd(shared.title, c);
                }
                at = next.load(Relaxed);
            }
            part.resources = None;
            flush_scan_counts();
            if let Some(out) = shared.outs.get(me) {
                *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(WorkerScan(part));
            }
        };
        if !run_parallel(&work) {
            PAR_BUSY.fetch_add(1, Relaxed);
            return false;
        }
        PAR_RAN.fetch_add(1, Relaxed);
        PAR_CMDS.fetch_add(cmds.len() as u64, Relaxed);
        drop(resources);
        for out in outs {
            if let Some(WorkerScan(part)) = out.into_inner().unwrap_or_else(|e| e.into_inner()) {
                scan.absorb_worker(part);
            }
        }
        true
    }

    /// Scans the held segments into `scan`. With `BAREMETAL_BAKE_RESCAN_AGE=N` a segment scanned
    /// within the last `N` submissions is not read again (its constant buffers are what the scan
    /// reads, and the title does not rewrite those while the GPU still has the list); the heap
    /// indices found then are fed to the ensure step again, since the heap records and textures
    /// they name do change between submissions. `=verify` also rescans and counts
    /// (`bake_skip_missed`) the indices the cached ones lack.
    pub(crate) fn scan_held(&mut self, scan: &mut HeapDrawScan<B>) {
        self.scan_held_in(scan, held_once(), rescan_age());
    }

    /// [`Self::scan_held`] in the given modes. `BAREMETAL_BAKE_HELD_ONCE` keeps a segment's
    /// result for [`HELD_ONCE_KEEP`] submissions without probing it (a held list's buffers are
    /// the title's own, written before it was recorded); it wins over the age.
    pub(crate) fn scan_held_in(&mut self, scan: &mut HeapDrawScan<B>, once: Option<bool>, age: Option<(u64, bool)>) {
        #[cfg(target_os = "macos")]
        use baremetal_metal::frame_time::{self as ft, Metric};
        #[cfg(target_os = "macos")]
        let _t = ft::Timer::new(Metric::SyncNamedScanHeld);
        let held: Vec<Rc<NativeList<B>>> = self.held.segments().cloned().collect();
        let probe = once.is_none();
        let Some((age, verify)) = once.map(|verify| (HELD_ONCE_KEEP - 1, verify)).or(age) else {
            for list in &held {
                scan.visit_native_list(self, list);
            }
            return;
        };
        let serial = self.sync_serial;
        let mut cache = std::mem::take(&mut self.held_scanned);
        // A buffer's hash once per submission, whichever segments list it.
        let mut hashed: HashMap<(u64, usize, bool), u64, FxBuild> = HashMap::default();
        let mut scratch = Vec::new();
        let (mut revalidated, mut changed) = (0u64, 0u64);
        cache.retain(|_, (w, ..)| w.strong_count() > 0);
        let mut missed_segs = 0u64;
        let (mut scanned, mut skipped, mut missed) = (0u64, 0u64, 0u64);
        let (mut races, mut twice_segs, mut twice_missed) = (0u64, 0u64, 0u64);
        for (n, list) in held.iter().enumerate() {
            // Verify only: two scans back to back, independent of the cache, tell a title writing
            // under us (they differ) from a stale cache.
            if verify && n % 16 == 0 {
                let set = |f: HeapFound<B>| -> std::collections::BTreeSet<(u64, usize)> {
                    f.iter().flat_map(|(h, ix, ..)| ix.iter().map(|&i| (h.start, i))).collect()
                };
                let (a, b) = (set(self.fresh_found(list).0), set(self.fresh_found(list).0));
                let d = a.symmetric_difference(&b).count() as u64;
                twice_segs += u64::from(d != 0);
                twice_missed += d;
            }
            let key = Rc::as_ptr(list) as usize;
            // Kept only while its table records and buffer bytes still hash as they did.
            let hit = match cache.get(&key).filter(|e| serial.saturating_sub(e.1) <= age) {
                Some(e) if !probe => {
                    if self.held_unchanged(&e.4, &e.6, &mut hashed, &mut scratch) {
                        revalidated += 1;
                        Some(&e.2)
                    } else {
                        changed += 1;
                        None
                    }
                }
                Some(e) => (self.probe_fp(list) == e.3).then_some(&e.2),
                None => None,
            };
            if let Some(found) = hit {
                skipped += 1;
                scan.absorb(self, found);
                if verify {
                    let (fresh, _, fresh_bufs, _) = self.fresh_found(list);
                    let mut seg_missed = 0u64;
                    for (heap, indices, ..) in &fresh {
                        for &i in indices {
                            let known = found.iter().any(|f| f.0.start == heap.start && f.1.contains(&i));
                            let seen = |p: &ScanPart<B>| p.seen_indices.contains(heap.start, i);
                            seg_missed += u64::from(!known && !seen(&scan.draws) && !seen(&scan.dispatches));
                        }
                    }
                    if seg_missed != 0 {
                        missed += seg_missed;
                        missed_segs += 1;
                        let entry = cache.get_mut(&key).expect("hit came from the cache");
                        entry.5 += 1;
                        let (race, settled) = self.held_race(&entry.4, &fresh_bufs, &hashed, &mut scratch);
                        races += u64::from(race);
                        self.warn_held_miss(list, seg_missed, serial - entry.1, entry.5, &entry.4, &fresh_bufs, race, settled);
                    }
                }
                continue;
            }
            scanned += 1;
            let (found, fp, bufs, deps) = self.fresh_found(list);
            scan.absorb(self, &found);
            cache.insert(key, (Rc::downgrade(list), serial, found, fp, bufs, 0, deps));
        }
        self.held_scanned = cache;
        #[cfg(target_os = "macos")]
        {
            ft::count(Metric::BakeHeldScanned, scanned);
            ft::count(Metric::BakeHeldSkipped, skipped);
            ft::count(Metric::BakeHeldRevalidated, revalidated);
            ft::count(Metric::BakeHeldChanged, changed);
            ft::count(Metric::BakeSkipMissed, missed);
            ft::count(Metric::BakeHeldMissedSegs, missed_segs);
            ft::count(Metric::BakeHeldRace, races);
            ft::count(Metric::BakeHeldTwiceDiffers, twice_segs);
            ft::count(Metric::BakeHeldTwiceMissed, twice_missed);
        }
        if missed != 0 {
            tracing::warn!(missed, "BAREMETAL_BAKE_RESCAN_AGE or BAREMETAL_BAKE_HELD_ONCE: a skipped held segment would have missed textures");
        }
    }

    /// What one segment's draws name, scanned on its own.
    fn fresh_found(&self, list: &NativeList<B>) -> (HeapFound<B>, u64, Vec<BufRec>, HeldDeps<B>) {
        let mut sub = HeapDrawScan::new(self.host.memory());
        sub.bufs = Some(Vec::new());
        sub.deps = Some(HeldDeps { records: Vec::new(), words: Vec::new() });
        // The caller's scan opens the mirror scope when it absorbs this.
        sub.since = Some(std::time::Instant::now());
        sub.visit_native_list(self, list);
        let fp = sub.fp.get();
        let deps = sub.deps.take().expect("set above");
        // SAFETY: `list` keeps the heaps and the bindings' names alive.
        let rc = |(heap, indices, name, draws): (*const NativeHeap<B>, Vec<usize>, *const str, u64)| unsafe {
            (heap_rc(heap), indices, name_rc(name), draws)
        };
        let mut found: HeapFound<B> = std::mem::take(&mut sub.draws.by_heap).into_values().map(rc).collect();
        found.extend(std::mem::take(&mut sub.dispatches.by_heap).into_values().map(rc));
        (found, fp, sub.bufs.take().unwrap_or_default(), deps)
    }

    /// Whether everything a segment's scan read still reads the same: its buffers' bytes (hashed
    /// once per submission in `hashed`), the table records and the texture-index words. Those and
    /// the list's own roots are all a scan depends on.
    fn held_unchanged(
        &self,
        bufs: &[BufRec],
        deps: &HeldDeps<B>,
        hashed: &mut HashMap<(u64, usize, bool), u64, FxBuild>,
        scratch: &mut Vec<u8>,
    ) -> bool {
        let memory = self.host.memory();
        for (heap, at, end, hash) in &deps.records {
            let records: Vec<[u8; 12]> = (*at..*end).map(|e| self.host.entry_record(heap, e)).collect();
            if hash_records(records.iter()) != *hash {
                return false;
            }
        }
        for &(addr, was) in &deps.words {
            let mut word = [0; 4];
            if read_title_bytes(&memory, addr, &mut word).then_some(word) != was {
                return false;
            }
        }
        bufs.iter().all(|b| {
            *hashed
                .entry((b.addr, b.len, b.fallback))
                .or_insert_with(|| read_buffer(&memory, scratch, b.addr, b.len, b.fallback, true).1)
                == b.hash
        })
    }

    /// `verify` only: whether a buffer that differs from the cache had read equal to it in
    /// `held_unchanged` (`hashed`, one read per submission) yet differs in the fresh scan, so it
    /// changed between the two reads; and whether a third read, taken now, matches the fresh one.
    fn held_race(&self, cached: &[BufRec], fresh: &[BufRec], hashed: &HashMap<(u64, usize, bool), u64, FxBuild>, scratch: &mut Vec<u8>) -> (bool, bool) {
        let memory = self.host.memory();
        let (mut race, mut settled) = (false, true);
        for f in fresh {
            let Some(old) = cached.iter().find(|c| c.addr == f.addr && c.len == f.len).filter(|c| c.hash != f.hash) else { continue };
            race |= hashed.get(&(f.addr, f.len, f.fallback)) == Some(&old.hash);
            settled &= read_buffer(&memory, scratch, f.addr, f.len, f.fallback, true).1 == f.hash;
        }
        (race, settled)
    }

    /// `verify` only: why a cached segment scan lacked `missed` indices, rate limited.
    /// A held segment is built once per submission and run once, so it has no execute count: it
    /// waits on fences or memory values, and `age` is how many submissions it has waited.
    fn warn_held_miss(&self, list: &NativeList<B>, missed: u64, age: u64, misses: u32, cached: &[BufRec], fresh: &[BufRec], race: bool, settled: bool) {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Relaxed);
        if n >= 64 && !n.is_power_of_two() {
            return;
        }
        let draws = list.cmds.iter().filter(|c| matches!(c, Cmd::Draw { binding: Some(_), heaps: (Some(_), _), .. })).count();
        let indirect = list.cmds.iter().filter(|c| matches!(c, Cmd::Draw { indirect: Some(_), .. })).count();
        let diff: Vec<String> = fresh
            .iter()
            .filter_map(|f| {
                let old = cached.iter().find(|c| c.addr == f.addr && c.len == f.len);
                (old.is_none_or(|c| c.hash != f.hash)).then(|| {
                    format!(
                        "{:#x}+{} {} pool={} {}",
                        f.addr,
                        f.len,
                        f.src,
                        f.pool.map_or("none".into(), |p| p.to_string()),
                        old.map_or("new".into(), |c| format!("{:016x}->{:016x}", c.hash, f.hash))
                    )
                })
            })
            .collect();
        tracing::warn!(
            missed,
            submissions_since_scan = age,
            segment_misses = misses,
            cmds = list.cmds.len(),
            heap_draws = draws,
            indirect_draws = indirect,
            buffers = fresh.len(),
            changed_buffers = diff.len(),
            race,
            rehash_matches_fresh = settled,
            changed = ?diff.iter().take(6).collect::<Vec<_>>(),
            n = n + 1,
            "BAREMETAL_BAKE_HELD_ONCE=verify: a held segment's cached scan lacked textures; its buffers changed"
        );
    }

    /// The hash of what [`Self::fresh_found`] would read, without searching it for indices.
    fn probe_fp(&self, list: &NativeList<B>) -> u64 {
        let mut sub = HeapDrawScan::new(self.host.memory());
        sub.since = Some(std::time::Instant::now());
        sub.probe_only = true;
        sub.visit_native_list(self, list);
        sub.fp.get()
    }

    /// Ensures each texture named by `indices` in `heap` is on the host, mirrored at its current
    /// record and resource version, and marked heap-read. Counted in [`BAKE`].
    #[cfg(test)]
    pub(crate) fn heap_draw_sources(
        &mut self,
        heap: &Rc<NativeHeap<B>>,
        indices: &[usize],
        pipeline: &str,
    ) -> Sources {
        self.ensure_sources_in(heap, indices, pipeline, 1, Work::Draws, None)
    }

    fn ensure_heap_draw_sources(
        &mut self,
        heap: &Rc<NativeHeap<B>>,
        indices: &[usize],
        pipeline: &str,
        draws: u64,
        work: Work,
    ) -> Sources {
        self.ensure_sources_in(heap, indices, pipeline, draws, work, ensure_memo_mode())
    }

    /// [`Self::ensure_heap_draw_sources`] with the memo mode (`BAREMETAL_ENSURE_MEMO`).
    pub(crate) fn ensure_sources_in(
        &mut self,
        heap: &Rc<NativeHeap<B>>,
        indices: &[usize],
        pipeline: &str,
        draws: u64,
        work: Work,
        memo: Option<bool>,
    ) -> Sources {
        let mut found = Sources::default();
        let bake = work.counters();
        let before = bake[0].fetch_add(draws.max(1), Relaxed);
        let after = before + draws.max(1);
        let mut memo_missed = 0u64;
        if self.ensure_memo.len() > 1 << 16 {
            self.ensure_memo.clear();
        }
        for &index in indices {
            // The full pass below ends with the texture shown and nothing queued, and stamps it
            // heap-read: while the stamp is [`MEMO_KEEP`] old and nothing it read changed, a
            // repeat of the pass changes nothing.
            let mut memoed = false;
            if memo.is_some() {
                let record = self.host.entry_record(heap, index);
                memoed = self.ensure_memo.get(&(heap.start, index)).is_some_and(|m| {
                    m.record == record
                        && self.sync_serial.saturating_sub(m.serial) < MEMO_KEEP
                        && m.shown.is_none_or(|(key, version)| {
                            heap.shows_at(index) == Some(key)
                                && self.host.resource_version(key) == version
                                && self.host.mirror_carries(heap, index, &record, key, version)
                        })
                });
                if memoed && memo == Some(false) {
                    found.memo_hits += 1;
                    found.textures += usize::from(self.ensure_memo[&(heap.start, index)].shown.is_some());
                    continue;
                }
            }
            // No "no texture" memo: that answer also depends on the object behind the record, which
            // can turn into a texture with the record unchanged.
            let Some((key, placed)) = self.host.entry_texture(heap, index) else {
                memo_missed += u64::from(memoed);
                if memo.is_some() {
                    self.ensure_memo.remove(&(heap.start, index));
                }
                continue;
            };
            found.textures += 1;
            let (record, mir) = self.host.entry_mirror_status(heap, index, Some(key));
            let mut would_change = false;
            let shown = heap.shows_at(index) == Some(key)
                && self.host.texture_at(key).is_some()
                && mir == "mir=ok";
            if !shown {
                would_change = true;
                found.null += 1;
                let covered = self.host.is_covered(key);
                let evicted = self.host.is_evicted(key);
                self.make_for_heap_read(key, placed);
                let now = self.host.mirror_index(heap, index) && heap.shows_at(index) == Some(key);
                found.made += usize::from(now);
                found.still_null += usize::from(!now);
                let n = bake[2].fetch_add(1, Relaxed);
                if work == Work::Marks && (n < 64 || n.is_power_of_two()) {
                    tracing::warn!(
                        index,
                        key = format!("{key:#x}"),
                        placed = placed.is_some(),
                        covered,
                        evicted,
                        mir,
                        shown_now = now,
                        null_sources = n + 1,
                        "a shader read a heap entry that showed no texture (read mark): made again for the next submission"
                    );
                } else if work == Work::Dispatches && (n < 64 || n.is_power_of_two()) {
                    tracing::warn!(
                        pipeline,
                        index,
                        key = format!("{key:#x}"),
                        placed = placed.is_some(),
                        covered,
                        evicted,
                        mir,
                        shown_now = now,
                        null_sources = n + 1,
                        "a heap-indexed dispatch names a texture its entry did not show: made again before the dispatch"
                    );
                } else if n < 64 || n.is_power_of_two() {
                    tracing::warn!(
                        pipeline,
                        index,
                        key = format!("{key:#x}"),
                        placed = placed.is_some(),
                        covered,
                        evicted,
                        mir,
                        shown_now = now,
                        null_sources = n + 1,
                        "a heap-indexed draw names a texture its entry did not show: made again before the draw"
                    );
                }
            }
            let owner = self.owner_of(key);
            let owner = self.sharing_object(owner).unwrap_or(owner);
            let stamp = self.sync_serial.saturating_add(1);
            self.heap_read.insert(owner, stamp);
            self.heap_read.insert(key, stamp);
            let serial = self.budget.serial.saturating_add(1);
            let mut queue_upload = false;
            if let Some(t) = self.textures.get_mut(&owner) {
                t.used = serial;
                t.diag_read = serial; // LOCAL DIAG
                let is_depth = t.info.desc().is_some_and(|d| d.format.is_depth());
                if t.uploads == 0 && !t.info.render_target() && !t.gpu_written && !is_depth {
                    queue_upload = true;
                    found.not_uploaded += 1;
                    let n = bake[3].fetch_add(1, Relaxed);
                    if n < 64 || n.is_power_of_two() {
                        tracing::warn!(
                            pipeline,
                            index,
                            key = format!("{key:#x}"),
                            not_uploaded = n + 1,
                            "a heap-indexed draw names a texture not uploaded yet: its submission uploads it before the draw runs"
                        );
                    }
                }
            }
            if queue_upload {
                would_change = true;
                self.unloaded.insert(owner);
            }
            if memo.is_some() {
                let version = self.host.resource_version(key);
                let stored = !queue_upload
                    && heap.shows_at(index) == Some(key)
                    && self.host.texture_at(key).is_some()
                    && self.host.mirror_carries(heap, index, &record, key, version);
                if stored {
                    let serial = self.sync_serial;
                    self.ensure_memo.insert((heap.start, index), EnsureMemo { record, shown: Some((key, version)), serial });
                } else {
                    self.ensure_memo.remove(&(heap.start, index));
                }
            }
            if memoed {
                found.memo_hits += 1;
                memo_missed += u64::from(would_change);
            }
        }
        #[cfg(target_os = "macos")]
        {
            use baremetal_metal::frame_time::{self as ft, Metric};
            ft::count(Metric::BakeMemoHits, found.memo_hits as u64);
            ft::count(Metric::BakeMemoMissed, memo_missed);
        }
        if memo_missed != 0 {
            tracing::warn!(memo_missed, pipeline, "BAREMETAL_ENSURE_MEMO: a memoed entry would have been changed");
        }
        bake[1].fetch_add(found.textures as u64, Relaxed);
        bake[4].fetch_add(found.made as u64, Relaxed);
        bake[5].fetch_add(found.still_null as u64, Relaxed);
        // Log when `BAKE[0]` crosses a power-of-two threshold >= 64.
        let crossed = after >= 64
            && (before < 64 || before.leading_zeros() != after.leading_zeros());
        if crossed {
            let [d, t, n, u, m, s] = std::array::from_fn::<u64, 6, _>(|i| bake[i].load(Relaxed));
            let ms = BAKE_NS.load(Relaxed) / 1_000_000;
            if work == Work::Marks {
                tracing::info!(
                    takes = d,
                    textures = t,
                    null = n,
                    not_uploaded = u,
                    made_again = m,
                    still_null = s,
                    "entries shaders marked as read that showed no texture, and the textures they name"
                );
                return found;
            }
            if work == Work::Dispatches {
                tracing::info!(
                    dispatches = d,
                    textures = t,
                    null = n,
                    not_uploaded = u,
                    made_again = m,
                    still_null = s,
                    ms,
                    "heap-indexed dispatches and the textures their constants name that no draw named first"
                );
                return found;
            }
            tracing::info!(
                draws = d,
                textures = t,
                null = n,
                not_uploaded = u,
                made_again = m,
                still_null = s,
                ms,
                par_ran = PAR_RAN.load(Relaxed),
                par_small = PAR_SMALL.load(Relaxed),
                par_busy = PAR_BUSY.load(Relaxed),
                par_cmds = PAR_CMDS.load(Relaxed),
                par_ms = PAR_NS.load(Relaxed) / 1_000_000,
                ser_cmds = SER_CMDS.load(Relaxed),
                ser_ms = SER_NS.load(Relaxed) / 1_000_000,
                buf_reads = BUF_READS.load(Relaxed),
                buf_words = BUF_WORDS.load(Relaxed),
                table_spans = TABLE_SPANS.load(Relaxed),
                "heap-indexed draws and the textures their constants name (BAREMETAL_BAKE_SOURCES)"
            );
        }
        found
    }

    /// Texture `key` (a placed description at `placed`'s address, or a resource object) on the
    /// host again for a heap-indexed read: a covered copy is placed again (the title still reads
    /// it, so the placement that covered it does not cover it again), an evicted or pending one
    /// made.
    fn make_for_heap_read(&mut self, key: usize, placed: Option<(u64, [u32; 14])>) {
        if self.host.is_covered(key) {
            self.host.placed_again(key);
            self.covered_history.revived(key);
        }
        match placed {
            Some((address, res)) if !self.host.knows(key) || self.host.texture_at(key).is_none() => {
                let Some(info) = crate::resource::placed_info(address, &res) else {
                    if self.pending.contains_key(&key) {
                        self.realize(key);
                    }
                    return;
                };
                let Some((pool, _)) = self.host.memory().resolve(address, 1) else {
                    if self.pending.contains_key(&key) {
                        self.realize(key);
                    }
                    return;
                };
                // Released with its pool like any placement, unless another owns the address now
                // (then it goes as a covered copy once no heap-indexed draw names it).
                let owner = *self.placed.entry(address).or_insert((key, pool.id));
                self.placed_reach = self.placed_reach.max(info.size as u64);
                if owner.0 != key {
                    self.covered.insert(key, owner.0);
                }
                if !self.alias_placed(address, key, &info) {
                    if !self.textures.contains_key(&key) && !self.copies_of.contains_key(&key) {
                        self.texture_created(key, info);
                    }
                    self.realize(key);
                }
            }
            Some(_) => {}
            None => {
                self.realize(key);
            }
        }
    }

    fn trace_table_texture_index(
        &self,
        phase: &str,
        b: &Binding,
        heap: &NativeHeap<B>,
        (stage, source): (&str, StageTextureIndex),
        (address, index): (u64, usize),
        draw_record: Option<u64>,
    ) {
        let key = self.host.entry_texture(heap, index).map(|(key, _)| key);
        let (record, mirror) = self.host.entry_mirror_status(heap, index, key);
        let shown = heap.shows_at(index);
        let bad = mirror != "mir=ok" || key != shown || key.is_none();
        // Keep some healthy references and some misses from each stage at each phase.
        static LOGGED: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
        let bucket = usize::from(phase == "after_encode") * 4
            + usize::from(stage == "pixel") * 2 + usize::from(bad);
        if LOGGED[bucket].fetch_add(1, Relaxed) >= 64 {
            return;
        }
        let view_mip = match crate::descriptor::view_record(record) {
            Some(View::Shader(_, Some(d))) if d[1] == 4 => Some((d[4], d[5])),
            Some(View::Placed(false, _, d)) if d[1] == 4 => Some((d[4], d[5])),
            _ => None,
        };
        let tracked = key.and_then(|key| {
            let owner = self.owner_of(key);
            self.textures.get(&self.sharing_object(owner).unwrap_or(owner))
        });
        tracing::info!(
            phase, frame = crate::frame::current(), pipeline = %b.name, stage, ?source,
            ?draw_record, address = format_args!("{address:#x}"), heap = format_args!("{:#x}", heap.start),
            index, ?key, ?record, mirror, ?shown,
            covered = key.is_some_and(|key| self.host.is_covered(key)),
            generation = tracked.map(|t| t.serial), uploads = tracked.map(|t| t.uploads),
            uploaded_mips = tracked.map(|t| t.uploaded_mips), dropped = tracked.map(|t| t.dropped),
            size = ?tracked.map(|t| (t.info.width, t.info.height)), ?view_mip,
            "table texture index"
        );
    }

    /// `BAREMETAL_TRACE_HEAP_DRAWS=<hash>[,<hash>...][,+all]` (diagnostics, off by default):
    /// inspects the heap indices a draw's root constants, root constant buffers, bound-table
    /// constant buffers and small parameter SRV buffers name right after `NativeHost::execute`
    /// mirrors and encodes the submission (#230).
    pub(crate) fn trace_heap_draws(&self, executed: &[Vec<Rc<NativeList<B>>>]) {
        let Some((hashes, scan_all)) = heap_draw_trace_spec() else { return };
        let frame = crate::frame::current();
        let memory = self.host.memory();
        let mut frame_counts = [0u64; 8];
        let mut buf = Vec::new();
        for lists in executed {
            for list in lists {
                for cmd in &list.cmds {
                    let Cmd::Draw { binding: Some(b), root, heaps: (Some(heap), _), indirect, .. } = cmd else {
                        continue;
                    };
                    let named = hashes.iter().any(|h| b.name.contains(h.as_str()));
                    if named && frame.is_multiple_of(17) {
                        let roots = root.iter().enumerate().filter_map(|(i, r)| Some((i, r.as_ref()?)));
                        for source in texture_index_sources(b) {
                            for address in texture_index_addresses(&self.host, None, &memory, source.1, roots.clone(), None) {
                                let mut word = [0; 4];
                                if read_title_bytes(&memory, address, &mut word) {
                                    self.trace_table_texture_index(
                                        "after_encode", b, heap, source, (address, texture_index(word)), *indirect,
                                    );
                                }
                            }
                        }
                    }
                    let heap_reads = is_heap_draw(b);
                    let log_named = named && should_log_named_draw(&b.name, frame);
                    let log_scan = *scan_all && heap_reads && frame.is_multiple_of(15);
                    if !log_named && !log_scan {
                        continue;
                    }
                    let mut cbvs = Vec::new();
                    let mut words: Vec<(String, usize, bool)> = Vec::new();
                    let push_cbv_word = |words: &mut Vec<(String, usize, bool)>,
                                         prefix: &str,
                                         off: usize,
                                         w: u32,
                                         is_mat: bool| {
                        if w > 0 && (w as usize) < heap.count {
                            words.push((format!("{prefix}+{off:x}"), w as usize, is_mat));
                        }
                    };
                    for (slot, r) in root.iter().enumerate() {
                        let Some(r) = r else { continue };
                        match r {
                            Root::Constants(c) => {
                                for (i, &w) in c.iter().enumerate() {
                                    push_cbv_word(&mut words, &format!("rc{slot}"), i * 4, w, false);
                                }
                            }
                            Root::View(a) if *a != 0 && is_root_cbv(b, slot) => {
                                buf.resize(CBV_BYTES, 0);
                                let n = if read_title_bytes(&memory, *a, &mut buf) {
                                    CBV_BYTES
                                } else if read_title_bytes(&memory, *a, &mut buf[..256]) {
                                    256
                                } else {
                                    0
                                };
                                if log_named {
                                    cbvs.push(format!("rv{slot}@{a:#x}+{n}"));
                                }
                                for (i, c) in buf[..n].as_chunks::<4>().0.iter().enumerate() {
                                    let w = u32::from_le_bytes(*c);
                                    push_cbv_word(&mut words, &format!("rv{slot}"), i * 4, w, false);
                                }
                            }
                            Root::Table(th, at) if th.kind == HeapKind::Resource => {
                                let end = table_span_end(b, slot, *at, th);
                                for e in *at..end {
                                    let k = e - *at;
                                    if log_named && Rc::ptr_eq(th, heap) && self.host.entry_texture(heap, e).is_some() {
                                        words.push((format!("tbl{slot}.{k}"), e, false));
                                    }
                                    let (rec, _) = self.host.entry_mirror_status(th, e, None);
                                    if let Some(View::Constant(cb_addr, cb_size)) =
                                        crate::descriptor::view_record(rec)
                                        && cb_addr != 0
                                        && cb_size != 0
                                    {
                                        let len = (cb_size as usize).min(CBV_BYTES);
                                        buf.resize(len, 0);
                                        let ok = read_title_bytes(&memory, cb_addr, &mut buf[..len]);
                                        if log_named {
                                            cbvs.push(format!("t{slot}.{k}@{cb_addr:#x}+{cb_size}(rd={ok})"));
                                        }
                                        if ok {
                                            let is_mat = cb_size == 480 || (slot == 1 && k == 10);
                                            for (i, c) in buf[..len].as_chunks::<4>().0.iter().enumerate() {
                                                let w = u32::from_le_bytes(*c);
                                                push_cbv_word(
                                                    &mut words,
                                                    &format!("t{slot}.{k}"),
                                                    i * 4,
                                                    w,
                                                    is_mat,
                                                );
                                            }
                                        }
                                    } else if is_ps_bounded_table_sbuf(b, slot, k)
                                        && let Some((sb_addr, sb_size)) = self.host.entry_buffer(th, e)
                                        && (sb_size as usize) <= SBUF_BYTES
                                    {
                                        let len = sb_size as usize;
                                        buf.resize(len, 0);
                                        let ok = read_title_bytes(&memory, sb_addr, &mut buf[..len]);
                                        if log_named {
                                            cbvs.push(format!("sbuf{slot}.{k}@{sb_addr:#x}+{sb_size}(rd={ok})"));
                                        }
                                        if ok {
                                            for (i, c) in buf[..len].as_chunks::<4>().0.iter().enumerate() {
                                                let w = u32::from_le_bytes(*c);
                                                push_cbv_word(&mut words, &format!("sbuf{slot}.{k}"), i * 4, w, true);
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    let mut tex_items = Vec::new();
                    let mut non_tex_mat = Vec::new();
                    let mut seen_idx = HashSet::new();
                    for (src, idx, is_mat) in words {
                        if let Some((key, placed)) = self.host.entry_texture(heap, idx) {
                            if !seen_idx.insert(idx) && !log_named {
                                continue;
                            }
                            let (_, mir) = self.host.entry_mirror_status(heap, idx, Some(key));
                            let shown_at = heap.shows_at(idx);
                            let shown_ok = shown_at == Some(key) && self.host.texture_at(key).is_some();
                            let cov = self.host.is_covered(key);
                            let ev = self.host.is_evicted(key);
                            let owner = self.owner_of(key);
                            let owner = self.sharing_object(owner).unwrap_or(owner);
                            let tr = self.textures.get(&owner);
                            let up = tr.map_or(0, |t| t.uploads);
                            let unl = self.unloaded.contains(&owner);
                            let gpu_wr = tr.is_some_and(|t| {
                                t.gpu_written
                                    || t.info.render_target()
                                    || t.info.desc().is_some_and(|d| d.format.is_depth())
                            });
                            let mem_gpu_wr = placed.is_some_and(|(pa, _)| {
                                self.at_memory.get(&(pa as usize)).is_some_and(|ks| {
                                    ks.iter().any(|&ok| {
                                        ok != owner
                                            && self.textures.get(&ok).is_some_and(|ot| {
                                                ot.gpu_written || ot.info.render_target()
                                            })
                                    })
                                })
                            });
                            let bad = !shown_ok || mir != "mir=ok" || (up == 0 && !gpu_wr) || mem_gpu_wr;
                            if log_scan {
                                frame_counts[0] += 1;
                                frame_counts[1] += u64::from(bad);
                                frame_counts[2] += u64::from(!shown_ok && !cov && !ev && mir == "mir=none");
                                frame_counts[3] += u64::from(
                                    mir == "mir=rec_stale" || mir == "mir=ver_stale" || mir == "mir=pending",
                                );
                                frame_counts[4] += u64::from(cov);
                                frame_counts[5] += u64::from(ev);
                                frame_counts[6] += u64::from(up == 0 && !gpu_wr);
                                frame_counts[7] += u64::from(mem_gpu_wr);
                                SCAN_TOTAL[0].fetch_add(1, Relaxed);
                                if bad {
                                    let b_n = SCAN_TOTAL[1].fetch_add(1, Relaxed);
                                    if b_n < 96 || b_n.is_power_of_two() {
                                        tracing::info!(
                                            frame,
                                            pipeline = %b.name,
                                            %src,
                                            idx,
                                            key = format!("{key:#x}"),
                                            placed = placed.is_some(),
                                            shown = ?shown_at.map(|k| format!("{k:#x}")),
                                            shown_ok,
                                            mir,
                                            cov,
                                            ev,
                                            up,
                                            unl,
                                            gpu_wr,
                                            mem_gpu_wr,
                                            bad_n = b_n + 1,
                                            "heap draw scan: bad texture entry"
                                        );
                                    }
                                }
                            }
                            if log_named {
                                let desc = tr.map_or_else(
                                    || "untracked".to_owned(),
                                    |t| {
                                        format!(
                                            "f{} {}x{}m{}",
                                            t.info.format,
                                            t.info.width,
                                            t.info.height,
                                            t.info.layout.desc.mips
                                        )
                                    },
                                );
                                tex_items.push(format!(
                                    "{src}->{idx}(k={key:#x},pl={},sh={shown_ok},{mir},cov={cov},ev={ev},up={up},unl={unl},gw={gpu_wr},mgw={mem_gpu_wr},{desc})",
                                    placed.is_some()
                                ));
                            }
                        } else if log_named && is_mat {
                            let (rec, _) = self.host.entry_mirror_status(heap, idx, None);
                            let kind = if rec == [0; 12] {
                                "zero"
                            } else if &rec[..4] == b"vVIE" {
                                match crate::descriptor::view_record(rec) {
                                    None => "stale_vvie",
                                    Some(View::Shader(0, _)) => "null_srv",
                                    Some(View::Constant(..)) => "cbv",
                                    Some(_) => "buf_or_uav",
                                }
                            } else {
                                "raw"
                            };
                            if kind != "cbv" && kind != "buf_or_uav" && non_tex_mat.len() < 16 {
                                non_tex_mat.push(format!("{src}->{idx}:{kind}"));
                            }
                        }
                    }
                    if log_named {
                        tracing::info!(
                            frame,
                            pipeline = %b.name,
                            vs_heap = b.heap,
                            ps_unbounded = ?b.ps_heap_access.as_ref().map(|a| a.unbounded),
                            ps_bounded = ?b.ps_heap_access.as_ref().map(|a| &a.bounded),
                            tbl_entries = ?b.table_entries,
                            ps_tbl_entries = ?b.ps.as_ref().map(|p| &p.table_entries),
                            ?cbvs,
                            tex_count = tex_items.len(),
                            ?tex_items,
                            ?non_tex_mat,
                            "heap draw trace (#230)"
                        );
                    }
                }
            }
        }
        if frame_counts[0] > 0 {
            tracing::info!(
                frame,
                tex_refs = frame_counts[0],
                bad = frame_counts[1],
                unmirrored = frame_counts[2],
                mir_stale = frame_counts[3],
                covered = frame_counts[4],
                evicted = frame_counts[5],
                not_uploaded = frame_counts[6],
                mem_gpu_wr = frame_counts[7],
                "heap draw scan summary (#230)"
            );
        }
    }
}

static SCAN_TOTAL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn tracing_heap_draws() -> bool {
    heap_draw_trace_spec().is_some()
}

fn heap_draw_trace_spec() -> Option<&'static (Vec<String>, bool)> {
    static SPEC: std::sync::OnceLock<Option<(Vec<String>, bool)>> = std::sync::OnceLock::new();
    SPEC.get_or_init(|| {
        let raw = std::env::var("BAREMETAL_TRACE_HEAP_DRAWS").ok()?;
        let mut scan_all = false;
        let mut hashes = Vec::new();
        for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if part == "+all" || part == "all" || part == "1" {
                scan_all = true;
            } else {
                hashes.push(part.to_ascii_lowercase());
            }
        }
        (!hashes.is_empty() || scan_all).then_some((hashes, scan_all))
    })
    .as_ref()
}

fn should_log_named_draw(name: &str, frame: u64) -> bool {
    static STATE: std::sync::Mutex<Option<HashMap<String, (Option<u64>, u8, u32)>>> =
        std::sync::Mutex::new(None);
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_default();
    let entry = map.entry(name.to_owned()).or_insert((None, 0, 0));
    if entry.0 != Some(frame) {
        if entry.1 < 4 || frame.is_multiple_of(10) {
            entry.0 = Some(frame);
            entry.1 = entry.1.saturating_add(1);
            entry.2 = 1;
            return true;
        }
        return false;
    }
    if entry.2 < 24 {
        entry.2 += 1;
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The span's mask answers as the list of bounded accesses does for every offset inside the
    /// span, below 64 and past it (#345: the bake scan asks it of most of a table's records).
    #[test]
    fn the_sbuf_mask_answers_as_the_bounded_accesses_do() {
        let table = |slot, offset, writes| StageHeapElem::Table { slot, offset, writes };
        let bounded = vec![
            table(0, 3, false),
            table(0, 4, true),
            table(0, 63, false),
            table(0, 64, false),
            table(0, 90, false),
            table(1, 5, false),
            StageHeapElem::Fixed { index: 7, writes: false },
            StageHeapElem::Pairs { writes: false },
        ];
        let b = Binding {
            ps_heap_access: Some(crate::native::list::StageHeapAccess { unbounded: true, unbounded_writes: false, bounded }),
            ..Default::default()
        };
        for slot in 0..3 {
            for span in [16, 64, 100] {
                let mask = ps_sbuf_mask_for_slot(&b, slot, span);
                for k in 0..span {
                    assert_eq!(is_sbuf_offset(&b, slot, k, mask), is_ps_bounded_table_sbuf(&b, slot, k), "slot {slot} span {span} offset {k}");
                }
            }
        }
        assert!(is_sbuf_offset(&b, 0, 90, ps_sbuf_mask_for_slot(&b, 0, 100)));
        assert!(!is_sbuf_offset(&b, 0, 4, ps_sbuf_mask_for_slot(&b, 0, 16)), "a written table entry is not a parameter buffer");
    }
}
