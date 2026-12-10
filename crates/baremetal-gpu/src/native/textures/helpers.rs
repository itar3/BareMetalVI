//! Kept helper threads for texture reads (`BAREMETAL_TEXTURE_HELPERS`, off by default).
//!
//! A submission reads its textures' memory on several threads (`textures::prepare`), and before
//! this the threads were made for each batch and ended with it: five thread starts and joins a
//! batch, some 20 batches a frame, each new thread starting on a cold stack. FoxHound's submitting
//! thread spreads its refreshes over helper threads that live for the whole run and are woken at
//! each submission (`VICTORY_WIDE_THREADS`, `VICTORY_PASSES_HOT` in readmet3xt-lab/foxhound,
//! GPL-3.0): this is that idea for our texture reads. The same helpers also take the off-lock
//! probe rounds (`textures::read_probes`), which ran on the submitting thread alone.
//!
//! One piece of work runs at a time. [`run`] answers false when the helpers are busy with
//! another caller's work or could not be started; the caller then does the work its own way.

#[cfg(target_os = "macos")]
use super::{MIN_SYNC_HOT, PoolTable, ProbeJob, ProbeSample, probe_one};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, TryLockError};

/// Helper threads beside the calling thread: [`super::sync_threads`] less the caller.
pub(crate) fn helpers() -> usize {
    super::sync_threads() - 1
}

/// Whether texture reads use the kept helpers (`BAREMETAL_TEXTURE_HELPERS`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| baremetal_core::switches::TEXTURE_HELPERS.on());
    #[cfg(target_os = "macos")]
    let on = super::super::ab::Switch::TextureHelpers.enabled(on);
    on
}

/// The work of one [`run`], its lifetime erased: `run` does not return before every helper is
/// done with it.
#[derive(Clone, Copy)]
struct Task(*const (dyn Fn() + Sync + 'static));
// SAFETY: the pointee is `Sync`, and `run` keeps it alive until the helpers have finished it.
unsafe impl Send for Task {}

struct State {
    /// Counts the pieces of work handed out; a helper runs each one once.
    epoch: u64,
    task: Option<Task>,
    /// Helpers that have not finished the current piece of work.
    running: usize,
    panicked: bool,
}

struct Pool {
    state: Mutex<State>,
    wake: Condvar,
    done: Condvar,
    /// Held by the caller whose work the helpers run.
    busy: Mutex<()>,
    /// Helpers that started.
    helpers: AtomicUsize,
}

impl Pool {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The helpers, started on first use; `None` if not one could start.
fn pool() -> Option<&'static Pool> {
    static POOL: OnceLock<Option<&'static Pool>> = OnceLock::new();
    *POOL.get_or_init(|| {
        let pool: &'static Pool = Box::leak(Box::new(Pool {
            state: Mutex::new(State {
                epoch: 0,
                task: None,
                running: 0,
                panicked: false,
            }),
            wake: Condvar::new(),
            done: Condvar::new(),
            busy: Mutex::new(()),
            helpers: AtomicUsize::new(0),
        }));
        let started = (0..helpers())
            .filter(|i| {
                std::thread::Builder::new()
                    .name(format!("baremetal texture helper {i}"))
                    .spawn(move || help(pool))
                    .is_ok()
            })
            .count();
        pool.helpers.store(started, Ordering::Release);
        tracing::info!(
            helpers = started,
            "texture reads: kept helper threads (BAREMETAL_TEXTURE_HELPERS)"
        );
        (started > 0).then_some(pool)
    })
}

/// A helper: runs each piece of work once, then waits for the next.
fn help(pool: &'static Pool) {
    let mut seen = 0;
    loop {
        let task = {
            let mut s = pool.state();
            while s.epoch == seen {
                s = pool.wake.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            seen = s.epoch;
            s.task
        };
        let panicked = if let Some(Task(work)) = task {
            // A panic must not end the helper: `run` would wait for it for good.
            // SAFETY: `run` keeps the work alive until `running` reaches 0 below.
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { (*work)() })).is_err()
        } else {
            false
        };
        let mut s = pool.state();
        s.panicked |= panicked;
        s.running -= 1;
        if s.running == 0 {
            pool.done.notify_all();
        }
    }
}

/// Runs `work` on the calling thread and on every helper at once, and returns when all of them
/// have returned from it. False (and `work` not run) when the helpers are busy with another
/// caller's work or none could be started.
pub(crate) fn run(work: &(dyn Fn() + Sync)) -> bool {
    let Some(pool) = pool() else { return false };
    let _busy = match pool.busy.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(p)) => p.into_inner(),
        Err(TryLockError::WouldBlock) => return false,
    };
    // SAFETY: only the lifetime changes. `Finish` (below) waits for every helper to be done with
    // the work before this function returns or unwinds, so the reference outlives every use.
    let task = unsafe {
        std::mem::transmute::<*const (dyn Fn() + Sync + '_), *const (dyn Fn() + Sync + 'static)>(
            work,
        )
    };
    {
        let mut s = pool.state();
        s.panicked = false;
        s.task = Some(Task(task));
        s.epoch += 1;
        s.running = pool.helpers.load(Ordering::Acquire);
    }
    pool.wake.notify_all();

    struct Finish(&'static Pool);
    impl Drop for Finish {
        fn drop(&mut self) {
            let mut s = self.0.state();
            while s.running > 0 {
                s = self.0.done.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            s.task = None;
        }
    }
    let finish = Finish(pool);
    work();
    drop(finish);
    let panicked = pool.state().panicked;
    assert!(!panicked, "a texture read helper panicked");
    true
}

/// Threads a [`run`] spreads its work over: the helpers and the caller.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn threads() -> usize {
    pool().map_or(1, |p| p.helpers.load(Ordering::Acquire) + 1)
}

/// A round's probes on the kept helpers and the calling thread at once, with the round's time
/// budget divided by the number of threads: the round costs the CPU time it did on one thread,
/// in a fraction of the submitting thread's time. `None` (nothing probed) when the helpers are
/// busy. The probed jobs are a prefix of `entries`, as on one thread: the probes past the first
/// one not probed in time are dropped, and the round resumes there next time.
#[cfg(target_os = "macos")]
pub(super) fn spread_round(
    memory: &PoolTable,
    round: usize,
    entries: &[ProbeJob],
    budget: std::time::Duration,
) -> Option<Vec<ProbeSample>> {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let until = std::time::Instant::now() + budget / threads() as u32;
    let next = AtomicUsize::new(0);
    let samples = std::sync::Mutex::new(Vec::with_capacity(entries.len()));
    let work = || {
        let mut scratch = Vec::new();
        let mut mine = Vec::new();
        loop {
            let i = next.fetch_add(1, Relaxed);
            let Some(job) = entries.get(i) else { break };
            if i >= MIN_SYNC_HOT && std::time::Instant::now() >= until {
                break;
            }
            mine.push((i, probe_one(memory, round, job, &mut scratch)));
        }
        samples
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(mine);
    };
    if !run(&work) {
        return None;
    }
    let mut samples = samples.into_inner().unwrap_or_else(|e| e.into_inner());
    samples.sort_unstable_by_key(|&(i, _)| i);
    let prefix = samples
        .iter()
        .enumerate()
        .take_while(|&(k, &(i, _))| k == i)
        .count();
    samples.truncate(prefix);
    Some(samples.into_iter().map(|(_, s)| s).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_runs_once_on_every_thread_and_run_waits_for_all() {
        for _ in 0..50 {
            let calls = AtomicUsize::new(0);
            let ids = Mutex::new(std::collections::HashSet::new());
            let work = || {
                calls.fetch_add(1, Ordering::Relaxed);
                ids.lock().unwrap().insert(std::thread::current().id());
                std::thread::sleep(std::time::Duration::from_micros(200));
            };
            assert!(run(&work));
            assert_eq!(
                calls.load(Ordering::Relaxed),
                threads(),
                "every helper and the caller, once"
            );
            assert_eq!(
                ids.lock().unwrap().len(),
                threads(),
                "each on its own thread"
            );
        }
    }

    #[test]
    fn a_second_caller_meanwhile_is_told_to_do_its_own_work() {
        let nested = Mutex::new(Vec::new());
        let work = || {
            let inner = || {};
            nested.lock().unwrap().push(run(&inner));
        };
        assert!(run(&work));
        let nested = nested.into_inner().unwrap();
        assert_eq!(nested.len(), threads());
        assert!(
            nested.iter().all(|&ran| !ran),
            "the helpers are busy with the outer work"
        );
    }

    #[test]
    fn a_panicking_helper_fails_the_batch_and_the_pool_can_run_again() {
        let caller = std::thread::current().id();
        let work = || {
            if std::thread::current().id() != caller {
                panic!("a helper's work fails");
            }
        };
        assert!(std::panic::catch_unwind(|| run(&work)).is_err());
        let calls = AtomicUsize::new(0);
        let count = || {
            calls.fetch_add(1, Ordering::Relaxed);
        };
        assert!(run(&count), "the helpers live on");
        assert_eq!(calls.load(Ordering::Relaxed), threads());
    }

    /// Texture reads give the same results on the kept helpers as on the threads made per batch
    /// and on the submitting thread alone.
    #[cfg(target_os = "macos")]
    mod same_reads {
        use super::super::super::*;
        use baremetal_formats::texture::{Desc, Swizzle};

        fn layout() -> Layout {
            Layout::new(&Desc {
                dimension: Dimension::Tex2d,
                width: 8,
                height: 8,
                depth: 1,
                mips: 1,
                element_bytes: 4,
                block: 1,
                samples: 1,
                swizzle: Swizzle::LINEAR,
            })
            .unwrap()
        }

        /// 200 textures of 256 bytes; every fifth one blank.
        fn memory() -> Vec<Vec<u8>> {
            (0..200u32)
                .map(|k| {
                    (0..256u32)
                        .map(|i| {
                            if k % 5 == 0 {
                                0
                            } else {
                                (i * 31 + k * 7) as u8
                            }
                        })
                        .collect()
                })
                .collect()
        }

        fn probe_jobs(memory: &[Vec<u8>], budget: std::time::Duration) -> ProbeJobs {
            let round = |blank: bool| {
                memory
                    .iter()
                    .enumerate()
                    .map(|(key, m)| ProbeJob {
                        key,
                        serial: 1,
                        last: None,
                        uploads: 0,
                        at: m.as_ptr() as usize,
                        size: m.len(),
                        layout: layout(),
                        partial: false,
                        blank,
                    })
                    .collect::<Vec<_>>()
            };
            ProbeJobs {
                memory: Arc::new(PoolTable::default()),
                serial: 3,
                frame: 0,
                budget,
                glyphs: Vec::new(),
                rounds: [round(false), round(true)],
            }
        }

        fn samples(r: &ProbeResults, round: usize) -> Vec<(usize, ProbeSample)> {
            r.rounds[round].iter().map(|(j, s)| (j.key, *s)).collect()
        }

        #[test]
        fn spread_probe_rounds_give_what_one_thread_gives() {
            let memory = memory();
            let ample = std::time::Duration::from_secs(30);
            let one = read_probes_with(probe_jobs(&memory, ample), false);
            let spread = read_probes_with(probe_jobs(&memory, ample), true);
            for round in 0..2 {
                assert_eq!(samples(&one, round).len(), memory.len());
                assert_eq!(
                    samples(&spread, round),
                    samples(&one, round),
                    "round {round}"
                );
            }
            assert!(
                samples(&spread, 1)
                    .iter()
                    .any(|&(_, s)| s == ProbeSample::Blank(false))
            );
            assert!(
                samples(&spread, 1)
                    .iter()
                    .any(|&(_, s)| s == ProbeSample::Blank(true))
            );
        }

        /// Out of time, a spread round still probes `MIN_SYNC_HOT` textures, and what it probed is
        /// a prefix of the round, so the cursor resumes after it as on one thread.
        #[test]
        fn a_spread_round_out_of_time_keeps_a_prefix() {
            let memory = memory();
            let spread = read_probes_with(probe_jobs(&memory, std::time::Duration::ZERO), true);
            for round in 0..2 {
                let keys: Vec<usize> = spread.rounds[round].iter().map(|(j, _)| j.key).collect();
                assert!(
                    keys.len() >= MIN_SYNC_HOT,
                    "round {round}: {} probed",
                    keys.len()
                );
                assert_eq!(keys, (0..keys.len()).collect::<Vec<_>>(), "round {round}");
            }
        }

        #[test]
        fn batches_read_on_the_helpers_match_batches_read_on_their_own_threads() {
            let memory = memory();
            let jobs: Vec<Job> = memory
                .iter()
                .enumerate()
                .map(|(key, m)| Job {
                    #[cfg(target_os = "macos")]
                    snapshot: None,
                    #[cfg(target_os = "macos")]
                    rows: false,
                    key,
                    serial: 1,
                    pools: Arc::new(PoolTable::default()),
                    memory: m.as_ptr() as usize,
                    size: m.len(),
                    format: 28,
                    dimension: Dimension::Tex2d,
                    layout: layout(),
                    last: None,
                    uploaded_mips: 0,
                    partial: false,
                    skip: 0,
                })
                .collect();
            let summary = |p: Prepared| -> Vec<_> {
                p.ready
                    .into_iter()
                    .map(|r| (r.key, r.hash, r.probe, r.blank, r.unreadable))
                    .collect()
            };
            let own = summary(prepare_with(&jobs, false));
            let kept = summary(prepare_with(&jobs, true));
            assert_eq!(own.len(), jobs.len());
            assert_eq!(kept, own);
        }
    }
}
