//! Let Metal completion drive fence progress, as Halfwave does with its completion worker (#627).

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

const IDLE: u8 = 0;
const FENCE: u8 = 1;
const POLL: u8 = 2;
static MODE: AtomicU8 = AtomicU8::new(IDLE);
static THREAD: OnceLock<Thread> = OnceLock::new();

pub(super) fn enabled() -> bool {
    baremetal_core::switch_on!(baremetal_core::switches::TIMER_COMPLETION_WAKE)
        && baremetal_core::switch_on!(baremetal_core::switches::TIMER_IDLE)
}

pub(super) fn install() {
    let _ = THREAD.set(thread::current());
    baremetal_metal::gfx::set_completion_wake(|| {
        if MODE.load(Ordering::Acquire) != IDLE {
            wake();
        }
    });
}

pub(super) fn wake() {
    if let Some(thread) = THREAD.get() {
        thread.unpark();
    }
}

/// Returns whether to wake after releasing TITLE. A completion can precede publication.
pub(super) fn publish(pending: bool, polling: bool) -> bool {
    let mode = match (pending, polling) {
        (_, true) => POLL,
        (true, false) => FENCE,
        _ => IDLE,
    };
    mode > MODE.swap(mode, Ordering::AcqRel)
}

fn delay(mode: u8) -> Duration {
    // Keep a fallback for missed notifications, failed commands and fence rewinds.
    Duration::from_millis(match mode {
        POLL => 1,
        FENCE => 8,
        _ => 32,
    })
}

pub(super) fn wait() {
    thread::park_timeout(delay(MODE.load(Ordering::Acquire)));
}

/// Checking for a wedged queue can walk every fence and read title memory. Keep it off the
/// regular progress path between checks. The stuck threshold remains two seconds.
pub(super) fn stuck_scan_due() -> bool {
    if !enabled() {
        return true;
    }
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    take_scan(&mut last, Instant::now())
}

fn take_scan(last: &mut Option<Instant>, now: Instant) -> bool {
    if last.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(100)) {
        return false;
    }
    *last = Some(now);
    true
}

#[test]
fn a_clear_stuck_scan_also_limits_the_next_check() {
    let start = Instant::now();
    let mut last = None;
    assert!(take_scan(&mut last, start));
    assert!(!take_scan(&mut last, start + Duration::from_millis(99)));
    assert!(take_scan(&mut last, start + Duration::from_millis(100)));
    assert!(!take_scan(&mut last, start + Duration::from_millis(101)));
}

#[test]
fn externally_written_values_keep_the_short_retry() {
    assert_eq!(delay(POLL), Duration::from_millis(1));
    assert_eq!(delay(FENCE), Duration::from_millis(8));
    assert_eq!(delay(IDLE), Duration::from_millis(32));
}
