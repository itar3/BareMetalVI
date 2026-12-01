//! What the title-facing objects (`queue.rs`, `fence.rs`, `list.rs`) need from the native host,
//! generic over the backend: queues and fences by the title's object address, title lists cut at
//! memory-value waits, and `hold.rs`'s per-queue FIFO of held work in front of
//! [`NativeHost::execute`]. The macOS glue (`glue.rs`) instantiates it once with Metal.
//!
//! Ordering. Work on one title queue is one backend queue, so submissions run in the order they
//! were made. A list segment that waits for a memory value another queue's list writes stays on
//! the CPU side until the value is there (`hold.rs`; the GPU's own writes into title memory are
//! visible to the CPU as they land, there is no copy); everything else goes to the GPU at once and
//! is never waited for. Fence signals that need no CPU decision are encoded on the GPU
//! (`MTLSharedEvent`); behind held work they are held too, so that they stay in order. Fence
//! waits stay on the CPU until the backend reports completion. A committed producer can be
//! delayed or fail asynchronously; submission is not proof that an event will be signalled.

use super::host::NativeHost;
use super::list::{Binding, ComputePso, NativeList};
use super::memory::PoolTable;
use crate::hold::{Held, HoldKind, Item, ValueWait, World};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use baremetal_backend::resources::{Format, GraphicsBackend, PresentBackend};
#[cfg(target_os = "macos")]
use baremetal_metal::frame_time::{Metric, Timer};

/// A wait for a memory value (`Wait32BitValueX`, `Wait64BitValueX`): the value at `address`
/// (`bytes` 4 or 8, masked) compared with `reference` by a D3D12 comparison function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wait {
    pub address: u64,
    pub bytes: u8,
    pub comparison: u32,
    pub reference: u64,
    pub mask: u64,
}

impl From<Wait> for ValueWait {
    fn from(w: Wait) -> ValueWait {
        ValueWait {
            address: w.address,
            bytes: w.bytes,
            comparison: w.comparison,
            reference: w.reference,
            mask: w.mask,
        }
    }
}

/// A title list: the recording [`NativeList`] plus the segments cut off it at waits recorded after
/// commands, each with the waits at its start.
pub struct TitleList<B: GraphicsBackend> {
    pub(super) done: Vec<(NativeList<B>, Vec<Wait>)>,
    /// The list the calls record into, and the waits at its start.
    pub list: NativeList<B>,
    waits: Vec<Wait>,
    /// Waits recorded: the ones that cut a segment.
    pub cuts: u32,
    /// The title pipeline object `SetPipelineState` named last (0: none), and the primitive
    /// topology set (the console's `D3D_PRIMITIVE_TOPOLOGY`).
    pub pipeline: usize,
    pub topology: u32,
    /// The formats of the targets `OMSetRenderTargets` bound last.
    pub targets: TargetFormats,
    /// Whether every target `OMSetRenderTargets` bound last has a host texture. When one has
    /// none the binding is refused (a partial one would renumber the slots) and draws are
    /// dropped until the title binds a set the host can make.
    pub targets_ready: bool,
    /// The strides of the bound vertex buffers by slot, which a guessed pipeline is made from at
    /// its draw, and the title resources bound as targets (for the target trace).
    pub strides: Vec<u32>,
    pub target_keys: Vec<usize>,
    /// List-local root tables, heaps, and cached draw/dispatch commands recorded without `TITLE`.
    #[cfg(target_os = "macos")]
    pub(crate) fast: super::list_local::FastState<B>,
    /// `BAREMETAL_NATIVE_LOCK_SPLIT`: whether this recording keeps its calls as [`Op`]s (chosen at
    /// the first call after `Reset` or creation; `None` until then), and those calls in order.
    pub split: Option<bool>,
    pub ops: Vec<Op>,
}

/// One recorded call of a list in split mode (`BAREMETAL_NATIVE_LOCK_SPLIT`): a `glue` entry
/// point with its arguments, made again by `TITLE`'s holder at submission (`glue_split.rs`).
#[derive(Clone)]
pub struct Op(pub Arc<dyn Fn(crate::object::This)>);
// SAFETY: an op captures only plain data (title object addresses used as keys, title addresses,
// descriptor records, values), never a host object or an `Rc`; it runs under `TITLE` only.
unsafe impl Send for Op {}
unsafe impl Sync for Op {}

/// The formats of a draw's bound colour and depth targets.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TargetFormats {
    pub color: Vec<Format>,
    pub depth: Option<Format>,
}

impl<B: GraphicsBackend> Default for TitleList<B> {
    fn default() -> Self {
        TitleList {
            done: Vec::new(),
            list: NativeList::default(),
            waits: Vec::new(),
            cuts: 0,
            pipeline: 0,
            topology: 0,
            targets: TargetFormats::default(),
            targets_ready: true,
            strides: Vec::new(),
            target_keys: Vec::new(),
            #[cfg(target_os = "macos")]
            fast: super::list_local::FastState::default(),
            split: None,
            ops: Vec::new(),
        }
    }
}

impl<B: GraphicsBackend> TitleList<B> {
    /// `Reset`.
    pub fn reset(&mut self) {
        *self = TitleList::default();
    }

    /// Nothing recorded directly (a split recording keeps its calls in `ops` only).
    pub fn is_pristine(&self) -> bool {
        let fast_empty = {
            #[cfg(target_os = "macos")]
            {
                !self.fast.segment_has_cmds(0)
            }
            #[cfg(not(target_os = "macos"))]
            {
                true
            }
        };
        self.done.is_empty() && self.waits.is_empty() && self.list.is_empty() && fast_empty
    }

    /// A wait recorded at the current position: at the start of the segment if it has no commands
    /// yet, else the segment ends here and the wait starts the next one (state carries over).
    pub fn wait(&mut self, w: Wait) {
        #[cfg(target_os = "macos")]
        let has_fast = self.fast.segment_has_cmds(self.done.len());
        #[cfg(not(target_os = "macos"))]
        let has_fast = false;
        if !self.list.is_empty() || has_fast {
            let segment = self.list.cut();
            self.done
                .push((segment, std::mem::replace(&mut self.waits, vec![w])));
            self.cuts += 1;
        } else {
            self.waits.push(w);
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn waits_slice(&self) -> &[Wait] {
        &self.waits
    }

    /// The segments a submission runs, in order (copies: the title may reset and re-record).
    /// The copies clone `Rc`s that the title's recording threads clone and drop under the title's
    /// lock, and `Rc` counts are not atomic: `_locked` is there so that only a holder of the title
    /// (inside `glue::with_title`) can take them.
    pub fn segments<P: PresentBackend + super::host::DescriptorBackend>(&self, _locked: &Title<P>) -> Vec<(NativeList<B>, Vec<Wait>)> {
        self.done
            .iter()
            .map(|(l, w)| (l.snapshot(), w.clone()))
            .chain([(self.list.snapshot(), self.waits.clone())])
            .collect()
    }
}

/// Counters for the frame line and the tests.
#[derive(Default, Debug, Clone)]
pub struct Stats {
    /// Segments queued by `ExecuteCommandLists`.
    pub segments: u64,
    /// Groups of segments handed to the GPU (a piece is what `hold` runs together).
    pub pieces: u64,
    /// Pieces the host refused (an address outside the mapped pools, ...): logged, their fences
    /// are signalled all the same.
    pub refused: u64,
    /// Segments that waited for a memory value before they ran.
    pub waited: u64,
    /// Held waits broken after `BAREMETAL_HOLD_LIMIT` ([`Title::hold_limit`]).
    pub broken: u64,
    /// Title textures detiled (again) because their memory changed.
    pub detiles: u64,
    /// Textures whose layout the host cannot detile (counted once per content).
    pub undetilable: u64,
    /// GPU-written textures copied back into title memory, and their bytes.
    pub copied_back: u64,
    pub copied_back_bytes: u64,
    /// Of those bytes, the ones in memory the title asked to be CPU-cached (`cpu_kind`).
    pub copied_back_cached_bytes: u64,
    /// Written textures read back and compared, copied or not: most find nothing new.
    pub copy_back_checks: u64,
    /// The time copying back took, all of it under the title lock.
    pub copy_back_time: std::time::Duration,
}

/// Why a mesh dispatch could not be recorded. Retained in the pipeline cache so every
/// attempted dispatch is counted, while shader diagnostics are emitted only once.
#[derive(Clone, Copy, Debug)]
pub enum MeshRefusal { OverLimit, ConversionFailed, NoPipeline }

/// What a title pipeline object became on the host.
pub enum Pipe<B: GraphicsBackend> {
    Compute(Rc<ComputePso<B>>),
    /// With the argument layout of its translated shaders (none: the title's root as it is).
    /// A mesh pipeline is one too (its backend pipeline has a mesh thread-group size).
    Render(Rc<B::RenderPipeline>, Option<Rc<Binding>>),
    MeshRefused(MeshRefusal),
    /// A guessed graphics pipeline (`BAREMETAL_GUESS_GRAPHICS`): made, per target formats and
    /// vertex strides, at its draws.
    Guess(Rc<Guessed<B>>),
    /// A guessed graphics slot without a vertex producer.
    #[cfg(target_os = "macos")]
    Skipped,
    /// No pipeline, for the reason given (a [`why`] constant); work using it is dropped. The
    /// details (which shader, what the translator said) are logged once where it was refused.
    Refused(&'static str),
}

/// Why a title pipeline has no host pipeline: the reasons of [`Pipe::Refused`], each logged once
/// as the reason its work is dropped. A reason starting "put off" is not a refusal: a later draw
/// makes the pipeline.
pub mod why {
    pub const PUT_OFF_TRANSLATION: &str = "put off until its shaders are translated (the frame's pipeline budget is spent)";
    pub const PUT_OFF_COMPILE: &str = "put off until Metal has compiled its pipeline";
    pub const NO_SHADERS: &str = "the title pipeline has no shaders the host registered";
    pub const TRANSLATION: &str = "the translator refused a shader (logged as \"translation: ...\")";
    pub const UNSUPPORTED: &str = "a translated shader needs what the host does not support (logged with the pipeline)";
    pub const CONVERSION: &str = "Metal Shader Converter or Metal refused the pipeline (logged as \"conversion: ...\")";
    pub const STATE: &str = "a pipeline state or vertex layout the host cannot make (logged with the pipeline)";
    pub const NO_THREADS: &str = "a compute shader without a thread group size";
    pub const NO_COMPUTE: &str = "a compute pipeline without a compute shader";
    pub const NO_VERTEX: &str = "a graphics pipeline without a vertex shader";
    pub const BUILDER_HELD: &str = "a BVH builder pipeline was not made, so every dispatch of the builder is dropped";

    /// Whether `why` is a put-off pipeline (made later), not a refused one.
    pub fn is_put_off(why: &str) -> bool {
        why.starts_with("put off")
    }
}

impl<B: GraphicsBackend> Clone for Pipe<B> {
    fn clone(&self) -> Self {
        match self {
            Pipe::Compute(p) => Pipe::Compute(p.clone()),
            Pipe::Render(p, b) => Pipe::Render(p.clone(), b.clone()),
            Pipe::MeshRefused(r) => Pipe::MeshRefused(*r),
            Pipe::Guess(g) => Pipe::Guess(g.clone()),
            #[cfg(target_os = "macos")]
            Pipe::Skipped => Pipe::Skipped,
            Pipe::Refused(w) => Pipe::Refused(w),
        }
    }
}

pub type GuessKey = (Vec<u32>, bool);

/// The shaders of a guessed pipeline and the host pipelines made from them so far.
pub struct Guessed<B: GraphicsBackend> {
    pub vs: Arc<baremetal_shader::emit::HostShader>,
    pub ps: Option<Arc<baremetal_shader::emit::HostShader>>,
    pub name: String,
    /// The pipeline's state with the targets of its draw ([`Graphics::for_draw`] completes it).
    pub state: super::state::Graphics,
    /// The vertex shader's container, translated again for rectangle lists at the first such draw.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) vs_source: Arc<crate::pipeline::Shader>,
    /// By the strides and rectangle-strip flag they were made for.
    pub made: std::cell::RefCell<HashMap<GuessKey, Pipe<B>>>,
}

/// An operation that must keep its place between list submissions in the held FIFO.
enum QueuedAction<B: PresentBackend + super::host::DescriptorBackend> {
    Signal(Rc<B::Queue>, Rc<B::Fence>, u64),
    /// A Signal whose backend queue or fence could not be made yet: title queue and fence keys,
    /// the fence's initial value and the value. Made again at each pump, it holds its queue as a
    /// refused Signal does, and is never dropped: every waiter on the value would wait forever.
    Unmade(usize, usize, u64, u64),
    Present(Rc<B::Queue>, Rc<B::Surface>, Vec<Rc<B::Texture>>),
}

type FlowSnap<T> = (u32, String, Rc<T>, u32, [usize; 3]);
type PendingEpochs<F> = VecDeque<(u64, Vec<(Rc<F>, u64)>)>;

pub struct Title<B: PresentBackend + super::host::DescriptorBackend> {
    pub host: NativeHost<B>,
    /// Host pipelines by title pipeline object, made at first use.
    pub pipelines: HashMap<usize, Pipe<B>>,
    /// Rectangle-output variants, separate from ordinary and guessed-strip pipelines.
    pub rect_pipes: HashMap<(usize, TargetFormats, bool), Pipe<B>>,
    /// Host pipelines of the console's pipelines (whose state names no target formats) by title
    /// pipeline object and the targets of the draw ([`super::console_state`]).
    pub console_pipes: HashMap<(usize, TargetFormats), Pipe<B>>,
    /// Host pipelines of compute pipelines dispatched with thread counts (`DispatchX`), whose
    /// shader is translated for that, by title pipeline object.
    pub thread_pipes: HashMap<usize, Pipe<B>>,
    /// `BAREMETAL_TRACE_FLOW_SNAP`: copies of a colour target made on the GPU in the middle of a
    /// captured frame (sequence number, what the copy follows, the copy, format, [width, height, depth]).
    pub flow_snaps: Vec<FlowSnap<B::Texture>>,
    /// What the shader path did, and refused.
    pub shaders: super::shaders::ShaderStats,
    /// How long a new pipeline may hold the frame while Metal compiles it (`glue::compile_wait`);
    /// past it the pipeline is put off (`ShaderStats::put_off`).
    pub compile_wait: std::time::Duration,
    pub(super) libraries: super::shaders::Libraries<B>,
    pub(super) textures: super::textures::Textures<B>,
    /// The byte budget of host texture copies ([`Self::keep_to_budget`]).
    pub(super) budget: super::textures::Budget,
    /// GPU-written textures waiting to be copied back into title memory.
    pub(super) back: super::textures::Back<B>,
    /// Keys of textures realized but not yet uploaded once.
    pub(super) unloaded: std::collections::HashSet<usize>,
    /// Keys of textures marked GPU-owned by an enhanced barrier (`UNDEFINED` or `DISCARD`).
    pub(super) barrier_owned: std::collections::HashSet<usize>,
    /// Barrier-owned textures already cleared on pre-write `Map` that may still be `Unmap`-ped.
    pub(super) barrier_mapped: std::collections::HashSet<usize>,
    /// Submission sync serial advanced by `Title::sync_jobs_within`, used to expire `hot_keys`
    /// after `HOT` submissions even when a round-robin probe budget cannot visit all of them.
    pub(super) sync_serial: u64,
    /// `BAREMETAL_NATIVE_CENSUS_ONCE`: the frame's one descriptor census (`census.rs`).
    pub(super) census: super::census::Census,
    /// Keys of textures currently in the fast per-submission probe set (`hot_until > 0`).
    pub(super) hot_keys: Vec<usize>,
    /// Round-robin cursor into `hot_keys` when the time budget ends before all are probed.
    pub(super) hot_cursor: usize,
    /// The frame the probes last ran in and the time they took in it (`BAREMETAL_PROBE_PER_FRAME`).
    pub(super) probe_frame: (u64, std::time::Duration),
    /// Keys of textures whose last upload was blank, probed after `hot_keys` until written.
    pub(super) blank_keys: Vec<usize>,
    pub(super) blank_cursor: usize,
    /// `BAREMETAL_GPU_TEXTURE_SYNC`: the probe round on the GPU and its windows (`gpu_probe.rs`).
    #[cfg(target_os = "macos")]
    pub(super) gpu_probes: super::textures::gpu_probe::GpuProbes,
    /// Keys of UI glyph/alpha atlases (`Tracked::is_glyph_cache` or `is_blank_glyph_cache`),
    /// probed whole at most once per frame (#229).
    pub(super) glyph_keys: Vec<usize>,
    pub(super) glyph_cursor: usize,
    pub(super) glyph_probe_frame: u64,
    /// State of switched texture paths (off-lock uploads and the like; `textures::switch`).
    pub(super) texture_paths: super::textures::TexturePaths,
    /// Reusable scratch buffer for hot-texture probes (avoids per-submission allocations).
    pub(super) probe_buf: Vec<u8>,
    /// Where `Present` shows frames, if the app gave a layer.
    pub(super) surface: Option<Rc<B::Surface>>,
    /// Title textures no view has named yet.
    pub(super) pending: HashMap<usize, super::textures::TextureInfo>,
    /// Textures placed in title memory (no resource object), by address: their key and pool.
    pub(super) placed: std::collections::BTreeMap<u64, (usize, usize)>,
    /// The largest placed texture's size: how far before an address a placed texture over it can
    /// start ([`Self::texture_placed`]).
    pub(super) placed_reach: u64,
    /// Title textures whose host texture is another's, laid out identically over the same memory
    /// ([`Self::realize`]): that other key (in `textures`), and their own description.
    pub(super) copies_of: HashMap<usize, (usize, super::textures::TextureInfo)>,
    /// Keys in `textures` by the title memory they start at.
    pub(super) at_memory: HashMap<usize, Vec<usize>>,
    /// Keys in `textures` by their contiguous physical `(pool_id, pool_offset)` start.
    pub(super) at_pool: HashMap<(usize, u64), Vec<usize>>,
    /// [`PoolTable::generation`] last checked for pool-alias sharing invalidation (`refresh_pool_aliases`).
    pub(super) pool_alias_gen: u64,
    /// Live sampled textures whose leading unmapped fine mips were trimmed on creation, plus the
    /// [`PoolTable::generation`] last checked for newly mapped fine mips (`upgrade_trimmed_textures`).
    pub(super) trimmed: std::collections::HashSet<usize>,
    pub(super) trimmed_queue: Vec<usize>,
    pub(super) trimmed_pool_gen: u64,
    /// `BAREMETAL_COLD_HEAP_EVICT=1` (off by default): allow `keep_to_budget` to evict
    /// memory-only textures still shown by descriptor heap entries once idle and retired.
    pub(super) cold_heap_evict: bool,
    /// Monotonic GPU submission epoch advanced on each executed piece, and the highest epoch whose
    /// in-flight work has completed across all queues.
    pub(super) gpu_epoch: u64,
    pub(super) retired_epoch: u64,
    pub(super) queue_fences: HashMap<usize, (Rc<B::Fence>, u64)>,
    pub(super) pending_epochs: PendingEpochs<B::Fence>,
    /// Keys whose host texture keeps every level whatever `BAREMETAL_TEXTURE_DROP_TOP_MIP` says: a
    /// GPU copy named a level it would have been made without ([`Self::full_levels`]).
    pub(super) full: std::collections::HashSet<usize>,
    /// Textures a draw that takes views from the heap at indices in its constants named, with the
    /// submission (`sync_serial`) it was recorded before (`textures/bake.rs`): kept meanwhile.
    pub(super) heap_read: HashMap<usize, u64>,
    /// Resource objects the GPU writes whose texture placed views over the same memory cannot
    /// show (block-compressed views of plain texels of the block's size): the views' keys, and
    /// the submission (`sync_serial`) through which the object's texture is copied into theirs
    /// ([`Self::alias_copies`]).
    pub(super) alias_copies: HashMap<usize, (Vec<usize>, u64)>,
    /// Placed copies another placement covered, mapped to the displacing key; given up once safe
    /// ([`Self::give_up_covered`]).
    pub(super) covered: HashMap<usize, usize>,
    /// The covered copies [`Self::give_up_covered`] has still to check in its current sweep.
    pub(super) covered_queue: Vec<usize>,
    /// Give up covered copies by clearing the entries that show them, unless
    /// `BAREMETAL_COVERED_CLEAR=0` (upstream's wait: a covered copy goes once no entry shows it).
    /// Neither is right: clearing nulls textures the title samples, and the wait's extra copies
    /// came with GPU hangs as the opening cutscene starts (docs/native-host.md, "The opening
    /// cutscene's outfit"; "Interior lighting after the merge", cause 2).
    pub(super) covered_clear: bool,
    pub(super) covered_history: super::textures::CoveredHistory,
    /// When `BAREMETAL_TRACE_MEMORY` last logged ([`Self::trace_memory`]).
    pub(super) memory_logged: Option<std::time::Instant>,
    /// `BAREMETAL_PLACED_AGAIN=1`: a description placed again over other bytes than its copy holds
    /// is read again at once ([`Self::placed_again`]). Off by default: not shown to help in a
    /// run, and it writes into host textures work in flight may use (docs/native-host.md, "The
    /// opening cutscene's outfit").
    pub(super) reread_placed: bool,
    /// What `BAREMETAL_TRACE_STALE` remembers between its checks.
    pub(super) stale: super::textures::StaleAudit,
    /// Resource objects whose host texture placed views name too: each view's address, key and
    /// description.
    pub(super) shared: HashMap<usize, Vec<(u64, usize, super::textures::TextureInfo)>>,
    queues: HashMap<usize, Rc<B::Queue>>,
    fences: HashMap<usize, Rc<B::Fence>>,
    pub(super) held: Held<Rc<NativeList<B>>>,
    /// Operations held behind work, indexed by the token in a FIFO Signal item.
    actions: HashMap<usize, QueuedAction<B>>,
    /// How many of `actions` are [`QueuedAction::Unmade`]: the pump looks for them only then.
    unmade: usize,
    next_action: usize,
    /// The highest value each fence was told to reach, and when that changed (diagnostics).
    requested: HashMap<usize, (u64, std::time::Instant)>,
    /// Unique wait tokens retain fence instances independently of title address reuse, with the
    /// title fence key they were made for (diagnostics).
    waiting: HashMap<usize, (usize, Rc<B::Fence>)>,
    /// How long a queue head may stay held before its wait is broken (`BAREMETAL_HOLD_LIMIT`,
    /// seconds; unset or `0`, the default, never breaks). See [`Self::pump`].
    pub(super) hold_limit: Option<std::time::Duration>,
    pub stats: Stats,
}

/// How long a signal or present must have been held for `BAREMETAL_TRACE_HOLD` to log it.
const TRACE_ACTION_HOLD: std::time::Duration = std::time::Duration::from_secs(1);

/// `BAREMETAL_HOLD_LIMIT` read as a limit: none when unset, `0` or not a number. Off by default:
/// in a world load (M5 Max, 2026-11-28) waits that went on by themselves were held for up to
/// 29.6 s, and a 20 s limit broke one of them, after which the run drew no frame again.
fn parse_hold_limit(value: Option<&str>) -> Option<std::time::Duration> {
    match value.and_then(|v| v.trim().parse::<u64>().ok()) {
        None | Some(0) => None,
        Some(n) => Some(std::time::Duration::from_secs(n)),
    }
}

/// What holds a queue head, for the log: a value wait's address, comparison, reference, mask and
/// current value; a fence wait's title fence, value and how far the GPU got.
fn hold_text(kind: &HoldKind, read: &dyn Fn(u64, u8) -> Option<u64>, fence: &dyn Fn(usize) -> Option<(usize, u64)>) -> String {
    match kind {
        HoldKind::Value(waits) => {
            let waits: Vec<String> = waits
                .iter()
                .map(|w| {
                    format!(
                        "{:#x} cmp {} ref {:#x} mask {:#x} now {:?}",
                        w.address,
                        w.comparison,
                        w.reference,
                        w.mask,
                        read(w.address, w.bytes)
                    )
                })
                .collect();
            format!("value wait {waits:?}")
        }
        HoldKind::Fence { token, value } => match fence(*token) {
            Some((key, done)) => format!("fence {key:#x} wait for {value}, GPU at {done}"),
            None => format!("fence wait for {value} (fence gone)"),
        },
        HoldKind::Action { .. } => "a signal or present not queued yet".to_string(),
    }
}

impl<B: PresentBackend + super::host::DescriptorBackend> Title<B> {
    pub fn new(backend: B, memory: Arc<PoolTable>) -> Self {
        let host = NativeHost::with_memory(backend, memory);
        let mut back = super::textures::Back::default();
        back.set_mode(&host, super::textures::BackMode::from_env());
        Title {
            host,
            pipelines: HashMap::new(),
            rect_pipes: HashMap::new(),
            console_pipes: HashMap::new(),
            thread_pipes: HashMap::new(),
            flow_snaps: Vec::new(),
            shaders: Default::default(),
            compile_wait: std::time::Duration::MAX,
            libraries: Default::default(),
            textures: Default::default(),
            budget: Default::default(),
            back,
            unloaded: std::collections::HashSet::new(),
            barrier_owned: std::collections::HashSet::new(),
            barrier_mapped: std::collections::HashSet::new(),
            sync_serial: 0,
            census: Default::default(),
            hot_keys: Vec::new(),
            hot_cursor: 0,
            probe_frame: (u64::MAX, std::time::Duration::ZERO),
            blank_keys: Vec::new(),
            blank_cursor: 0,
            #[cfg(target_os = "macos")]
            gpu_probes: Default::default(),
            glyph_keys: Vec::new(),
            glyph_cursor: 0,
            glyph_probe_frame: u64::MAX,
            texture_paths: Default::default(),
            probe_buf: Vec::new(),
            surface: None,
            pending: HashMap::new(),
            placed: Default::default(),
            shared: HashMap::new(),
            placed_reach: 0,
            copies_of: HashMap::new(),
            at_memory: HashMap::new(),
            at_pool: HashMap::new(),
            pool_alias_gen: 0,
            trimmed: Default::default(),
            trimmed_queue: Vec::new(),
            trimmed_pool_gen: 0,
            cold_heap_evict: std::env::var("BAREMETAL_COLD_HEAP_EVICT").as_deref() == Ok("1"),
            gpu_epoch: 0,
            retired_epoch: 0,
            queue_fences: HashMap::new(),
            pending_epochs: VecDeque::new(),
            full: Default::default(),
            heap_read: HashMap::new(),
            alias_copies: HashMap::new(),
            covered: Default::default(),
            covered_queue: Default::default(),
            covered_clear: std::env::var("BAREMETAL_COVERED_CLEAR").as_deref() != Ok("0"),
            covered_history: Default::default(),
            memory_logged: None,
            reread_placed: std::env::var("BAREMETAL_PLACED_AGAIN").as_deref() == Ok("1"),
            stale: Default::default(),
            queues: HashMap::new(),
            fences: HashMap::new(),
            requested: HashMap::new(),
            waiting: HashMap::new(),
            hold_limit: parse_hold_limit(std::env::var("BAREMETAL_HOLD_LIMIT").ok().as_deref()),
            held: Held::new(),
            actions: HashMap::new(),
            unmade: 0,
            next_action: 0,
            stats: Stats::default(),
        }
    }

    fn queue(&mut self, key: usize) -> Result<Rc<B::Queue>, String> {
        if let Some(q) = self.queues.get(&key) {
            return Ok(q.clone());
        }
        let q = Rc::new(self.host.backend.create_queue()?);
        self.queues.insert(key, q.clone());
        Ok(q)
    }

    /// The backend fence of title fence `key`, made with `initial` the first time.
    pub fn fence(&mut self, key: usize, initial: u64) -> Result<Rc<B::Fence>, String> {
        if let Some(f) = self.fences.get(&key) {
            return Ok(f.clone());
        }
        let f = Rc::new(self.host.backend.create_fence(initial)?);
        self.fences.insert(key, f.clone());
        Ok(f)
    }

    /// The title released fence `key`.
    pub fn forget_fence(&mut self, key: usize) {
        self.fences.remove(&key);
        self.requested.remove(&key);
    }

    /// The title released queue `key`; held work stays held (the title does not do it).
    pub fn forget_queue(&mut self, key: usize) {
        self.queues.remove(&key);
        self.back.forget_queue(key);
    }

    /// Every title fence with a backend fence and the value it has completed: what the title's own
    /// copy of the value (read from memory) is raised to.
    pub fn completed(&mut self) -> Vec<(usize, u64)> {
        let values: Vec<(usize, u64)> = self
            .fences
            .iter()
            .map(|(k, f)| (*k, self.host.backend.completed(f)))
            .collect();
        for &(key, done) in &values {
            if self.requested.get(&key).is_some_and(|&(want, _)| done >= want) {
                self.requested.remove(&key);
            }
        }
        // After the values are read: the work they cover is done, so what it wrote is in title
        // memory before the title sees them.
        self.copy_back();
        values
    }

    /// Fence `key`'s completed value (made with `initial` if it has no backend fence yet).
    pub fn fence_value(&mut self, key: usize, initial: u64) -> u64 {
        let value = match self.fence(key, initial) {
            Ok(f) => self.host.backend.completed(&f),
            Err(_) => initial,
        };
        // As in `completed`: read first, then copy back.
        self.copy_back();
        value
    }

    /// `ID3D12Fence::Signal`: the value is reached now; queues waiting for it go on.
    pub fn signal_cpu(&mut self, key: usize, initial: u64, value: u64) {
        if let Ok(f) = self.fence(key, initial) {
            self.host.backend.signal(&f, value);
        }
        self.pump();
    }

    /// Whether fence `key` reached `value`; pumps held work first, so that a wait for a fence
    /// signalled behind a memory-value wait can make progress when the caller polls.
    pub fn try_wait(&mut self, key: usize, initial: u64, value: u64) -> bool {
        self.pump();
        self.fence_value(key, initial) >= value
    }

    /// `ExecuteCommandLists` on title queue `queue`: the lists' segments join what the queue holds
    /// and whatever may run goes to the GPU.
    pub fn submit(&mut self, queue: usize, segments: Vec<(NativeList<B>, Vec<Wait>)>) {
        let named = self.keep_named(segments.iter().map(|(l, _)| l));
        #[cfg(target_os = "macos")]
        self.keep_heap_draw_sources(segments.iter().map(|(l, _)| l));
        self.sync_dirty();
        self.submit_synced(queue, segments);
        self.let_named_go(named);
    }

    /// [`Self::submit`] once the textures are in step with title memory ([`Self::sync_dirty`]).
    pub fn submit_synced(&mut self, queue: usize, segments: Vec<(NativeList<B>, Vec<Wait>)>) {
        for (list, waits) in segments {
            self.stats.segments += 1;
            let waits: Vec<ValueWait> = waits.into_iter().map(Into::into).collect();
            self.held.push(queue, Item::Segment(Rc::new(list), waits));
        }
        // After the lists: what they wrote into objects that placed views of other formats read.
        if let Some(copies) = self.alias_copy_list() {
            self.stats.segments += 1;
            self.held.push(queue, Item::Segment(Rc::new(copies), Vec::new()));
        }
        self.pump();
    }

    /// `ID3D12CommandQueue::Signal`: retain the action at its queue's head
    /// until submission succeeds, including when no earlier work is held.
    pub fn signal_queue(&mut self, queue: usize, fence: usize, initial: u64, value: u64) {
        let r = self.requested.entry(fence).or_insert((0, std::time::Instant::now()));
        if value > r.0 {
            *r = (value, std::time::Instant::now());
        }
        let n = self.next_action;
        self.next_action += 1;
        let action = match (self.queue(queue), self.fence(fence, initial)) {
            (Ok(q), Ok(f)) => QueuedAction::Signal(q, f, value),
            (q, f) => {
                let error = q.err().or(f.err()).unwrap_or_default();
                tracing::warn!(%error, "a queue's fence signal has no backend queue or fence yet; retaining it");
                self.unmade += 1;
                QueuedAction::Unmade(queue, fence, initial, value)
            }
        };
        self.actions.insert(n, action);
        self.held.push(queue, Item::Signal(n, 0));
        self.pump();
    }

    /// Queue waits remain on the CPU until completion, including committed producers.
    pub fn wait_queue(&mut self, queue: usize, fence: usize, initial: u64, value: u64) {
        let Ok(f) = self.fence(fence, initial) else { return };
        if self.held.holds_work(queue) || self.host.backend.completed(&f) < value {
            let token = self.next_action;
            self.next_action += 1;
            self.waiting.insert(token, (fence, f));
            self.held.push(queue, Item::FenceWait(token, value));
        }
        self.pump();
    }

    /// A conservative O(1) summary published before releasing TITLE. GPU completion can
    /// discharge these obligations but cannot create one; every producer holds TITLE.
    #[cfg(target_os = "macos")]
    pub(super) fn timer_needed(&self) -> bool {
        !self.held.is_empty() || !self.requested.is_empty() || self.back.has_pending() || self.host.holds_fills()
    }

    /// Runs the heads of held queues that may run, until none can.
    pub fn pump(&mut self) {
        #[cfg(target_os = "macos")]
        let _pump = Timer::counted(Metric::Pump, Metric::Pumps);
        // Staged uploads outside TITLE (BAREMETAL_NATIVE_TEXTURE_UNLOCK_UPLOAD) pause the pump; the
        // pump that ends the pause pays the held value writes too.
        if self.texture_paths.uploading {
            return;
        }
        // Value writes of a submission that never committed, held for a fence value (#484).
        self.host.pay_held_fills();
        if self.held.is_empty() {
            return;
        }
        self.make_unmade_signals();
        let Title {
            host,
            queues,
            waiting,
            held,
            hold_limit,
            actions,
            stats,
            back,
            textures,
            copies_of,
            budget,
            cold_heap_evict,
            gpu_epoch,
            retired_epoch,
            queue_fences,
            pending_epochs,
            ..
        } = self;
        let memory = host.memory();
        let read = |address: u64, bytes: u8| read_title(&memory, address, bytes);
        let fence_of = |token: usize, waiting: &HashMap<usize, (usize, Rc<B::Fence>)>| {
            waiting.get(&token).map(|(key, f)| (*key, host.backend.completed(f)))
        };
        // A last resort, set by hand, against a wait nothing will satisfy (a GPU that stopped
        // reporting, a value write that was lost): the title's watchdog ends the run some 25 s
        // after its fences stop moving (#10), so a head held past `hold_limit` goes on as if its
        // wait held. Off unless `BAREMETAL_HOLD_LIMIT` is set: slow waits that go on by themselves
        // can be held nearly as long ([`parse_hold_limit`]).
        // shortcut: host policy, not console behaviour (a console wait is never broken); logged as
        // an error each time, so a run that needs it shows it.
        if let Some(limit) = *hold_limit {
            for b in held.break_held_longer_than(limit) {
                stats.broken += 1;
                tracing::error!(
                    "a held wait was broken after {:.1?} (last resort, BAREMETAL_HOLD_LIMIT): queue {:#x}, {} held, {}",
                    b.held_for,
                    b.queue,
                    b.items,
                    hold_text(&b.kind, &read, &|t| fence_of(t, waiting))
                );
                if let HoldKind::Fence { token, .. } = b.kind {
                    waiting.remove(&token);
                }
            }
        }
        let fence = |f: usize| {
            waiting
                .get(&f)
                .map_or(0, |(_, fence)| host.backend.completed(fence))
        };
        #[cfg(target_os = "macos")]
        let trace_heap = super::textures::bake::tracing_heap_draws();
        #[cfg(target_os = "macos")]
        let mut executed: Vec<Vec<Rc<NativeList<B>>>> = Vec::new();
        let mut run = |queue: usize, lists: Vec<Rc<NativeList<B>>>| {
            stats.pieces += 1;
            // A queue the title released while its work was held, or one that could not be made
            // when the work came, is made now: dropped, the work lost its value writes (#532).
            let q = match queues.get(&queue) {
                Some(q) => q.clone(),
                None => match host.backend.create_queue() {
                    Ok(q) => queues.entry(queue).or_insert(Rc::new(q)).clone(),
                    Err(e) => {
                        // Never reaches the GPU: paid on the CPU, as a submission that never
                        // committed is (`NativeHost::execute`).
                        let refs: Vec<&NativeList<B>> = lists.iter().map(|l| &**l).collect();
                        let paid = host.pay_fills_on_cpu(&refs);
                        stats.refused += 1;
                        tracing::warn!(error = %e, paid, "title work has no backend queue; its value writes were paid on the CPU");
                        return;
                    }
                },
            };
            let refs: Vec<&NativeList<B>> = lists.iter().map(|l| &**l).collect();
            let track_epochs = *cold_heap_evict && budget.limit > 0;
            let executed_named = track_epochs.then(|| host.resources_named(refs.iter().copied()));
            let ours = back.next(host, queue);
            let epoch_sig = if track_epochs {
                let entry = match queue_fences.entry(queue) {
                    std::collections::hash_map::Entry::Occupied(e) => Some(e.into_mut()),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        host.backend.create_fence(0).ok().map(|f| e.insert((Rc::new(f), 0)))
                    }
                };
                entry.map(|(f, v)| {
                    *v += 1;
                    (f.clone(), *v)
                })
            } else {
                None
            };
            let mut signals: Vec<(&B::Fence, u64)> = ours.iter().map(|(f, v)| (&**f, *v)).collect();
            if let Some((f, v)) = &epoch_sig {
                signals.push((&**f, *v));
            }
            match host.execute(&q, &refs, &[], &signals) {
                Ok(()) => {
                    back.submitted(host, textures, ours);
                    if let Some(named) = executed_named {
                        *gpu_epoch += 1;
                        let epoch = *gpu_epoch;
                        let serial = budget.serial;
                        for key in named {
                            let owner = copies_of.get(&key).map_or(key, |&(o, _)| o);
                            if let Some(t) = textures.get_mut(&owner) {
                                t.used = serial;
                                t.last_named_epoch = epoch;
                            }
                        }
                        if !queue_fences.is_empty() {
                            while let Some((_, fences)) = pending_epochs.front() {
                                if !fences.iter().all(|(f, v)| host.backend.completed(f) >= *v) {
                                    break;
                                }
                                let (e, _) = pending_epochs.pop_front().expect("front exists");
                                *retired_epoch = (*retired_epoch).max(e);
                            }
                            if pending_epochs.len() >= 256 {
                                pending_epochs.pop_front();
                            }
                            pending_epochs
                                .push_back((epoch, queue_fences.values().cloned().collect()));
                        }
                    }
                    #[cfg(target_os = "macos")]
                    if trace_heap {
                        executed.push(lists);
                    }
                }
                Err(e) => {
                    host.take_written();
                    stats.refused += 1;
                    tracing::warn!(error = %e, "a piece of title work was refused");
                    if let Some((f, v)) = &epoch_sig {
                        host.backend.signal(f, *v);
                    }
                }
            }
        };
        let mut signal = |n: usize, _: u64| {
            match actions.get(&n) {
                Some(QueuedAction::Signal(q, f, value)) => {
                    if let Err(e) = host.execute(q, &[], &[], &[(&**f, *value)]) {
                        tracing::warn!(error = %e, "a held fence signal was not queued; retaining it for retry");
                        return false;
                    }
                }
                Some(QueuedAction::Present(queue, surface, planes)) => {
                    let planes: Vec<&B::Texture> = planes.iter().map(|t| &**t).collect();
                    match host.backend.try_present(queue, surface, &planes) {
                        Ok(false) => return false,
                        Ok(true) => {}
                        Err(e) => tracing::warn!(error = %e, "a held present was not queued"),
                    }
                }
                Some(QueuedAction::Unmade(..)) => return false,
                None => {}
            }
            actions.remove(&n);
            true
        };
        let done = held.pump(&mut World {
            read: &read,
            fence: &fence,
            run: &mut run,
            signal: &mut signal,
        });
        stats.waited += done.waited.len() as u64;
        if env_set!("BAREMETAL_TRACE_HOLD") {
            // Value and fence waits each time; a signal or present only once it has been held a
            // second: a present waits for a drawable most frames, and those lines would bury the
            // rest (a headless run of 3,200 frames had 3,202 of them against 31 value waits).
            for (queue, kind) in done.held.iter().filter(|(_, k)| !matches!(k, HoldKind::Action { .. })) {
                let what = hold_text(kind, &read, &|t| fence_of(t, waiting));
                tracing::info!("hold: queue {queue:#x} held on {what}");
            }
            for (queue, kind, held_for) in &done.released {
                if matches!(kind, HoldKind::Action { .. }) && *held_for < TRACE_ACTION_HOLD {
                    continue;
                }
                let what = hold_text(kind, &read, &|t| fence_of(t, waiting));
                tracing::info!("hold: queue {queue:#x} released after {held_for:.1?} ({what})");
            }
        }
        for token in done.retired_waits {
            waiting.remove(&token);
        }
        #[cfg(target_os = "macos")]
        if !executed.is_empty() {
            self.trace_heap_draws(&executed);
        }
    }

    /// The backend queue of each title queue made so far.
    pub fn backend_queues(&self) -> impl Iterator<Item = (usize, &B::Queue)> {
        self.queues.iter().map(|(k, q)| (*k, &**q))
    }

    /// Queues whose head has been held longer than `limit`: a line each, with the waits that do
    /// not hold (address, comparison, reference, mask, current value).
    pub fn stuck(&self, limit: std::time::Duration) -> Vec<String> {
        let mut out: Vec<String> = self
            .requested
            .iter()
            .filter_map(|(k, &(want, since))| {
                let f = self.fences.get(k)?;
                let done = self.host.backend.completed(f);
                (done < want && since.elapsed() >= limit)
                    .then(|| format!("fence {k:#x}: signal of {want} requested {:.1?} ago, GPU at {done}", since.elapsed()))
            })
            .collect();
        let memory = self.host.memory();
        let read = |address: u64, bytes: u8| read_title(&memory, address, bytes);
        let fence = |token: usize| self.waiting.get(&token).map(|(key, f)| (*key, self.host.backend.completed(f)));
        out.extend(self
            .held
            .holds(&read)
            .into_iter()
            .filter(|h| h.held_for >= limit)
            .map(|h| {
                format!(
                    "queue {:#x}: {} held, head for {:.1?}, {}",
                    h.queue,
                    h.items,
                    h.held_for,
                    hold_text(&h.kind, &read, &fence)
                )
            }));
        out
    }

    /// Gives the host the app's drawable layer (`CAMetalLayer` on Metal, by address): frames the
    /// title presents are shown there from now on.
    pub fn set_surface(&mut self, layer: *mut std::ffi::c_void) -> Result<(), String> {
        self.surface = Some(Rc::new(self.host.backend.create_surface(layer)?));
        Ok(())
    }

    /// `PresentX`: show title textures `keys` after all earlier work on `queue`, including held
    /// work: the first under the others, each later one blended over by its alpha.
    /// `Ok(true)` means accepted (possibly deferred); deferred errors are logged by pump.
    /// `Ok(false)` when there is no surface or the title has none of these textures.
    pub fn present(&mut self, queue: usize, keys: &[usize]) -> Result<bool, String> {
        self.pump();
        if self.surface.is_none() {
            return Ok(false);
        }
        let tex: Vec<_> = keys.iter().filter_map(|&k| self.texture_of(k)).collect();
        if tex.is_empty() {
            return Ok(false);
        }
        let q = self.queue(queue)?;
        if let Some(surface) = &self.surface {
            let n = self.next_action;
            self.next_action += 1;
            self.actions.insert(n, QueuedAction::Present(q, surface.clone(), tex));
            self.held.push(queue, Item::Signal(n, 0));
        }
        self.pump();
        Ok(true)
    }

    /// The surface presented to (to read the frame counter, say).
    pub fn surface(&self) -> Option<&B::Surface> {
        self.surface.as_deref()
    }

    /// Whether any queue holds work (a timer should test it again soon).
    pub fn holds(&self) -> bool {
        !self.held.is_empty()
    }

    /// Signals held without a backend queue or fence ([`QueuedAction::Unmade`]) become ordinary
    /// Signals once both can be made.
    fn make_unmade_signals(&mut self) {
        if self.unmade == 0 {
            return;
        }
        let unmade: Vec<(usize, usize, usize, u64, u64)> = self
            .actions
            .iter()
            .filter_map(|(&n, a)| match a {
                QueuedAction::Unmade(q, f, initial, value) => Some((n, *q, *f, *initial, *value)),
                _ => None,
            })
            .collect();
        for (n, queue, fence, initial, value) in unmade {
            if let (Ok(q), Ok(f)) = (self.queue(queue), self.fence(fence, initial)) {
                self.actions.insert(n, QueuedAction::Signal(q, f, value));
                self.unmade -= 1;
            }
        }
    }

    /// Makes sure title queue `key` has a backend queue before work is held for it.
    pub fn ensure_queue(&mut self, key: usize) -> Result<(), String> {
        self.queue(key).map(|_| ())
    }
}

/// The value a wait tests: from the pool when the address lies in one, else read from the
/// process's own memory (which may fault-free fail: the read is checked by the kernel).
fn read_title(memory: &PoolTable, address: u64, bytes: u8) -> Option<u64> {
    let n = usize::from(bytes.min(8));
    let at = match memory.resolve(address, n as u64) {
        Some((_, p)) => p,
        None => address as *const u8,
    };
    let mut v = [0u8; 8];
    crate::native::safe_read(at, &mut v[..n]).then(|| u64::from_le_bytes(v))
}

#[cfg(all(test, target_os = "macos"))]
mod scheduling_tests {
    use super::*;
    use baremetal_backend::backend::ComputeBackend;
    use baremetal_metal::metal::Metal;

    #[test]
    fn signalling_a_fence_releases_all_its_queued_wait_tokens() {
        let Some(metal) = baremetal_metal::msc::test_resource(Metal::new()) else { return };
        let mut title = Title::new(metal, Arc::new(PoolTable::default()));
        for _ in 0..1024 {
            title.wait_queue(1, 10, 0, 1);
        }
        title.wait_queue(2, 20, 0, 1);
        title.pump();
        title.pump();
        assert_eq!(title.waiting.len(), 1025);

        title.signal_cpu(10, 0, 1);
        assert!(!title.held.holds_work(1));
        assert!(title.held.holds_work(2));
        assert_eq!(title.waiting.len(), 1);
        title.signal_cpu(20, 0, 1);
        assert!(title.waiting.is_empty());
    }

    #[test]
    fn a_wait_retains_its_fence_across_release_and_address_reuse() {
        let Some(metal) = baremetal_metal::msc::test_resource(Metal::new()) else { return };
        let mut title = Title::new(metal, Arc::new(PoolTable::default()));
        title.ensure_queue(1).unwrap();
        let old = title.fence(10, 0).unwrap();
        let weak = Rc::downgrade(&old);
        title.wait_queue(1, 10, 0, 5);
        title.forget_fence(10);
        drop(old);
        assert!(weak.upgrade().is_some(), "queued wait owns the backend fence");
        title.signal_cpu(10, 0, 5); // A new fence at the same title address.
        assert!(title.held.holds_work(1), "the replacement must not satisfy the old wait");
        title.host.backend.signal(&weak.upgrade().unwrap(), 5);
        title.pump();
        assert!(!title.held.holds_work(1));
        assert!(weak.upgrade().is_none(), "completed waits release their retained fences");
    }

    #[test]
    fn a_committed_producer_does_not_put_an_unsatisfied_wait_on_metal() {
        let Some(metal) = baremetal_metal::msc::test_resource(Metal::new()) else { return };
        let mut title = Title::new(metal, Arc::new(PoolTable::default()));
        let producer = title.queue(1).unwrap();
        title.ensure_queue(2).unwrap();
        let gate = title.fence(10, 0).unwrap();
        // Deliberately stall a backend producer. A title wait must stay CPU-side even after
        // its signal commits; the same rule applies if this producer subsequently fails.
        title.host.execute(&producer, &[], &[(&gate, 1)], &[]).unwrap();
        title.signal_queue(1, 20, 0, 7);
        title.wait_queue(2, 20, 0, 7);
        assert!(title.held.holds_work(2));
        title.host.backend.signal(&gate, 1);
        let start = std::time::Instant::now();
        while title.held.holds_work(2) {
            assert!(start.elapsed() < std::time::Duration::from_secs(3));
            title.pump();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod timer_cpu_tests {
    use super::*;
    use crate::native::host::mirror_tests::Recording;
    use baremetal_backend::backend::ComputeBackend;

    #[test]
    fn timer_obligations_survive_holds_and_unsignalled_fences() {
        let mut t = Title::new(Recording::default(), Arc::new(PoolTable::default()));
        assert!(!t.timer_needed());
        t.signal_queue(1, 2, 0, 3);
        assert!(t.timer_needed(), "submission is not completion");
        t.completed();
        assert!(t.timer_needed());
        let f = t.fence(2, 0).unwrap();
        t.host.backend.signal(&f, 3);
        assert_eq!(t.completed(), vec![(2, 3)]);
        assert!(!t.timer_needed());
        t.wait_queue(1, 2, 0, 4);
        assert!(t.timer_needed(), "memory/fence waits must keep polling");
        t.signal_cpu(2, 0, 4);
        t.completed();
        assert!(!t.timer_needed());
        t.signal_queue(1, 3, 0, 1);
        assert!(t.timer_needed());
        t.forget_fence(3);
        assert!(!t.timer_needed());
    }

    /// A queue wait for a fence nothing signals holds its queue until `hold_limit`, then goes
    /// on (#10), counted; with no limit it stays held.
    #[test]
    fn a_wait_nothing_satisfies_is_broken_after_the_limit() {
        let mut t = Title::new(Recording::default(), Arc::new(PoolTable::default()));
        t.hold_limit = None;
        t.wait_queue(1, 2, 0, 5);
        for _ in 0..3 {
            t.pump();
        }
        assert!(t.holds(), "no limit: held for good");
        assert_eq!(t.stats.broken, 0);
        let line = &t.stuck(std::time::Duration::ZERO)[0];
        assert!(line.starts_with("queue 0x1: 1 held, head for ") && line.ends_with(", fence 0x2 wait for 5, GPU at 0"), "{line}");
        t.hold_limit = Some(std::time::Duration::ZERO);
        t.pump();
        assert!(!t.holds(), "the wait was broken");
        assert_eq!(t.stats.broken, 1);
        assert!(t.waiting.is_empty(), "the broken wait's fence is let go");
    }

    #[test]
    fn the_hold_limit_is_off_unless_set() {
        assert_eq!(parse_hold_limit(None), None);
        assert_eq!(parse_hold_limit(Some("0")), None);
        assert_eq!(parse_hold_limit(Some("soon")), None);
        assert_eq!(parse_hold_limit(Some(" 45 ")), Some(std::time::Duration::from_secs(45)));
    }
}
