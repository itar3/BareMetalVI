//! `BAREMETAL_NATIVE_UNMAP_DRAIN=1`: title memory does not leave a mapping while GPU work
//! committed before can still reach it.
//!
//! Heap entries hold the pool-mapping address resolved when they were written, and a buffer over
//! the title's own range keeps the pages it was made over. A command buffer committed before the
//! title unmaps pages (to map them again elsewhere, or to free them) can still write them after
//! the unmap; in our runs a title fault in its pool-node code went away when every command buffer
//! was waited for (#227). This waits only where it matters: before an unmap, a released pool, or
//! a decommit returns, until the title command buffers committed before it are reported on (at
//! most [`LIMIT`]). The old pages, views and buffers stay as they are until then, which is a
//! lease on them per committed command buffer.
//!
//! Counts and time are logged: every wait over 50 ms, each limit reached, and a summary every
//! 200 waits.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The longest a change waits; a command buffer that waits for a CPU signal the waiting title
/// thread would give later only costs this.
pub const LIMIT: Duration = Duration::from_secs(2);

/// Whether the switch is on.
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::env_on("BAREMETAL_NATIVE_UNMAP_DRAIN"))
}

/// Changes looked at, changes that waited, total wait in microseconds, limits reached.
static LOOKED: AtomicU64 = AtomicU64::new(0);
static WAITED: AtomicU64 = AtomicU64::new(0);
static MICROS: AtomicU64 = AtomicU64::new(0);
static TIMEOUTS: AtomicU64 = AtomicU64::new(0);

/// `(looked, waited, total wait, limits reached)` so far.
pub fn stats() -> (u64, u64, Duration, u64) {
    (
        LOOKED.load(Ordering::Relaxed),
        WAITED.load(Ordering::Relaxed),
        Duration::from_micros(MICROS.load(Ordering::Relaxed)),
        TIMEOUTS.load(Ordering::Relaxed),
    )
}

/// Title memory `[at, at + len)` is about to leave its mapping (`what`: unmap, pool release,
/// decommit): waits for the GPU work committed before.
pub fn leaving(what: &'static str, at: usize, len: usize) {
    if !on() || len == 0 {
        return;
    }
    LOOKED.fetch_add(1, Ordering::Relaxed);
    let start = Instant::now();
    let (open, left) = wait_committed();
    if open == 0 {
        return;
    }
    let took = start.elapsed();
    let waited = WAITED.fetch_add(1, Ordering::Relaxed) + 1;
    MICROS.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
    if left > 0 {
        let n = TIMEOUTS.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 50 {
            tracing::warn!(
                what,
                at = format!("{at:#x}"),
                len,
                open,
                left,
                "unmap drain: limit reached ({n} so far)"
            );
        }
    } else if took >= Duration::from_millis(50) {
        static SLOW: AtomicU64 = AtomicU64::new(0);
        if SLOW.fetch_add(1, Ordering::Relaxed) < 100 {
            tracing::warn!(
                what,
                at = format!("{at:#x}"),
                len,
                open,
                ms = took.as_secs_f64() * 1e3,
                "unmap drain: slow wait"
            );
        }
    }
    if waited % 200 == 0 {
        let (looked, waited, total, timeouts) = stats();
        tracing::info!(
            looked,
            waited,
            total_ms = total.as_secs_f64() * 1e3,
            mean_ms = total.as_secs_f64() * 1e3 / waited as f64,
            timeouts,
            "unmap drain"
        );
    }
}

#[cfg(target_os = "macos")]
fn wait_committed() -> (usize, usize) {
    baremetal_metal::gfx::drain_committed(LIMIT)
}

#[cfg(not(target_os = "macos"))]
fn wait_committed() -> (usize, usize) {
    (0, 0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn off_and_empty_ranges_do_not_count() {
        // The switch is off in tests unless set; an empty range never counts.
        super::leaving("unmap", 0x1000, 0);
        assert_eq!(super::stats().0, 0);
    }
}
