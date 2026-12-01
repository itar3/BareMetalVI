//! Optional native-host wall-time accounting. Durations are inclusive, attributed when a
//! scope ends; GPU work is attributed when its completion handler runs. Relaxed swaps give
//! approximate interval boundaries across threads, not an atomic snapshot of the whole host.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static ORIGIN: OnceLock<Instant> = OnceLock::new();

#[inline]
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = baremetal_core::switches::TRACE_FRAME_TIME.on()
            || baremetal_core::switches::AB_SCHEDULE.var().is_ok_and(|s| !s.trim().is_empty());
        if on {
            let _ = ORIGIN.set(Instant::now());
        }
        on
    })
}

#[derive(Clone, Copy)]
enum Unit {
    Ms,
    Count,
}

macro_rules! metrics {
    ($($metric:ident => ($name:literal, $unit:ident)),+ $(,)?) => {
        #[derive(Clone, Copy)]
        pub enum Metric { $($metric),+ }
        const FIELDS: &[(&str, Unit)] = &[$(($name, Unit::$unit)),+];
    };
}

metrics! {
    LockHeld => ("lock_held", Ms),
    LockWait => ("lock_wait", Ms),
    LockTakes => ("lock_takes", Count),
    LockMaxHold => ("lock_max_hold", Ms),
    HoldSubmit => ("hold_submit", Ms),
    HoldSync => ("hold_sync", Ms),
    HoldTimer => ("hold_timer", Ms),
    HoldList => ("hold_list", Ms),
    HoldMirror => ("hold_mirror", Ms),
    HoldFence => ("hold_fence", Ms),
    HoldResource => ("hold_resource", Ms),
    HoldOther => ("hold_other", Ms),
    LockCpu => ("lock_cpu", Ms),
    LockSys => ("lock_sys", Ms),
    CpuSubmit => ("cpu_submit", Ms),
    CpuSync => ("cpu_sync", Ms),
    CpuTimer => ("cpu_timer", Ms),
    CpuOtherHolds => ("cpu_other_holds", Ms),
    SyncJobs => ("sync_jobs", Ms),
    SyncApplyProbes => ("sync_apply_probes", Ms),
    SyncUpload => ("sync_upload", Ms),
    SyncBegin => ("sync_begin", Ms),
    SyncPoolAliases => ("sync_pool_aliases", Ms),
    SyncBudget => ("sync_budget", Ms),
    SyncNamed => ("sync_named", Ms),
    SyncNamedScanHeld => ("sync_named_scan_held", Ms),
    SyncNamedEnsure => ("sync_named_ensure", Ms),
    BakeHeldScanned => ("bake_held_scanned", Count),
    BakeHeldSkipped => ("bake_held_skipped", Count),
    BakeHeldRevalidated => ("bake_held_revalidated", Count),
    BakeHeldChanged => ("bake_held_changed", Count),
    BakeSkipMissed => ("bake_skip_missed", Count),
    BakeHeldMissedSegs => ("bake_held_missed_segs", Count),
    BakeHeldRace => ("bake_held_race", Count),
    BakeHeldTwiceDiffers => ("bake_held_twice_differs", Count),
    BakeHeldTwiceMissed => ("bake_held_twice_missed", Count),
    BakeMemoHits => ("bake_memo_hits", Count),
    BakeMemoMissed => ("bake_memo_missed", Count),
    SyncSnapshot => ("sync_snapshot", Ms),
    TimerPump => ("timer_pump", Ms),
    TimerFences => ("timer_fences", Ms),
    Submits => ("submits", Count),
    OrderWait => ("order_wait", Ms),
    SyncProbe => ("sync_probe", Ms),
    PipeOfflock => ("pipe_offlock", Ms),
    PipeOfflocks => ("pipe_offlocks", Count),
    ProbeReads => ("probe_reads", Count),
    ProbeStale => ("probe_stale", Count),
    SyncPrepare => ("sync_prepare", Ms),
    PacketPrep => ("packet_prep", Ms),
    PacketCommands => ("packet_commands", Count),
    Pump => ("pump", Ms),
    Pumps => ("pumps", Count),
    Execute => ("execute", Ms),
    Executes => ("executes", Count),
    Prep => ("prep", Ms),
    Cmds => ("cmds", Count),
    Mirror => ("mirror", Ms),
    Mirrors => ("mirrors", Count),
    PoolLast => ("pool_last", Count),
    PoolSearch => ("pool_search", Count),
    BufferFast => ("buffer_fast", Count),
    BufferRetained => ("buffer_retained", Count),
    TableClean => ("table_clean", Count),
    TableScan => ("table_scan", Count),
    TableEntriesSkipped => ("table_entries_skipped", Count),
    MissCold => ("miss_cold", Count),
    MissEvicted => ("miss_evicted", Count),
    MissStale => ("miss_stale", Count),
    MissUncacheable => ("miss_uncacheable", Count),
    MissDisabled => ("miss_disabled", Count),
    MissConstant => ("miss_constant", Count),
    MissTyped => ("miss_typed", Count),
    MissBuffer => ("miss_buffer", Count),
    MissImage => ("miss_image", Count),
    MissSampler => ("miss_sampler", Count),
    MissNull => ("miss_null", Count),
    MissUnknown => ("miss_unknown", Count),
    MissEmpty => ("miss_empty", Count),
    MissForeign => ("miss_foreign", Count),
    MissDeadView => ("miss_dead_view", Count),
    MissUnregistered => ("miss_unregistered", Count),
    MirrorQuick => ("mirror_quick", Count),
    RecordLoads => ("record_loads", Count),
    RegionQueries => ("region_queries", Count),
    CacheWorking => ("cache_working", Count),
    CacheEntriesMax => ("cache_entries_max", Count),
    CacheEvictions => ("cache_evictions", Count),
    MirrorCached => ("mirror_cached", Count),
    MirrorSame => ("mirror_same", Count),
    StampRevalidated => ("stamp_revalidated", Count),
    MirrorBuffer => ("mirror_buffer", Count),
    MirrorTyped => ("mirror_typed", Count),
    MirrorImage => ("mirror_image", Count),
    MirrorSampler => ("mirror_sampler", Count),
    MirrorNull => ("mirror_null", Count),
    ViewMade => ("view_made", Count),
    ViewCached => ("view_cached", Count),
    TexbufMade => ("texbuf_made", Count),
    TexbufCached => ("texbuf_cached", Count),
    EntrySame => ("entry_same", Count),
    SetCommits => ("set_commits", Count),
    SetAdds => ("set_adds", Count),
    SetRemoves => ("set_removes", Count),
    SetCommit => ("set_commit", Ms),
    SafeReads => ("safe_reads", Count),
    SafeRead => ("safe_read", Ms),
    PlainReads => ("plain_reads", Count),
    KernelReads => ("kernel_reads", Count),
    ListFallback => ("list_fallback", Count),
    ListLocal => ("list_local", Count),
    MirrorBatches => ("mirror_batches", Count),
    MirrorsDeferred => ("mirrors_deferred", Count),
    DeviceMirrors => ("device_mirrors", Count),
    DeviceMirror => ("device_mirror", Ms),
    Realize => ("realize", Ms),
    Remirror => ("remirror", Ms),
    Remirrors => ("remirrors", Count),
    RefreshSpans => ("refresh_spans", Ms),
    Twin => ("twin", Ms),
    Backend => ("backend", Ms),
    Follow => ("follow", Ms),
    FollowVisited => ("follow_visited", Count),
    Released => ("released", Ms),
    Resident => ("resident", Ms),
    Build => ("build", Ms),
    Cbs => ("cbs", Count),
    PassesCompute => ("passes_compute", Count),
    PassesRender => ("passes_render", Count),
    PassesBlit => ("passes_blit", Count),
    PassesClear => ("passes_clear", Count),
    Dispatches => ("dispatches", Count),
    Draws => ("draws", Count),
    EncCompute => ("enc_compute", Ms),
    EncRender => ("enc_render", Ms),
    EncBlit => ("enc_blit", Ms),
    EncGate => ("enc_gate", Ms),
    Gates => ("gates", Count),
    Commit => ("commit", Ms),
    HeapSets => ("heap_sets", Ms),
    Gpu => ("gpu", Ms),
    Kernel => ("kernel", Ms),
    CbsDone => ("cbs_done", Count),
    CbLatency => ("cb_latency", Ms),
    CbLatencyMax => ("cb_latency_max", Ms),
    Present => ("present", Ms),
    Drawable => ("drawable", Ms),
    FenceWait => ("fence_wait", Ms),
    FenceWaits => ("fence_waits", Count),
    FencePolls => ("fence_polls", Count),
    TimerSkipped => ("timer_skipped", Count),
    TimerTicks => ("timer_ticks", Count),
    Segments => ("segments", Ms),
    Drain => ("drain", Ms),
    NoteWritten => ("note_written", Ms),
    Typed => ("typed", Ms),
    Args => ("args", Ms),
    MemoryTable => ("memory_table", Ms),
    MemoryTables => ("memory_tables", Count),
    MoreRecords => ("more_records", Ms),
    Texbuf => ("texbuf", Ms),
}

const N: usize = FIELDS.len();

struct Counters {
    values: [AtomicU64; N],
    gpu_first: AtomicU64,
    gpu_last: AtomicU64,
}

impl Counters {
    const fn new() -> Self {
        Self {
            values: [const { AtomicU64::new(0) }; N],
            gpu_first: AtomicU64::new(u64::MAX),
            gpu_last: AtomicU64::new(0),
        }
    }

    fn add(&self, metric: Metric, value: u64) {
        self.values[metric as usize].fetch_add(value, Relaxed);
    }

    fn max(&self, metric: Metric, value: u64) {
        self.values[metric as usize].fetch_max(value, Relaxed);
    }

    fn gpu_range(&self, first: u64, last: u64) {
        self.gpu_first.fetch_min(first, Relaxed);
        self.gpu_last.fetch_max(last, Relaxed);
    }

    fn snapshot(&self) -> Snapshot {
        let values = std::array::from_fn(|i| self.values[i].swap(0, Relaxed));
        let first = self.gpu_first.swap(u64::MAX, Relaxed);
        let last = self.gpu_last.swap(0, Relaxed);
        Snapshot {
            values,
            gpu_span: last.saturating_sub(first),
        }
    }
}

static TOTAL: Counters = Counters::new();

struct Snapshot {
    values: [u64; N],
    gpu_span: u64,
}

impl fmt::Display for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for ((name, unit), value) in FIELDS.iter().zip(self.values) {
            match unit {
                Unit::Ms => write!(f, " {name}={:.1}", value as f64 / 1_000_000.0)?,
                Unit::Count => write!(f, " {name}={value}")?,
            }
        }
        write!(f, " gpu_span={:.1}", self.gpu_span as f64 / 1_000_000.0)
    }
}

#[inline]
pub fn count(metric: Metric, n: u64) {
    if enabled() {
        TOTAL.add(metric, n);
    }
}

/// Largest observed value in the current frame interval (diagnostics only).
#[inline]
pub fn maximum(metric: Metric, n: u64) {
    if enabled() { TOTAL.max(metric, n); }
}

#[inline]
pub fn start() -> Option<Instant> {
    enabled().then(Instant::now)
}

fn nanos(time: Duration) -> u64 {
    time.as_nanos().min(u128::from(u64::MAX)) as u64
}

/// A disabled timer neither reads the clock nor updates counters. Counted scopes record
/// their time and count together on exit, including early returns and errors.
pub struct Timer {
    started: Option<Instant>,
    metric: Metric,
    count: Option<Metric>,
}

impl Timer {
    #[inline]
    pub fn new(metric: Metric) -> Self {
        Self {
            started: start(),
            metric,
            count: None,
        }
    }

    #[inline]
    pub fn counted(metric: Metric, count: Metric) -> Self {
        Self {
            started: start(),
            metric,
            count: Some(count),
        }
    }

    #[inline]
    pub fn started(&self) -> Option<Instant> {
        self.started
    }
}

impl Drop for Timer {
    #[inline]
    fn drop(&mut self) {
        if let Some(started) = self.started {
            TOTAL.add(self.metric, nanos(started.elapsed()));
            if let Some(count) = self.count {
                TOTAL.add(count, 1);
            }
        }
    }
}

thread_local! {
    /// This thread's CPU time (user, system) when it took TITLE ([`lock_acquired`]).
    static HOLD_CPU: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// The calling thread's CPU time so far, (user, system) in nanoseconds (`thread_info`; Mach
/// accounts page faults and system calls as system time, waits and sleeps as neither).
fn thread_cpu() -> (u64, u64) {
    #[cfg(target_os = "macos")]
    // SAFETY: `thread_info` of this thread's own port (no reference taken) into a
    // `thread_basic_info` of the count given.
    unsafe {
        let port = libc::pthread_mach_thread_np(libc::pthread_self());
        let mut info: libc::thread_basic_info = std::mem::zeroed();
        let mut count = libc::THREAD_BASIC_INFO_COUNT;
        if libc::thread_info(port, libc::THREAD_BASIC_INFO as u32, (&raw mut info).cast(), &mut count) == 0 {
            let ns = |t: libc::time_value_t| t.seconds as u64 * 1_000_000_000 + t.microseconds as u64 * 1_000;
            return (ns(info.user_time), ns(info.system_time));
        }
    }
    (0, 0)
}

/// Called just after TITLE.lock(), only when `start()` returned a timestamp.
pub fn lock_acquired(waiting: Instant) -> Instant {
    let held = Instant::now();
    TOTAL.add(Metric::LockWait, nanos(held.duration_since(waiting)));
    TOTAL.add(Metric::LockTakes, 1);
    HOLD_CPU.set(thread_cpu());
    held
}

/// Called immediately before the TITLE guard unlocks, on the thread that took it.
/// `lock_cpu` is the CPU the holders used while holding (`lock_sys` its system part): far
/// below `lock_held`, the holders were blocked or descheduled inside the lock.
pub fn lock_released(held: Instant, kind: Metric) {
    let ns = nanos(held.elapsed());
    TOTAL.add(Metric::LockHeld, ns);
    TOTAL.add(kind, ns);
    TOTAL.max(Metric::LockMaxHold, ns);
    let (u0, s0) = HOLD_CPU.get();
    let (u, s) = thread_cpu();
    let (du, ds) = (u.saturating_sub(u0), s.saturating_sub(s0));
    TOTAL.add(Metric::LockCpu, du + ds);
    TOTAL.add(Metric::LockSys, ds);
    let per_kind = match kind {
        Metric::HoldSubmit => Metric::CpuSubmit,
        Metric::HoldSync => Metric::CpuSync,
        Metric::HoldTimer => Metric::CpuTimer,
        _ => Metric::CpuOtherHolds,
    };
    TOTAL.add(per_kind, du + ds);
}

/// `BAREMETAL_TRACE_FRAME_TIME=2`: where the GPU's idle time
/// between command buffers goes, appended to the frame line (#23).
pub fn idle_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        enabled() && baremetal_core::switches::TRACE_FRAME_TIME.var().is_ok_and(|v| v.trim() == "2")
    })
}

/// Command buffers completed this frame: `[commit, GPU start, GPU end]` in host seconds.
static CBS: Mutex<Vec<[f64; 3]>> = Mutex::new(Vec::new());
static IN_FLIGHT: AtomicU64 = AtomicU64::new(0);
static IN_FLIGHT_MAX: AtomicU64 = AtomicU64::new(0);
/// Nanoseconds this frame: queue heads held on a memory value, on a fence, on an action (a
/// present waiting for its drawable, a signal retried); title fence events from
/// SetEventOnCompletion to set; the frame thread's sleep to the next origin tick.
static WAITS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

#[derive(Clone, Copy)]
pub enum Wait {
    HeldValue,
    HeldFence,
    HeldAction,
    Event,
    Origin,
}

pub fn waited(kind: Wait, time: Duration) {
    if idle_enabled() {
        WAITS[kind as usize].fetch_add(nanos(time), Relaxed);
    }
}

/// The host time (`CACurrentMediaTime`, the clock of `GPUStartTime`) of a commit about to happen,
/// 0 with the idle trace off. Counts the command buffer in flight.
pub fn commit_host_time() -> f64 {
    if !idle_enabled() {
        return 0.0;
    }
    let n = IN_FLIGHT.fetch_add(1, Relaxed) + 1;
    IN_FLIGHT_MAX.fetch_max(n, Relaxed);
    objc2_quartz_core::CACurrentMediaTime()
}

/// GPU idle split by cause over command buffers `[commit, start, end]` (seconds), in ms:
/// `(busy, idle_starved, idle_sched, sched_lat)`. A gap before a command buffer committed after
/// the GPU last went idle is starved (the GPU waited for the CPU) up to that commit; the rest of
/// the gap is the GPU's own (event waits, scheduling).
fn idle_split(cbs: &mut [[f64; 3]]) -> [f64; 4] {
    cbs.sort_by(|a, b| a[1].total_cmp(&b[1]));
    let (mut busy, mut starved, mut sched, mut lat) = (0.0, 0.0, 0.0, 0.0);
    let mut end = cbs.first().map_or(0.0, |c| c[1]);
    for &[commit, start, stop] in cbs.iter() {
        if start > end {
            let gap = start - end;
            let s = (commit - end).clamp(0.0, gap);
            starved += s;
            sched += gap - s;
        }
        busy += (stop - start.max(end)).max(0.0);
        end = end.max(stop);
        lat += (start - commit).max(0.0);
    }
    [busy * 1e3, starved * 1e3, sched * 1e3, lat * 1e3]
}

fn idle_report() -> String {
    let mut cbs = std::mem::take(&mut *CBS.lock().unwrap_or_else(|e| e.into_inner()));
    let [busy, starved, sched, lat] = idle_split(&mut cbs);
    let w: Vec<f64> = WAITS.iter().map(|w| w.swap(0, Relaxed) as f64 / 1e6).collect();
    let max = IN_FLIGHT_MAX.swap(IN_FLIGHT.load(Relaxed), Relaxed);
    format!(
        " gpu_busy={busy:.1} idle_starved={starved:.1} idle_sched={sched:.1} sched_lat={lat:.1} in_flight_max={max} held_value={:.1} held_fence={:.1} held_action={:.1} event_wait={:.1} origin_wait={:.1}",
        w[0], w[1], w[2], w[3], w[4]
    )
}

/// Only called by an enabled completion handler. Metal timestamps are seconds in one
/// monotonic clock domain; failed buffers may report zero or unavailable intervals.
/// `commit` is [`commit_host_time`] (0 with the idle trace off).
pub fn completed(
    latency: Duration,
    commit: f64,
    gpu_start: f64,
    gpu_end: f64,
    kernel_start: f64,
    kernel_end: f64,
) {
    TOTAL.add(Metric::CbsDone, 1);
    if commit > 0.0 {
        IN_FLIGHT.fetch_sub(1, Relaxed);
        if gpu_start > 0.0 && gpu_end >= gpu_start {
            CBS.lock().unwrap_or_else(|e| e.into_inner()).push([commit, gpu_start, gpu_end]);
        }
    }
    let latency = nanos(latency);
    TOTAL.add(Metric::CbLatency, latency);
    TOTAL.max(Metric::CbLatencyMax, latency);
    let valid = |first: f64, last: f64| {
        first.is_finite() && last.is_finite() && first > 0.0 && last >= first
    };
    if valid(gpu_start, gpu_end) {
        TOTAL.add(Metric::Gpu, ((gpu_end - gpu_start) * 1e9) as u64);
        TOTAL.gpu_range((gpu_start * 1e9) as u64, (gpu_end * 1e9) as u64);
    }
    if valid(kernel_start, kernel_end) {
        TOTAL.add(Metric::Kernel, ((kernel_end - kernel_start) * 1e9) as u64);
    }
}

/// The A/B settings used since this instant. An untagged report uses the launch settings.
#[derive(Clone, Copy)]
pub struct Phase {
    pub number: u64,
    pub started: Instant,
}

struct FrameLine<'a> {
    phase: Option<Phase>,
    now: Instant,
    wall: Duration,
    snapshot: &'a Snapshot,
}

impl fmt::Display for FrameLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "frame time: wall={:.1}", self.wall.as_secs_f64() * 1e3)?;
        if let Some(phase) = self.phase {
            let age = self.now.duration_since(phase.started);
            let settled = age.saturating_sub(self.wall) >= Duration::from_secs(5);
            write!(f, " ab_phase={} ab_settled={}", phase.number, u8::from(settled))?;
        }
        write!(f, "{}", self.snapshot)
    }
}

/// One line after the title lock and present timer drop. Report before changing A/B settings.
pub fn report(phase: Option<Phase>) {
    if !enabled() {
        return;
    }
    // Serialize reports only; writers keep using relaxed atomics without taking this mutex.
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let wall = now.duration_since(last.replace(now).unwrap_or(*ORIGIN.get().expect("enabled")));
    let snapshot = TOTAL.snapshot();
    let idle = if idle_enabled() { idle_report() } else { String::new() };
    let line = FrameLine { phase, now, wall, snapshot: &snapshot };
    tracing::warn!("{line}{idle}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_tags_the_completed_phase_and_excludes_intervals_that_overlap_warmup() {
        let started = Instant::now();
        let snapshot = Counters::new().snapshot();
        let line = |number: Option<u64>, elapsed_ms, wall_ms| {
            let phase = number.map(|number| Phase { number, started });
            let now = started + Duration::from_millis(elapsed_ms);
            let wall = Duration::from_millis(wall_ms);
            FrameLine { phase, now, wall, snapshot: &snapshot }.to_string()
        };
        assert!(line(None, 0, 16).starts_with("frame time: wall=16.0 lock_held=0.0"));
        assert!(line(Some(1), 5015, 16).starts_with("frame time: wall=16.0 ab_phase=1 ab_settled=0 "));
        assert!(line(Some(1), 5016, 16).starts_with("frame time: wall=16.0 ab_phase=1 ab_settled=1 "));
        assert!(line(Some(2), 16, 16).starts_with("frame time: wall=16.0 ab_phase=2 ab_settled=0 "));
    }

    #[test]
    fn add_and_snapshot_reset_totals_maxima_and_gpu_bounds() {
        // Local counters, independent of both the process environment and concurrent users.
        let counters = Counters::new();
        counters.add(Metric::Submits, 1);
        counters.add(Metric::Submits, 2);
        counters.add(Metric::LockHeld, 1_500_000);
        counters.add(Metric::LockHeld, 2_000_000);
        counters.max(Metric::LockMaxHold, 2_000_000);
        counters.max(Metric::LockMaxHold, 1_500_000);
        counters.gpu_range(10_000_000, 12_000_000);
        counters.gpu_range(9_000_000, 11_000_000);
        let snapshot = counters.snapshot();
        assert_eq!(snapshot.values[Metric::Submits as usize], 3);
        assert_eq!(snapshot.values[Metric::LockHeld as usize], 3_500_000);
        assert_eq!(snapshot.values[Metric::LockMaxHold as usize], 2_000_000);
        assert_eq!(snapshot.gpu_span, 3_000_000);
        let line = snapshot.to_string();
        assert!(line.contains(" lock_held=3.5"));
        assert!(line.contains(" submits=3 "));
        assert!(line.ends_with(" gpu_span=3.0"));
        let empty = counters.snapshot();
        assert_eq!(empty.values, [0; N]);
        assert_eq!(empty.gpu_span, 0);
        counters.gpu_range(20_000_000, 21_000_000);
        assert_eq!(counters.snapshot().gpu_span, 1_000_000);
    }

    #[test]
    fn submission_prep_timers_read_no_clock_and_stay_zero_with_tracing_off() {
        if enabled() {
            return; // Run with BAREMETAL_TRACE_FRAME_TIME set: nothing to check.
        }
        use Metric::*;
        let timed = [
            Segments,
            Drain,
            NoteWritten,
            Typed,
            Args,
            MoreRecords,
            Texbuf,
        ];
        for metric in timed {
            assert!(Timer::new(metric).started().is_none());
        }
        let table = Timer::counted(MemoryTable, MemoryTables);
        assert!(table.started().is_none());
        drop(table);
        for metric in timed.into_iter().chain([MemoryTable, MemoryTables]) {
            assert_eq!(TOTAL.values[metric as usize].load(Relaxed), 0);
        }
    }

    #[test]
    fn idle_gaps_are_split_into_waiting_for_the_cpu_and_the_gpus_own() {
        // [commit, start, end] in seconds, out of order as completion handlers report them.
        let mut cbs = [
            [0.009, 0.010, 0.012], // committed while the GPU was busy: 1 ms of its own wait
            [0.000, 0.001, 0.005],
            [0.004, 0.005, 0.009], // back to back with the first
            [0.020, 0.021, 0.022], // committed 8 ms after the GPU went idle: 8 starved, 1 own
            [0.020, 0.021, 0.0215], // overlaps the one before (another queue)
        ];
        let [busy, starved, sched, lat] = idle_split(&mut cbs);
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(near(busy, 11.0), "{busy}");
        assert!(near(starved, 8.0), "{starved}");
        assert!(near(sched, 2.0), "{sched}");
        assert!(near(lat, 5.0), "{lat}");
        assert_eq!(idle_split(&mut []), [0.0; 4]);
    }
}
