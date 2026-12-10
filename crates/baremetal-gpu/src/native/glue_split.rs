//! `BAREMETAL_NATIVE_LOCK_SPLIT=1`: a list's recording keeps its calls as plain [`Op`]s under the
//! list's own mutex, and `TITLE`'s holder makes them at `ExecuteCommandLists` ([`replay`]).
//!
//! The list-local recording (`BAREMETAL_LIST_LOCAL`, `BAREMETAL_LIST_BINDS_LOCAL`) already keeps
//! warm binds, root updates, draws and dispatches off `TITLE`; render-target binds, clears,
//! texture copies, unordered-access clears and cold pipeline or heap misses still wait for it, so
//! they queue behind every submission's hold. In split mode no recording call takes `TITLE`:
//!
//! - Each entry point records itself with its arguments. What D3D12 reads at the call is captured
//!   at the call: the render-target and depth descriptor records (`OMSetRenderTargets`, the
//!   clears), the unordered-access clear's view, root constants and vertex buffer views. The rest
//!   (shader-visible descriptors, indirect records, buffers) is read at execution in D3D12 too.
//! - At `ExecuteCommandLists` the ops are copied under the list mutex (the title may reset and
//!   record the list again at once) and replayed under `TITLE` into a fresh list: the same entry
//!   points run with `with_title`, `with_list`, `with_list_raw` and `with_plain_list` pointed at
//!   the held title and the replay list ([`replaying`]), list-local fast paths included, so replay
//!   and direct recording cannot drift apart. With `BAREMETAL_NATIVE_HOST_THREAD=1` the replay
//!   runs on the host thread and the submitting thread takes no `TITLE` at all.
//! - The mode is chosen per recording at its first call after `Reset` or creation; a recording is
//!   all ops or all direct.
//!
//! Still under `TITLE`: list destruction, resource and heap creation and release, fence queries,
//! and the replay itself (the recording's former holds, moved to the submission).

use super::super::title::Op;
use super::*;

/// Whether recordings begun now are split (read once).
pub(super) fn on() -> bool {
    #[cfg(test)]
    if FORCE.with(std::cell::Cell::get) {
        return true;
    }
    #[cfg(test)]
    if FORCE_OFF.with(std::cell::Cell::get) {
        return false;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = baremetal_core::switch::env_on("BAREMETAL_NATIVE_LOCK_SPLIT");
        if on {
            tracing::info!("BAREMETAL_NATIVE_LOCK_SPLIT=1: lists record without the title lock");
        }
        on
    })
}

#[cfg(test)]
thread_local! {
    /// Tests: recordings begun on this thread are split, whatever the switch says.
    pub(super) static FORCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests of the direct recording: recordings begun on this thread are not split, whatever the
    /// switch says ([`direct_recording`]).
    static FORCE_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Tests that look at a list's commands right after the calls that record them: recordings begun
/// on this thread take the direct path until the guard goes. With `BAREMETAL_NATIVE_LOCK_SPLIT=1`
/// (the play configuration) the calls are kept as ops and replayed at execution, so the commands
/// were not there to look at (11 tests failed so, 9 Dec); the split path has its own tests here.
#[cfg(test)]
#[must_use]
pub(crate) fn direct_recording() -> DirectRecording {
    DirectRecording(FORCE_OFF.with(|f| f.replace(true)))
}

#[cfg(test)]
pub(crate) struct DirectRecording(bool);

#[cfg(test)]
impl Drop for DirectRecording {
    fn drop(&mut self) {
        FORCE_OFF.with(|f| f.set(self.0));
    }
}

/// Whether any recording has been split so far: the submission side's checks cost nothing until
/// then (and with the switch off).
static SEEN: AtomicBool = AtomicBool::new(false);

fn seen() -> bool {
    SEEN.load(Ordering::Acquire)
}

thread_local! {
    /// While [`replay`] runs on this thread: the list replayed, its replay recording and the held
    /// title (addresses; all 0 when no replay runs).
    static REPLAY: std::cell::Cell<(usize, usize, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
}

/// The list replayed on this thread, its replay recording and the held title, while a replay runs.
pub(super) fn replaying() -> Option<(usize, *mut MetalList, *mut MetalTitle)> {
    let (this, list, title) = REPLAY.with(std::cell::Cell::get);
    (title != 0).then_some((this, list as *mut MetalList, title as *mut MetalTitle))
}

/// Records `op` (the caller with its arguments) on `this` instead of running it now, when the
/// list's recording is split. False when the caller must run as before: the switch off, no host
/// yet, a replay running (the op itself), or a recording that is not split.
pub(super) fn deferred(this: This, op: impl Fn(This) + 'static) -> bool {
    if !on() || this.is_null() || !TITLE_READY.load(Ordering::Acquire) || replaying().is_some() {
        return false;
    }
    let mut list = crate::list::native(this)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let split = match list.split {
        Some(split) => split,
        // A recording made directly so far stays direct until its next reset.
        None => {
            let split = list.is_pristine();
            list.split = Some(split);
            if split {
                SEEN.store(true, Ordering::Release);
            }
            split
        }
    };
    if split {
        list.ops.push(Op(Arc::new(op)));
    }
    split
}

/// `Reset` of a split recording that holds ops only: they are dropped under the list mutex and
/// the mode is chosen again at the next call. False when the caller resets as before.
pub(super) fn reset(this: This) -> bool {
    if !seen() || this.is_null() || replaying().is_some() {
        return false;
    }
    let mut list = crate::list::native(this)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if list.split == Some(true) && list.is_pristine() {
        list.ops.clear();
        list.split = None;
        return true;
    }
    false
}

/// The ops of a split recording, copied; `None` for a direct one. Takes only the list's mutex.
pub(super) fn split_ops(this: This) -> Option<Vec<Op>> {
    let list = crate::list::native(this)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    (list.split == Some(true)).then(|| list.ops.clone())
}

/// Whether any of `lists` records split.
pub(super) fn any(lists: &[This]) -> bool {
    seen()
        && lists.iter().any(|&l| {
            !l.is_null()
                && crate::list::native(l)
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .split
                    == Some(true)
        })
}

/// The ops of every list when all of `lists` record split (`None` otherwise): what the host
/// thread replays without the submitting thread taking `TITLE`.
pub(super) fn all_ops(lists: &[This]) -> Option<Vec<(usize, Vec<Op>)>> {
    if !seen() {
        return None;
    }
    let live: Vec<This> = lists.iter().copied().filter(|l| !l.is_null()).collect();
    if live.is_empty() {
        return None;
    }
    live.iter()
        .map(|&l| split_ops(l).map(|ops| (l as usize, ops)))
        .collect()
}

/// Makes a split recording's ops into a fresh list under the held title and returns its
/// segments. A reset list is a default one, so the result is what direct recording would have
/// made. The replay list (with its `Rc`s) drops here, under `TITLE`.
pub(super) fn replay(t: &mut MetalTitle, this: This, ops: &[Op]) -> host_thread::Segments {
    let mut list = MetalList::default();
    struct Restore((usize, usize, usize));
    impl Drop for Restore {
        fn drop(&mut self) {
            REPLAY.with(|r| r.set(self.0));
        }
    }
    {
        let previous = REPLAY.with(|r| {
            r.replace((
                this as usize,
                &mut list as *mut MetalList as usize,
                t as *mut MetalTitle as usize,
            ))
        });
        let _restore = Restore(previous);
        for op in ops {
            (op.0)(this);
        }
    }
    let segments = super::super::list_local::build_segments(t, &list);
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        tracing::info!(
            ops = ops.len(),
            segments = segments.len(),
            "BAREMETAL_NATIVE_LOCK_SPLIT: first replay"
        )
    });
    segments
}

/// The segments of a submission's lists, in order, under the held title: split recordings
/// replayed, direct ones copied.
pub(super) fn lists_segments(t: &mut MetalTitle, lists: &[This]) -> host_thread::Segments {
    let mut segments = Vec::new();
    for &l in lists.iter().filter(|l| !l.is_null()) {
        match seen().then(|| split_ops(l)).flatten() {
            Some(ops) => segments.extend(replay(t, l, &ops)),
            None => {
                let list = crate::list::native(l)
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                segments.extend(super::super::list_local::build_segments(t, &list));
            }
        }
    }
    segments
}

/// [`lists_segments`] of ops copied earlier (the host thread's replay).
pub(super) fn replay_all(t: &mut MetalTitle, ops: &[(usize, Vec<Op>)]) -> host_thread::Segments {
    let mut segments = Vec::new();
    for (l, ops) in ops {
        segments.extend(replay(t, *l as This, ops));
    }
    segments
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records the same plain calls on `this` (no heap, pipeline or texture).
    fn record_plain_calls(this: This) {
        root_constants(this, true, 0, 0, &[1, 2, 3]);
        root_view(this, true, 1, 0x1000);
        copy_memory(this, 0x2000, 0x3000, 64);
        barrier(this);
        wait_value(
            this,
            Wait {
                address: 0x4000,
                bytes: 4,
                comparison: 3,
                reference: 7,
                mask: u64::MAX,
            },
        );
        write_value(this, 0x5000, 9, 4);
        copy_memory(this, 0x6000, 0x7000, 32);
        viewports(this, Some([0.0, 0.0, 64.0, 64.0, 0.0, 1.0]));
        topology(this, 4);
    }

    fn shape(segments: &host_thread::Segments) -> Vec<(usize, Vec<Wait>)> {
        segments
            .iter()
            .map(|(l, w)| (l.cmd_count(), w.clone()))
            .collect()
    }

    fn release(list: This) {
        let release: extern "system" fn(This) -> u32 = crate::object::slot(list, 16);
        release(list);
    }

    #[test]
    fn a_split_recording_takes_no_title_lock_and_replays_as_the_direct_one() {
        let _serial = TITLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if with_title(|_| ()).is_none() {
            return;
        }
        let direct = crate::list::test_list(false, std::ptr::null());
        // The mode is chosen at the list's first call, which its creation makes.
        FORCE.with(|f| f.set(true));
        let split = crate::list::test_list(false, std::ptr::null());
        FORCE.with(|f| f.set(false));
        let key = split as usize;
        let (done, recorded) = std::sync::mpsc::channel();
        let held = lock(Metric::HoldOther);
        let worker = std::thread::spawn(move || {
            FORCE.with(|f| f.set(true));
            let this = key as This;
            // Recorded and dropped: a reset of a split recording takes no title lock either.
            copy_memory(this, 0x8000, 0x9000, 16);
            reset_list(this);
            set_pipeline(this, std::ptr::null());
            record_plain_calls(this);
            let _ = done.send(());
        });
        let result = recorded.recv_timeout(std::time::Duration::from_secs(5));
        drop(held);
        worker.join().unwrap();
        result.expect("a split recording waited for the title lock");
        record_plain_calls(direct);
        let (want, got, ops) = with_title(|t| {
            let want = shape(&lists_segments(t, &[direct]));
            let got = shape(&lists_segments(t, &[split]));
            let ops = crate::list::native(split).lock().unwrap().ops.len();
            (want, got, ops)
        })
        .unwrap();
        assert_eq!(ops, 10, "the reset dropped the calls before it");
        assert_eq!(got, want);
        assert_eq!(got.len(), 2, "the wait cut a segment");
        release(direct);
        release(split);
    }

    #[test]
    fn a_split_recording_submitted_twice_replays_twice() {
        let _serial = TITLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if with_title(|_| ()).is_none() {
            return;
        }
        FORCE.with(|f| f.set(true));
        let list = crate::list::test_list(false, std::ptr::null());
        record_plain_calls(list);
        FORCE.with(|f| f.set(false));
        let (first, second) = with_title(|t| {
            (
                shape(&lists_segments(t, &[list])),
                shape(&lists_segments(t, &[list])),
            )
        })
        .unwrap();
        assert_eq!(first, second);
        assert!(first.iter().map(|(n, _)| n).sum::<usize>() > 0);
        // The direct recording stayed empty: the calls live in the ops only.
        assert!(crate::list::native(list).lock().unwrap().is_pristine());
        release(list);
    }
}
