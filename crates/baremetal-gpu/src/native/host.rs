//! The native host: what `host.rs` is for D3D12, over any [`GraphicsBackend`].
//!
//! One thread drives it (backends hold Objective-C objects). Queues, fences, pipelines, descriptor
//! heaps and textures are made here; title lists are [`NativeList`]s; [`NativeHost::execute`] turns
//! lists into passes and submits them without waiting. Title memory is wrapped lazily, one buffer
//! per pool (see [`super::memory`]); nothing is copied to or from it.

use super::addr::{self, Mapping, Pages, Pairs};
use super::descriptors::{Decoded, Res, decode, typed_buffer};
use super::list::{
    Binding, Cmd, ComputePso, NativeHeap, NativeList, Root, StageHeapAccess, StageHeapElem, Targets, TitleView,
};
use super::memory::PoolTable;
use std::cell::{Cell, RefCell};
use baremetal_core::fast_hash::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use baremetal_backend::backend::{
    Dispatch, HeapAccess, HeapRange, Heaps, RootArgs, STAGE_FIRST, STAGE_FRAGMENT,
};
use baremetal_backend::resources::*;

/// What a table entry names, for `BAREMETAL_TRACE_IC` ([`NativeHost::entry_view`]).
#[derive(Clone, Debug)]
pub enum EntryView {
    /// A buffer view: its first element's title address, its bytes, the bytes of an element and
    /// its typed format (none for raw and structured views).
    Buffer { addr: u64, size: u32, element: u32, format: Option<Format> },
    /// A texture view of this resource.
    Image(usize),
}
use super::twin::{self, Twin};
#[cfg(target_os = "macos")]
use baremetal_metal::frame_time::{self, Metric, Timer};

#[cfg(test)]
thread_local! {
    /// Signature walks to compare or build direct title wraps, for tests.
    pub(crate) static SIGNATURES: Cell<u64> = const { Cell::new(0) };
    /// Views [`NativeHost::follow_title_pages`] tested, for tests.
    pub(crate) static FOLLOW_VISITS: Cell<u64> = const { Cell::new(0) };
    /// Entries [`NativeHost::follow_title_pages`] mirrored again, for tests.
    pub(crate) static FOLLOW_MIRRORED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// Pair lookups [`NativeHost::root_view`] made, for tests.
    pub(crate) static ROOT_VIEWS: Cell<u64> = const { Cell::new(0) };
}

/// Buffers over ranges of the title's own addresses, by `(start, end)`: the signature of the
/// mappings they were made over, the pool-table generation last verified against, when they were
/// last used, and the buffer.
type TitleAliases<Buf> = RefCell<HashMap<(u64, u64), (u64, u64, u64, Rc<Buf>)>>;

/// Count of live or pending tracked no-copy `own_buffer` wraps across hosts: lets `Memory::drop`
/// skip locking `TITLE` when no host-memory buffer has been wrapped for the GPU.
static OWN_WRAPS_LIVE: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_os = "macos")]
pub(crate) fn has_live_own_wraps() -> bool {
    OWN_WRAPS_LIVE.load(Ordering::Acquire) != 0
}

/// RAII balance token for [`OWN_WRAPS_LIVE`].
struct OwnWrapGuard;

impl OwnWrapGuard {
    fn new() -> Self {
        OWN_WRAPS_LIVE.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for OwnWrapGuard {
    fn drop(&mut self) {
        OWN_WRAPS_LIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A tracked no-copy wrap of a host-memory buffer (`own_buffer`).
struct OwnWrap<Buf> {
    buf: Rc<Buf>,
    /// Flips to `true` once the backend and all command buffers, views, and heaps have dropped `buf`.
    released: Arc<AtomicBool>,
    guard: OwnWrapGuard,
}

/// A registered host-memory buffer (`register_own_buffer`): its exclusive end and lazy wrap.
struct OwnBuffer<Buf> {
    stop: u64,
    wrap: Option<OwnWrap<Buf>>,
}

/// A released host-memory buffer wrap whose backing pages must stay mapped until the backend sets
/// `released` and all work submitted before `mark` has finished.
struct PendingOwnWrap {
    #[cfg(target_os = "macos")]
    start: u64,
    #[cfg(target_os = "macos")]
    stop: u64,
    released: Arc<AtomicBool>,
    mark: Option<u64>,
    _guard: OwnWrapGuard,
}

/// A dropping host-memory allocation held until every overlapping no-copy wrap has finished.
#[cfg(target_os = "macos")]
struct HeldMemory {
    memory: crate::resource::RawMemory,
    pool_mark: Option<u64>,
    waits: Vec<(Arc<AtomicBool>, Option<u64>)>,
}

#[cfg(target_os = "macos")]
impl HeldMemory {
    fn is_ready<B: DescriptorBackend>(&self, backend: &B) -> bool {
        pool_may_go(self.pool_mark, |mark| backend.work_done(mark))
            && self.waits.iter().all(|(rel, mark)| {
                rel.load(Ordering::Acquire) && pool_may_go(*mark, |mark| backend.work_done(mark))
            })
    }
}

/// Deferred host-memory allocations held as the last field of [`NativeHost`] so every buffer,
/// cache, heap, and `kept_until_done` queue drops before this [`Drop`] runs.
#[cfg(target_os = "macos")]
#[derive(Default)]
struct HeldMemories(Vec<HeldMemory>);

#[cfg(target_os = "macos")]
impl Drop for HeldMemories {
    fn drop(&mut self) {
        for entry in self.0.drain(..) {
            // This is the last host field. Without the backend a still-queued pool hold
            // cannot be proven complete, so returning that memory would permit early reuse.
            if entry.pool_mark.is_none()
                && entry.waits.iter().all(|(rel, _)| rel.load(Ordering::Acquire))
            {
                drop(entry.memory);
            } else {
                tracing::warn!(
                    at = format_args!("{:#x}", entry.memory.address()),
                    len = entry.memory.len(),
                    "native host dropped with an unresolved memory hold; keeping pages mapped"
                );
                std::mem::forget(entry.memory);
            }
        }
    }
}

/// Buffers in the host's own memory by `(start, key)`: their end and their wrap once made.
type OwnBuffers<Buf> = RefCell<std::collections::BTreeMap<(u64, usize), OwnBuffer<Buf>>>;

type DepthTextures<T> = RefCell<HashMap<usize, (Rc<T>, TextureDesc)>>;
/// A pool mapping resolved, its buffer, and the mapping's signature if asked for.
type PoolWay<Buf> = (Mapping, Rc<Buf>, Option<u64>);
/// Pool mappings resolved last, most recent first, for one pool-table generation: a buffer view
/// that fits one of them needs no search and no buffer lookup.
struct PoolHits<Buf> {
    generation: u64,
    /// Each with the signature of its mapping ([`super::memory::PoolTable::signature`]), which
    /// is that of every view the mapping holds; `None` if not asked for.
    hits: [Option<PoolWay<Buf>>; POOL_WAYS],
}
const POOL_WAYS: usize = 4;
impl<Buf> Default for PoolHits<Buf> {
    fn default() -> Self {
        Self { generation: u64::MAX, hits: Default::default() }
    }
}
type PoolHit<Buf> = RefCell<PoolHits<Buf>>;

/// `BAREMETAL_ARGS_MEMO`: what root views resolved to, for the pool-table generation and pair-slot
/// epoch in `at`; a change of either empties it.
struct ArgsMemo<B: DescriptorBackend> {
    at: (u64, u64),
    /// Root view address: its pool buffer and GPU address.
    bufs: HashMap<u64, (Rc<B::Buffer>, u64)>,
    /// Root view address and heap size: the pair and offset the shader is given.
    views: HashMap<(u64, usize), (u32, u32)>,
}
impl<B: DescriptorBackend> ArgsMemo<B> {
    fn revalidate(&mut self, generation: u64, epoch: u64) {
        if self.at != (generation, epoch) {
            self.at = (generation, epoch);
            self.bufs.clear();
            self.views.clear();
        }
    }
}

/// `BAREMETAL_CBV_FROM_MEMORY` (translator `Options::cbv_from_memory`): whether buffer views'
/// entries carry [`NativeHost::own_view_mark`]. Read once.
fn cbv_from_memory() -> bool {
    #[cfg(test)]
    if let Some(on) = CBV_MARKS_FORCED.with(std::cell::Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::CBV_FROM_MEMORY.on())
}

#[cfg(test)]
thread_local! {
    /// A test's own [`cbv_from_memory`], over the environment's.
    pub(super) static CBV_MARKS_FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `BAREMETAL_SIDE_VIEW_BITS`: off (`forget_views` looks in every side map, as before); `1` (it
/// skips them for an entry whose side-view bit is clear, [`super::list::SideViews`]); `verify` (it
/// looks anyway and counts each entry a map held while its bit was clear: an insert that sets no
/// bit; a test panics).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SideBits { Off, On, Verify }

#[cfg(test)]
thread_local! {
    /// A test's own [`SideBits`], over the environment's.
    pub(super) static SIDE_BITS_FORCED: std::cell::Cell<Option<SideBits>> = const { std::cell::Cell::new(None) };
}

fn side_view_bits() -> SideBits {
    #[cfg(test)]
    if let Some(mode) = SIDE_BITS_FORCED.with(std::cell::Cell::get) {
        return mode;
    }
    static MODE: std::sync::OnceLock<SideBits> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match baremetal_core::switches::SIDE_VIEW_BITS.var().as_deref() {
        Ok("1") => SideBits::On,
        Ok("verify") => SideBits::Verify,
        _ => SideBits::Off,
    })
}

/// `BAREMETAL_SIDE_VIEW_BITS=verify`: entries a side map held while their bit was clear.
static SIDE_VIEW_MISSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `BAREMETAL_ENTRY_CACHE`: off; `1` (answer a buffer view again from what was kept); `verify`
/// (resolve as ever, compare with what was kept and count differences).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryMode { Off, On, Verify }

/// A quick buffer view's resolution: what [`NativeHost::resolve_pool_followed`] and the backend's
/// entry words made of its range at one pool-table generation.
struct EntryHit<Buf> {
    addr: u64,
    size: u32,
    /// Weak: the cache never keeps a pool buffer alive.
    buf: std::rc::Weak<Buf>,
    ptr: *const u8,
    sig: Option<u64>,
    words: [u64; 3],
}

/// Resolutions by view ticket (index, generation). All are valid for `generation` only: the
/// signatures, mappings and buffers they came from change with the pool table's generation.
struct EntryCache<Buf> {
    generation: u64,
    map: HashMap<u64, EntryHit<Buf>>,
}
impl<Buf> Default for EntryCache<Buf> {
    fn default() -> Self { Self { generation: u64::MAX, map: HashMap::default() } }
}
/// Resolutions kept at most; a full cache starts over.
const ENTRY_CACHE_LIMIT: usize = 1 << 18;

/// What a table scan found a record to be before mirroring it, decoded under one lock of the
/// view table for the whole table ([`NativeHost::classify`]).
#[derive(Clone, Copy, Debug)]
enum Quick {
    /// A kind only the general path writes (images, samplers, null and typed buffer views).
    General,
    /// No view, or one that decodes to nothing now: the entry keeps what it shows.
    Nothing { kind: Nothing, words: Option<([u32; 8], u32)> },
    /// A plain buffer view (constant buffer or raw / structured view that needs no typed view):
    /// its title range, the resource its stamp follows, and its address and stride words.
    Buffer { addr: u64, size: u32, key: Option<usize>, constant: bool, writable: bool, words: Option<([u32; 8], u32)> },
}

/// Why a record decodes to nothing (the kinds of `miss_unknown` before the third pass).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Nothing {
    /// Twelve zero bytes over an entry that was mirrored: the title cleared the record.
    Empty,
    /// Bytes that are not a view record.
    Foreign,
    /// A record of a view whose resource the title released since.
    DeadView,
    /// A view of a resource object the host has not registered (not realized yet, or gone).
    Unregistered,
    /// A view the host does not decode (a plain sampler description, an unknown dimension).
    Unknown,
}
type ResolvedBuffer<B> = (Rc<B>, *const u8);
/// A [`ResolvedBuffer`] with the signature of the title's mappings under it, if followed.
type FollowedBuffer<B> = (Rc<B>, *const u8, Option<u64>);
struct ResolvedView<B> {
    buf: Rc<B>,
    ptr: *const u8,
    span: Option<SpanRef>,
    own: Option<usize>,
}
#[cfg(target_os = "macos")]
type TwinPlane<T> = (usize, usize, Rc<T>, [usize; 3]);
#[cfg(target_os = "macos")]
type TwinDepth<T> = (usize, Rc<T>, Rc<T>, [usize; 3]);

#[path = "descriptor_batch.rs"]
mod descriptor_batch;
#[path = "mirror_cache.rs"]
mod mirror_cache;
#[path = "memory_map.rs"]
pub(crate) mod memory_map; // LOCAL DIAG (memory census)
#[path = "sampled_levels.rs"]
pub(crate) mod sampled_levels;
#[path = "span_pruning.rs"]
pub(super) mod span_pruning;
#[path = "table_clean.rs"]
mod table_clean;
pub use mirror_cache::DescriptorBackend;

/// [`NativeHost::own_view_mark`]'s last pool windows (title start, title end; empty: (0, 0)) under
/// one pool-table generation, replaced in turn.
#[derive(Clone, Copy)]
struct Windows {
    generation: u64,
    spans: [(u64, u64); 8],
    next: usize,
}

impl Default for Windows {
    fn default() -> Self {
        Self { generation: u64::MAX, spans: [(0, 0); 8], next: 0 }
    }
}

pub struct NativeHost<B: DescriptorBackend> {
    #[cfg(target_os = "macos")]
    texture_gpu_writes: RefCell<super::textures::write_watch::GpuWrites>,
    pub backend: B,
    cache_mirrors: bool,
    keep_placed_srv: bool,
    /// `BAREMETAL_MIRROR_CACHE_KEEP` (#537): see [`Self::drop_moved_snapshots`].
    cache_keep: bool,
    span_prune: bool,
    fast_buffers: bool,
    /// Heap buffer views one pool run holds are followed when the title's pages under them
    /// change ([`Self::follow_title_pages`]), unless `BAREMETAL_FOLLOW_POOL_VIEWS=0`.
    follow_pool_views: bool,
    /// [`Self::follow_title_pages`] walks only the views over the ranges the pool table changed,
    /// unless `BAREMETAL_FOLLOW_CHANGED=0` (every view).
    follow_changed: bool,
    dense_entries: bool,
    /// Read descriptor records with plain loads where the heap's memory is known readable
    /// (`BAREMETAL_RECORD_LOADS=0`, or `BAREMETAL_DENSE_ENTRIES=0`: always through the kernel).
    record_loads: bool,
    /// Counts submission preparations: what a title-placed heap's readability is asked once for.
    prep_scope: Cell<u64>,
    /// The submission whose commands are being prepared, while one is ([`Self::table_scope`]): in
    /// it a heap's page table is built at most once.
    table_scope: Cell<Option<u64>>,
    /// The last id [`Self::table_scope`] gave.
    table_scopes: Cell<u64>,
    /// `HEAP_EAGER`: per title resource heap (by start), the records [`Self::mirror_changed_records`]
    /// last saw.
    #[cfg(target_os = "macos")]
    eager: RefCell<std::collections::HashMap<u64, EagerHeap>>,
    /// LOCAL DIAG (`BAREMETAL_DIAG_HOST_DEFER=2`): held rewrites of the entries showing a key, with the
    /// work mark they wait for.
    held_remirrors: RefCell<Vec<(usize, u64)>>,
    /// Scratch of [`Self::remirror_tables`]: each record of the table being scanned and its kind.
    quick: RefCell<Vec<(usize, [u8; 12], Quick)>>,
    /// `BAREMETAL_ENTRY_CACHE`: what [`Self::mirror_quick`] keeps of a buffer view's resolution.
    entry_cache: RefCell<EntryCache<B::Buffer>>,
    /// [`Self::own_view_mark`]'s last pool windows.
    last_windows: Cell<Windows>,
    entry_mode: Cell<EntryMode>,
    /// Buffer views answered from `entry_cache`, and verified answers that differed.
    entry_hits: Cell<u64>,
    entry_missed: Cell<u64>,
    /// Entries [`Self::mirror_quick`] wrote or settled, for tests.
    #[cfg(test)]
    quick_mirrored: Cell<u64>,
    descriptor_batch: descriptor_batch::Mode,
    table_clean: bool,
    clean_tables: table_clean::CleanTables,
    last_pool: PoolHit<B::Buffer>,
    release_generation: Cell<u64>,
    /// `BAREMETAL_ARGS_MEMO`: root views' buffers and pairs, kept while the pool table and the pair slots are as they were.
    args_memo: RefCell<ArgsMemo<B>>,
    args_memo_on: bool,
    mirror_cache_limit: usize,
    // Diagnostic history holds keys/reasons only, never allocations. Absent with tracing off.
    mirror_misses: RefCell<HashMap<[u8; 12], mirror_cache::Miss>>,
    #[cfg(target_os = "macos")]
    cache_working: RefCell<(u64, std::collections::HashSet<[u8; 12]>)>,
    mirror_cache: RefCell<baremetal_core::fast_hash::HashMap<[u8; 12], mirror_cache::CachedMirror<B::Descriptor>>>,
    #[cfg(target_os = "macos")]
    trace_mirrors: bool,
    memory: Arc<PoolTable>,
    /// [`Self::unchanged_since`]: the pool table's generation, and the ranges changed after each
    /// earlier generation asked about (`None`: the change log no longer reaches back).
    #[allow(clippy::type_complexity)]
    changed_memo: RefCell<(u64, std::collections::HashMap<u64, Option<Rc<Vec<(usize, usize)>>>>)>,
    /// A buffer over each pool, made the first time the GPU needs it.
    buffers: RefCell<HashMap<usize, Rc<B::Buffer>>>,
    /// `BAREMETAL_POOL_WINDOWS`: the windows of each pool that GPU work named or the title wrote,
    /// and a buffer over each live window and the next ([`super::windows`]), kept until its pool goes.
    windows: RefCell<super::windows::Live>,
    window_bufs: RefCell<HashMap<(usize, u64), Rc<B::Buffer>>>,
    /// `BAREMETAL_POOL_WINDOWS_TEXTURES_OUT`: each pool's trap page (`addr::PairKey::trap`): what
    /// the pages of its windows left out of the page table show.
    traps: RefCell<HashMap<usize, Rc<Pages<B>>>>,
    /// Page tables [`Self::memory_table`] replaced, with the work mark then: a later build of the
    /// same size reuses one once that work has finished and nothing else holds it.
    retired_tables: RefCell<std::collections::VecDeque<(Option<u64>, Rc<Pages<B>>)>>,
    /// Page tables [`Self::reuse_table`] handed out again (the tests).
    pub(super) table_reuses: Cell<u64>,
    /// Side-table staging buffers whose submission was committed, with the work mark then: given
    /// out again by [`Self::staging_for`] once that work has finished.
    retired_staging: RefCell<std::collections::VecDeque<(Option<u64>, Rc<Pages<B>>)>>,
    /// Staging buffers given out again (tests, counts), and made new.
    pub(super) staging_reuses: Cell<u64>,
    staging_made: Cell<u64>,
    /// The staging buffers [`Self::update_side_copies`] made for the submission being prepared, retired
    /// once it is committed (only these: the diagnostic live-range entries name master tables).
    staged_now: RefCell<Vec<Rc<Pages<B>>>>,
    /// The submission count when the host last looked for windows the title wrote, and the pool
    /// table generation it looked at last.
    windows_looked: Cell<u64>,
    windows_generation: Cell<u64>,
    /// Buffers over the title's own addresses, by page-aligned range ([`Self::title_alias`]).
    aliases: TitleAliases<B::Buffer>,
    /// New small and large wraps since the alias cache was last trimmed.
    new_aliases: Cell<[usize; 2]>,
    /// The pool table's mappings as [`Self::mapping_list`] last read them, and their generation.
    maps: RefCell<Option<(u64, Rc<[Mapping]>)>>,
    /// Pools released whose buffers went, not yet taken by [`Self::released_pools`].
    released: RefCell<Vec<usize>>,
    /// Released pools whose buffers and memory are kept until the work submitted before the host
    /// heard of the release has finished ([`Self::let_go_of_pools`]).
    held_pools: RefCell<std::collections::VecDeque<HeldPools<B::Buffer>>>,
    /// The pool-table generation [`Self::follow_title_pages`] last looked at.
    followed: Cell<u64>,
    resources: RefCell<HashMap<usize, Res<Rc<B::Texture>>>>,
    /// Buffers in the host's own memory (committed, or placed in a heap), which no pool holds
    /// ([`Self::own_buffer`]).
    own: OwnBuffers<B::Buffer>,
    /// Released `own_buffer` wraps still waiting for the backend and in-flight GPU work to let go.
    pending_own: RefCell<Vec<PendingOwnWrap>>,
    /// Buffers registered in the host's own memory so far ([`Self::register_own_buffer`]), and
    /// that count when [`Self::refresh_spans`] last tried the null-view entries again.
    own_made: Cell<u64>,
    own_seen: Cell<u64>,
    /// Counts changes to [`Self::resources`], so unrealized table entries retry once registered.
    resources_epoch: std::cell::Cell<u64>,
    /// Each live resource key's last change, from `resources_epoch`. Absent keys have version 0;
    /// a re-registration always gets a fresh nonzero version, even at the same title address.
    resource_versions: RefCell<baremetal_core::fast_hash::HashMap<usize, u64>>,
    /// Textures made without their top levels (`BAREMETAL_TEXTURE_DROP_TOP_MIP`): key to
    /// (levels dropped, levels the host texture has).
    dropped: RefCell<HashMap<usize, (usize, usize)>>,
    heaps: RefCell<Vec<Rc<NativeHeap<B>>>>,
    contract: RefCell<Contract<B>>,
    /// Buffers over title ranges that no single run of one pool shows ([`Self::span`]), by their
    /// 64 KiB aligned start and length.
    spans: RefCell<HashMap<(usize, usize), Span<B>>>,
    /// The keys of the spans [`Self::span`] found or made last, newest first, looked at before a
    /// walk of every span: a covering span used to be found by walking them all at every call,
    /// and while the title streams (driving) that walk was ~3% of the host thread (8 Dec). A key
    /// is used only if it is still a span and covers the range, so nothing removes it.
    span_holders: std::cell::Cell<[(usize, usize); 32]>,
    /// Span buffers whose range the title has mapped differently since, with the submission
    /// count they were replaced at and the backend's work mark then. The heap entries that showed
    /// one are written again at the next submission ([`Self::refresh_spans`]); the buffer is kept
    /// until the work submitted before it was replaced has finished (where the backend cannot tell,
    /// for [`SPAN_GRACE`] submissions more).
    retired_spans: RefCell<std::collections::VecDeque<RetiredSpan<B::Buffer>>>,
    /// The pool-table generation [`Self::refresh_spans`] last ran for.
    span_generation: std::cell::Cell<u64>,
    /// Span buffers made so far (each gets the next number as its version).
    spans_made: std::cell::Cell<u64>,
    /// [`Self::spans_made`] when [`Self::refresh_spans`] last looked through the entries that show
    /// a span.
    spans_looked: std::cell::Cell<u64>,
    /// Calls of [`Self::execute`] so far.
    submissions: std::cell::Cell<u64>,
    /// Draws and dispatches dropped because they read a root parameter the title never set.
    unset_roots: std::cell::Cell<u64>,
    /// Draws and clears dropped because none of their targets has a host texture.
    no_targets: std::cell::Cell<u64>,
    /// Commands dropped because they name title memory outside every mapped pool.
    unmapped: std::cell::Cell<u64>,
    /// With `BAREMETAL_TRACE_TARGETS`: those commands by kind and error text (at most 512 kinds).
    unmapped_kinds: RefCell<HashMap<String, u64>>,
    /// Heap entries cleared because the texture they showed was released.
    cleared: std::cell::Cell<u64>,
    /// Commands dropped because the host could not prepare them for another reason.
    failed: std::cell::Cell<u64>,
    /// Passes handed to the backend.
    passes: std::cell::Cell<u64>,
    /// The value writes of submissions that never committed and waited for a fence value not yet
    /// reached, oldest first ([`Self::pay_held_fills`]).
    held_fills: RefCell<std::collections::VecDeque<HeldFills<B>>>,
    /// Buffer heap entries promoted lazily to `texture_buffer` views so far.
    typed_views: std::cell::Cell<u64>,
    /// With texture copy-back on: the keys dispatches had bound for unordered access, not yet
    /// taken by [`Self::take_written`].
    written: RefCell<Option<std::collections::HashSet<usize>>>,
    /// The same keys always, for the title side to stop filling them from title memory
    /// ([`Self::take_gpu_written`]).
    gpu_written: RefCell<std::collections::HashSet<usize>>,
    /// Textures given up under the texture budget (`Title::keep_to_budget`) and not made again.
    evicted: RefCell<std::collections::HashSet<usize>>,
    /// Covered placed copies stay null until the title places them again. Unlike budget
    /// evictions, merely reading or copying an old descriptor cannot revive them.
    covered: RefCell<std::collections::HashSet<usize>>,
    /// Evicted textures an entry's record named since the last [`Self::take_wanted`].
    wanted: RefCell<Vec<usize>>,
    /// Placed views an entry's record named that the host never made, by address and description,
    /// since the last [`Self::take_unmade_placed`] (each key once).
    unmade_placed: RefCell<(Vec<(u64, [u32; 14])>, std::collections::HashSet<usize>)>,
    /// Textures an entry may sample levels of that their copy was made without, since the last
    /// [`Self::take_finer`] (`sampled_levels`).
    finer: RefCell<Vec<usize>>,
    /// Textures a heap entry showed through an unordered access view: what a shader may write,
    /// so the host texture may hold what title memory does not and is never given up.
    unordered: RefCell<std::collections::HashSet<usize>>,
    /// The depth textures among the title's, by key, as their descriptions say
    /// ([`Self::register_depth`]).
    depths: DepthTextures<B::Texture>,
    /// Their writable twins ([`super::twin`]), each made at the first unordered access view of
    /// its texture; `None` where the host could make none.
    twins: RefCell<HashMap<usize, Option<Rc<Twin<B>>>>>,
    /// Depth keys whose colour SRVs were mirrored before their writable twin existed and must be
    /// re-mirrored once the current mirror or clear lookup releases `resources` (#230).
    twin_remirror: RefCell<Vec<usize>>,
    /// Copies between a depth texture and its twin so far, either way.
    twin_copies: std::cell::Cell<u64>,
    /// The colour textures that can be render pass attachments ([`Self::register_attachable`]):
    /// what an unordered access clear can clear.
    clearable: RefCell<std::collections::HashSet<usize>>,
    /// Host-memory allocations whose `Memory::drop` arrived while overlapping `own_buffer` wraps
    /// were still live in Metal. Declared last so all host-held buffers, caches, and heaps drop
    /// before [`HeldMemories::drop`] frees any backing memory.
    /// `HEAP_COPIES`: the queue whose work is being prepared (its key: the queue's address), and the
    /// side-table copies that work reads (heap, which), brought up to date when it is submitted.
    side_queue: std::cell::Cell<usize>,
    sides_used: RefCell<Vec<(Rc<NativeHeap<B>>, usize)>>,
    #[cfg(target_os = "macos")]
    held_memory: RefCell<HeldMemories>,
}

/// Warns that a dropped command was a fill: a bottom-of-pipe value write, which another queue's
/// list (or this queue's next segment) may wait for with no other way to go on.
fn lost_fill<B: GraphicsBackend>(c: &Cmd<B>, why: &str) {
    // Once per page: a title writes the same unmapped words every frame.
    static PAGES: std::sync::Mutex<std::collections::BTreeSet<u64>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
    if let Cmd::Fill { dst, len, value } = c {
        let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
        if pages.len() < 50 && pages.insert(dst >> 12) {
            tracing::warn!("native host drops a value write: byte {value:#x} x{len} at {dst:#x}: {why}");
        }
    }
}

/// How the error of a root parameter read with nothing set in it ends ([`NativeHost::execute`]
/// drops that draw or dispatch alone).
const NEVER_SET: &str = "was never set";

/// How the error of title memory outside every mapped pool ends ([`NativeHost::execute`] drops
/// that command alone).
const NOT_MAPPED: &str = "is not in a mapped pool";

/// The host's side of the pool-offset contract ([`super::addr`]).
/// A buffer over a title range whose 64 KiB pages come from several pools, or from places of one
/// pool that are not next to each other: an alias of those pages side by side
/// (`ComputeBackend::wrap_title_span`).
struct Span<B: GraphicsBackend> {
    buf: Rc<B::Buffer>,
    /// Where the alias is mapped: title address `start + n` is `base + n`.
    base: *mut u8,
    /// What the range showed when the alias was made (`PoolTable::covering`).
    layout: Vec<(usize, usize, usize, usize)>,
    /// The pool-table generation the layout was last checked in.
    generation: u64,
    /// Which buffer this is of those made for the range: a heap entry written for another one
    /// shows a buffer since replaced.
    version: u64,
    used: u64,
}

/// While it lives, the commands being prepared are one submission's: [`NativeHost::memory_table`]
/// builds a heap's page table at most once in it ([`NativeHost::table_scope`]).
pub(super) struct TableScope<'a> {
    current: &'a Cell<Option<u64>>,
    outer: Option<u64>,
}

impl Drop for TableScope<'_> {
    fn drop(&mut self) {
        self.current.set(self.outer);
    }
}

/// How many submissions a replaced span buffer outlives the rewrite of the heap entries that
/// showed it, on a backend that cannot tell when submitted work has finished
/// (`ComputeBackend::work_mark` is `None`). Where it can (Metal), the buffer is kept until the
/// work submitted before it was replaced has finished, however many submissions that takes: a
/// count let a buffer go (and its alias be unmapped) while command buffers that read it were
/// still queued behind held work, and the GPU then faulted on the unmapped pages (docs/hang-notes.md).
const SPAN_GRACE: u64 = 64;

/// Released pools ([`NativeHost::held_pools`]): the pool-table generation of the release, the
/// backend's work mark (updated after dirty heaps are flushed once `follow_title_pages` has
/// rewritten or cleared stale heap entries), whether dirty heaps were flushed for this batch,
/// the buffers (pool buffers and invalidated title aliases) kept alive, and the released pool ids.
struct HeldPools<Buf> {
    release_gen: u64,
    mark: Option<u64>,
    flushed: bool,
    buffers: Vec<Rc<Buf>>,
    ids: Vec<usize>,
}

/// Whether released pools held with work mark `mark` may go: once the work before the mark has
/// finished (`done`); at once on a backend that cannot tell (`None`), as before.
fn pool_may_go(mark: Option<u64>, done: impl FnOnce(u64) -> bool) -> bool {
    mark.is_none_or(done)
}

/// A replaced span buffer ([`NativeHost::retired_spans`]): the submission count when it was
/// replaced, the backend's work mark then, and the buffer.
type RetiredSpan<Buf> = (u64, Option<u64>, Rc<Buf>);

/// Whether a replaced span buffer retired at submission `at` with work mark `mark` may go at
/// submission `now`: once the work before `mark` has finished (`done`), or without a mark after
/// [`SPAN_GRACE`] submissions.
fn span_may_go(at: u64, mark: Option<u64>, now: u64, done: impl FnOnce(u64) -> bool) -> bool {
    match mark {
        Some(mark) => done(mark),
        None => at + SPAN_GRACE <= now,
    }
}

/// The most heap entries with a view of unmapped memory that are tried again when the pool table
/// changes ([`NativeHost::refresh_spans`]).
const UNMAPPED_ENTRIES: usize = 4096;

/// `BAREMETAL_TABLE_INCREMENTAL`: how a page table is rebuilt ([`NativeHost::memory_table`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Incremental {
    Off,
    On,
    Check,
}

pub(super) fn table_incremental() -> Incremental {
    static MODE: std::sync::OnceLock<Incremental> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("BAREMETAL_TABLE_INCREMENTAL").as_deref() {
        Ok("0") => Incremental::Off,
        Ok("check") => Incremental::Check,
        _ => Incremental::On,
    })
}

#[cfg(test)]
thread_local! {
    /// Heap entries [`NativeHost::refresh_spans`] mirrored again on this thread (tests: what a
    /// look costs).
    pub(crate) static SPAN_REFRESH_TRIED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Looks of [`NativeHost::refresh_spans`] through the entries that show a span.
    pub(crate) static SPANNED_LOOKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A span's key (64 KiB aligned start and length) and the version of its buffer.
pub(super) type SpanRef = ((usize, usize), u64);

/// The longest title range one span buffer covers.
const SPAN_LIMIT: usize = 1 << 30;
const IDLE_SPANS: usize = 64;

struct Contract<B: GraphicsBackend> {
    pairs: Pairs,
    /// The memory the null view (pair 0) has, with size 0.
    null: Option<Rc<Pages<B>>>,
    /// The lock words of 64-bit image atomics under locks ([`NativeHost::lock_words`]).
    locks: Option<Rc<Pages<B>>>,
    /// A resource heap of the host's own, for shaders that need the pairs and the title bound none.
    heap: Option<Rc<NativeHeap<B>>>,
}

impl<B: GraphicsBackend> Default for Contract<B> {
    fn default() -> Self {
        Contract {
            pairs: Pairs::default(),
            null: None,
            locks: None,
            heap: None,
        }
    }
}

// By hand: `B` itself is not `Clone`.
impl<B: GraphicsBackend> Clone for Prep<B> {
    fn clone(&self) -> Self {
        Prep {
            root: self.root.clone(),
            ps_root: self.ps_root.clone(),
            bufs: self.bufs.clone(),
            vertex: self.vertex.clone(),
            index: self.index.clone(),
            blit: self.blit.clone(),
            indirect: self.indirect.clone(),
            count: self.count.clone(),
            heap: self.heap.clone(),
            heap_all_stages: self.heap_all_stages,
            heap_all_writes: self.heap_all_writes,
            heap_ranges: self.heap_ranges,
        }
    }
}

/// The fills of a submission that never committed, held on the CPU until every fence it waited
/// for reaches its value (#484).
struct HeldFills<B: GraphicsBackend> {
    waits: Vec<(Rc<B::Fence>, u64)>,
    /// Title address, length and byte value of each fill, in queue order. The address is
    /// resolved again when the fill is paid: the title may have unmapped it meanwhile.
    fills: Vec<(u64, usize, u8)>,
}

/// What one command resolved to: title addresses are made into buffers here, kept alive until the
/// submission has been handed over.
struct Prep<B: GraphicsBackend> {
    root: RootArgs,
    /// The pixel stage's own arguments.
    ps_root: Option<RootArgs>,
    bufs: Vec<Rc<B::Buffer>>,
    vertex: Vec<(usize, Rc<B::Buffer>, *const u8)>,
    index: Option<(Rc<B::Buffer>, *const u8)>,
    blit: Vec<(Rc<B::Buffer>, *const u8)>,
    /// The `ExecuteIndirect` argument record.
    indirect: Option<(Rc<B::Buffer>, *const u8)>,
    /// Its count buffer word and the record's index.
    count: Option<(Rc<B::Buffer>, *const u8, u32)>,
    /// The resource heap the work needs in place of the one the title bound (none bound).
    heap: Option<Rc<NativeHeap<B>>>,
    /// Unbounded stage bits (`STAGE_FIRST`, `STAGE_FRAGMENT`), whether any unbounded stage may
    /// write to the resource heap, and `[start, end)` into `execute`'s shared `HeapRange` buffer.
    heap_all_stages: u8,
    heap_all_writes: bool,
    heap_ranges: (usize, usize),
}

fn push_stage_heap_ranges<B: GraphicsBackend>(
    stage: &StageHeapAccess,
    fragment: bool,
    root: &[Option<Root<B>>],
    bound_heap: Option<&Rc<NativeHeap<B>>>,
    p: &mut Prep<B>,
    ranges_from: usize,
    ranges: &mut Vec<HeapRange>,
) {
    if stage.unbounded {
        p.heap_all_stages |= if fragment { STAGE_FRAGMENT } else { STAGE_FIRST };
        p.heap_all_writes |= stage.unbounded_writes;
        if stage.unbounded_writes {
            return;
        }
    }
    let max_idx = baremetal_shader::emit::HEAP_VIEWS as usize - 1;
    let mut push = |start: usize, end: usize, writes: bool| {
        if start >= end || (stage.unbounded && !writes) {
            return;
        }
        if ranges.len() > ranges_from
            && let Some(last) = ranges.last_mut()
            && last.end == start
            && last.writes == writes
            && last.fragment == fragment
        {
            last.end = end;
        } else {
            ranges.push(HeapRange {
                start,
                end,
                writes,
                fragment,
            });
        }
    };
    for &elem in &stage.bounded {
        match elem {
            StageHeapElem::Table { slot, offset, writes } => {
                if let Some(Some(Root::Table(h, at))) = root.get(usize::from(slot))
                    && h.kind == HeapKind::Resource
                {
                    let idx = (*at + offset as usize).min(max_idx);
                    push(idx, idx + 1, writes);
                }
            }
            StageHeapElem::Pairs { writes } => {
                if let Some(bh) = bound_heap {
                    let pairs = bh.pairs.get().1;
                    push(bh.count, bh.count + 2 * pairs, writes);
                }
            }
            StageHeapElem::Fixed { index, writes } => {
                let idx = (index as usize).min(max_idx);
                push(idx, idx + 1, writes);
            }
        }
    }
}

/// The bytes of an `ExecuteIndirect` argument record of `cmd`'s kind.
fn indirect_size<B: GraphicsBackend>(cmd: &Cmd<B>) -> u64 {
    match cmd {
        Cmd::Draw { call: DrawCall::Indexed { .. } | DrawCall::InstancedRect, .. } => 20,
        Cmd::Draw { call: DrawCall::Arrays { .. } | DrawCall::Rects, .. } => 16,
        _ => 12,
    }
}

enum Group {
    #[cfg(target_os = "macos")]
    Ambient(usize),
    Compute(usize, usize),
    Blit(usize, usize),
    Render(usize, usize),
    Clear(usize),
}

type HeapPair<B> = (Option<Rc<NativeHeap<B>>>, Option<Rc<NativeHeap<B>>>);

fn heaps<B: GraphicsBackend>(h: &HeapPair<B>) -> Heaps<'_, B> {
    Heaps {
        resource: h.0.as_ref().map(|h| &h.heap),
        sampler: h.1.as_ref().map(|h| &h.heap),
    }
}

/// The title's record in descriptor slot `handle` (tag, view index, generation).
fn record_at(handle: u64) -> [u8; 12] {
    record_read(handle).0
}

/// [`record_at`], and whether the record could be read (zeros when not).
fn record_read(handle: u64) -> ([u8; 12], bool) {
    let mut r = [0u8; 12];
    let read = super::safe_read(handle as *const u8, &mut r);
    (r, read)
}

/// [`record_at`] with a plain load, for a slot of a heap whose memory is known readable
/// ([`NativeHost::records_readable`]).
///
/// # Safety
/// `handle..handle + 12` is mapped readable. The title may store to it meanwhile, as it may
/// between any two reads of the kernel path.
unsafe fn record_loaded(handle: u64) -> [u8; 12] {
    // SAFETY: the caller's. Volatile: the bytes are the title's, never assumed unchanged. Two
    // word loads where the record is 8-aligned (every heap slot is): a volatile load of the
    // 12-byte array is made byte by byte, and the eager scan, the table scans and their
    // classification read ~3 million records a world frame.
    unsafe {
        if handle.is_multiple_of(8) {
            let lo = (handle as *const u64).read_volatile();
            let hi = ((handle + 8) as *const u32).read_volatile();
            let mut record = [0u8; 12];
            record[..8].copy_from_slice(&lo.to_ne_bytes());
            record[8..].copy_from_slice(&hi.to_ne_bytes());
            record
        } else {
            (handle as *const [u8; 12]).read_volatile()
        }
    }
}

#[cfg(target_os = "macos")]
impl<B: PresentBackend + DescriptorBackend> super::title::Title<B> {
    pub(super) fn mirror_heap_contents(&mut self, heap: &NativeHeap<B>, unordered_now_bytes: u64) {
        use crate::descriptor::View;
        let step = NativeHost::<B>::step(heap.kind);
        let eager = unordered_now_bytes > 0 && heap.kind == HeapKind::Resource;
        for index in 0..heap.count {
            let handle = heap.start + index as u64 * step;
            if !matches!(self.host.mirror(handle), Ok(false)) || !eager || self.pending.is_empty() {
                continue;
            }
            // Heap-indexed shaders may be the only users of a UAV-only texture, so no list
            // names it. Ported from readmet3xt-lab/foxhound (GPL-3.0), commit 86ed737 (#230).
            let record = if self.host.records_readable(heap) {
                // SAFETY: the heap's whole range is readable, and `index` is inside it.
                unsafe { record_loaded(handle) }
            } else {
                record_at(handle)
            };
            let Some(View::Shader(key, _) | View::Unordered(key, ..)) = crate::descriptor::view_record(record) else {
                continue;
            };
            if self.pending.get(&key).is_some_and(|info| {
                !info.render_target() && info.desc().is_some_and(|desc| {
                    desc.unordered_access
                        && super::textures::host_texture_bytes(&desc)
                            .saturating_mul(u64::from(info.layout.desc.samples.max(1))) <= unordered_now_bytes
                })
            }) && self.realize(key) {
                let _ = self.host.mirror(handle);
            }
        }
    }
}

/// Whether two records are the same bytes: two integer compares, not a call.
#[inline(always)]
fn same_record(a: &[u8; 12], b: &[u8; 12]) -> bool {
    let words = |r: &[u8; 12]| {
        (u64::from_ne_bytes(r[..8].try_into().expect("8 bytes")), u32::from_ne_bytes(r[8..].try_into().expect("4 bytes")))
    };
    words(a) == words(b)
}

/// `BAREMETAL_TRACE_STALE_STAMPS=1`: why stamps were not current, every 5 s: the pool table's
/// generation moved (a resource view / an address-only view), the resource's version moved, or the
/// global epoch moved under an address-only view.
fn note_stale(why: usize) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("BAREMETAL_TRACE_STALE_STAMPS").as_deref() == Ok("1")) {
        return;
    }
    static N: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    N[why].fetch_add(1, Relaxed);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_none_or(|t| t.elapsed().as_secs() >= 5) {
        *last = Some(std::time::Instant::now());
        let n: Vec<u64> = N.iter().map(|a| a.swap(0, Relaxed)).collect();
        tracing::info!(memory_resource = n[0], memory_address = n[1], version_resource = n[2], epoch_address = n[3], "stale mirror stamps (last 5 s)");
    }
}

/// Descriptor bytes alone do not identify a GPU view: streaming can remap the
/// same title address to another pool slice without changing the descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorStamp {
    record: [u8; 12],
    memory: Cell<u64>,
    /// `BAREMETAL_MIRROR_RANGES`: the title memory the decode depended on (`Some(None)`: none, as
    /// a sampler's), so a pool-table generation that changed no mapping there leaves the stamp
    /// current; `None`: unknown, any generation change makes it stale.
    range: Option<Option<(u64, u64)>>,
    /// An address-only buffer record naming zero cannot change without a record rewrite.
    fixed_null: bool,
    /// The single key this view names and its version. None uses the global epoch instead
    /// (address-only views, samplers, and UAVs with a separate counter resource).
    resources: Option<(usize, u64)>,
    /// Global epoch when the dependency was last checked, so the usual table scan needs no
    /// descriptor decode or resource-version lookup. Pending mirrors always use this epoch.
    epoch: Cell<u64>,
}

impl Nothing {
    fn of(e: crate::descriptor::RecordError) -> Self {
        use crate::descriptor::RecordError;
        match e {
            RecordError::Empty => Nothing::Empty,
            RecordError::Foreign => Nothing::Foreign,
            RecordError::Stale => Nothing::DeadView,
        }
    }

    /// Why `view`, which `decode` made nothing of, did not decode.
    fn undecoded<T>(view: &crate::descriptor::View, resources: &HashMap<usize, Res<T>>) -> Self {
        use crate::descriptor::View;
        match view {
            View::Shader(r, _) | View::Unordered(r, ..) if !resources.contains_key(r) => Nothing::Unregistered,
            _ => Nothing::Unknown,
        }
    }

    #[cfg(target_os = "macos")]
    fn metric(self) -> Metric {
        match self {
            Nothing::Empty => Metric::MissEmpty,
            Nothing::Foreign => Metric::MissForeign,
            Nothing::DeadView => Metric::MissDeadView,
            Nothing::Unregistered => Metric::MissUnregistered,
            Nothing::Unknown => Metric::MissUnknown,
        }
    }
}

impl<B: DescriptorBackend> NativeHost<B> {
    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn enable_descriptor_batch_for_test(&mut self) {
        self.descriptor_batch = descriptor_batch::Mode::On;
    }

    pub fn new(backend: B) -> Self {
        Self::with_memory(backend, Arc::new(PoolTable::default()))
    }

    /// A host over a pool table the pool observer already feeds.
    pub fn with_memory(backend: B, memory: Arc<PoolTable>) -> Self {
        NativeHost {
            backend,
            keep_placed_srv: baremetal_core::switches::TEXTURE_KEEP_PLACED_SRV.on(),
            span_prune: baremetal_core::switches::SPAN_PRUNE.on(),
            cache_mirrors: std::env::var_os("BAREMETAL_MIRROR_CACHE").is_none_or(|v| v != "0"),
            cache_keep: mirror_cache::keep_untouched(),
            mirror_cache: RefCell::default(),
            mirror_cache_limit: std::env::var("BAREMETAL_MIRROR_CACHE_LIMIT").ok().and_then(|n| n.parse::<usize>().ok()).filter(|n| *n > 0).unwrap_or(mirror_cache::CACHE_LIMIT),
            mirror_misses: RefCell::default(),
            #[cfg(target_os = "macos")]
            cache_working: RefCell::default(),
            dense_entries: std::env::var("BAREMETAL_DENSE_ENTRIES").as_deref() != Ok("0"),
            record_loads: std::env::var("BAREMETAL_RECORD_LOADS").as_deref() != Ok("0"),
            prep_scope: Cell::new(0),
            table_scope: Cell::new(None),
            held_remirrors: RefCell::default(),
            table_scopes: Cell::new(0),
            #[cfg(target_os = "macos")]
            eager: RefCell::default(),
            quick: RefCell::default(),
            entry_cache: RefCell::default(),
            last_windows: Cell::new(Windows::default()),
            entry_mode: Cell::new(match std::env::var("BAREMETAL_ENTRY_CACHE").as_deref() {
                Ok("1") => EntryMode::On,
                Ok("verify") => EntryMode::Verify,
                _ => EntryMode::Off,
            }),
            entry_hits: Cell::new(0),
            entry_missed: Cell::new(0),
            #[cfg(test)]
            quick_mirrored: Cell::new(0),
            fast_buffers: std::env::var("BAREMETAL_BUFFER_FAST").as_deref() != Ok("0"),
            follow_pool_views: std::env::var("BAREMETAL_FOLLOW_POOL_VIEWS").as_deref() != Ok("0"),
            follow_changed: std::env::var("BAREMETAL_FOLLOW_CHANGED").as_deref() != Ok("0"),
            descriptor_batch: descriptor_batch::Mode::from_switch(),
            table_clean: std::env::var("BAREMETAL_TABLE_CLEAN").as_deref() != Ok("0"),
            clean_tables: table_clean::CleanTables::with_ranges(baremetal_core::switches::TABLE_CLEAN_RANGES.on()),
            last_pool: RefCell::default(),
            release_generation: Cell::new(u64::MAX),
            args_memo: RefCell::new(ArgsMemo { at: (u64::MAX, 0), bufs: HashMap::default(), views: HashMap::default() }),
            args_memo_on: baremetal_core::switches::ARGS_MEMO.on(),
            #[cfg(target_os = "macos")]
            trace_mirrors: frame_time::enabled(),
            memory,
            changed_memo: RefCell::default(),
            buffers: RefCell::default(),
            windows: RefCell::default(),
            window_bufs: RefCell::default(),
            traps: RefCell::default(),
            retired_tables: RefCell::default(),
            table_reuses: Cell::new(0),
            retired_staging: RefCell::default(),
            staging_reuses: Cell::new(0),
            staging_made: Cell::new(0),
            staged_now: RefCell::default(),
            windows_looked: Cell::new(0),
            windows_generation: Cell::new(0),
            aliases: RefCell::default(),
            new_aliases: Cell::default(),
            released: RefCell::default(),
            held_pools: RefCell::default(),
            followed: Cell::new(0),
            maps: RefCell::default(),
            resources: RefCell::default(),
            own: RefCell::default(),
            pending_own: RefCell::default(),
            own_made: Cell::new(0),
            own_seen: Cell::new(0),
            resources_epoch: std::cell::Cell::new(0),
            resource_versions: RefCell::default(),
            dropped: RefCell::default(),
            heaps: RefCell::default(),
            contract: RefCell::default(),
            spans: RefCell::default(),
            span_holders: std::cell::Cell::new([(0, 0); 32]),
            retired_spans: RefCell::default(),
            // Not a generation the table has: the first submission checks.
            span_generation: std::cell::Cell::new(u64::MAX),
            spans_made: std::cell::Cell::new(0),
            // Not a count the host has had: the first look goes through them.
            spans_looked: std::cell::Cell::new(u64::MAX),
            submissions: std::cell::Cell::new(0),
            unset_roots: std::cell::Cell::new(0),
            no_targets: std::cell::Cell::new(0),
            unmapped: std::cell::Cell::new(0),
            unmapped_kinds: RefCell::default(),
            cleared: std::cell::Cell::new(0),
            failed: std::cell::Cell::new(0),
            passes: std::cell::Cell::new(0),
            held_fills: RefCell::default(),
            typed_views: std::cell::Cell::new(0),
            written: Default::default(),
            gpu_written: Default::default(),
            evicted: Default::default(),
            covered: Default::default(),
            wanted: Default::default(),
            unmade_placed: Default::default(),
            finer: Default::default(),
            unordered: Default::default(),
            depths: RefCell::default(),
            twins: RefCell::default(),
            twin_remirror: RefCell::default(),
            twin_copies: std::cell::Cell::new(0),
            clearable: RefCell::default(),
            #[cfg(target_os = "macos")]
            held_memory: RefCell::default(),
            #[cfg(target_os = "macos")]
            texture_gpu_writes: RefCell::default(),
            side_queue: Default::default(),
            sides_used: RefCell::default(),
        }
    }

    /// Texture `key` was made a render target: an unordered access clear of it is a render
    /// pass's load action ([`Self::unordered_clear_target`]).
    pub fn register_attachable(&self, key: usize) {
        self.clearable.borrow_mut().insert(key);
    }

    /// Copies between a depth texture and its writable twin so far ([`super::twin`]).
    pub fn twin_copies(&self) -> u64 {
        self.twin_copies.get()
    }

    /// Texture `key`, registered as `texture`, is a depth texture as `desc` says: an unordered
    /// access view of it shows a plane of a writable twin instead ([`super::twin`]).
    pub fn register_depth(&self, key: usize, texture: &Rc<B::Texture>, desc: &TextureDesc) {
        if super::twin::plane_formats(desc.format).is_some() {
            self.twins.borrow_mut().remove(&key);
            self.depths.borrow_mut().insert(key, (texture.clone(), *desc));
            self.resources_changed(key);
        }
    }

    /// Plane `plane` of the twin of depth texture `key`, if it has one (tests read it back).
    #[cfg(test)]
    #[cfg(target_os = "macos")]
    pub(crate) fn twin_plane_of(&self, key: usize, plane: usize) -> Option<Rc<B::Texture>> {
        Some(self.twins.borrow().get(&key)?.as_ref()?.planes.get(plane)?.texture.clone())
    }

    /// What an unordered access clear of `view` clears: the level of a texture the view names
    /// (the plane of its twin, for a depth texture), as an attachment, with its host format when
    /// known and a description for traces; or a buffer view's range. A texture the host has not
    /// realized gives `None`.
    #[cfg(target_os = "macos")]
    pub(crate) fn unordered_clear_target(&self, view: &crate::descriptor::View) -> Option<(ClearTarget<B>, String, (u32, u32))> {
        let resources = self.resources.borrow();
        match decode(view, &resources)? {
            Decoded::Buffer { addr, size, .. } => Some((ClearTarget::Buffer(addr, size as usize), "buffer".into(), (size, 0))),
            Decoded::Image { resource, mips, slices, .. } => {
                let Some(Res::Texture(texture)) = resources.get(&resource) else { return None };
                let texture = texture.clone();
                let regions = baremetal_core::switch_on!(baremetal_core::switches::UAV_CLEAR_REGIONS);
                let info = texture_info_of(resource).or_else(|| {
                    let (address, desc) = regions.then(|| super::uav_clear_regions::placed_texture(view)).flatten()?;
                    crate::resource::placed_info(address, desc)
                });
                let (format, size) = info.as_ref().map_or((0, (0, 0)), |i| (i.format, (i.width, i.height)));
                if let Some((plane, _)) = self.twin_plane(resource, &texture, view) {
                    return Some((ClearTarget::Texture(plane.clone(), self.twin_clear_format(resource, &plane, view)), format!("depth twin of format {format}"), size));
                }
                if self.depths.borrow().contains_key(&resource) {
                    return None;
                }
                let attachable = self.clearable.borrow().contains(&resource);
                let mip = mips.map_or(0, |m| m.0 as usize);
                if regions
                    && let Some(desc) = info.and_then(|i| i.desc())
                    && desc.dim != TexDim::D3
                {
                    let target = super::uav_clear_regions::target(&self.backend, texture, &desc, mip, slices, attachable)?;
                    return Some((target, format!("texture of format {format} level {mip}"), size));
                }
                if !attachable {
                    return None;
                }
                let own = info_format(resource);
                let target = if mip == 0 {
                    texture
                } else {
                    Rc::new(self.backend.create_texture_view(&texture, &ViewDesc { format: own?, dim: None, mips: (mip, 1), slices: (0, usize::MAX), swizzle: ViewDesc::IDENTITY }).ok()?)
                };
                Some((ClearTarget::Texture(target, own), format!("texture of format {format} level {mip}"), size))
            }
            Decoded::Sampler { .. } => None,
        }
    }

    /// The format an unordered access clear of `view` writes to twin `plane` of depth texture
    /// `resource` in: the plane's own (`twin::plane_formats`), whatever the view's, as the plane
    /// is a texture of that format; but R16_UNORM for a 16-bit unorm view of a float plane (the
    /// console's 16-bit depth held as host float depth), so a uint clear's 16 bits are its value.
    #[cfg(target_os = "macos")]
    fn twin_clear_format(&self, resource: usize, plane: &Rc<B::Texture>, view: &crate::descriptor::View) -> Option<Format> {
        use crate::descriptor::View;
        let desc = self.depths.borrow().get(&resource)?.1;
        let twins = self.twins.borrow();
        let i = twins.get(&resource)?.as_ref()?.planes.iter().position(|p| Rc::ptr_eq(&p.texture, plane))?;
        let physical = twin::plane_formats(desc.format)?.get(i)?.0;
        let requested = match view {
            View::Unordered(_, _, Some(d)) => super::descriptors::format(d[0]),
            View::Placed(_, _, d) => super::descriptors::format(d[0]),
            _ => None,
        };
        Some(match (physical, requested) {
            (Format::R32Float, Some(Format::R16Unorm)) => Format::R16Unorm,
            _ => physical,
        })
    }

    /// The title texture the table bound at root `slot` shows at `entry` (debugging).
    #[cfg(target_os = "macos")]
    pub(crate) fn table_texture(&self, root: &[Option<Root<B>>], slot: usize, entry: usize) -> Option<usize> {
        let Some(Some(Root::Table(h, at))) = root.get(slot) else { return None };
        if h.kind != HeapKind::Resource || at + entry >= h.count {
            return None;
        }
        match crate::descriptor::view(h.start + (at + entry) as u64 * Self::step(h.kind))? {
            crate::descriptor::View::Shader(r, Some(d)) | crate::descriptor::View::Unordered(r, _, Some(d)) if d[1] != 1 => Some(r),
            _ => None,
        }
    }

    /// Resolves the exact bound image at submission, including trimmed mips and typed views.
    #[cfg(target_os = "macos")]
    fn ambient_image(
        &self, root: &[Option<Root<B>>], (slot, entry): (usize, usize), write: bool,
    ) -> Option<Rc<B::Texture>> {
        use crate::descriptor::View;
        let Some(Some(Root::Table(heap, start))) = root.get(slot) else { return None };
        let index = start.checked_add(entry)?;
        if heap.kind != HeapKind::Resource || index >= heap.count {
            return None;
        }
        let view = crate::descriptor::view(heap.start + index as u64 * Self::step(heap.kind))?;
        match &view {
            View::Unordered(..) | View::Placed(true, ..) if write => {}
            View::Shader(..) | View::Placed(false, ..) if !write => {}
            _ => return None,
        }
        let resources = self.resources.borrow();
        let Decoded::Image { resource, mips, slices, dim, format, swizzle, .. } = decode(&view, &resources)? else {
            return None;
        };
        let Res::Texture(texture) = resources.get(&resource)? else { return None };
        if let Some((plane, format)) = self.twin_plane(resource, texture, &view) {
            let desc = twin::plane_view_of(format, mips, swizzle, dim, slices, self.twin_layers_of(&plane));
            return self.backend.create_texture_view(&plane, &desc).ok().map(Rc::new);
        }
        let (Some(format), Some((first, count))) = (format.or_else(|| info_format(resource)), mips) else {
            return Some(texture.clone());
        };
        // The resolve can bind the stencil plane of a packed depth-stencil resource.
        // Ambient shading reads the depth plane of that same resource and subresource.
        let format = if !write && format == Format::X32Stencil8 {
            Format::D32FloatS8
        } else {
            format
        };
        let (dropped, host_mips) = self.dropped.borrow().get(&resource).copied().unwrap_or((0, 0));
        let desc = ViewDesc {
            format,
            dim,
            mips: super::textures::host_mip_range(first as usize, count as usize, dropped, host_mips),
            slices: slices.map_or((0, usize::MAX), |(a, b)| (a as usize, b as usize)),
            swizzle,
        };
        self.backend.create_texture_view(texture, &desc).ok().map(Rc::new)
    }

    /// Every twin plane there is: its depth texture's key, the plane's index, its texture, and
    /// the texture's width, height and bytes a texel (for traces).
    #[cfg(target_os = "macos")]
    pub(crate) fn twin_planes(&self) -> Vec<TwinPlane<B::Texture>> {
        let depths = self.depths.borrow();
        let mut out = Vec::new();
        for (key, twin) in self.twins.borrow().iter() {
            let (Some(twin), Some((_, desc))) = (twin, depths.get(key)) else { continue };
            let formats = twin::plane_formats(desc.format).unwrap_or(&[]);
            for (i, p) in twin.planes.iter().enumerate() {
                out.push((*key, i, p.texture.clone(), [desc.width, desc.height, formats.get(i).map_or(0, |f| f.1)]));
            }
        }
        out
    }

    /// Every twin's depth texture with its key, the twin's depth plane, and the width, height
    /// and bytes a texel of that plane (for traces).
    #[cfg(target_os = "macos")]
    pub(crate) fn twin_depths(&self) -> Vec<TwinDepth<B::Texture>> {
        let depths = self.depths.borrow();
        let mut out = Vec::new();
        for (key, twin) in self.twins.borrow().iter() {
            let (Some(twin), Some((_, desc))) = (twin, depths.get(key)) else { continue };
            let bytes = twin::plane_formats(desc.format).and_then(|f| f.first()).map_or(0, |f| f.1);
            if let Some(p) = twin.planes.first() {
                out.push((*key, twin.depth.clone(), p.texture.clone(), [desc.width, desc.height, bytes]));
            }
        }
        out
    }

    /// A view of a depth plane: unordered views create a writable twin, and later colour
    /// reads share it. All resource keys backed by one host texture share one plane-aware twin.
    /// Depth-format reads stay on the depth texture. `BAREMETAL_DEPTH_TWINS=0` disables twins.
    fn twin_plane(&self, resource: usize, depth: &Rc<B::Texture>, view: &crate::descriptor::View) -> Option<(Rc<B::Texture>, Format)> {
        use crate::descriptor::View;
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("BAREMETAL_DEPTH_TWINS").is_none_or(|v| v != "0")) {
            return None;
        }
        let (unordered, d): (bool, &[u32]) = match view {
            View::Unordered(_, _, Some(d)) => (true, d),
            View::Shader(_, Some(d)) => (false, d),
            View::Placed(unordered, _, d) => (*unordered, d),
            _ => return None,
        };
        // D3D12's 2D views (4) and 2D-array views (5, which put the first slice and count before
        // the plane): the console's layered shadow maps are written through the latter.
        let (mip, plane) = match (unordered, d[1]) {
            (true, 4) => (d[2], d[3]),
            (true, 5) => (d[2], d[5]),
            (false, 4) => (d[4], d[6]),
            (false, 5) => (d[4], d[8]),
            _ => return None,
        };
        if mip != 0 && (unordered || !twin::preserve_view()) {
            return None;
        }
        // Only these view formats can show a plane (the match below), and a view in a depth
        // format still registers its texture as before; checked first, so a colour texture's
        // view (most of a frame's image entries) does not read the title's resource description,
        // which costs tens of microseconds, at every mirror (derz92, on pull request 437).
        let requested = super::descriptors::format(d[0])?;
        if !(requested.is_depth()
            || matches!(
                requested,
                Format::R32Float | Format::R32Uint | Format::R16Unorm | Format::R16Uint | Format::R8Uint
            ))
        {
            return None;
        }
        if !self.depths.borrow().contains_key(&resource) {
            let desc = texture_info_of(resource)?.desc()?;
            self.register_depth(resource, depth, &desc);
        }
        let desc = self.depths.borrow().get(&resource)?.1;
        let physical = twin::plane_formats(desc.format)?.get(plane as usize)?.0;
        let format = match (physical, requested) {
            (Format::R32Float, Format::R32Float | Format::R32Uint)
            | (Format::R16Unorm, Format::R16Unorm | Format::R16Uint)
            | (Format::R8Uint, Format::R8Uint) => requested,
            // The console's 16-bit depth with stencil is held as host float depth.
            (Format::R32Float, Format::R16Unorm) => Format::R32Float,
            _ => return None,
        };
        let known = self.twins.borrow().values().flatten().find(|t| Rc::ptr_eq(&t.depth, depth)).cloned();
        let twin = if let Some(twin) = known {
            twin
        } else {
            if !unordered || self.twins.borrow().contains_key(&resource) {
                return None;
            }
            let made = match Twin::new(&self.backend, depth, &desc) {
                Ok(t) => {
                    tracing::info!(format = ?desc.format, width = desc.width, height = desc.height, planes = t.planes.len(), mips = desc.mips, layers = desc.depth_or_layers, "a writable twin for a depth texture");
                    Rc::new(t)
                }
                Err(e) => {
                    tracing::warn!(error = %e, ?desc, "no writable twin for a depth texture: its unordered writes are lost");
                    self.twins.borrow_mut().insert(resource, None);
                    return None;
                }
            };
            // Colour reads mirrored before the first UAV must now follow the twin too,
            // including resource aliases that share this host texture and bindless SRVs
            // outside any bound table (#230).
            for (&key, res) in self.resources.borrow().iter() {
                if matches!(res, Res::Texture(t) if Rc::ptr_eq(t, depth)) {
                    self.resources_changed(key);
                    self.twin_remirror.borrow_mut().push(key);
                }
            }
            made
        };
        let texture = twin.planes.get(plane as usize)?.texture.clone();
        self.twins.borrow_mut().insert(resource, Some(twin));
        Some((texture, format))
    }

    /// The array slices of the twin whose plane is `plane` (1 when none is).
    fn twin_layers_of(&self, plane: &Rc<B::Texture>) -> usize {
        self.twins
            .borrow()
            .values()
            .flatten()
            .find(|t| t.planes.iter().any(|p| Rc::ptr_eq(&p.texture, plane)))
            .map_or(1, |t| t.layers())
    }

    fn flush_twin_remirror(&self) {
        if self.twin_remirror.borrow().is_empty() {
            return;
        }
        let keys = std::mem::take(&mut *self.twin_remirror.borrow_mut());
        for key in keys {
            if matches!(self.resources.borrow().get(&key), Some(Res::Texture(_))) {
                self.remirror_shown_tag(key, "twin");
            }
        }
    }

    /// Draws and clears dropped so far because none of their targets has a host texture.
    pub fn no_targets(&self) -> u64 {
        self.no_targets.get()
    }

    /// Draws and dispatches dropped so far because they read a root parameter never set.
    pub fn unset_roots(&self) -> u64 {
        self.unset_roots.get()
    }

    /// Commands dropped so far because they name title memory outside every mapped pool.
    pub fn unmapped(&self) -> u64 {
        self.unmapped.get()
    }

    /// With `BAREMETAL_TRACE_TARGETS=1`: the `n` kinds of commands dropped most often at unmapped
    /// title memory so far (kind and error text, with their counts), and how many kinds there are.
    pub fn unmapped_kinds(&self, n: usize) -> (usize, Vec<(u64, String)>) {
        let kinds = self.unmapped_kinds.borrow();
        let mut top: Vec<(u64, String)> = kinds.iter().map(|(k, &c)| (c, k.clone())).collect();
        top.sort_unstable_by(|a, b| b.cmp(a));
        top.truncate(n);
        (kinds.len(), top)
    }

    /// Commands dropped so far because the host could not prepare them (not an unset root
    /// parameter, not unmapped memory).
    pub fn failed(&self) -> u64 {
        self.failed.get()
    }

    /// Passes handed to the backend so far (compute, render and blit; a clear is a render pass).
    pub fn passes(&self) -> u64 {
        self.passes.get()
    }

    /// Buffer heap entries promoted lazily to `texture_buffer` views so far.
    pub fn typed_views(&self) -> u64 {
        self.typed_views.get()
    }

    /// Resource heaps the title made (the host's own contract heap apart).
    pub fn resource_heaps(&self) -> usize {
        self.heaps.borrow().iter().filter(|h| h.kind == HeapKind::Resource).count()
    }

    /// Buffer heap entries across all resource heaps that currently hold a live `texture_buffer`
    /// view (overwriting an entry with `write_buffer` / `write_texture` or `clear_entry` drops it).
    pub fn live_typed_views(&self) -> usize {
        self.heaps
            .borrow()
            .iter()
            .map(|h| self.backend.heap_typed_views(&h.heap))
            .sum()
    }

    /// The table the pool observer keeps current; register it as (or call it from) the observer.
    pub fn memory(&self) -> Arc<PoolTable> {
        self.memory.clone()
    }

    /// The buffer and pool-mapping address of `[addr, addr + len)` of title memory.
    /// Outside every pool, a buffer in the host's own memory that holds the whole range.
    pub fn resolve(&self, addr: u64, len: u64) -> Result<(Rc<B::Buffer>, *const u8), String> {
        crate::native::freed::check(addr, len, "resolve");
        self.forget_released();
        match self.memory.resolve(addr, len) {
            Some((pool, ptr)) => match self.pool_range_buffer(pool.id, pool.base, pool.len, ptr, len)? {
                Some(buf) => Ok((buf, ptr)),
                // BAREMETAL_POOL_WINDOWS: longer than a window's buffer reaches.
                None => self.span(addr, len).map(|(buf, ptr, _)| (buf, ptr)),
            },
            None => self.own_buffer(addr, len)
                .map_or_else(|| self.span(addr, len).map(|(buf, ptr, _)| (buf, ptr)), Ok),
        }
    }

    /// [`Self::resolve`] for a heap entry: also the span the view is shown through, if it is
    /// (its key and the buffer's version), for [`Self::refresh_spans`], and the host-memory buffer
    /// key if it resolved through [`Self::own_buffer`].
    fn resolve_view(&self, addr: u64, len: u64) -> Result<ResolvedView<B::Buffer>, String> {
        self.forget_released();
        if self.fast_buffers && let Some((buf, ptr)) = self.resolve_pool_cached(addr, len)? {
            return Ok(ResolvedView { buf, ptr, span: None, own: None });
        }
        match self.memory.resolve(addr, len) {
            Some((pool, ptr)) => match self.pool_range_buffer(pool.id, pool.base, pool.len, ptr, len)? {
                Some(buf) => Ok(ResolvedView { buf, ptr, span: None, own: None }),
                // BAREMETAL_POOL_WINDOWS: longer than a window's buffer reaches: a span of its own.
                None => self.span(addr, len).map(|(buf, ptr, at)| ResolvedView { buf, ptr, span: Some(at), own: None }),
            },
            None => match self.own_buffer_key(addr, len) {
                Some((buf, ptr, key)) => Ok(ResolvedView { buf, ptr, span: None, own: Some(key) }),
                None => self.span(addr, len).map(|(buf, ptr, at)| ResolvedView {
                    buf,
                    ptr,
                    span: Some(at),
                    own: None,
                }),
            },
        }
    }

    /// The usual buffer view fits one mapping. Reuse its pool wrap without a mutex or hash
    /// lookup; otherwise binary-search the existing immutable, generation-tagged snapshot.
    fn resolve_pool_cached(&self, addr: u64, len: u64) -> Result<Option<ResolvedBuffer<B::Buffer>>, String> {
        Ok(self.resolve_pool_followed(addr, len)?.map(|(buf, ptr, _)| (buf, ptr)))
    }

    /// [`Self::resolve_pool_cached`], with the signature of the title's mappings under the view
    /// ([`Self::alias_signature`]) for [`Self::follow_title_pages`]: the one mapping's, kept with
    /// the mapping, where the view's pages are all in it (one walk of the pool table a mapping
    /// and pool-table generation, not one a view). `None` with `BAREMETAL_FOLLOW_POOL_VIEWS=0`.
    fn resolve_pool_followed(&self, addr: u64, len: u64) -> Result<Option<FollowedBuffer<B::Buffer>>, String> {
        let Some(end) = addr.checked_add(len.max(1)) else { return Ok(None) };
        let generation = self.memory.generation();
        let fits = |m: &Mapping| m.at <= addr && end <= m.at.saturating_add(m.len);
        // The signature of a view `m` holds: `m`'s own where the view's pages are all in `m`.
        let signature = |m: &Mapping, of_mapping: Option<u64>| {
            if !self.follow_pool_views { return None; }
            match Self::alias_range(addr, len) {
                Some((base, end)) if m.at <= base && end <= m.at.saturating_add(m.len) => of_mapping,
                _ => self.alias_signature(addr, len),
            }
        };
        // The reference remembers one mapping; a ring heap's views alternate over a few pools.
        let ways = if self.dense_entries { POOL_WAYS } else { 1 };
        {
            let mut last = self.last_pool.borrow_mut();
            if last.generation == generation {
                for i in 0..ways {
                    if let Some((m, buf, sig)) = &last.hits[i]
                        && fits(m)
                    {
                        let ptr = (m.base as u64 + m.offset + addr - m.at) as *const u8;
                        // BAREMETAL_POOL_WINDOWS: the buffer of the window the view is in, not
                        // the one the hit was cached with (another window of the mapping).
                        let buf = if super::windows::on() {
                            match self.pool_range_buffer(m.pool, m.base, m.pool_len as usize, ptr, len)? {
                                Some(b) => b,
                                None => return Ok(None),
                            }
                        } else {
                            buf.clone()
                        };
                        let found = (buf, ptr, signature(m, *sig));
                        if i != 0 { last.hits.swap(0, i); }
                        #[cfg(target_os = "macos")]
                        if self.trace_mirrors { frame_time::count(Metric::PoolLast, 1); }
                        return Ok(Some(found));
                    }
                }
            }
        }
        // One lookup in the pool table, not a snapshot of all of it (`mapping_list`): streaming
        // changes the table between draws, and a snapshot made again per change cost about a
        // fifth of the remirror time in the world (#537). `generation` was read before the
        // lookup, so a change after it only makes the hit below stale, never wrong.
        let Some(m) = self.memory.mapping_at(addr) else { return Ok(None) };
        if !fits(&m) { return Ok(None); } // multi-mapping runs/spans use the established resolver
        let ptr = (m.base as u64 + m.offset + addr - m.at) as *const u8;
        // A view longer than its window's buffer reaches takes the established resolver (a span).
        let Some(buf) = self.pool_range_buffer(m.pool, m.base, m.pool_len as usize, ptr, len)? else {
            return Ok(None);
        };
        let of_mapping = if self.follow_pool_views { self.memory.signature(m.at, m.len) } else { None };
        let mut last = self.last_pool.borrow_mut();
        if last.generation != generation {
            *last = PoolHits { generation, hits: Default::default() };
        }
        last.hits[..ways].rotate_right(1);
        last.hits[0] = Some((m, buf.clone(), of_mapping));
        #[cfg(target_os = "macos")]
        if self.trace_mirrors { frame_time::count(Metric::PoolSearch, 1); }
        Ok(Some((buf, ptr, signature(&m, of_mapping))))
    }

    /// Brings what heap entries show of title memory up to the pool table, once per change of it
    /// (every submission starts here; nothing changed is one comparison). A heap entry is written
    /// when the title writes its record or a bound table is checked, but a shader also loads
    /// entries no table binds (the culling shaders' scene buffer), and the title maps pages into
    /// such a view's range long after it wrote the record. So when the table changed:
    /// - each span's layout is compared with the range as it is mapped now, and the entries that
    ///   show a span whose layout changed, or a buffer since replaced, are mirrored again (which
    ///   makes the span again, [`Self::span`]);
    /// - entries left with the null view because their memory was not mapped are tried again;
    /// - a span no entry was written for again is dropped, and replaced buffers past
    ///   [`SPAN_GRACE`] are let go.
    fn refresh_spans(&self) {
        #[cfg(target_os = "macos")]
        let _refresh = Timer::new(Metric::RefreshSpans);
        // With every window in the table there is nothing a look would change.
        if super::windows::on() && !super::windows::all_live() {
            self.look_for_written_windows();
        }
        let now = self.submissions.get();
        {
            let mut retired = self.retired_spans.borrow_mut();
            // Marks only grow, so the oldest goes first.
            while retired.front().is_some_and(|&(at, mark, _)| span_may_go(at, mark, now, |m| self.backend.work_done(m))) {
                retired.pop_front();
            }
            // What the count alone would have let go here while work that may read it is queued.
            if let Some(&(at, Some(_), _)) = retired.front()
                && at + SPAN_GRACE <= now
            {
                static LATE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let n = LATE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if n <= 16 || n.is_power_of_two() {
                    tracing::info!(
                        submissions = now - at,
                        kept = retired.len(),
                        times = n,
                        "a replaced span buffer outlives the 64-submission count: work submitted before it has not finished"
                    );
                }
            }
        }
        let generation = self.memory.generation();
        let since = self.span_generation.replace(generation);
        if since == generation {
            if self.prune_idle_spans(now) > 0 {
                self.forget_stale_spans();
            }
            return;
        }
        self.drop_moved_snapshots(since, generation);
        // The spans whose range is mapped differently now (their buffers show the old pages).
        let mut stale: Vec<(usize, usize)> = Vec::new();
        let mut versions: HashMap<(usize, usize), u64> = HashMap::default();
        for (&k, s) in self.spans.borrow_mut().iter_mut() {
            if s.generation != generation {
                if self.memory.covering(k.0, k.0 + k.1) == s.layout {
                    s.generation = generation;
                } else {
                    stale.push(k);
                    continue;
                }
            }
            versions.insert(k, s.version);
        }
        // The entries left with the null view are tried again only where the mappings over their
        // range changed since the last look (the pool table's change log,
        // `PoolTable::changed_since`), rounded out to the title's 64 KiB pages (what `span` and
        // `title_alias` look at); all of them when the log does not reach back that far, or when
        // the host registered buffers of its own since (`own_buffer` may reach the range now).
        // Such an entry resolves through the mappings over its range alone, so the others fail
        // again as they did. The world remaps some range before nearly every submission, and
        // trying up to 4,096 such entries each time took ~10 ms a world frame under the lock.
        let own = self.own_made.get();
        let changed = (self.own_seen.replace(own) == own && since < generation)
            .then(|| self.memory.changed_since(since))
            .flatten();
        let touched = |&(addr, len): &(u64, u64)| match &changed {
            None => true,
            Some(c) => {
                const PAGE: u64 = 1 << 16;
                let a = (addr & !(PAGE - 1)) as usize;
                let b = addr.saturating_add(len).saturating_add(PAGE - 1) & !(PAGE - 1);
                let i = c.partition_point(|&(_, end)| end <= a);
                c.get(i).is_some_and(|&(start, _)| start < b as usize)
            }
        };
        // An entry that shows a span names the buffer it was given, and is written again when that
        // is no longer the span's buffer. That takes a span made again (`span`, which counts it in
        // `spans_made`) or one whose layout went stale here; the last look wrote again every entry
        // that named an older one. With neither since, no entry can name an old buffer, and the
        // entries are not gone through: thousands of them in a world heap's pages, ~3 ms a world
        // frame. The count is taken before the mirrors below, which may make spans again.
        let made = self.spans_made.get();
        let look = !stale.is_empty() || self.spans_looked.replace(made) != made;
        #[cfg(test)]
        if look { SPANNED_LOOKS.with(|n| n.set(n.get() + 1)); }
        let heaps: Vec<Rc<NativeHeap<B>>> = self.heaps.borrow().clone();
        let mut again = 0usize;
        for heap in heaps.iter().filter(|h| h.kind == HeapKind::Resource) {
            let mut entries: Vec<usize> = if look {
                heap.spanned
                    .borrow()
                    .iter()
                    .filter(|&(_, &(key, version))| versions.get(&key) != Some(&version))
                    .map(|(i, _)| i)
                    .collect()
            } else {
                Vec::new()
            };
            entries.extend(heap.unmapped.borrow().iter().filter(|(_, r)| touched(r)).map(|(&i, _)| i));
            #[cfg(test)]
            SPAN_REFRESH_TRIED.with(|n| n.set(n.get() + entries.len() as u64));
            entries.sort_unstable();
            entries.dedup();
            // LOCAL DIAG (not for commit, BAREMETAL_DIAG_SPAN_WAIT_GPU=1): the black-flash test: the
            // entries a remap makes us write again are written only once the GPU has run everything
            // submitted before (work in flight reads them as it runs).
            #[cfg(target_os = "macos")]
            if !entries.is_empty() && env_set!("BAREMETAL_DIAG_SPAN_WAIT_GPU") {
                let started = std::time::Instant::now();
                let idle = baremetal_metal::gfx::wait_flights(std::time::Duration::from_secs(2));
                static STATS: std::sync::Mutex<(u64, u64, f64, Option<std::time::Instant>)> = std::sync::Mutex::new((0, 0, 0.0, None));
                let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
                s.0 += 1;
                s.1 += entries.len() as u64;
                s.2 += started.elapsed().as_secs_f64() * 1000.0;
                if !idle || s.3.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(5)) {
                    tracing::info!(waits = s.0, entries = s.1, waited_ms = format!("{:.0}", s.2), idle, "DIAG_SPAN_WAIT_GPU: span entry rewrites that waited for the GPU since the last line");
                    *s = (0, 0, 0.0, Some(std::time::Instant::now()));
                }
            }
            let step = Self::step(heap.kind);
            for index in entries {
                again += 1;
                if let Err(e) = self.mirror(heap.start + index as u64 * step) {
                    tracing::debug!(error = %e, index, "a heap entry was not mirrored when title memory changed");
                }
            }
        }
        // What no entry asked for again shows nothing any more (its range starts unmapped now, or
        // the title's records moved on).
        let mut spans = self.spans.borrow_mut();
        let mut dropped = 0usize;
        for k in &stale {
            if spans.get(k).is_some_and(|s| s.generation != generation && self.memory.covering(k.0, k.0 + k.1) != s.layout)
                && let Some(old) = spans.remove(k)
            {
                dropped += 1;
                self.retired_spans.borrow_mut().push_back((now, self.backend.work_mark(), old.buf));
            }
        }
        if !stale.is_empty() {
            static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n <= 64 || n.is_power_of_two() {
                tracing::info!(
                    remapped = stale.len(),
                    entries = again,
                    dropped,
                    spans = spans.len(),
                    kept = self.retired_spans.borrow().len(),
                    times = n,
                    "title ranges shown through buffers of their own were mapped differently: their heap entries are written again"
                );
            }
        }
        drop(spans);
        let pruned = self.prune_idle_spans(now);
        if dropped > 0 || pruned > 0 {
            self.forget_stale_spans();
        }
    }

    /// The buffer and address of `[addr, addr + len)` where no single run of one pool shows it:
    /// a title maps 64 KiB physical pages into its reservations in any order and makes buffer
    /// views across them (the scene buffer its culling shaders take from the resource heap is
    /// one view of 174 MiB over a whole arena). The range's pages, as they are mapped now, are
    /// shown side by side in an alias of their own, which one buffer wraps; pages the title has
    /// not mapped read as zeros. The alias is made again when the title maps the range
    /// differently. `addr` itself must be mapped: a view of nothing stays unmapped.
    ///
    /// A buffer whose range was remapped is replaced here; the heap entries that still show the
    /// old one are found and written again by [`Self::refresh_spans`] before the next submission.
    /// Also returns the span's key and the buffer's version.
    /// Puts `key` first among [`Self::span_holders`] (moved up if it is there already).
    fn note_span_holder(&self, key: (usize, usize)) {
        let mut held = self.span_holders.get();
        let at = held.iter().position(|&k| k == key).unwrap_or(held.len() - 1);
        held[..=at].rotate_right(1);
        held[0] = key;
        self.span_holders.set(held);
    }

    fn span(&self, addr: u64, len: u64) -> Result<(Rc<B::Buffer>, *const u8, SpanRef), String> {
        const PAGE: usize = 1 << 16;
        let unmapped = || format!("title address {addr:#x}+{len:#x} {NOT_MAPPED}");
        let (Ok(a), Ok(n)) = (usize::try_from(addr), usize::try_from(len.max(1))) else {
            return Err(unmapped());
        };
        let Some(last) = a.checked_add(n).and_then(|e| e.checked_add(PAGE - 1)) else {
            return Err(unmapped());
        };
        let generation = self.memory.generation();
        let mut spans = self.spans.borrow_mut();
        // A span made for a longer view (the arena's) serves the views inside it: one of the
        // last found first, then a walk of all of them (any span that covers the range will do).
        let covers = |k: &(usize, usize)| k.1 != 0 && k.0 <= a && a + n <= k.0 + k.1;
        let holder = self.span_holders.get().into_iter().find(|k| covers(k) && spans.contains_key(k)).or_else(|| {
            let found = spans.keys().find(|k| covers(k)).copied();
            if let Some(k) = found {
                self.note_span_holder(k);
            }
            found
        });
        let (start, size) = holder.unwrap_or((a & !(PAGE - 1), (last & !(PAGE - 1)) - (a & !(PAGE - 1))));
        if size > SPAN_LIMIT {
            return Err(unmapped());
        }
        if let Some(s) = spans.get_mut(&(start, size))
            && s.generation == generation
        {
            s.used = self.submissions.get();
            return Ok((s.buf.clone(), s.base.wrapping_add(a - start).cast_const(), ((start, size), s.version)));
        }
        // `BAREMETAL_POOL_WINDOWS_TEXTURES_OUT`: GPU work names the windows under a new span: none of
        // them is left out of the page table from now on.
        if super::windows::textures_out() {
            let w = super::windows::window();
            let mut back = false;
            let mut live = self.windows.borrow_mut();
            for (pool, off, n) in self.memory.pool_ranges(start as u64, size as u64) {
                for win in off / w..=(off + n.max(1) - 1) / w {
                    back |= live.name(pool, win);
                }
            }
            drop(live);
            if back {
                self.table_words_stale();
            }
        }
        let layout = self.memory.covering(start, start + size);
        // Spans implement the pool-offset contract's whole 64 KiB title pages. A smaller
        // mapping is not one of those pages: heap views may still use a direct title wrap,
        // but a gap in that wrap must leave the whole view null, not become a partial span.
        // Pool bases need only be host-page aligned; their absolute addresses are not title VAs.
        if layout.iter().any(|&(at, n, ..)| !(at - start).is_multiple_of(PAGE) || !n.is_multiple_of(PAGE)) {
            return Err(unmapped());
        }
        if !layout.iter().any(|&(at, n, ..)| at <= a && a < at + n) {
            return Err(unmapped());
        }
        if let Some(s) = spans.get_mut(&(start, size))
            && s.layout == layout
        {
            s.generation = generation;
            s.used = self.submissions.get();
            return Ok((s.buf.clone(), s.base.wrapping_add(a - start).cast_const(), ((start, size), s.version)));
        }
        let pieces: Vec<(usize, *mut u8, usize)> =
            layout.iter().map(|&(at, n, _, from)| (at - start, from as *mut u8, n)).collect();
        // A backend without such buffers leaves the range as unreachable as it was (the command
        // is dropped and counted with the unmapped ones).
        let (buf, base) = self.backend.wrap_title_span(size, &pieces).map_err(|e| {
            tracing::debug!(error = %e, "no buffer over a title range of several pool runs");
            unmapped()
        })?;
        let buf = Rc::new(buf);
        let mapped: usize = layout.iter().map(|p| p.1).sum();
        let mut pools: Vec<usize> = layout.iter().map(|p| p.2).collect();
        pools.sort_unstable();
        pools.dedup();
        let made = self.spans_made.get() + 1;
        self.spans_made.set(made);
        if made <= 64 || made.is_power_of_two() {
            tracing::info!(
                start = format!("{start:#x}"),
                size = format!("{size:#x}"),
                mapped = format!("{mapped:#x}"),
                pieces = pieces.len(),
                pools = pools.len(),
                made,
                "a title range over several pool runs is shown through a buffer of its own"
            );
        }
        self.note_span_holder((start, size));
        if let Some(old) = spans.insert((start, size), Span { buf: buf.clone(), base, layout, generation, version: made, used: self.submissions.get() }) {
            self.retired_spans.borrow_mut().push_back((self.submissions.get(), self.backend.work_mark(), old.buf));
        }
        Ok((buf, base.wrapping_add(a - start).cast_const(), ((start, size), made)))
    }



    /// As [`Self::resolve`], falling back to [`Self::title_alias`] when `[addr, addr + len)` is
    /// mapped without gaps across non-adjacent pool pages or multiple pools.
    pub fn resolve_or_alias(&self, addr: u64, len: u64) -> Result<(Rc<B::Buffer>, *const u8), String> {
        self.resolve(addr, len).or_else(|e| {
            self.title_alias(addr, len)
                .map(|(b, p, _)| (b, p))
                .ok_or(e)
        })
    }

    /// Pays on the CPU the value writes of lists that will never reach the GPU (their queue has
    /// no backend queue): as for a submission that never committed ([`Self::execute`]), no GPU
    /// work of theirs is in flight, and a waiter on one has no other way to go on (#80, #532).
    pub fn pay_fills_on_cpu(&self, lists: &[&NativeList<B>]) -> usize {
        let mut paid = 0usize;
        for c in lists.iter().flat_map(|l| &l.cmds) {
            let Cmd::Fill { dst, len, value } = c else { continue };
            match self.resolve_or_alias(*dst, *len as u64) {
                Ok((_, ptr)) => {
                    // SAFETY: the range lies inside a mapped pool's title memory: it resolved.
                    unsafe { std::ptr::write_bytes(ptr.cast_mut(), *value, *len) };
                    #[cfg(target_os = "macos")]
                    super::note_texture_write(*dst as usize, *len);
                    paid += 1;
                }
                Err(e) => lost_fill(c, &e),
            }
        }
        if paid > 0 {
            std::sync::atomic::fence(Ordering::Release);
        }
        paid
    }

    /// Resolves the mapped prefix of `[addr, addr + len)` for a hardware vertex or index buffer
    /// view: uses the pool buffer directly when all mapped pages of the view follow linearly in one
    /// pool, wraps the title's own virtual pages via [`Self::title_alias`] when the mapped prefix
    /// spans descending or scattered pool pages (even if a reserved buffer's `SizeInBytes` extends
    /// past its mapped tail), and falls back to [`Self::own_buffer`] outside every pool.
    pub fn resolve_span(&self, addr: u64, len: u64) -> Result<(Rc<B::Buffer>, *const u8), String> {
        let len = len.max(1);
        crate::native::freed::check(addr, len, "resolve");
        self.forget_released();
        match self.memory.resolve_prefix(addr, len) {
            Some(super::memory::ResolvedPrefix::Linear(pool, ptr)) => {
                match self.pool_range_buffer(pool.id, pool.base, pool.len, ptr, len)? {
                    Some(buf) => Ok((buf, ptr)),
                    // BAREMETAL_POOL_WINDOWS: longer than a window's buffer reaches: an alias of
                    // the range's own pages.
                    None => match self.title_alias(addr, len) {
                        Some((buf, ptr, _)) => Ok((buf, ptr)),
                        None => self.resolve(addr, len),
                    },
                }
            }
            Some(super::memory::ResolvedPrefix::Scattered(covered)) => {
                if let Some((buf, ptr, _)) = self.title_alias(addr, covered) {
                    Ok((buf, ptr))
                } else {
                    self.resolve(addr, 1)
                }
            }
            None => self
                .own_buffer(addr, len)
                .or_else(|| self.own_buffer(addr, 1))
                .ok_or_else(|| format!("title address {addr:#x}+{len:#x} {NOT_MAPPED}")),
        }
    }

    /// The wrap of the host-memory buffer ([`Self::register_own_buffer`]) holding all of
    /// `[addr, addr + len)`, made at first use and dropped when the buffer is released. It is kept
    /// out of the pool table, so the page table, the view pairs, the pool generation and the
    /// texture placement that walk it never take host memory for title memory.
    // shortcut: only the buffer starting nearest below `addr` is tried, so of buffers placed
    // over one another in a heap an outer one is missed (the command stays refused); look
    // further back if a title roots views in such a buffer.
    fn own_buffer(&self, addr: u64, len: u64) -> Option<(Rc<B::Buffer>, *const u8)> {
        self.own_buffer_key(addr, len).map(|(buf, ptr, _)| (buf, ptr))
    }

    fn own_buffer_key(&self, addr: u64, len: u64) -> Option<(Rc<B::Buffer>, *const u8, usize)> {
        let end = addr.checked_add(len.max(1))?;
        let mut own = self.own.borrow_mut();
        let (&(start, key), entry) = own.range_mut(..=(addr, usize::MAX)).next_back()?;
        if end > entry.stop {
            return None;
        }
        if entry.wrap.is_none() {
            let (base, top) = Self::alias_range(start, entry.stop - start)?;
            let released = Arc::new(AtomicBool::new(false));
            let buf = Rc::new(
                self.backend
                    .wrap_title_memory_tracked(base as *mut u8, (top - base) as usize, released.clone())
                    .ok()?,
            );
            entry.wrap = Some(OwnWrap { buf, released, guard: OwnWrapGuard::new() });
        }
        Some((entry.wrap.as_ref()?.buf.clone(), addr as *const u8, key))
    }

    /// Whether a host-memory buffer holds `addr`: [`Self::own_buffer`]'s lookup without making
    /// or caching its wrap (`BAREMETAL_TRACE_SILENT` only asks).
    fn has_own_buffer(&self, addr: u64) -> bool {
        self.own.borrow().range(..=(addr, usize::MAX)).next_back().is_some_and(|(_, entry)| addr < entry.stop)
    }

    /// Drops what the host keeps of pools released since the last call: their buffers, invalidated
    /// title aliases, cached descriptors, and reserved pair slots (free for other pools from now
    /// on). [`Self::released_pools`] lists them.
    fn forget_released(&self) {
        let generation = self.memory.generation();
        if self.release_generation.replace(generation) == generation { return; }
        let gone = self.memory.take_released();
        if gone.is_empty() {
            return;
        }
        // Purge cached descriptor snapshots from earlier pool-table generations now so
        // `mirror_cache` cannot pin a released pool's or stale alias's buffer across unmap.
        self.mirror_cache.borrow_mut().retain(|record, c| {
            let keep = c.current_memory(generation);
            self.note_cache_removal(*record, keep);
            keep
        });
        let mut kept = Vec::new();
        // A wrap over pages of a released pool no longer matches the mappings there: later
        // mirrors make new ones, while removed wraps stay in `held_pools` until GPU work finishes.
        // The others stay, so a heap entry mirrored again reuses its wrap (dropping them all made
        // a new 174 MB wrap at each release, while the old ones stayed alive in the heap entries
        // and in-flight work: Metal's count rose by gigabytes).
        {
            let mut aliases = self.aliases.borrow_mut();
            let mut stale = Vec::new();
            for (&(base, end), (sig, g, _, _)) in aliases.iter_mut() {
                if self.memory.signature(base, end - base) == Some(*sig) {
                    *g = generation;
                } else {
                    stale.push((base, end));
                }
            }
            for key in stale {
                if let Some((_, _, _, buf)) = aliases.remove(&key) {
                    kept.push(buf);
                }
            }
        }
        *self.last_pool.borrow_mut() = Default::default();
        // Its buffers must not outlive the release (as `last_pool`'s).
        self.args_memo.borrow_mut().revalidate(u64::MAX, 0);
        let mut freed_pairs = Vec::new();
        let contract_heap = {
            let mut buffers = self.buffers.borrow_mut();
            let mut c = self.contract.borrow_mut();
            for &id in &gone {
                kept.extend(buffers.remove(&id));
                freed_pairs.extend(c.pairs.release(id));
            }
            // BAREMETAL_POOL_WINDOWS: the pool's window buffers go as its buffer does.
            let mut windows = self.window_bufs.borrow_mut();
            let mut live = self.windows.borrow_mut();
            for &id in &gone {
                let keys: Vec<(usize, u64)> = windows.keys().filter(|k| k.0 == id).copied().collect();
                for k in keys {
                    kept.extend(windows.remove(&k));
                }
                live.release(id);
            }
            c.heap.clone()
        };
        // Immediately overwrite released pair slots with the null view on every heap that already
        // wrote pairs, so an idle heap (or one whose next shader lacks `memory`/`root_views`) does
        // not retain the released pool's buffer in its residency set across `let_go_of_pool`.
        self.null_pairs(&freed_pairs, contract_heap.as_ref());
        self.held_pools.borrow_mut().push_back(HeldPools {
            release_gen: generation,
            mark: self.backend.work_mark(),
            flushed: false,
            buffers: kept,
            ids: gone.clone(),
        });
        self.released.borrow_mut().extend(gone);
        self.let_go_of_pools();
    }

    /// Lets go of released pools once heap entries have followed the release, dirty heap sets have
    /// been reconciled into the backend's completion queue, and the work submitted before then has
    /// finished: their buffers (and invalidated aliases), and the pools' own mappings
    /// (`memory::let_go_of_pool`, which unmaps them). A buffer over a pool is reached by heap
    /// entries and the residency set, which retain nothing, so unmapping a pool while a heap or
    /// queued command buffer still references it faults the GPU ("MMU interrupt", docs/hang-notes.md).
    fn let_go_of_pools(&self) {
        let has_heaps = !self.heaps.borrow().is_empty();
        let followed = self.followed.get();
        let mut flushed_now = false;
        loop {
            let gone = {
                let mut held = self.held_pools.borrow_mut();
                let Some(front) = held.front_mut() else { break };
                if has_heaps && followed < front.release_gen {
                    break;
                }
                if !front.flushed {
                    if !flushed_now {
                        for heap in self.heaps.borrow().iter() {
                            self.backend.flush_heap(&heap.heap);
                        }
                        if let Some(heap) = &self.contract.borrow().heap {
                            self.backend.flush_heap(&heap.heap);
                        }
                        flushed_now = true;
                    }
                    front.mark = self.backend.work_mark();
                    front.flushed = true;
                }
                if pool_may_go(front.mark, |m| self.backend.work_done(m)) {
                    held.pop_front()
                } else {
                    None
                }
            };
            let Some(batch) = gone else { break };
            self.backend.reclaim_completed();
            drop(batch.buffers);
            for id in batch.ids {
                super::memory::let_go_of_pool(id);
            }
        }
    }

    /// Pools released since the last call (for what the title side keeps of them).
    pub(crate) fn released_pools(&self) -> Vec<usize> {
        self.forget_released();
        std::mem::take(&mut self.released.borrow_mut())
    }

    /// A buffer over the title's own addresses `[addr, addr + len)`, for a buffer view whose range
    /// is not one linear run of a pool but which the title maps without a gap: title memory is
    /// mapped at its own addresses in this process, so the view wraps those (whole 16 KiB host
    /// pages, the alignment the no-copy wrap needs, also under Rosetta's 4 KiB pages; the title's
    /// own pages are 64 KiB). The G-buffer's culling programs read
    /// their instances through a heap view of 174 MB whose pages the title mapped from scattered
    /// pool pages (#258); the null view gave them zeros. A wrap is reused while the mappings under
    /// it are the same ([`PoolTable::signature`]), made again when they change; every wrap a heap
    /// entry shows is kept, plus up to 1024 small wraps (`< 16 MiB`, e.g. multi-page vertex/index
    /// buffers) and 64 large wraps (`>= 16 MiB`), and those over a released pool's pages are
    /// dropped. A range with a gap stays the null view. A wrap keeps
    /// the physical pages it was made over, so the heap entries that show one are mirrored again
    /// when the title's mappings under them change ([`Self::follow_title_pages`]).
    // shortcut: a range partly unmapped is the null view as a whole (zeros), where a reserved
    // resource reads zeros only at its unmapped tiles (D3D12 tier 2); give such a range a wrap of
    // its own with zero pages in the holes if a title reads a view it maps sparsely.
    fn title_alias(&self, addr: u64, len: u64) -> Option<(Rc<B::Buffer>, *const u8, u64)> {
        const LARGE_BYTES: u64 = 16 << 20;
        static USE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let (base, end) = Self::alias_range(addr, len)?;
        let generation = self.memory.generation();
        let now = USE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut aliases = self.aliases.borrow_mut();
            if let Some((sig, g, used, b)) = aliases.get_mut(&(base, end))
                && *g == generation
            {
                *used = now;
                return Some((b.clone(), addr as *const u8, *sig));
            }
        }
        let Some(sig) = self.alias_signature(base, end - base) else {
            // A real gap: the title maps nothing at part of the view. It stays the null view.
            static GAPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            // The first 64, then the 128th, 256th...: how many there are later in a run too. Whether
            // the range is readable in this process (memory the title can use that the pool table
            // does not hold) or not (nothing there yet), and how much of it the pool table holds.
            static READABLE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let readable = super::readable(addr, len);
            let r = READABLE.fetch_add(u32::from(readable), std::sync::atomic::Ordering::Relaxed) + u32::from(readable);
            let n = GAPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n <= 64 || n.is_power_of_two() {
                let pooled = self.memory.mapped_len(addr as usize, len as usize);
                tracing::info!(addr = format!("{addr:#x}"), len, n, readable, readable_so_far = r, pooled, "a buffer view over title memory with a gap stays the null view");
            }
            return None;
        };
        {
            let mut aliases = self.aliases.borrow_mut();
            if let Some((s, g, used, b)) = aliases.get_mut(&(base, end))
                && *s == sig
            {
                *g = generation;
                *used = now;
                return Some((b.clone(), addr as *const u8, sig));
            }
        }
        // What a large wrap costs (#267 review): the process footprint and Metal's own count.
        #[cfg(target_os = "macos")]
        let footprint = baremetal_platform::mem::footprint;
        #[cfg(not(target_os = "macos"))]
        let footprint = || 0usize;
        let measure = || (footprint(), self.backend.allocated_bytes());
        let before = (len >= LARGE_BYTES).then(measure);
        let buf = Rc::new(self.backend.wrap_title_alias(base as *mut u8, (end - base) as usize).ok()?);
        if let Some(before) = before {
            static BIG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if BIG.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 32 {
                let after = measure();
                tracing::info!(addr = format!("{addr:#x}"), len, signature = format!("{sig:#x}"), footprint_before = before.0, footprint_after = after.0, metal_before = before.1, metal_after = after.1, "a large buffer view wraps the title's own pages");
            }
        }
        let large = end - base >= LARGE_BYTES;
        self.prune_aliases(large);
        self.aliases.borrow_mut().insert((base, end), (sig, generation, now, buf.clone()));
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::info!(addr = format!("{addr:#x}"), len, "a buffer view not linear in its pool reads the title's own mapping (first time)");
        });
        Some((buf, addr as *const u8, sig))
    }

    fn prune_aliases(&self, large: bool) {
        const LIMITS: [usize; 2] = [1024, 64];
        const LARGE_BYTES: u64 = 16 << 20;
        const BATCH: [usize; 2] = [128, 4];
        let mut new = self.new_aliases.get();
        new[usize::from(large)] += 1;
        if new[0] < BATCH[0] && new[1] < BATCH[1] {
            self.new_aliases.set(new);
            return;
        }
        self.new_aliases.set([0; 2]);
        let mut aliases = self.aliases.borrow_mut();
        let mut counts = [0usize; 2];
        for &(base, end) in aliases.keys() {
            counts[usize::from(end - base >= LARGE_BYTES)] += 1;
        }
        if counts[0] < LIMITS[0] && counts[1] < LIMITS[1] {
            return;
        }
        // Keep any wrap already named by a descriptor so other descriptors can reuse it.
        let mut shown = std::collections::HashSet::new();
        for heap in self.heaps.borrow().iter() {
            shown.extend(heap.title_views.borrow().values().filter_map(|&(addr, len, sig)| {
                Some((Self::alias_range(addr, len)?, sig?))
            }));
        }
        let mut unused = [Vec::new(), Vec::new()];
        for (&range, &(sig, _, used, _)) in aliases.iter() {
            if !shown.contains(&(range, sig)) {
                unused[usize::from(range.1 - range.0 >= LARGE_BYTES)].push((used, range));
            }
        }
        for (class, unused) in unused.iter_mut().enumerate() {
            unused.sort_unstable();
            let excess = counts[class].saturating_sub(LIMITS[class] - 1);
            for (_, range) in unused.iter().take(excess) {
                aliases.remove(range);
            }
        }
    }

    /// The whole 16 KiB host pages a wrap of `[addr, addr + len)` covers (the alignment the
    /// no-copy wrap needs, also under Rosetta's 4 KiB pages), as `(start, end)`.
    fn alias_range(addr: u64, len: u64) -> Option<(u64, u64)> {
        const PAGE: u64 = 1 << 14;
        if addr == 0 || len == 0 {
            return None;
        }
        let end = addr.checked_add(len)?.checked_add(PAGE - 1)? & !(PAGE - 1);
        Some((addr & !(PAGE - 1), end))
    }

    /// The signature of the title's mappings under a wrap of `[addr, addr + len)`; `None` where
    /// part of it is not mapped.
    fn alias_signature(&self, addr: u64, len: u64) -> Option<u64> {
        let (base, end) = Self::alias_range(addr, len)?;
        #[cfg(test)]
        SIGNATURES.with(|n| n.set(n.get() + 1));
        self.memory.signature(base, end - base)
    }

    /// Mirrors again, once per pool-table change and before the work that reads them, the heap
    /// buffer views over title memory whose pages changed since they were written: a view one
    /// pool run holds or a wrap whose mappings the title changed or removed, and a null view whose
    /// gap the title has mapped since. A shader can load such an entry from the heap itself (the
    /// G-buffer culling programs' 174 MB view, #258), so no bound table brings it back to
    /// [`Self::remirror_tables`], and the title writes the entry once, early, while it keeps
    /// mapping pages into the range. Costs one comparison while the pool table is unchanged.
    fn follow_title_pages(&self) {
        let generation = self.memory.generation();
        let since = self.followed.replace(generation);
        if since == generation {
            return;
        }
        // BAREMETAL_FOLLOW_CHANGED (on by default; `=0` walks every view as before): only the
        // views over ranges whose mappings changed since the last look are walked (the pool
        // table's change log, `PoolTable::changed_since`); every view when the log does not reach
        // back that far. Measured before: this look ran about 5 times a world frame over ~800,000
        // views, the bulk of ~65 ms a frame of submission bookkeeping under the lock. The views
        // are found through the heap's address index (`TitleViews::near`), not by walking all.
        let changed = if self.follow_changed { self.memory.changed_since(since) } else { None };
        let touches = |range: (u64, u64)| match &changed {
            None => true,
            Some(c) => {
                let (a, b) = (range.0 as usize, range.1 as usize);
                // The first change ending after `a`; it touches when it starts before `b`.
                let i = c.partition_point(|&(_, end)| end <= a);
                c.get(i).is_some_and(|&(start, _)| start < b)
            }
        };
        if changed.as_ref().is_some_and(|c| c.is_empty()) {
            return;
        }
        let heaps: Vec<Rc<NativeHeap<B>>> = self.heaps.borrow().clone();
        // The 1st, 10th, 100th... look: the large views followed and their signatures now.
        static LOOKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let looks = LOOKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if matches!(looks, 1 | 10 | 100 | 1_000 | 10_000 | 100_000 | 1_000_000) {
            let large: Vec<String> = heaps
                .iter()
                .flat_map(|h| h.title_views.borrow().iter().filter(|v| v.1.1 >= 16 << 20).map(|(i, &(a, l, _))| format!("{i}: {a:#x}+{l:#x} {:?}", self.alias_signature(a, l).map(|s| format!("{s:#x}")))).collect::<Vec<_>>())
                .collect();
            tracing::info!(looks, generation, ?large, "following the title's pages under heap buffer views");
        }
        // The title copies one view into many entries (54 of the 174 MiB one in a world run): each
        // range's walk is made once a look (about 3 ms a look before, the pool table locked).
        let mut walked: HashMap<(u64, u64), Option<u64>> = HashMap::default();
        let mut visited = 0u64;
        for heap in heaps {
            let mut views = heap.title_views.borrow_mut();
            let mut check = |index: usize, &(addr, len, was): &TitleView| {
                visited += 1;
                let now = match Self::alias_range(addr, len) {
                    Some(range) if !touches(range) => return None,
                    Some(range) => *walked.entry(range).or_insert_with(|| self.alias_signature(addr, len)),
                    None => None,
                };
                (now != was).then_some((index, addr, len, was, now))
            };
            let moved: Vec<_> = match &changed {
                Some(c) => views.near(c).into_iter().filter_map(|i| check(i, views.get(&i)?)).collect(),
                None => views.iter().filter_map(|(i, v)| check(i, v)).collect(),
            };
            drop(views);
            // LOCAL DIAG (not for commit, BAREMETAL_DIAG_SPAN_WAIT_GPU=1): as for spans: entries a
            // remap makes us write again are written once the GPU has run everything before.
            #[cfg(target_os = "macos")]
            if !moved.is_empty() && env_set!("BAREMETAL_DIAG_SPAN_WAIT_GPU") {
                let started = std::time::Instant::now();
                let idle = baremetal_metal::gfx::wait_flights(std::time::Duration::from_secs(2));
                static STATS: std::sync::Mutex<(u64, u64, f64, Option<std::time::Instant>)> = std::sync::Mutex::new((0, 0, 0.0, None));
                let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
                s.0 += 1;
                s.1 += moved.len() as u64;
                s.2 += started.elapsed().as_secs_f64() * 1000.0;
                if !idle || s.3.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(5)) {
                    tracing::info!(waits = s.0, entries = s.1, waited_ms = format!("{:.0}", s.2), idle, "DIAG_SPAN_WAIT_GPU: alias view rewrites that waited for the GPU since the last line");
                    *s = (0, 0, 0.0, Some(std::time::Instant::now()));
                }
            }
            for (index, addr, len, was, now) in moved {
                #[cfg(test)]
                FOLLOW_MIRRORED.with(|m| m.borrow_mut().push(index));
                let handle = heap.start + index as u64 * Self::step(heap.kind);
                let result = self.mirror(handle);
                if let Ok(false) = result {
                    // The old buffer view's title mappings changed or disappeared and the slot's
                    // record is no longer a valid view (e.g. zeroed or overwritten with foreign
                    // bytes): clear the stale backend entry so a released pool or alias buffer is
                    // not left retained in the heap or its residency set.
                    heap.typed_pending.borrow_mut().set(index, false, false);
                    heap.shows(index, None);
                    self.backend.clear_entry(&heap.heap, index);
                    heap.title_views.borrow_mut().remove(&index);
                }
                // Large views apart, so the few that matter are not lost among small ones.
                static LARGE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                static SMALL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let logged = if len >= 16 << 20 { &LARGE } else { &SMALL };
                if logged.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 64 {
                    let sig = |s: Option<u64>| s.map(|s| format!("{s:#x}"));
                    tracing::info!(index, addr = format!("{addr:#x}"), len, was = ?sig(was), now = ?sig(now), ?result, "a heap buffer view's title pages changed: mirrored again");
                }
            }
        }
        #[cfg(test)]
        FOLLOW_VISITS.with(|n| n.set(n.get() + visited));
        #[cfg(target_os = "macos")]
        if self.trace_mirrors { frame_time::count(Metric::FollowVisited, visited); }
        let _ = visited;
    }

    /// What the host keeps besides texture copies, for `BAREMETAL_TRACE_MEMORY`: buffers over pools
    /// (they wrap title memory: no memory of their own), span buffers and wraps of the title's
    /// own pages (aliases of title pages: no memory of their own either), the host's own buffers
    /// (committed and heap-placed resources: memory of their own), released pools still held for
    /// work in flight, depth textures and twins, and Metal's whole count.
    pub(crate) fn buffer_breakdown(&self) -> String {
        let mib = |b: u64| b >> 20;
        let pools = self.buffers.borrow().len();
        let tables = self.memory.mappings().1;
        let mut pool_lens: HashMap<usize, usize> = HashMap::default();
        for (_, _, p, _) in &tables {
            pool_lens.insert(p.id, p.len);
        }
        let pool_bytes: u64 = pool_lens.values().map(|&l| l as u64).sum();
        let spans = self.spans.borrow();
        let span_bytes: u64 = spans.keys().map(|&(_, size)| size as u64).sum();
        let retired = self.retired_spans.borrow().len();
        let aliases = self.aliases.borrow();
        let alias_bytes: u64 = aliases.keys().map(|&(b, e)| e - b).sum();
        let own = self.own.borrow();
        let own_bytes: u64 = own.iter().map(|(&(start, _), entry)| entry.stop - start).sum();
        let own_wrapped = own.values().filter(|entry| entry.wrap.is_some()).count();
        let held = self.held_pools.borrow();
        let held_pools: usize = held.iter().map(|b| b.ids.len()).sum();
        let depths = self.depths.borrow();
        let depth_bytes: u64 = depths.values().map(|(t, _)| self.backend.texture_bytes(t)).sum();
        let twins = self.twins.borrow();
        let twin_bytes: u64 = twins.values().flatten().map(|t| self.backend.texture_bytes(&t.depth)).sum();
        format!(
            "metal allocated {} MiB; title pools mapped {} ({} MiB), wrapped {pools}; span buffers {} ({} MiB of title pages), replaced and kept {retired}; wraps of title pages {} ({} MiB); host buffers {} ({} MiB, {own_wrapped} wrapped); released pools held for work in flight {held_pools} in {} batches; depth textures {} ({} MiB), twins {} ({} MiB)",
            mib(self.backend.allocated_bytes()),
            pool_lens.len(), mib(pool_bytes),
            spans.len(), mib(span_bytes),
            aliases.len(), mib(alias_bytes),
            own.len(), mib(own_bytes),
            held.len(),
            depths.len(), mib(depth_bytes),
            twins.values().flatten().count(), mib(twin_bytes),
        )
    }

    /// Where title range `[addr, addr + len)` lies now, for diagnostics: its pool and offset, the
    /// span buffer that shows it, or neither.
    fn describe_title(&self, addr: u64, len: usize) -> String {
        if let Some((pool, ptr)) = self.memory.resolve(addr, len as u64) {
            return format!("title {addr:#x}+{len} pool {} (len {:#x}) off {:#x}", pool.id, pool.len, ptr as usize - pool.base);
        }
        let a = addr as usize;
        let spans = self.spans.borrow();
        if let Some((&(start, size), s)) = spans.iter().find(|&(&(start, size), _)| a >= start && a + len <= start + size) {
            return format!("title {addr:#x}+{len} span {start:#x}+{size:#x} v{} off {:#x}", s.version, a - start);
        }
        format!("title {addr:#x}+{len} own or unknown memory")
    }

    /// `BAREMETAL_POOL_WINDOWS`: the buffer over window `w` of pool `id` (its own mapping at `base`,
    /// `len` bytes) and the next window, made the first time; the window is live from now on.
    fn window_buffer(&self, id: usize, base: usize, len: usize, w: u64) -> Result<Rc<B::Buffer>, String> {
        self.windows.borrow_mut().mark(id, len as u64, w);
        if let Some(b) = self.window_bufs.borrow().get(&(id, w)) {
            return Ok(b.clone());
        }
        let (from, size) = super::windows::buffer_span(len as u64, w);
        let buf = Rc::new(self.backend.wrap_title_memory((base + from as usize) as *mut u8, size as usize)?);
        self.window_bufs.borrow_mut().insert((id, w), buf.clone());
        Ok(buf)
    }

    /// The buffer that shows `[ptr, ptr + size)` of pool `id` (its own mapping at `base`, `len`
    /// bytes): the pool's, or with `BAREMETAL_POOL_WINDOWS` the buffer of the window `ptr` is in.
    /// `None` when the range reaches past that buffer: the caller shows it through a buffer of its
    /// own range instead (a span or an alias), never through the whole pool.
    fn pool_range_buffer(&self, id: usize, base: usize, len: usize, ptr: *const u8, size: u64) -> Result<Option<Rc<B::Buffer>>, String> {
        if !super::windows::on() {
            return self.pool_buffer(id, base, len).map(Some);
        }
        let at = (ptr as usize).wrapping_sub(base) as u64;
        // GPU work names these windows (a view, a root view, the span the caller makes when the range
        // crosses a window's end): none of them is left out of the page table from now on.
        if super::windows::textures_out() {
            let mut back = false;
            let mut live = self.windows.borrow_mut();
            for w in super::windows::of(at)..=super::windows::of(at + size.max(1) - 1) {
                back |= live.mark_named(id, len as u64, w);
            }
            drop(live);
            if back {
                self.table_words_stale();
            }
        }
        if !super::windows::fits(len as u64, at, size) {
            return Ok(None);
        }
        self.window_buffer(id, base, len, super::windows::of(at)).map(Some)
    }

    /// `BAREMETAL_POOL_WINDOWS_TEXTURES_OUT`: pool `pool`'s trap page, made the first time.
    fn trap_page(&self, pool: usize) -> Result<Rc<Pages<B>>, String> {
        if let Some(p) = self.traps.borrow().get(&pool) {
            return Ok(p.clone());
        }
        let page = Rc::new(Pages::new(&self.backend, addr::PAGE as usize)?);
        self.traps.borrow_mut().insert(pool, page.clone());
        Ok(page)
    }

    /// The next page table of every heap is built whole: the windows left out changed.
    fn table_words_stale(&self) {
        for heap in self.heaps.borrow().iter() {
            *heap.table_words.borrow_mut() = None;
        }
        if let Some(heap) = &self.contract.borrow().heap {
            *heap.table_words.borrow_mut() = None;
        }
    }

    /// `BAREMETAL_POOL_WINDOWS_TEXTURES_OUT`: leaves the windows of `want` (pool id, window) out of
    /// the page table from now on, less those GPU work named, and puts the others back
    /// ([`super::windows::Live::exclude`]). The pairs of the windows newly left out are freed and
    /// their buffers let go as a released pool's are: once no heap entry shows them and the work
    /// submitted before has finished, so their pages are no longer kept resident for the GPU.
    /// Returns how many windows went out.
    pub(super) fn exclude_windows(&self, want: std::collections::HashSet<(usize, u64)>) -> usize {
        let before = self.windows.borrow().excluded_version;
        let added = self.windows.borrow_mut().exclude(want);
        if self.windows.borrow().excluded_version == before {
            return 0;
        }
        self.table_words_stale();
        if !added.is_empty() {
            self.let_windows_go(&added);
        }
        added.len()
    }

    /// Windows `back` go back into the page table at its next build (memory written there).
    pub(super) fn include_windows(&self, back: &[(usize, u64)]) {
        if self.windows.borrow_mut().include(back) {
            self.table_words_stale();
        }
    }

    /// Windows left out now.
    pub(super) fn excluded_windows(&self) -> usize {
        self.windows.borrow().excluded_count()
    }

    /// `BAREMETAL_POOL_WINDOWS_TEXTURES_OUT`: pools whose trap page the GPU wrote since the last
    /// check. Their windows go back in for good and the page is zeroed. How many pools.
    pub(super) fn check_traps(&self) -> usize {
        let hit: Vec<usize> = self
            .traps
            .borrow()
            .iter()
            .filter(|(_, p)| {
                // SAFETY: the trap page is `PAGE` bytes of the host's own buffer.
                let bytes = unsafe { std::slice::from_raw_parts(p.ptr().cast_const(), addr::PAGE as usize) };
                bytes.iter().any(|&b| b != 0)
            })
            .map(|(&id, _)| id)
            .collect();
        for &id in &hit {
            tracing::warn!(pool = id, "the GPU wrote a pool window left out of the page table: its windows go back in for good (BAREMETAL_POOL_WINDOWS_TEXTURES_OUT)");
            self.windows.borrow_mut().trap_hit(id);
            if let Some(p) = self.traps.borrow().get(&id) {
                // SAFETY: as above.
                unsafe { std::ptr::write_bytes(p.ptr(), 0, addr::PAGE as usize) };
            }
        }
        if !hit.is_empty() {
            self.table_words_stale();
        }
        hit.len()
    }

    /// The pairs of windows `gone` are freed: every heap's entries for them show the null view at
    /// once, and their buffers go once the work submitted before has finished.
    fn let_windows_go(&self, gone: &[(usize, u64)]) {
        let unit = super::windows::window();
        let mut freed = Vec::new();
        let mut kept = Vec::new();
        let contract_heap = {
            let mut c = self.contract.borrow_mut();
            let mut bufs = self.window_bufs.borrow_mut();
            for &(pool, w) in gone {
                freed.extend(c.pairs.release_window(pool, w, unit));
                kept.extend(bufs.remove(&(pool, w)));
            }
            c.heap.clone()
        };
        self.null_pairs(&freed, contract_heap.as_ref());
        self.held_pools.borrow_mut().push_back(HeldPools {
            release_gen: 0,
            mark: self.backend.work_mark(),
            flushed: false,
            buffers: kept,
            ids: Vec::new(),
        });
        self.let_go_of_pools();
    }

    /// Writes the null view over pair slots `freed` (1-based) in every heap that wrote pairs.
    fn null_pairs(&self, freed: &[u32], contract_heap: Option<&Rc<NativeHeap<B>>>) {
        if freed.is_empty() {
            return;
        }
        let Ok(null) = self.null_view() else { return };
        let clear_pairs = |heap: &NativeHeap<B>| {
            let have = heap.pairs.get().1;
            if have == 0 {
                return;
            }
            for &n in freed {
                if (n as usize) < have {
                    let index = addr::pair_index(heap.count as u32, n) as usize;
                    for i in [index, index + 1] {
                        self.backend.write_buffer(&heap.heap, i, &null.buf, null.ptr().cast_const(), 0);
                    }
                }
            }
        };
        for heap in self.heaps.borrow().iter() {
            clear_pairs(heap);
        }
        if let Some(heap) = contract_heap {
            clear_pairs(heap);
        }
    }

    /// What the pool-offset contract cuts pools by: 2 GiB chunks, or windows.
    fn contract_unit(&self) -> u64 {
        if super::windows::on() { super::windows::window() } else { addr::CHUNK }
    }

    /// `BAREMETAL_POOL_WINDOWS`: the windows the title wrote become live (a shader may read them by
    /// address through the page table): those a mapping change since the last look reached, at
    /// every submission (a pool made and written just before the work that reads it), and every
    /// window of every pool every 32 submissions.
    fn look_for_written_windows(&self) {
        let now = self.submissions.get();
        let generation = self.memory.generation();
        let since = self.windows_generation.replace(generation);
        let last = self.windows_looked.get();
        let full = last == 0 || now >= last + 32;
        if !full && since == generation {
            return;
        }
        let (_, maps) = self.mapping_list();
        let changed = if full { None } else { self.memory.changed_since(since) };
        let mut live = self.windows.borrow_mut();
        match changed {
            Some(ranges) => {
                // `maps` is in title-address order: the mappings each changed range overlaps.
                for (a, b) in ranges {
                    let from = maps.partition_point(|m| (m.at + m.len) as usize <= a);
                    for m in maps[from..].iter().take_while(|m| (m.at as usize) < b) {
                        let lo = m.offset + (a.max(m.at as usize) as u64 - m.at);
                        let hi = m.offset + ((b as u64).min(m.at + m.len) - m.at);
                        for w in super::windows::of(lo)..=super::windows::of(hi.saturating_sub(1).max(lo)) {
                            super::windows::look_window(&mut live, m.pool, m.base, m.pool_len, w);
                        }
                    }
                }
            }
            None => {
                self.windows_looked.set(now.max(1));
                let mut seen = std::collections::HashSet::new();
                for m in maps.iter() {
                    if seen.insert(m.pool) {
                        super::windows::look(&mut live, m.pool, m.base, m.pool_len);
                    }
                }
                let mut pools: Vec<(usize, usize, u64)> = Vec::new();
                let mut ids = std::collections::HashSet::new();
                for m in maps.iter() {
                    if ids.insert(m.pool) {
                        pools.push((m.pool, m.base, m.pool_len));
                    }
                }
                let mapped = maps.iter().map(|m| m.len).sum();
                super::windows::census(&live, &pools, mapped);
            }
        }
    }

    /// The buffer over pool `id`, made the first time the GPU needs it.
    fn pool_buffer(&self, id: usize, base: usize, len: usize) -> Result<Rc<B::Buffer>, String> {
        let mut buffers = self.buffers.borrow_mut();
        Ok(match buffers.entry(id) {
            std::collections::hash_map::Entry::Occupied(e) => e.get().clone(),
            std::collections::hash_map::Entry::Vacant(e) => e
                .insert(Rc::new(self.backend.wrap_title_memory(base as *mut u8, len)?))
                .clone(),
        })
    }

    pub fn compute_pipeline(
        &self,
        dxil: &[u8],
        threads: [usize; 3],
    ) -> Result<Rc<ComputePso<B>>, String> {
        Ok(Rc::new(ComputePso {
            pso: self.backend.create_compute_pipeline(dxil)?,
            threads,
            binding: None,
        }))
    }

    pub fn render_pipeline(
        &self,
        desc: &RenderPipelineDesc<'_>,
    ) -> Result<Rc<B::RenderPipeline>, String> {
        self.backend.create_render_pipeline(desc).map(Rc::new)
    }

    pub fn texture(&self, desc: &TextureDesc) -> Result<Rc<B::Texture>, String> {
        self.backend.create_texture(desc).map(Rc::new)
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn twin_of(&self, depth: &Rc<B::Texture>) -> Option<Rc<B::Texture>> {
        self.twins.borrow().values().flatten().find(|t| Rc::ptr_eq(&t.depth, depth))
            .and_then(|t| t.planes.first()).map(|p| p.texture.clone())
    }

    #[cfg(all(test, target_os = "macos"))]
    fn twin_test_use(&self, compute: bool, depth: &Rc<B::Texture>) -> Option<(Rc<Twin<B>>, bool)> {
        let twin = self.twins.borrow().values().flatten().find(|t| Rc::ptr_eq(&t.depth, depth)).cloned()?;
        let side = if compute { twin::TWIN } else { twin::DEPTH };
        let copy = twin.need(side);
        twin.newer.set(side);
        copy.map(|to_depth| (twin, to_depth))
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn twin_copies_for_test(&self, compute: bool, depth: &Rc<B::Texture>) -> Vec<bool> {
        self.twin_test_use(compute, depth).into_iter().map(|(_, to_depth)| to_depth).collect()
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn run_twin_copies_for_test(&self, compute: bool, depth: &Rc<B::Texture>) -> usize {
        let Some((twin, to_depth)) = self.twin_test_use(compute, depth) else { return 0 };
        let q = self.backend.create_queue().unwrap();
        let f = self.backend.create_fence(0).unwrap();
        let passes = [Pass::Blit(twin.copy(to_depth))];
        self.backend.submit_passes(&q, &PassSubmission { waits: &[], passes: &passes, signals: &[(&f, 1)] }).unwrap();
        assert!(self.backend.wait(&f, 1, 10_000), "GPU did not finish");
        1
    }

    /// Names a buffer resource object `key` (what `CreateShaderResourceView` is passed) at title memory.
    pub fn register_buffer(&self, key: usize, addr: u64, len: u64) {
        self.resources
            .borrow_mut()
            .insert(key, Res::Buffer(addr, len));
        self.resources_changed(key);
    }

    /// Besides [`Self::register_buffer`]: the buffer's memory is the host's own, not a pool's, and
    /// root views, copies and buffer views into it reach it ([`Self::resolve`]) until it is released.
    pub fn register_own_buffer(&self, key: usize, addr: u64, len: u64) {
        self.register_buffer(key, addr, len);
        let old = self.own.borrow_mut().insert(
            (addr, key),
            OwnBuffer { stop: addr.saturating_add(len), wrap: None },
        );
        if let Some(OwnBuffer { stop, wrap: Some(OwnWrap { buf, released, guard }) }) = old {
            #[cfg(not(target_os = "macos"))]
            let _ = stop;
            drop(buf);
            self.pending_own.borrow_mut().push(PendingOwnWrap {
                #[cfg(target_os = "macos")]
                start: addr,
                #[cfg(target_os = "macos")]
                stop,
                released,
                mark: self.backend.work_mark(),
                _guard: guard,
            });
        }
        self.own_made.set(self.own_made.get() + 1);
    }

    /// Records that texture `key` was made without its top `dropped` levels, `host_mips` left,
    /// so views of it map the title's levels onto the host's.
    pub fn set_dropped_levels(&self, key: usize, dropped: usize, host_mips: usize) {
        let mut map = self.dropped.borrow_mut();
        let next = (dropped != 0).then_some((dropped, host_mips));
        if map.get(&key).copied() == next { return; }
        if dropped == 0 {
            map.remove(&key);
        } else {
            map.insert(key, (dropped, host_mips));
        }
        drop(map);
        self.resources_changed(key);
    }

    /// Top title levels left off `key`'s host texture (0: it has them all).
    pub fn dropped_count(&self, key: usize) -> usize {
        self.dropped.borrow().get(&key).map_or(0, |&(d, _)| d)
    }

    /// `key`'s host level 0 for a readback, the title's level 0 being `w` x `h`: the title level it
    /// holds ([`Self::dropped_count`]) and that level's size. Reading the title's size from a
    /// texture made without its top level filled only a quarter of the image.
    ///
    /// This and [`Self::host_level`] are the only places a readback maps the title's levels to
    /// the host texture's. Pass the title's size (`Title::title_desc`), never a host size: halving
    /// a host size again read a quarter of the level.
    pub(crate) fn top_level(&self, key: usize, w: usize, h: usize) -> (usize, usize, usize) {
        let top = self.dropped_count(key);
        (top, (w >> top).max(1), (h >> top).max(1))
    }

    /// The host level of `key` that holds title level `mip`: `mip` less [`Self::dropped_count`],
    /// `None` for a level the host texture lacks. Read by the title's index, a texture made without
    /// its top level gave the next smaller level, and past its last level Metal asserted
    /// ("Specified mipmap level OOB").
    #[cfg(target_os = "macos")]
    pub(crate) fn host_level(&self, key: usize, mip: usize) -> Option<usize> {
        mip.checked_sub(self.dropped_count(key))
    }

    /// Writes again every heap entry that shows texture `key`, and every entry cleared when the
    /// texture last at that key was given up, from the record the title has there now. Entries
    /// are otherwise written only when the title writes their record or a bound table spans
    /// them, while shaders also take views from the heap at indices they compute: without this
    /// such an entry goes on showing the host texture `key` had before it was registered again
    /// (or nothing, once cleared) for as long as the title leaves the record alone. Returns how
    /// many entries were written.
    pub(crate) fn remirror_shown(&self, key: usize) -> usize {
        self.remirror_shown_tag(key, "other")
    }

    /// [`Self::remirror_shown`] with the reason (LOCAL DIAG tag): `BAREMETAL_DIAG_REMIRROR_LOG=1` logs each
    /// (wall time, tag, key, entries rewritten); `BAREMETAL_DIAG_HOST_DEFER=2` holds the rewrites whose tag
    /// is in `BAREMETAL_DIAG_HOST_DEFER_TAGS` (comma list; unset: all) until the work committed before has
    /// finished ([`Self::apply_held_remirrors`]).
    pub(crate) fn remirror_shown_tag(&self, key: usize, tag: &'static str) -> usize {
        #[cfg(target_os = "macos")]
        let _cause = DiagCause::set(match tag { "realize2" => 2, "show_copy" => 3, "twin" => 4, "alias" => 5, "share" => 6, "full_levels" => 7, _ => 8 }); // LOCAL DIAG
        #[cfg(target_os = "macos")]
        if baremetal_metal::gfx::diag_host_defer_mode() == 2
            && diag_defer_tag(tag)
            && let Some(mark) = self.backend.work_mark()
            && !self.backend.work_done(mark)
        {
            diag_remirror_log(tag, key, usize::MAX);
            let mut held = self.held_remirrors.borrow_mut();
            held.retain(|(k, _)| *k != key);
            held.push((key, mark));
            return 0;
        }
        #[cfg(target_os = "macos")]
        let before = baremetal_metal::gfx::set_host_rewrite(true); // LOCAL DIAG
        let n = self.remirror_shown_now(key);
        #[cfg(target_os = "macos")]
        baremetal_metal::gfx::set_host_rewrite(before);
        diag_remirror_log(tag, key, n);
        n
    }

    /// LOCAL DIAG (BAREMETAL_DIAG_STALE=1): one line a resource heap: mirrored entries, those whose title
    /// record changed since (stale), pending mirrors, the first stale indices.
    #[cfg(target_os = "macos")]
    fn diag_stale_scan(&self) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        for heap in self.heaps.borrow().iter() {
            if heap.kind != HeapKind::Resource || !self.records_readable(heap) {
                continue;
            }
            let step = Self::step(heap.kind);
            let stamps = heap.mirrored.borrow();
            let (mut n, mut stale) = (0usize, 0usize);
            let mut first = Vec::new();
            for (index, s) in stamps.iter() {
                n += 1;
                // SAFETY: the heap's whole range is readable (checked above) and `index` is inside it.
                let rec = unsafe { record_loaded(heap.start + index as u64 * step) };
                if rec != s.record {
                    stale += 1;
                    if first.len() < 8 {
                        first.push(index);
                    }
                }
            }
            let pending = heap.pending_mirror.borrow().len();
            eprintln!(
                "DIAG_STALE t={t:.3} sub={} heap={:x} count={} stamps={n} stale={stale} pending={pending} first={first:?}",
                self.submissions.get(), heap.start, heap.count
            );
        }
    }

    /// LOCAL DIAG (`BAREMETAL_DIAG_HOST_DEFER=2`): the held rewrites whose earlier work has finished.
    pub(crate) fn apply_held_remirrors(&self) {
        if self.held_remirrors.borrow().is_empty() {
            return;
        }
        let due: Vec<usize> = {
            let mut held = self.held_remirrors.borrow_mut();
            let (due, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut *held).into_iter().partition(|(_, m)| self.backend.work_done(*m));
            *held = keep;
            due.into_iter().map(|(k, _)| k).collect()
        };
        for key in due {
            self.remirror_shown_now(key);
        }
    }

    fn remirror_shown_now(&self, key: usize) -> usize {
        let mut handles = Vec::new();
        for heap in self.heaps.borrow().iter() {
            let step = Self::step(heap.kind);
            let mut indices = heap.entries_of(key);
            indices.extend(heap.take_gone(key));
            indices.sort_unstable();
            indices.dedup();
            for index in indices {
                // A cleared entry's stamp may be the one a covered key was given.
                heap.mirrored.borrow_mut().remove(&index);
                heap.pending_mirror.borrow_mut().remove(&index);
                handles.push(heap.start + index as u64 * step);
            }
        }
        handles.iter().filter(|&&h| self.mirror(h).is_ok_and(|done| done)).count()
    }

    /// The texture the title's record in entry `index` of `heap` names for sampling: its key,
    /// and for a texture the title placed itself the address and description. `None` for any
    /// other record (a buffer, an unordered access view, nothing).
    #[cfg(target_os = "macos")]
    pub(crate) fn entry_texture(&self, heap: &NativeHeap<B>, index: usize) -> Option<(usize, Option<(u64, [u32; 14])>)> {
        use crate::descriptor::View;
        if index >= heap.count {
            return None;
        }
        let handle = heap.start + index as u64 * Self::step(heap.kind);
        let record = if self.records_readable(heap) {
            // SAFETY: the heap's whole range is readable, and `index` is inside it.
            unsafe { record_loaded(handle) }
        } else {
            record_at(handle)
        };
        // A view the table holds, or a memory view named whole in its record
        // (`BAREMETAL_PLACED_INLINE`): both were table records before inline records existed.
        if !matches!(&record[..4], b"vVIE" | b"vPLC") {
            return None;
        }
        match crate::descriptor::view_record(record)? {
            // What `texture_info_of` would answer, without building the layout each time (#345).
            View::Shader(r, _) => {
                let r_obj = r as crate::object::This;
                (crate::resource::is_resource(r_obj) && crate::resource::is_texture_described(r_obj)).then_some((r, None))
            }
            View::Placed(false, res, d) if res[0] > 1 => {
                let address = u64::from(d[10]) | u64::from(d[11]) << 32;
                Some((super::textures::placed_key(address, &res), Some((address, res))))
            }
            _ => None,
        }
    }

    /// Writes entry `index` of `heap` again from the title's record there, whatever was mirrored
    /// before (`bake.rs`: a texture made again for it). Whether it now shows something.
    #[cfg(target_os = "macos")]
    pub(crate) fn mirror_index(&self, heap: &NativeHeap<B>, index: usize) -> bool {
        heap.mirrored.borrow_mut().remove(&index);
        heap.pending_mirror.borrow_mut().remove(&index);
        self.mirror(heap.start + index as u64 * Self::step(heap.kind)).is_ok_and(|done| done)
    }

    /// The title's 12-byte record in entry `index` of `heap` (`[0; 12]` when unreadable or Past
    /// the heap), and for `BAREMETAL_TRACE_HEAP_DRAWS` how its mirror stands against `key`.
    #[cfg(target_os = "macos")]
    pub(crate) fn entry_mirror_status(
        &self,
        heap: &NativeHeap<B>,
        index: usize,
        key: Option<usize>,
    ) -> ([u8; 12], &'static str) {
        if index >= heap.count {
            return ([0; 12], "out");
        }
        let rec = self.entry_record(heap, index);
        let status = match heap.mirrored.borrow().get(&index) {
            None if heap.pending_mirror.borrow().contains_key(&index) => "mir=pending",
            None => "mir=none",
            Some(st) if st.record != rec => "mir=rec_stale",
            Some(st)
                if key.is_some_and(|k| {
                    st.resources.is_some_and(|(rk, rv)| rk != k || rv != self.resource_version(k))
                }) =>
            {
                "mir=ver_stale"
            }
            Some(_) => "mir=ok",
        };
        (rec, status)
    }

    /// Whether the mirror of entry `index` of `heap` was made from `record` and texture `key` at `version`.
    #[cfg(target_os = "macos")]
    pub(crate) fn mirror_carries(&self, heap: &NativeHeap<B>, index: usize, record: &[u8; 12], key: usize, version: u64) -> bool {
        heap.mirrored.borrow().get(&index).is_some_and(|st| st.record == *record && st.resources == Some((key, version)))
    }

    /// The title's 12-byte record in entry `index` of `heap` (`[0; 12]` when unreadable or past
    /// the heap): what [`Self::entry_mirror_status`] reads, without looking up the mirror.
    #[cfg(target_os = "macos")]
    pub(crate) fn entry_record(&self, heap: &NativeHeap<B>, index: usize) -> [u8; 12] {
        if index >= heap.count {
            return [0; 12];
        }
        let handle = heap.start + index as u64 * Self::step(heap.kind);
        if self.records_readable(heap) {
            // SAFETY: the heap's whole range is readable, and `index` is inside it.
            unsafe { record_loaded(handle) }
        } else {
            record_at(handle)
        }
    }

    /// Title address and byte length of a buffer view in entry `index` of `heap`.
    #[cfg(target_os = "macos")]
    pub(crate) fn entry_buffer(&self, heap: &NativeHeap<B>, index: usize) -> Option<(u64, u32)> {
        let rec = self.entry_record(heap, index);
        // As [`Self::entry_texture`]: a table view or an inline memory view, never an inline
        // constant buffer view.
        if !matches!(&rec[..4], b"vVIE" | b"vPLC") {
            return None;
        }
        self.view_buffer(&crate::descriptor::view_record(rec)?)
    }

    /// The registered resources, borrowed (a parallel bake scan borrows them once on the calling
    /// thread and decodes buffer views from them on its workers: [`buffer_of_view`]).
    pub(crate) fn resource_map(&self) -> std::cell::Ref<'_, HashMap<usize, Res<Rc<B::Texture>>>> {
        self.resources.borrow()
    }

    /// Title address and byte length of the buffer `view` shows ([`Self::entry_buffer`] for a
    /// view already decoded from the entry's record).
    #[cfg(target_os = "macos")]
    pub(crate) fn view_buffer(&self, view: &crate::descriptor::View) -> Option<(u64, u32)> {
        match decode(view, &self.resources.borrow())? {
            Decoded::Buffer { addr, size } if addr != 0 && size != 0 => Some((addr, size)),
            _ => None,
        }
    }

    /// LOCAL DIAG (BAREMETAL_DIAG_TWIN_GRID=1): every twin's colour planes (depth plane 0, stencil plane 1), for
    /// the grid capture: (title key, plane, texture).
    pub(crate) fn diag_twin_planes(&self) -> Vec<(usize, usize, Rc<B::Texture>)> {
        self.twins
            .borrow()
            .iter()
            .filter_map(|(&k, t)| t.as_ref().map(|t| (k, t.clone())))
            .flat_map(|(k, t)| t.planes.iter().enumerate().map(|(i, p)| (k, i, p.texture.clone())).collect::<Vec<_>>())
            .collect()
    }

    pub fn register_texture(&self, key: usize, texture: &Rc<B::Texture>) {
        // LOCAL DIAG (BAREMETAL_DIAG_TEXTURE_EVENTS=1): a (new) copy object registered for `key`.
        if env_set!("BAREMETAL_DIAG_TEXTURE_EVENTS") {
            let replaced = self.resources.borrow().get(&key).is_some_and(|r| !matches!(r, Res::Texture(t) if Rc::ptr_eq(t, texture)));
            tracing::warn!(frame = super::glue::present_count(), key = format!("{key:#x}"), replaced, "DIAG_TEX_REGISTER");
        }
        self.evicted.borrow_mut().remove(&key);
        self.resources
            .borrow_mut()
            .insert(key, Res::Texture(texture.clone()));
        self.resources_changed(key);
        // A new texture at this key: the old one's twin goes ([`Self::register_depth`] follows
        // for a depth texture).
        self.depths.borrow_mut().remove(&key);
        self.twins.borrow_mut().remove(&key);
        self.twin_remirror.borrow_mut().retain(|&k| k != key);
        self.clearable.borrow_mut().remove(&key);
        // The entries cleared when the texture last at this address was released are checked
        // again: the record the title writes for the new one may equal the old one's. Leave
        // `gone` intact until `remirror_shown` runs after depth/mip metadata are set (#230).
        for heap in self.heaps.borrow().iter() {
            for index in heap.gone_of(key) {
                heap.mirrored.borrow_mut().remove(&index);
                heap.pending_mirror.borrow_mut().remove(&index);
            }
        }
    }

    /// A shader-visible heap over the title's descriptor memory at `start` (zeroed memory the title
    /// writes views into; 32 bytes an entry, 16 for samplers).
    pub fn heap(
        &self,
        kind: HeapKind,
        start: u64,
        count: usize,
    ) -> Result<Rc<NativeHeap<B>>, String> {
        // A resource heap is longer than the title made it by the entries that hold the pool-offset
        // contract's view pairs.
        let entries = if kind == HeapKind::Resource {
            if !addr::fits(count) {
                tracing::warn!(
                    count,
                    "a resource heap too long for title memory views: shaders that find memory by address will not run with it"
                );
            }
            Self::resource_entries(count)
        } else {
            count
        };
        let heap = Rc::new(NativeHeap {
            heap: self.backend.create_heap(kind, entries)?,
            kind,
            start,
            count,
            pairs: Default::default(),
            table: Default::default(),
            table_scope: Default::default(),
            table_words: Default::default(),
            strides: Default::default(),
            addresses: Default::default(),
            side_copies: Default::default(),
            mirrored: RefCell::new(super::entries::Entries::new(count, self.dense_entries)),
            pending_mirror: RefCell::new(super::entries::Entries::new(count, self.dense_entries)),
            title_views: RefCell::new(super::list::TitleViews::new(count, self.dense_entries)),
            images: RefCell::new(super::list::Shown::new(count, self.dense_entries)),
            own_buffers: RefCell::new(super::list::OwnShown::new(count, self.dense_entries)),
            spanned: RefCell::new(super::entries::Entries::new(count, self.dense_entries)),
            unmapped: Default::default(),
            twin_uavs: RefCell::new(super::entries::Entries::new(count, self.dense_entries)),
            twin_srvs: RefCell::new(super::entries::Entries::new(count, self.dense_entries)),
            depth_srvs: RefCell::new(super::entries::Entries::new(count, self.dense_entries)),
            side_views: super::list::SideViews::new(count),
            used: Default::default(),
            typed_pending: RefCell::new(super::list::PendingTyped::new(
                self.descriptor_batch != descriptor_batch::Mode::Off,
            )),
            records: Cell::new(super::list::Records::Title(None)),
            unread: Default::default(),
        });
        self.heaps.borrow_mut().push(heap.clone());
        Ok(heap)
    }

    /// The entries of a resource heap of `count` title entries: the title's, the view pairs of
    /// the pool-offset contract, and then up to the translator's clamp of heap indices
    /// (`HEAP_VIEWS`: a translated shader reads no entry past it, and reads the host's null
    /// buffer views just below it, see [`Self::write_null_buffers`]). A heap too long for the
    /// pairs ([`addr::fits`]) stays as long as it is.
    ///
    /// shortcut: every such heap is `HEAP_VIEWS` long (48 MiB of Metal entries, and its stride
    /// table 8 MiB, both resident from its first dispatch) because a translated shader's clamp
    /// and its null view index are constants, not the heap's length: sizing heap and table to
    /// `count` needs the shader to read a per-heap bound (a root constant, say) instead.
    fn resource_entries(count: usize) -> usize {
        let entries = count + addr::RESERVED;
        if addr::fits(count) {
            entries.max(baremetal_shader::emit::HEAP_VIEWS as usize)
        } else {
            entries
        }
    }

    /// Writes the null raw buffer views a translated shader reads in place of a heap entry that
    /// holds no buffer view (`baremetal_shader::emit`, "Buffer views at computed heap indices"):
    /// the shader view at `NULL_BUFFER_VIEW` and the unordered one just below it. Written with
    /// the heap's view-stride table ([`Self::view_strides`]), which is what sends a shader there.
    fn write_null_buffers(&self, heap: &NativeHeap<B>) -> Result<(), String> {
        if !addr::fits(heap.count) {
            return Err(format!(
                "a resource heap of {} entries has no room for the null buffer views",
                heap.count
            ));
        }
        let null = self.null_view()?;
        let at = baremetal_shader::emit::NULL_BUFFER_VIEW as usize;
        for index in [at - 1, at] {
            self.backend.write_buffer(&heap.heap, index, &null.buf, null.ptr().cast_const(), 0);
        }
        Ok(())
    }

    /// Each heap's descriptor records, `[start, end)` in the title's memory (its own view, which
    /// the device's view calls and the title's stores write).
    #[cfg(target_os = "macos")]
    pub(crate) fn heap_ranges(&self) -> Vec<(usize, usize)> {
        self.heaps
            .borrow()
            .iter()
            .map(|h| {
                let end = h.start + h.count as u64 * Self::step(h.kind);
                (h.start as usize, end as usize)
            })
            .collect()
    }

    /// The heap `handle` (a descriptor's address, a root table's) lies in, and the entry's index.
    pub fn heap_at(&self, handle: u64) -> Option<(Rc<NativeHeap<B>>, usize)> {
        self.heaps.borrow().iter().find_map(|h| {
            let index = (handle.checked_sub(h.start)? / Self::step(h.kind)) as usize;
            (index < h.count).then(|| (h.clone(), index))
        })
    }

    /// The record the entry at `handle` was last mirrored from, if it was.
    #[cfg(target_os = "macos")]
    pub(crate) fn mirrored_record(&self, handle: u64) -> Option<[u8; 12]> {
        let (heap, index) = self.heap_at(handle)?;
        heap.mirrored.borrow().get(&index).map(|stamp| stamp.record)
    }

    /// The title released the heap whose descriptors start at `start`.
    pub fn drop_heap(&self, start: u64) {
        self.clean_tables.invalidate(start, 0, usize::MAX);
        // Lists recorded earlier may still bind it: its memory is the title's to free now.
        self.heaps.borrow_mut().retain(|h| {
            if h.start == start { h.records.set(super::list::Records::Released); }
            h.start != start
        });
    }

    /// The title released resource object `key`: later views naming it decode to nothing.
    pub fn forget_resource(&self, key: usize) {
        self.forget_cached_resource(key);
        self.forget_marks(key);
        self.resources.borrow_mut().remove(&key);
        self.resources_changed(key);
        self.depths.borrow_mut().remove(&key);
        self.twins.borrow_mut().remove(&key);
        self.clearable.borrow_mut().remove(&key);
    }

    fn resources_changed(&self, key: usize) {
        let epoch = self.resources_epoch.get().checked_add(1).expect("resource version overflow");
        self.resources_epoch.set(epoch);
        let mut versions = self.resource_versions.borrow_mut();
        if self.resources.borrow().contains_key(&key) {
            versions.insert(key, epoch);
        } else {
            versions.remove(&key);
        }
    }

    pub(crate) fn resource_version(&self, key: usize) -> u64 {
        self.resource_versions.borrow().get(&key).copied().unwrap_or(0)
    }

    /// Only decode dependencies when actually mirroring, never on an unchanged table scan.
    fn stamp_of(&self, record: [u8; 12], memory: u64, epoch: u64, view: &crate::descriptor::View) -> MirrorStamp {
        use crate::descriptor::View;
        let key = match view {
            View::Shader(r, _) | View::Unordered(r, 0, _) => Some(*r),
            View::Placed(_, res, d) if res[0] > 1 => {
                let address = u64::from(d[10]) | u64::from(d[11]) << 32;
                Some(super::textures::placed_key(address, res))
            }
            // A UAV counter is a second resource: descriptor::forget of either invalidates
            // the record. Address-only views and samplers have no single resource key.
            _ => None,
        };
        // Only read with the switch on: a texture's range builds its layout, ~10% of the host
        // thread when computed for every mirror.
        let range = match view {
            _ if !mirror_ranges() => None,
            View::Constant(address, size) => Some(Some((*address, address + u64::from(*size)))),
            View::Shader(r, _) | View::Unordered(r, 0, _) => {
                crate::resource::memory_range(*r as crate::object::This).map(Some)
            }
            View::Sampler(..) | View::ConsoleSampler(..) => Some(None),
            _ => None,
        };
        MirrorStamp {
            record,
            memory: Cell::new(memory),
            range,
            fixed_null: false,
            resources: key.map(|key| (key, self.resource_version(key))),
            epoch: Cell::new(epoch),
        }
    }

    /// Fast path shared by device writes and table checks. Keep the pool generation for every
    /// kind except fixed null buffers, including placed images: glue resolves their backing
    /// memory through the pool table.
    fn mirror_current(&self, heap: &NativeHeap<B>, index: usize, record: [u8; 12], memory: u64, epoch: u64) -> bool {
        let mirrored = heap.mirrored.borrow();
        let Some(stamp) = mirrored.get(&index) else { return false };
        if stamp.record != record {
            return false;
        }
        self.stamp_current(stamp, memory, epoch)
    }

    /// `BAREMETAL_MIRROR_RANGES=1` (off by default: in the intro it cut remirrors only ~6% and
    /// cost more than it saved, m1/m2 3 Dec): whether no mapping of title memory `range` (none:
    /// a view of no title memory) changed after pool-table generation `since`. The changes since
    /// a generation are read once per generation and kept until the table moves on. Not with
    /// pool windows whose liveness can change (it is not in the change log).
    fn unchanged_since(&self, range: Option<(u64, u64)>, since: u64) -> bool {
        if !mirror_ranges() {
            return false;
        }
        if super::windows::on() && !super::windows::all_live() {
            return false;
        }
        let Some((lo, hi)) = range else { return true };
        let now = self.memory.generation();
        let mut memo = self.changed_memo.borrow_mut();
        if memo.0 != now {
            *memo = (now, Default::default());
        }
        let changes = memo.1.entry(since).or_insert_with(|| self.memory.changed_since(since).map(Rc::new)).clone();
        drop(memo);
        let Some(changes) = changes else { return false };
        // Merged and sorted: the first range ending after `lo` is the only one that can overlap.
        let i = changes.partition_point(|&(_, end)| end as u64 <= lo);
        changes.get(i).is_none_or(|&(start, _)| start as u64 >= hi)
    }

    fn stamp_current(&self, stamp: &MirrorStamp, memory: u64, epoch: u64) -> bool {
        if stamp.fixed_null {
            return true;
        }
        if stamp.memory.get() != memory {
            match stamp.range {
                Some(range) if self.unchanged_since(range, stamp.memory.get()) => stamp.memory.set(memory),
                _ => {
                    note_stale(if stamp.resources.is_some() { 0 } else { 1 });
                    return false;
                }
            }
        }
        if stamp.epoch.get() == epoch {
            return true;
        }
        if let Some((key, version)) = stamp.resources
            && self.resource_version(key) == version
        {
            stamp.epoch.set(epoch);
            #[cfg(target_os = "macos")]
            if self.trace_mirrors { frame_time::count(Metric::StampRevalidated, 1); }
            return true;
        }
        note_stale(if stamp.resources.is_some() { 2 } else { 3 });
        false
    }

    /// The title released texture `key` for good (its object's last reference, or the pool it was
    /// placed in). Clears retained heap views, but keeps
    /// their old stamps until a record rewrite or registration names the replacement.
    /// Left as they were, they kept the host texture alive and resident until the title happened
    /// to write another view there, so the memory the GPU holds wired grew with play time.
    /// A cleared entry is written again when the title writes another record there, or makes a
    /// texture at this address again ([`Self::register_texture`]). Its old record is not: it may
    /// name the next object at this address, of a format the view cannot be made over.
    pub fn release_resource(&self, key: usize) {
        self.release_resource_inner(key, false);
    }

    /// Eviction can revive an unchanged record; final release waits for a replacement.
    fn release_resource_inner(&self, key: usize, remirror: bool) {
        self.forget_cached_resource(key);
        self.forget_marks(key);
        let removed = self.resources.borrow_mut().remove(&key);
        if removed.is_some() {
            self.resources_changed(key);
        }
        let retired_own = if let Some(Res::Buffer(addr, _)) = removed {
            self.own
                .borrow_mut()
                .remove(&(addr, key))
                .and_then(|entry| entry.wrap.map(|wrap| (addr, entry.stop, wrap)))
        } else {
            None
        };
        let texture = matches!(removed, Some(Res::Texture(_)));
        let buffer = matches!(removed, Some(Res::Buffer(..)));
        self.depths.borrow_mut().remove(&key);
        self.twins.borrow_mut().remove(&key);
        self.twin_remirror.borrow_mut().retain(|&k| k != key);
        self.clearable.borrow_mut().remove(&key);
        if buffer {
            for heap in self.heaps.borrow().iter() {
                let entries = heap.take_own_entries(key);
                if entries.is_empty() {
                    continue;
                }
                for index in entries {
                    heap.mirrored.borrow_mut().remove(&index);
                    heap.pending_mirror.borrow_mut().remove(&index);
                    heap.title_views.borrow_mut().remove(&index);
                    heap.typed_pending.borrow_mut().set(index, false, false);
                    self.clean_tables.invalidate(heap.start, index, index + 1);
                    self.backend.clear_entry(&heap.heap, index);
                    self.cleared.set(self.cleared.get() + 1);
                }
                // Reconcile the cleared slots into the backend's completion queue now so an idle
                // heap cannot pin the buffer's backing memory after GPU work finishes.
                self.backend.flush_heap(&heap.heap);
            }
            if let Some((start, stop, wrap)) = retired_own {
                #[cfg(not(target_os = "macos"))]
                let _ = (start, stop);
                let OwnWrap { buf, released, guard } = wrap;
                drop(buf);
                self.pending_own.borrow_mut().push(PendingOwnWrap {
                    #[cfg(target_os = "macos")]
                    start,
                    #[cfg(target_os = "macos")]
                    stop,
                    released,
                    mark: self.backend.work_mark(),
                    _guard: guard,
                });
                self.refresh_pending_own();
            }
            return;
        }
        if !texture {
            return;
        }
        for heap in self.heaps.borrow().iter() {
            for index in heap.take_entries(key) {
                if remirror {
                    heap.mirrored.borrow_mut().remove(&index);
                    heap.pending_mirror.borrow_mut().remove(&index);
                }
                heap.typed_pending.borrow_mut().set(index, false, false);
                self.backend.clear_entry(&heap.heap, index);
                self.cleared.set(self.cleared.get() + 1);
            }
        }
    }

    /// Reclaims backend objects whose GPU work has completed and prunes released `own_buffer`
    /// wraps once both their work mark has landed and the backend has dropped the buffer.
    fn refresh_pending_own(&self) {
        #[cfg(target_os = "macos")]
        let any_held = !self.held_memory.borrow().0.is_empty();
        #[cfg(not(target_os = "macos"))]
        let any_held = false;
        if self.pending_own.borrow().is_empty() && !any_held {
            return;
        }
        self.backend.reclaim_completed();
        let need_flush = self.pending_own.borrow().iter().any(|w| {
            !w.released.load(Ordering::Acquire)
                && pool_may_go(w.mark, |m| self.backend.work_done(m))
        });
        if need_flush {
            for heap in self.heaps.borrow().iter() {
                self.backend.flush_heap(&heap.heap);
            }
            self.backend.reclaim_completed();
        }
        self.pending_own.borrow_mut().retain(|w| {
            !w.released.load(Ordering::Acquire)
                || !pool_may_go(w.mark, |m| self.backend.work_done(m))
        });
    }

    /// Keeps `raw` alive until every overlapping `own_buffer` wrap has been released by the
    /// backend and its submitted GPU work has finished; returns `Some(raw)` immediately if no
    /// wrap overlaps it (the caller drops `raw` outside any host lock).
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn defer_or_return_memory(
        &self,
        raw: crate::resource::RawMemory,
    ) -> Option<crate::resource::RawMemory> {
        self.defer_or_return_memory_for(raw, false)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn defer_or_return_memory_for(
        &self,
        raw: crate::resource::RawMemory,
        hold_pool: bool,
    ) -> Option<crate::resource::RawMemory> {
        self.refresh_pending_own();
        let mem_start = raw.address();
        let mem_end = mem_start.saturating_add(raw.len());
        let mut waits = Vec::new();
        for (&(start, _), entry) in self.own.borrow().iter() {
            if mem_start < entry.stop
                && start < mem_end
                && let Some(wrap) = &entry.wrap
            {
                waits.push((wrap.released.clone(), None));
            }
        }
        for w in self.pending_own.borrow().iter() {
            if mem_start < w.stop && w.start < mem_end {
                waits.push((w.released.clone(), w.mark));
            }
        }
        let pool_mark = if hold_pool && self.memory.any_mapped(mem_start, raw.len()) {
            self.backend.work_mark()
        } else {
            None
        };
        let entry = HeldMemory { memory: raw, waits, pool_mark };
        if entry.is_ready(&self.backend) {
            return Some(entry.memory);
        }
        self.held_memory.borrow_mut().0.push(entry);
        None
    }

    /// Returns deferred host-memory allocations whose overlapping no-copy wraps have all been
    /// released by the backend and whose GPU work has finished. Callers drop the returned
    /// allocations on a title thread outside `TITLE`.
    #[cfg(target_os = "macos")]
    pub(crate) fn take_ready_memory(&self) -> Vec<crate::resource::RawMemory> {
        self.refresh_pending_own();
        let mut held = self.held_memory.borrow_mut();
        if held.0.is_empty() {
            return Vec::new();
        }
        let mut ready = Vec::new();
        let mut keep = Vec::with_capacity(held.0.len());
        for entry in held.0.drain(..) {
            if entry.is_ready(&self.backend) {
                ready.push(entry.memory);
            } else {
                keep.push(entry);
            }
        }
        held.0 = keep;
        ready
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn has_ready_memory_for_test(&self) -> bool {
        self.refresh_pending_own();
        self.held_memory.borrow().0.iter().any(|e| e.is_ready(&self.backend))
    }

    /// What the host noted of texture `key`, which is gone for good (the next object at its
    /// address starts afresh).
    fn forget_marks(&self, key: usize) {
        self.evicted.borrow_mut().remove(&key);
        self.covered.borrow_mut().remove(&key);
        self.unordered.borrow_mut().remove(&key);
    }

    /// Gives up the host texture of `key` under the texture budget: as [`Self::release_resource`]
    /// but cleared entries lose their stamps too, so an unchanged record asks for the texture
    /// again ([`Self::take_wanted`]). Backend clears retire their allocations through the heap's
    /// existing residency reconciliation; they do not edit a residency set directly.
    pub(crate) fn evict_texture(&self, key: usize) {
        self.release_resource_inner(key, true);
        self.evicted.borrow_mut().insert(key);
    }

    /// A later placement owns this copy's memory. Keep its records null, including copies of
    /// them into other entries, until an explicit title placement authorizes another copy.
    pub(crate) fn cover_texture(&self, key: usize) {
        self.release_resource_inner(key, true);
        self.covered.borrow_mut().insert(key);
    }

    pub(crate) fn is_covered(&self, key: usize) -> bool {
        self.covered.borrow().contains(&key)
    }

    pub(crate) fn placed_again(&self, key: usize) {
        self.covered.borrow_mut().remove(&key);
    }

    /// Whether `key` was given up under the texture budget and not made again since.
    pub(crate) fn is_evicted(&self, key: usize) -> bool {
        self.evicted.borrow().contains(&key)
    }

    /// The evicted textures entries named since the last call (`Title` makes them again).
    pub(crate) fn take_wanted(&self) -> Vec<usize> {
        std::mem::take(&mut self.wanted.borrow_mut())
    }

    /// Placed views an entry's record named that the host never made, by address and description,
    /// since the last call ([`Self::mirror_record`]).
    pub(crate) fn take_unmade_placed(&self) -> Vec<(u64, [u32; 14])> {
        let mut unmade = self.unmade_placed.borrow_mut();
        unmade.1.clear();
        std::mem::take(&mut unmade.0)
    }

    /// Whether an entry ever showed texture `key` for unordered access.
    pub(crate) fn ever_unordered(&self, key: usize) -> bool {
        self.unordered.borrow().contains(&key)
    }

    /// Whether a heap entry shows texture `key` (shaders index heaps themselves, so a texture an
    /// entry shows counts as used), or ever showed it for unordered access.
    pub(crate) fn texture_in_use(&self, key: usize) -> bool {
        self.unordered.borrow().contains(&key) || self.heaps.borrow().iter().any(|h| h.shows_texture(key))
    }

    /// For `BAREMETAL_TRACE_STALE`: how many heap entries show a texture, and of those the ones
    /// written for another version of their key than the one registered now (the key was
    /// forgotten, or its texture made again, and nothing wrote the entry since: it still shows
    /// the old host texture), counted by key and the version their stamp names.
    pub(crate) fn stale_entries(&self) -> (usize, HashMap<(usize, u64), u32>) {
        let (mut shown, mut stale) = (0, HashMap::default());
        for heap in self.heaps.borrow().iter() {
            let mirrored = heap.mirrored.borrow();
            for (index, key) in heap.shown_entries() {
                shown += 1;
                let version = match mirrored.get(&index).and_then(|s| s.resources) {
                    Some((k, v)) if k == key => v,
                    _ => continue,
                };
                if self.resource_version(key) != version {
                    *stale.entry((key, version)).or_default() += 1;
                }
            }
        }
        (shown, stale)
    }

    /// The version of `key`'s registration (0: not registered), which entry stamps name.
    pub(crate) fn version_of(&self, key: usize) -> u64 {
        self.resource_version(key)
    }

    /// Heap entries cleared so far because the texture they showed was released.
    pub fn cleared(&self) -> u64 {
        self.cleared.get()
    }

    /// What the descriptor heaps keep resident, each allocation counted once over all of them,
    /// split by whether a bound table named it within the last `idle_frames` frames
    /// (`BAREMETAL_TRACE_HEAP_SET`): `[all, idle, never]`, each `(textures, texture bytes, buffers,
    /// buffer bytes)`.
    /// shortcut: entries a shader reaches by indexing the heap itself are never "named" here, so
    /// `idle` and `never` are upper bounds.
    pub fn heap_set_report(&self, idle_frames: u32) -> Option<[(usize, u64, usize, u64); 3]> {
        let now = (crate::frame::current() as u32).saturating_add(1);
        let before = now.saturating_sub(idle_frames).max(1);
        let mut merged = std::collections::HashMap::<usize, HeapAllocation>::new();
        let mut any = false;
        for h in self.heaps.borrow().iter() {
            let Some(all) = self.backend.heap_allocations(&h.heap, &h.used.borrow()) else { continue };
            any = true;
            for a in all {
                merged.entry(a.id).and_modify(|m| m.latest = m.latest.max(a.latest)).or_insert(a);
            }
        }
        any.then(|| {
            let mut r = [(0, 0, 0, 0); 3];
            for a in merged.values() {
                let kinds = [true, a.latest != 0 && a.latest < before, a.latest == 0];
                for (k, hit) in kinds.into_iter().enumerate() {
                    if hit {
                        let e = &mut r[k];
                        if a.texture {
                            e.0 += 1;
                            e.1 += a.bytes;
                        } else {
                            e.2 += 1;
                            e.3 += a.bytes;
                        }
                    }
                }
            }
            r
        })
    }

    /// Whether resource object `key` is registered (as a buffer or a texture).
    pub fn knows(&self, key: usize) -> bool {
        self.resources.borrow().contains_key(&key)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn texture_at(&self, key: usize) -> Option<Rc<B::Texture>> {
        match self.resources.borrow().get(&key) {
            Some(Res::Texture(t)) => Some(t.clone()),
            _ => None,
        }
    }

    fn step(kind: HeapKind) -> u64 {
        super::recorded_root::table_step(kind)
    }

    /// The title wrote a view at descriptor `handle` (the call `descriptor::mirror` makes on
    /// D3D12): decode its record and write the backend's entry, or reuse an already current
    /// entry; returns whether either succeeded. A buffer view of memory in no pool gets the
    /// null view (no bytes) and the error:
    /// left as it was, the entry would still show the buffer an earlier view named there, which
    /// the title may have given to something else since, and the shader would read and write it.
    /// The entry is not marked mirrored, so the real view is written once the memory is mapped.
    /// Undecodable records and image or sampler views the host cannot make still leave the entry
    /// as it was: a buffer in a texture or sampler entry is not something to hand the GPU.
    pub fn mirror(&self, handle: u64) -> Result<bool, String> {
        self.mirror_expected(handle, None)
    }

    /// [`Self::mirror`], skipping the slot if `expected` is `Some` and the slot's current 12-byte
    /// record no longer matches it (a deferred write superseded before drain).
    pub(crate) fn mirror_expected(&self, handle: u64, expected: Option<[u8; 12]>) -> Result<bool, String> {
        let Some((heap, index)) = self.heap_at(handle) else { return Ok(false) };
        self.clean_tables.invalidate(heap.start, index, index + 1);
        self.mirror_at(&heap, index, handle, expected)
    }

    /// [`Self::mirror_expected`] of entry `index` of `heap` (at `handle`) once the caller has
    /// invalidated the clean tables over it: the eager scan does that for all its changed
    /// entries in one walk ([`table_clean::CleanTables::invalidate_indices`]).
    fn mirror_at(&self, heap: &NativeHeap<B>, index: usize, handle: u64, expected: Option<[u8; 12]>) -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        let _mirror = self.trace_mirrors.then(|| Timer::counted(Metric::Mirror, Metric::Mirrors));
        // Capture before resolving; a concurrent mapping change cannot certify old memory.
        let record = if self.records_readable(&heap) {
            // SAFETY: the heap's whole range is readable, and `index` is inside it.
            unsafe { record_loaded(handle) }
        } else {
            #[cfg(target_os = "macos")]
            let _read = self.trace_mirrors.then(|| Timer::counted(Metric::SafeRead, Metric::SafeReads));
            record_at(handle)
        };
        if expected.is_some_and(|want| !same_record(&record, &want)) {
            return Ok(false);
        }
        let memory = self.memory.generation();
        let epoch = self.resources_epoch.get();
        if self.mirror_current(&heap, index, record, memory, epoch) {
            #[cfg(target_os = "macos")]
            if self.trace_mirrors { frame_time::count(Metric::MirrorSame, 1); }
            return Ok(true);
        }
        if self.quick_mirrors(&heap) {
            let quick = {
                let resources = self.resources.borrow();
                // The view table's lock is held for the decode alone, never across a write.
                let views = crate::descriptor::view_records();
                Self::classify(views.get(record).as_deref().map_err(|e| *e), &resources)
            };
            if let Some(done) = self.mirror_quick(&heap, index, record, quick, memory, epoch) {
                return done;
            }
        }
        self.mirror_record(&heap, index, record, memory, epoch)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn slot_matches(&self, handle: u64, want: [u8; 12]) -> bool {
        let record = if let Some((heap, _)) = self.heap_at(handle)
            && self.records_readable(&heap)
        {
            // SAFETY: the heap's whole range is readable, and `handle` is inside it.
            unsafe { record_loaded(handle) }
        } else {
            record_at(handle)
        };
        same_record(&record, &want)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn begin_mirror_scope(&self) {
        self.prep_scope.set(self.prep_scope.get() + 1);
    }

    /// What the host noted of entry `index` beyond its backend entry, which a new record there
    /// replaces: the first step of every mirror, quick or general.
    fn forget_entry(heap: &NativeHeap<B>, index: usize) {
        heap.mirrored.borrow_mut().remove(&index);
        Self::forget_views(heap, index);
    }

    /// [`Self::forget_entry`] without the stamp. With `BAREMETAL_SIDE_VIEW_BITS`, an entry whose
    /// side-view bit is clear ([`super::list::SideViews`]) holds none: nothing to look up.
    fn forget_views(heap: &NativeHeap<B>, index: usize) {
        match side_view_bits() {
            SideBits::Off => {}
            SideBits::On => {
                if !heap.side_views.take(index) {
                    return;
                }
            }
            SideBits::Verify => {
                if !heap.side_views.take(index) && Self::holds_side_view(heap, index) {
                    let n = SIDE_VIEW_MISSES.fetch_add(1, Ordering::Relaxed) + 1;
                    if cfg!(test) {
                        panic!("BAREMETAL_SIDE_VIEW_BITS=verify: entry {index} holds a side view its bit does not show");
                    }
                    if n.is_power_of_two() {
                        tracing::warn!(index, misses = n, "BAREMETAL_SIDE_VIEW_BITS=verify: an entry held a side view its bit did not show (an insert that sets no bit)");
                    }
                }
            }
        }
        heap.spanned.borrow_mut().remove(&index);
        {
            let mut unmapped = heap.unmapped.borrow_mut();
            if !unmapped.is_empty() { unmapped.remove(&index); }
        }
        heap.shows_own(index, None);
        heap.twin_uavs.borrow_mut().remove(&index);
        heap.twin_srvs.borrow_mut().remove(&index);
        heap.depth_srvs.borrow_mut().remove(&index);
    }

    /// Whether entry `index` holds a side view in any of [`Self::forget_views`]'s maps.
    fn holds_side_view(heap: &NativeHeap<B>, index: usize) -> bool {
        heap.spanned.borrow().contains_key(&index)
            || heap.unmapped.borrow().contains_key(&index)
            || heap.shows_own_buffer(index)
            || heap.twin_uavs.borrow().contains_key(&index)
            || heap.twin_srvs.borrow().contains_key(&index)
            || heap.depth_srvs.borrow().contains_key(&index)
    }

    /// Whether `heap`'s descriptor records can be read with plain loads now: memory the heap
    /// object owns while the title holds the heap, or title memory the kernel reported readable
    /// over the heap's whole range in this preparation scope (one query a heap and scope instead
    /// of a kernel read a table). Otherwise records are read through the kernel, which cannot
    /// fault.
    /// `HEAP_EAGER`: mirrors the entries of each title resource heap, among its first
    /// `HEAP_EAGER_ENTRIES`, whose record changed since this last saw it. The title copies descriptor
    /// records into its heaps with plain stores, so the host sees a record only when it reads it: a
    /// submission's preparation mirrors what its bound tables reach, and an entry a shader reads by
    /// index waited for a later preparation that reached it. In place, that later mirror still came
    /// before the GPU ran the queued work; a queue copy (`HEAP_COPIES`), taken when the work is
    /// encoded, kept the old entry: the tiled lighting read the last frame's views and the picture
    /// lost its light for one frame. A region of [`EAGER_REGION`] entries changed in the last
    /// [`EAGER_HOT`] submissions is read at every submission, every region every [`EAGER_FULL`].
    /// The first look at a heap takes its records as they are (what the title wrote before is left
    /// to the tables, as before). A changed record the host cannot mirror yet (a placed view not
    /// made, memory not mapped) is tried again at the next [`EAGER_RETRY_PASSES`] passes: put off,
    /// it would wait for a table again, which in the walk the lighting read before.
    #[cfg(target_os = "macos")]
    fn mirror_changed_records(&self) {
        let _cause = DiagCause::set(10); // LOCAL DIAG: eager
        let now = self.submissions.get();
        let heaps: Vec<Rc<NativeHeap<B>>> =
            self.heaps.borrow().iter().filter(|h| h.kind == HeapKind::Resource).cloned().collect();
        for heap in heaps {
            if !self.records_readable(&heap) {
                continue;
            }
            let count = heap.count.min(heap_eager_entries());
            let step = Self::step(heap.kind);
            let mut changed = Vec::new();
            let mut retries: Vec<(usize, u32)> = Vec::new();
            {
                let mut eager = self.eager.borrow_mut();
                let seen = eager.entry(heap.start).or_insert_with(|| EagerHeap::new(count));
                if seen.records.len() != count {
                    *seen = EagerHeap::new(count);
                }
                let first = seen.full_at.is_none();
                let full = seen.full_at.is_none_or(|at| now.saturating_sub(at) >= diag_eager_full()); // LOCAL DIAG: was EAGER_FULL
                if full {
                    seen.full_at = Some(now);
                }
                // Records a pass could not mirror (a placed view not made yet, memory not mapped) are
                // tried again now, each at most EAGER_RETRY_PASSES times.
                for (index, left) in std::mem::take(&mut seen.retry) {
                    changed.push(index);
                    retries.push((index, left));
                }
                for region in 0..count.div_ceil(EAGER_REGION) {
                    if !full && seen.changed_at[region].is_none_or(|at| now.saturating_sub(at) > EAGER_HOT) {
                        continue;
                    }
                    let mut any = false;
                    for index in region * EAGER_REGION..((region + 1) * EAGER_REGION).min(count) {
                        // SAFETY: the heap's whole range is readable (checked above) and `index` is
                        // inside it.
                        let record = unsafe { record_loaded(heap.start + index as u64 * step) };
                        if seen.records[index] != record {
                            seen.records[index] = record;
                            if !first {
                                changed.push(index);
                                any = true;
                            }
                        }
                    }
                    if any {
                        seen.changed_at[region] = Some(now);
                    }
                }
            }
            changed.sort_unstable();
            changed.dedup();
            retries.sort_unstable();
            // The clean tables over every changed entry, in one walk (nothing below marks one).
            self.clean_tables.invalidate_indices(heap.start, &changed);
            let mut retry = Vec::new();
            for index in changed {
                let r = self.mirror_at(&heap, index, heap.start + index as u64 * step, None);
                diag_eager_count(&r); // LOCAL DIAG
                if !matches!(r, Ok(true)) {
                    // A record tried again keeps its count; a new one starts it.
                    let left = match retries.binary_search_by_key(&index, |&(i, _)| i) {
                        Ok(k) => retries[k].1.saturating_sub(1),
                        Err(_) => EAGER_RETRY_PASSES,
                    };
                    if left > 0 {
                        retry.push((index, left));
                    }
                }
            }
            if let Some(seen) = self.eager.borrow_mut().get_mut(&heap.start) {
                retry.truncate(EAGER_RETRY);
                seen.retry = retry;
            }
        }
    }

    pub(crate) fn records_readable(&self, heap: &NativeHeap<B>) -> bool {
        use super::list::Records;
        if !self.record_loads || !self.dense_entries { return false; }
        let scope = self.prep_scope.get();
        match heap.records.get() {
            Records::Owned => true,
            Records::Released => false,
            Records::Title(Some((asked, readable))) if asked == scope => readable,
            Records::Title(_) => {
                let readable = super::readable(heap.start, heap.count as u64 * Self::step(heap.kind));
                heap.records.set(Records::Title(Some((scope, readable))));
                #[cfg(target_os = "macos")]
                if self.trace_mirrors { frame_time::count(Metric::RegionQueries, 1); }
                readable
            }
        }
    }

    /// Whether entries of `heap` may take [`Self::mirror_quick`].
    fn quick_mirrors(&self, heap: &NativeHeap<B>) -> bool {
        self.dense_entries && self.fast_buffers && heap.kind == HeapKind::Resource
    }

    /// What a record is, from its view (`Err`: none) and the registered resources, with the
    /// address and stride words the heap's tables take where they follow from those alone
    /// (as [`Self::address_words`] and [`Self::stride_word`] give them). It writes nothing,
    /// takes no lock and reads no title object, so a table's records are classified together
    /// under one lock of the view table.
    fn classify(
        view: Result<&crate::descriptor::View, crate::descriptor::RecordError>,
        resources: &HashMap<usize, Res<Rc<B::Texture>>>,
    ) -> Quick {
        let view = match view {
            Ok(view) => view,
            Err(e) => return Quick::Nothing { kind: Nothing::of(e), words: Some(([0; 8], 0)) },
        };
        match decode(view, resources) {
            // Its address words may be a texture's, read from the title's object: left to
            // `mirror_quick`, outside the lock.
            None => Quick::Nothing { kind: Nothing::undecoded(view, resources), words: None },
            Some(Decoded::Buffer { addr, size }) if addr != 0 && typed_buffer(view, resources).is_none() => {
                let words = Some((super::descriptors::buffer_words(view, resources).map_or([0; 8], |w| [w[0], w[1], w[2], w[3], 0, 0, 0, 0]), super::descriptors::stride_word(view, resources)));
                use crate::descriptor::View;
                // As `stamp_of`: a view of a buffer object follows that object's version.
                let key = match view {
                    View::Shader(r, _) | View::Unordered(r, 0, _) => Some(*r),
                    _ => None,
                };
                Quick::Buffer { addr, size, key, constant: matches!(view, View::Constant(..)), writable: matches!(view, View::Unordered(..) | View::Placed(true, ..)), words }
            }
            Some(_) => Quick::General,
        }
    }

    /// Shared with the ordered path. Stamps, pending attempts, and view records use the
    /// same comparison and classification in both modes.
    fn classify_changes(
        &self,
        heap: &NativeHeap<B>,
        indices: impl IntoIterator<Item = usize>,
        dependencies: table_clean::Dependencies,
        quick: &mut Vec<(usize, [u8; 12], Quick)>,
        record_of: impl Fn(usize) -> [u8; 12],
    ) {
        let mirrored = heap.mirrored.borrow();
        let pending = heap.pending_mirror.borrow();
        let resources = self.resources.borrow();
        let mut views = None;
        let mut stamps = mirrored.cursor();
        for index in indices {
            let record = record_of(index);
            let current = match stamps.get(index) {
                Some(stamp) => {
                    same_record(&stamp.record, &record)
                        && self.stamp_current(stamp, dependencies.memory, dependencies.resources)
                }
                None => same_record(&record, &[0; 12]),
            };
            if !current
                && pending.get(&index)
                    != Some(&(record, dependencies.memory, dependencies.resources))
            {
                let views = views.get_or_insert_with(crate::descriptor::view_records);
                quick.push((index, record, Self::classify(views.get(record).as_deref().map_err(|e| *e), &resources)));
            }
        }
    }

    /// [`Self::mirror_record`] for the two kinds a ring heap's fresh entries mostly are, with
    /// nothing decoded twice, hashed or allocated: a plain buffer view that one pool mapping
    /// holds, and a record that is no view. The same state as the general path leaves; `None`
    /// when that path must run (a buffer no single mapping holds: spans, wraps, unmapped memory;
    /// a record with a cached snapshot).
    fn mirror_quick(&self, heap: &NativeHeap<B>, index: usize, record: [u8; 12], quick: Quick, memory: u64, epoch: u64) -> Option<Result<bool, String>> {
        self.mirror_quick_with(heap, index, quick, (record, memory, epoch), |entry| {
            self.backend.write_buffer(&heap.heap, entry.index, &entry.buffer, entry.address, entry.size);
        })
    }

    fn mirror_quick_with(
        &self,
        heap: &NativeHeap<B>,
        index: usize,
        quick: Quick,
        (record, memory, epoch): ([u8; 12], u64, u64),
        write: impl FnOnce(BufferEntry<Rc<B::Buffer>>),
    ) -> Option<Result<bool, String>> {
        // The heap's address and stride tables, if made, as the general path writes them.
        let tables = |words: Option<([u32; 8], u32)>| {
            let (addresses, strides) = (heap.addresses.borrow(), heap.strides.borrow());
            if addresses.is_none() && strides.is_none() { return; }
            let (address, stride) = words.unwrap_or_else(|| {
                let view = crate::descriptor::view_record(record);
                (self.address_words(view.as_ref()), self.stride_word(view.as_ref()))
            });
            if let Some(pages) = &*addresses { pages.write_at(8 * index, &address); }
            // No texture view takes this path: no minimum LOD clamp.
            if let Some(pages) = &*strides { Self::write_stride_words(pages, index, stride, 0); }
        };
        match quick {
            Quick::General => None,
            Quick::Nothing { kind, words } => {
                // A snapshot of the record replays in the general path (a view whose resource
                // the title is still releasing).
                if self.cache_mirrors && self.mirror_cache.borrow().contains_key(&record) { return None; }
                Self::forget_entry(heap, index);
                tables(words);
                self.count_quick(record, Some(kind), false);
                Some(Ok(false))
            }
            Quick::Buffer { addr, size, key, constant, writable, words } => {
                // LOCAL DIAG (item 2 phase 3 sizing): plain buffer views by kind.
                #[cfg(target_os = "macos")]
                if self.trace_mirrors && !constant {
                    frame_time::count(if writable { Metric::MissBufferRw } else { Metric::MissBufferRo }, 1);
                }
                if diag_tw_on() {
                    use crate::descriptor::View as DV;
                    if crate::descriptor::view_records().get(record).ok().is_some_and(|v| matches!(v.as_ref(), DV::Unordered(..) | DV::Placed(true, ..))) {
                        diag_tw_writable(addr, u64::from(size)); // LOCAL DIAG
                    }
                }
                if diag_heap_writers_on() {
                    use crate::descriptor::View as DV;
                    let writable = crate::descriptor::view_records().get(record).ok()
                        .map(|v| matches!(v.as_ref(), DV::Unordered(..) | DV::Placed(true, ..)));
                    self.diag_heap_overlap(addr, u64::from(size), heap.start, index, "quick view", Some(record), writable); // LOCAL DIAG
                }
                // Item 2: word 4 of a buffer's view-address entry is the host's mark (bit 0: one
                // pool mapping does not hold its bytes, `own_view_mark`), which `classify` cannot
                // compute (it has no pool table): set here, as `address_words` sets it.
                let words = words.map(|(mut w, stride)| {
                    w[4] = self.own_view_mark(&[w[0], w[1], w[2], w[3]]) | u32::from(writable && cbv_from_memory());
                    (w, stride)
                });
                // Item 2 phases 2 and 3a (`BAREMETAL_CBV_FROM_MEMORY`): shaders read a constant buffer
                // or a read-only buffer view one mapping holds through its view-address entry and
                // the title memory page table, never through this entry: it gets the words and a
                // stamp, no view of its own (no pool lookup, no Metal entry, nothing to follow across
                // remaps: the words hold the title's address, which a remap leaves as it is; a mapping
                // change makes the stamp stale, so the mark is made again). A writable view is marked
                // (word 4) and keeps its view: shaders write, and read, through it.
                if cbv_from_memory() && words.is_some_and(|(w, _)| w[4] == 0) {
                    Self::forget_views(heap, index);
                    tables(words);
                    drop(heap.title_views.borrow_mut().remove(&index));
                    // Cheap when the entry is null already (the backend skips an unchanged write).
                    self.backend.clear_entry(&heap.heap, index);
                    heap.typed_pending.borrow_mut().set(index, false, false);
                    heap.shows(index, None);
                    heap.mark_mirrored(index, MirrorStamp {
                        record,
                        memory: Cell::new(memory),
                        // As the view path below stamps it: a resource view's resource, a constant's bytes.
                        range: match (key, constant) {
                            _ if !mirror_ranges() => None,
                            (Some(r), _) => crate::resource::memory_range(r as crate::object::This).map(Some),
                            (None, true) => Some(Some((addr, addr + u64::from(size)))),
                            (None, false) => None,
                        },
                        fixed_null: false,
                        resources: key.map(|key| (key, self.resource_version(key))),
                        epoch: Cell::new(epoch),
                    });
                    self.count_quick(record, None, constant);
                    #[cfg(target_os = "macos")]
                    if self.trace_mirrors { frame_time::count(Metric::CbvFromMemory, 1); }
                    return Some(Ok(true));
                }
                self.forget_released();
                let (buf, ptr, sig, entry) = self.resolve_entry(record, addr, size)?;
                // The stamp is replaced below: nothing between here and there can fail.
                Self::forget_views(heap, index);
                tables(words);
                // Followed as the general path follows a view one pool run holds.
                match sig {
                    Some(sig) => drop(heap.title_views.borrow_mut().insert(index, (addr, u64::from(size), Some(sig)))),
                    None => drop(heap.title_views.borrow_mut().remove(&index)),
                }
                match entry {
                    Some(entry) => self.backend.write_buffer_words(&heap.heap, index, &buf, entry, size),
                    None => write(BufferEntry { index, buffer: buf, address: ptr, size }),
                }
                heap.typed_pending.borrow_mut().set(index, false, false);
                heap.shows(index, None);
                heap.mark_mirrored(index, MirrorStamp {
                    record,
                    memory: Cell::new(memory),
                    // As [`Self::stamp_of`] notes it: a resource view's resource, a constant's bytes.
                    range: match (key, constant) {
                        _ if !mirror_ranges() => None,
                        (Some(r), _) => crate::resource::memory_range(r as crate::object::This).map(Some),
                        (None, true) => Some(Some((addr, addr + u64::from(size)))),
                        (None, false) => None,
                    },
                    fixed_null: false,
                    resources: key.map(|key| (key, self.resource_version(key))),
                    epoch: Cell::new(epoch),
                });
                self.count_quick(record, None, constant);
                Some(Ok(true))
            }
        }
    }

    /// [`Self::resolve_pool_followed`] for a quick buffer view, with the entry words the backend
    /// makes of it (`None` when the cache is off or the backend has none). The result is a pure
    /// function of the range and the pool-table generation, so it is kept by view ticket and
    /// checked against the range; the generation is read before any resolution, so a change
    /// during one leaves the result under a generation that is dropped at the next look.
    /// Everything else a mirror does to the entry (side tables, stamp, residency) still runs.
    #[allow(clippy::type_complexity)]
    fn resolve_entry(&self, record: [u8; 12], addr: u64, size: u32) -> Option<(Rc<B::Buffer>, *const u8, Option<u64>, Option<[u64; 3]>)> {
        let mode = self.entry_mode.get();
        let len = u64::from(size);
        if mode == EntryMode::Off {
            let (buf, ptr, sig) = self.resolve_pool_followed(addr, len).ok().flatten()?;
            return Some((buf, ptr, sig, None));
        }
        let generation = self.memory.generation();
        let ticket = u64::from_ne_bytes(record[4..].try_into().expect("8 bytes"));
        let kept = {
            let mut cache = self.entry_cache.borrow_mut();
            if cache.generation != generation || cache.map.len() >= ENTRY_CACHE_LIMIT {
                cache.map.clear();
                cache.generation = generation;
            }
            cache.map.get(&ticket).filter(|h| h.addr == addr && h.size == size).and_then(|h| Some((h.buf.upgrade()?, h.ptr, h.sig, h.words)))
        };
        if let Some((buf, ptr, sig, words)) = kept {
            self.entry_hits.set(self.entry_hits.get() + 1);
            #[cfg(target_os = "macos")]
            if self.trace_mirrors { frame_time::count(Metric::EntryCacheHits, 1); }
            if mode == EntryMode::On { return Some((buf, ptr, sig, Some(words))); }
            let fresh = self.resolve_pool_followed(addr, len).ok().flatten();
            let same = fresh.as_ref().is_some_and(|(b, p, s)| {
                Rc::ptr_eq(b, &buf) && *p == ptr && *s == sig && self.backend.buffer_words(b, *p, size) == Some(words)
            });
            if !same {
                let n = self.entry_missed.get() + 1;
                self.entry_missed.set(n);
                #[cfg(target_os = "macos")]
                frame_time::count(Metric::EntryCacheMissed, 1);
                if n <= 64 || n.is_power_of_two() {
                    tracing::warn!(missed = n, addr = format!("{addr:#x}"), size, "BAREMETAL_ENTRY_CACHE: a kept buffer view differs from a new resolution");
                }
            }
            let (buf, ptr, sig) = fresh?;
            return Some((buf, ptr, sig, None));
        }
        let (buf, ptr, sig) = self.resolve_pool_followed(addr, len).ok().flatten()?;
        let words = self.backend.buffer_words(&buf, ptr, size);
        if let Some(words) = words {
            self.entry_cache.borrow_mut().map.insert(ticket, EntryHit { addr, size, buf: Rc::downgrade(&buf), ptr, sig, words });
        }
        // Verify mode writes as the cache-off path does.
        Some((buf, ptr, sig, if mode == EntryMode::On { words } else { None }))
    }

    /// The decode-cache miss counters of one quick mirror, as the general path counts them.
    fn count_quick(&self, record: [u8; 12], nothing: Option<Nothing>, constant: bool) {
        #[cfg(test)]
        self.quick_mirrored.set(self.quick_mirrored.get() + 1);
        #[cfg(target_os = "macos")]
        if self.trace_mirrors {
            use mirror_cache::Miss;
            let reason = if !self.cache_mirrors { Miss::Disabled } else {
                match self.mirror_misses.borrow().get(&record) {
                    None | Some(Miss::Cold) => Miss::Uncacheable,
                    Some(reason) => *reason,
                }
            };
            frame_time::count(reason.metric(), 1);
            frame_time::count(match nothing {
                Some(nothing) => nothing.metric(),
                None if constant => Metric::MissConstant,
                None => Metric::MissBuffer,
            }, 1);
            frame_time::count(Metric::MirrorQuick, 1);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (record, nothing, constant);
    }

    /// Keeps only a compatible, still-live SRV. Nulls, writes and incompatible views follow
    /// ordinary invalidation. Leave both the descriptor and its side tables intact for the retry.
    fn defer_placed_srv(&self, heap: &NativeHeap<B>, index: usize, record: [u8; 12]) -> bool {
        use crate::descriptor::View;
        let Some(old) = heap.shown(index) else { return false };
        let mirrored = heap.mirrored.borrow();
        let Some(stamp) = mirrored.get(&index) else { return false };
        if stamp.resources != Some((old, self.resource_version(old))) || !self.knows(old) {
            return false;
        }
        let views = crate::descriptor::view_records();
        let (old, new) = (views.get(stamp.record), views.get(record));
        let (Ok(View::Placed(false, old_res, old_desc)), Ok(View::Placed(false, res, desc))) =
            (old.as_deref(), new.as_deref())
        else { return false };
        // The placed key also ignores resource-description padding.
        if res[0] <= 1 || res[0] != old_res[0] || res[2..13] != old_res[2..13] || desc[..10] != old_desc[..10] {
            return false;
        }
        let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
        let replacement = super::textures::placed_key(address, res);
        if !self.is_evicted(replacement) || self.is_covered(replacement) {
            return false;
        }
        self.wanted.borrow_mut().push(replacement);
        true
    }

    /// LOCAL DIAG (not for commit, `BAREMETAL_DIAG_HEAP_WRITERS=1`): whether `[addr, addr + len)` overlaps
    /// the record memory of any descriptor heap; counted per kind each 5 s, the first 30 logged.
    fn diag_heap_overlap(&self, addr: u64, len: u64, from_heap: u64, from_index: usize, what: &'static str, record: Option<[u8; 12]>, writable: Option<bool>) {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static CHECKED: AtomicU64 = AtomicU64::new(0);
        static OVER_RANGE: AtomicU64 = AtomicU64::new(0);
        static WRITABLE_OVER_RECORDS: AtomicU64 = AtomicU64::new(0);
        static READ_OVER_RECORDS: AtomicU64 = AtomicU64::new(0);
        static SEEN: std::sync::Mutex<Option<std::collections::HashMap<(u64, u64, Option<bool>), usize>>> = std::sync::Mutex::new(None);
        static SHOWN: AtomicU64 = AtomicU64::new(0);
        static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        CHECKED.fetch_add(1, Relaxed);
        if addr != 0 && len != 0 {
            for h in self.heaps.borrow().iter() {
                let step = Self::step(h.kind);
                let lo = h.start;
                let hi = h.start + (h.count as u64) * step;
                if !(addr < hi && addr.saturating_add(len) > lo) {
                    continue;
                }
                OVER_RANGE.fetch_add(1, Relaxed);
                // Live descriptor records under the range: counted once per distinct view.
                let key = (addr, len, writable);
                let live = {
                    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                    let seen = seen.get_or_insert_with(Default::default);
                    match seen.get(&key) {
                        Some(&n) => n,
                        None => {
                            let first = ((addr.max(lo) - lo) / step) as usize;
                            let last = ((addr.saturating_add(len).min(hi) - lo).div_ceil(step)) as usize;
                            let mut n = 0usize;
                            if let Ok(m) = h.mirrored.try_borrow() {
                                m.for_each_in(first..last.min(h.count), |_, _| n += 1);
                            }
                            seen.insert(key, n);
                            if n > 0 && SHOWN.fetch_add(1, Relaxed) < 40 {
                                tracing::warn!(
                                    what, at = format!("{addr:#x}"), len, writable = ?writable, heap = format!("{lo:#x}"),
                                    slots = format!("{first}..{last}"), live_records = n,
                                    from_heap = format!("{from_heap:#x}"), from_index,
                                    record = record.map(|r| format!("{r:02x?}")).unwrap_or_default(),
                                    "DIAG_HEAP_WRITERS: a view or GPU write range over LIVE descriptor records"
                                );
                            }
                            n
                        }
                    }
                };
                if live > 0 {
                    if writable == Some(true) {
                        WRITABLE_OVER_RECORDS.fetch_add(1, Relaxed);
                    } else {
                        READ_OVER_RECORDS.fetch_add(1, Relaxed);
                    }
                }
            }
        }
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(5)) {
            *last = Some(std::time::Instant::now());
            tracing::warn!(
                checked = CHECKED.swap(0, Relaxed), over_heap_range = OVER_RANGE.swap(0, Relaxed),
                writable_over_live_records = WRITABLE_OVER_RECORDS.swap(0, Relaxed),
                read_only_over_live_records = READ_OVER_RECORDS.swap(0, Relaxed),
                "DIAG_HEAP_WRITERS: views and GPU writes checked since the last line"
            );
        }
    }

    /// Both callers have already checked the slot's stamp; table scans also supply its bytes.
    fn mirror_record(&self, heap: &NativeHeap<B>, index: usize, record: [u8; 12], memory: u64, epoch: u64) -> Result<bool, String> {
        put_off_why(0); // LOCAL DIAG
        if self.keep_placed_srv && self.defer_placed_srv(heap, index, record) {
            put_off_why(1); // LOCAL DIAG
            return Ok(false);
        }
        Self::forget_entry(heap, index);
        let miss = match self.cached_mirror(heap, index, record, memory, epoch) {
            Ok(()) => return Ok(true), Err(reason) => reason,
        };
        let (view, nothing) = match crate::descriptor::view_records().get(record) {
            Ok(view) => (Some(view.into_owned()), Nothing::Unknown),
            Err(e) => (None, Nothing::of(e)),
        };
        if heap.kind == HeapKind::Resource
            && let Some(addresses) = &*heap.addresses.borrow()
        {
            addresses.write_at(8 * index, &self.address_words(view.as_ref()));
        }
        if heap.kind == HeapKind::Resource
            && let Some(strides) = &*heap.strides.borrow()
        {
            self.write_strides(strides, index, view.as_ref());
        }
        let Some(view) = view else {
            let _miss = self.miss_counter(miss, None, None, nothing);
            put_off_why(2); // LOCAL DIAG
            return Ok(false);
        };
        let mut stamp = self.stamp_of(record, memory, epoch, &view);
        let resources = self.resources.borrow();
        let decoded = decode(&view, &resources);
        let nothing = Nothing::undecoded(&view, &resources);
        // Plain buffer views are just a pool lookup and entry words. Only views that may
        // need an expensive texture-buffer promotion retain decoded backend snapshots.
        let mut cacheable = !self.fast_buffers
            || !matches!(&decoded, Some(Decoded::Buffer { addr, .. }) if *addr != 0)
            || typed_buffer(&view, &resources).is_some();
        let miss = self.miss_counter(miss, decoded.as_ref(), Some(&view), nothing);
        let Some(decoded) = decoded else { put_off_why(3); return Ok(false); }; // LOCAL DIAG reason
        // LOCAL DIAG (not for commit, BAREMETAL_DIAG_HEAP_WRITERS=1): a buffer view over descriptor memory.
        if diag_tw_on() && let Decoded::Buffer { addr, size } = &decoded {
            use crate::descriptor::View as DV;
            if matches!(view, DV::Unordered(..) | DV::Placed(true, ..)) {
                diag_tw_writable(*addr, u64::from(*size)); // LOCAL DIAG
            }
        }
        if diag_heap_writers_on() && let Decoded::Buffer { addr, size } = &decoded {
            use crate::descriptor::View as DV;
            let writable = matches!(view, DV::Unordered(..) | DV::Placed(true, ..));
            self.diag_heap_overlap(*addr, u64::from(*size), heap.start, index, "view", Some(record), Some(writable));
        }
        if !matches!(decoded, Decoded::Buffer { .. }) {
            heap.title_views.borrow_mut().remove(&index);
        }
        match decoded {
            // A buffer view of address 0 (what D3D12 writes for a null view): the null view, and
            // mirrored like any other entry, whatever its size. Nothing is ever mapped at 0 here
            // (title addresses are this process's, and `apps/baremetal/build.rs` keeps page 0 as
            // `__PAGEZERO`), and no buffer object is at 0 (a resource at address 0 is refused), so
            // neither a pool nor a wrap of the title's pages can ever hold it. Taken for memory in
            // no pool, it was tried again after every change to the pool table, which world
            // streaming makes all the time. Not a view whose title pages are followed either.
            Decoded::Buffer { addr: 0, .. } => {
                stamp.fixed_null = matches!(view, crate::descriptor::View::Constant(..) | crate::descriptor::View::Placed(..));
                heap.title_views.borrow_mut().remove(&index);
                let null = self.null_view()?;
                self.backend.write_buffer(&heap.heap, index, &null.buf, null.ptr().cast_const(), 0);
                // No typed view over the null view: one pending from the entry's last record goes.
                heap.typed_pending.borrow_mut().set(index, false, false);
                heap.shows(index, None);
            }
            Decoded::Buffer { addr, size } => {
                // Resolve through pool pointers (including stitched spans) first, as on the
                // pre-merge host: a title VA in the pool table need not be mapped in this
                // process. Only a range the span contract cannot serve tries a direct wrap.
                // Keep the wrap's own signature instead of walking again to infer its origin.
                let alias = || self.title_alias(addr, u64::from(size)).map(|(b, p, sig)| (b, p, None, None, Some(sig)));
                let found = self.resolve_view(addr, u64::from(size)).map(|v| (v.buf, v.ptr, v.span, v.own, None));
                let (buf, ptr, own_key) = match found.map_or_else(|e| alias().ok_or(e), Ok) {
                    Ok((buf, ptr, span, own_key, wrapped)) => {
                        if own_key.is_some() {
                            // Short-lived host-memory wraps must never be retained in `mirror_cache`.
                            cacheable = false;
                        } else {
                            // Cross-mapping views benefit from caching their expensive validation.
                            cacheable |= span.is_some() || wrapped.is_some();
                        }
                        if let Some(span) = span {
                            heap.spanned.borrow_mut().insert(index, span);
                            heap.side_views.set(index);
                        }
                        // A view one pool run holds is followed as a wrap is: the title maps
                        // other pool pages under the same addresses (memory it frees and takes
                        // again) and writes the same record, so nothing else mirrors it again
                        // where no bound table shows it. Memory outside the pool table (the
                        // host's own) has no signature; a span is followed by `refresh_spans`.
                        let sig = wrapped.or_else(|| {
                            (span.is_none() && own_key.is_none() && self.follow_pool_views)
                                .then(|| self.alias_signature(addr, u64::from(size)))
                                .flatten()
                        });
                        if let Some(sig) = sig {
                            heap.title_views.borrow_mut().insert(index, (addr, u64::from(size), Some(sig)));
                        } else {
                            heap.title_views.borrow_mut().remove(&index);
                        }
                        (buf, ptr, own_key)
                    }
                    Err(e) => {
                        // Tried again when the title maps memory (a null record is not a view).
                        let mut unmapped = heap.unmapped.borrow_mut();
                        if addr != 0 && size != 0 && unmapped.len() < UNMAPPED_ENTRIES {
                            unmapped.insert(index, (addr, u64::from(size)));
                            heap.side_views.set(index);
                        }
                        drop(unmapped);
                        // Tried again once the pages under it change: a gap the title maps
                        // later, say ([`Self::follow_title_pages`]).
                        if addr != 0 && size != 0 {
                            let sig = self.alias_signature(addr, u64::from(size));
                            heap.title_views.borrow_mut().insert(index, (addr, u64::from(size), sig));
                        }
                        let null = self.null_view()?;
                        self.backend.write_buffer(
                            &heap.heap,
                            index,
                            &null.buf,
                            null.ptr().cast_const(),
                            0,
                        );
                        heap.typed_pending.borrow_mut().set(index, false, false);
                        // The null view has replaced whatever the cached record used to show.
                        heap.mirrored.borrow_mut().remove(&index);
                        heap.pending_mirror.borrow_mut().insert(
                            index,
                            (
                                stamp.record,
                                stamp.memory.get(),
                                stamp.epoch.get(),
                            ),
                        );
                        heap.shows(index, None);
                        return Err(e);
                    }
                };
                self.backend
                    .write_buffer(&heap.heap, index, &buf, ptr, size);
                let (is_typed, is_explicit) = match typed_buffer(&view, &resources) {
                    Some((_, _, explicit)) => (true, explicit),
                    None => (false, false),
                };
                if super::descriptors::tracing_formats() {
                    super::descriptors::note_untyped(heap.start, index, &view, is_typed);
                }
                heap.typed_pending
                    .borrow_mut()
                    .set(index, is_typed, is_explicit);
                heap.shows(index, None);
                heap.shows_own(index, own_key);
            }
            Decoded::Image {
                resource,
                dim,
                mips,
                slices,
                format,
                min_lod,
                swizzle,
            } => {
                let Some(Res::Texture(tex)) = resources.get(&resource) else {
                    if self.is_covered(resource) {
                        self.backend.clear_entry(&heap.heap, index);
                        heap.shows(index, None);
                        heap.typed_pending.borrow_mut().set(index, false, false);
                        heap.pending_mirror.borrow_mut().remove(&index);
                        heap.mirrored.borrow_mut().insert(index, stamp);
                        return Ok(true);
                    }
                    // An evicted texture: made again at the next submission, which writes this
                    // entry then (registering bumps the epoch its retry waits for). Until then the
                    // entry shows nothing rather than what it showed before.
                    if self.evicted.borrow().contains(&resource) {
                        self.wanted.borrow_mut().push(resource);
                        self.backend.clear_entry(&heap.heap, index);
                        heap.shows(index, None);
                    }
                    // A view of no resource (D3D12's null descriptor): reads 0 and sizes 0, as the
                    // zeroed entry does, not as the view shown there before.
                    if resource == 0 {
                        self.backend.clear_entry(&heap.heap, index);
                        heap.shows(index, None);
                        heap.typed_pending.borrow_mut().set(index, false, false);
                        heap.pending_mirror.borrow_mut().remove(&index);
                        heap.mirrored.borrow_mut().insert(index, stamp);
                        return Ok(true);
                    }
                    // A placed view the host never made: made at the next sync now that an entry
                    // names it (`Title::realize_named_placed`); until then the entry is put off.
                    if let crate::descriptor::View::Placed(_, res, d) = &view
                        && placed_named_on()
                        && !self.evicted.borrow().contains(&resource)
                    {
                        let address = u64::from(d[10]) | u64::from(d[11]) << 32;
                        let mut unmade = self.unmade_placed.borrow_mut();
                        if unmade.1.insert(resource) {
                            unmade.0.push((address, *res));
                        }
                    }
                    put_off_why(4); // LOCAL DIAG
                    return Ok(false);
                };
                // A depth texture: an unordered access view shows a plane of its writable twin
                // (in the plane's own format, whatever the view's), any other view the texture.
                let plane = self.twin_plane(resource, tex, &view);
                if plane.is_some() {
                    let uses = if matches!(view, crate::descriptor::View::Unordered(..) | crate::descriptor::View::Placed(true, ..)) { &heap.twin_uavs } else { &heap.twin_srvs };
                    uses.borrow_mut().insert(index, resource);
                    heap.side_views.set(index);
                } else if self.depths.borrow().contains_key(&resource) {
                    heap.depth_srvs.borrow_mut().insert(index, resource);
                    heap.side_views.set(index);
                }
                if matches!(view, crate::descriptor::View::Unordered(..) | crate::descriptor::View::Placed(true, ..)) {
                    self.unordered.borrow_mut().insert(resource);
                    // `UAV_VIEWS_GPU_WRITTEN`: a texture shown for unordered access is the GPU's from now on.
                    // A shader that indexes the heap itself, or a pixel shader, may write it, which
                    // `note_written` (the bound tables of prepared dispatches) does not see; filled again
                    // from title memory (which the GPU's writes never reach) whenever the scanner saw that
                    // memory change, what such a shader wrote was replaced by stale bytes (in the cell, a
                    // dozen such textures every ~15 frames: screen-space buffers, 1x1 reductions). Its first
                    // upload still comes from title memory.
                    if uav_views_gpu_written() {
                        self.gpu_written.borrow_mut().insert(resource);
                    }
                }
                let format = format.or_else(|| info_format(resource));
                // A view with an explicit dimension, slice range or component mapping but no mip
                // range is the whole texture with that override.
                let mips = mips.or((dim.is_some() || slices.is_some() || swizzle != ViewDesc::IDENTITY).then_some((0, u32::MAX)));
                sampled_levels::note_view(self, resource, mips, min_lod);
                match (mips, format) {
                    _ if plane.is_some() => {
                        let (texture, format) = plane.as_ref().expect("a plane");
                        let desc = twin::plane_view_of(*format, mips, swizzle, dim, slices, self.twin_layers_of(texture));
                        let v = self.backend.create_texture_view(texture, &desc)?;
                        self.backend.write_texture(&heap.heap, index, &v, if twin::preserve_view() { min_lod } else { 0.0 });
                    }
                    (Some((first, count)), Some(format)) if count > 0 => {
                        let (dropped, host_mips) = self.dropped.borrow().get(&resource).copied().unwrap_or((0, 0));
                        let mips = super::textures::host_mip_range(first as usize, count as usize, dropped, host_mips);
                        let v = self.backend.create_texture_view(
                            tex,
                            &ViewDesc {
                                format,
                                dim,
                                mips,
                                slices: slices.map_or((0, usize::MAX), |(first, count)| {
                                    (first as usize, count as usize)
                                }),
                                swizzle,
                            },
                        )?;
                        let min_lod = super::descriptors::host_min_lod(min_lod, first, dropped);
                        self.backend.write_texture(&heap.heap, index, &v, min_lod);
                    }
                    _ => self.backend.write_texture(&heap.heap, index, tex, min_lod),
                }
                heap.typed_pending.borrow_mut().set(index, false, false);
                heap.shows(index, Some(resource));
            }
            Decoded::Sampler { desc, lod_bias } => {
                let s = self.backend.create_sampler(&desc)?;
                self.backend.write_sampler(&heap.heap, index, &s, lod_bias);
                heap.typed_pending.borrow_mut().set(index, false, false);
                heap.shows(index, None);
            }
        }
        if cacheable { self.cache_mirror(heap, index, &Rc::new(stamp.clone()), &view); }
        else if self.cache_mirrors && miss.reason.get() == mirror_cache::Miss::Cold {
            miss.reason.set(mirror_cache::Miss::Uncacheable);
        }
        heap.mark_mirrored(index, stamp);
        Ok(true)
    }

    /// Minimum entries of each bound table checked at submission when a shader has no
    /// metadata for that table (or declares fewer entries).
    const TABLE_CHECK: usize = 16;

    /// Turns the collection of GPU-written texture keys on or off.
    pub(super) fn collect_written(&self, on: bool) {
        *self.written.borrow_mut() = on.then(Default::default);
    }

    pub(super) fn collecting_written(&self) -> bool {
        self.written.borrow().is_some()
    }

    /// The keys collected since the last call.
    pub(super) fn take_written(&self) -> Vec<usize> {
        self.written.borrow_mut().as_mut().map_or_else(Vec::new, |w| w.drain().collect())
    }

    /// The textures dispatches prepared since the last call bound for unordered access, copy-back
    /// or not ([`Self::note_written`]).
    #[cfg(target_os = "macos")]
    pub(super) fn take_gpu_written(&self) -> Vec<usize> {
        self.gpu_written.borrow_mut().drain().collect()
    }

    /// Notes `key` as a prepared dispatch's [`Self::note_written`] does.
    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn note_written_key_for_test(&self, key: usize) {
        self.gpu_written.borrow_mut().insert(key);
    }

    /// Notes the textures the tables `root` binds hold unordered access views of: what a prepared
    /// dispatch may write. More than it does write (the shader may not use every entry).
    ///
    /// shortcut: a shader that indexes the descriptor heap itself, and pixel shader writes, are
    /// not seen; add them when a title texture needs it.
    fn note_written(&self, root: &[Option<Root<B>>], binding: Option<&Binding>) {
        use crate::descriptor::View;
        let mut written = Vec::new();
        for (slot, r) in root.iter().enumerate() {
            let Some(Root::Table(h, at)) = r else { continue };
            if h.kind != HeapKind::Resource {
                continue;
            }
            // `BAREMETAL_UAV_DECLARED_ONLY=1`: only the entries the shader's metadata declares for
            // this table, so a neighbour it never names keeps taking the title's uploads.
            let declared = super::textures::uav_declared_only()
                .then(|| table_declared_count(slot, binding))
                .flatten();
            let span = match declared {
                Some(n) => *at..(*at + n).min(h.count),
                None => Self::table_span(h, slot, *at, binding),
            };
            // Plain loads where the heap's memory is known readable, as `remirror_tables` does:
            // no system call a table and dispatch.
            let loaded = self.records_readable(h);
            let records = if loaded {
                Vec::new()
            } else {
                #[cfg(target_os = "macos")]
                let _read = Timer::counted(Metric::SafeRead, Metric::SafeReads);
                Self::table_records(h, span.clone())
            };
            let step = Self::step(h.kind);
            // Decoded in place under one lock of the view table: only the written keys are kept.
            let views = crate::descriptor::view_records();
            let mut note = |record: [u8; 12]| match views.get(record).as_deref() {
                Ok(View::Unordered(r, ..)) => written.push(*r),
                Ok(View::Placed(true, res, d)) if res[0] > 1 => {
                    let address = u64::from(d[10]) | u64::from(d[11]) << 32;
                    written.push(super::textures::placed_key(address, res));
                }
                _ => {}
            };
            if loaded {
                // SAFETY: `records_readable` covers the heap's whole range, which the span is in.
                span.for_each(|index| note(unsafe { record_loaded(h.start + index as u64 * step) }));
            } else {
                records.into_iter().for_each(note);
            }
        }
        if let Some(back) = self.written.borrow_mut().as_mut() {
            back.extend(written.iter().copied());
        }
        self.gpu_written.borrow_mut().extend(written);
    }

    /// The entries of the table bound at root `slot` from entry `at` that a submission checks
    /// ([`Self::remirror_tables`]): as many as the shader's table ranges reach, at least
    /// [`Self::TABLE_CHECK`], within the heap.
    fn table_span(h: &NativeHeap<B>, slot: usize, at: usize, binding: Option<&Binding>) -> std::ops::Range<usize> {
        at..(at + table_check_count(slot, binding, Self::TABLE_CHECK)).min(h.count)
    }

    /// The title's records of entries `span` of `h`: the whole span in one read (a system call),
    /// entry by entry only if part of it cannot be read. Never plain loads: an unreadable record
    /// reads as zeros.
    fn table_records(h: &NativeHeap<B>, span: std::ops::Range<usize>) -> Vec<[u8; 12]> {
        let step = Self::step(h.kind) as usize;
        let mut bytes = vec![0u8; span.len() * step];
        if super::safe_read((h.start + (span.start * step) as u64) as *const u8, &mut bytes) {
            bytes.chunks(step).map(|r| r[..12].try_into().expect("12 bytes")).collect()
        } else {
            span.map(|index| record_at(h.start + (index * step) as u64)).collect()
        }
    }

    /// The resources the records of the tables `lists`' draws and dispatches bind name now: the
    /// entries [`Self::remirror_tables`] mirrors when the lists are encoded, so a texture named
    /// there must be made before (the texture budget).
    pub(crate) fn resources_named<'a>(
        &self,
        lists: impl Iterator<Item = &'a NativeList<B>>,
    ) -> std::collections::HashSet<usize>
    where
        B: 'a,
    {
        use crate::descriptor::View;
        let mut tables = Vec::new();
        for cmd in lists.flat_map(|l| &l.cmds) {
            let (root, binding) = match cmd {
                Cmd::Dispatch { root, pso, .. } => (root, pso.binding.as_ref()),
                Cmd::Draw { root, binding, .. } => (root, binding.as_deref()),
                _ => continue,
            };
            for (slot, r) in root.iter().enumerate() {
                let Some(Root::Table(h, at)) = r else { continue };
                if h.kind == HeapKind::Resource {
                    let span = Self::table_span(h, slot, *at, binding);
                    if !span.is_empty() {
                        tables.push((h.start, span.start, span.end));
                    }
                }
            }
        }
        tables.sort_unstable();
        tables.dedup();
        let mut named = std::collections::HashSet::new();
        let mut records = Vec::new();
        let mut views = None;
        let step = Self::step(HeapKind::Resource) as usize;
        let mut scan = |heap: u64, start: usize, end: usize| {
            records.resize((end - start) * step, 0);
            if !super::safe_read((heap + (start * step) as u64) as *const u8, &mut records) {
                return false;
            }
            for record in records.chunks_exact(step).filter(|r| r[..12] != [0; 12]) {
                let record: [u8; 12] = record[..12].try_into().expect("12 bytes");
                let views = views.get_or_insert_with(crate::descriptor::view_records);
                if let Ok(v) = views.get(record) {
                    match &*v {
                        View::Shader(r, _) | View::Unordered(r, ..) => {
                            named.insert(*r);
                        }
                        View::Placed(_, res, d) => {
                            named.insert(super::textures::placed_key(
                                u64::from(d[10]) | u64::from(d[11]) << 32,
                                res,
                            ));
                        }
                        _ => {}
                    }
                }
            }
            true
        };
        let mut first = 0;
        while let Some(&(heap, start, mut end)) = tables.get(first) {
            let mut next = first + 1;
            // Overlapping tables across shaders may have different lengths but name the same
            // entries. Read their union once, falling back to each table if a page is unmapped.
            while let Some(&(next_heap, next_start, next_end)) = tables.get(next) {
                if next_heap != heap || next_start > end {
                    break;
                }
                end = end.max(next_end);
                next += 1;
            }
            if !scan(heap, start, end) && next - first > 1 {
                for &(heap, start, end) in &tables[first..next] {
                    scan(heap, start, end);
                }
            }
            first = next;
        }
        named
    }

    /// Whether any texture is given up under the texture budget and not made again.
    pub(crate) fn any_evicted(&self) -> bool {
        !self.evicted.borrow().is_empty()
    }

    /// Mirrors again entries whose record, mapping or resource identity changed since
    /// they were last mirrored. The title copies records into its shader-visible heaps with plain
    /// stores (the content draws' constant buffers, from frame ~700), which no device call reports,
    /// so their host entries stayed empty and the shaders read zeros.
    fn remirror_tables(&self, root: &[Option<Root<B>>], binding: Option<&Binding>) {
        self.remirror_tables_with_batch(root, binding, None);
    }

    fn remirror_tables_with_batch(
        &self,
        root: &[Option<Root<B>>],
        binding: Option<&Binding>,
        batch: Option<&descriptor_batch::Check>,
    ) {
        // Inclusive of mirror() calls; report separately so they are not added twice to mirror.
        #[cfg(target_os = "macos")]
        let _remirror = Timer::counted(Metric::Remirror, Metric::Remirrors);
        let pool_gen = self.memory.generation();
        // `BAREMETAL_TRACE_DESCRIPTORS`: each entry mirrored again counted by why (#15).
        let trace = super::descriptor_trace::on();
        let program = binding.map_or("no binding", |b| &*b.name);
        // LOCAL DIAG (BAREMETAL_DIAG_CBV_DUMP=a,b,...): the first command of each frame whose program contains
        // one of these: its root constants, root views and table constant buffers, as title memory holds them now.
        if let Some(wants) = diag_cbv_dump() {
            if let Some(want) = wants.iter().find(|w| program.contains(w.as_str())) {
                self.diag_cbv_dump_command(want, root, binding);
            }
        }
        for (slot, r) in root.iter().enumerate() {
            let Some(Root::Table(h, at)) = r else { continue };
            let mut checked = 0;
            let mut causes = super::descriptor_trace::Causes::default();
            let step = Self::step(h.kind) as usize;
            let end = Self::table_span(h, slot, *at, binding).end;
            // The trace (#15): how far the shaders can read this table when they are all known,
            // what the draw needs of it (as far as they read, even past what is checked), and the
            // attempts past that bound.
            let reach = if trace {
                super::descriptor_trace::known_reach(h.kind == HeapKind::Resource, binding, slot)
            } else {
                None
            };
            let past_from = reach.map(|n| at.saturating_add(n).min(end));
            if trace {
                let needed_end = reach.map_or(end, |n| at.saturating_add(n).min(h.count));
                super::descriptor_trace::needed(h.start, (*at, needed_end));
            }
            let mut past = Vec::new();
            if heap_set_trace().is_some() {
                let frame = (crate::frame::current() as u32).saturating_add(1);
                let mut used = h.used.borrow_mut();
                if used.len() < end {
                    used.resize(h.count.max(end), 0);
                }
                used[*at..end].fill(frame);
            }
            if diag_readers_on() {
                DIAG_READ_TABLES.with(|t| t.borrow_mut().push((h.start, h.count, *at, end)));
            }
            let table = (h.start, Rc::as_ptr(h).cast(), *at, end);
            let dependencies = table_clean::Dependencies {
                memory: pool_gen, resources: self.resources_epoch.get(), spans: self.spans_made.get(),
            };
            let live = !matches!(h.records.get(), super::list::Records::Released);
            // The parts of the table not found clean in this preparation: all or none of it
            // unless `BAREMETAL_TABLE_CLEAN_RANGES` keeps what overlapping tables found clean.
            let gaps = if live { self.clean_tables.gaps(table, dependencies) } else { vec![(*at, end)] };
            if gaps.is_empty() {
                self.clean_tables.recycle(gaps);
                #[cfg(target_os = "macos")]
                if self.trace_mirrors {
                    frame_time::count(Metric::TableClean, 1);
                    frame_time::count(Metric::TableEntriesSkipped, end.saturating_sub(*at) as u64);
                }
                super::descriptor_trace::clean(h.start, slot, (*at, end));
                continue;
            }
            #[cfg(target_os = "macos")]
            if self.trace_mirrors {
                frame_time::count(Metric::TableScan, 1);
                let scanned: usize = gaps.iter().map(|g| g.1 - g.0).sum();
                frame_time::count(Metric::TableEntriesScanned, scanned as u64);
                frame_time::count(Metric::TableEntriesSkipped, end.saturating_sub(*at).saturating_sub(scanned) as u64);
            }
            let mut complete = true;
            let mut whole_all = true;
            let mut reads_failed = 0;
            let (table_at, table_end) = (*at, end);
            // Each part not known clean is read on its own (`at` and `end` are the part's below).
            for &(gap_at, gap_end) in &gaps {
            let (at, end) = (&gap_at, gap_end);
            // Plain loads where the heap's memory is known readable; otherwise the whole span in
            // one read (a system call each), entry by entry only if part of it cannot be read.
            let loads = self.records_readable(h);
            let mut span = Vec::new();
            let whole = loads || {
                span.resize(end.saturating_sub(*at) * step, 0u8);
                #[cfg(target_os = "macos")]
                let _read = Timer::counted(Metric::SafeRead, Metric::SafeReads);
                super::safe_read((h.start + (*at * step) as u64) as *const u8, &mut span)
            };
            #[cfg(target_os = "macos")]
            if loads && self.trace_mirrors { frame_time::count(Metric::RecordLoads, 1); }
            // LOCAL DIAG (not for commit, BAREMETAL_DIAG_RECORD_CHECK=1): the records this table shows
            // the submission, sampled, to compare once its work has run ([`diag_records_check`]).
            if whole && diag_record_check_on() && end > *at && diag_record_sample() {
                let mut bytes = Vec::with_capacity((end - *at) * 12);
                for index in *at..end {
                    let r: [u8; 12] = if loads {
                        // SAFETY: as `record_of` below.
                        unsafe { record_loaded(h.start + (index * step) as u64) }
                    } else {
                        span[(index - *at) * step..][..12].try_into().expect("12 bytes")
                    };
                    bytes.extend_from_slice(&r);
                }
                DIAG_RECORDS.with(|d| d.borrow_mut().0.push((h.start, *at, step, bytes)));
            }
            // The record, and whether it could be read (zeros when not).
            let record_of = |index: usize| -> ([u8; 12], bool) {
                let handle = h.start + (index * step) as u64;
                if loads {
                    // SAFETY: `records_readable` covers the heap's whole range, which the span is in.
                    (unsafe { record_loaded(handle) }, true)
                } else if whole {
                    (span[(index - *at) * step..][..12].try_into().expect("12 bytes"), true)
                } else {
                    #[cfg(target_os = "macos")]
                    let _read = Timer::counted(Metric::SafeRead, Metric::SafeReads);
                    record_read(handle)
                }
            };
            // LOCAL DIAG (BAREMETAL_DIAG_TITLE_WRITES): constant buffers this draw's table names, hashed now.
            if DIAG_TW_SAMPLE.with(std::cell::Cell::get) {
                static TW_ENTRIES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
                let tw_entries = *TW_ENTRIES.get_or_init(|| std::env::var("BAREMETAL_DIAG_TW_ENTRIES").ok().and_then(|v| v.parse().ok()).unwrap_or(32));
                for index in *at..end.min(*at + tw_entries) {
                    let (rec, ok) = record_of(index);
                    if !ok {
                        continue;
                    }
                    if let Ok(v) = crate::descriptor::view_records().get(rec) {
                        if let crate::descriptor::View::Constant(addr, size) = v.as_ref() {
                            diag_tw_note(*addr, *size, "table cbv", program);
                        } else if matches!(v.as_ref(), crate::descriptor::View::Shader(..)) {
                            let decoded = { let resources = self.resources.borrow(); decode(v.as_ref(), &resources) };
                            if let Some(Decoded::Buffer { addr, size }) = decoded {
                                static TW_CAP: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
                                let cap = *TW_CAP.get_or_init(|| std::env::var("BAREMETAL_DIAG_TW_CAP").ok().and_then(|v| v.parse().ok()).unwrap_or(1 << 20));
                                diag_tw_note(addr, size.min(cap), "table srv", program);
                            }
                        }
                    }
                }
            }
            // One entry that needs it, mirrored: the quick path if it was classified for it.
            let mut mirror_entry = |index: usize, record: [u8; 12], read: bool, kind: Quick, res_gen: u64| {
                let handle = h.start + (index * step) as u64;
                // LOCAL DIAG (not for commit, BAREMETAL_DIAG_READERS=1): who still reads what this rewrites.
                if diag_readers_on() {
                    let old = h.mirrored.borrow().get(&index).map(|s| s.record);
                    if old.is_some_and(|o| o != record) {
                        diag_reader_hazard(h.start, index, program, self.submissions.get(), |m| self.backend.work_done(m));
                    }
                }
                // Asked before the mirror below replaces the stamp or the pending attempt.
                if trace {
                    causes.add(self.remirror_cause(h, index, read.then_some(record), pool_gen, res_gen));
                    if past_from.is_some_and(|from| index >= from) {
                        past.push(index);
                    }
                }
                if super::silent::on() {
                    super::silent::used("table-view", program, slot as u32);
                }
                diag_mirror_repeat(h.start, index, record); // LOCAL DIAG
                let quick_done = self.mirror_quick(h, index, record, kind, pool_gen, res_gen);
                #[cfg(target_os = "macos")]
                if quick_done.is_some() && self.trace_mirrors { frame_time::count(Metric::Mirrors, 1); }
                // shortcut: views of resources the host has not realized yet are not made here
                // (`glue::mirror` does that for device writes); such an entry stays as it was.
                let result = if let Some(done) = quick_done {
                    done
                } else if self.cache_mirrors {
                    #[cfg(target_os = "macos")]
                    let _mirror = self.trace_mirrors.then(|| Timer::counted(Metric::Mirror, Metric::Mirrors));
                    self.mirror_record(h, index, record, pool_gen, res_gen)
                } else {
                    self.mirror(handle)
                };
                match result {
                    Ok(true) => {
                        if trace { causes.made += 1; }
                    }
                    Ok(false) => {
                        if trace { causes.put_off += 1; }
                        note_put_off(h.shown(index).is_some()); // LOCAL DIAG
                        h.pending_mirror
                            .borrow_mut()
                            .insert(index, (record, pool_gen, res_gen));
                    }
                    Err(e) => {
                        if trace { causes.failed += 1; }
                        complete = false;
                        tracing::debug!(error = %e, handle = format!("{handle:#x}"), "a table entry was not mirrored at submission");
                        // The entry keeps its old view for this submission (`BAREMETAL_TRACE_SILENT`).
                        if super::silent::on() {
                            super::silent::note("table-view", program, slot as u32, handle, "entry");
                        }
                    }
                }
                // Only mirror() records success. In particular a null view
                // after an unmapped-buffer failure must be retried once mapped.
                // The trace: what this attempt left holds the zeros of a failed read.
                if trace && !read {
                    super::descriptor_trace::attempted_unread(&h.unread, index, Self::trace_reference(h, index));
                }
            };
            // Every record of the table checked and, if changed, classified in one pass: the
            // stamps, the pending retries and the resources borrowed once, and one lock of the
            // view table, released before anything is written. Only the changed entries are
            // kept, each with the bytes read: the bytes classified are the bytes mirrored and
            // stamped. What the pass decided holds while the resource epoch is the one it was
            // decided under (a UAV mirrored here can create a twin and invalidate later SRVs of
            // the table): from the first entry after a change, the exact loop below takes over.
            let mut exact_from = *at;
            if whole && self.quick_mirrors(h) {
                let mut quick = self.quick.take();
                quick.clear();
                let classified = self.resources_epoch.get();
                if let Some(batch) = batch
                    && let Some(ordered) = self.clean_tables.ordered_slots(table, dependencies)
                {
                    let indices = batch.ordered_slots(table.1, ordered);
                    self.classify_changes(h, indices.iter().copied(), dependencies, &mut quick, |i| record_of(i).0);
                } else {
                    self.classify_changes(h, *at..end, dependencies, &mut quick, |i| record_of(i).0);
                }
                exact_from = end;
                for &(index, record, kind) in &quick {
                    mirror_entry(index, record, true, kind, classified);
                    if self.resources_epoch.get() != classified {
                        exact_from = index + 1;
                        break;
                    }
                }
                checked += (exact_from - *at) as u64;
                self.quick.replace(quick);
            }
            for index in exact_from..end {
                let (record, read) = record_of(index);
                checked += 1;
                reads_failed += u64::from(!read);
                // A preceding UAV can create a twin and invalidate later SRVs in this table.
                let res_gen = self.resources_epoch.get();
                if (record == [0; 12] && !h.mirrored.borrow().contains_key(&index))
                    || self.mirror_current(h, index, record, pool_gen, res_gen)
                    || h.pending_mirror.borrow().get(&index) == Some(&(record, pool_gen, res_gen))
                {
                    continue;
                }
                mirror_entry(index, record, read, Quick::General, res_gen);
            }
            whole_all &= whole;
            }
            self.clean_tables.recycle(gaps);
            // A UAV can create a twin during this scan; never certify earlier entries against
            // an epoch they were not checked against. Mapping changes likewise force a retry.
            if live && complete && whole_all && dependencies == (table_clean::Dependencies {
                memory: self.memory.generation(), resources: self.resources_epoch.get(), spans: self.spans_made.get(),
            }) { self.clean_tables.mark(table, dependencies); }
            causes.reads_failed = reads_failed;
            super::descriptor_trace::record(h.start, slot, (table_at, table_end), checked, &causes);
            if let Some(from) = past_from {
                super::descriptor_trace::past_bound(h.start, (end - from) as u64, &past);
            }
        }
        // LOCAL DIAG: this draw's tables are read by this submission's program from here on.
        if diag_readers_on() {
            let seq = self.submissions.get();
            let tables = DIAG_READ_TABLES.with(|t| std::mem::take(&mut *t.borrow_mut()));
            for (start, count, at, end) in tables {
                diag_mark_table(start, count, at, end, seq, program);
            }
        }
    }

    /// Why `remirror_tables` mirrors entry `index` of `h` again (`BAREMETAL_TRACE_DESCRIPTORS`,
    /// #15): its bytes (`None`: unreadable) against its pending attempt or its stamp, unless an
    /// unreadable attempt left those, then what made the stamp stale (`stamp_current`, at mappings
    /// `memory` and resource epoch `epoch`). Asked only about entries found changed, before they
    /// are mirrored.
    fn remirror_cause(&self, h: &NativeHeap<B>, index: usize, record: Option<[u8; 12]>, memory: u64, epoch: u64) -> super::descriptor_trace::Why {
        use super::descriptor_trace::{Stamp, left_unread, why};
        let after_unreadable = left_unread(&h.unread, index, Self::trace_reference(h, index));
        let pending = h.pending_mirror.borrow().get(&index).map(|p| p.0);
        let mirrored = h.mirrored.borrow();
        let stamp = mirrored.get(&index).map(|s| Stamp {
            record: &s.record,
            memory_moved: !s.fixed_null && s.memory.get() != memory,
            resource_moved: s.resources.map(|(key, version)| self.resource_version(key) != version),
            epoch_moved: s.epoch.get() != epoch,
        });
        why(record.as_ref(), pending.as_ref(), stamp, after_unreadable)
    }

    /// What the next check of entry `index` of `h` compares its record with (the trace, #15).
    fn trace_reference(h: &NativeHeap<B>, index: usize) -> super::descriptor_trace::Reference {
        super::descriptor_trace::Reference {
            pending: h.pending_mirror.borrow().get(&index).copied(),
            stamp: h.mirrored.borrow().get(&index).map(|s| s.record),
        }
    }

    /// Promotes unmaterialized buffer entries to `texture_buffer` views lazily when the bound
    /// shader uses DXIL `TypedBuffer` operations: only the bound `Root::Table` spans, plus
    /// explicit (`stride == 0`) typed buffer views in `heap` when the shader also indexes
    /// `ResourceDescriptorHeap` directly.
    fn materialize_typed_buffers(
        &self,
        root: &[Option<Root<B>>],
        binding: Option<&Binding>,
        heap: Option<&Rc<NativeHeap<B>>>,
    ) {
        let any_typed = binding
            .is_none_or(|b| b.typed_buffers || b.ps.as_ref().is_some_and(|p| p.typed_buffers));
        if !any_typed {
            return;
        }
        let memory = self.memory.generation();
        let promote = |h: &NativeHeap<B>, index: usize| {
            let handle = h.start + index as u64 * Self::step(h.kind);
            // Same descriptor-write exclusion as descriptor::view: the title supplied this
            // live slot, and must not rewrite it while its command is being prepared.
            // SAFETY: this is the live heap slot the old promotion path read via view(handle).
            let record = unsafe { (handle as *const [u8; 12]).read_unaligned() };
            if self.cached_typed(h, index, record, memory, self.resources_epoch.get()) { return; }
            let Some(view) = crate::descriptor::view_record(record) else { return };
            let resources = self.resources.borrow();
            let (Some(Decoded::Buffer { addr, size }), Some((format, writable, _))) =
                (decode(&view, &resources), typed_buffer(&view, &resources))
            else {
                return;
            };
            drop(resources);
            let resolved = self
                .resolve_view(addr, u64::from(size))
                .ok()
                .map(|v| (v.buf, v.ptr, v.own))
                .or_else(|| self.title_alias(addr, u64::from(size)).map(|(b, p, _)| (b, p, None)));
            if let Some((buf, ptr, own_key)) = resolved {
                #[cfg(target_os = "macos")]
                let _cause = DiagCause::set(9); // LOCAL DIAG: typed promotion
                let typed = self.backend.write_typed_buffer(
                    &h.heap,
                    index,
                    &buf,
                    ptr,
                    size,
                    format,
                    writable,
                );
                h.shows_own(index, own_key);
                self.typed_views.set(self.typed_views.get() + u64::from(typed));
                if own_key.is_none() {
                    self.cache_typed(h, index, record, typed);
                }
            }
        };
        let mut indices = Vec::new();
        for (slot, r) in root.iter().enumerate() {
            let Some(Root::Table(h, at)) = r else { continue };
            if h.kind != HeapKind::Resource {
                continue;
            }
            let check = table_check_count(slot, binding, Self::TABLE_CHECK);
            let end = (*at + check).min(h.count);
            if super::descriptors::tracing_formats() {
                super::descriptors::note_typed_use(h.start, *at, end, binding.map_or("?", |b| &b.name));
            }
            indices.clear();
            h.typed_pending.borrow_mut().drain_range(*at, end, &mut indices);
            for &index in &indices {
                promote(h, index);
            }
        }
        let heap_typed = binding.is_some_and(|b| {
            b.heap_typed_buffers || b.ps.as_ref().is_some_and(|p| p.heap_typed_buffers)
        });
        // LOCAL DIAG (BAREMETAL_DIAG_TYPED_ALL=1): a shader that indexes the heap with typed loads gets every
        // pending typed entry promoted, not only the explicit ones.
        static TYPED_ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let typed_all = *TYPED_ALL.get_or_init(|| std::env::var_os("BAREMETAL_DIAG_TYPED_ALL").is_some());
        if heap_typed && typed_all && let Some(h) = heap {
            indices.clear();
            h.typed_pending.borrow_mut().drain_recent(&mut indices);
            diag_typed_count(indices.len()); // LOCAL DIAG
            for &index in &indices {
                promote(h, index);
            }
        } else if heap_typed
            && let Some(h) = heap
            && h.typed_pending.borrow().has_explicit()
        {
            indices.clear();
            h.typed_pending.borrow_mut().drain_explicit(&mut indices);
            for &index in &indices {
                promote(h, index);
            }
        }
    }

    /// The arguments of a translated title shader: its user-data block, then its root views.
    /// `threads`: the dispatch's thread counts, for a shader that reads them.
    fn translated_args(
        &self,
        root: &[Option<Root<B>>],
        b: &Binding,
        heap: Option<&Rc<NativeHeap<B>>>,
        threads: [u32; 3],
        quad_sample_mask: Option<u8>,
        p: &mut Prep<B>,
        replay: super::recorded_root::Replay<'_>,
    ) -> Result<(), String> {
        use baremetal_shader::emit::{DISPATCH_THREADS, QUAD_SAMPLE_MASK, ROOT_SRV_VIEW, ROOT_UAV_VIEW, ROOT_VIEW_OFFSET};
        use baremetal_shader::RootType;
        let set = |slot: u8| {
            root.get(usize::from(slot))
                .and_then(|r| r.as_ref())
                .ok_or_else(|| format!("root parameter {slot} {NEVER_SET}"))
        };
        let mut args = std::mem::take(&mut p.root);
        // Every draw and dispatch comes here (a draw twice, with its pixel stage): the user data is
        // written in place in one reservation, with no scratch vector, second copy or regrowth
        // for the view addresses after it (about 6.5 ms a world frame went to this loop, #23).
        args.0.reserve(b.dwords * 4 + b.views.len() * 8 + 8);
        if b.dwords > 0 {
            let block = args.0.len();
            let words = replay.start(&mut args, b.dwords, &b.user_data);
            // A root view's SRV, UAV and offset dwords name one address: one pair lookup for them.
            // Keyed on the heap too, since the pair index depends on it (`heap.count`).
            let mut last_view: Option<(*const NativeHeap<B>, u64, (u32, u32))> = None;
            for u in words {
                if u.slot == DISPATCH_THREADS {
                    args.set_dword(block, u.index as usize, threads.get(u.dword as usize).copied().unwrap_or(u32::MAX));
                    continue;
                }
                if u.slot == baremetal_shader::emit::FRAME_SECONDS {
                    args.set_dword(block, u.index as usize, super::exposure::step_bits());
                    continue;
                }
                if u.slot == QUAD_SAMPLE_MASK {
                    args.set_dword(block, u.index as usize, u32::from(quad_sample_mask.unwrap_or(0xf)));
                    continue;
                }
                let value = match (u.root, set(u.slot)?) {
                    (RootType::Constants, Root::Constants(c)) => {
                        c.get(u.dword as usize).copied().unwrap_or(0)
                    }
                    // The byte offset of the table's first entry in its heap.
                    (RootType::Table, Root::Table(h, at)) => (*at as u64 * Self::step(h.kind)) as u32,
                    (RootType::Descriptor, Root::View(a)) if u.dword < 2 => {
                        // The shader computes addresses from these dwords through the page table:
                        // outside every pool they read zeros (`BAREMETAL_TRACE_SILENT`).
                        if u.dword == 0 && super::silent::on() {
                            super::silent::used("root-address", &b.name, u32::from(u.slot));
                            if self.memory.mapping_at(*a).is_none() {
                                let class = super::silent::class(*a, self.has_own_buffer(*a));
                                super::silent::note("root-address", &b.name, u32::from(u.slot), *a, class);
                            }
                        }
                        (a >> (32 * u.dword)) as u32
                    }
                    // A view of the pool holding the root view, and the address's offset in it.
                    (RootType::Descriptor, Root::View(a))
                        if matches!(u.dword, ROOT_SRV_VIEW | ROOT_UAV_VIEW | ROOT_VIEW_OFFSET) =>
                    {
                        let heap = match &p.heap {
                            Some(h) => h.clone(),
                            None => match heap {
                                Some(h) => h.clone(),
                                None => self.host_heap()?,
                            },
                        };
                        p.heap = Some(heap.clone());
                        let (view, offset) = match last_view {
                            Some((h, at, found)) if std::ptr::eq(h, Rc::as_ptr(&heap)) && at == *a => found,
                            _ => {
                                let found = self.root_view_memo(&heap, *a);
                                last_view = Some((Rc::as_ptr(&heap), *a, found));
                                found
                            }
                        };
                        // The null view pair: the shader reads zeros there (`BAREMETAL_TRACE_SILENT`).
                        if u.dword != ROOT_VIEW_OFFSET && super::silent::on() {
                            super::silent::used("root-view", &b.name, u32::from(u.slot));
                            if view == addr::pair_index(heap.count as u32, 0) {
                                let class = super::silent::class(*a, self.has_own_buffer(*a));
                                super::silent::note("root-view", &b.name, u32::from(u.slot), *a, class);
                            }
                        }
                        match u.dword {
                            ROOT_SRV_VIEW => view,
                            ROOT_UAV_VIEW => view + 1,
                            _ => offset,
                        }
                    }
                    (kind, _) => {
                        return Err(format!(
                            "root parameter {} is not what the shader reads it as ({kind:?}, dword {})",
                            u.slot, u.dword
                        ));
                    }
                };
                args.set_dword(block, u.index as usize, value);
            }
            replay.compare(&b.user_data, &args.0[block..]);
        }
        for &(slot, _) in &b.views {
            // The translator's own table, not a title root parameter: the strides of the views
            // in the heap the shader indexes.
            if slot == baremetal_shader::emit::VIEW_STRIDES {
                let heap = match (&p.heap, heap) {
                    (Some(h), _) | (None, Some(h)) => h.clone(),
                    (None, None) => {
                        let h = self.host_heap()?;
                        p.heap = Some(h.clone());
                        h
                    }
                };
                let pages = self.view_strides(&heap)?;
                let pages = self.queue_side(&heap, 0, &pages)?;
                let gpu = self.backend.gpu_address(&pages.buf, pages.ptr());
                p.bufs.push(pages.buf.clone());
                args = args.address(gpu);
                continue;
            }
            let Root::View(a) = set(slot)? else {
                return Err(format!("root parameter {slot} is not a root view"));
            };
            let (buf, gpu) = self.root_buffer(*a)?;
            p.bufs.push(buf);
            args = args.address(gpu);
        }
        p.root = args;
        Ok(())
    }

    /// The pool buffer and GPU address of root view `a` ([`Self::resolve`] and `gpu_address`), kept
    /// with `BAREMETAL_ARGS_MEMO` for the next command that binds the same address.
    fn root_buffer(&self, a: u64) -> Result<(Rc<B::Buffer>, u64), String> {
        let gpu = |buf: &Rc<B::Buffer>, ptr| self.backend.gpu_address(buf, ptr);
        if !self.args_memo_on {
            let (buf, ptr) = self.resolve(a, 1)?;
            let at = gpu(&buf, ptr);
            return Ok((buf, at));
        }
        self.forget_released();
        let mut memo = self.args_memo.borrow_mut();
        memo.revalidate(self.memory.generation(), self.contract.borrow().pairs.epoch);
        if let Some(hit) = memo.bufs.get(&a) {
            return Ok(hit.clone());
        }
        crate::native::freed::check(a, 1, "resolve");
        // Only a pool mapping is kept: a host-memory buffer or a span can change without the pool table.
        let Some((pool, ptr)) = self.memory.resolve(a, 1) else {
            drop(memo);
            let (buf, ptr) = self.resolve(a, 1)?;
            let at = gpu(&buf, ptr);
            return Ok((buf, at));
        };
        let buf = self.pool_buffer(pool.id, pool.base, pool.len)?;
        let made = (buf.clone(), gpu(&buf, ptr));
        memo.bufs.insert(a, made.clone());
        Ok(made)
    }

    /// [`Self::root_view`], kept with `BAREMETAL_ARGS_MEMO` (the pair of a pool is stable until a slot is released or reused).
    fn root_view_memo(&self, heap: &NativeHeap<B>, a: u64) -> (u32, u32) {
        if !self.args_memo_on {
            return self.root_view(heap, a);
        }
        let key = (a, heap.count);
        {
            let mut memo = self.args_memo.borrow_mut();
            memo.revalidate(self.memory.generation(), self.contract.borrow().pairs.epoch);
            if let Some(&hit) = memo.views.get(&key) {
                return hit;
            }
        }
        let found = self.root_view(heap, a);
        // A new pair slot is taken without an epoch change, so the epoch it is kept under is read after.
        let mut memo = self.args_memo.borrow_mut();
        memo.revalidate(self.memory.generation(), self.contract.borrow().pairs.epoch);
        memo.views.insert(key, found);
        found
    }

    /// A heap entry's dword of the view-stride table ([`super::descriptors::stride_word`]).
    fn stride_word(&self, view: Option<&crate::descriptor::View>) -> u32 {
        view.map_or(0, |v| super::descriptors::stride_word(v, &self.resources.borrow()))
    }

    /// Writes entry `index`'s dwords of the view-stride table: its stride, and past the first
    /// `HEAP_VIEWS` its image metadata ([`super::descriptors::image_word`]).
    fn write_strides(&self, pages: &Pages<B>, index: usize, view: Option<&crate::descriptor::View>) {
        let image = view.map_or(0, |v| self.image_word(v));
        Self::write_stride_words(pages, index, self.stride_word(view), image);
    }

    fn image_word(&self, view: &crate::descriptor::View) -> u32 {
        super::descriptors::image_word(view, &self.resources.borrow(), |key| self.dropped_count(key))
    }

    /// [`Self::write_strides`] with the two dwords given.
    pub(super) fn write_stride_words(pages: &Pages<B>, index: usize, stride: u32, image: u32) {
        // Shaders read no view index past `HEAP_VIEWS`; the image words follow there.
        let views = baremetal_shader::emit::HEAP_VIEWS as usize;
        if index < views {
            pages.write_at(index, &[stride]);
            pages.write_at(views + index, &[image]);
        }
    }

    /// The view-stride table of `heap` (the translator's root SRV `t255`, which a shader that
    /// takes a buffer view from the resource heap itself looks up before it reads the entry).
    /// One dword for every index a shader can compute (`HEAP_VIEWS`): the buffer view's element
    /// size at the title's entries, 0 elsewhere (the shader then reads the null buffer view); then
    /// as many for the image view metadata (minimum LOD clamps and 3D UAV ranges).
    /// Made at first use from the heap as the title's memory has it now and kept current by
    /// [`Self::mirror`] (also for a bound table's record the title zeroed with stores,
    /// [`Self::remirror_tables`]). shortcut: an entry the title copied or zeroed as bytes outside
    /// a bound table keeps its old dword until it is mirrored.
    fn view_strides(&self, heap: &NativeHeap<B>) -> Result<Rc<Pages<B>>, String> {
        if let Some(made) = &*heap.strides.borrow() {
            return Ok(made.clone());
        }
        self.write_null_buffers(heap)?;
        // A stride, then image metadata, for every index a shader can compute.
        let pages = Rc::new(Pages::new(&self.backend, baremetal_shader::emit::HEAP_VIEWS as usize * 8)?);
        let step = Self::step(heap.kind);
        for index in 0..heap.count {
            let view = crate::descriptor::view(heap.start + index as u64 * step);
            if view.is_some() {
                self.write_strides(&pages, index, view.as_ref());
            }
        }
        *heap.strides.borrow_mut() = Some(pages.clone());
        Ok(pages)
    }

    /// Opens one submission's page-table scope ([`TableScope`]).
    pub(super) fn table_scope(&self) -> TableScope<'_> {
        let id = self.table_scopes.get() + 1;
        self.table_scopes.set(id);
        TableScope { current: &self.table_scope, outer: self.table_scope.replace(Some(id)) }
    }

    /// The page table of the pool-offset contract for `heap` and the pool table as it is now:
    /// rebuilt, into a buffer of its own, when a pool or a mapping changed since it was made.
    pub(super) fn memory_table(&self, heap: &NativeHeap<B>) -> Result<Rc<Pages<B>>, String> {
        if !addr::fits(heap.count) {
            return Err(format!(
                "a resource heap of {} entries has no room for title memory views",
                heap.count
            ));
        }
        // BAREMETAL_POOL_WINDOWS: a window that became live is in the table from its next build.
        // With every window in the table (`BAREMETAL_POOL_WINDOWS_ALL_LIVE`) liveness changes
        // nothing in it: only the pool table's own changes make a new one.
        // `BAREMETAL_POOL_WINDOWS_TEXTURES_OUT`: the windows left out are part of what a table shows.
        let stamp = |generation: u64| {
            let live = self.windows.borrow();
            if super::windows::all_live() {
                generation.wrapping_add(live.excluded_version << 32)
            } else {
                generation.wrapping_add((live.version + live.excluded_version) << 32)
            }
        };
        // One submission builds a heap's table at most once ([`Self::table_scope`]): the table its
        // first draw found current, or built, serves all of its draws, and mappings the title
        // changes meanwhile show from its next submission on. A table was already a snapshot of
        // the mappings as work was prepared, and work can rely only on mappings made before it was
        // submitted. A table a draw, while the title streams the world in (a mapping change a
        // draw), made a 4.5 MB buffer a draw, all kept by one frame's command buffers: 3,187 of
        // them (14 GB) in one frame of a window run, after which the GPU stalled.
        let scope = self.table_scope.get();
        if let Some((g, t)) = &*heap.table.borrow()
            && (scope.is_some_and(|s| heap.table_scope.get() == s) || *g == stamp(self.memory.generation()))
        {
            heap.table_scope.set(scope.unwrap_or(0));
            return Ok(t.clone());
        }
        #[cfg(target_os = "macos")]
        let _table = Timer::counted(Metric::MemoryTable, Metric::MemoryTables);
        let first = heap.count as u32;
        let unit = if super::windows::on() { super::windows::window() } else { addr::CHUNK };
        // BAREMETAL_TABLE_INCREMENTAL (on unless 0; `check` also builds whole and compares): only
        // the pages of the ranges changed since the last build are made again. Liveness of windows
        // is not in the change log, so only with every window in the table.
        let mode = table_incremental();
        let incremental = mode != Incremental::Off && (!super::windows::on() || super::windows::all_live());
        let previous = heap.table_words.borrow_mut().take();
        let mut c = self.contract.borrow_mut();
        let delta = previous.filter(|_| incremental).and_then(|(since, words)| {
            let (raw, ranges, maps) = self.memory.delta_since(since)?;
            Some((since, raw, words, ranges, maps))
        });
        let (raw, words, differs) = match delta {
            Some((since, raw, mut words, ranges, maps)) => {
                let ranges: Vec<(u64, u64)> = ranges.iter().map(|&(a, b)| (a as u64, b as u64)).collect();
                let maps: Vec<Mapping> = maps
                    .iter()
                    .map(|(at, len, pool, offset)| Mapping {
                        at: *at as u64,
                        len: *len as u64,
                        pool: pool.id,
                        base: pool.base,
                        pool_len: pool.len as u64,
                        offset: *offset as u64,
                    })
                    .collect();
                let live = self.windows.borrow();
                let differs = addr::update_traps_in(&mut words, &ranges, &maps, &mut c.pairs, first, unit,
                    &|pool, w| !live.is_excluded(pool, w), &|pool, w| live.is_excluded(pool, w));
                drop(live);
                if mode == Incremental::Check {
                    drop(c);
                    self.check_incremental_table(&words, first, unit, since, raw, &ranges);
                    c = self.contract.borrow_mut();
                }
                (raw, words, differs)
            }
            None => {
                let (raw, maps) = self.mapping_list();
                let words = if super::windows::on() {
                    let live = self.windows.borrow();
                    addr::build_traps_in(&maps, &mut c.pairs, first, unit,
                        &|pool, w| (super::windows::all_live() || live.is_live(pool, w)) && !live.is_excluded(pool, w),
                        &|pool, w| live.is_excluded(pool, w))
                } else {
                    addr::build(&maps, &mut c.pairs, first)
                };
                (raw, words, true)
            }
        };
        drop(c);
        let generation = stamp(raw);
        // Words as they were (a range unmapped and mapped again, a mapping no view reaches): the
        // current table is kept under the new generation instead of a new buffer (upstream #889).
        if !differs
            && let Some((g, current)) = &mut *heap.table.borrow_mut()
        {
            *g = generation;
            heap.table_scope.set(scope.unwrap_or(0));
            let current = current.clone();
            *heap.table_words.borrow_mut() = Some((raw, words));
            return Ok(current);
        }
        let table = match self.reuse_table(words.len() * 4) {
            Some(table) => table,
            None => Rc::new(Pages::new(&self.backend, words.len() * 4)?),
        };
        table.write(&words);
        // The table it replaces stays with the submissions that read it ([`Pages`]), then may be
        // reused ([`Self::reuse_table`]).
        let old = heap.table.borrow_mut().replace((generation, table.clone()));
        if let Some((_, old)) = old {
            self.retire_table(old);
        }
        *heap.table_words.borrow_mut() = Some((raw, words));
        heap.table_scope.set(scope.unwrap_or(0));
        Ok(table)
    }

    /// A page table no submission reads any more, of the size `Pages::new(bytes)` makes, for
    /// [`Self::memory_table`]: while the title streams, a new table of several MB was made about 3
    /// times a frame (making it ~1% of the host thread, PC18, 9 Dec). Only once the work made before
    /// it was retired has finished (a backend that cannot tell never reuses one) and nothing else
    /// holds it.
    fn reuse_table(&self, bytes: usize) -> Option<Rc<Pages<B>>> {
        let len = bytes.max(1).next_multiple_of(1 << 14);
        let mut retired = self.retired_tables.borrow_mut();
        let at = retired.iter().position(|(mark, table)| {
            table.len() == len && Rc::strong_count(table) == 1 && mark.is_some_and(|m| self.backend.work_done(m))
        })?;
        self.table_reuses.set(self.table_reuses.get() + 1);
        retired.remove(at).map(|(_, table)| table)
    }

    /// A staging buffer for `bytes` of side-table writes ([`Self::update_side_copies`]): a retired one
    /// of the same size class whose submission's work has finished and that nothing else holds, else
    /// a new one. A new one was made for every submission that wrote a side table (`host_buffer`, a
    /// kernel call: ~0.8% of the host thread, SA5, 9 Dec). Sizes go by powers of two (at least
    /// 16 KiB) so that stagings of varying sizes find one.
    pub(super) fn staging_for(&self, bytes: usize) -> Result<Rc<Pages<B>>, String> {
        let class = bytes.max(1).next_power_of_two().max(1 << 14);
        let mut retired = self.retired_staging.borrow_mut();
        let at = retired.iter().position(|(mark, staging)| {
            staging.len() == class && Rc::strong_count(staging) == 1 && mark.is_some_and(|m| self.backend.work_done(m))
        });
        let (reuses, made) = (self.staging_reuses.get(), self.staging_made.get());
        if (reuses + made + 1).is_multiple_of(4096) {
            let bytes: usize = retired.iter().map(|(_, s)| s.len()).sum();
            tracing::info!(reuses, made, retired = retired.len(), retired_mb = bytes >> 20, "side-table staging buffers");
        }
        if let Some((_, staging)) = at.and_then(|at| retired.remove(at)) {
            self.staging_reuses.set(reuses + 1);
            return Ok(staging);
        }
        drop(retired);
        self.staging_made.set(made + 1);
        Ok(Rc::new(Pages::new(&self.backend, class)?))
    }

    /// Keeps a staging buffer whose submission was just committed for [`Self::staging_for`]: the work
    /// mark now covers the work that reads it. Up to 256 of them and 64 MB: the GPU runs a frame or
    /// two behind, and a frame commits ~15 submissions with 1-3 stagings each (16 were let go before
    /// their work finished, so none came back: SA6, 9 Dec).
    pub(super) fn retire_staging(&self, staging: Rc<Pages<B>>) {
        let mut retired = self.retired_staging.borrow_mut();
        retired.push_back((self.backend.work_mark(), staging));
        let mut bytes: usize = retired.iter().map(|(_, s)| s.len()).sum();
        while retired.len() > 256 || bytes > 64 << 20 {
            let Some((_, gone)) = retired.pop_front() else { break };
            bytes -= gone.len();
        }
    }

    /// Keeps a replaced page table for [`Self::reuse_table`] (the last 6: ~27 MB at 4.5 MB a table).
    fn retire_table(&self, table: Rc<Pages<B>>) {
        let mut retired = self.retired_tables.borrow_mut();
        retired.push_back((self.backend.work_mark(), table));
        while retired.len() > 6 {
            retired.pop_front();
        }
    }

    /// `BAREMETAL_TABLE_INCREMENTAL=check`: every page an incremental table and a whole build of the
    /// pool table as it is now would show; a difference is logged (the first 20).
    fn check_incremental_table(&self, words: &[u32], first: u32, unit: u64, since: u64, raw: u64, ranges: &[(u64, u64)]) {
        let (_, maps) = self.mapping_list();
        let mut c = self.contract.borrow_mut();
        let whole = addr::build_in(&maps, &mut c.pairs, first, unit, &|_, _| true);
        drop(c);
        static CHECKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        static BAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let mut pages = std::collections::BTreeSet::new();
        for m in maps.iter() {
            let mut p = m.at & !(addr::PAGE - 1);
            while p < m.at + m.len && p >> 40 == 0 {
                pages.insert(p);
                p += addr::PAGE;
            }
        }
        // The title maps on other threads meanwhile: pages changed after the incremental table's
        // generation are the next build's, not a difference.
        let later = self.memory.changed_since(raw).unwrap_or_default();
        let raced = |p: u64| later.iter().any(|&(lo, hi)| (p as usize) < hi && p as usize + addr::PAGE as usize > lo);
        let mut bad = 0u64;
        for &p in &pages {
            let (a, b) = (addr::page_entry(words, first, p), addr::page_entry(&whole, first, p));
            if a != b && !raced(p) {
                bad += 1;
                if BAD.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 40 {
                    let in_ranges = ranges.iter().any(|&(lo, hi)| p < hi && p + addr::PAGE > lo);
                    let mapping = self.memory.debug_at(p as usize).map(|(at, len, pool, off, mapped_at, pool_len)| {
                        format!("at {at:#x} len {len:#x} pool {pool} offset {off:#x} mapped_at {mapped_at} pool_len {pool_len:#x}")
                    });
                    tracing::warn!(page = format!("{p:#x}"), incremental = ?a, whole = ?b, since, raw, in_ranges, mapping = ?mapping, "incremental page table differs");
                }
            }
        }
        let n = CHECKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!(checked = n, pages = pages.len(), bad, total_bad = BAD.load(std::sync::atomic::Ordering::Relaxed), "incremental page table checked");
        }
    }

    /// The memory of the null view (a page, shown with size 0), made at first use. Borrows the
    /// contract only for the call.
    pub(super) fn null_view(&self) -> Result<Rc<Pages<B>>, String> {
        let mut c = self.contract.borrow_mut();
        if c.null.is_none() {
            c.null = Some(Rc::new(Pages::new(&self.backend, 1)?));
        }
        Ok(c.null.clone().expect("made above"))
    }

    /// The buffer of a shader whose 64-bit image atomics take lock words (`emit`, "Atomic
    /// locks"): `VIEW_WRITES_BYTES`, zeroed, made at first use and shared by every such shader.
    /// The translation frees each lock before its shader ends, so the words are all 0 again
    /// between uses; two shaders running at once only wait for each other on a shared word.
    pub(super) fn lock_words(&self) -> Result<Rc<Pages<B>>, String> {
        let mut c = self.contract.borrow_mut();
        if c.locks.is_none() {
            let bytes = baremetal_shader::emit::VIEW_WRITES_BYTES as usize;
            c.locks = Some(Rc::new(Pages::new(&self.backend, bytes)?));
        }
        Ok(c.locks.clone().expect("made above"))
    }

    /// The buffer of [`Self::lock_words`] if a shader was given it, without making it: where
    /// shaders set their read marks (`textures::read_marks`).
    pub(super) fn lock_words_made(&self) -> Option<Rc<Pages<B>>> {
        self.contract.borrow().locks.clone()
    }

    /// The resource heaps the title made (the host's own contract heap apart).
    pub(super) fn resource_heap_list(&self) -> Vec<Rc<NativeHeap<B>>> {
        self.heaps.borrow().iter().filter(|h| h.kind == HeapKind::Resource).cloned().collect()
    }

    /// What a shader with lock words is given last ([`Binding::atomic_locks`]): their address.
    fn lock_word_args(&self, p: &mut Prep<B>) -> Result<(), String> {
        let locks = self.lock_words()?;
        let gpu = self.backend.gpu_address(&locks.buf, locks.ptr());
        p.bufs.push(locks.buf.clone());
        p.root = std::mem::take(&mut p.root).address(gpu);
        Ok(())
    }

    /// Writes the view pairs the table names into `heap`'s reserved entries (those it lacks).
    pub(super) fn write_pairs(&self, heap: &NativeHeap<B>) -> Result<(), String> {
        let null = self.null_view()?;
        let c = self.contract.borrow();
        let (epoch, have) = heap.pairs.get();
        let have = if epoch == c.pairs.epoch { have } else { 0 };
        let want = c.pairs.keys.len() + 1;
        for n in have..want {
            let index = addr::pair_index(heap.count as u32, n as u32) as usize;
            // Pair 0, and a pair whose pool was released: the null view.
            let (buffer, ptr, size) = match n.checked_sub(1).and_then(|k| c.pairs.keys[k]) {
                None => (null.buf.clone(), null.ptr().cast_const(), 0),
                Some(key) if key.is_trap() => {
                    let page = self.trap_page(key.pool)?;
                    (page.buf.clone(), page.ptr().cast_const(), addr::PAGE as u32)
                }
                Some(key) => {
                    let buffer = if key.unit == addr::CHUNK {
                        self.pool_buffer(key.pool, key.base, key.len as usize)?
                    } else {
                        // BAREMETAL_POOL_WINDOWS: the pair shows its window's buffer.
                        self.window_buffer(key.pool, key.base, key.len as usize, key.chunk)?
                    };
                    let (from, size) = Pairs::span(&key);
                    (buffer, (key.base + from as usize) as *const u8, size)
                }
            };
            // Both of the pair name the same bytes (the converter's descriptors are the same).
            for i in [index, index + 1] {
                self.backend.write_buffer(&heap.heap, i, &buffer, ptr, size);
            }
        }
        heap.pairs.set((c.pairs.epoch, want));
        Ok(())
    }

    /// The pair view and the offset in it of root view address `a` (see [`addr::root_view`]).
    fn root_view(&self, heap: &NativeHeap<B>, a: u64) -> (u32, u32) {
        #[cfg(test)]
        ROOT_VIEWS.with(|n| n.set(n.get() + 1));
        let mapping = self.memory.mapping_at(a);
        // BAREMETAL_POOL_WINDOWS: GPU work names the window `a` is in: it is live from now on.
        if super::windows::on() && let Some(m) = &mapping {
            let at = m.offset + (a - m.at);
            if self.windows.borrow_mut().mark_named(m.pool, m.pool_len, super::windows::of(at)) {
                self.table_words_stale();
            }
        }
        addr::mapped_root_view_in(mapping.as_ref(), &mut self.contract.borrow_mut().pairs, heap.count as u32, a, self.contract_unit())
    }

    /// The pool table in title-address order, and its generation: made again only
    /// when the pool table changed.
    fn mapping_list(&self) -> (u64, Rc<[Mapping]>) {
        if let Some((g, maps)) = &*self.maps.borrow()
            && *g == self.memory.generation()
        {
            return (*g, maps.clone());
        }
        let (generation, mappings) = self.memory.mappings();
        let maps: Rc<[Mapping]> = mappings
            .iter()
            .map(|(at, len, pool, offset)| Mapping {
                at: *at as u64,
                len: *len as u64,
                pool: pool.id,
                base: pool.base,
                pool_len: pool.len as u64,
                offset: *offset as u64,
            })
            .collect();
        *self.maps.borrow_mut() = Some((generation, maps.clone()));
        (generation, maps)
    }

    /// What a shader that finds title memory through the page table is given besides its user data:
    /// the table (the last root parameter) and, in the heap it reads, the view pairs.
    fn memory_args(
        &self,
        heap: Option<&Rc<NativeHeap<B>>>,
        p: &mut Prep<B>,
    ) -> Result<(), String> {
        let heap = match heap {
            Some(h) => h.clone(),
            None => self.host_heap()?,
        };
        let table = self.memory_table(&heap)?;
        self.write_pairs(&heap)?;
        let gpu = self.backend.gpu_address(&table.buf, table.ptr());
        p.bufs.push(table.buf.clone());
        p.root = std::mem::take(&mut p.root).address(gpu);
        p.heap = Some(heap);
        Ok(())
    }

    /// What a shader that reads views' title addresses or texture sizes from descriptors is given
    /// after the page table: the view addresses of the heap it reads.
    fn view_address_args(&self, heap: Option<&Rc<NativeHeap<B>>>, p: &mut Prep<B>) -> Result<(), String> {
        let heap = match (&p.heap, heap) {
            (Some(h), _) | (None, Some(h)) => h.clone(),
            (None, None) => self.host_heap()?,
        };
        let table = self.view_addresses(&heap)?;
        let table = self.queue_side(&heap, 1, &table)?;
        let gpu = self.backend.gpu_address(&table.buf, table.ptr());
        p.bufs.push(table.buf.clone());
        p.root = std::mem::take(&mut p.root).address(gpu);
        p.heap = Some(heap);
        Ok(())
    }

    /// The eight dwords of a heap entry in the view addresses (32 bytes, as a heap record): a
    /// view's title address in dword 0, then a texture view's size and array fields
    /// ([`crate::descriptor::texture_words`], with its texture bit in dword 1 bit 0) or a buffer
    /// view's address high (dword 1 bits 0-15), stride (bits 16-29), record count (dword 2) and a
    /// nominal format and type word (dword 3) ([`super::descriptors::buffer_words`]); zeros for a
    /// null view (address 0) and anything else.
    fn address_words(&self, view: Option<&crate::descriptor::View>) -> [u32; 8] {
        use crate::descriptor::View;
        let Some(view) = view else { return [0; 8] };
        let resources = self.resources.borrow();
        // Native keys can be opaque (including placed hashes), and records can outlive
        // registrations. texture_words dereferences object views: only pass real Resources.
        let texture = match view {
            View::Shader(r, _) | View::Unordered(r, _, _) => {
                !matches!(resources.get(r), Some(Res::Buffer(..)))
                    && crate::resource::is_resource(*r as crate::object::This)
            }
            _ => true, // Placed views carry their own description, not an object pointer.
        };
        if texture && let Some(words) = crate::descriptor::texture_words(view) {
            return words;
        }
        // A buffer's dword 3 keeps its type field (bits 28-31) below 8, an image's 8 and up: the
        // translator tells the two apart there. A null view reads all 0 (#545).
        match super::descriptors::buffer_words(view, &resources) {
            Some(w) if w[0] != 0 || w[1] & 0xFFFF != 0 => {
                // A writable view keeps its own view (shaders write through it): marked as well.
                let writable = cbv_from_memory() && matches!(view, View::Unordered(..) | View::Placed(true, ..));
                [w[0], w[1], w[2], w[3], self.own_view_mark(&w) | u32::from(writable), 0, 0, 0]
            }
            _ => [0; 8],
        }
    }

    /// Word 4 of a buffer view's entry in the view addresses, which no program reads (the
    /// translator refuses reads past a buffer's four descriptor dwords): with
    /// `BAREMETAL_CBV_FROM_MEMORY`, bit 0 where one pool mapping does not hold the bytes its
    /// descriptor `w` reaches (record count, times the stride where there is one), so a constant
    /// buffer the translator reads through title memory (`emit` `Options::cbv_from_memory`) is read
    /// through the slot's own view instead: the title memory view of one page reads a buffer only
    /// where one mapping holds all of it. 0 otherwise, and without the switch. The quick path and
    /// [`Self::address_words`] also set it for writable views (item 2 phase 3a), which keep their
    /// own views; the quick path skips the view of a buffer it leaves at 0.
    fn own_view_mark(&self, w: &[u32; 4]) -> u32 {
        if !cbv_from_memory() {
            return 0;
        }
        let addr = u64::from(w[0]) | u64::from(w[1] & 0xFFFF) << 32;
        let stride = (w[1] >> 16) & 0x3FFF;
        let range = if stride == 0 { u64::from(w[2]) } else { u64::from(w[2]) * u64::from(stride) };
        let end = addr.saturating_add(range);
        // The last windows found, while the pool table is the one they were found in: a frame's
        // fresh views come from a few rings, each inside one mapping, so most marks need no lock
        // and no search (`linear_window` takes the pool table's lock; SA11: 1.8% of the host thread
        // with one window kept). The generation is read first, as `mirror_at` reads it: a change
        // during the lookup leaves the window under an old one.
        let generation = self.memory.generation();
        let mut windows = self.last_windows.get();
        if windows.generation != generation {
            windows = Windows { generation, ..Windows::default() };
        }
        if let Some(&(_, hi)) = windows.spans.iter().find(|&&(lo, hi)| lo <= addr && addr < hi) {
            return u32::from(end > hi);
        }
        match self.memory.linear_window(addr) {
            Some((start, stop, _)) => {
                let at = windows.next % windows.spans.len();
                windows.spans[at] = (start as u64, stop as u64);
                windows.next = at + 1;
                self.last_windows.set(windows);
                u32::from(end > stop as u64)
            }
            None => 1,
        }
    }

    /// The view addresses of `heap` (the translator's root SRV `t1` of the memory space,
    /// `baremetal_shader::emit`, "View addresses"): per title entry, the eight dwords of the console
    /// descriptor as far as the host knows them ([`Self::address_words`]), so a shader that walks
    /// a BVH from its SRV's address, or sizes a texture from its descriptor, reads them. 32 bytes
    /// an entry. Made at first use from the heap as the title's memory has it now and kept
    /// current by [`Self::mirror`]. shortcut: an entry the title copied as bytes outside a bound
    /// table keeps its old words until it is mirrored.
    fn view_addresses(&self, heap: &NativeHeap<B>) -> Result<Rc<Pages<B>>, String> {
        if let Some(made) = &*heap.addresses.borrow() {
            return Ok(made.clone());
        }
        let pages = Rc::new(Pages::new(&self.backend, heap.count.max(1) * 32)?);
        let step = Self::step(heap.kind);
        for index in 0..heap.count {
            let view = crate::descriptor::view(heap.start + index as u64 * step);
            if view.is_some() {
                pages.write_at(8 * index, &self.address_words(view.as_ref()));
            }
        }
        *heap.addresses.borrow_mut() = Some(pages.clone());
        // Item 2 phase 3a: the backend orders compute work on what buffer views cover by their
        // title ranges too (a read-only buffer read through title memory has no entry).
        if cbv_from_memory() {
            self.backend.set_view_addresses(&heap.heap, pages.ptr().cast(), heap.count);
        }
        Ok(pages)
    }

    /// `HEAP_COPIES`: the copy of `heap`'s side table `which` (0 the view strides, 1 the view addresses,
    /// `master`) the work of the queue being prepared reads: made from `master` as it is at its first use,
    /// then brought up to date at each submission of the queue ([`Self::update_side_copies`]).
    fn queue_side(&self, heap: &Rc<NativeHeap<B>>, which: usize, master: &Rc<Pages<B>>) -> Result<Rc<Pages<B>>, String> {
        #[cfg(target_os = "macos")]
        if baremetal_metal::gfx::heap_copies_on() {
            let queue = self.side_queue.get();
            let mut copies = heap.side_copies.borrow_mut();
            // A copy of a table the heap no longer has goes (the table was made again).
            copies.retain(|c| !(c.queue == queue && c.which == which && !Rc::ptr_eq(&c.master, master)));
            let found = copies.iter().find(|c| c.queue == queue && c.which == which).map(|c| c.pages.clone());
            let pages = match found {
                Some(pages) => pages,
                None => {
                    master.count_writes();
                    let (pages, live) = self.side_copy(heap, which, master)?;
                    copies.push(super::addr::SideCopy { queue, which, master: master.clone(), pages: pages.clone(), synced: master.writes(), live });
                    pages
                }
            };
            drop(copies);
            let mut used = self.sides_used.borrow_mut();
            if !used.iter().any(|(h, w)| Rc::ptr_eq(h, heap) && *w == which) {
                used.push((heap.clone(), which));
            }
            return Ok(pages);
        }
        let _ = (heap, which);
        Ok(master.clone())
    }

    /// `HEAP_COPIES`: a new queue copy of `heap`'s side table `which`, and the byte ranges of it that
    /// are the table's own pages (`HEAP_LIVE_RANGE`: those of the title's per-frame ring, read as
    /// they are when the work runs, as the entries are; see `baremetal_metal::live_pages`).
    #[cfg(target_os = "macos")]
    #[allow(clippy::type_complexity)]
    fn side_copy(&self, heap: &NativeHeap<B>, which: usize, master: &Pages<B>) -> Result<(Rc<Pages<B>>, Vec<(usize, usize)>), String> {
        if let Some((first, end)) = baremetal_metal::gfx::heap_live_range()
            && heap.kind == HeapKind::Resource
            && first < heap.count
        {
            let share = side_live_ranges(which, first, end.min(heap.count));
            // SAFETY: the table is `master.len()` bytes of host memory, mapped while `master` lives.
            if let Some((buf, ptr, live)) = unsafe { self.backend.shared_copy(master.ptr(), master.len(), &share) } {
                return Ok((Rc::new(Pages::from_wrapped(buf, ptr, master.len())), live));
            }
        }
        let pages = Rc::new(Pages::new(&self.backend, master.len())?);
        // SAFETY: both are at least `master.len()` bytes of host memory; no work reads the new copy yet.
        unsafe { std::ptr::copy_nonoverlapping(master.ptr(), pages.ptr(), master.len()) };
        Ok((pages, Vec::new()))
    }

    /// `HEAP_COPIES`: the side-table copies the submission's work reads take the writes made since the
    /// queue's last submission: staged now (kept in `keep`) and copied on the GPU by the blits this
    /// returns, which run first in the submission, after the queue's earlier work.
    #[allow(clippy::type_complexity)]
    fn update_side_copies(&self, keep: &mut Vec<(Rc<Pages<B>>, Rc<Pages<B>>, Vec<(usize, usize, usize)>)>) -> Result<(), String> {
        let queue = self.side_queue.get();
        // LOCAL DIAG (BAREMETAL_DIAG_LIVE_RANGE=a-b): the side tables of entries a..b are copied from the masters by
        // the GPU when the submission runs (after the staged pages), as the entries are (gfx.rs update_queue_heaps).
        #[cfg(target_os = "macos")]
        let live = baremetal_metal::gfx::diag_live_range();
        #[cfg(not(target_os = "macos"))]
        let live: Option<(usize, usize)> = None;
        let mut live_ops: Vec<(Rc<Pages<B>>, Rc<Pages<B>>, Vec<(usize, usize, usize)>)> = Vec::new();
        for (heap, which) in std::mem::take(&mut *self.sides_used.borrow_mut()) {
            let master = if which == 0 { heap.strides.borrow().clone() } else { heap.addresses.borrow().clone() };
            let Some(master) = master else { continue };
            let mut copies = heap.side_copies.borrow_mut();
            let Some(copy) = copies.iter_mut().find(|c| c.queue == queue && c.which == which && Rc::ptr_eq(&c.master, &master)) else {
                continue;
            };
            if let Some((a, b)) = live {
                let views = baremetal_shader::emit::HEAP_VIEWS as usize;
                let len = master.len().min(copy.pages.len());
                let mut ranges = Vec::new();
                let mut push = |from: usize, n: usize| {
                    let (lo, hi) = (from.min(len), (from + n).min(len));
                    if lo < hi {
                        ranges.push((lo, lo, hi - lo));
                    }
                };
                let b = b.min(heap.count);
                if a < b {
                    if which == 0 {
                        push(4 * a, 4 * (b - a));
                        push(4 * (views + a), 4 * (b - a));
                    } else {
                        push(32 * a, 32 * (b - a));
                    }
                }
                if !ranges.is_empty() {
                    live_ops.push((master.clone(), copy.pages.clone(), ranges));
                }
            }
            let now = master.writes();
            if copy.synced == now {
                continue;
            }
            // `HEAP_LIVE_RANGE`: the pages shared are the table itself.
            let (runs, _) = baremetal_backend::shared_pages::clip_runs(master.written_since(copy.synced), &copy.live);
            let total: usize = runs.iter().map(|r| r.1).sum();
            copy.synced = now;
            if total == 0 {
                continue;
            }
            let staging = self.staging_for(total)?;
            self.staged_now.borrow_mut().push(staging.clone());
            let mut ranges = Vec::with_capacity(runs.len());
            let mut at = 0;
            for (off, len) in runs {
                // SAFETY: inside both buffers; host memory written only on this thread.
                unsafe { std::ptr::copy_nonoverlapping(master.ptr().add(off), staging.ptr().add(at), len) };
                ranges.push((at, off, len));
                at += len;
            }
            keep.push((staging, copy.pages.clone(), ranges));
        }
        keep.extend(live_ops); // LOCAL DIAG: after the staged pages
        Ok(())
    }

    /// A resource heap of the host's own, for work that needs the view pairs and has no heap.
    fn host_heap(&self) -> Result<Rc<NativeHeap<B>>, String> {
        if let Some(h) = &self.contract.borrow().heap {
            return Ok(h.clone());
        }
        let heap = Rc::new(NativeHeap {
            heap: self.backend.create_heap(HeapKind::Resource, Self::resource_entries(0))?,
            kind: HeapKind::Resource,
            start: 0,
            count: 0,
            pairs: Default::default(),
            table: Default::default(),
            table_scope: Default::default(),
            table_words: Default::default(),
            strides: Default::default(),
            addresses: Default::default(),
            side_copies: Default::default(),
            mirrored: RefCell::new(super::entries::Entries::new(0, self.dense_entries)),
            pending_mirror: RefCell::new(super::entries::Entries::new(0, self.dense_entries)),
            title_views: RefCell::new(super::list::TitleViews::new(0, self.dense_entries)),
            images: RefCell::new(super::list::Shown::new(0, self.dense_entries)),
            own_buffers: RefCell::new(super::list::OwnShown::new(0, self.dense_entries)),
            spanned: RefCell::new(super::entries::Entries::new(0, self.dense_entries)),
            unmapped: Default::default(),
            twin_uavs: RefCell::new(super::entries::Entries::new(0, self.dense_entries)),
            twin_srvs: RefCell::new(super::entries::Entries::new(0, self.dense_entries)),
            depth_srvs: RefCell::new(super::entries::Entries::new(0, self.dense_entries)),
            side_views: super::list::SideViews::new(0),
            used: Default::default(),
            typed_pending: Default::default(),
            records: Cell::new(super::list::Records::Title(None)),
            unread: Default::default(),
        });
        self.contract.borrow_mut().heap = Some(heap.clone());
        Ok(heap)
    }

    fn root_args(&self, root: &[Option<Root<B>>], p: &mut Prep<B>) -> Result<(), String> {
        for (i, r) in root.iter().enumerate() {
            let args = std::mem::take(&mut p.root);
            p.root = match r
                .as_ref()
                .ok_or_else(|| format!("root parameter {i} {NEVER_SET}"))?
            {
                Root::Constants(w) => args.constants(w),
                Root::View(a) => {
                    if DIAG_TW_SAMPLE.with(std::cell::Cell::get) {
                        diag_tw_note(*a, 4096, "root view", "root"); // LOCAL DIAG
                    }
                    let (buf, ptr) = self.resolve(*a, 1)?;
                    let gpu = self.backend.gpu_address(&buf, ptr);
                    p.bufs.push(buf);
                    args.address(gpu)
                }
                Root::Table(h, at) => args.address(self.backend.heap_address(&h.heap, *at)),
            };
        }
        Ok(())
    }

    /// `BAREMETAL_TRACE_TARGETS=1`: the root parameters of the first draws that have vertex buffers,
    /// and the title memory they name (descriptor words, then the first 64 bytes at the address a
    /// constant buffer descriptor holds).
    fn trace_draw(&self, root: &[Option<Root<B>>], binding: Option<&Binding>, dispatch: bool) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
        if !env_set!("BAREMETAL_TRACE_TARGETS") || N[usize::from(dispatch)].fetch_add(1, Ordering::Relaxed) >= 6 {
            return;
        }
        self.trace_args(root, binding);
    }

    /// `BAREMETAL_TRACE_ROOT_SPAN[=<bytes>]`: each root SRV or UAV a translated shader binds whose
    /// title range stays linear in its pool for less than `<bytes>` (default 1 MiB) from its address:
    /// what the shader reaches past that is not what the title has there when it reads the root
    /// view through a pair view (`through = "pair"`), linear in the pool. Once per pipeline, root
    /// parameter and mapping; at most 2000 lines of each kind.
    /// Programs reading title memory (`through = "table"`) look each access up in the page table.
    fn trace_root_span(&self, root: &[Option<Root<B>>], binding: Option<&Binding>, groups: &[usize; 3]) {
        use baremetal_shader::emit::{ROOT_SRV_VIEW, ROOT_UAV_VIEW};
        static LIMIT: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let Some(limit) = *LIMIT.get_or_init(|| {
            let v = std::env::var("BAREMETAL_TRACE_ROOT_SPAN").ok()?;
            Some(v.parse().ok().filter(|&n| n > 1).unwrap_or(1 << 20))
        }) else {
            return;
        };
        type Seen = [std::collections::HashSet<(Rc<str>, u8, u64)>; 2];
        thread_local! {
            static SORTED: RefCell<(u64, Vec<usize>)> = RefCell::default();
            static SEEN: RefCell<Seen> = RefCell::default();
        }
        let (generation, maps) = self.mapping_list();
        for b in binding.into_iter().chain(binding.and_then(|b| b.ps.as_deref())) {
            for u in &b.user_data {
                let (through, k) = match u.dword {
                    ROOT_SRV_VIEW | ROOT_UAV_VIEW => ("pair", 0),
                    0 if b.memory && u.root == baremetal_shader::RootType::Descriptor => ("table", 1),
                    _ => continue,
                };
                let Some(Some(Root::View(a))) = root.get(usize::from(u.slot)) else { continue };
                let run = SORTED.with_borrow_mut(|(g, sorted)| {
                    if *g != generation || sorted.len() != maps.len() {
                        *sorted = (0..maps.len()).collect();
                        sorted.sort_by_key(|&i| maps[i].at);
                        *g = generation;
                    }
                    addr::linear_run(&maps, sorted, *a, limit)
                });
                let Some((run, m, next)) = run.filter(|r| r.0 < limit) else { continue };
                if !SEEN.with_borrow_mut(|s| s[k].len() < 2000 && s[k].insert((b.name.clone(), u.slot, m.at))) {
                    continue;
                }
                // Whose bytes the pool offsets past the run are: what a pair view reaches there.
                let pool_end = m.offset + (a + run - m.at);
                let linear = maps.iter().find(|n| n.pool == m.pool && pool_end >= n.offset && pool_end - n.offset < n.len);
                tracing::info!(
                    pipeline = &*b.name,
                    slot = u.slot,
                    uav = u.dword == ROOT_UAV_VIEW,
                    through,
                    ?groups,
                    address = format!("{a:#x}"),
                    run = format!("{run:#x}"),
                    mapping = format!("{:#x}+{:#x} pool {} at {:#x}", m.at, m.len, m.pool, m.offset),
                    title_next = ?next.map(|n| format!("pool {} at {:#x}", n.pool, n.offset)),
                    pool_next_is = ?linear.map(|n| format!("{:#x}", n.at + (pool_end - n.offset))),
                    "a root view's range leaves its pool's linear run"
                );
            }
        }
    }

    /// The root parameters and binding [`Self::trace_draw`] logs, for any one draw.
    pub(super) fn trace_args(&self, root: &[Option<Root<B>>], binding: Option<&Binding>) {
        let read = |at: u64, n: usize| {
            let mut b = vec![0u8; n];
            let ok = super::safe_read(at as *const u8, &mut b);
            let words: Vec<String> = b.chunks(4).map(|w| format!("{:08x}", u32::from_le_bytes(w.try_into().unwrap()))).collect();
            format!("{}{}", if ok { "" } else { "UNREADABLE " }, words.join(" "))
        };
        for (i, r) in root.iter().enumerate() {
            match r {
                Some(Root::Constants(w)) => tracing::info!(slot = i, ?w, "draw root constants"),
                Some(Root::View(a)) => tracing::info!(slot = i, addr = format!("{a:#x}"), mem = read(*a, 64), "draw root view"),
                Some(Root::Table(h, at)) => {
                    let base = h.start + *at as u64 * Self::step(h.kind);
                    let d = read(base, 32 * 4);
                    tracing::info!(slot = i, heap_start = format!("{:#x}", h.start), index = at, kind = ?h.kind, descriptors = d, "draw root table");
                    for k in 0..4u64 {
                        let handle = base + k * Self::step(h.kind);
                        match crate::descriptor::view(handle) {
                            Some(crate::descriptor::View::Constant(a, n)) => tracing::info!(entry = k, addr = format!("{a:#x}"), size = n, mem = read(a, 64), "table constant buffer"),
                            Some(crate::descriptor::View::Shader(r, d)) => {
                                #[cfg(target_os = "macos")]
                                let info = crate::resource::texture_info(r as crate::object::This);
                                #[cfg(not(target_os = "macos"))]
                                let info: Option<super::textures::TextureInfo> = None;
                                let (nz, total) = info.as_ref().map_or((0, 0), |i| {
                                    let m = super::textures::read_memory(i.memory, i.size.min(1 << 22));
                                    (m.iter().filter(|&&b| b != 0).count(), m.len())
                                });
                                tracing::info!(entry = k, resource = format!("{r:#x}"), desc = ?d, texture = ?info.as_ref().map(|i| (i.format, i.width, i.height, i.memory as usize, i.size)), nonzero_bytes = nz, of = total, "table texture");
                            }
                            Some(crate::descriptor::View::Unordered(r, counter, d)) => {
                                let info = texture_info_of(r);
                                let buffer = self.resources.borrow().get(&r).map(|b| match b {
                                    Res::Buffer(a, n) => (*a, *n),
                                    _ => (0, 0),
                                });
                                tracing::info!(entry = k, resource = format!("{r:#x}"), counter, desc = ?d, texture = ?info.as_ref().map(|i| (i.format, i.width, i.height, i.memory as usize, i.size)), buffer = ?buffer, "table unordered view");
                            }
                            Some(crate::descriptor::View::Placed(_, res, d)) => {
                                let at = u64::from(d[10]) | u64::from(d[11]) << 32;
                                let mem = if res[0] == 1 { read(at, 128) } else { String::new() };
                                tracing::info!(entry = k, ?res, ?d, mem, "table placed view")
                            }
                            Some(v) => tracing::info!(entry = k, ?v, "table view"),
                            None => {}
                        }
                    }
                }
                None => {}
            }
        }
        if let Some(b) = binding {
            tracing::info!(dwords = b.dwords, user_data = ?b.user_data, views = ?b.views, ps = ?b.ps.as_ref().map(|p| p.user_data.clone()), "draw binding");
        }
    }

    /// The textures the first 32 entries from each of `root`'s tables name as unordered-access
    /// views (for traces of work whose program is not known: a table may be shorter).
    #[cfg(target_os = "macos")]
    pub(super) fn table_uav_textures(&self, root: &[Option<Root<B>>]) -> Vec<usize> {
        let handles = root.iter().flatten().filter_map(|r| match r {
            Root::Table(h, at) if h.kind == HeapKind::Resource => Some((h.start, *at as u64)),
            _ => None,
        });
        let mut out: Vec<usize> = handles
            .flat_map(|(start, at)| (0..32).map(move |k| start + (at + k) * Self::step(HeapKind::Resource)))
            .filter_map(|handle| match crate::descriptor::view(handle) {
                Some(crate::descriptor::View::Unordered(r, _, _)) if texture_info_of(r).is_some() => Some(r),
                _ => None,
            })
            .collect();
        out.dedup();
        out
    }

    /// What `root` names, for `BAREMETAL_TRACE_FLOW`: its root views (`r<slot> <address>`) and, for
    /// each resource table, the entries the shader takes (`entries`: `(slot, count)` from its
    /// translation; 8 where that is not known): `<kind><slot>.<entry>` with kind `u` (unordered
    /// access), `s` (shader resource) or `c` (constants), then a buffer's title address and size
    /// or a texture's object, format and size.
    #[cfg(target_os = "macos")]
    pub(super) fn root_views(&self, root: &[Option<Root<B>>], entries: Option<&[(u8, usize)]>) -> Vec<String> {
        let resources = self.resources.borrow();
        let mut out = Vec::new();
        for (slot, r) in root.iter().enumerate() {
            match r {
                Some(Root::View(a)) => out.push(format!("r{slot} {a:#x}")),
                Some(Root::Constants(c)) => out.push(format!("k{slot} {:08x?}", &c[..c.len().min(16)])),
                Some(Root::Table(h, at)) if h.kind == HeapKind::Resource => {
                    let count = match entries {
                        Some(e) => e.iter().filter(|e| usize::from(e.0) == slot).map(|e| e.1).max().unwrap_or(0),
                        None => 8,
                    };
                    for k in 0..count {
                        if at + k >= h.count {
                            break;
                        }
                        let handle = h.start + (*at + k) as u64 * Self::step(HeapKind::Resource);
                        let Some(view) = crate::descriptor::view(handle) else { continue };
                        let kind = match &view {
                            crate::descriptor::View::Constant(..) => 'c',
                            crate::descriptor::View::Unordered(..) | crate::descriptor::View::Placed(true, ..) => 'u',
                            _ => 's',
                        };
                        match decode(&view, &resources) {
                            Some(Decoded::Buffer { addr, size, .. }) => out.push(format!("{kind}{slot}.{k} {addr:#x}+{size:#x}")),
                            Some(Decoded::Image { resource, mips, .. }) => {
                                let mip = mips.map_or(0, |m| m.0);
                                match &view {
                                    // A texture the title placed itself: its key is no object.
                                    crate::descriptor::View::Placed(_, res, d) => {
                                        let base = u64::from(d[10]) | u64::from(d[11]) << 32;
                                        let key = super::textures::placed_key(base, res);
                                        out.push(format!("{kind}{slot}.{k} placed tex {key:#x} at {base:#x} fmt {} {}x{} mip {mip}", d[0], res[4], res[6]));
                                    }
                                    _ => {
                                        let i = crate::resource::is_resource(resource as crate::object::This)
                                            .then(|| texture_info_of(resource))
                                            .flatten();
                                        let (f, w, h2, a) = i.map_or((0, 0, 0, 0), |i| (i.format, i.width, i.height, i.memory as usize));
                                        out.push(format!("{kind}{slot}.{k} tex {resource:#x} at {a:#x} fmt {f} {w}x{h2} mip {mip}"));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Pass trace: the textures `root`'s tables name: shader-resource ones, unordered-access ones, and
    /// how many of the entries hold no view at all. `limits`: entries per table slot (else 24).
    /// `binding`: the shader's, for which entries a submission mirrors ([`Self::table_span`]).
    #[cfg(target_os = "macos")]
    /// The views of each resource table at `root`: as many entries as `limits` gives its slot (24 when
    /// `limits` is empty). Past entry `reads_past`, only views the shader can write are listed.
    pub(super) fn pass_views(&self, root: &[Option<Root<B>>], limits: &[(u8, usize)], binding: Option<&Binding>, reads_past: usize) -> (Vec<String>, Vec<String>, usize, Vec<usize>) {
        use crate::descriptor::View;
        let (mut reads, mut writes, mut none, mut keys) = (Vec::new(), Vec::new(), 0usize, Vec::new());
        let d = |r: usize, i: Option<super::textures::TextureInfo>| match i {
            Some(i) => format!("{r:#x}:f{}:{}x{}@{:#x}", i.format, i.width, i.height, i.memory as usize),
            None => format!("{r:#x}:buf"),
        };
        // A shader-resource view's minimum LOD clamp (in the resource's mips), and its component
        // mapping when not the default.
        let clamp = |v: &[u32; 10]| {
            let map = if v[2] == 0x1688 { String::new() } else { format!(":map{:#x}", v[2]) };
            match super::descriptors::min_lod(v, 0) {
                0.0 => map,
                c => format!(":clamp{c}{map}"),
            }
        };
        for (slot, r) in root.iter().enumerate() {
            let Some(Root::Table(h, at)) = r else { continue };
            if h.kind != HeapKind::Resource {
                continue;
            }
            let n = listed_entries(limits, slot);
            // Not past the heap's end; entries the shader names beyond it are counted.
            let past = n.saturating_sub(h.count.saturating_sub(*at));
            if past > 0 {
                reads.push(format!("{slot}.past-heap={past}@{at}/{}", h.count));
            }
            for k in 0..n.min(h.count.saturating_sub(*at)) as u64 {
                let handle = h.start + (*at as u64 + k) * Self::step(HeapKind::Resource);
                let (r0, w0, k0) = (reads.len(), writes.len(), keys.len());
                match crate::descriptor::view(handle) {
                    Some(View::Shader(r, desc)) => match texture_info_of(r) {
                        Some(i) => { keys.push(r); reads.push(format!("{slot}.{k}={}{}", d(r, Some(i)), desc.as_ref().map(clamp).unwrap_or_default())); }
                        // Named too, so a table entry the host cannot draw from shows in the trace.
                        None => {
                            let buffer = matches!(self.resources.borrow().get(&r), Some(Res::Buffer(..)));
                            reads.push(format!("{slot}.{k}={}", untextured_srv(r, buffer, desc)));
                        }
                    },
                    Some(View::Unordered(r, _, _)) => {
                        if texture_info_of(r).is_some() { keys.push(r); }
                        writes.push(format!("{slot}.{k}={}", d(r, texture_info_of(r))));
                    }
                    Some(View::Placed(u, res, v)) if res[0] > 1 => {
                        let address = u64::from(v[10]) | u64::from(v[11]) << 32;
                        let info = placed_info_of(address, &res);
                        // Named for `PASSTEX` (per-mip contents of formats it does not decode).
                        if info.is_some() && !u {
                            keys.push(super::textures::placed_key(address, &res));
                        }
                        let s = format!("{slot}.{k}=placed:{}{}", d(address as usize, info), if u { String::new() } else { clamp(v[..10].try_into().unwrap()) });
                        if u { writes.push(s) } else { reads.push(s) }
                    }
                    // A constant buffer view: its address, size and first dwords now (up to 512 bytes).
                    Some(View::Constant(a, size)) => {
                        let mut w = vec![0u8; (size as usize).clamp(4, 512) & !3];
                        let ok = a != 0 && super::safe_read(a as *const u8, &mut w);
                        let words: Vec<String> = w.chunks(4).map(|c| format!("{:08x}", u32::from_le_bytes(c.try_into().unwrap()))).collect();
                        reads.push(format!("{slot}.{k}=cbv:{a:#x}+{size}:{}", if ok { words.join(",") } else { "unreadable".into() }));
                    }
                    Some(v @ View::Placed(u, res, _)) => {
                        // Dimension 1 is a buffer, which the host reads as memory: its range and first dwords (up to 512 bytes).
                        let s = match res[0] {
                            1 => match super::descriptors::decode(&v, &self.resources.borrow()) {
                                Some(super::descriptors::Decoded::Buffer { addr, size }) => {
                                    let mut w = vec![0u8; (size as usize).clamp(4, 512) & !3];
                                    let ok = addr != 0 && super::safe_read(addr as *const u8, &mut w);
                                    let words: Vec<String> = w.chunks(4).map(|c| format!("{:08x}", u32::from_le_bytes(c.try_into().unwrap()))).collect();
                                    format!("{slot}.{k}=placed:buf:{addr:#x}+{size}:desc{:?}:{}", if let View::Placed(_, _, d) = &v { &d[..10] } else { &[][..] }, if ok { words.join(",") } else { "unreadable".into() })
                                }
                                _ => format!("{slot}.{k}=placed:buf"),
                            },
                            n => format!("{slot}.{k}=placed-dim{n}"),
                        };
                        if u { writes.push(s) } else { reads.push(s) }
                    }
                    Some(_) => {}
                    None => none += 1,
                }
                if !listed_read(k, reads_past) && reads.len() > r0 {
                    reads.truncate(r0);
                    keys.truncate(k0);
                    continue;
                }
                // Whether the host's mirror of the entry (what the GPU reads) was made from the
                // record title memory holds now (#43: the title copies records with plain stores).
                // A null view reads zeros whatever the mirror holds, so it gets no note; nor does an
                // entry past those a submission mirrors (the shader does not reach it).
                if !mirror_noted(k, slot, binding, Self::TABLE_CHECK) {
                    continue;
                }
                let entry = match reads.get_mut(r0..).and_then(|e| e.first_mut()) {
                    Some(e) => Some(e),
                    None => writes.get_mut(w0..).and_then(|e| e.first_mut()),
                };
                if let Some(e) = entry.filter(|e| !e.contains("=null"))
                    && let Some(m) = mirror_note(self.mirrored_record(handle), Some(record_read(handle)).filter(|r| r.1).map(|r| r.0))
                {
                    e.push_str(m)
                }
            }
        }
        (reads, writes, none, keys)
    }

    /// Pass trace: the table entries of a noted draw or dispatch as they are when it is submitted,
    /// against its `PASS` line (made when it was recorded). A `PASSSUB` line lists the entries that
    /// read differently now: the title rewrote them between recording and submitting.
    #[cfg(target_os = "macos")]
    fn pass_at_submit(&self, exec: u64, notes: &[(usize, String)], li: usize, ci: usize, c: &Cmd<B>) {
        // Only work that ran: a dropped draw's note reads its tables to other limits.
        let Some((_, note)) = notes.iter().find(|(at, n)| *at == ci && n.contains("out=\"ran")) else { return };
        let (root, limits, binding) = match c {
            Cmd::Draw { root, binding, .. } => {
                let mut limits: Vec<(u8, usize)> = Vec::new();
                // As the `PASS` note read them (`glue::pass_note`).
                if let Some(b) = binding {
                    limits.extend(b.table_entries.iter().copied());
                    if let Some(ps) = &b.ps {
                        limits.extend(ps.table_entries.iter().copied());
                    }
                    if limits.is_empty() {
                        limits.push((255, 0));
                    }
                }
                (root, limits, binding.as_deref())
            }
            Cmd::Dispatch { root, pso, .. } => (root, Vec::new(), pso.binding.as_ref()),
            _ => return,
        };
        let (reads, writes, _, _) = self.pass_views(root, &limits, binding, usize::MAX);
        let changed = changed_entries(note, reads.iter().chain(&writes));
        if !changed.is_empty() {
            eprintln!("PASSSUB exec={exec} li={li} ci={ci} changed={changed:?}");
        }
    }

    /// `BAREMETAL_TRACE_IC` ([`super::ic_trace`]): what entry `entry` of the resource table at root
    /// parameter `slot` names: a buffer view's title range, element size and typed format, or a
    /// texture view's resource.
    #[cfg(target_os = "macos")]
    pub(super) fn entry_view(&self, root: &[Option<Root<B>>], slot: usize, entry: u64) -> Option<EntryView> {
        let Some(Some(Root::Table(h, at))) = root.get(slot) else { return None };
        if h.kind != HeapKind::Resource || *at as u64 + entry >= h.count as u64 {
            return None;
        }
        let view = crate::descriptor::view(h.start + (*at as u64 + entry) * Self::step(HeapKind::Resource))?;
        let resources = self.resources.borrow();
        match decode(&view, &resources)? {
            Decoded::Buffer { addr, size } => {
                let format = typed_buffer(&view, &resources).map(|(f, ..)| f);
                let element = match format {
                    Some(f) => f.block().1 as u32,
                    None => super::descriptors::stride_word(&view, &resources) & baremetal_shader::emit::VIEW_STRIDE_BITS,
                };
                Some(EntryView::Buffer { addr, size, element: element.max(1), format })
            }
            Decoded::Image { resource, .. } => Some(EntryView::Image(resource)),
            Decoded::Sampler { .. } => None,
        }
    }

    /// For `BAREMETAL_TRACE_RECORD_WRITERS`: what the first 64 entries from each of `root`'s tables
    /// name: the title memory (start, size) of buffers viewed for unordered access, the textures
    /// viewed as shader resources, and the textures viewed for unordered access. A table may be
    /// shorter, so a neighbour's views can be counted in; views of memory without a resource
    /// object are left out.
    #[cfg(target_os = "macos")]
    #[allow(clippy::type_complexity)]
    pub(super) fn table_views(&self, root: &[Option<Root<B>>]) -> (Vec<(u64, u64)>, Vec<usize>, Vec<usize>) {
        use crate::descriptor::View;
        let (mut buffers, mut reads, mut writes) = (Vec::new(), Vec::new(), Vec::new());
        for r in root.iter().flatten() {
            let Root::Table(h, at) = r else { continue };
            if h.kind != HeapKind::Resource {
                continue;
            }
            for k in 0..64u64 {
                match crate::descriptor::view(h.start + (*at as u64 + k) * Self::step(HeapKind::Resource)) {
                    Some(View::Shader(r, _)) if texture_info_of(r).is_some() => reads.push(r),
                    Some(View::Unordered(r, _, _)) if texture_info_of(r).is_some() => writes.push(r),
                    Some(View::Unordered(r, _, _)) => {
                        if let Some((p, n)) = crate::resource::buffer_bytes(r as crate::object::This) {
                            buffers.push((p as u64, n));
                        }
                    }
                    _ => {}
                }
            }
        }
        (buffers, reads, writes)
    }

    /// `BAREMETAL_TRACE_CONTENT=<dir>`: for the first draws into a depth target, every texture and
    /// constant buffer their descriptor tables hold: its view, the fraction of its title memory
    /// that is non-zero, and (8-bit colour textures) the title memory detiled and the host
    /// texture, written as `<dir>/c<n>_<entry>_{title,host}.ppm`.
    #[inline(never)]
    fn trace_content(&self, root: &[Option<Root<B>>], vertex: &[(usize, u64, u32)], call: &baremetal_backend::resources::DrawCall, binding: Option<&Binding>, targets: &Targets<B>) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        // `<dir>[,<seconds>[,<format>]]`: from that many seconds after the first draw on; with a
        // format, only the draws into render targets of that title format, boot passes included.
        static OPTIONS: std::sync::OnceLock<Option<(std::path::PathBuf, u64, Option<u32>)>> = std::sync::OnceLock::new();
        let Some((dir, after, only)) = OPTIONS.get_or_init(|| {
            let v = std::env::var_os("BAREMETAL_TRACE_CONTENT")?.to_string_lossy().into_owned();
            let mut parts = v.split(',');
            let dir = std::path::PathBuf::from(parts.next().unwrap_or_default());
            let after: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            Some((dir, after, parts.next().and_then(|s| s.parse().ok())))
        }) else {
            return;
        };
        let (after, only) = (*after, *only);
        let start = START.get_or_init(std::time::Instant::now);
        if start.elapsed().as_secs() < after {
            return;
        }
        let target = targets.color.first().and_then(|c| {
            self.resources.borrow().iter().find_map(|(k, r)| matches!(r, Res::Texture(t) if Rc::ptr_eq(t, c)).then_some(*k))
        });
        if let Some(f) = only
            && target.and_then(texture_info_of).map(|i| i.format) != Some(f)
        {
            return;
        }
        // The boot passes (a 3840-wide texture sampled, nothing else) are skipped.
        let boot = root.iter().any(|r| {
            let Some(Root::Table(h, at)) = r else { return false };
            let base = h.start + *at as u64 * Self::step(h.kind);
            (0..8u64).any(|k| match crate::descriptor::view(base + k * Self::step(h.kind)) {
                Some(crate::descriptor::View::Shader(r, _)) => texture_info_of(r).is_some_and(|i| i.width >= 3840),
                _ => false,
            })
        });
        // ... and the fullscreen triangle's (one 96-byte constant buffer and no texture).
        let plain = !root.iter().any(|r| {
            let Some(Root::Table(h, at)) = r else { return false };
            let base = h.start + *at as u64 * Self::step(h.kind);
            (0..8u64).any(|k| match crate::descriptor::view(base + k * Self::step(h.kind)) {
                Some(crate::descriptor::View::Shader(..) | crate::descriptor::View::Placed(..)) => true,
                Some(crate::descriptor::View::Constant(_, n)) => n != 96,
                _ => false,
            })
        });
        if only.is_none() && (boot || plain) {
            return;
        }
        let n = N.fetch_add(1, Ordering::Relaxed);
        if n >= 600 {
            return;
        }
        let ppm = |name: String, w: usize, h: usize, px: &[u8], bgra: bool| {
            let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
            out.extend(px.as_chunks::<4>().0.iter().flat_map(|p| if bgra { [p[2], p[1], p[0]] } else { [p[0], p[1], p[2]] }));
            let _ = std::fs::write(std::path::Path::new(&dir).join(name), out);
        };
        let kinds: Vec<String> = root
            .iter()
            .map(|r| match r {
                Some(Root::Constants(w)) => format!("constants{w:?}"),
                Some(Root::View(a)) => format!("view{a:#x}"),
                Some(Root::Table(_, at)) => format!("table@{at}"),
                None => "unset".into(),
            })
            .collect();
        let head = vertex.first().map(|&(_, a, _)| {
            let mut b = [0u8; 32];
            super::safe_read(a as *const u8, &mut b);
            b
        });
        let target = target.map(|k| format!("{k:#x}"));
        tracing::info!(draw = n, ?target, ?kinds, ?vertex, ?call, ?head, vs = ?binding.map(|b| (b.dwords, b.user_data.clone(), b.views.clone())), ps = ?binding.and_then(|b| b.ps.as_ref()).map(|p| (p.dwords, p.user_data.clone())), "content: draw");
        for (slot, r) in root.iter().enumerate() {
            let Some(Root::Table(h, at)) = r else { continue };
            let base = h.start + *at as u64 * Self::step(h.kind);
            for k in 0..8u64 {
                let handle = base + k * Self::step(h.kind);
                let (key, info, what) = match crate::descriptor::view(handle) {
                    Some(crate::descriptor::View::Constant(a, size)) => {
                        let mut b = vec![0u8; (size as usize).min(1 << 16)];
                        let ok = super::safe_read(a as *const u8, &mut b);
                        let nz = b.iter().filter(|&&x| x != 0).count();
                        let floats: Vec<f32> = b.as_chunks::<4>().0.iter().take(24).map(|w| f32::from_le_bytes(*w)).collect();
                        tracing::info!(draw = n, slot, entry = k, addr = format!("{a:#x}"), size, readable = ok, nonzero = nz, ?floats, "content: constant buffer");
                        continue;
                    }
                    Some(crate::descriptor::View::Shader(r, d)) => (r, texture_info_of(r), format!("srv {d:?}")),
                    Some(crate::descriptor::View::Placed(_, res, d)) if res[0] > 1 => {
                        let address = u64::from(d[10]) | u64::from(d[11]) << 32;
                        (super::textures::placed_key(address, &res), placed_info_of(address, &res), format!("placed {res:?}"))
                    }
                    _ => continue,
                };
                let Some(info) = info else {
                    tracing::info!(draw = n, slot, entry = k, what, "content: view without a texture");
                    continue;
                };
                let tiled = super::textures::read_memory(info.memory, info.size.min(1 << 26));
                let nz = tiled.iter().filter(|&&b| b != 0).count();
                tracing::info!(draw = n, slot, entry = k, key = format!("{key:#x}"), format = info.format, w = info.width, h = info.height, layers = info.depth_or_layers, flags = info.flags, at = format!("{:#x}", info.memory as usize), size = info.size, nonzero = nz, fraction = nz as f64 / tiled.len().max(1) as f64, what, "content: texture");
                // A single-channel 8-bit texture (A8, R8) is written as grey: the title's memory once,
                // the host texture at every draw (the last one standing).
                if matches!(info.format, 65 | 61) {
                    let (w, hh) = (info.width as usize, info.height as usize);
                    let grey = |px: &[u8]| px.iter().flat_map(|&v| [v, v, v, 255]).collect::<Vec<u8>>();
                    let mut px = vec![0u8; w * hh];
                    if !SEEN.lock().unwrap_or_else(|e| e.into_inner()).contains(&key) {
                        SEEN.lock().unwrap_or_else(|e| e.into_inner()).push(key);
                        if let Some(desc) = info.desc()
                            && let Ok(tmp) = self.backend.create_texture(&desc)
                            && super::textures::upload(&self.backend, &tmp, &info, &tiled).is_ok()
                        {
                            self.backend.read_texture(&tmp, 0, 0, &mut px, w, w * hh);
                            ppm(format!("{key:x}_title_{n}.ppm"), w, hh, &grey(&px), false);
                        }
                    }
                    if let Some(Res::Texture(t)) = self.resources.borrow().get(&key) {
                        let (_, w, hh) = self.top_level(key, w, hh);
                        let mut px = vec![0u8; w * hh];
                        self.backend.read_texture(t, 0, 0, &mut px, w, w * hh);
                        ppm(format!("{key:x}_host.ppm"), w, hh, &grey(&px), false);
                    }
                    continue;
                }
                if !matches!(info.format, 28 | 87 | 91 | 29) || SEEN.lock().unwrap_or_else(|e| e.into_inner()).contains(&key) {
                    continue;
                }
                SEEN.lock().unwrap_or_else(|e| e.into_inner()).push(key);
                let (w, hh) = (info.width as usize, info.height as usize);
                let bgra = matches!(info.format, 87 | 91);
                let mut px = vec![0u8; w * hh * 4];
                if let Some(desc) = info.desc()
                    && let Ok(tmp) = self.backend.create_texture(&desc)
                    && super::textures::upload(&self.backend, &tmp, &info, &tiled).is_ok()
                {
                    self.backend.read_texture(&tmp, 0, 0, &mut px, w * 4, w * hh * 4);
                    ppm(format!("c{n}_{k}_title.ppm"), w, hh, &px, bgra);
                }
                if let Some(Res::Texture(t)) = self.resources.borrow().get(&key) {
                    let (_, w, hh) = self.top_level(key, w, hh);
                    let mut px = vec![0u8; w * hh * 4];
                    self.backend.read_texture(t, 0, 0, &mut px, w * 4, w * hh * 4);
                    ppm(format!("c{n}_{k}_host.ppm"), w, hh, &px, bgra);
                }
            }
        }
    }

    /// For each of `cmds`, the twin copies to run before it (the twin, and whether into the depth
    /// texture), in order; a command that has any starts a pass (`cut`). A command uses the
    /// depth side of a texture as its depth target, as a copy's source or destination, or
    /// through a shader resource view in a table it binds; the twin side through an unordered
    /// access view in one. The side the commands leave newer is kept for the next submission.
    fn twin_copies_before(&self, cmds: &[&Cmd<B>], cut: &mut [bool]) -> Vec<Vec<(Rc<Twin<B>>, bool)>> {
        #[cfg(target_os = "macos")]
        let _twin = Timer::new(Metric::Twin);
        let twins = self.twins.borrow();
        // The twins themselves, in the map's order, once: the map also holds a `None` for every
        // texture asked about and found without one, and walks of it per command cost ~1.5% of
        // the host thread in a world frame. The map does not change during this call.
        let live: Vec<&Rc<Twin<B>>> = twins.values().flatten().collect();
        if live.is_empty() {
            return Vec::new();
        }
        // The twins whose sides differ (`newer` not BOTH), by place in `live`: a command that reads
        // the heap unbounded visits only those, in `live`'s order, instead of all ~200 of which
        // almost every one is current (that walk was ~1.5% of the host thread, PC18, 9 Dec). Only
        // a write here makes a side newer; a copy makes both current. `all`: a twin not in `live`
        // was written (never, as the map does not change): every twin is visited then, as before.
        let place: HashMap<*const Twin<B>, usize> = live.iter().enumerate().map(|(i, t)| (Rc::as_ptr(t), i)).collect();
        let dirty: std::cell::RefCell<Vec<usize>> =
            std::cell::RefCell::new((0..live.len()).filter(|&i| live[i].newer.get() != twin::BOTH).collect());
        let all = Cell::new(false);
        // The twin of a texture (its depth texture, or a view of it), asked once per texture: every
        // draw asks for its depth target, and each answer walks every twin with a Metal call
        // (`parentTexture`) for each (~2,000 draws by ~200 twins a world frame). The twins do not
        // change while the commands are looked at, so the answers hold for the whole call.
        let memo: std::cell::RefCell<HashMap<*const B::Texture, Option<Rc<Twin<B>>>>> = Default::default();
        let of_texture = |t: &Rc<B::Texture>| {
            if let Some(found) = memo.borrow().get(&Rc::as_ptr(t)) {
                return found.clone();
            }
            let found = live.iter().find(|w| Rc::ptr_eq(&w.depth, t) || self.backend.is_texture_view_of(t, &w.depth)).map(|w| Rc::clone(w));
            memo.borrow_mut().insert(Rc::as_ptr(t), found.clone());
            found
        };
        let mut pre: Vec<Vec<(Rc<Twin<B>>, bool)>> = vec![Vec::new(); cmds.len()];
        // The keys with a twin among each table range's depth SRVs, twin SRVs and twin UAVs, in
        // index order, found once per call: draws mostly bind the same tables, and a walk of the
        // range per draw cost ~1.7% of the host thread in a world frame. Nothing here changes
        // the heaps' entries.
        let mut table_twins: HashMap<(*const NativeHeap<B>, usize, usize), Rc<[Vec<usize>; 3]>> = HashMap::default();
        // LOCAL DIAG (BAREMETAL_DIAG_TWIN=1): per submission, the commands that write a screen-sized twin side or get
        // a copy of one, with the program: did the material depth move before the tiled lighting?
        let diag_twin = env_set!("BAREMETAL_DIAG_TWIN");
        let mut diag_ev: Vec<String> = Vec::new();
        for (k, c) in cmds.iter().enumerate() {
            let mut out = Vec::new();
            let mut evs: Vec<String> = Vec::new();
            let mut need = |t: &Rc<Twin<B>>, side: u8, writes: bool| {
                let before = t.newer.get();
                let copy = t.need(side);
                if let Some(to_depth) = copy {
                    out.push((t.clone(), to_depth));
                }
                if writes {
                    t.newer.set(side);
                    match place.get(&Rc::as_ptr(t)) {
                        Some(&i) => dirty.borrow_mut().push(i),
                        None => all.set(true),
                    }
                }
                if diag_twin && t.size()[0] >= 320 && (writes || copy.is_some()) {
                    let s = |x: u8| match x { twin::DEPTH => "D", twin::TWIN => "T", _ => "B" };
                    let key = twins.iter().find(|(_, w)| w.as_ref().is_some_and(|w| Rc::ptr_eq(w, t))).map_or(0, |(&k, _)| k);
                    evs.push(format!("{}x{}@{:x}/{}{}{}{}", t.size()[0], t.size()[1], key & 0xffffff, s(side), if writes { "w" } else { "" }, s(before),
                        match copy { Some(true) => ">copyToDepth", Some(false) => ">copyToTwin", None => "" }));
                }
            };
            let (root, binding, target) = match c {
                Cmd::Dispatch { root, pso, .. } => (Some(root), pso.binding.as_ref(), None),
                Cmd::Draw { root, binding, targets, .. } => (Some(root), binding.as_deref(), targets.depth.as_ref()),
                Cmd::Clear { color, depth, .. } => {
                    // An unordered access clear of a depth texture clears a plane of its twin.
                    if let Some((plane, _)) = color
                        && let Some(t) = live.iter().find(|w| w.planes.iter().any(|p| Rc::ptr_eq(&p.texture, plane))).map(|w| Rc::clone(w))
                    {
                        need(&t, twin::TWIN, true);
                    }
                    (None, None, depth.as_ref().map(|d| &d.0))
                }
                Cmd::CopyTexture { src, dst, .. } => {
                    if let Some(t) = of_texture(src) {
                        need(&t, twin::DEPTH, false);
                    }
                    (None, None, Some(dst))
                }
                Cmd::CopyTextureToBuffer { src, .. } => {
                    if let Some(t) = of_texture(src) {
                        need(&t, twin::DEPTH, false);
                    }
                    (None, None, None)
                }
                Cmd::CopyBufferToTexture { dst, .. } => (None, None, Some(dst)),
                #[cfg(target_os = "macos")]
                Cmd::Ambient { .. } => (None, None, None),
                Cmd::Copy { .. } | Cmd::Fill { .. } | Cmd::Barrier => (None, None, None),
            };
            // The depth target (or a copy's destination): the depth side, which the command may
            // write (a draw's depth state is not looked at: at worst one copy more).
            let target = target.and_then(of_texture);
            if let Some(t) = &target {
                need(t, twin::DEPTH, true);
            }
            for (slot, r) in root.into_iter().flatten().enumerate() {
                let Some(Root::Table(h, at)) = r else { continue };
                if h.kind != HeapKind::Resource {
                    continue;
                }
                let end = (*at + table_check_count(slot, binding, Self::TABLE_CHECK)).min(h.count);
                let of_key = |key: &usize| twins.get(key).and_then(Option::as_ref).filter(|t| !target.as_ref().is_some_and(|d| Rc::ptr_eq(d, t)));
                let lists = Rc::clone(table_twins.entry((Rc::as_ptr(h), *at, end)).or_insert_with(|| {
                    let mut lists: [Vec<usize>; 3] = Default::default();
                    let twinned = |key: &usize| twins.get(key).is_some_and(Option::is_some);
                    h.depth_srvs.borrow().for_each_in(*at..end, |_, key| if twinned(key) { lists[0].push(*key) });
                    h.twin_srvs.borrow().for_each_in(*at..end, |_, key| if twinned(key) { lists[1].push(*key) });
                    h.twin_uavs.borrow().for_each_in(*at..end, |_, key| if twinned(key) { lists[2].push(*key) });
                    Rc::new(lists)
                }));
                for (list, side, writes) in [(&lists[0], twin::DEPTH, false), (&lists[1], twin::TWIN, false), (&lists[2], twin::TWIN, true)] {
                    for key in list {
                        if let Some(t) = of_key(key) {
                            need(t, side, writes);
                        }
                    }
                }
            }
            // Views the shaders take from the heap themselves (#4: such uses moved nothing).
            // Those the shader analysis bounds to an entry (past a bound table, or fixed) follow
            // the rules of the tables above, writes included; before an unbounded one every twin
            // is made current on both sides, as it may read either (a depth-format view reads the
            // depth texture, a colour view of its plane the twin). In gameplay the shadow maps are
            // rendered by compute (`CS_ShadowRenderTiled*`) and the shadow masks read them so.
            if twin::heap_reads()
                && let Some(b) = binding
            {
                let resource_heap = match c {
                    Cmd::Dispatch { heaps, .. } | Cmd::Draw { heaps, .. } => heaps.0.as_ref(),
                    _ => None,
                };
                let stages = [
                    b.heap.then_some(&b.heap_access),
                    b.ps.as_ref().filter(|p| p.heap).and(b.ps_heap_access.as_ref()),
                ];
                let mut unbounded = false;
                for access in stages.into_iter().flatten() {
                    unbounded |= access.unbounded;
                    for el in &access.bounded {
                        let (h, entry, writes) = match *el {
                            StageHeapElem::Table { slot, offset, writes } => {
                                match root.and_then(|r| r.get(usize::from(slot))).and_then(Option::as_ref) {
                                    Some(Root::Table(h, at)) if h.kind == HeapKind::Resource => (h, at + offset as usize, writes),
                                    _ => continue,
                                }
                            }
                            StageHeapElem::Fixed { index, writes } => match resource_heap {
                                Some(h) => (h, index as usize, writes),
                                None => continue,
                            },
                            StageHeapElem::Pairs { .. } => continue,
                        };
                        if entry >= h.count {
                            continue;
                        }
                        let of_key = |key: &usize| twins.get(key).and_then(Option::as_ref).filter(|t| !target.as_ref().is_some_and(|d| Rc::ptr_eq(d, t)));
                        let mut found: Vec<(Rc<Twin<B>>, u8, bool)> = Vec::new();
                        h.depth_srvs.borrow().for_each_in(entry..entry + 1, |_, key| {
                            if let Some(t) = of_key(key) { found.push((t.clone(), twin::DEPTH, false)); }
                        });
                        h.twin_srvs.borrow().for_each_in(entry..entry + 1, |_, key| {
                            if let Some(t) = of_key(key) { found.push((t.clone(), twin::TWIN, false)); }
                        });
                        h.twin_uavs.borrow().for_each_in(entry..entry + 1, |_, key| {
                            if let Some(t) = of_key(key) { found.push((t.clone(), twin::TWIN, writes)); }
                        });
                        for (t, side, writes) in found {
                            need(&t, side, writes);
                        }
                    }
                }
                if unbounded {
                    let order: Vec<usize> = if all.get() {
                        (0..live.len()).collect()
                    } else {
                        let mut d = dirty.borrow().clone();
                        d.sort_unstable();
                        d.dedup();
                        d
                    };
                    for i in order {
                        let t = live[i];
                        if target.as_ref().is_some_and(|d| Rc::ptr_eq(d, t)) {
                            continue;
                        }
                        match t.newer.get() {
                            twin::DEPTH => need(t, twin::TWIN, false),
                            twin::TWIN => need(t, twin::DEPTH, false),
                            _ => {}
                        }
                    }
                    dirty.borrow_mut().retain(|&i| live[i].newer.get() != twin::BOTH);
                }
            }
            if diag_twin && !evs.is_empty() {
                let prog = match c {
                    Cmd::Dispatch { pso, .. } => pso.binding.as_ref().map_or("compute ?".to_owned(), |b| b.name.to_string()),
                    Cmd::Draw { binding, .. } => binding.as_deref().map_or("draw ?".to_owned(), |b| b.name.to_string()),
                    Cmd::Clear { .. } => "clear".to_owned(),
                    _ => "copy".to_owned(),
                };
                let short = prog.rsplit(' ').next().unwrap_or(&prog).to_owned();
                diag_ev.push(format!("{k}:{short}:{}", evs.join("+")));
            }
            if !out.is_empty() {
                // `BAREMETAL_TRACE_TWIN=1`: each copy, and the kind of command it is for.
                if env_set!("BAREMETAL_TRACE_TWIN") {
                    let kind = match c {
                        Cmd::Dispatch { .. } => "dispatch",
                        Cmd::Draw { .. } => "draw",
                        Cmd::Clear { .. } => "clear",
                        _ => "copy",
                    };
                    for (t, to_depth) in &out {
                        tracing::info!(submission = self.submissions.get(), command = k, kind, to_depth, size = ?t.size(), planes = t.planes.len(), "twin copy");
                    }
                }
                self.twin_copies.set(self.twin_copies.get() + out.len() as u64);
                cut[k] = true;
                pre[k] = out;
            }
        }
        if diag_twin && !diag_ev.is_empty() {
            eprintln!("DIAG_TWIN frame={} sub={} {}", super::glue::present_count(), self.submissions.get(), diag_ev.join(" "));
        }
        pre
    }

    /// The preparations of records 1 to n - 1 of `cmd` ([`Cmd::Draw::records`]), from `p`, the
    /// first's: each its own record, resolved as the first's, and count index.
    fn more_records(&self, cmd: &Cmd<B>, p: &Prep<B>) -> Vec<Result<Prep<B>, String>> {
        let (Cmd::Draw { indirect: Some(first), count, records: (stride, n), .. }
        | Cmd::Dispatch { indirect: Some(first), count, records: (stride, n), .. }) = cmd
        else {
            return Vec::new();
        };
        (1..*n)
            .map(|i| {
                let mut q = p.clone();
                q.indirect = Some(self.resolve_or_alias(first + u64::from(i) * u64::from(*stride), indirect_size(cmd))?);
                if let (Some((b, at, _)), Some((_, index))) = (&p.count, count) {
                    q.count = Some((b.clone(), *at, index + i));
                }
                Ok(q)
            })
            .collect()
    }

    fn prep(&self, cmd: &Cmd<B>, ranges: &mut Vec<HeapRange>, check: &mut descriptor_batch::Check) -> Result<Prep<B>, String> {
        use super::recorded_root::Replay;
        // LOCAL DIAG (BAREMETAL_DIAG_CMD_COUNTS=1): commands and indirect records per program, per frame.
        if diag_cmd_counts_on() {
            match cmd {
                Cmd::Dispatch { pso, records: (_, n), indirect, .. } => {
                    let name = pso.binding.as_ref().map_or("compute ?", |b| &*b.name);
                    diag_cmd_count(name, if indirect.is_some() { *n } else { 0 });
                }
                Cmd::Draw { binding, records: (_, n), indirect, .. } => {
                    let name = binding.as_deref().map_or("draw ?", |b| &*b.name);
                    diag_cmd_count(name, if indirect.is_some() { *n } else { 0 });
                }
                _ => {}
            }
        }
        let range_start = ranges.len();
        let mut p = Prep {
            root: RootArgs::default(),
            ps_root: None,
            bufs: vec![],
            vertex: vec![],
            index: None,
            blit: vec![],
            indirect: None,
            count: None,
            heap: None,
            heap_all_stages: 0,
            heap_all_writes: false,
            heap_ranges: (range_start, range_start),
        };
        self.forget_released();
        match cmd {
            Cmd::Dispatch {
                root,
                recorded,
                pso,
                heaps,
                groups,
                threads,
                indirect,
                count,
                ..
            } => {
                if let Some(a) = indirect {
                    p.indirect = Some(self.resolve_or_alias(*a, 12)?);
                }
                if let Some((a, index)) = count {
                    let (b, at) = self.resolve_or_alias(*a, 4)?;
                    p.count = Some((b, at, *index));
                }
                tracing::debug!(?groups, "dispatch");
                if env_set!("BAREMETAL_TRACE_TARGETS") {
                    static G: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if G.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 6 {
                        tracing::info!(?groups, threads = ?pso.threads, "dispatch");
                    }
                }
                self.trace_draw(root, pso.binding.as_ref(), true);
                self.trace_root_span(root, pso.binding.as_ref(), groups);
                check.sync_tables(self, root, pso.binding.as_ref());
                super::descriptor_trace::heap_reads(heaps.0.as_ref().map(|h| h.start), pso.binding.as_ref());
                {
                    #[cfg(target_os = "macos")]
                    let _typed = Timer::new(Metric::Typed);
                    self.materialize_typed_buffers(root, pso.binding.as_ref(), heaps.0.as_ref());
                }
                #[cfg(target_os = "macos")]
                let args_timer = Timer::new(Metric::Args);
                match &pso.binding {
                Some(b) => {
                    self.translated_args(
                        root, b, heaps.0.as_ref(), *threads, None, &mut p,
                        Replay::for_stage(recorded.as_deref().and_then(|args| args.first.as_ref())),
                    )?;
                    if b.memory {
                        self.memory_args(heaps.0.as_ref(), &mut p)?;
                    } else if let Some(h) = p.heap.clone() {
                        self.write_pairs(&h)?;
                    }
                    if b.view_addresses {
                        self.view_address_args(heaps.0.as_ref(), &mut p)?;
                    }
                    if b.atomic_locks {
                        self.lock_word_args(&mut p)?;
                    }
                    let bh = p.heap.clone().or_else(|| heaps.0.clone());
                    push_stage_heap_ranges(
                        &b.heap_access,
                        false,
                        root,
                        bh.as_ref(),
                        &mut p,
                        range_start,
                        ranges,
                    );
                    p.heap_ranges = (range_start, ranges.len());
                }
                None => {
                    self.root_args(root, &mut p)?;
                    p.heap_all_stages = STAGE_FIRST;
                    p.heap_all_writes = true;
                }
            }
                #[cfg(target_os = "macos")]
                drop(args_timer);
            },
            Cmd::Draw {
                root,
                recorded,
                binding,
                heaps,
                vertex,
                index,
                call,
                targets,
                indirect,
                count,
                state,
                ..
            } => {
                if let Some(a) = indirect {
                    p.indirect = Some(self.resolve_or_alias(*a, indirect_size(cmd))?);
                }
                if let Some((a, index)) = count {
                    let (b, at) = self.resolve_or_alias(*a, 4)?;
                    p.count = Some((b, at, *index));
                }
                if !vertex.is_empty() {
                    self.trace_draw(root, binding.as_deref(), false);
                }
                check.sync_tables(self, root, binding.as_deref());
                super::descriptor_trace::heap_reads(heaps.0.as_ref().map(|h| h.start), binding.as_deref());
                {
                    #[cfg(target_os = "macos")]
                    let _typed = Timer::new(Metric::Typed);
                    self.materialize_typed_buffers(root, binding.as_deref(), heaps.0.as_ref());
                }
                self.trace_root_span(root, binding.as_deref(), &[0; 3]);
                self.trace_content(root, vertex, call, binding.as_deref(), targets);
                #[cfg(target_os = "macos")]
                let args_timer = Timer::new(Metric::Args);
                match binding {
                    Some(b) => {
                        self.translated_args(
                            root, b, heaps.0.as_ref(), [u32::MAX; 3], None, &mut p,
                            Replay::for_stage(recorded.as_deref().and_then(|args| args.first.as_ref())),
                        )?;
                        if b.memory {
                            self.memory_args(heaps.0.as_ref(), &mut p)?;
                        }
                        if b.view_addresses {
                            self.view_address_args(heaps.0.as_ref(), &mut p)?;
                        }
                        if b.atomic_locks {
                            self.lock_word_args(&mut p)?;
                        }
                        if let Some(ps) = &b.ps {
                            let vs_args = std::mem::take(&mut p.root);
                            self.translated_args(
                                root, ps, heaps.0.as_ref(), [u32::MAX; 3], state.quad_sample_mask, &mut p,
                                Replay::for_stage(recorded.as_deref().and_then(|args| args.fragment.as_ref())),
                            )?;
                            if ps.memory {
                                self.memory_args(heaps.0.as_ref(), &mut p)?;
                            }
                            if ps.view_addresses {
                                self.view_address_args(heaps.0.as_ref(), &mut p)?;
                            }
                            if ps.atomic_locks {
                                self.lock_word_args(&mut p)?;
                            }
                            p.ps_root = Some(std::mem::replace(&mut p.root, vs_args));
                        }
                        if !b.memory && !b.ps.as_ref().is_some_and(|ps| ps.memory)
                            && let Some(h) = p.heap.clone()
                        {
                            self.write_pairs(&h)?;
                        }
                    }
                    None => self.root_args(root, &mut p)?,
                }
                if !matches!(call, DrawCall::Mesh { .. }) {
                    for &(slot, address, size) in vertex {
                        let (buffer, ptr) = self.resolve_span(address, u64::from(size))?;
                        p.vertex.push((slot, buffer, ptr));
                    }
                    if matches!(call, DrawCall::Indexed { .. })
                        && let Some((a, size, _)) = index
                    {
                        p.index = Some(self.resolve_span(*a, u64::from(*size))?);
                    }
                }
                match binding {
                    Some(b) => {
                        let bh = p.heap.clone().or_else(|| heaps.0.clone());
                        push_stage_heap_ranges(
                            &b.heap_access,
                            false,
                            root,
                            bh.as_ref(),
                            &mut p,
                            range_start,
                            ranges,
                        );
                        if let Some(ps_access) = b
                            .ps_heap_access
                            .as_ref()
                            .or_else(|| b.ps.as_ref().map(|ps| &ps.heap_access))
                        {
                            push_stage_heap_ranges(
                                ps_access,
                                true,
                                root,
                                bh.as_ref(),
                                &mut p,
                                range_start,
                                ranges,
                            );
                        }
                        p.heap_ranges = (range_start, ranges.len());
                    }
                    None => {
                        p.heap_all_stages = STAGE_FIRST | STAGE_FRAGMENT;
                        p.heap_all_writes = true;
                    }
                }
                #[cfg(target_os = "macos")]
                drop(args_timer);
            }
            Cmd::Copy { dst, src, len } => {
                p.blit.push(self.resolve_or_alias(*src, *len as u64)?);
                p.blit.push(self.resolve_or_alias(*dst, *len as u64)?);
            }
            Cmd::Fill { dst, len, .. } => {
                let r = self.resolve_or_alias(*dst, *len as u64)?;
                if self.backend.traces_fills() {
                    self.backend.note_fill(r.1, self.describe_title(*dst, *len));
                }
                p.blit.push(r);
            }
            Cmd::CopyBufferToTexture { src, len, .. } => {
                p.blit.push(self.resolve_or_alias(*src, *len as u64)?);
            }
            Cmd::CopyTextureToBuffer { dst, len, .. } => {
                p.blit.push(self.resolve_or_alias(*dst, *len as u64)?);
            }
            #[cfg(target_os = "macos")]
            Cmd::Ambient { .. } => {}
            Cmd::CopyTexture { .. } | Cmd::Clear { .. } | Cmd::Barrier => {}
        }
        Ok(p)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn drain_texture_gpu_writes(&self) {
        self.texture_gpu_writes.borrow_mut().drain(|mark| self.backend.work_done(mark));
    }

    /// `ExecuteCommandLists` plus the queue's waits and signals: resolve every title address, group
    /// the commands into compute, render and blit passes in order, and queue them. Never waits.
    pub fn execute(
        &self,
        queue: &B::Queue,
        lists: &[&NativeList<B>],
        waits: &[(&Rc<B::Fence>, u64)],
        signals: &[(&B::Fence, u64)],
    ) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        let _execute = Timer::counted(Metric::Execute, Metric::Executes);
        // LOCAL DIAG (`BAREMETAL_DIAG_HOST_DEFER=2`): held rewrites whose earlier work has finished.
        self.apply_held_remirrors();
        #[cfg(target_os = "macos")]
        let _cause = DiagCause::set(1); // LOCAL DIAG: this submission's preparation
        // `HEAP_COPIES`: what this submission's work reads is this queue's copies.
        self.backend.begin_submission(queue);
        self.side_queue.set(queue as *const B::Queue as usize);
        // LOCAL DIAG (not for commit, BAREMETAL_DIAG_EXEC_WAIT_GPU=1): the black-flash split test:
        // the submission's own preparation and encoding (after the texture sync) start only once
        // the GPU has run everything before.
        #[cfg(target_os = "macos")]
        if env_set!("BAREMETAL_DIAG_EXEC_WAIT_GPU") {
            let _ = baremetal_metal::gfx::wait_flights(std::time::Duration::from_secs(2));
        }
        // LOCAL DIAG (not for commit, BAREMETAL_DIAG_LAG=k / BAREMETAL_DIAG_LAG_COUNT=1): how many earlier
        // submissions may still be on the GPU while this one is prepared, encoded and committed.
        #[cfg(target_os = "macos")]
        baremetal_metal::gfx::diag_lag_wait();
        #[cfg(target_os = "macos")]
        if diag_record_check_on() {
            diag_records_check(|m| self.backend.work_done(m));
        }
        // LOCAL DIAG (BAREMETAL_DIAG_TITLE_WRITES=1): sample one submission in eight.
        #[cfg(target_os = "macos")]
        if diag_tw_on() {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| baremetal_metal::gfx::set_diag_completion(diag_tw_check));
            DIAG_TW_SAMPLE.with(|c| c.set(diag_tw_programs().is_some() || diag_tw_cbv_only() || (self.submissions.get() + 1) % 8 == 0));
        }
        let _counted = super::descriptor_trace::Submission;
        self.submissions.set(self.submissions.get() + 1);
        self.pay_held_fills();
        self.refresh_spans();
        self.flush_twin_remirror();
        #[cfg(target_os = "macos")]
        let released = Timer::new(Metric::Released);
        // Pools released since the last look are held from here (`forget_released`).
        self.forget_released();
        self.refresh_pending_own();
        #[cfg(target_os = "macos")]
        drop(released);
        // `BAREMETAL_SUBMIT_TIMING=1`: this submission's CPU time, entry to commit, split into
        // prep (everything before encoding: page following and per-command preparation) and
        // encode+commit (#461).
        let timing = env_set!("BAREMETAL_SUBMIT_TIMING");
        let t0 = timing.then(std::time::Instant::now);
        #[cfg(target_os = "macos")]
        let follow = Timer::new(Metric::Follow);
        self.follow_title_pages();
        #[cfg(target_os = "macos")]
        drop(follow);
        #[cfg(target_os = "macos")]
        let released = Timer::new(Metric::Released);
        self.let_go_of_pools();
        #[cfg(target_os = "macos")]
        drop(released);
        let _tables = self.clean_tables.begin(self.table_clean);
        let _table_scope = self.table_scope();
        // LOCAL DIAG (not for commit, BAREMETAL_DIAG_PREP_WAIT_GPU=1): the split test's second half:
        // the start-up work above (spans, aliases, releases) runs as usual; the per-command
        // preparation and encoding below start once the GPU has run everything before.
        #[cfg(target_os = "macos")]
        if env_set!("BAREMETAL_DIAG_PREP_WAIT_GPU") {
            let _ = baremetal_metal::gfx::wait_flights(std::time::Duration::from_secs(2));
        }
        self.prep_scope.set(self.prep_scope.get() + 1);
        // A draw or dispatch that reads a root parameter the title never set is dropped by itself:
        // refusing the whole piece for it also dropped the piece's value writes, and a queue that
        // waits for one of those then holds everything behind it for good. (What the console
        // gives a shader in a root slot the title set nothing in is not known. Slot 255 is not
        // one: it is the translator's view-stride table, which `translated_args` binds.) Any
        // other error drops its command alone too.
        // A dropped command still ends the pass it would have ended: the commands either side of it
        // that it kept apart stay in two passes (`cut`), so the backend still orders their
        // accesses to pool buffers. `BAREMETAL_TRACE_TARGETS=1` warns at the first drop of each kind.
        // `BAREMETAL_PASS_TIMING_BY_PROGRAM=1` (diagnostics, with `BAREMETAL_PASS_TIMING=1`): a
        // compute pass ends where the program changes, so the timing ranks programs, not passes.
        let by_program = env_set!("BAREMETAL_PASS_TIMING_BY_PROGRAM");
        let same = |a: &Cmd<B>, b: &Cmd<B>| match (a, b) {
            (Cmd::Dispatch { pso: x, .. }, Cmd::Dispatch { pso: y, .. }) => !by_program || Rc::ptr_eq(x, y),
            (
                Cmd::Copy { .. }
                | Cmd::Fill { .. }
                | Cmd::CopyTexture { .. }
                | Cmd::CopyBufferToTexture { .. }
                | Cmd::CopyTextureToBuffer { .. },
                Cmd::Copy { .. }
                | Cmd::Fill { .. }
                | Cmd::CopyTexture { .. }
                | Cmd::CopyBufferToTexture { .. }
                | Cmd::CopyTextureToBuffer { .. },
            ) => true,
            (Cmd::Draw { targets: x, .. }, Cmd::Draw { targets: y, .. }) => x.same(y),
            _ => false,
        };
        let trace = env_set!("BAREMETAL_TRACE_TARGETS");
        let mut cmds: Vec<&Cmd<B>> = Vec::new();
        let mut preps = Vec::new();
        let mut heap_ranges: Vec<HeapRange> = Vec::new();
        // Whether a pass ends before the kept command of that index, and the commands dropped since
        // the last kept one.
        let mut cut: Vec<bool> = Vec::new();
        let mut cmd_barriers: Vec<bool> = Vec::new();
        let mut pending_barrier = false;
        let mut dropped: Vec<&Cmd<B>> = Vec::new();
        #[cfg(target_os = "macos")]
        let prep = Timer::new(Metric::Prep);
        let mut batch_check = self.batch_tables(lists);
        // The pass trace (`glue::pass_note`): its lines in queue order. Only lists recorded while
        // its window was open hold notes.
        let noted = lists.iter().any(|l| !l.notes.is_empty());
        let exec = if noted {
            static EXEC: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            EXEC.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        } else {
            0
        };
        if noted {
            for (li, l) in lists.iter().enumerate() {
                for (ci, note) in &l.notes {
                    eprintln!("PASS exec={exec} q={queue:p} li={li} ci={ci} {note}");
                }
            }
        }
        for (li, l) in lists.iter().enumerate() {
            if li > 0 {
                pending_barrier = true;
            }
            for (ci, c) in l.cmds.iter().enumerate() {
            if matches!(c, Cmd::Barrier) {
                pending_barrier = true;
                continue;
            }
            #[cfg(target_os = "macos")]
            frame_time::count(Metric::Cmds, 1);
            // A draw or clear left with no target (the title's targets have formats the host does
            // not represent, so none was realized) cannot open a render pass: Metal gives no
            // encoder for the pass its pipeline was made for, and that refused the whole piece.
            // A draw of a pipeline the title made for no target is another matter: it writes
            // through unordered access views (the lighting rasterizes its light volumes into the
            // light masks so) and runs in a pass without attachments where the backend has them.
            let no_target = match c {
                Cmd::Draw { targets, pso, .. } => {
                    targets.color.is_empty() && targets.depth.is_none() && !self.backend.render_pipeline_targetless(pso)
                }
                Cmd::Clear { color, depth, .. } => color.is_none() && depth.is_none(),
                _ => false,
            };
            if no_target {
                self.no_targets.set(self.no_targets.get() + 1);
                static ONCE: std::sync::Once = std::sync::Once::new();
                if trace {
                    ONCE.call_once(|| {
                        tracing::warn!("native host drops work: a draw or clear with no render target the host represents (first time)");
                    });
                }
                dropped.push(c);
                continue;
            }
            // Reported from this one preparation: preparing again for the trace would mirror tables
            // and write view pairs twice.
            let prepared = self.prep(c, &mut heap_ranges, &mut batch_check);
            #[cfg(target_os = "macos")]
            if noted {
                self.pass_at_submit(exec, &lists[li].notes, li, ci, c);
            }
            if noted && let Err(e) = &prepared {
                eprintln!("PASSFAIL exec={exec} li={li} ci={ci} err={e}");
            }
            match prepared {
                Ok(p) => {
                    // Only a dispatch that will run writes its views.
                    if let Cmd::Dispatch { root, pso, .. } = c {
                        #[cfg(target_os = "macos")]
                        let _note = Timer::new(Metric::NoteWritten);
                        self.note_written(root, pso.binding.as_ref());
                    }
                    cut.push(dropped.drain(..).any(|d| !same(d, c)));
                    cmd_barriers.push(std::mem::take(&mut pending_barrier));
                    // The other records of an `ExecuteIndirect`: the same preparation, each with
                    // its own record (and count index), as if recorded one by one.
                    #[cfg(target_os = "macos")]
                    let more_timer = Timer::new(Metric::MoreRecords);
                    let more = self.more_records(c, &p);
                    #[cfg(target_os = "macos")]
                    drop(more_timer);
                    cmds.push(c);
                    preps.push(p);
                    for q in more {
                        match q {
                            Ok(q) => {
                                cut.push(false);
                                cmd_barriers.push(false);
                                cmds.push(c);
                                preps.push(q);
                            }
                            Err(e) => {
                                self.unmapped.set(self.unmapped.get() + 1);
                                tracing::debug!(error = %e, "native host drops a record at unmapped title memory");
                            }
                        }
                    }
                }
                Err(e)
                    if e.ends_with(NEVER_SET)
                        && matches!(c, Cmd::Draw { .. } | Cmd::Dispatch { .. }) =>
                {
                    self.unset_roots.set(self.unset_roots.get() + 1);
                    // Logged without a switch (the first of each root parameter): such work was
                    // dropped for a whole run unseen (every shader that reads root parameter 255,
                    // the view-stride table, before the host had one).
                    static SEEN: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
                    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                    if seen.len() < 16 && seen.insert(e.clone()) {
                        tracing::warn!(error = %e, "native host drops work: a draw or dispatch that reads a root parameter the title never set (first time for this parameter; counted as dropped_unset_root in \"native draws so far\")");
                    }
                    drop(seen);
                    dropped.push(c);
                }
                // The GPU cannot reach that memory, so the command is not encoded (no GPU fault),
                // but the rest of the piece still runs: refusing it all dropped its valid
                // dispatches, copies and value writes too, and the title read their buffers stale.
                Err(e) if e.ends_with(NOT_MAPPED) => {
                    self.unmapped.set(self.unmapped.get() + 1);
                    // Logged without a switch, as the refused piece was: each one at debug level.
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(error = %e, "native host drops work: a command names title memory outside every mapped pool (first time; each at debug level)");
                    });
                    tracing::debug!(error = %e, "native host drops a command at unmapped title memory");
                    if trace {
                        let kind = match c {
                            Cmd::Dispatch { .. } => "dispatch",
                            Cmd::Draw { .. } => "draw",
                            Cmd::Copy { .. } => "copy",
                            Cmd::Fill { .. } => "fill",
                            Cmd::CopyTexture { .. } => "texture copy",
                            Cmd::CopyBufferToTexture { .. } => "buffer to texture",
                            Cmd::CopyTextureToBuffer { .. } => "texture to buffer",
                            Cmd::Clear { .. } => "clear",
                            #[cfg(target_os = "macos")]
                            Cmd::Ambient { .. } => "ambient",
                            Cmd::Barrier => "barrier",
                        };
                        let mut kinds = self.unmapped_kinds.borrow_mut();
                        let key = format!("{kind}: {e}");
                        if kinds.len() < 512 || kinds.contains_key(&key) {
                            *kinds.entry(key).or_insert(0) += 1;
                        } else {
                            *kinds.entry("others".into()).or_insert(0) += 1;
                        }
                    }
                    lost_fill(c, &e);
                    dropped.push(c);
                }
                // Anything else the host cannot give one command (arguments that are not what the
                // shader reads, a heap without room for the view pairs, a buffer not made) drops
                // that command alone too: refusing the piece also dropped its value writes.
                Err(e) => {
                    self.failed.set(self.failed.get() + 1);
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(error = %e, "native host drops work: a command the host could not prepare (first time; each at debug level)");
                    });
                    tracing::debug!(error = %e, "native host drops a command it could not prepare");
                    lost_fill(c, &e);
                    dropped.push(c);
                }
            }
            }
        }

        #[cfg(target_os = "macos")]
        drop(prep);
        batch_check.report(self.submissions.get());

        // Depth textures with a writable twin: before each command, the copies that bring the
        // side it uses up to date (`super::twin`), in a pass of their own.
        let pre = self.twin_copies_before(&cmds, &mut cut);

        // From here to the backend: the kept commands grouped into passes (`build`).
        #[cfg(target_os = "macos")]
        let build = Timer::new(Metric::Build);
        let mut groups = vec![];
        let mut i = 0;
        while i < cmds.len() {
            let mut j = i + 1;
            while j < cmds.len() && !cut[j] && same(cmds[i], cmds[j]) {
                j += 1;
            }
            groups.push(match cmds[i] {
                Cmd::Dispatch { .. } => Group::Compute(i, j),
                Cmd::Copy { .. }
                | Cmd::Fill { .. }
                | Cmd::CopyTexture { .. }
                | Cmd::CopyBufferToTexture { .. }
                | Cmd::CopyTextureToBuffer { .. } => Group::Blit(i, j),
                Cmd::Draw { .. } => Group::Render(i, j),
                Cmd::Clear { .. } => {
                    j = i + 1;
                    Group::Clear(i)
                }
                #[cfg(target_os = "macos")]
                Cmd::Ambient { .. } => Group::Ambient(i),
                Cmd::Barrier => unreachable!(),
            });
            i = j;
        }

        // Every pool buffer the work reaches is resident for the queue's work from now on (once).
        let mut buffers: Vec<&B::Buffer> = Vec::new();
        for p in &preps {
            buffers.extend(p.bufs.iter().map(|b| &**b));
            buffers.extend(p.vertex.iter().map(|(_, buffer, _)| &**buffer));
            buffers.extend(p.index.iter().map(|b| &*b.0));
            buffers.extend(p.blit.iter().map(|b| &*b.0));
            buffers.extend(p.indirect.iter().map(|b| &*b.0));
            buffers.extend(p.count.iter().map(|b| &*b.0));
        }
        #[cfg(target_os = "macos")]
        let resident = Timer::new(Metric::Resident);
        if let Err(e) = self.backend.make_resident(queue, &buffers) {
            tracing::warn!(error = %e, "pool buffers were not made resident");
        }
        #[cfg(target_os = "macos")]
        drop(resident);

        let compute: Vec<Vec<Dispatch<'_, B>>> = groups
            .iter()
            .map(|g| match g {
                Group::Compute(a, b) => (*a..*b)
                    .map(|k| {
                        let Cmd::Dispatch {
                            pso,
                            heaps: h,
                            groups,
                            ..
                        } = cmds[k]
                        else {
                            unreachable!()
                        };
                        Dispatch {
                            pipeline: &pso.pso,
                            root: preps[k].root.clone(),
                            resources: preps[k].bufs.iter().map(|b| &**b).collect(),
                            heaps: match &preps[k].heap {
                                Some(m) => Heaps {
                                    resource: Some(&m.heap),
                                    sampler: h.1.as_ref().map(|s| &s.heap),
                                },
                                None => heaps(h),
                            },
                            heap_access: HeapAccess {
                                all_stages: preps[k].heap_all_stages,
                                all_writes: preps[k].heap_all_writes,
                                ranges: &heap_ranges[preps[k].heap_ranges.0..preps[k].heap_ranges.1],
                            },
                            groups: *groups,
                            threads_per_group: pso.threads,
                            indirect: preps[k].indirect.as_ref().map(|(b, p)| (&**b, *p)),
                            count: preps[k].count.as_ref().map(|(b, p, i)| (&**b, *p, *i)),
                            barrier_before: cmd_barriers[k],
                        }
                    })
                    .collect(),
                _ => vec![],
            })
            .collect();

        #[cfg(target_os = "macos")]
        let ambient: Vec<_> = groups.iter().map(|group| {
            let Group::Ambient(k) = group else { return None };
            let Cmd::Ambient { request, root, sky } = cmds[*k] else { unreachable!() };
            let image = match sky {
                Some(sky) => sky.clone(),
                None => {
                    let Some(texture) = request.output.and_then(|at| self.ambient_image(root, at, true)) else {
                        super::ambient::warn_missing(request.stage);
                        return None;
                    };
                    texture
                }
            };
            let depth = request.depth.and_then(|at| self.ambient_image(root, at, false));
            Some(AmbientPass { stage: request.stage, image, depth, constants: request.constants, gather: true })
        }).collect();
        // `HEAP_COPIES`: the side-table copies' staged writes, declared before the passes that copy them.
        #[allow(clippy::type_complexity)]
        let mut side_writes: Vec<(Rc<Pages<B>>, Rc<Pages<B>>, Vec<(usize, usize, usize)>)> = Vec::new();
        let mut passes: Vec<Pass<'_, B>> = vec![];
        for (n, g) in groups.iter().enumerate() {
            let first = match g {
                #[cfg(target_os = "macos")]
                Group::Ambient(a) => *a,
                Group::Compute(a, _) | Group::Blit(a, _) | Group::Render(a, _) | Group::Clear(a) => *a,
            };
            if let Some(copies) = pre.get(first).filter(|c| !c.is_empty()) {
                passes.push(Pass::Blit(copies.iter().flat_map(|(t, to_depth)| t.copy(*to_depth)).collect()));
            }
            passes.push(match g {
                #[cfg(target_os = "macos")]
                Group::Ambient(_) => {
                    let Some(pass) = ambient[n].as_ref() else { continue };
                    Pass::Ambient(pass)
                }
                Group::Compute(..) => Pass::Compute(&compute[n]),
                Group::Blit(a, b) => Pass::Blit(
                    (*a..*b)
                        .map(|k| match cmds[k] {
                            Cmd::Copy { len, .. } => {
                                let p = &preps[k].blit;
                                BlitOp::Copy {
                                    src: (&*p[0].0, p[0].1),
                                    dst: (&*p[1].0, p[1].1),
                                    len: *len,
                                }
                            }
                            Cmd::Fill { len, value, .. } => {
                                let p = &preps[k].blit[0];
                                BlitOp::Fill {
                                    dst: (&*p.0, p.1),
                                    len: *len,
                                    value: *value,
                                }
                            }
                            Cmd::CopyTexture {
                                src,
                                src_mip,
                                src_slice,
                                src_origin,
                                size,
                                dst,
                                dst_mip,
                                dst_slice,
                                dst_origin,
                            } => BlitOp::CopyTexture {
                                src: &**src,
                                src_mip: *src_mip,
                                src_slice: *src_slice,
                                src_origin: *src_origin,
                                size: *size,
                                dst: &**dst,
                                dst_mip: *dst_mip,
                                dst_slice: *dst_slice,
                                dst_origin: *dst_origin,
                            },
                            Cmd::CopyBufferToTexture {
                                len,
                                row_pitch,
                                slice_pitch,
                                size,
                                dst,
                                dst_mip,
                                dst_slice,
                                dst_origin,
                                ..
                            } => {
                                let p = &preps[k].blit[0];
                                BlitOp::CopyBufferToTexture {
                                    src: (&*p.0, p.1),
                                    len: *len,
                                    row_pitch: *row_pitch,
                                    slice_pitch: *slice_pitch,
                                    size: *size,
                                    dst: &**dst,
                                    dst_mip: *dst_mip,
                                    dst_slice: *dst_slice,
                                    dst_origin: *dst_origin,
                                }
                            }
                            Cmd::CopyTextureToBuffer {
                                src,
                                src_mip,
                                src_slice,
                                src_origin,
                                size,
                                len,
                                row_pitch,
                                slice_pitch,
                                ..
                            } => {
                                let p = &preps[k].blit[0];
                                BlitOp::CopyTextureToBuffer {
                                    src: &**src,
                                    src_mip: *src_mip,
                                    src_slice: *src_slice,
                                    src_origin: *src_origin,
                                    size: *size,
                                    dst: (&*p.0, p.1),
                                    len: *len,
                                    row_pitch: *row_pitch,
                                    slice_pitch: *slice_pitch,
                                }
                            }
                            _ => unreachable!(),
                        })
                        .collect(),
                ),
                Group::Clear(k) => match cmds[*k] {
                    Cmd::Clear {
                        color: Some((target, color)),
                        rects: Some(rects),
                        ..
                    } => Pass::ClearColorRects {
                        target,
                        color: *color,
                        rects,
                    },
                    Cmd::Clear { color, depth, .. } => Pass::Render(RenderPass {
                        color: color
                            .iter()
                            .map(|(t, c)| ColorTarget {
                                texture: &**t,
                                clear: Some(*c),
                            })
                            .collect(),
                        depth: depth.as_ref().map(|(t, d, s)| DepthTarget {
                            texture: &**t,
                            clear: *d,
                            clear_stencil: *s,
                        }),
                        draws: vec![],
                        barrier_before: cmd_barriers[*k],
                    }),
                    _ => unreachable!(),
                },
                Group::Render(a, b) => {
                    let Cmd::Draw {
                        targets: Targets { color, depth },
                        ..
                    } = cmds[*a]
                    else {
                        unreachable!()
                    };
                    Pass::Render(RenderPass {
                        color: color
                            .iter()
                            .map(|t| ColorTarget {
                                texture: &**t,
                                clear: None,
                            })
                            .collect(),
                        depth: depth.as_ref().map(|t| DepthTarget {
                            texture: &**t,
                            clear: None,
                            clear_stencil: None,
                        }),
                        draws: (*a..*b)
                            .map(|k| {
                                let Cmd::Draw {
                                    pso,
                                    topology,
                                    heaps: h,
                                    state,
                                    call,
                                    ..
                                } = cmds[k]
                                else {
                                    unreachable!()
                                };
                                Draw {
                                    pipeline: &**pso,
                                    topology: *topology,
                                    state: *state,
                                    root: preps[k].root.clone(),
                                    fragment_root: preps[k].ps_root.clone(),
                                    object_root: None,
                                    heaps: match &preps[k].heap {
                                        Some(m) => Heaps {
                                            resource: Some(&m.heap),
                                            sampler: h.1.as_ref().map(|s| &s.heap),
                                        },
                                        None => heaps(h),
                                    },
                                    heap_access: HeapAccess {
                                        all_stages: preps[k].heap_all_stages,
                                        all_writes: preps[k].heap_all_writes,
                                        ranges: &heap_ranges[preps[k].heap_ranges.0..preps[k].heap_ranges.1],
                                    },
                                    resources: preps[k].bufs.iter().map(|b| &**b).collect(),
                                    vertex_buffers: preps[k]
                                        .vertex
                                        .iter()
                                        .map(|(slot, b, p)| (*slot, &**b, *p))
                                        .collect(),
                                    index_buffer: preps[k].index.as_ref().map(|(b, p)| (&**b, *p)),
                                    call: *call,
                                    indirect: preps[k].indirect.as_ref().map(|(b, p)| (&**b, *p)),
                                    count: preps[k].count.as_ref().map(|(b, p, i)| (&**b, *p, *i)),
                                }
                            })
                            .collect(),
                        barrier_before: cmd_barriers[*a],
                    })
                }
            });
        }
        self.passes.set(self.passes.get() + passes.len() as u64);
        #[cfg(target_os = "macos")]
        drop(build);
        #[cfg(target_os = "macos")]
        let _backend = Timer::new(Metric::Backend);
        let t_encode = t0.map(|_| std::time::Instant::now());
        let gpu_waits: Vec<(&B::Fence, u64)> = waits.iter().map(|(f, v)| (&***f, *v)).collect();
        #[cfg(target_os = "macos")]
        let texture_writes = super::textures::write_watch::GpuWrites::capture(&self.memory, &cmds);
        // LOCAL DIAG (BAREMETAL_DIAG_EARLY_UPLOADS): this submission's GPU copy destinations, pending until its work is done.
        #[cfg(target_os = "macos")]
        if diag_early_on() {
            let ranges: Vec<(u64, u64)> = cmds.iter().filter_map(|cmd| match cmd {
                Cmd::Copy { dst, len, .. } => Some((*dst, *dst + *len as u64)),
                _ => None,
            }).collect();
            if !ranges.is_empty() {
                DIAG_EARLY_NEXT.with(|n| n.borrow_mut().extend(ranges));
            }
        }
        // LOCAL DIAG (BAREMETAL_DIAG_TITLE_WRITES): copy/fill destinations are GPU-written title memory.
        if diag_tw_on() {
            for cmd in cmds.iter() {
                match cmd {
                    Cmd::Copy { dst, len, .. } | Cmd::Fill { dst, len, .. } => diag_tw_writable(*dst, *len as u64),
                    _ => {}
                }
            }
        }
        // LOCAL DIAG (not for commit, BAREMETAL_DIAG_HEAP_WRITERS=1): GPU copies or fills into descriptor memory.
        if diag_heap_writers_on() {
            for cmd in cmds.iter() {
                match cmd {
                    Cmd::Copy { dst, len, .. } => self.diag_heap_overlap(*dst, *len as u64, 0, 0, "copy dst", None, Some(true)),
                    Cmd::Fill { dst, len, .. } => self.diag_heap_overlap(*dst, *len as u64, 0, 0, "fill dst", None, Some(true)),
                    _ => {}
                }
            }
        }
        // LOCAL DIAG (not for commit, BAREMETAL_DIAG_ENCODE_WAIT_GPU=1): the split test's last part:
        // all preparation above runs as usual; the backend's encoding and commit (residency sets
        // included) start once the GPU has run everything before.
        #[cfg(target_os = "macos")]
        if env_set!("BAREMETAL_DIAG_ENCODE_WAIT_GPU") {
            let _ = baremetal_metal::gfx::wait_flights(std::time::Duration::from_secs(2));
        }
        // `HEAP_EAGER`: the records the title changed since they were last seen are mirrored before
        // this submission's queue copies are taken (the side tables here, the entries when the
        // backend encodes it), so the copies hold what the title wrote before it submitted.
        #[cfg(target_os = "macos")]
        // LOCAL DIAG (BAREMETAL_DIAG_EAGER_ALWAYS=1): also with HEAP_COPIES=0 (entries in place).
        if (baremetal_metal::gfx::heap_copies_on() || env_set!("BAREMETAL_DIAG_EAGER_ALWAYS")) && heap_eager_on() {
            self.mirror_changed_records();
        }
        // `HEAP_COPIES`: the side-table copies take this submission's writes first.
        self.update_side_copies(&mut side_writes)?;
        if !side_writes.is_empty() {
            let mut ops = Vec::new();
            for (staging, copy, ranges) in &side_writes {
                for &(from, to, len) in ranges {
                    // SAFETY: inside both buffers (staged above, the copy as long as its master).
                    let (src, dst) = unsafe { (staging.ptr().add(from).cast_const(), copy.ptr().add(to).cast_const()) };
                    ops.push(BlitOp::Copy { src: (&*staging.buf, src), dst: (&*copy.buf, dst), len });
                }
            }
            passes.insert(0, Pass::Blit(ops));
        }
        // LOCAL DIAG (BAREMETAL_DIAG_STALE=1): before every 30th submission goes to the backend (its queue
        // copies are taken there), the resource-heap entries whose title record changed since they were
        // mirrored: stale views the copy would hold.
        #[cfg(target_os = "macos")]
        if diag_stale_on() && self.submissions.get() % 30 == 0 {
            self.diag_stale_scan();
        }
        #[cfg(target_os = "macos")]
        let diag_mark = self.backend.work_mark(); // LOCAL DIAG
        let submitted = self.backend.submit_passes(
            queue,
            &PassSubmission {
                waits: &gpu_waits,
                passes: &passes,
                signals,
            },
        );
        // The side-table staging buffers go back once the work just committed (which reads them)
        // has finished ([`Self::staging_for`]).
        for staging in self.staged_now.take() {
            self.retire_staging(staging);
        }
        // LOCAL DIAG (BAREMETAL_DIAG_TITLE_WRITES): the sampled ranges wait for this submission's last
        // command buffer's completion handler.
        #[cfg(target_os = "macos")]
        if DIAG_TW_SAMPLE.with(std::cell::Cell::get) && let Some(after) = self.backend.work_mark() {
            let list = DIAG_TW_LIST.with(|l| std::mem::take(&mut *l.borrow_mut()));
            DIAG_TW_REG.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            DIAG_TW_RANGES.fetch_add(list.len() as u64, std::sync::atomic::Ordering::Relaxed);
            DIAG_TW_LAST_MARK.store(after, std::sync::atomic::Ordering::Relaxed);
            if !list.is_empty() {
                DIAG_TW.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(after, list);
            }
        }
        // LOCAL DIAG (BAREMETAL_DIAG_EARLY_UPLOADS): the copy destinations wait for this submission's mark.
        #[cfg(target_os = "macos")]
        if diag_early_on() && let Some(after) = self.backend.work_mark() {
            let ranges = DIAG_EARLY_NEXT.with(|n| std::mem::take(&mut *n.borrow_mut()));
            let mut p = DIAG_EARLY_PENDING.lock().unwrap_or_else(|e| e.into_inner());
            p.retain(|&(_, _, m)| !self.backend.work_done(m));
            p.extend(ranges.into_iter().map(|(a, b)| (a, b, after)));
        }
        // LOCAL DIAG (BAREMETAL_DIAG_READERS): this submission's work mark.
        #[cfg(target_os = "macos")]
        if diag_readers_on() && let Some(after) = self.backend.work_mark() {
            diag_note_submitted(self.submissions.get(), after);
        }
        // LOCAL DIAG: the sampled tables of this submission wait for its work to finish.
        #[cfg(target_os = "macos")]
        if diag_record_check_on() && let Some(after) = self.backend.work_mark() {
            let _ = diag_mark;
            DIAG_RECORDS.with(|d| {
                let mut d = d.borrow_mut();
                let tables = std::mem::take(&mut d.0);
                if !tables.is_empty() {
                    let n = d.2;
                    d.1.push_back((after, std::time::Instant::now(), n, tables));
                }
                d.2 += 1;
            });
        }
        #[cfg(target_os = "macos")]
        if submitted.is_ok() && !texture_writes.is_empty() && let Some(mark) = self.backend.work_mark() {
            self.texture_gpu_writes.borrow_mut().submitted(mark, texture_writes);
        }
        if let Some(t0) = t0 {
            let total = t0.elapsed();
            let submit = t_encode.map(|t| t.elapsed()).unwrap_or_default();
            let prep = total.checked_sub(submit).unwrap_or_default();
            tracing::info!("{}", submit_timing_line(lists.len(), cmds.len(), prep, submit));
        }
        // A refused submission must not lose its bottom-of-pipe value writes: another queue waits
        // on one of them with no other way to go on, and a lost write is the title's
        // `Unsignaled CrossQueueBarrier`, which kills it (#80).
        //
        // A command buffer that committed carries the refused passes' fills itself: the backend
        // re-encodes them as a blit pass of the same command buffer, in the GPU's order (after
        // the passes that ran, before the fence signals), so a queue the fence releases or a
        // value wait the CPU polls sees the writes only once this submission's earlier GPU passes
        // have run. Paying them here instead would let a waiting queue go on before those passes
        // ran, and a GPU fill that did run would then overwrite a newer value the title wrote.
        //
        // A submission that never committed lost every pass, and no GPU work of its is in
        // flight: its fills are paid on the CPU. They still come after the fence values the
        // submission waited for (#484): while one is not reached, the fills are held and paid by
        // [`Self::pay_held_fills`] once it is. A later lost submission behind held fills is held
        // too, so the fills keep their order. Pass `n` is group `n` below.
        if let Err(f) = &submitted
            && !f.committed
        {
            let mut fills = Vec::new();
            for group in &groups {
                let Group::Blit(a, b) = group else { continue };
                for cmd in &cmds[*a..*b] {
                    if let Cmd::Fill { dst, len, value } = cmd {
                        fills.push((*dst, *len, *value));
                    }
                }
            }
            if !fills.is_empty() {
                let paid = fills.len();
                self.held_fills.borrow_mut().push_back(HeldFills {
                    waits: waits.iter().map(|(f, v)| (Rc::clone(f), *v)).collect(),
                    fills,
                });
                let (_, left) = self.pay_held_fills();
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::warn!("native host pays a lost submission's value writes on the CPU (first time; each after at debug level)");
                });
                if left == 0 {
                    tracing::debug!("native host paid {paid} value writes of a submission that never committed on the CPU: {f}");
                } else {
                    tracing::debug!(
                        "native host holds {paid} value writes of a submission that never committed until its waits are reached ({left} submissions held): {f}"
                    );
                }
            }
        }
        submitted.map_err(|e| e.to_string())
    }

    /// Pays the held fills of submissions that never committed ([`Self::execute`]) whose waits
    /// are now reached, oldest first, and stops at the first whose waits are not. Returns how
    /// many submissions' fills it paid and how many are still held.
    pub fn pay_held_fills(&self) -> (usize, usize) {
        let mut held = self.held_fills.borrow_mut();
        let mut paid = 0;
        while let Some(front) = held.front() {
            if !front.waits.iter().all(|(f, v)| self.backend.completed(f) >= *v) {
                break;
            }
            let front = held.pop_front().expect("front exists");
            for &(dst, len, value) in &front.fills {
                match self.resolve_or_alias(dst, len as u64) {
                    Ok((_buffer, ptr)) => {
                        // SAFETY: the range lies inside title memory mapped now: it resolved.
                        unsafe { std::ptr::write_bytes(ptr as *mut u8, value, len) };
                        #[cfg(target_os = "macos")]
                        super::note_texture_write(dst as usize, len);
                    }
                    Err(e) => tracing::warn!("a held value write at {dst:#x} was dropped: {e}"),
                }
            }
            paid += 1;
        }
        if paid > 0 {
            std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
        }
        (paid, held.len())
    }

    /// Whether fills of a submission that never committed wait for a fence value.
    pub fn holds_fills(&self) -> bool {
        !self.held_fills.borrow().is_empty()
    }
}

/// What an unordered access clear writes ([`NativeHost::unordered_clear_target`]).
#[cfg(target_os = "macos")]
pub(crate) enum ClearTarget<B: GraphicsBackend> {
    /// The attachment and the host format a clear writes it in (`None`: not known, a texture
    /// the title did not describe).
    Texture(Rc<B::Texture>, Option<Format>),
    /// Clear through a scratch attachment and blit into this texture.
    StagedTexture(Rc<B::Texture>, Option<Format>),
    /// Title address and length.
    Buffer(u64, usize),
}

/// The host format of title texture `r`.
fn info_format(r: usize) -> Option<Format> {
    texture_info_of(r)?.desc().map(|d| d.format)
}

/// The title texture a view names (macOS only; the target trace's).
#[cfg(target_os = "macos")]
fn texture_info_of(r: usize) -> Option<super::textures::TextureInfo> {
    // A key that is no live resource object (a placed texture's, a released one) is not read.
    crate::resource::is_resource(r as crate::object::This).then(|| crate::resource::texture_info(r as crate::object::This)).flatten()
}

#[cfg(not(target_os = "macos"))]
fn texture_info_of(_: usize) -> Option<super::textures::TextureInfo> {
    None
}

/// The entries (`<slot>.<index>=<view>`) of `now` (at submission) that read otherwise than in
/// `note` (at recording), and those whose mirror is still not current (`:mir=`, see [`mirror_note`]). Only the mirror note
/// changing does not count: entries are mirrored when the work is submitted.
#[cfg(any(test, target_os = "macos"))]
fn changed_entries<'a>(note: &str, now: impl Iterator<Item = &'a String>) -> Vec<&'a String> {
    now.filter(|e| {
        e.contains(":mir=")
            || ![String::new(), ":mir=none".into(), ":mir=stale".into()].iter().any(|m| note.contains(&format!("\"{e}{m}\"")))
    })
    .collect()
}

/// The `BAREMETAL_SUBMIT_TIMING=1` line for one `ExecuteCommandLists` (#461): the submission's
/// CPU time from entry to commit, split into prep (page following and per-command preparation:
/// translation, descriptor remirror, memory syncs) and encode+commit.
fn submit_timing_line(
    lists: usize,
    cmds: usize,
    prep: std::time::Duration,
    submit: std::time::Duration,
) -> String {
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
    format!(
        "submit timing: lists={lists} cmds={cmds} prep={:.1}ms encode_commit={:.1}ms total={:.1}ms",
        ms(prep),
        ms(submit),
        ms(prep + submit)
    )
}

#[test]
fn submit_timing_line_splits_prep_from_encode_commit() {
    use std::time::Duration;
    assert_eq!(
        submit_timing_line(2, 17, Duration::from_micros(1500), Duration::from_micros(300)),
        "submit timing: lists=2 cmds=17 prep=1.5ms encode_commit=0.3ms total=1.8ms"
    );
    assert_eq!(
        submit_timing_line(0, 0, Duration::ZERO, Duration::ZERO),
        "submit timing: lists=0 cmds=0 prep=0.0ms encode_commit=0.0ms total=0.0ms"
    );
}

#[test]
fn an_entry_rewritten_after_recording_is_listed_at_submit() {
    let note = r#"kind=draw rd=["1.29=0x10:f54:240x135@0xa0", "1.30=null:f34:dim4"] wr=[]"#;
    let now = ["1.29=0x10:f54:240x135@0xa0".to_owned(), "1.30=0x20:f34:1280x720@0xb0".to_owned()];
    assert_eq!(changed_entries(note, now.iter()), [&now[1]]);
    // A prefix of an entry is not that entry.
    assert_eq!(changed_entries(r#"rd=["1.3=0x2"]"#, ["1.3=0x".to_owned()].iter()).len(), 1);
    // Mirrored at submission as recorded: not listed. Still not current after it: listed.
    let note = r#"rd=["1.2=0x10:f28:64x64@0xa0:mir=none"]"#;
    assert!(changed_entries(note, ["1.2=0x10:f28:64x64@0xa0".to_owned()].iter()).is_empty());
    assert_eq!(changed_entries(note, ["1.2=0x10:f28:64x64@0xa0:mir=stale".to_owned()].iter()).len(), 1);
}

/// The pass trace's note on a table entry's mirror: `:mir=none` when the host never mirrored it,
/// `:mir=stale` when it mirrored another record than title memory holds now, nothing when they
/// agree or title memory cannot be read.
#[cfg(any(test, target_os = "macos"))]
fn mirror_note(mirrored: Option<[u8; 12]>, now: Option<[u8; 12]>) -> Option<&'static str> {
    match (mirrored, now?) {
        (None, _) => Some(":mir=none"),
        (Some(m), n) if m != n => Some(":mir=stale"),
        _ => None,
    }
}


/// Entries of a dispatch's tables the pass trace lists at most (`compute_pass_limits`).
#[cfg(any(test, target_os = "macos"))]
pub(super) const PASS_TABLE_CAP: usize = 4096;
/// Entries of a dispatch's tables past which the pass trace lists only views the shader can write.
#[cfg(any(test, target_os = "macos"))]
pub(super) const PASS_READS_LISTED: usize = 24;

/// What the pass trace lists of a dispatch's tables: every entry its shader declares
/// (`Binding::table_entries`), up to `PASS_TABLE_CAP` a table. Empty without a binding, which
/// lists 24 of each table as before (`listed_entries`).
#[cfg(any(test, target_os = "macos"))]
pub(super) fn compute_pass_limits(binding: Option<&Binding>) -> Vec<(u8, usize)> {
    binding.map(|b| b.table_entries.iter().map(|&(s, n)| (s, n.min(PASS_TABLE_CAP))).collect()).unwrap_or_default()
}

/// How many entries of the table at root `slot` the pass trace lists: the most `limits` gives that
/// slot, none for a slot it does not name, 24 when it names none.
#[cfg(any(test, target_os = "macos"))]
fn listed_entries(limits: &[(u8, usize)], slot: usize) -> usize {
    limits.iter().filter(|(s, _)| *s as usize == slot).map(|(_, n)| *n).max().unwrap_or(if limits.is_empty() { 24 } else { 0 })
}

/// Whether the pass trace lists entry `k` when the shader only reads it: below `reads_past`.
#[cfg(any(test, target_os = "macos"))]
fn listed_read(k: u64, reads_past: usize) -> bool {
    k < reads_past as u64
}

#[cfg(test)]
#[test]
fn a_dispatch_lists_every_table_entry_its_shader_declares_and_only_writes_past_24() {
    // Before, a dispatch listed 24 entries of each table: a view at entry 81 never showed.
    let b = Binding { table_entries: vec![(0, 179), (1, 9), (2, 1 << 20)], ..Binding::default() };
    let limits = compute_pass_limits(Some(&b));
    assert_eq!(listed_entries(&limits, 0), 179);
    assert_eq!(listed_entries(&limits, 1), 9);
    assert_eq!(listed_entries(&limits, 2), PASS_TABLE_CAP, "an unbounded range is capped, so the window does not stall");
    assert_eq!(listed_entries(&limits, 3), 0, "a table the shader declares nothing of");
    assert_eq!(listed_entries(&compute_pass_limits(None), 0), 24);
    assert!(listed_read(23, PASS_READS_LISTED));
    assert!(!listed_read(24, PASS_READS_LISTED), "past 24 only views the shader can write");
    assert!(listed_read(1 << 30, usize::MAX), "draws list reads as far as their limits go");
}

/// Whether the pass trace notes the mirror of entry `k` of the table at root `slot`: only entries
/// a submission mirrors (`NativeHost::table_span`, at least `floor`) are.
#[cfg(any(test, target_os = "macos"))]
fn mirror_noted(k: u64, slot: usize, binding: Option<&Binding>, floor: usize) -> bool {
    k < table_check_count(slot, binding, floor) as u64
}

#[cfg(test)]
#[test]
fn a_mirror_note_covers_only_the_entries_a_submission_mirrors() {
    assert!(mirror_noted(15, 0, None, 16));
    assert!(!mirror_noted(16, 0, None, 16), "a dispatch's entries 16..23 are listed but never mirrored");
    let b = Binding { table_entries: vec![(1, 20)], ..Binding::default() };
    assert!(mirror_noted(19, 1, Some(&b), 16));
    assert!(!mirror_noted(20, 1, Some(&b), 16));
    assert!(!mirror_noted(16, 0, Some(&b), 16), "another slot's range does not widen this one");
}

#[cfg(test)]
#[test]
fn a_mirror_note_names_entries_never_mirrored_or_mirrored_from_another_record() {
    let (a, b) = ([1u8; 12], [2u8; 12]);
    assert_eq!(mirror_note(None, Some(a)), Some(":mir=none"));
    assert_eq!(mirror_note(Some(a), Some(b)), Some(":mir=stale"));
    assert_eq!(mirror_note(Some(a), Some(a)), None);
    assert_eq!(mirror_note(Some(a), None), None);
}

/// The pass trace's name for a shader-resource view the host has no texture for: a buffer the host
/// knows (`<key>:buf`), a null resource with its view description's format and dimension
/// (`null:f<format>:dim<dimension>`, read as zeros), or anything else (`<key>:untracked`).
#[cfg(any(test, target_os = "macos"))]
fn untextured_srv(r: usize, buffer: bool, desc: Option<[u32; 10]>) -> String {
    match (r, desc) {
        (0, Some(d)) => format!("null:f{}:dim{}", d[0], d[1]),
        (0, None) => "null".into(),
        _ if buffer => format!("{r:#x}:buf"),
        _ => format!("{r:#x}:untracked"),
    }
}

#[cfg(target_os = "macos")]
#[test]
fn compatible_placed_srv_survives_until_its_replacement_is_registered() {
    let mut host = NativeHost::new(baremetal_metal::metal::Metal::new().unwrap());
    host.keep_placed_srv = true;
    let mut slot = [0u32; 8];
    let at = slot.as_mut_ptr() as u64;
    let heap = host.heap(HeapKind::Resource, at, 1).unwrap();
    let mut words = [0u32; 14];
    (words[0], words[8]) = (3, 28);
    let view = |address: u64, unordered| {
        let mut words = words;
        words[1] = address as u32;
        let mut d = [0u32; 16];
        (d[0], d[1], d[5], d[10], d[11]) = (28, 4, 1, address as u32, (address >> 32) as u32);
        if unordered {
            crate::descriptor::create_placed_uav(std::ptr::null(), &words, &d, at);
        } else {
            crate::descriptor::create_placed_srv(std::ptr::null(), &words, &d, at);
        }
        super::textures::placed_key(address, &words)
    };
    let texture = Rc::new(host.backend.create_texture(&TextureDesc::d2(Format::Rgba8Unorm, 16, 16)).unwrap());
    let old = view(0x40_0000, false);
    host.register_texture(old, &texture);
    assert!(host.mirror(at).unwrap());
    let next = view(0x50_0000, false);
    host.register_texture(next, &texture);
    host.evict_texture(next);
    assert!(!host.mirror(at).unwrap());
    assert_eq!(heap.shown(0), Some(old));
    assert_eq!(host.take_wanted(), [next]);

    // An unordered view cannot keep a read-only view in the slot.
    view(0x50_0000, true);
    assert!(!host.mirror(at).unwrap());
    assert_eq!(heap.shown(0), None);
    view(0x50_0000, false);
    host.register_texture(next, &texture);
    assert!(host.mirror(at).unwrap());
    assert_eq!(heap.shown(0), Some(next));
}

#[test]
fn the_pass_trace_names_views_without_a_texture_by_kind() {
    assert_eq!(untextured_srv(0, false, Some([34, 4, 0, 0, 0, 0, 0, 0, 0, 0])), "null:f34:dim4");
    assert_eq!(untextured_srv(0, false, None), "null");
    assert_eq!(untextured_srv(0x1000, true, None), "0x1000:buf");
    assert_eq!(untextured_srv(0x1000, false, None), "0x1000:untracked");
}

#[cfg(target_os = "macos")]
fn placed_info_of(address: u64, res: &[u32; 14]) -> Option<super::textures::TextureInfo> {
    crate::resource::placed_info(address, res)
}

#[cfg(not(target_os = "macos"))]
fn placed_info_of(_: u64, _: &[u32; 14]) -> Option<super::textures::TextureInfo> {
    None
}

/// Entries of a bound table at root `slot` to check for plain-store updates at submission:
/// at least `floor`, extended to cover any higher table entry declared or read by the bound
/// shader(s).
/// `BAREMETAL_TRACE_HEAP_SET=<frames>`: report what the heaps keep resident that no bound table has
/// named for that many frames (diagnostics; [`NativeHost::heap_set_report`]).
pub(crate) fn heap_set_trace() -> Option<u32> {
    static N: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("BAREMETAL_TRACE_HEAP_SET").ok().and_then(|v| v.trim().parse().ok()).filter(|&n| n > 0))
}

/// The entries of the table at root `slot` the shader's metadata declares (its own or its pixel
/// stage's, the larger), if it declares that table at all.
fn table_declared_count(slot: usize, binding: Option<&Binding>) -> Option<usize> {
    let slot = u8::try_from(slot).ok()?;
    let b = binding?;
    std::iter::once(b)
        .chain(b.ps.as_deref())
        .flat_map(|b| b.table_entries.iter())
        .filter(|&&(s, _)| s == slot)
        .map(|&(_, n)| n)
        .max()
}

fn table_check_count(slot: usize, binding: Option<&Binding>, floor: usize) -> usize {
    let mut count = floor;
    let Ok(slot) = u8::try_from(slot) else {
        return count;
    };
    let mut scan = |b: &Binding| {
        for &(s, n) in &b.table_entries {
            if s == slot {
                count = count.max(n);
            }
        }
    };
    if let Some(b) = binding {
        scan(b);
        if let Some(ps) = &b.ps {
            scan(ps);
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_check_count_uses_shader_metadata_above_default() {
        assert_eq!(table_check_count(0, None, 16), 16);
        let vs = Binding {
            table_entries: vec![(0, 4), (2, 24)],
            ps: Some(Rc::new(Binding {
                table_entries: vec![(2, 30), (3, 19)],
                ..Binding::default()
            })),
            ..Binding::default()
        };
        assert_eq!(table_check_count(0, Some(&vs), 16), 16);
        assert_eq!(table_check_count(1, Some(&vs), 16), 16);
        assert_eq!(table_check_count(2, Some(&vs), 16), 30);
        assert_eq!(table_check_count(3, Some(&vs), 16), 19);
    }

    /// The mappings are read from the pool table once per generation, not at every root view.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_mapping_list_is_read_again_only_when_the_pool_table_changes() {
        use super::super::memory::{PoolInfo, PoolObserver};
        let h = NativeHost::new(super::super::vertex_tests::Capture::default());
        let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 0x10_0000, memory_entry: None };
        h.memory().mapped(0x7000_0000, 0x1_0000, &pool, 0);
        let (g, a) = h.mapping_list();
        let (_, b) = h.mapping_list();
        assert!(Rc::ptr_eq(&a, &b));
        h.memory().mapped(0x7001_0000, 0x1_0000, &pool, 0x1_0000);
        let (g2, c) = h.mapping_list();
        assert!(g2 != g && c.len() == 2);
    }

    #[test]
    fn root_view_looks_up_pool_table_without_rebuilding_mapping_list() {
        use super::super::memory::{PoolInfo, PoolObserver};
        let h = NativeHost::new(super::super::vertex_tests::Capture::default());
        let heap = h.heap(HeapKind::Resource, 0x1000, 8).unwrap();
        let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 0x10_0000, memory_entry: None };
        h.memory().mapped(0x7000_0000, 0x1_0000, &pool, 0x2000);

        let (view, offset) = h.root_view(&heap, 0x7000_0180);
        assert_eq!((view, offset), (addr::pair_index(8, 1), 0x2180));
        assert!(h.maps.borrow().is_none(), "root_view should not snapshot all mappings");

        // Streaming maps another tile and bumps generation; root_view still avoids mapping_list().
        h.memory().mapped(0x7002_0000, 0x1_0000, &pool, 0x4000);
        assert_eq!(h.root_view(&heap, 0x7002_0040), (addr::pair_index(8, 1), 0x4040));
        assert_eq!(h.root_view(&heap, 0x7001_5000), (addr::pair_index(8, 0), 0));
        assert!(h.maps.borrow().is_none());
    }

    /// The user-data block is written in place, word for word what the scratch-vector form gave,
    /// and a root view's SRV, UAV and offset dwords share one pair lookup.
    #[test]
    fn translated_args_write_user_data_in_place_with_one_lookup_per_root_view() {
        use super::super::memory::{PoolInfo, PoolObserver};
        use baremetal_shader::emit::{DISPATCH_THREADS, QUAD_SAMPLE_MASK, ROOT_SRV_VIEW, ROOT_UAV_VIEW, ROOT_VIEW_OFFSET, UserData};
        use baremetal_shader::RootType;
        let h = NativeHost::new(super::super::vertex_tests::Capture::default());
        let heap = h.heap(HeapKind::Resource, 0x1000, 8).unwrap();
        let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 0x10_0000, memory_entry: None };
        h.memory().mapped(0x7000_0000, 0x1_0000, &pool, 0x2000);
        let root = vec![Some(Root::View(0x7000_0180)), Some(Root::Constants(vec![7, 8]))];
        let ud = |index, slot, root, dword| UserData { index, slot, root, dword };
        let b = Binding {
            dwords: 9,
            user_data: vec![
                ud(0, 1, RootType::Constants, 1),
                ud(1, 0, RootType::Descriptor, ROOT_SRV_VIEW),
                ud(2, 0, RootType::Descriptor, ROOT_UAV_VIEW),
                ud(3, 0, RootType::Descriptor, ROOT_VIEW_OFFSET),
                ud(4, QUAD_SAMPLE_MASK, RootType::Constants, 0),
                ud(5, 0, RootType::Descriptor, 0),
                ud(6, 0, RootType::Descriptor, 1),
                ud(7, DISPATCH_THREADS, RootType::Constants, 1),
                ud(8, baremetal_shader::emit::FRAME_SECONDS, RootType::Constants, 0),
            ],
            ..Binding::default()
        };
        let mut p = Prep {
            root: RootArgs::default(),
            ps_root: None,
            bufs: vec![],
            vertex: vec![],
            index: None,
            blit: vec![],
            indirect: None,
            count: None,
            heap: None,
            heap_all_stages: 0,
            heap_all_writes: false,
            heap_ranges: (0, 0),
        };
        ROOT_VIEWS.with(|n| n.set(0));
        h.translated_args(&root, &b, Some(&heap), [4, 5, 6], Some(0b1010), &mut p, super::super::recorded_root::Replay::Legacy).unwrap();
        assert_eq!(ROOT_VIEWS.with(Cell::get), 1, "one pair lookup for the root view's three dwords");
        let view = addr::pair_index(8, 1);
        let want = RootArgs::default().constants(&[8, view, view + 1, 0x2180, 0b1010, 0x7000_0180, 0, 5, super::super::exposure::step_bits()]);
        assert_eq!(p.root.0, want.0);

        use super::super::recorded_root::{Input, Replay, Stage};
        let stage = Stage::capture(
            b.dwords, &b.user_data,
            &|slot| root.get(usize::from(slot))?.as_ref().map(Input::from_root),
            [4, 5, 6], Some(0b1010),
        ).unwrap();
        h.memory().mapped(0x7000_0000, 0x1_0000, &pool, 0x5000);
        p.root = RootArgs::default();
        ROOT_VIEWS.with(|n| n.set(0));
        h.translated_args(
            &root, &b, Some(&heap), [4, 5, 6], Some(0b1010), &mut p, Replay::Recorded(&stage),
        ).unwrap();
        assert_eq!(ROOT_VIEWS.with(Cell::get), 1);
        let mut want = want;
        want.set_dword(0, 3, 0x5180);
        assert_eq!(p.root.0, want.0);
    }

    /// `BAREMETAL_ARGS_MEMO`: a second command binding the same root view reuses what the first
    /// resolved; another address, or a change of the pool table, resolves again.
    #[test]
    fn args_memo_reuses_a_root_view_until_its_inputs_change() {
        use super::super::memory::{PoolInfo, PoolObserver};
        use baremetal_shader::emit::{ROOT_SRV_VIEW, UserData};
        use baremetal_shader::RootType;
        let mut h = NativeHost::new(crate::native::host::mirror_tests::Recording::default());
        h.args_memo_on = true;
        let heap = h.heap(HeapKind::Resource, 0x1000, 8).unwrap();
        let mem = vec![0u8; 0x2_0000].into_boxed_slice();
        let pool = PoolInfo { id: 1, base: mem.as_ptr() as usize, len: mem.len(), memory_entry: None };
        h.memory().mapped(0x7000_0000, 0x1_0000, &pool, 0x2000);
        let b = Binding {
            dwords: 4,
            user_data: vec![UserData { index: 0, slot: 0, root: RootType::Descriptor, dword: ROOT_SRV_VIEW }],
            views: vec![(0, super::super::list::View::Cbv)],
            ..Binding::default()
        };
        let run = |a: u64| {
            let mut p = Prep {
                root: RootArgs::default(),
                ps_root: None,
                bufs: vec![],
                vertex: vec![],
                index: None,
                blit: vec![],
                indirect: None,
                count: None,
                heap: None,
                heap_all_stages: 0,
                heap_all_writes: false,
                heap_ranges: (0, 0),
            };
            ROOT_VIEWS.with(|n| n.set(0));
            h.translated_args(&[Some(Root::View(a))], &b, Some(&heap), [1; 3], None, &mut p, super::super::recorded_root::Replay::Legacy).unwrap();
            (ROOT_VIEWS.with(Cell::get), p.root.0.clone())
        };
        let (first, args) = run(0x7000_0180);
        assert_eq!(first, 1);
        assert_eq!(run(0x7000_0180), (0, args.clone()), "the same root view is not looked up again");
        assert_eq!(run(0x7000_0240).0, 1, "another address is");
        h.memory().mapped(0x7002_0000, 0x1_0000, &pool, 0x1_0000);
        assert_eq!(run(0x7000_0180), (1, args), "a change of the pool table is looked up again");
    }

    #[test]
    fn a_pool_view_resolves_without_rebuilding_the_mapping_list() {
        use super::super::memory::{PoolInfo, PoolObserver};
        let h = NativeHost::new(super::super::vertex_tests::Capture::default());
        let mem = vec![0u8; 0x2_0000].into_boxed_slice();
        let base = mem.as_ptr() as usize;
        let pool = PoolInfo { id: 1, base, len: mem.len(), memory_entry: None };
        h.memory().mapped(0x7000_0000, 0x1_0000, &pool, 0x2000);

        let (_, ptr, _) = h.resolve_pool_followed(0x7000_0180, 16).unwrap().expect("mapped");
        assert_eq!(ptr as usize, base + 0x2180);
        assert!(h.maps.borrow().is_none(), "a resolve should not snapshot all mappings");

        // Streaming maps another range and changes the generation: the next resolve finds it,
        // still without a snapshot, and an address in neither range resolves to nothing.
        h.memory().mapped(0x7002_0000, 0x1_0000, &pool, 0x1_0000);
        let (_, ptr, _) = h.resolve_pool_followed(0x7002_0040, 16).unwrap().expect("mapped");
        assert_eq!(ptr as usize, base + 0x1_0040);
        assert!(h.resolve_pool_followed(0x7001_5000, 16).unwrap().is_none());
        // A view running past its mapping goes to the multi-mapping resolver.
        assert!(h.resolve_pool_followed(0x7000_fff8, 16).unwrap().is_none());
        assert!(h.maps.borrow().is_none());
    }
}

/// `HEAP_EAGER`: entries a region of [`NativeHost::mirror_changed_records`]'s reads holds.
#[cfg(target_os = "macos")]
const EAGER_REGION: usize = 512;
/// `HEAP_EAGER`: submissions a region that changed stays read at every submission.
#[cfg(target_os = "macos")]
const EAGER_HOT: u64 = 600;
/// `HEAP_EAGER`: submissions between reads of every region.
#[cfg(target_os = "macos")]
const EAGER_FULL: u64 = 60;

/// `HEAP_EAGER`: a title resource heap's records as [`NativeHost::mirror_changed_records`] last saw
/// them, the submission each region last changed at, and the last read of every region.
#[cfg(target_os = "macos")]
struct EagerHeap {
    records: Vec<[u8; 12]>,
    changed_at: Vec<Option<u64>>,
    full_at: Option<u64>,
    /// Changed records the last pass could not mirror, tried again at the next, with the passes they
    /// have left.
    retry: Vec<(usize, u32)>,
}

/// [`NativeHost::view_buffer`] from a map of the registered resources the caller borrowed (a
/// parallel bake scan's worker must not borrow the host's cells). Plain data: no `Rc` is touched.
pub(crate) fn buffer_of_view<T>(view: &crate::descriptor::View, resources: &HashMap<usize, Res<T>>) -> Option<(u64, u32)> {
    match decode(view, resources)? {
        Decoded::Buffer { addr, size } if addr != 0 && size != 0 => Some((addr, size)),
        _ => None,
    }
}

/// `HEAP_EAGER`: at most this many records a pass could not mirror are kept for the next.
#[cfg(target_os = "macos")]
const EAGER_RETRY: usize = 16384;
/// `HEAP_EAGER`: passes a record that could not be mirrored is tried again at (then the tables have it).
#[cfg(target_os = "macos")]
const EAGER_RETRY_PASSES: u32 = 30;

#[cfg(target_os = "macos")]
impl EagerHeap {
    fn new(count: usize) -> Self {
        Self { records: vec![[0; 12]; count], changed_at: vec![None; count.div_ceil(EAGER_REGION)], full_at: None, retry: Vec::new() }
    }
}

/// `PLACED_NAMED` (on unless 0): a placed view an entry names that the host never made is made at
/// the next sync ([`NativeHost::take_unmade_placed`]).
fn placed_named_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::PLACED_NAMED.on())
}

/// `HEAP_EAGER` (on unless 0).
#[cfg(target_os = "macos")]
fn heap_eager_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::HEAP_EAGER.on())
}

/// `HEAP_EAGER_ENTRIES` (default 262,144): the entries, from a heap's start, `HEAP_EAGER` keeps current.
#[cfg(target_os = "macos")]
fn heap_eager_entries() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| baremetal_core::switches::HEAP_EAGER_ENTRIES.var().ok().and_then(|v| v.parse().ok()).unwrap_or(1 << 18))
}

/// `HEAP_LIVE_RANGE`: the byte ranges of side table `which` that hold entries `first..end`: for 0
/// the view strides and, `HEAP_VIEWS` words on, the image words (a word each); for 1 the view
/// addresses (32 bytes each).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn side_live_ranges(which: usize, first: usize, end: usize) -> Vec<(usize, usize)> {
    if which == 0 {
        let views = baremetal_shader::emit::HEAP_VIEWS as usize;
        vec![(4 * first, 4 * end), (4 * (views + first), 4 * (views + end))]
    } else {
        vec![(32 * first, 32 * end)]
    }
}

#[cfg(all(test, target_os = "macos"))]
#[path = "mirror_tests.rs"]
pub(super) mod mirror_tests;

/// `BAREMETAL_MIRROR_RANGES=1` (off by default): mirror stamps keep the title memory their decode
/// read and are revalidated by it ([`MirrorStamp`]'s `range`).
fn mirror_ranges() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("BAREMETAL_MIRROR_RANGES").as_deref() == Ok("1"))
}

// LOCAL DIAG (not for commit): the black-pop study. Why the last `mirror_record` on this thread put
// its entry off (0 none or another path, 1 placed SRV deferred, 2 record not a view, 3 resource not
// known, 4 texture not made), and per second the bound-table entries left showing their old view.
thread_local! {
    static PUT_OFF_WHY: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

fn put_off_why(why: u8) {
    PUT_OFF_WHY.with(|c| c.set(why));
}

fn note_put_off(shows_other: bool) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    // Off unless asked (`BAREMETAL_DIAG_PUT_OFF=1`): a global lock and a clock read per entry left
    // as it was cost ~0.5% of the host thread in a world frame.
    if !env_set!("BAREMETAL_DIAG_PUT_OFF") {
        PUT_OFF_WHY.with(|c| c.set(0));
        return;
    }
    static COUNTS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let why = PUT_OFF_WHY.with(|c| c.replace(0)).min(4) as usize;
    COUNTS[why * 2 + usize::from(shows_other)].fetch_add(1, Relaxed);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(1)) {
        *last = Some(std::time::Instant::now());
        let c: Vec<u64> = COUNTS.iter().map(|a| a.swap(0, Relaxed)).collect();
        tracing::warn!(
            other_path = format!("{}/{}", c[0], c[1]), placed_deferred = format!("{}/{}", c[2], c[3]),
            not_a_view = format!("{}/{}", c[4], c[5]), resource_unknown = format!("{}/{}", c[6], c[7]),
            texture_not_made = format!("{}/{}", c[8], c[9]),
            "DIAG_PUT_OFF: bound-table entries left as they were since the last line (showing nothing/showing another view)"
        );
    }
}

// LOCAL DIAG (not for commit, `BAREMETAL_DIAG_RECORD_CHECK=1`): the black-pop study. Bound descriptor
// tables sampled at preparation (one in 8, at most 2,000 a second), with their records as mirrored;
// once the submission's work has finished, the records are read again (safely) and compared: a
// change means the title's records were written after the host mirrored them and before or while
// the GPU ran the work that read them. Per second: tables checked, tables changed, records changed,
// and the first 20 changed records in full.
thread_local! {
    #[allow(clippy::type_complexity)]
    static DIAG_RECORDS: std::cell::RefCell<(
        Vec<(u64, usize, usize, Vec<u8>)>,
        std::collections::VecDeque<(u64, std::time::Instant, u64, Vec<(u64, usize, usize, Vec<u8>)>)>,
        u64,
    )> = const { std::cell::RefCell::new((Vec::new(), std::collections::VecDeque::new(), 0)) };
}

fn diag_record_check_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BAREMETAL_DIAG_RECORD_CHECK").is_some())
}

fn diag_record_sample() -> bool {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static N: AtomicU64 = AtomicU64::new(0);
    static BUDGET: std::sync::Mutex<(Option<std::time::Instant>, u64)> = std::sync::Mutex::new((None, 0));
    if N.fetch_add(1, Relaxed) % 8 != 0 {
        return false;
    }
    let mut b = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
    if b.0.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(1)) {
        *b = (Some(std::time::Instant::now()), 0);
    }
    b.1 += 1;
    b.1 <= 2000
}

fn diag_records_check(done: impl Fn(u64) -> bool) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static TABLES: AtomicU64 = AtomicU64::new(0);
    static CHANGED: AtomicU64 = AtomicU64::new(0);
    static RECORDS: AtomicU64 = AtomicU64::new(0);
    static UNREAD: AtomicU64 = AtomicU64::new(0);
    static SHOWN: AtomicU64 = AtomicU64::new(0);
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let ready: Vec<_> = DIAG_RECORDS.with(|d| {
        let mut d = d.borrow_mut();
        let now_n = d.2;
        let mut out = Vec::new();
        while d.1.front().is_some_and(|(mark, ..)| done(*mark)) {
            let (_, at, n, tables) = d.1.pop_front().expect("front");
            out.push((at, now_n.saturating_sub(n), tables));
        }
        out
    });
    for (made, later, tables) in ready {
        for (start, first, step, bytes) in tables {
            TABLES.fetch_add(1, Relaxed);
            let n = bytes.len() / 12;
            let mut now = vec![0u8; 12];
            let mut changed = 0u64;
            for i in 0..n {
                let handle = start + ((first + i) * step) as u64;
                if !super::safe_read(handle as *const u8, &mut now) {
                    UNREAD.fetch_add(1, Relaxed);
                    break;
                }
                if now[..] != bytes[i * 12..i * 12 + 12] {
                    changed += 1;
                    if SHOWN.fetch_add(1, Relaxed) < 20 {
                        tracing::warn!(
                            heap = format!("{start:#x}"), index = first + i, table_first = first, table_len = n,
                            old = format!("{:02x?}", &bytes[i * 12..i * 12 + 12]), new = format!("{now:02x?}"),
                            age_ms = made.elapsed().as_millis() as u64, submissions_later = later,
                            "DIAG_RECORD_CHECK: a record changed between mirroring and the end of the work that read it"
                        );
                    }
                }
            }
            if changed > 0 {
                CHANGED.fetch_add(1, Relaxed);
                RECORDS.fetch_add(changed, Relaxed);
            }
        }
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(1)) {
        *last = Some(std::time::Instant::now());
        tracing::warn!(
            tables = TABLES.swap(0, Relaxed), tables_changed = CHANGED.swap(0, Relaxed),
            records_changed = RECORDS.swap(0, Relaxed), unreadable = UNREAD.swap(0, Relaxed),
            "DIAG_RECORD_CHECK: sampled bound tables compared since the last line"
        );
    }
}

/// LOCAL DIAG (not for commit): `BAREMETAL_DIAG_HEAP_WRITERS=1`.
fn diag_heap_writers_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BAREMETAL_DIAG_HEAP_WRITERS").is_some())
}

// LOCAL DIAG (not for commit, `BAREMETAL_DIAG_READERS=1`): which programs still read, on the GPU, the
// bound-table entries a later draw's preparation rewrites with a changed title record. Per slot: the
// submission and program that last bound it through a table; per submission: its work mark.
fn diag_readers_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BAREMETAL_DIAG_READERS").is_some())
}

thread_local! {
    static DIAG_READ_TABLES: std::cell::RefCell<Vec<(u64, usize, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
    #[allow(clippy::type_complexity)]
    static DIAG_SLOT_READERS: std::cell::RefCell<std::collections::HashMap<u64, (Vec<u32>, Vec<u16>)>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    #[allow(clippy::type_complexity)]
    static DIAG_PROGRAMS: std::cell::RefCell<(Vec<String>, std::collections::HashMap<String, u16>)> =
        std::cell::RefCell::new((vec!["(none)".to_string()], std::collections::HashMap::new()));
    static DIAG_SUBMITTED: std::cell::RefCell<std::collections::VecDeque<(u64, u64)>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    #[allow(clippy::type_complexity)]
    static DIAG_PAIRS: std::cell::RefCell<(std::collections::HashMap<(u16, u16), u64>, u64, u64, Option<std::time::Instant>)> =
        std::cell::RefCell::new((std::collections::HashMap::new(), 0, 0, None));
}

fn diag_program_id(name: &str) -> u16 {
    DIAG_PROGRAMS.with(|p| {
        let mut p = p.borrow_mut();
        if let Some(&id) = p.1.get(name) {
            return id;
        }
        let id = p.0.len().min(u16::MAX as usize) as u16;
        p.0.push(name.to_string());
        p.1.insert(name.to_string(), id);
        id
    })
}

fn diag_note_submitted(seq: u64, mark: u64) {
    DIAG_SUBMITTED.with(|d| {
        let mut d = d.borrow_mut();
        d.push_back((seq, mark));
        while d.len() > 4096 {
            d.pop_front();
        }
    });
}

fn diag_mark_table(start: u64, count: usize, at: usize, end: usize, seq: u64, program: &str) {
    let id = diag_program_id(program);
    DIAG_SLOT_READERS.with(|r| {
        let mut r = r.borrow_mut();
        let (seqs, progs) = r.entry(start).or_insert_with(|| (Vec::new(), Vec::new()));
        if seqs.len() < count {
            seqs.resize(count, 0);
            progs.resize(count, 0);
        }
        let end = end.min(count);
        if at < end {
            seqs[at..end].fill(seq as u32);
            progs[at..end].fill(id);
        }
    });
}

fn diag_readers_wait() -> bool {
    static WAIT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WAIT.get_or_init(|| std::env::var("BAREMETAL_DIAG_READERS").as_deref() == Ok("wait"))
}

fn diag_reader_hazard(start: u64, index: usize, writer: &str, seq: u64, done: impl Fn(u64) -> bool) {
    let start_heap = start;
    let reader = DIAG_SLOT_READERS.with(|r| {
        r.borrow().get(&start).and_then(|(s, p)| s.get(index).map(|&q| (q, p[index])))
    });
    let Some((rseq, rprog)) = reader else { return };
    if rseq == 0 {
        return;
    }
    let wid = diag_program_id(writer);
    DIAG_PAIRS.with(|d| {
        let mut d = d.borrow_mut();
        if u64::from(rseq) == seq {
            d.2 += 1; // the same submission bound it earlier
        } else {
            let mark = DIAG_SUBMITTED.with(|s| s.borrow().iter().rev().find(|(q, _)| *q == u64::from(rseq)).map(|x| x.1));
            if let Some(m) = mark.filter(|&m| !done(m)) {
                d.1 += 1;
                *d.0.entry((rprog, wid)).or_insert(0) += 1;
                let names = DIAG_PROGRAMS.with(|p| p.borrow().0.clone());
                // Rare (~0.2/s): each one logged, and with `=wait` waited out (at most 2 s) before the write.
                let start = std::time::Instant::now();
                if diag_readers_wait() {
                    while !done(m) && start.elapsed() < std::time::Duration::from_secs(2) {
                        std::thread::sleep(std::time::Duration::from_micros(100));
                    }
                }
                tracing::warn!(
                    reader = names.get(rprog as usize).map_or("?", |s| s.as_str()), writer, heap = format!("{start_heap:#x}"),
                    index, submissions_back = seq.saturating_sub(u64::from(rseq)), waited_us = start.elapsed().as_micros() as u64,
                    "DIAG_READERS_HIT: a title-changed entry rewritten while its last reader may still run"
                );
            }
        }
        if d.3.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(5)) {
            d.3 = Some(std::time::Instant::now());
            let mut pairs: Vec<((u16, u16), u64)> = d.0.drain().collect();
            pairs.sort_by(|a, b| b.1.cmp(&a.1));
            let names = DIAG_PROGRAMS.with(|p| p.borrow().0.clone());
            let top: Vec<String> = pairs.iter().take(12).map(|((r, w), n)| {
                format!("{} <- {}: {n}", names.get(*r as usize).map_or("?", |s| s.as_str()), names.get(*w as usize).map_or("?", |s| s.as_str()))
            }).collect();
            tracing::warn!(
                in_flight_readers = d.1, same_submission = d.2, top = ?top,
                "DIAG_READERS: title-changed entries rewritten while their last reader may still run (reader <- writer)"
            );
            d.1 = 0;
            d.2 = 0;
        }
    });
}

// LOCAL DIAG (not for commit, `BAREMETAL_DIAG_TITLE_WRITES=1`): title memory a sampled submission's work
// reads (constant buffers named by its bound tables, root views), hashed at preparation and again
// in its last command buffer's completion handler, before the title can learn the work finished: a
// difference is a title CPU write while our GPU still needed the data.
fn diag_tw_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BAREMETAL_DIAG_TITLE_WRITES").is_some())
}

thread_local! {
    static DIAG_TW_SAMPLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    #[allow(clippy::type_complexity)]
    static DIAG_TW_LIST: std::cell::RefCell<Vec<(u64, u32, u64, &'static str, String)>> = const { std::cell::RefCell::new(Vec::new()) };
    static DIAG_TW_HEAD: std::cell::RefCell<std::collections::HashMap<u64, [u8; 32]>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

#[allow(clippy::type_complexity)]
static DIAG_TW: std::sync::Mutex<Option<std::collections::HashMap<u64, Vec<(u64, u32, u64, &'static str, String)>>>> =
    std::sync::Mutex::new(None);

fn diag_tw_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for c in bytes.chunks(8) {
        let mut w = [0u8; 8];
        w[..c.len()].copy_from_slice(c);
        h = (h ^ u64::from_le_bytes(w)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn diag_cmd_counts_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BAREMETAL_DIAG_CMD_COUNTS").is_some())
}

thread_local! {
    static DIAG_CMDS: std::cell::RefCell<(u64, std::collections::BTreeMap<String, (u32, u32)>)> =
        std::cell::RefCell::new((u64::MAX, std::collections::BTreeMap::new()));
}

/// One program's command in this frame (present count when prepared); a frame's counts are logged as one
/// `DIAG_CMDS` line when the next frame's first command comes: `hash:commands/records` per program (the last shader
/// hash of its name).
fn diag_cmd_count(name: &str, records: u32) {
    let frame = super::glue::present_count();
    DIAG_CMDS.with(|c| {
        let mut c = c.borrow_mut();
        if c.0 != frame {
            if c.0 != u64::MAX && !c.1.is_empty() {
                let total: u32 = c.1.values().map(|v| v.0).sum();
                let list: Vec<String> = c.1.iter().map(|(k, (n, r))| format!("{k}:{n}/{r}")).collect();
                eprintln!("DIAG_CMDS frame={} total={total} list={}", c.0, list.join(","));
            }
            c.1.clear();
            c.0 = frame;
        }
        let key = name.rsplit(' ').next().unwrap_or(name).to_owned();
        let e = c.1.entry(key).or_insert((0, 0));
        e.0 += 1;
        e.1 += records;
    });
}

/// LOCAL DIAG: `BAREMETAL_DIAG_CBV_DUMP=a,b,...` (program name parts, e.g. shader hashes).
fn diag_cbv_dump() -> Option<&'static Vec<String>> {
    static WANT: std::sync::OnceLock<Option<Vec<String>>> = std::sync::OnceLock::new();
    WANT.get_or_init(|| {
        std::env::var("BAREMETAL_DIAG_CBV_DUMP")
            .ok()
            .map(|v| v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect::<Vec<_>>())
            .filter(|v| !v.is_empty())
    })
    .as_ref()
}

fn diag_cbv_words(buf: &[u8]) -> String {
    static WORDS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let n = *WORDS.get_or_init(|| std::env::var("BAREMETAL_DIAG_CBV_WORDS").ok().and_then(|v| v.parse().ok()).unwrap_or(64));
    buf.chunks_exact(4).take(n).map(|c| format!("{:08x}", u32::from_le_bytes([c[0], c[1], c[2], c[3]]))).collect::<Vec<_>>().join(",")
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// `DIAG_CBV` lines for the first command of this frame (present count when prepared) whose program
    /// contains `want`: per root slot, `const` (inline words), `view` (256 bytes at a root view's address) or
    /// `table` (each constant buffer the table names in its first 256 entries, in order: first 64 words + hash).
    fn diag_cbv_dump_command(&self, want: &str, root: &[Option<Root<B>>], binding: Option<&Binding>) {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let frame = super::glue::present_count();
        {
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            if FRAME.swap(frame, Relaxed) != frame {
                seen.clear();
            }
            if seen.iter().any(|s| s == want) {
                return;
            }
            seen.push(want.to_owned());
        }
        for (slot, r) in root.iter().enumerate() {
            match r {
                Some(Root::Constants(c)) => {
                    let w: Vec<String> = c.iter().take(64).map(|x| format!("{x:08x}")).collect();
                    eprintln!("DIAG_CBV frame={frame} prog={want} slot={slot} kind=const n={} w={}", c.len(), w.join(","));
                }
                Some(Root::View(a)) => {
                    let mut buf = vec![0u8; 256];
                    if *a != 0 && super::safe_read(*a as *const u8, &mut buf) {
                        eprintln!("DIAG_CBV frame={frame} prog={want} slot={slot} kind=view hash={:016x} w={}", diag_tw_hash(&buf), diag_cbv_words(&buf));
                    }
                }
                Some(Root::Table(h, at)) => {
                    let end = Self::table_span(h, slot, *at, binding).end.min(*at + 256);
                    // `BAREMETAL_DIAG_VIEWS_DUMP=1`: what each entry names (resource object, placed view or
                    // constant buffer size), to see an entry name another resource in some frames.
                    if env_set!("BAREMETAL_DIAG_VIEWS_DUMP") {
                        let mut toks = Vec::with_capacity(end.saturating_sub(*at));
                        for index in *at..end {
                            let rec = self.entry_record(h, index);
                            let tok = match crate::descriptor::view_records().get(rec).as_deref() {
                                Ok(crate::descriptor::View::Constant(_, size)) => format!("c{size}"),
                                Ok(crate::descriptor::View::Shader(r, _)) => format!("s{r:x}"),
                                Ok(crate::descriptor::View::Unordered(r, _, _)) => format!("u{r:x}"),
                                Ok(crate::descriptor::View::Placed(uav, _, v)) => {
                                    format!("{}@{:x}", if *uav { "q" } else { "p" }, u64::from(v[10]) | u64::from(v[11]) << 32)
                                }
                                Ok(_) => "x".to_owned(),
                                Err(_) => "-".to_owned(),
                            };
                            toks.push(tok);
                        }
                        eprintln!("DIAG_VIEWS frame={frame} prog={want} slot={slot} n={} v={}", toks.len(), toks.join(","));
                    }
                    let mut ord = 0;
                    for index in *at..end {
                        let rec = self.entry_record(h, index);
                        if let Ok(v) = crate::descriptor::view_records().get(rec) {
                            if let crate::descriptor::View::Constant(addr, size) = v.as_ref() {
                                let (addr, size) = (*addr, *size);
                                if addr == 0 || size == 0 || size > (1 << 20) {
                                    continue;
                                }
                                let mut buf = vec![0u8; size as usize];
                                if super::safe_read(addr as *const u8, &mut buf) {
                                    eprintln!(
                                        "DIAG_CBV frame={frame} prog={want} slot={slot} kind=table ord={ord} size={size} hash={:016x} w={}",
                                        diag_tw_hash(&buf),
                                        diag_cbv_words(&buf)
                                    );
                                }
                                ord += 1;
                            }
                        }
                    }
                }
                None => {}
            }
        }
    }
}

fn diag_tw_note(addr: u64, size: u32, kind: &'static str, program: &str) {
    if addr == 0 || size == 0 || size > (1 << 20) {
        return;
    }
    // `BAREMETAL_DIAG_TW_CBV_ONLY=1`: constants only (table CBVs and root views), every submission, light enough
    // to keep the frame rate the lighting dips need.
    if diag_tw_cbv_only() && kind == "table srv" {
        return;
    }
    // `BAREMETAL_DIAG_TW_PROGRAMS=a,b,...`: only draws whose program name contains one of these, in every
    // submission (root views carry no program and are left out then).
    if let Some(filter) = diag_tw_programs() {
        if !filter.iter().any(|f| program.contains(f.as_str())) {
            return;
        }
    }
    let mut buf = vec![0u8; size as usize];
    if !super::safe_read(addr as *const u8, &mut buf) {
        return;
    }
    let h = diag_tw_hash(&buf);
    let mut head = [0u8; 32];
    let n = buf.len().min(32);
    head[..n].copy_from_slice(&buf[..n]);
    DIAG_TW_HEADS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(addr, head);
    DIAG_TW_LIST.with(|l| {
        let mut l = l.borrow_mut();
        if !l.iter().any(|e| e.0 == addr && e.1 == size) {
            l.push((addr, size, h, kind, format!("{program} @frame {}", super::glue::present_count())));
        }
    });
}

fn diag_tw_check(serial: u64) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static CHECKED: AtomicU64 = AtomicU64::new(0);
    static CHANGED: AtomicU64 = AtomicU64::new(0);
    static SHOWN: AtomicU64 = AtomicU64::new(0);
    static SHOWN_HEAD: AtomicU64 = AtomicU64::new(0);
    static CHANGED_GPU: AtomicU64 = AtomicU64::new(0);
    static CHANGED_CPU: AtomicU64 = AtomicU64::new(0);
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    static BY: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);
    DIAG_TW_CALLS.fetch_add(1, Relaxed);
    DIAG_TW_LAST_SERIAL.store(serial, Relaxed);
    // The submission's last command buffer has the serial below its mark; a later one may be checked
    // instead when pieces follow: every registered mark at or below serial + 1 is due.
    let lists: Vec<Vec<(u64, u32, u64, &'static str, String)>> = {
        let mut g = DIAG_TW.lock().unwrap_or_else(|e| e.into_inner());
        let m = g.get_or_insert_with(Default::default);
        let due: Vec<u64> = m.keys().copied().filter(|&k| k <= serial + 1).collect();
        due.into_iter().filter_map(|k| m.remove(&k)).collect()
    };
    let list: Option<Vec<_>> = if lists.is_empty() { None } else { Some(lists.into_iter().flatten().collect()) };
    if let Some(list) = list {
        for (addr, size, h, kind, program) in list {
            CHECKED.fetch_add(1, Relaxed);
            let mut buf = vec![0u8; size as usize];
            if !super::safe_read(addr as *const u8, &mut buf) {
                continue;
            }
            // LOCAL DIAG (BAREMETAL_DIAG_BUF_STATS=1): each buffer range the watched programs read, at completion: the
            // mean of its finite float words and the share of zero words, for the lighting-dip study.
            if kind == "table srv" && env_set!("BAREMETAL_DIAG_BUF_STATS") {
                let (mut sum, mut n, mut zeros) = (0f64, 0u64, 0u64);
                for c in buf.chunks_exact(4) {
                    let u = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    if u == 0 {
                        zeros += 1;
                    }
                    let v = f32::from_bits(u);
                    if v.is_finite() && v.abs() < 1e7 {
                        sum += f64::from(v);
                        n += 1;
                    }
                }
                let words = (buf.len() / 4).max(1) as f64;
                let frame = program.rsplit("@frame ").next().unwrap_or("?");
                eprintln!("DIAG_BUF frame={frame} at={addr:#x} size={size} mean={:.6e} zeros={:.4}", if n > 0 { sum / n as f64 } else { 0.0 }, zeros as f64 / words);
            }
            if diag_tw_hash(&buf) != h {
                CHANGED.fetch_add(1, Relaxed);
                let gpu = diag_tw_is_writable(addr, u64::from(size));
                if gpu { CHANGED_GPU.fetch_add(1, Relaxed); } else { CHANGED_CPU.fetch_add(1, Relaxed); }
                if !gpu {
                    tracing::warn!(at = format!("{addr:#x}"), size, kind, program, serial,
                        "DIAG_TITLE_WRITES_CPU: title memory a submission read was changed by the CPU before its work finished");
                }
                if SHOWN_HEAD.fetch_add(1, Relaxed) < 24 {
                    let old = DIAG_TW_HEADS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&addr).copied());
                    let n = buf.len().min(32);
                    tracing::warn!(at = format!("{addr:#x}"), size, kind, program, gpu_writable = gpu,
                        old = old.map(|o| format!("{:02x?}", &o[..n])).unwrap_or_default(), new = format!("{:02x?}", &buf[..n]),
                        "DIAG_TITLE_WRITES_BYTES: a changed range, first bytes at preparation and at completion");
                }
                *BY.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default)
                    .entry(format!("{kind} {program}")).or_insert(0) += 1;
                if SHOWN.fetch_add(1, Relaxed) < 30 {
                    tracing::warn!(at = format!("{addr:#x}"), size, kind, program, serial,
                        "DIAG_TITLE_WRITES: title memory a submission read changed before its work finished");
                }
            }
        }
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(5)) {
        *last = Some(std::time::Instant::now());
        let mut by: Vec<(String, u64)> = BY.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default().into_iter().collect();
        by.sort_by(|a, b| b.1.cmp(&a.1));
        by.truncate(8);
        tracing::warn!(checked = CHECKED.swap(0, Relaxed), changed = CHANGED.swap(0, Relaxed), top = ?by,
            changed_gpu_writable = CHANGED_GPU.swap(0, Relaxed), changed_cpu_only = CHANGED_CPU.swap(0, Relaxed),
            registered = DIAG_TW_REG.load(Relaxed), ranges = DIAG_TW_RANGES.load(Relaxed), calls = DIAG_TW_CALLS.load(Relaxed),
            last_mark = DIAG_TW_LAST_MARK.load(Relaxed), last_serial = DIAG_TW_LAST_SERIAL.load(Relaxed),
            "DIAG_TITLE_WRITES: sampled ranges compared at completion since the last line");
    }
}

static DIAG_TW_REG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DIAG_TW_RANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DIAG_TW_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DIAG_TW_LAST_MARK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DIAG_TW_LAST_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static DIAG_TW_HEADS: std::sync::Mutex<Option<std::collections::HashMap<u64, [u8; 32]>>> = std::sync::Mutex::new(None);
/// LOCAL DIAG: title ranges some GPU work may write (writable buffer views seen, copy/fill destinations).
#[allow(clippy::type_complexity)]
static DIAG_TW_WRITABLE: std::sync::Mutex<Option<(std::collections::HashSet<(u64, u64)>, Vec<(u64, u64)>)>> = std::sync::Mutex::new(None);

fn diag_tw_writable(addr: u64, len: u64) {
    if addr == 0 || len == 0 {
        return;
    }
    let mut g = DIAG_TW_WRITABLE.lock().unwrap_or_else(|e| e.into_inner());
    let (set, list) = g.get_or_insert_with(Default::default);
    if list.len() < 50_000 && set.insert((addr, len)) {
        list.push((addr, len));
    }
}

fn diag_tw_is_writable(addr: u64, len: u64) -> bool {
    let g = DIAG_TW_WRITABLE.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().is_some_and(|(_, list)| list.iter().any(|&(a, l)| addr < a.saturating_add(l) && addr.saturating_add(len) > a))
}

fn diag_tw_cbv_only() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BAREMETAL_DIAG_TW_CBV_ONLY").is_some())
}

fn diag_tw_programs() -> Option<&'static Vec<String>> {
    static F: std::sync::OnceLock<Option<Vec<String>>> = std::sync::OnceLock::new();
    F.get_or_init(|| std::env::var("BAREMETAL_DIAG_TW_PROGRAMS").ok().map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())).as_ref()
}

// LOCAL DIAG (not for commit, `BAREMETAL_DIAG_EARLY_UPLOADS=1`): title memory GPU copies write that are still queued
// (destination range, the submission's work mark), to find texture uploads that read that memory before the copy
// has run (an EARLY upload: stale or empty texels go into the copy).
pub(crate) fn diag_early_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BAREMETAL_DIAG_EARLY_UPLOADS").is_some())
}

thread_local! {
    static DIAG_EARLY_NEXT: std::cell::RefCell<Vec<(u64, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) static DIAG_EARLY_PENDING: std::sync::Mutex<Vec<(u64, u64, u64)>> = std::sync::Mutex::new(Vec::new());

/// `UAV_VIEWS_GPU_WRITTEN` (on unless 0).
fn uav_views_gpu_written() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::UAV_VIEWS_GPU_WRITTEN.on())
}

/// LOCAL DIAG (`BAREMETAL_DIAG_HOST_DEFER_TAGS`): whether rewrites tagged `tag` are held.
fn diag_defer_tag(tag: &str) -> bool {
    static TAGS: std::sync::OnceLock<Option<Vec<String>>> = std::sync::OnceLock::new();
    match TAGS.get_or_init(|| std::env::var("BAREMETAL_DIAG_HOST_DEFER_TAGS").ok().map(|v| v.split(',').map(|s| s.trim().to_string()).collect())) {
        None => true,
        Some(list) => list.iter().any(|t| t == tag),
    }
}

/// LOCAL DIAG (`BAREMETAL_DIAG_REMIRROR_LOG=1`): one line a rewrite of the entries showing a key (n = usize::MAX: held).
fn diag_remirror_log(tag: &str, key: usize, n: usize) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("BAREMETAL_DIAG_REMIRROR_LOG").is_some()) {
        return;
    }
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    if n == usize::MAX {
        eprintln!("DIAG_REMIRROR t={t:.3} tag={tag} key={key:x} held");
    } else {
        eprintln!("DIAG_REMIRROR t={t:.3} tag={tag} key={key:x} n={n}");
    }
}

/// LOCAL DIAG (`BAREMETAL_DIAG_STALE=1`): see `NativeHost::diag_stale_scan`.
#[cfg(target_os = "macos")]
fn diag_stale_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BAREMETAL_DIAG_STALE").is_some())
}

/// LOCAL DIAG (`BAREMETAL_DIAG_EAGER_LOG=1`): per second, HEAP_EAGER's mirrors of changed records: made, put off
/// (the record names what the host has not made yet), failed; with wall time.
#[cfg(target_os = "macos")]
fn diag_eager_count(r: &Result<bool, String>) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("BAREMETAL_DIAG_EAGER_LOG").is_some()) {
        return;
    }
    static N: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    N[match r { Ok(true) => 0, Ok(false) => 1, Err(_) => 2 }].fetch_add(1, Relaxed);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_none_or(|l| l.elapsed().as_secs() >= 1) {
        *last = Some(std::time::Instant::now());
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        eprintln!("DIAG_EAGER_N t={t:.3} made={} put_off={} failed={}", N[0].swap(0, Relaxed), N[1].swap(0, Relaxed), N[2].swap(0, Relaxed));
    }
}

/// LOCAL DIAG (`BAREMETAL_DIAG_EAGER_FULL=n`): HEAP_EAGER's full pass every n submissions instead of EAGER_FULL.
#[cfg(target_os = "macos")]
fn diag_eager_full() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("BAREMETAL_DIAG_EAGER_FULL").ok().and_then(|v| v.parse().ok()).unwrap_or(EAGER_FULL))
}

/// LOCAL DIAG (`BAREMETAL_DIAG_TYPED_ALL=1`): per second, typed entries promoted by heap-indexing shaders.
fn diag_typed_count(n: usize) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static N: AtomicU64 = AtomicU64::new(0);
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    N.fetch_add(n as u64, Relaxed);
    CALLS.fetch_add(1, Relaxed);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_none_or(|l| l.elapsed().as_secs() >= 1) {
        *last = Some(std::time::Instant::now());
        eprintln!("DIAG_TYPED_ALL calls={} promoted={}", CALLS.swap(0, Relaxed), N.swap(0, Relaxed));
    }
}

/// LOCAL DIAG: the cause of the entry writes made while it lives (BAREMETAL_DIAG_COPY_DIFF=cause), the one before
/// put back when it goes.
#[cfg(target_os = "macos")]
struct DiagCause(u8);
#[cfg(target_os = "macos")]
impl DiagCause {
    fn set(c: u8) -> Self {
        Self(baremetal_metal::gfx::set_write_cause(c))
    }
}
#[cfg(target_os = "macos")]
impl Drop for DiagCause {
    fn drop(&mut self) {
        baremetal_metal::gfx::set_write_cause(self.0);
    }
}

/// LOCAL DIAG (not for commit, `BAREMETAL_DIAG_MIRROR_REPEAT=1`): table re-mirrors per frame: total, distinct entries,
/// repeats of an entry with the same record bytes as earlier in the frame (avoidable) and with a new record (needed).
fn diag_mirror_repeat(heap: u64, index: usize, record: [u8; 12]) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("BAREMETAL_DIAG_MIRROR_REPEAT").is_some()) {
        return;
    }
    struct S { frame: u64, seen: HashMap<(u64, usize), [u8; 12]>, n: [u64; 4], frames: u64, last: Option<std::time::Instant> }
    static STATE: std::sync::Mutex<Option<S>> = std::sync::Mutex::new(None);
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let st = g.get_or_insert_with(|| S { frame: u64::MAX, seen: HashMap::default(), n: [0; 4], frames: 0, last: None });
    let frame = crate::frame::current();
    if frame != st.frame {
        st.frame = frame;
        st.seen.clear();
        st.frames += 1;
    }
    st.n[0] += 1;
    match st.seen.insert((heap, index), record) {
        None => st.n[1] += 1,
        Some(old) if old == record => st.n[2] += 1,
        Some(_) => st.n[3] += 1,
    }
    if st.last.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(10)) {
        st.last = Some(std::time::Instant::now());
        let f = st.frames.max(1);
        tracing::info!(frames = st.frames, per_frame_total = st.n[0] / f, distinct = st.n[1] / f, same_record_repeats = st.n[2] / f,
            new_record_repeats = st.n[3] / f, "DIAG_MIRROR_REPEAT: table re-mirrors per frame");
        st.n = [0; 4];
        st.frames = 0;
    }
}
