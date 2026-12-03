//! `BAREMETAL_NATIVE_HOST_THREAD=1`: submissions, queue signals and queue waits run on one host
//! thread ("baremetal native submit"), in the order the title made them. `ExecuteCommandLists`
//! copies its lists' segments under `TITLE` and returns; the host thread then runs the rest of
//! the submission (barrier ownership, census, texture probes and sync, re-mirroring, encoding,
//! commit) while the title's thread goes on. A present (unless posted too, see
//! [`host_present`]), a queue's release and a page remap first wait until every posted job ran.
//! Off by default: then nothing here runs and nothing is posted.

use super::*;

/// Whether submissions are posted to the host thread (read once).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = baremetal_core::switch::env_on("BAREMETAL_NATIVE_HOST_THREAD");
        if on {
            tracing::info!("BAREMETAL_NATIVE_HOST_THREAD=1: submissions run on the host thread");
        }
        on
    })
}

/// A submission's segments, copied under `TITLE`.
pub(super) type Segments = Vec<(super::super::list::NativeList<Metal>, Vec<Wait>)>;

/// A value that only `TITLE`'s holder touches (the `Rc`s of copied segments), sent along with a
/// job that touches it only under `TITLE`.
pub(super) struct UnderTitle<T>(pub(super) T);
// SAFETY: see above; the job is the only user, and it uses and drops the value under `TITLE`.
unsafe impl<T> Send for UnderTitle<T> {}

type HostJob = Box<dyn FnOnce() + Send>;

/// Jobs posted and not yet finished, and the condition a drain waits on.
static PENDING: Mutex<usize> = Mutex::new(0);
static IDLE: std::sync::Condvar = std::sync::Condvar::new();

thread_local! {
    static ON_HOST_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the calling thread is the host thread (its jobs call the same entry points).
pub(super) fn on_host_thread() -> bool {
    ON_HOST_THREAD.with(std::cell::Cell::get)
}

/// Runs `job` on the host thread after every job posted before it.
pub(super) fn post(job: impl FnOnce() + Send + 'static) {
    static SENDER: OnceLock<Mutex<std::sync::mpsc::Sender<HostJob>>> = OnceLock::new();
    let sender = SENDER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<HostJob>();
        std::thread::Builder::new()
            .name("baremetal native submit".into())
            .spawn(move || {
                baremetal_core::promote_host_thread();
                ON_HOST_THREAD.with(|c| c.set(true));
                for job in rx {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                        tracing::error!("a host-thread job panicked");
                    }
                    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
                    *pending -= 1;
                    if *pending == 0 {
                        IDLE.notify_all();
                    }
                }
            })
            .expect("host thread");
        Mutex::new(tx)
    });
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    let _ = sender
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .send(Box::new(job));
}

/// Waits until every posted job has run; returns at once on the host thread itself or with
/// nothing posted. Never called with `TITLE` held: the jobs take it.
pub(crate) fn drain() {
    if on() {
        drain_posted();
    }
}

fn drain_posted() {
    if on_host_thread() {
        return;
    }
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    while *pending > 0 {
        pending = IDLE.wait(pending).unwrap_or_else(|e| e.into_inner());
    }
}

/// `ExecuteCommandLists` with the host thread: the lists' segments are copied now (the title may
/// reset and record the lists again at once) and the submission is posted. False when the
/// caller must submit itself (no host GPU).
pub(super) fn post_submit(queue: This, lists: &[This]) -> bool {
    if on_host_thread() {
        return false;
    }
    // `BAREMETAL_NATIVE_LOCK_SPLIT`, every list split: their ops are copied under the lists' own
    // mutexes and the host thread replays them; this thread takes no `TITLE`.
    if let Some(ops) = super::split::all_ops(lists) {
        let queue = queue as usize;
        let posted = SubmitTiming::posted(queue as This);
        post(move || {
            let started = posted.started();
            if let Some(copied) = with_title_kind(Metric::HoldSubmit, |t| {
                UnderTitle(super::split::replay_all(t, &ops))
            }) {
                submit_from(queue as This, &[], Some(copied));
            }
            started.done();
        });
        return true;
    }
    let Some(copied) = with_title_kind(Metric::HoldSubmit, |t| {
        UnderTitle(super::split::lists_segments(t, lists))
    }) else {
        return false;
    };
    let queue = queue as usize;
    let posted = SubmitTiming::posted(queue as This);
    post(move || {
        let started = posted.started();
        submit_from(queue as This, &[], Some(copied));
        started.done();
    });
    true
}

/// `BAREMETAL_TRACE_SUBMIT_KINDS=1`: per title queue type, how long a posted submission waited
/// for the host thread and how long its encoding took, every 5 s (a copy queue's streaming
/// uploads behind a frame of graphics work would show here).
pub(super) struct SubmitTiming {
    kind: u32,
    at: Option<std::time::Instant>,
}

pub(super) struct SubmitStarted {
    kind: u32,
    at: Option<std::time::Instant>,
}

/// Per kind (0 direct, 1 bundle, 2 compute, 3 copy, 4+ other): count, ns waited, ns encoding.
static SUBMIT_KINDS: [[std::sync::atomic::AtomicU64; 3]; 5] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3] }; 5];

fn trace_submit_kinds() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("BAREMETAL_TRACE_SUBMIT_KINDS").as_deref() == Ok("1"))
}

impl SubmitTiming {
    fn posted(queue: This) -> Self {
        let on = trace_submit_kinds();
        Self { kind: if on { crate::queue::queue_kind(queue) } else { 0 }, at: on.then(std::time::Instant::now) }
    }

    fn started(self) -> SubmitStarted {
        let Some(at) = self.at else { return SubmitStarted { kind: 0, at: None } };
        let k = (self.kind as usize).min(4);
        SUBMIT_KINDS[k][0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        SUBMIT_KINDS[k][1].fetch_add(at.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        SubmitStarted { kind: self.kind, at: Some(std::time::Instant::now()) }
    }
}

impl SubmitStarted {
    fn done(self) {
        let Some(at) = self.at else { return };
        let k = (self.kind as usize).min(4);
        SUBMIT_KINDS[k][2].fetch_add(at.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_none_or(|t| t.elapsed().as_secs() >= 5) {
            *last = Some(std::time::Instant::now());
            let rows: Vec<String> = (0..5)
                .filter_map(|k| {
                    let n = SUBMIT_KINDS[k][0].swap(0, std::sync::atomic::Ordering::Relaxed);
                    let wait = SUBMIT_KINDS[k][1].swap(0, std::sync::atomic::Ordering::Relaxed);
                    let enc = SUBMIT_KINDS[k][2].swap(0, std::sync::atomic::Ordering::Relaxed);
                    (n > 0).then(|| format!("kind {k}: {n} submits, waited {:.2} ms, encoded {:.2} ms each", wait as f64 / n as f64 / 1e6, enc as f64 / n as f64 / 1e6))
                })
                .collect();
            tracing::info!(?rows, "submissions by queue kind (last 5 s)");
        }
    }
}

/// Whether work posted now runs on the host thread after what was posted before (the switch on and
/// the caller not the host thread itself).
pub(super) fn posting() -> bool {
    on() && !on_host_thread()
}

/// A queue signal or wait with the host thread: posted in order with the submissions. False
/// when the caller runs it now (the switch off, or on the host thread already).
pub(super) fn post_queue_op(op: impl FnOnce() + Send + 'static) -> bool {
    if !on() || on_host_thread() {
        return false;
    }
    post(op);
    true
}

/// `BAREMETAL_NATIVE_HOST_PRESENT=1` (with `BAREMETAL_NATIVE_HOST_THREAD=1`): `PresentX` is posted
/// to the host thread in order with the submissions instead of draining it, so the title starts
/// its next frame while the host finishes this one. At most one posted present waits at a time
/// (the title runs one frame ahead at most).
fn host_present() -> bool {
    on() && baremetal_core::env_on!("BAREMETAL_NATIVE_HOST_PRESENT")
}

/// Presents posted and not yet run, and the condition a present waits on for its predecessor.
static PRESENTS_POSTED: Mutex<usize> = Mutex::new(0);
static PRESENT_RAN: std::sync::Condvar = std::sync::Condvar::new();

/// `PresentX` with [`host_present`]: waits until the previous posted present ran, then posts
/// this one. False when the caller presents itself (after draining the host thread).
pub(super) fn post_present(queue: This, planes: &[This]) -> bool {
    if !host_present() || on_host_thread() {
        return false;
    }
    {
        let mut posted = PRESENTS_POSTED.lock().unwrap_or_else(|e| e.into_inner());
        while *posted >= 1 {
            posted = PRESENT_RAN.wait(posted).unwrap_or_else(|e| e.into_inner());
        }
        *posted += 1;
    }
    let (queue, planes) = (
        queue as usize,
        planes.iter().map(|&p| p as usize).collect::<Vec<_>>(),
    );
    post(move || {
        // Counted down even if the present unwinds, or the title would wait for it forever.
        struct Ran;
        impl Drop for Ran {
            fn drop(&mut self) {
                *PRESENTS_POSTED.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
                PRESENT_RAN.notify_all();
            }
        }
        let _ran = Ran;
        let planes: Vec<This> = planes.iter().map(|&p| p as This).collect();
        present(queue as This, &planes);
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posted_jobs_run_in_order_and_drain_waits_for_them() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        for i in 0..64 {
            let seen = seen.clone();
            post(move || {
                assert!(on_host_thread());
                seen.lock().unwrap().push(i);
            });
        }
        drain_posted();
        assert_eq!(*seen.lock().unwrap(), (0..64).collect::<Vec<_>>());
        assert!(!on_host_thread());
    }
}
