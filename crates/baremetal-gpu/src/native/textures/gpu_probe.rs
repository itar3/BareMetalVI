//! Texture probes on the GPU (`BAREMETAL_GPU_TEXTURE_SYNC=1`).
//!
//! The CPU probes (`read_probes`) read each hot texture's sample windows and each blank texture's
//! windows with one `mach_vm_read_overwrite` call per 256-byte window: in a world run about 16,000
//! probes a frame, 63 ms of the submitting thread (s12, 1 Dec). Title pools are Metal buffers, so
//! the GPU reads the same windows through them and hashes them with the CPU's content hash, bit
//! for bit (`baremetal_metal::probe_gpu`). A submission hands the probe snapshot of
//! `Title::probe_jobs` to the GPU as one dispatch; the next submission that finds the round done
//! applies it with `apply_probes`, unchanged, before it takes the next snapshot (so the cursors
//! move on as they do with the CPU probes). A blank texture is written when the hash of its windows
//! is not the hash of as many zero bytes.
//!
//! A window over a gap in the pool table is title memory the title has not mapped (a streamed
//! texture's fine mips, a blank texture not streamed in yet): `safe_read` reads it as zeros, so the
//! GPU hashes zeros there without reading. Checked once per texture with the VM region query: if
//! any of it is readable after all, it is memory outside every pool (foreign), and that texture
//! stays on the CPU. On the CPU too: the glyph caches' whole probes (up to 4 MiB a texture; one
//! GPU thread per probe would take milliseconds). Those are read off the lock in the submission
//! that hands the round over and kept with it.
//!
//! The resolved windows (GPU addresses in the pools' buffers) of each texture are kept until the
//! pool table changes under the texture (`PoolTable::changed_since`): resolving them anew each time
//! cost about as much as the reads it replaces.

use super::*;
use baremetal_backend::backend::{ProbeRange, ProbeRound};
use baremetal_metal::frame_time::{self, Metric, Timer};
use std::sync::atomic::{AtomicU64, Ordering};

/// `BAREMETAL_GPU_TEXTURE_SYNC=1`, or `alternate` (A/B inside one run, [`active_now`]).
pub(in crate::native) fn enabled() -> bool {
    mode() != 0
}

/// 0 off, 1 on, 2 alternating.
fn mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("BAREMETAL_GPU_TEXTURE_SYNC").as_deref() {
        Ok("1") => 1,
        Ok("alternate") => 2,
        _ => 0,
    })
}

/// Seconds the GPU probes stay on, then off, in turn with `BAREMETAL_GPU_TEXTURE_SYNC=alternate`.
/// A world's scene drifts over minutes, so two runs' late windows show different scenes (s12 and
/// s15, 1 Dec: 1,091 against 1,950 draws a frame); neighbouring windows of one run show nearly the
/// same one. Each switch is logged with its time for the pairing.
const ALTERNATE_S: u64 = 15;

#[cfg(test)]
thread_local! {
    /// Tests: the GPU probes on for this thread whatever the environment says.
    static FORCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this submission probes on the GPU.
fn active_now() -> bool {
    #[cfg(test)]
    if FORCED.with(std::cell::Cell::get) {
        return true;
    }
    match mode() {
        1 => true,
        2 => {
            static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            static LAST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);
            let window = START.get_or_init(std::time::Instant::now).elapsed().as_secs() / ALTERNATE_S;
            let on = window.is_multiple_of(2);
            let was = LAST.swap(u8::from(on), Ordering::Relaxed);
            if was != u8::from(on) {
                if was < 2 {
                    log_pieces(usize::from(was));
                }
                tracing::info!(on, window, "GPU texture probes: alternate");
            }
            on
        }
        _ => false,
    }
}

/// What [`Title::hand_over_gpu_round`] made of a snapshot.
enum HandOver {
    /// A round on the GPU: its number, the pool table, and the entries the CPU reads.
    Round(u64, Arc<PoolTable>, Vec<CpuEntry>),
    /// Nothing for the GPU in it: the CPU reads it now.
    Cpu(ProbeJobs),
    /// The backend made no round.
    Unavailable(ProbeJobs),
}

/// `BAREMETAL_GPU_PROBE_VERIFY=1`: the GPU's probes are read on the CPU too, right after the round
/// is committed, and the answers that differ are counted (only writes between the two reads
/// should make any).
fn verifying() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("BAREMETAL_GPU_PROBE_VERIFY").as_deref() == Ok("1"))
}

/// A round Metal has not reported on after this long is given up; its textures come round again.
const GIVE_UP: std::time::Duration = std::time::Duration::from_secs(2);
/// Textures whose windows are kept at most; past it the cache starts again.
const CACHE_MAX: usize = 1 << 15;

/// One texture's resolved windows: GPU ranges, or `None` when it is probed on the CPU (`foreign`:
/// readable memory outside every pool; else a pool's buffer could not be made).
struct Cached {
    serial: u64,
    at: usize,
    size: usize,
    blank: bool,
    gpu: Option<(Vec<ProbeRange>, Vec<(usize, usize, usize)>)>,
    foreign: bool,
}

/// Whether any byte of `[at, at + len)` is mapped readable in this process: over a pool-table gap,
/// memory outside every pool, which the CPU reads and the GPU cannot.
fn any_readable(at: usize, len: usize) -> bool {
    use baremetal_platform::mem::{Protect, next_region};
    let end = at.saturating_add(len);
    let mut cur = at;
    while cur < end {
        let Some(r) = next_region(cur) else { return false };
        let start = cur.max(r.base);
        if start >= end {
            return false;
        }
        if r.protect.0 & Protect::READ.0 != 0 {
            return true;
        }
        let next = r.base.saturating_add(r.len);
        if next <= cur {
            return false;
        }
        cur = next;
    }
    false
}

/// Counts for the log line (`BAREMETAL_TRACE_TEXTURE_SYNC`) and the verify mode.
static ROUNDS: AtomicU64 = AtomicU64::new(0);
static GPU_PROBES: AtomicU64 = AtomicU64::new(0);
static CPU_PROBES: AtomicU64 = AtomicU64::new(0);
static BUILD_NS: AtomicU64 = AtomicU64::new(0);
static CACHE_MISSES: AtomicU64 = AtomicU64::new(0);
static VERIFIED: AtomicU64 = AtomicU64::new(0);
static MISMATCHES: AtomicU64 = AtomicU64::new(0);
static GIVEN_UP: AtomicU64 = AtomicU64::new(0);
/// Probes of hot textures an earlier whole read found partly unreadable, on the GPU.
static PARTIAL: AtomicU64 = AtomicU64::new(0);
/// Windows (or parts) over pool-table gaps, unreadable, hashed as zeros (at cache misses).
static GAP_ZEROS: AtomicU64 = AtomicU64::new(0);
/// Probes on the CPU because their texture has readable memory outside every pool, or because a
/// pool's buffer could not be made.
static CPU_FOREIGN: AtomicU64 = AtomicU64::new(0);
static CPU_WRAP: AtomicU64 = AtomicU64::new(0);

/// Where the probes' time under the host's lock goes, per mode (0: CPU probes, 1: GPU probes), to
/// tell what the GPU probes add there (s16: hold_sync +38 ms a frame with them on). Indices below;
/// logged per submission and cleared at each alternate switch ([`log_pieces`]).
static PIECES: [[AtomicU64; 9]; 2] = [const { [const { AtomicU64::new(0) }; 9] }; 2];
const SUBS: usize = 0;
const SNAPSHOT: usize = 1;
const APPLY: usize = 2;
const MISSES: usize = 3;
const ASSEMBLE: usize = 4;
const ENCODE: usize = 5;
const JOBS: usize = 6;
const JOB_KB: usize = 7;
const BUSY: usize = 8;

fn piece(mode: usize, at: usize, n: u64) {
    PIECES[mode][at].fetch_add(n, Ordering::Relaxed);
}

fn piece_since(mode: usize, at: usize, since: std::time::Instant) {
    piece(mode, at, since.elapsed().as_nanos() as u64);
}

fn piece_jobs(mode: usize, jobs: &[Job]) {
    piece(mode, JOBS, jobs.len() as u64);
    piece(mode, JOB_KB, jobs.iter().map(|j| j.size as u64).sum::<u64>() >> 10);
}

/// Logs mode `mode`'s pieces per submission (microseconds; jobs and KiB) and clears them.
fn log_pieces(mode: usize) {
    let p: Vec<u64> = PIECES[mode].iter().map(|a| a.swap(0, Ordering::Relaxed)).collect();
    let subs = p[SUBS].max(1);
    let us = |i: usize| p[i] / subs / 1000;
    tracing::info!(
        gpu = mode == 1,
        submissions = p[SUBS],
        snapshot_us = us(SNAPSHOT),
        apply_us = us(APPLY),
        misses_us = us(MISSES),
        assemble_us = us(ASSEMBLE),
        encode_us = us(ENCODE),
        jobs = p[JOBS] / subs,
        job_kb = p[JOB_KB] / subs,
        busy = p[BUSY],
        "GPU texture probes: pieces per submission"
    );
}

/// What a title keeps of the GPU probes.
#[derive(Default)]
pub(in crate::native) struct GpuProbes {
    pending: Option<Pending>,
    cache: HashMap<usize, Cached>,
    /// The pool-table generation the cache holds for.
    generation: u64,
    /// Rounds handed over so far (each pending round's number).
    rounds: u64,
    /// The backend made no round: the CPU probes from now on.
    unavailable: bool,
    /// The mode of the last `gpu_probe_jobs` (1: GPU), for [`PIECES`].
    mode: usize,
}

/// A round on the GPU.
struct Pending {
    number: u64,
    jobs: ProbeJobs,
    /// Per entry of `jobs.rounds`: its probe's index in the results and the length its windows
    /// hash (a blank probe compares with that many zeros), or `None` (read on the CPU).
    slots: [Vec<Option<(u32, u32)>>; 2],
    round: Box<dyn ProbeRound>,
    since: std::time::Instant,
    /// CPU time of the round: building it, and reading its CPU entries.
    spent: std::time::Duration,
    /// The CPU entries' samples, and (verify mode) the GPU entries' too, by entry; `None` until
    /// the submission that handed the round over has read them.
    cpu: Option<[Vec<Option<ProbeSample>>; 2]>,
}

/// One entry the CPU reads off the lock: round, index, and what reading needs.
struct CpuEntry {
    round: usize,
    index: usize,
    at: usize,
    size: usize,
    layout: Layout,
    partial: bool,
}

/// The off-lock work of a submission's GPU probes ([`GpuProbeWork::read`]).
#[derive(Default)]
pub(in crate::native) struct GpuProbeWork {
    /// Probes read on the CPU now and applied at once: the glyph caches, or all of them when no
    /// round could be made.
    now: Option<ProbeJobs>,
    /// The CPU entries of the round just handed over (its number and the pool table).
    round: Option<(u64, Arc<PoolTable>, Vec<CpuEntry>)>,
}

/// What [`GpuProbeWork::read`] read.
pub(in crate::native) struct GpuProbeResults {
    now: Option<ProbeResults>,
    round: Option<(u64, Vec<(usize, usize, ProbeSample)>, std::time::Duration)>,
}

impl GpuProbeWork {
    /// Reads, without the host's lock, what the CPU still reads.
    pub(in crate::native) fn read(self) -> GpuProbeResults {
        let now = self.now.map(read_probes);
        let round = self.round.map(|(number, memory, entries)| {
            let started = std::time::Instant::now();
            let mut scratch = Vec::new();
            let samples = entries
                .iter()
                .map(|e| (e.round, e.index, cpu_sample(&memory, e.round, e.at, e.size, &e.layout, e.partial, &mut scratch)))
                .collect();
            (number, samples, started.elapsed())
        });
        GpuProbeResults { now, round }
    }
}

/// The CPU's probe of one entry, as `read_probes` takes it.
fn cpu_sample(
    memory: &PoolTable,
    round: usize,
    at: usize,
    size: usize,
    layout: &Layout,
    partial: bool,
    scratch: &mut Vec<u8>,
) -> ProbeSample {
    if round == 0 {
        ProbeSample::Hot(probe_hash(Some(memory), at, size, Some(layout), false, partial, scratch))
    } else {
        ProbeSample::Blank(probe_nonzero(at, size, layout, scratch))
    }
}

/// A probe's answer in short, for the log: a hash's first word, or the blank answer.
fn sample_word(sample: ProbeSample) -> u64 {
    match sample {
        ProbeSample::Hot(h) | ProbeSample::Whole(h) => h.first_word(),
        ProbeSample::Blank(written) => u64::from(written),
    }
}

/// Whether `[at, at + size)` meets any of the sorted, merged ranges `changed`.
fn meets(changed: &[(usize, usize)], at: usize, size: usize) -> bool {
    let end = at.saturating_add(size);
    let i = changed.partition_point(|&(_, stop)| stop <= at);
    changed.get(i).is_some_and(|&(start, _)| start < end)
}

impl<B: PresentBackend + super::super::host::DescriptorBackend> Title<B> {
    /// Under the host's lock: applies a finished GPU round, then hands the next snapshot to the
    /// GPU (or, while a round is still running, takes only what the scanner and write marks found).
    /// Returns the textures to sync now and the off-lock work.
    pub(in crate::native) fn gpu_probe_jobs(&mut self) -> (Vec<Job>, GpuProbeWork) {
        let active = active_now() && !self.gpu_probes.unavailable;
        let mode = usize::from(active);
        self.gpu_probes.mode = mode;
        piece(mode, SUBS, 1);
        if !active {
            // The CPU probes, as without the switch; a round still running is let go.
            self.gpu_probes.pending = None;
            let t = std::time::Instant::now();
            let (jobs, snapshot) = self.probe_jobs();
            piece_since(0, SNAPSHOT, t);
            piece_jobs(0, &jobs);
            return (jobs, GpuProbeWork { now: Some(snapshot), round: None });
        }
        let mut jobs = Vec::new();
        let t = std::time::Instant::now();
        if let Some(results) = self.finished_gpu_round() {
            jobs = self.apply_probes(results);
        }
        piece_since(1, APPLY, t);
        if self.gpu_probes.pending.is_some() {
            let t = std::time::Instant::now();
            let mut keys: HashSet<usize> = jobs.iter().map(|j| j.key).collect();
            jobs.extend(self.dirty_jobs().into_iter().filter(|j| keys.insert(j.key)));
            piece_since(1, SNAPSHOT, t);
            piece(1, BUSY, 1);
            piece_jobs(1, &jobs);
            return (jobs, GpuProbeWork::default());
        }
        let t = std::time::Instant::now();
        let (initial, mut snapshot) = self.probe_jobs();
        piece_since(1, SNAPSHOT, t);
        let mut keys: HashSet<usize> = jobs.iter().map(|j| j.key).collect();
        jobs.extend(initial.into_iter().filter(|j| keys.insert(j.key)));
        piece_jobs(1, &jobs);
        let glyphs = std::mem::take(&mut snapshot.glyphs);
        let (serial, frame, budget) = (snapshot.serial, snapshot.frame, snapshot.budget);
        let work = match self.hand_over_gpu_round(snapshot) {
            HandOver::Round(number, memory, cpu) => {
                let now = (!glyphs.is_empty()).then(|| ProbeJobs {
                    memory: memory.clone(),
                    serial,
                    frame,
                    budget,
                    glyphs,
                    rounds: [Vec::new(), Vec::new()],
                });
                GpuProbeWork { now, round: Some((number, memory, cpu)) }
            }
            HandOver::Cpu(mut snapshot) => {
                snapshot.glyphs = glyphs;
                GpuProbeWork { now: Some(snapshot), round: None }
            }
            HandOver::Unavailable(mut snapshot) => {
                self.gpu_probes.unavailable = true;
                snapshot.glyphs = glyphs;
                GpuProbeWork { now: Some(snapshot), round: None }
            }
        };
        (jobs, work)
    }

    /// Under the host's lock, after [`GpuProbeWork::read`]: applies what the CPU read now and keeps
    /// the CPU entries' samples with their round.
    pub(in crate::native) fn apply_gpu_probe_work(&mut self, results: GpuProbeResults) -> Vec<Job> {
        if let Some((number, samples, spent)) = results.round
            && let Some(p) = self.gpu_probes.pending.as_mut().filter(|p| p.number == number)
        {
            let mut cpu = [vec![None; p.slots[0].len()], vec![None; p.slots[1].len()]];
            for (round, index, sample) in samples {
                cpu[round][index] = Some(sample);
            }
            p.cpu = Some(cpu);
            p.spent += spent;
        }
        let (mode, t) = (self.gpu_probes.mode, std::time::Instant::now());
        let jobs = results.now.map(|r| self.apply_probes(r)).unwrap_or_default();
        piece_since(mode, APPLY, t);
        piece_jobs(mode, &jobs);
        jobs
    }

    /// The pending round's results in snapshot order, once the GPU is done with it (`None` while
    /// it runs). A failed or given-up round is dropped.
    fn finished_gpu_round(&mut self) -> Option<ProbeResults> {
        let p = self.gpu_probes.pending.as_ref()?;
        let hashes = match p.round.finished() {
            None if p.since.elapsed() < GIVE_UP => return None,
            None => {
                GIVEN_UP.fetch_add(1, Ordering::Relaxed);
                self.gpu_probes.pending = None;
                return None;
            }
            Some(Err(e)) => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!("GPU texture probes: {e}; that round's textures come round again"));
                self.gpu_probes.pending = None;
                return None;
            }
            Some(Ok(h)) => h,
        };
        let p = self.gpu_probes.pending.take()?;
        let verify = verifying();
        let mut rounds = [Vec::new(), Vec::new()];
        let (mut gpu, mut cpu_n) = (0u64, 0u64);
        for (r, (entries, slots)) in p.jobs.rounds.into_iter().zip(&p.slots).enumerate() {
            for (i, (job, slot)) in entries.into_iter().zip(slots).enumerate() {
                let cpu = p.cpu.as_ref().and_then(|c| c[r][i]);
                let sample = match *slot {
                    Some((index, total)) => {
                        let hash = crate::native::content_hash::Hash::from_words(hashes[index as usize]);
                        let sample = if r == 0 {
                            ProbeSample::Hot(hash)
                        } else {
                            ProbeSample::Blank(hash != zeros_hash(total as usize))
                        };
                        if verify && let Some(c) = cpu {
                            VERIFIED.fetch_add(1, Ordering::Relaxed);
                            let same = match (sample, c) {
                                (ProbeSample::Hot(a), ProbeSample::Hot(b)) => a == b,
                                (ProbeSample::Blank(a), ProbeSample::Blank(b)) => a == b,
                                _ => false,
                            };
                            if !same {
                                // The first ones by texture: a key that comes back round after
                                // round disagrees for a reason, not a write between the reads.
                                if MISMATCHES.fetch_add(1, Ordering::Relaxed) < 40 {
                                    let windows = self.gpu_probes.cache.get(&job.key).and_then(|c| c.gpu.as_ref());
                                    tracing::info!(
                                        key = format_args!("{:#x}", job.key),
                                        blank = r == 1,
                                        at = format_args!("{:#x}", job.at),
                                        size = job.size,
                                        partial = job.partial,
                                        windows = windows.map_or(0, |w| w.0.len()),
                                        zero_windows = windows.map_or(0, |w| w.0.iter().filter(|x| x.zero != 0).count()),
                                        gpu = ?sample_word(sample),
                                        cpu = ?sample_word(c),
                                        "GPU texture probes: disagreement"
                                    );
                                }
                            }
                        }
                        gpu += 1;
                        sample
                    }
                    // Not read yet (the submission that handed the round over had no title):
                    // left for a later round.
                    None => match cpu {
                        Some(c) => {
                            cpu_n += 1;
                            c
                        }
                        None => continue,
                    },
                };
                rounds[r].push((job, sample));
            }
        }
        GPU_PROBES.fetch_add(gpu, Ordering::Relaxed);
        CPU_PROBES.fetch_add(cpu_n, Ordering::Relaxed);
        frame_time::count(Metric::ProbeReads, gpu + cpu_n);
        let n = ROUNDS.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_multiple_of(256) {
            if mode() == 1 {
                log_pieces(1);
            }
            let (g, c) = (GPU_PROBES.load(Ordering::Relaxed), CPU_PROBES.load(Ordering::Relaxed));
            tracing::info!(
                rounds = n,
                gpu_probes = g,
                cpu_probes = c,
                build_us = BUILD_NS.load(Ordering::Relaxed) / n / 1000,
                cache_misses = CACHE_MISSES.load(Ordering::Relaxed),
                cached = self.gpu_probes.cache.len(),
                verified = VERIFIED.load(Ordering::Relaxed),
                mismatches = MISMATCHES.load(Ordering::Relaxed),
                given_up = GIVEN_UP.load(Ordering::Relaxed),
                partial = PARTIAL.load(Ordering::Relaxed),
                gap_zeros = GAP_ZEROS.load(Ordering::Relaxed),
                cpu_foreign = CPU_FOREIGN.load(Ordering::Relaxed),
                cpu_wrap = CPU_WRAP.load(Ordering::Relaxed),
                "GPU texture probes"
            );
        }
        Some(ProbeResults {
            serial: p.jobs.serial,
            frame: p.jobs.frame,
            elapsed: [p.spent, std::time::Duration::ZERO],
            glyphs: Vec::new(),
            rounds,
        })
    }

    /// Resolves the snapshot's windows (cached per texture), commits them as one GPU round and
    /// keeps it pending; returns the entries the CPU reads. The snapshot back when the backend
    /// makes no round.
    fn hand_over_gpu_round(&mut self, snapshot: ProbeJobs) -> HandOver {
        let timer = Timer::new(Metric::SyncProbe);
        let started = std::time::Instant::now();
        let memory = snapshot.memory.clone();
        let probes = &mut self.gpu_probes;
        // Windows over pages mapped differently since the cache was made are resolved again.
        let generation = memory.generation();
        match memory.changed_since(probes.generation) {
            Some(changed) if !changed.is_empty() => probes.cache.retain(|_, c| !meets(&changed, c.at, c.size)),
            Some(_) => {}
            None => probes.cache.clear(),
        }
        probes.generation = generation;
        if probes.cache.len() > CACHE_MAX {
            probes.cache.clear();
        }
        let t_misses = std::time::Instant::now();
        // Textures not cached: their windows, resolved under one lock of the pool table.
        let mut wanted: Vec<(usize, usize)> = Vec::new();
        let mut misses: Vec<(usize, usize, usize)> = Vec::new();
        for (r, entries) in snapshot.rounds.iter().enumerate() {
            for (i, job) in entries.iter().enumerate() {
                let fresh = probes.cache.get(&job.key).is_some_and(|c| {
                    c.serial == job.serial && c.at == job.at && c.size == job.size && c.blank == (r == 1)
                });
                if fresh {
                    continue;
                }
                let first = wanted.len();
                if r == 0 {
                    wanted.extend(probe_ranges(job.size, Some(&job.layout), false).0.into_iter().map(|(o, n)| (job.at + o, n)));
                } else {
                    let (w, count) = blank_ranges(job.size, &job.layout);
                    wanted.extend(w[..count].iter().map(|&(o, n)| (job.at + o, n)));
                }
                misses.push((r, i, wanted.len() - first));
            }
        }
        if !misses.is_empty() {
            CACHE_MISSES.fetch_add(misses.len() as u64, Ordering::Relaxed);
            let (mut pieces, mut counts) = (Vec::new(), Vec::new());
            memory.pieces(&wanted, &mut pieces, &mut counts);
            let (mut next_window, mut next_piece) = (0usize, 0usize);
            for (r, i, windows) in misses {
                let job = &snapshot.rounds[r][i];
                let mut ranges = Vec::new();
                let mut pools: Vec<(usize, usize, usize)> = Vec::new();
                let (mut foreign, mut ok) = (false, true);
                for (w, &count) in counts[next_window..next_window + windows].iter().enumerate() {
                    let mut title = wanted[next_window + w].0;
                    for &(len, piece) in &pieces[next_piece..next_piece + count as usize] {
                        match piece {
                            None if any_readable(title, len) => foreign = true,
                            None => {
                                GAP_ZEROS.fetch_add(1, Ordering::Relaxed);
                                ranges.push(ProbeRange { gpu: 0, len: len as u32, zero: 1 });
                            }
                            Some((id, base, pool_len, at)) => {
                                match self.host.pool_buffer(id, base, pool_len) {
                                    Ok(buf) => {
                                        let gpu = self.host.backend.gpu_address(&buf, at as *const u8);
                                        ranges.push(ProbeRange { gpu, len: len as u32, zero: 0 });
                                        if !pools.iter().any(|p| p.0 == id) {
                                            pools.push((id, base, pool_len));
                                        }
                                    }
                                    Err(_) => ok = false,
                                }
                            }
                        }
                        title += len;
                    }
                    next_piece += count as usize;
                }
                next_window += windows;
                let gpu = (ok && !foreign).then_some((ranges, pools));
                probes.cache.insert(job.key, Cached { serial: job.serial, at: job.at, size: job.size, blank: r == 1, gpu, foreign });
            }
        }
        piece_since(1, MISSES, t_misses);
        let t_assemble = std::time::Instant::now();
        // The round: GPU entries from the cache, the rest for the CPU.
        let (mut ranges, mut jobs) = (Vec::new(), Vec::new());
        let mut pools: Vec<(usize, usize, usize)> = Vec::new();
        let mut slots = [Vec::new(), Vec::new()];
        let mut cpu = Vec::new();
        let verify = verifying();
        for (r, entries) in snapshot.rounds.iter().enumerate() {
            for (i, job) in entries.iter().enumerate() {
                let cached = probes.cache.get(&job.key);
                let gpu = cached.and_then(|c| c.gpu.as_ref());
                match cached {
                    Some(c) if c.gpu.is_none() && c.foreign => CPU_FOREIGN.fetch_add(1, Ordering::Relaxed),
                    Some(c) if c.gpu.is_none() => CPU_WRAP.fetch_add(1, Ordering::Relaxed),
                    _ if r == 0 && job.partial => PARTIAL.fetch_add(1, Ordering::Relaxed),
                    _ => 0,
                };
                let slot = gpu.map(|(windows, used)| {
                    let index = jobs.len() as u32;
                    jobs.push([ranges.len() as u32, windows.len() as u32]);
                    ranges.extend_from_slice(windows);
                    for p in used {
                        if !pools.contains(p) {
                            pools.push(*p);
                        }
                    }
                    (index, windows.iter().map(|w| w.len).sum::<u32>())
                });
                if slot.is_none() || verify {
                    cpu.push(CpuEntry { round: r, index: i, at: job.at, size: job.size, layout: job.layout.clone(), partial: job.partial });
                }
                slots[r].push(slot);
            }
        }
        let buffers: Vec<_> = pools.iter().filter_map(|&(id, base, len)| self.host.pool_buffer(id, base, len).ok()).collect();
        let refs: Vec<&B::Buffer> = buffers.iter().map(|b| &**b).collect();
        piece_since(1, ASSEMBLE, t_assemble);
        if jobs.is_empty() {
            return HandOver::Cpu(snapshot);
        }
        let t_encode = std::time::Instant::now();
        let round = self.host.backend.probe_hashes(&refs, &ranges, &jobs);
        piece_since(1, ENCODE, t_encode);
        let Some(round) = round else {
            return HandOver::Unavailable(snapshot);
        };
        let probes = &mut self.gpu_probes;
        probes.rounds += 1;
        let number = probes.rounds;
        let spent = started.elapsed();
        BUILD_NS.fetch_add(spent.as_nanos() as u64, Ordering::Relaxed);
        probes.pending = Some(Pending {
            number,
            jobs: snapshot,
            slots,
            round,
            since: std::time::Instant::now(),
            spent,
            cpu: None,
        });
        drop(timer);
        HandOver::Round(number, memory, cpu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meets_finds_overlaps_in_sorted_ranges() {
        let changed = [(0x1000, 0x2000), (0x5000, 0x6000)];
        assert!(meets(&changed, 0x1800, 0x10));
        assert!(meets(&changed, 0x0, 0x1001));
        assert!(!meets(&changed, 0x0, 0x1000), "ends where a change starts");
        assert!(!meets(&changed, 0x2000, 0x3000), "between two");
        assert!(meets(&changed, 0x2000, 0x3001));
        assert!(!meets(&changed, 0x6000, 0x100), "after the last");
        assert!(!meets(&[], 0, usize::MAX));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod metal_tests {
    //! The GPU round against the CPU probes on one pool's memory: two titles with the same
    //! textures, one probing on the CPU (`read_probes`), one on the GPU, must come to the same
    //! dirty textures, hot windows, skips, blank flags and cursors.
    use super::*;
    use crate::native::memory::{PoolInfo, PoolObserver};
    use baremetal_backend::backend::ComputeBackend;
    use baremetal_formats::texture::{Desc, Swizzle};
    use baremetal_metal::mem::Alias;
    use baremetal_metal::metal::Metal;

    const POOL: usize = 4 << 20;

    fn desc(width: u32, height: u32, mips: u32, swizzle: Swizzle) -> Desc {
        Desc { dimension: Dimension::Tex2d, width, height, depth: 1, mips, element_bytes: 4, block: 1, samples: 1, swizzle }
    }

    #[allow(clippy::too_many_arguments)]
    fn tracked(
        pools: &PoolTable,
        at: *const u8,
        d: &Desc,
        key: usize,
        blank: bool,
        partial: bool,
        image: &Rc<<Metal as ResourceBackend>::Texture>,
    ) -> Tracked<Metal> {
        let layout = Layout::new(d).expect("layout");
        let size = layout.size as usize;
        // SAFETY: the test's own memory, `size` bytes at `at`.
        let mem = unsafe { std::slice::from_raw_parts(at, size) };
        let probe = probe_hash(Some(pools), at as usize, size, Some(&layout), false, partial, &mut Vec::new());
        Tracked {
            texture: image.clone(),
            info: TextureInfo {
                dimension: Dimension::Tex2d, format: 28, width: d.width, height: d.height, depth_or_layers: 1,
                flags: 0, layout, memory: at, size,
            },
            serial: key as u64 + 1, last: Some(crate::native::content_hash::hash(mem)), uploads: 2, uploaded_mips: 1,
            hot_until: if blank { 0 } else { u64::MAX / 2 }, probe: Some(probe), sampled_sees_writes: true,
            partial_rewrites: 0, unchanged_whole: 0, skipped: 0, partial, blank,
            target_views: Vec::new(), gpu_written: false, barrier_owned: false, used: 0,
            dropped: 0, host_bytes: 0, pool_origin: None, last_named_epoch: 0,
        }
    }

    fn state(t: &Title<Metal>) -> (Vec<usize>, usize, Vec<usize>, usize, Vec<(usize, u64, u32, bool)>) {
        let mut per: Vec<_> = t.textures.iter().map(|(&k, x)| (k, x.hot_until, x.skipped, x.blank)).collect();
        per.sort_unstable();
        (t.hot_keys.clone(), t.hot_cursor, t.blank_keys.clone(), t.blank_cursor, per)
    }

    fn cpu_round(t: &mut Title<Metal>) -> Vec<usize> {
        let (initial, jobs) = t.probe_jobs();
        assert!(initial.is_empty());
        let mut keys: Vec<_> = t.apply_probes(read_probes(jobs)).iter().map(|j| j.key).collect();
        keys.sort_unstable();
        keys
    }

    /// One GPU round: handed over, its CPU entries read, waited for, applied. Returns the dirty
    /// keys and how many entries the GPU probed.
    fn gpu_round(t: &mut Title<Metal>) -> (Vec<usize>, usize) {
        let (initial, work) = t.gpu_probe_jobs();
        assert!(initial.is_empty());
        let results = work.read();
        assert!(t.apply_gpu_probe_work(results).is_empty());
        let p = t.gpu_probes.pending.as_ref().expect("a round on the GPU");
        let on_gpu = p.slots.iter().flatten().filter(|s| s.is_some()).count();
        let started = std::time::Instant::now();
        while p.round.finished().is_none() {
            assert!(started.elapsed() < std::time::Duration::from_secs(20), "the round never finished");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let results = t.finished_gpu_round().expect("finished");
        let mut keys: Vec<_> = t.apply_probes(results).iter().map(|j| j.key).collect();
        keys.sort_unstable();
        (keys, on_gpu)
    }

    #[test]
    fn a_gpu_probe_round_decides_as_the_cpu_probes_do() {
        let (Ok(metal_a), Ok(metal_b)) = (Metal::new(), Metal::new()) else {
            eprintln!("no Metal device: skipped");
            return;
        };
        FORCED.with(|f| f.set(true));
        watch(|w| *w = Watch::default());
        let pools = Arc::new(PoolTable::default());
        let mut a = Title::new(metal_a, pools.clone());
        let mut b = Title::new(metal_b, pools.clone());
        let mem = Alias::new(POOL).expect("pool memory");
        let info = PoolInfo { id: 1, base: mem.primary as usize, len: POOL, memory_entry: None };
        pools.pool_created(&info);
        pools.mapped(mem.alias as usize, POOL, &info, 0);
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        // SAFETY: the pool's own mapping, POOL bytes; nothing reads it yet.
        unsafe { (0..POOL).for_each(|i| *mem.primary.add(i) = next() as u8) };
        let outside: Vec<u8> = (0..(64 << 10)).map(|_| next() as u8).collect();
        // (pool offset or None for memory outside every pool, desc, blank, partial)
        let specs = [
            (Some(0usize), desc(256, 256, 9, Swizzle::SW_64KB_S_X), false, false),
            (Some(0), desc(128, 128, 1, Swizzle::SW_4KB_S), false, false),
            (Some(0), desc(16, 16, 1, Swizzle::LINEAR), false, false),
            (Some(0), desc(64, 64, 7, Swizzle::SW_64KB_S_X), true, false),
            (Some(0), desc(128, 128, 1, Swizzle::SW_4KB_S), true, false),
            (Some(0), desc(128, 128, 1, Swizzle::SW_4KB_S), false, true),
            (None, desc(128, 128, 1, Swizzle::SW_4KB_S), false, false),
            (Some(0), desc(128, 128, 1, Swizzle::SW_4KB_S), true, false),
        ];
        let image = a.host.texture(&TextureDesc::d2(Format::Rgba8Unorm, 4, 4)).expect("a texture");
        let image_b = b.host.texture(&TextureDesc::d2(Format::Rgba8Unorm, 4, 4)).expect("a texture");
        let mut place = 0usize;
        let mut at_of = Vec::new();
        for (key, (offset, d, blank, partial)) in specs.iter().enumerate() {
            let size = Layout::new(d).unwrap().size as usize;
            let at = match offset {
                Some(_) => {
                    let off = place;
                    place = (place + size).next_multiple_of(64 << 10);
                    assert!(place <= POOL);
                    if *blank {
                        // SAFETY: inside the pool, `size` bytes at `off`.
                        unsafe { std::ptr::write_bytes(mem.primary.add(off), 0, size) };
                    }
                    // SAFETY: the alias shows the pool's pages at the same offsets.
                    unsafe { mem.alias.add(off) }.cast_const()
                }
                None => outside.as_ptr(),
            };
            at_of.push((at, size, offset.map(|_| at as usize - mem.alias as usize)));
            a.textures.insert(key, tracked(&pools, at, d, key, *blank, *partial, &image));
            b.textures.insert(key, tracked(&pools, at, d, key, *blank, *partial, &image_b));
            let keys = if *blank { (&mut a.blank_keys, &mut b.blank_keys) } else { (&mut a.hot_keys, &mut b.hot_keys) };
            keys.0.push(key);
            keys.1.push(key);
        }

        // Pages the title has not mapped: one 16 KiB page inside the partial texture 5 (its
        // samples at 16 and 24 KiB) and all of the blank texture 7, gone from the pool table and
        // unreadable in the title view, as unmapped title memory is.
        unsafe extern "C" {
            fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
        }
        for (key, off, len) in [(5usize, 16usize << 10, 16usize << 10), (7, 0, at_of[7].1)] {
            let (at, _, _) = at_of[key];
            let start = at as usize + off;
            pools.unmapped(start, len);
            // SAFETY: whole pages of the test's own alias mapping; nothing reads them meanwhile.
            assert_eq!(unsafe { mprotect(start as *mut _, len, 0) }, 0);
        }

        // 1. The same answers (texture 5 changed: its unmapped samples read as zeros now); 7
        // probes on the GPU, the texture outside every pool on the CPU.
        let cpu = cpu_round(&mut a);
        let (gpu, on_gpu) = gpu_round(&mut b);
        assert_eq!(on_gpu, 7, "every pool-backed texture, partial or unmapped too");
        assert_eq!(cpu, gpu);
        assert_eq!(cpu, vec![5], "the samples now unmapped");
        assert_eq!(state(&a), state(&b));

        // 2. Writes in a sampled window of each hot texture and in a blank one's middle window.
        let write = |key: usize, off: usize| {
            let (at, _, _) = at_of[key];
            // SAFETY: inside that texture's memory (pool alias or `outside`, both writable here).
            unsafe { *at.cast_mut().add(off) ^= 0x5A };
        };
        write(0, 0);
        write(1, 8192); // 16 pages: the samples are every second page
        write(2, 100);
        write(3, (at_of[3].1 / 2) & !4095);
        write(5, 0);
        write(6, 0);
        let cpu = cpu_round(&mut a);
        let (gpu, on_gpu) = gpu_round(&mut b);
        assert_eq!(on_gpu, 7);
        assert_eq!(cpu, vec![0, 1, 2, 3, 5, 6], "every written texture is dirty");
        assert_eq!(cpu, gpu);
        assert_eq!(state(&a), state(&b));

        // 3. A remap under texture 1 (its title pages now show pool offset 3 MiB): its cached
        // windows go and the GPU reads the new pages.
        let (_, size1, Some(off1)) = at_of[1] else { unreachable!() };
        let moved = 3 << 20;
        pools.mapped(mem.alias as usize + off1, size1, &info, moved);
        let _ = gpu_round(&mut b);
        let buf = b.host.pool_buffer(1, info.base, POOL).expect("the pool's buffer");
        // SAFETY: inside the pool's own mapping.
        let want = b.host.backend.gpu_address(&buf, unsafe { mem.primary.add(moved) });
        let cached = b.gpu_probes.cache.get(&1).and_then(|c| c.gpu.as_ref()).expect("texture 1 cached on the GPU");
        assert_eq!(cached.0[0].gpu, want, "its first window reads the remapped pages");
        FORCED.with(|f| f.set(false));
    }
}
