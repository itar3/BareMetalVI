//! `ORDERED_UPLOADS` (on unless 0): texture uploads ordered on the GPU timeline.
//!
//! The host fills its copies of the title's textures from title memory just before the submission
//! that needs them is encoded. Written by the CPU at that moment (`replaceRegion`), the texels land
//! while command buffers committed before may still sample the texture. Metal leaves that
//! undefined: the driver may convert a GPU-optimised layout under the reader, and a reader can mix
//! old and new texels. About 1,900 such uploads a second came in the cell, with the previous frame
//! still on the GPU.
//!
//! Here an upload into a texture GPU work may already read, made while title work is in flight, is
//! a blit instead. The texels go into a staging buffer, and before the next command buffer is made
//! the blits are committed as one command buffer of an upload queue. That buffer waits on the GPU
//! for every title command buffer in flight, and every command buffer made after it waits for it.
//! Work committed before reads the old texels, work after the new ones, and the CPU never waits.
//!
//! A texture no GPU work can read yet is still written by the CPU at once, so the first upload of
//! a new texture costs nothing more. Such a texture has no heap entry naming it, no blit or pass has
//! used it, and it is no target ([`Texture::seen`]). An upload made while no title work is in flight
//! and no staged upload is waiting is written at once too.
//!
//! No deadlock: a committed command buffer waits on the GPU only for work committed before it
//! (value waits go to the GPU once their producer was committed, fence waits are held on the CPU),
//! so the upload buffer, between "committed before" and "made after", closes no cycle. A title
//! command buffer that fails, or is given up as lost, never raises its done event on the GPU:
//! [`landed`] raises it from the CPU, or the upload buffer and everything after it would wait for
//! good. An upload buffer that fails raises its own event from the CPU the same way.

use super::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// `ORDERED_UPLOADS` (on unless 0).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::ORDERED_UPLOADS.on())
}

/// How long a CPU read of a texture waits for its staged uploads before it reads anyway.
const READBACK_LIMIT: Duration = Duration::from_secs(5);
/// Done events kept for reuse.
const FREE_MAX: usize = 256;
/// Seconds between two lines of upload counts.
const LINE_EVERY: Duration = Duration::from_secs(30);

/// The done event of each title command buffer in flight, by serial, with the value it raises at
/// its end; and the events of command buffers that completed, for reuse.
struct Done {
    open: BTreeMap<u64, (SharedEvent, u64)>,
    free: Vec<(SharedEvent, u64)>,
}

// SAFETY: Metal's shared events may be used from any thread; the lists are only touched under the
// mutex.
unsafe impl Send for Done {}

static DONE: std::sync::Mutex<Done> = std::sync::Mutex::new(Done { open: BTreeMap::new(), free: Vec::new() });

fn done() -> std::sync::MutexGuard<'static, Done> {
    DONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Staging buffers back from the upload command buffers that read them, by size (a power of two
/// from [`STAGING_MIN`] to [`STAGING_MAX`] bytes), reused instead of a new buffer per region:
/// making one was ~1% of the host thread with ~240 uploads a frame (8 Dec). Each region has a
/// buffer of its own, so uploads staged on several threads never share one.
struct StagingFree(HashMap<usize, Vec<Retained<ProtocolObject<dyn MTLBuffer>>>>, usize);

// SAFETY: Metal buffers may be used and released from any thread; the lists are only touched
// under the mutex.
unsafe impl Send for StagingFree {}

static STAGING_FREE: std::sync::Mutex<Option<StagingFree>> = std::sync::Mutex::new(None);
const STAGING_MIN: usize = 4 << 10;
const STAGING_MAX: usize = 16 << 20;
/// At most this many free buffers of one size, and this many bytes of free buffers in all. Two
/// frames of uploads are in flight before theirs come back (~500 regions, most of a few sizes):
/// with 32 a size, a third of the regions still made a buffer (PC16, 8 Dec).
const STAGING_KEEP: usize = 2048;
const STAGING_KEEP_BYTES: usize = 128 << 20;

/// The size a region of `len` bytes is staged in (0: too large to keep; a buffer of its own).
fn staging_size(len: usize) -> usize {
    let size = len.max(1).next_power_of_two().max(STAGING_MIN);
    if size > STAGING_MAX { 0 } else { size }
}

/// A free staging buffer of `size` bytes, if one is back.
fn take_staging(size: usize) -> Option<Retained<ProtocolObject<dyn MTLBuffer>>> {
    let mut free = STAGING_FREE.lock().unwrap_or_else(|e| e.into_inner());
    let f = free.as_mut()?;
    let buf = f.0.get_mut(&size)?.pop()?;
    f.1 -= size;
    Some(buf)
}

/// Staging buffers whose upload has run (or was written from the CPU): kept for the next regions
/// up to the limits, else let go.
fn give_back(bufs: Vec<Retained<ProtocolObject<dyn MTLBuffer>>>) {
    let mut free = STAGING_FREE.lock().unwrap_or_else(|e| e.into_inner());
    let f = free.get_or_insert_with(|| StagingFree(HashMap::default(), 0));
    for buf in bufs {
        let size = buf.length();
        if staging_size(size) != size || f.1 + size > STAGING_KEEP_BYTES {
            continue;
        }
        let list = f.0.entry(size).or_default();
        if list.len() < STAGING_KEEP {
            list.push(buf);
            f.1 += size;
        }
    }
}

/// One region of texels waiting for the next upload command buffer.
struct Staged {
    buf: Retained<ProtocolObject<dyn MTLBuffer>>,
    /// The region's bytes (the buffer may be larger: [`staging_size`]).
    len: usize,
    tex: Retained<ProtocolObject<dyn MTLTexture>>,
    mip: usize,
    slice: usize,
    origin: MTLOrigin,
    size: MTLSize,
    row: usize,
    image: usize,
    option: MTLBlitOption,
}

#[derive(Default)]
struct Uploads {
    queue: Option<Retained<ProtocolObject<dyn MTLCommandQueue>>>,
    event: Option<SharedEvent>,
    staged: Vec<Staged>,
    /// Per texture (its root's raw pointer), the value of the upload event its last upload raises.
    written_at: BTreeMap<usize, u64>,
    /// Upload command buffers not reported on yet: the value each raises and when it was committed.
    committed: std::collections::VecDeque<(u64, Instant)>,
}

// SAFETY: as `Done`.
unsafe impl Send for Uploads {}

static UPLOADS: std::sync::Mutex<Option<Uploads>> = std::sync::Mutex::new(None);
/// Regions staged and not committed yet.
static STAGED: AtomicUsize = AtomicUsize::new(0);
/// The value the newest upload command buffer raises (0: none committed yet), and the highest one
/// Metal has reported on (completed, or failed and raised from the CPU).
static RAISED: AtomicU64 = AtomicU64::new(0);
static LANDED: AtomicU64 = AtomicU64::new(0);

fn uploads() -> std::sync::MutexGuard<'static, Option<Uploads>> {
    UPLOADS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Counts for the line every [`LINE_EVERY`] (and the tests).
#[derive(Default)]
pub(crate) struct Counts {
    /// Written by the CPU: into a texture no GPU work had seen, with no work in flight, and under
    /// work in flight that may read it (the switch off, or no staging buffer).
    pub(crate) cpu_unseen: AtomicU64,
    pub(crate) cpu_idle: AtomicU64,
    pub(crate) cpu_racing: AtomicU64,
    /// Staged as GPU blits, their bytes, the time spent staging, and the upload command buffers.
    pub(crate) staged: AtomicU64,
    pub(crate) staged_bytes: AtomicU64,
    pub(crate) stage_ns: AtomicU64,
    pub(crate) flushes: AtomicU64,
    /// Staged bytes whose upload has not run yet, and the most at once since the last line.
    pub(crate) live_bytes: AtomicU64,
    pub(crate) live_peak: AtomicU64,
    /// CPU reads that waited for a staged upload, and how long in all.
    pub(crate) readback_waits: AtomicU64,
    pub(crate) readback_wait_us: AtomicU64,
    /// Upload command buffers Metal failed or never reported on (their event raised by the CPU).
    pub(crate) failed: AtomicU64,
}

pub(crate) static COUNTS: std::sync::LazyLock<Counts> = std::sync::LazyLock::new(Counts::default);

fn add(counter: &AtomicU64, n: u64) {
    counter.fetch_add(n, Ordering::Relaxed);
}

/// The texture whose memory `tex` is: a view's root parent, else itself (raw pointer).
fn root(tex: &ProtocolObject<dyn MTLTexture>) -> usize {
    let mut parent = tex.parentTexture();
    let mut key = tex as *const _ as *const u8 as usize;
    while let Some(p) = parent {
        key = Retained::as_ptr(&p) as *const u8 as usize;
        parent = p.parentTexture();
    }
    key
}

/// Whether title work is in flight, or a staged upload has not run yet.
fn busy() -> bool {
    STAGED.load(Ordering::Acquire) > 0
        || RAISED.load(Ordering::Acquire) > LANDED.load(Ordering::Acquire)
        || !flights().is_empty()
}

/// A region of `tex` (`mip`, `slice`, at `origin`, `size` texels) to fill with `data`, rows `row`
/// bytes apart and images `image` (0: a 1D row, or a 2D region). `seen`: GPU work may already read
/// the texture ([`Texture::seen`]); `blit_ok`: a blit takes these pitches. True when it was staged
/// for the GPU and is done; false when the caller writes it from the CPU now.
#[allow(clippy::too_many_arguments)]
pub(crate) fn upload(
    seen: bool,
    blit_ok: bool,
    tex: &ProtocolObject<dyn MTLTexture>,
    (mip, slice): (usize, usize),
    origin: MTLOrigin,
    size: MTLSize,
    data: &[u8],
    (row, image): (usize, usize),
    option: MTLBlitOption,
) -> bool {
    let busy = seen && busy();
    if busy && on() && blit_ok && stage(tex, (mip, slice), origin, size, data, (row, image), option) {
        line_maybe();
        return true;
    }
    let c = &*COUNTS;
    add(if !seen { &c.cpu_unseen } else if busy { &c.cpu_racing } else { &c.cpu_idle }, 1);
    line_maybe();
    false
}

/// Copies `data` into a new staging buffer and queues its blit for the next [`flush`].
fn stage(
    tex: &ProtocolObject<dyn MTLTexture>,
    (mip, slice): (usize, usize),
    origin: MTLOrigin,
    size: MTLSize,
    data: &[u8],
    (row, image): (usize, usize),
    option: MTLBlitOption,
) -> bool {
    let started = Instant::now();
    let Some(ptr) = NonNull::new(data.as_ptr().cast_mut().cast()) else { return false };
    let dev = tex.device();
    let cap = staging_size(data.len());
    let reused = (cap > 0).then(|| take_staging(cap)).flatten().or_else(|| {
        (cap > 0).then(|| dev.newBufferWithLength_options(cap, MTLResourceOptions::StorageModeShared)).flatten()
    });
    let buf = match reused {
        Some(buf) => {
            // SAFETY: the buffer is shared, at least `data.len()` bytes, and no GPU work reads it
            // (it came back from a finished upload or is new).
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buf.contents().as_ptr().cast::<u8>(), data.len()) };
            Some(buf)
        }
        // SAFETY: `data` holds `data.len()` bytes; Metal copies them now.
        None => unsafe { dev.newBufferWithBytes_length_options(ptr, data.len().max(1), MTLResourceOptions::StorageModeShared) },
    };
    let Some(buf) = buf else {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| tracing::warn!(bytes = data.len(), "ordered uploads: no staging buffer; written from the CPU under work in flight"));
        return false;
    };
    let bytes = data.len() as u64;
    {
        let mut u = uploads();
        let u = u.get_or_insert_with(Uploads::default);
        u.staged.push(Staged { buf, len: data.len(), tex: tex.retain(), mip, slice, origin, size, row, image, option });
        STAGED.store(u.staged.len(), Ordering::Release);
    }
    let c = &*COUNTS;
    add(&c.staged, 1);
    add(&c.staged_bytes, bytes);
    add(&c.stage_ns, started.elapsed().as_nanos() as u64);
    let live = c.live_bytes.fetch_add(bytes, Ordering::Relaxed) + bytes;
    c.live_peak.fetch_max(live, Ordering::Relaxed);
    true
}

/// Commits the staged blits as one command buffer of the upload queue, behind every title command
/// buffer in flight. Called before any command buffer is made ([`wait_in`]) and before a CPU read
/// ([`wait_written`]); command buffers are made and committed on one thread, so none commits
/// between the waits below and this commit.
pub(crate) fn flush() {
    if STAGED.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut guard = uploads();
    let Some(u) = guard.as_mut() else { return };
    let staged = std::mem::take(&mut u.staged);
    STAGED.store(0, Ordering::Release);
    let Some(first) = staged.first() else { return };
    let bytes: u64 = staged.iter().map(|s| s.len as u64).sum();
    let dev = first.tex.device();
    if u.queue.is_none() {
        u.queue = dev.newCommandQueue();
        crate::metal::queue_made();
    }
    if u.event.is_none() {
        u.event = dev.newSharedEvent().map(track_event);
    }
    let cb = u.queue.as_ref().and_then(|q| q.commandBuffer());
    let (Some(event), Some(cb)) = (u.event.clone(), cb) else {
        drop(guard);
        write_now(&staged, "no upload queue, event or command buffer");
        COUNTS.live_bytes.fetch_sub(bytes, Ordering::Relaxed);
        give_back(staged.into_iter().map(|s| s.buf).collect());
        return;
    };
    for (e, v) in done().open.values() {
        cb.encodeWaitForEvent_value(ProtocolObject::from_ref(&**e), *v);
    }
    // One encoder while each texture level comes once; a second write of the same level starts a
    // new encoder, which Metal orders after the first (the textures are tracked).
    let mut blit = cb.blitCommandEncoder();
    let mut levels = HashSet::default();
    for s in &staged {
        let key = (Retained::as_ptr(&s.tex) as *const u8 as usize, s.mip, s.slice);
        if !levels.insert(key) {
            if let Some(b) = blit.take() {
                b.endEncoding();
            }
            blit = cb.blitCommandEncoder();
            levels.clear();
            levels.insert(key);
        }
        let Some(b) = &blit else { break };
        // SAFETY: the staging buffer holds the region at these pitches (the caller checked them
        // against the texture, as for `replaceRegion`).
        unsafe {
            b.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin_options(
                &s.buf, 0, s.row, s.image, s.size, &s.tex, s.slice, s.mip, s.origin, s.option,
            );
        }
    }
    let Some(b) = blit else {
        drop(guard);
        write_now(&staged, "no blit encoder");
        COUNTS.live_bytes.fetch_sub(bytes, Ordering::Relaxed);
        give_back(staged.into_iter().map(|s| s.buf).collect());
        return;
    };
    b.endEncoding();
    let value = RAISED.load(Ordering::Acquire) + 1;
    cb.encodeSignalEvent_value(ProtocolObject::from_ref(&*event), value);
    let raise = event.clone();
    let back = std::cell::Cell::new(staged.iter().map(|s| s.buf.clone()).collect::<Vec<_>>());
    let handler = block2::RcBlock::new(move |cb: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
        // SAFETY: Metal passes the command buffer that completed.
        if let Some(error) = unsafe { cb.as_ref() }.error() {
            // Its event never rose on the GPU: every command buffer made after it waits for it.
            if raise.signaledValue() < value {
                raise.setSignaledValue(value);
            }
            add(&COUNTS.failed, 1);
            tracing::warn!(error = ?error, "ordered uploads: an upload command buffer failed; its textures keep their old texels");
        }
        COUNTS.live_bytes.fetch_sub(bytes, Ordering::Relaxed);
        // The blits have run (or failed): their staging buffers may take new regions.
        give_back(back.take());
        LANDED.fetch_max(value, Ordering::AcqRel);
    });
    // SAFETY: Metal retains the handler until it has run.
    unsafe { cb.addCompletedHandler(&*handler as *const _ as *mut _) };
    cb.commit();
    RAISED.store(value, Ordering::Release);
    add(&COUNTS.flushes, 1);
    for s in &staged {
        u.written_at.insert(root(&s.tex), value);
    }
    u.committed.push_back((value, Instant::now()));
    let landed = LANDED.load(Ordering::Acquire);
    while u.committed.front().is_some_and(|(v, _)| *v <= landed) {
        u.committed.pop_front();
    }
    if u.written_at.len() > 4096 {
        u.written_at.retain(|_, v| *v > landed);
    }
}

/// The staged regions written from the CPU after all (no upload command buffer could be made).
fn write_now(staged: &[Staged], why: &str) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| tracing::warn!(why, "ordered uploads: staged texels written from the CPU under work in flight"));
    for s in staged {
        add(&COUNTS.cpu_racing, 1);
        if s.tex.storageMode() == MTLStorageMode::Private {
            continue;
        }
        let Some(bytes) = NonNull::new(s.buf.contents().as_ptr()) else { continue };
        // SAFETY: the staging buffer holds the region at these pitches.
        unsafe {
            s.tex.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(
                MTLRegion { origin: s.origin, size: s.size }, s.mip, s.slice, bytes, s.row, s.image,
            )
        };
    }
}

/// `cb`, a command buffer made just now, waits on the GPU for the uploads committed before it
/// (the staged ones are committed first).
pub(crate) fn wait_in(cb: &ProtocolObject<dyn MTLCommandBuffer>) {
    if !on() {
        return;
    }
    flush();
    let raised = RAISED.load(Ordering::Acquire);
    if raised == 0 || LANDED.load(Ordering::Acquire) >= raised {
        return;
    }
    if let Some(event) = uploads().as_ref().and_then(|u| u.event.clone()) {
        cb.encodeWaitForEvent_value(ProtocolObject::from_ref(&*event), raised);
    }
}

/// Title command buffer `serial`, about to be committed, raises a done event at its end: what the
/// upload command buffers wait for.
pub(crate) fn note_commit(cb: &super::rec::Cb, dev: &ProtocolObject<dyn MTLDevice>, serial: u64) {
    if !on() {
        return;
    }
    let mut d = done();
    let (event, value) = match d.free.pop() {
        Some((event, value)) => (event, value + 1),
        None => match dev.newSharedEvent() {
            Some(event) => (track_event(event), 1),
            None => {
                static WARNED: std::sync::Once = std::sync::Once::new();
                WARNED.call_once(|| tracing::warn!("ordered uploads: no done event; an upload may not wait for a command buffer"));
                return;
            }
        },
    };
    cb.encodeSignalEvent_value(ProtocolObject::from_ref(&*event), value);
    d.open.insert(serial, (event, value));
}

/// Title command buffer `serial` was reported on. One that `failed` (or was given up as lost) never
/// raised its done event on the GPU: it is raised here, and the event is not used again, since the
/// GPU may still raise it.
pub(crate) fn landed(serial: u64, failed: bool) {
    let mut d = done();
    let Some((event, value)) = d.open.remove(&serial) else { return };
    if failed {
        if event.signaledValue() < value {
            event.setSignaledValue(value);
        }
    } else if d.free.len() < FREE_MAX {
        d.free.push((event, value));
    }
}

/// `recover_lost`: an upload command buffer Metal has not reported on for `anyway` raises its event
/// from the CPU (its blits may never run), so the command buffers made after it go on.
pub(crate) fn recover_lost(anyway: Duration) {
    let guard = uploads();
    let Some(u) = guard.as_ref() else { return };
    let landed = LANDED.load(Ordering::Acquire);
    let lost = u.committed.iter().filter(|(v, at)| *v > landed && at.elapsed() >= anyway).map(|(v, _)| *v).max();
    if let (Some(value), Some(event)) = (lost, &u.event) {
        if event.signaledValue() < value {
            event.setSignaledValue(value);
        }
        add(&COUNTS.failed, 1);
        LANDED.fetch_max(value, Ordering::AcqRel);
        tracing::error!(value, "ordered uploads: an upload command buffer was never reported on; later work no longer waits for it");
    }
}

/// Before the CPU reads `tex` back: its staged uploads are committed and have run (at most
/// [`READBACK_LIMIT`], then the read goes on with a warning).
pub(crate) fn wait_written(tex: &ProtocolObject<dyn MTLTexture>) {
    if !on() || (RAISED.load(Ordering::Acquire) == 0 && STAGED.load(Ordering::Acquire) == 0) {
        return;
    }
    let key = root(tex);
    let staged = uploads().as_ref().is_some_and(|u| u.staged.iter().any(|s| root(&s.tex) == key));
    if staged {
        flush();
    }
    let Some(value) = uploads().as_ref().and_then(|u| u.written_at.get(&key).copied()) else { return };
    if LANDED.load(Ordering::Acquire) >= value {
        return;
    }
    let started = Instant::now();
    while LANDED.load(Ordering::Acquire) < value {
        if started.elapsed() >= READBACK_LIMIT {
            tracing::warn!(waited_s = READBACK_LIMIT.as_secs(), "ordered uploads: a texture read back before its upload ran");
            break;
        }
        std::thread::sleep(Duration::from_micros(100));
    }
    add(&COUNTS.readback_waits, 1);
    add(&COUNTS.readback_wait_us, started.elapsed().as_micros() as u64);
}

/// Every [`LINE_EVERY`]: what the uploads since the last line did (then the counts start again).
fn line_maybe() {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    static NEXT_MS: AtomicU64 = AtomicU64::new(0);
    let start = *START.get_or_init(Instant::now);
    let now = start.elapsed().as_millis() as u64;
    let next = NEXT_MS.load(Ordering::Relaxed);
    if next == 0 {
        let _ = NEXT_MS.compare_exchange(0, now + LINE_EVERY.as_millis() as u64, Ordering::Relaxed, Ordering::Relaxed);
        return;
    }
    if now < next || NEXT_MS.compare_exchange(next, now + LINE_EVERY.as_millis() as u64, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let c = &*COUNTS;
    let take = |x: &AtomicU64| x.swap(0, Ordering::Relaxed);
    let live = c.live_bytes.load(Ordering::Relaxed);
    tracing::info!(
        on = on(),
        cpu_unseen = take(&c.cpu_unseen),
        cpu_idle = take(&c.cpu_idle),
        cpu_racing = take(&c.cpu_racing),
        staged = take(&c.staged),
        staged_mb = take(&c.staged_bytes) >> 20,
        stage_ms = take(&c.stage_ns) / 1_000_000,
        flushes = take(&c.flushes),
        live_peak_mb = c.live_peak.swap(live, Ordering::Relaxed) >> 20,
        readback_waits = take(&c.readback_waits),
        readback_wait_ms = take(&c.readback_wait_us) / 1000,
        failed = take(&c.failed),
        "texture uploads, last 30 s: CPU writes into textures no GPU work had seen (unseen), with none in flight (idle), \
         under work in flight that may read them (racing); blits staged behind that work (staged)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::{Region, page_size};
    use crate::metal::Fence;

    /// A 4x4 RGBA8 texture's 64 bytes, all `v`.
    const ROW: usize = 16;
    const LEN: usize = 64;

    fn texture(m: &Metal) -> Texture {
        m.create_texture(&TextureDesc::d2(Format::Rgba8Unorm, 4, 4)).unwrap()
    }

    /// Copies all of `tex` into `buf` at `at` on `q`, once `waits` hold, then raises `done` to 1.
    fn read_into(m: &Metal, q: &Queue, tex: &Texture, (buf, at): (&Buffer, *const u8), waits: &[(&Fence, u64)], done: &Fence) {
        let passes = [Pass::Blit(vec![BlitOp::CopyTextureToBuffer {
            src: tex,
            src_mip: 0,
            src_slice: 0,
            src_origin: [0, 0, 0],
            size: [4, 4, 1],
            dst: (buf, at),
            len: LEN,
            row_pitch: ROW,
            slice_pitch: LEN,
        }])];
        m.submit_passes(q, &PassSubmission { waits, passes: &passes, signals: &[(done, 1)] }).unwrap();
    }

    /// What `tex` holds, read by the CPU without waiting for anything.
    fn cpu_read(tex: &Texture) -> [u8; LEN] {
        let mut out = [0u8; LEN];
        let region = MTLRegion { origin: MTLOrigin { x: 0, y: 0, z: 0 }, size: MTLSize { width: 4, height: 4, depth: 1 } };
        // SAFETY: 4 rows of 16 bytes into a 64-byte array.
        unsafe { tex.tex.getBytes_bytesPerRow_fromRegion_mipmapLevel(NonNull::new(out.as_mut_ptr().cast()).unwrap(), ROW, region, 0) };
        out
    }

    /// Work committed before an upload and held on the GPU until after it still reads the texels it
    /// was committed with; work committed after reads the new ones, on another queue too. Written by
    /// the CPU at once, as before, the held work read the new texels.
    #[test]
    fn work_committed_before_an_upload_reads_the_old_texels() {
        // Declared first, so dropped after the region (a recovery of every flight must not pay
        // these copies once it is unmapped).
        let _flight = FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
        if !on() {
            eprintln!("ORDERED_UPLOADS=0; skipped");
            return;
        }
        let m = Metal::new().unwrap();
        let region = Region::new(page_size(), None).unwrap();
        let buf = m.wrap_title_memory(region.ptr, region.len).unwrap();
        // SAFETY: inside the region.
        let at = |o: usize| unsafe { region.ptr.add(o) as *const u8 };
        let (q1, q2) = (m.create_queue().unwrap(), m.create_queue().unwrap());
        let (gate, before, after) = (m.create_fence(0).unwrap(), m.create_fence(0).unwrap(), m.create_fence(0).unwrap());
        let tex = texture(&m);
        m.upload_texture(&tex, 0, 0, &[1; LEN], ROW, LEN);
        read_into(&m, &q1, &tex, (&buf, at(0)), &[(&gate, 1)], &before);
        m.upload_texture(&tex, 0, 0, &[2; LEN], ROW, LEN);
        read_into(&m, &q2, &tex, (&buf, at(LEN)), &[], &after);
        m.signal(&gate, 1);
        assert!(m.wait(&before, 1, 5000) && m.wait(&after, 1, 5000), "both copies ran");
        // SAFETY: inside the region; the GPU is done with it.
        let bytes = unsafe { std::slice::from_raw_parts(region.ptr, 2 * LEN) };
        assert_eq!(&bytes[..LEN], &[1; LEN], "the held work read the texels it was committed with");
        assert_eq!(&bytes[LEN..], &[2; LEN], "the work committed after the upload read the new texels");
    }

    /// An upload into a texture no GPU work has seen is written by the CPU at once, even while other
    /// work is in flight: the first upload of a new texture waits for nothing.
    #[test]
    fn an_upload_into_a_texture_no_work_has_seen_is_written_at_once() {
        let _flight = FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
        let m = Metal::new().unwrap();
        let region = Region::new(page_size(), None).unwrap();
        let buf = m.wrap_title_memory(region.ptr, region.len).unwrap();
        let q = m.create_queue().unwrap();
        let (gate, done) = (m.create_fence(0).unwrap(), m.create_fence(0).unwrap());
        let busy = texture(&m);
        read_into(&m, &q, &busy, (&buf, region.ptr as *const u8), &[(&gate, 1)], &done);
        assert!(busy.seen(), "a blit's texture is seen from its encode on");
        let fresh = texture(&m);
        assert!(!fresh.seen());
        m.upload_texture(&fresh, 0, 0, &[7; LEN], ROW, LEN);
        assert_eq!(cpu_read(&fresh), [7; LEN], "written before the upload call returned");
        m.signal(&gate, 1);
        assert!(m.wait(&done, 1, 5000));
    }

    /// A CPU read of a texture right after an upload staged behind held work commits that upload and
    /// waits for it: it returns the new texels, while the held work read the old ones.
    #[test]
    fn a_readback_after_a_staged_upload_returns_the_new_texels() {
        let _flight = FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
        if !on() {
            eprintln!("ORDERED_UPLOADS=0; skipped");
            return;
        }
        let m = Metal::new().unwrap();
        let region = Region::new(page_size(), None).unwrap();
        let buf = m.wrap_title_memory(region.ptr, region.len).unwrap();
        let q = m.create_queue().unwrap();
        let (gate, done) = (m.create_fence(0).unwrap(), m.create_fence(0).unwrap());
        let tex = texture(&m);
        m.upload_texture(&tex, 0, 0, &[1; LEN], ROW, LEN);
        read_into(&m, &q, &tex, (&buf, region.ptr as *const u8), &[(&gate, 1)], &done);
        m.upload_texture(&tex, 0, 0, &[3; LEN], ROW, LEN);
        assert_eq!(cpu_read(&tex), [1; LEN], "staged, not written yet");
        m.signal(&gate, 1);
        assert!(m.wait(&done, 1, 5000));
        let mut out = [0u8; LEN];
        m.read_texture(&tex, 0, 0, &mut out, ROW, LEN);
        assert_eq!(out, [3; LEN], "the readback waited for the staged upload");
        // SAFETY: inside the region; the GPU is done with it.
        assert_eq!(unsafe { std::slice::from_raw_parts(region.ptr, LEN) }, &[1; LEN]);
    }

    /// Two uploads of one level staged before one flush land in their order: the second wins.
    #[test]
    fn two_staged_uploads_of_one_level_land_in_order() {
        let _flight = FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
        if !on() {
            eprintln!("ORDERED_UPLOADS=0; skipped");
            return;
        }
        let m = Metal::new().unwrap();
        let region = Region::new(page_size(), None).unwrap();
        let buf = m.wrap_title_memory(region.ptr, region.len).unwrap();
        // SAFETY: inside the region.
        let at = |o: usize| unsafe { region.ptr.add(o) as *const u8 };
        let (q1, q2) = (m.create_queue().unwrap(), m.create_queue().unwrap());
        let (gate, before, after) = (m.create_fence(0).unwrap(), m.create_fence(0).unwrap(), m.create_fence(0).unwrap());
        let tex = texture(&m);
        read_into(&m, &q1, &tex, (&buf, at(0)), &[(&gate, 1)], &before);
        m.upload_texture(&tex, 0, 0, &[4; LEN], ROW, LEN);
        m.upload_texture(&tex, 0, 0, &[5; LEN], ROW, LEN);
        read_into(&m, &q2, &tex, (&buf, at(LEN)), &[], &after);
        m.signal(&gate, 1);
        assert!(m.wait(&before, 1, 5000) && m.wait(&after, 1, 5000));
        // SAFETY: inside the region; the GPU is done with it.
        assert_eq!(unsafe { std::slice::from_raw_parts(region.ptr.add(LEN), LEN) }, &[5; LEN]);
    }

    /// A staging buffer comes back once the upload that read it has run, and the next staged region
    /// is copied into it (no new buffer): the texels still land, round after round.
    #[test]
    fn a_staging_buffer_comes_back_and_takes_the_next_region() {
        let _flight = FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
        if !on() {
            eprintln!("ORDERED_UPLOADS=0; skipped");
            return;
        }
        let free = || {
            STAGING_FREE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|f| f.0.get(&STAGING_MIN).map(Vec::len)).unwrap_or(0)
        };
        let landed = || {
            let started = Instant::now();
            while LANDED.load(Ordering::Acquire) < RAISED.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let m = Metal::new().unwrap();
        let region = Region::new(page_size(), None).unwrap();
        let buf = m.wrap_title_memory(region.ptr, region.len).unwrap();
        // SAFETY: inside the region.
        let at = |o: usize| unsafe { region.ptr.add(o) as *const u8 };
        let q = m.create_queue().unwrap();
        let tex = texture(&m);
        for (round, v) in [(0usize, 6u8), (1, 7), (2, 8)] {
            let (gate, before, after) = (m.create_fence(0).unwrap(), m.create_fence(0).unwrap(), m.create_fence(0).unwrap());
            read_into(&m, &q, &tex, (&buf, at(2 * round * LEN)), &[(&gate, 1)], &before);
            let free_before = free();
            m.upload_texture(&tex, 0, 0, &[v; LEN], ROW, LEN);
            if round > 0 {
                assert_eq!(free(), free_before - 1, "round {round}: the region took a staging buffer that came back");
            }
            read_into(&m, &q, &tex, (&buf, at((2 * round + 1) * LEN)), &[], &after);
            m.signal(&gate, 1);
            assert!(m.wait(&before, 1, 5000) && m.wait(&after, 1, 5000));
            landed();
            // SAFETY: inside the region; the GPU is done with it.
            assert_eq!(unsafe { std::slice::from_raw_parts(region.ptr.add((2 * round + 1) * LEN), LEN) }, &[v; LEN], "round {round}");
            assert!(free() >= 1, "round {round}: the staging buffer is back once its upload has run");
        }
    }

    /// A command buffer Metal never reports on is paid by recovery, its done event too: the upload
    /// staged behind it, and the work behind that upload, then run without it.
    #[test]
    fn an_upload_behind_a_lost_command_buffer_runs_once_recovery_pays_it() {
        // A recovery with no age pays every flight of the process: the list taken for writing.
        let _flight = FLIGHTS_IN_TESTS.write().unwrap_or_else(|e| e.into_inner());
        if !on() {
            eprintln!("ORDERED_UPLOADS=0; skipped");
            return;
        }
        let m = Metal::new().unwrap();
        let region = Region::new(page_size(), None).unwrap();
        let buf = m.wrap_title_memory(region.ptr, region.len).unwrap();
        // SAFETY: inside the region.
        let at = |o: usize| unsafe { region.ptr.add(o) as *const u8 };
        let (q1, q2) = (m.create_queue().unwrap(), m.create_queue().unwrap());
        let (gate, held, after) = (m.create_fence(0).unwrap(), m.create_fence(0).unwrap(), m.create_fence(0).unwrap());
        let tex = texture(&m);
        read_into(&m, &q1, &tex, (&buf, at(0)), &[(&gate, 1)], &held);
        m.upload_texture(&tex, 0, 0, &[6; LEN], ROW, LEN);
        read_into(&m, &q2, &tex, (&buf, at(LEN)), &[], &after);
        assert!(!m.wait(&after, 1, 300), "behind the held work, through the upload");
        assert!(recover_lost_after(Duration::ZERO, Duration::ZERO) >= 1);
        // With no age every flight counts as lost, the copy too: its fence was paid from the CPU.
        // Its bytes come only from the GPU, once the upload behind the paid buffer has run.
        // SAFETY: inside the region; the GPU writes it whole or not yet.
        let copied = || unsafe { std::slice::from_raw_parts(region.ptr.add(LEN), LEN).iter().map(|b| std::ptr::read_volatile(b)).collect::<Vec<u8>>() };
        let start = Instant::now();
        while copied() != [6; LEN] && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(copied(), [6; LEN], "the upload and the work behind it ran");
        // The held buffer may still run: let it, before the region goes.
        m.signal(&gate, 1);
        let start = Instant::now();
        while !flights().is_empty() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
