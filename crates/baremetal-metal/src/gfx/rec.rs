//! `ENCODE_THREAD` (off unless set): a submission's Metal calls made on an encoder thread.
//!
//! The host thread still decides everything a submission encodes (its passes, bindings,
//! barriers, fences and waits), but with the switch on the calls go into a recording ([`Cb`] and
//! the encoder wrappers) instead of into Metal. Where the command buffer was committed, the host
//! thread gives it its place in its queue (`enqueue`) and hands it, with the recording, to one
//! encoder thread, which makes the calls in order and commits it. Metal runs a queue's command
//! buffers in the order they were enqueued, so the GPU runs what it ran before; the host thread
//! goes on to the next submission instead of spending the driver's time (80% of the encoding
//! time, ~10% of the host thread, was inside Metal: PC15, 8 Dec).
//!
//! What the host learns from a commit is set up before the hand-off: the flight and its serial
//! (so `work_done` counts a handed-off command buffer as in flight, and nothing it uses is let go
//! before it has run), the completion handler, the queue's events. A recording holds every object
//! its calls name and copies the bytes they pass, so nothing the host does afterwards changes it.
//!
//! An encoder Metal will not make on the encoder thread drops its calls (counted, warned once);
//! the command buffer still commits with its waits and signals, so no queue waits for good.
//! Diagnostics that read encoders or command buffers back keep the direct path.
//!
//! `ENCODE_THREAD=inline` records and replays on the host thread at commit: a test of the
//! recording alone.

use objc2::Message;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::*;
use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub(crate) use super::rec_ops::EncOp;

/// How a submission's Metal calls are made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    /// As they are decided (the switch unset or 0).
    Direct,
    /// Recorded, then made on the host thread at commit (`inline`).
    Inline,
    /// Recorded, then made on the encoder thread (`1` or `on`).
    Thread,
}

/// `ENCODE_THREAD`.
pub(crate) fn mode() -> Mode {
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match baremetal_core::switches::ENCODE_THREAD.var().ok().as_deref().map(str::trim) {
        Some("1" | "on") => Mode::Thread,
        Some("inline") => Mode::Inline,
        _ => Mode::Direct,
    })
}

/// One command buffer's recorded calls and the bytes they pass.
#[derive(Default)]
pub(crate) struct Recording {
    ops: RefCell<Vec<Op>>,
    bytes: RefCell<Vec<u8>>,
}

impl Recording {
    pub(crate) fn push(&self, op: EncOp) {
        self.ops.borrow_mut().push(Op::Enc(op));
    }

    fn push_op(&self, op: Op) {
        self.ops.borrow_mut().push(op);
    }

    /// Copies `len` bytes from `p` (as Metal's `set*Bytes` takes them) into the arena: their place.
    pub(crate) fn bytes(&self, p: NonNull<c_void>, len: usize) -> usize {
        let mut b = self.bytes.borrow_mut();
        let at = b.len().next_multiple_of(16);
        b.resize(at, 0);
        // SAFETY: the caller passes `len` readable bytes at `p`, as Metal's call takes them.
        b.extend_from_slice(unsafe { std::slice::from_raw_parts(p.as_ptr().cast::<u8>(), len) });
        at
    }

    /// The `n` resources at `p` (as Metal's `useResources` takes them), held.
    pub(crate) fn resources(
        &self,
        p: NonNull<NonNull<ProtocolObject<dyn MTLResource>>>,
        n: usize,
    ) -> Box<[Retained<ProtocolObject<dyn MTLResource>>]> {
        // SAFETY: the caller passes `n` valid resource pointers at `p`, as Metal's call takes them.
        (0..n).map(|i| unsafe { p.as_ptr().add(i).read().as_ref() }.retain()).collect()
    }

    fn take(&self) -> (Vec<Op>, Vec<u8>) {
        (std::mem::take(&mut *self.ops.borrow_mut()), std::mem::take(&mut *self.bytes.borrow_mut()))
    }
}

/// One recorded call: an encoder's, or the command buffer's own.
pub(crate) enum Op {
    Enc(EncOp),
    BeginRender(Retained<MTLRenderPassDescriptor>),
    BeginCompute,
    BeginComputeType(MTLDispatchType),
    BeginComputeDesc(Retained<MTLComputePassDescriptor>),
    BeginBlit,
    BeginBlitDesc(Retained<MTLBlitPassDescriptor>),
    End,
    WaitEvent(Retained<ProtocolObject<dyn MTLEvent>>, u64),
    SignalEvent(Retained<ProtocolObject<dyn MTLEvent>>, u64),
    UseResidencySet(Retained<ProtocolObject<dyn MTLResidencySet>>),
}

/// The encoder a replay is making calls on.
pub(crate) enum Cur {
    None,
    Render(Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>),
    Compute(Retained<ProtocolObject<dyn MTLComputeCommandEncoder>>),
    Blit(Retained<ProtocolObject<dyn MTLBlitCommandEncoder>>),
    /// Metal did not make it: its calls are dropped.
    Refused,
}

/// A render encoder: Metal's, or calls recorded for one.
pub(crate) enum RenderEnc {
    Direct(Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>),
    Record(Rc<Recording>),
}

/// A compute encoder: Metal's, or calls recorded for one.
pub(crate) enum ComputeEnc {
    Direct(Retained<ProtocolObject<dyn MTLComputeCommandEncoder>>),
    Record(Rc<Recording>),
}

/// A blit encoder: Metal's, or calls recorded for one.
pub(crate) enum BlitEnc {
    Direct(Retained<ProtocolObject<dyn MTLBlitCommandEncoder>>),
    Record(Rc<Recording>),
}

/// Ends an encoder (as `endEncoding`).
pub(crate) trait EndEncoding {
    fn end_encoding(&self);
}

macro_rules! end_encoding {
    ($($t:ident),*) => {$(
        impl $t {
            #[allow(non_snake_case)]
            pub(crate) fn endEncoding(&self) {
                match self {
                    Self::Direct(e) => e.endEncoding(),
                    Self::Record(r) => r.push_op(Op::End),
                }
            }
        }
        impl EndEncoding for $t {
            fn end_encoding(&self) {
                self.endEncoding();
            }
        }
    )*};
}
end_encoding!(RenderEnc, ComputeEnc, BlitEnc);

/// The command buffer a submission encodes into: Metal's, with its calls made directly or
/// recorded ([`Mode`]).
pub(crate) struct Cb {
    real: Retained<ProtocolObject<dyn MTLCommandBuffer>>,
    rec: Option<Rc<Recording>>,
    inline: bool,
}

#[allow(non_snake_case)]
impl Cb {
    /// `real`, recorded when `record` (made on the encoder thread unless the mode is inline).
    pub(crate) fn new(real: Retained<ProtocolObject<dyn MTLCommandBuffer>>, record: bool) -> Self {
        let rec = record.then(|| Rc::new(Recording::default()));
        Self { real, rec, inline: mode() == Mode::Inline }
    }

    /// Whether its calls are recorded.
    #[allow(dead_code)]
    pub(crate) fn recording(&self) -> bool {
        self.rec.is_some()
    }

    /// Metal's command buffer, for what does not encode (handlers, labels, status, the device).
    pub(crate) fn real(&self) -> &ProtocolObject<dyn MTLCommandBuffer> {
        &self.real
    }

    /// Metal's command buffer to encode into directly (diagnostics): none while recording, whose
    /// calls would land out of order.
    pub(crate) fn direct(&self) -> Option<&ProtocolObject<dyn MTLCommandBuffer>> {
        self.rec.is_none().then_some(&*self.real)
    }

    pub(crate) fn renderCommandEncoderWithDescriptor(&self, d: &MTLRenderPassDescriptor) -> Option<RenderEnc> {
        match &self.rec {
            None => self.real.renderCommandEncoderWithDescriptor(d).map(RenderEnc::Direct),
            Some(r) => {
                r.push_op(Op::BeginRender(copy_render_pass(d)));
                Some(RenderEnc::Record(r.clone()))
            }
        }
    }

    pub(crate) fn computeCommandEncoder(&self) -> Option<ComputeEnc> {
        match &self.rec {
            None => self.real.computeCommandEncoder().map(ComputeEnc::Direct),
            Some(r) => {
                r.push_op(Op::BeginCompute);
                Some(ComputeEnc::Record(r.clone()))
            }
        }
    }

    pub(crate) fn computeCommandEncoderWithDispatchType(&self, t: MTLDispatchType) -> Option<ComputeEnc> {
        match &self.rec {
            None => self.real.computeCommandEncoderWithDispatchType(t).map(ComputeEnc::Direct),
            Some(r) => {
                r.push_op(Op::BeginComputeType(t));
                Some(ComputeEnc::Record(r.clone()))
            }
        }
    }

    pub(crate) fn computeCommandEncoderWithDescriptor(&self, d: &MTLComputePassDescriptor) -> Option<ComputeEnc> {
        match &self.rec {
            None => self.real.computeCommandEncoderWithDescriptor(d).map(ComputeEnc::Direct),
            Some(r) => {
                r.push_op(Op::BeginComputeDesc(d.retain()));
                Some(ComputeEnc::Record(r.clone()))
            }
        }
    }

    pub(crate) fn blitCommandEncoder(&self) -> Option<BlitEnc> {
        match &self.rec {
            None => self.real.blitCommandEncoder().map(BlitEnc::Direct),
            Some(r) => {
                r.push_op(Op::BeginBlit);
                Some(BlitEnc::Record(r.clone()))
            }
        }
    }

    pub(crate) fn blitCommandEncoderWithDescriptor(&self, d: &MTLBlitPassDescriptor) -> Option<BlitEnc> {
        match &self.rec {
            None => self.real.blitCommandEncoderWithDescriptor(d).map(BlitEnc::Direct),
            Some(r) => {
                r.push_op(Op::BeginBlitDesc(d.retain()));
                Some(BlitEnc::Record(r.clone()))
            }
        }
    }

    pub(crate) fn encodeWaitForEvent_value(&self, event: &ProtocolObject<dyn MTLEvent>, value: u64) {
        match &self.rec {
            None => self.real.encodeWaitForEvent_value(event, value),
            Some(r) => r.push_op(Op::WaitEvent(event.retain(), value)),
        }
    }

    pub(crate) fn encodeSignalEvent_value(&self, event: &ProtocolObject<dyn MTLEvent>, value: u64) {
        match &self.rec {
            None => self.real.encodeSignalEvent_value(event, value),
            Some(r) => r.push_op(Op::SignalEvent(event.retain(), value)),
        }
    }

    pub(crate) fn useResidencySet(&self, set: &ProtocolObject<dyn MTLResidencySet>) {
        match &self.rec {
            None => self.real.useResidencySet(set),
            Some(r) => r.push_op(Op::UseResidencySet(set.retain())),
        }
    }

    /// Labels the command buffer (it encodes nothing).
    pub(crate) fn setLabel(&self, label: Option<&NSString>) {
        self.real.setLabel(label);
    }

    /// Commits it: Metal's commit, or its place in the queue now and the recording made and
    /// committed on the encoder thread (or here, inline).
    pub(crate) fn commit(&self) {
        let Some(rec) = &self.rec else {
            self.real.commit();
            return;
        };
        let (ops, bytes) = rec.take();
        hand_off(self.real.clone(), ops, bytes, self.inline);
    }
}

/// A render pass descriptor as it is now (the caller may change its own afterwards).
fn copy_render_pass(d: &MTLRenderPassDescriptor) -> Retained<MTLRenderPassDescriptor> {
    use objc2_foundation::NSCopying;
    d.copy()
}

/// Encoders Metal would not make on the encoder thread, and recordings made there.
static REFUSED: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);
/// Recordings handed to the encoder thread and not committed yet.
static PENDING: AtomicUsize = AtomicUsize::new(0);

/// Makes a recording's calls on `cb` (no commit). Returns the encoders Metal would not make.
pub(crate) fn replay(cb: &ProtocolObject<dyn MTLCommandBuffer>, ops: &[Op], bytes: &[u8]) -> u64 {
    let mut cur = Cur::None;
    let mut refused = 0;
    let mut begin = |made: Option<Cur>| {
        made.unwrap_or_else(|| {
            refused += 1;
            Cur::Refused
        })
    };
    for op in ops {
        match op {
            Op::Enc(e) => super::rec_ops::apply(e, &cur, bytes),
            Op::BeginRender(d) => cur = begin(cb.renderCommandEncoderWithDescriptor(d).map(Cur::Render)),
            Op::BeginCompute => cur = begin(cb.computeCommandEncoder().map(Cur::Compute)),
            Op::BeginComputeType(t) => cur = begin(cb.computeCommandEncoderWithDispatchType(*t).map(Cur::Compute)),
            Op::BeginComputeDesc(d) => cur = begin(cb.computeCommandEncoderWithDescriptor(d).map(Cur::Compute)),
            Op::BeginBlit => cur = begin(cb.blitCommandEncoder().map(Cur::Blit)),
            Op::BeginBlitDesc(d) => cur = begin(cb.blitCommandEncoderWithDescriptor(d).map(Cur::Blit)),
            Op::End => {
                end(&cur);
                cur = Cur::None;
            }
            Op::WaitEvent(e, v) => cb.encodeWaitForEvent_value(e, *v),
            Op::SignalEvent(e, v) => cb.encodeSignalEvent_value(e, *v),
            Op::UseResidencySet(s) => cb.useResidencySet(s),
        }
    }
    // A recording always ends its encoders; one left open is ended so the commit is valid.
    end(&cur);
    refused
}

fn end(cur: &Cur) {
    match cur {
        Cur::Render(e) => e.endEncoding(),
        Cur::Compute(e) => e.endEncoding(),
        Cur::Blit(e) => e.endEncoding(),
        Cur::None | Cur::Refused => {}
    }
}

/// A command buffer and its recording, on their way to the encoder thread.
struct Job {
    cb: Retained<ProtocolObject<dyn MTLCommandBuffer>>,
    ops: Vec<Op>,
    bytes: Vec<u8>,
}

// SAFETY: Metal's command buffers and the objects a recording holds may be used and released on
// any thread; a job is used by one thread at a time (the host thread stops touching the command
// buffer's encoding when it hands it off).
unsafe impl Send for Job {}

fn run(job: Job) {
    let refused = replay(&job.cb, &job.ops, &job.bytes);
    if refused > 0 {
        REFUSED.fetch_add(refused, Ordering::Relaxed);
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| tracing::warn!(refused, "encode thread: Metal would not make an encoder; its calls were dropped"));
    }
    job.cb.commit();
    MADE.fetch_add(1, Ordering::Relaxed);
    // The objects the calls named are released here, off the host thread.
    drop(job);
}

fn sender() -> &'static std::sync::mpsc::Sender<Job> {
    static TX: std::sync::OnceLock<std::sync::mpsc::Sender<Job>> = std::sync::OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("baremetal encode".into())
            .spawn(move || {
                // SAFETY: a plain system call on this thread: the host thread's class (user
                // interactive), on the fast cores.
                unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0) };
                for job in rx {
                    run(job);
                    PENDING.fetch_sub(1, Ordering::AcqRel);
                }
            })
            .expect("the encode thread");
        tx
    })
}

/// Puts `cb` in its queue's order now, then makes the recorded calls and commits it: on the
/// encoder thread, or here when `inline`.
fn hand_off(cb: Retained<ProtocolObject<dyn MTLCommandBuffer>>, ops: Vec<Op>, bytes: Vec<u8>, inline: bool) {
    cb.enqueue();
    let job = Job { cb, ops, bytes };
    if inline {
        run(job);
        return;
    }
    PENDING.fetch_add(1, Ordering::AcqRel);
    if let Err(std::sync::mpsc::SendError(job)) = sender().send(job) {
        PENDING.fetch_sub(1, Ordering::AcqRel);
        run(job);
    }
}

/// Waits until every recording handed off has been committed (at most `limit`). True when none is left.
pub(crate) fn drain(limit: std::time::Duration) -> bool {
    let started = std::time::Instant::now();
    while PENDING.load(Ordering::Acquire) > 0 {
        if started.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_micros(50));
    }
    true
}

/// Recordings committed and encoders refused so far (the tests and the counts line).
#[allow(dead_code)]
pub(crate) fn counts() -> (u64, u64) {
    (MADE.load(Ordering::Relaxed), REFUSED.load(Ordering::Relaxed))
}

/// The resource pointers of a recorded `useResources`, as Metal takes them.
pub(crate) struct ResPtrs(Vec<NonNull<ProtocolObject<dyn MTLResource>>>);

impl ResPtrs {
    pub(crate) fn of(list: &[Retained<ProtocolObject<dyn MTLResource>>]) -> Self {
        Self(list.iter().map(|r| NonNull::from(&**r)).collect())
    }

    pub(crate) fn as_ptr_nonnull(&self) -> NonNull<NonNull<ProtocolObject<dyn MTLResource>>> {
        NonNull::new(self.0.as_ptr().cast_mut()).unwrap_or(NonNull::dangling())
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

/// The bytes a recorded `set*Bytes` passes, at `at` in the recording's arena.
pub(crate) fn bytes_at(bytes: &[u8], at: usize) -> NonNull<c_void> {
    NonNull::new(bytes[at..].as_ptr().cast_mut().cast()).unwrap_or(NonNull::dangling())
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSRange;

    /// Two blit encoders recorded into one command buffer: nothing reaches Metal before the
    /// commit; then the calls run in their order (the second fill lands over the first), here
    /// (`inline`) or on the encoder thread.
    fn fills_land_in_order(inline: bool) {
        let dev = MTLCreateSystemDefaultDevice().unwrap();
        let q = dev.newCommandQueue().unwrap();
        let buf = dev.newBufferWithLength_options(64, MTLResourceOptions::StorageModeShared).unwrap();
        let real = q.commandBuffer().unwrap();
        let cb = Cb { real: real.clone(), rec: Some(Rc::new(Recording::default())), inline };
        let (made, _) = counts();
        let b = cb.blitCommandEncoder().unwrap();
        b.fillBuffer_range_value(&buf, NSRange::new(0, 64), 0x11);
        b.endEncoding();
        let b = cb.blitCommandEncoder().unwrap();
        b.fillBuffer_range_value(&buf, NSRange::new(16, 16), 0x22);
        b.endEncoding();
        assert_eq!(real.status(), MTLCommandBufferStatus::NotEnqueued, "recorded, not made yet");
        cb.commit();
        real.waitUntilCompleted();
        assert_eq!(real.status(), MTLCommandBufferStatus::Completed);
        assert!(counts().0 > made, "the recording was made and committed");
        // SAFETY: 64 shared bytes; the GPU is done with them.
        let bytes = unsafe { std::slice::from_raw_parts(buf.contents().as_ptr().cast::<u8>(), 64) };
        assert_eq!(&bytes[..16], &[0x11; 16]);
        assert_eq!(&bytes[16..32], &[0x22; 16], "the second fill ran after the first");
        assert_eq!(&bytes[32..], &[0x11; 32]);
    }

    #[test]
    fn a_recording_made_inline_runs_its_calls_in_order() {
        fills_land_in_order(true);
    }

    #[test]
    fn a_recording_made_on_the_encoder_thread_runs_its_calls_in_order() {
        fills_land_in_order(false);
    }
}
