//! `BAREMETAL_POOL_WINDOWS=1` (off by default): title pools reach the GPU through buffers over
//! windows of them, not one buffer over each whole pool.
//!
//! A buffer the GPU can reach is resident in full on Apple silicon: a no-copy buffer over a pool
//! has every page of it filled and wired as soon as a residency set holds it or a pass uses it,
//! pages the title never touched included (1 GiB of untouched memory: 0 MB resident wrapped, 1,024
//! MB once in a requested residency set or used by one pass, 2 Dec). One buffer over each pool so
//! wired all 7.8 GiB of a Series S title's memory, used or not. Here a pool is cut into windows of
//! [`window`] bytes; a window is live once GPU work names memory in it (a buffer view, a root view,
//! a vertex or index buffer) or one of its pages is in memory when the host looks ([`look`]: the
//! title wrote there, and a shader may read it by address). Only live windows get buffers, and only
//! their pages are wired; the pages of the rest stay untouched (zero) until the title writes them.
//!
//! A window's buffer covers that window alone (clipped to the pool): a view inside one window fits
//! in one buffer, and one across a window's end goes through a span or an alias of its own range.
//! Buffers are made once and kept until
//! their pool goes: none is ever replaced, so no heap entry can name an old one (the pool windows of
//! Deya012's fork grow runs of windows and rewrite the entries instead; this keeps the host's
//! entries as they are). A longer view goes through the host's spans, a buffer of its own range.
//!
//! The approach of pool windows, and the measurement that one buffer over a pool wires all of it,
//! come from the GPL-3.0 fork Deya012/gta6-native-macos-metal-rust (`windows.rs`, #79 there).

use baremetal_core::fast_hash::HashMap;

/// Bytes of a window unless `BAREMETAL_POOL_WINDOW_MIB` says otherwise: at most 250 windows over a
/// Series S title's 7.8 GiB, under the page table's 255 view pairs (`addr::PAIRS`).
pub const WINDOW: u64 = 32 << 20;

/// Whether pools are shown through windows (`BAREMETAL_POOL_WINDOWS=1`).
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("BAREMETAL_POOL_WINDOWS").as_deref() == Ok("1");
        if on {
            tracing::info!(window_mib = window() >> 20, "BAREMETAL_POOL_WINDOWS: title pools reach the GPU through buffers over the windows in use");
        }
        on
    })
}

/// `BAREMETAL_POOL_WINDOWS_TEXTURES_OUT=1` (with windows): windows that hold only textures are left
/// out of the page table ([`Live::exclude`]): the GPU samples a texture through its host copy, never
/// through these bytes, so their pages need not be resident for it. Their pages show a trap page
/// instead of the pool, so a GPU write there is seen ([`Live::trap_hit`]) and the pool's windows go
/// back in.
pub fn textures_out() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on() && baremetal_core::env_on("BAREMETAL_POOL_WINDOWS_TEXTURES_OUT"))
}

/// `BAREMETAL_POOL_WINDOWS_ALL_LIVE=1`: every mapped window is in the page table, live or not.
/// The GPU may write title memory by address before the CPU touches it (the intro video's frames
/// are decoded so): a window the table leaves out maps to the null page, which drops those writes.
pub fn all_live() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::env_on("BAREMETAL_POOL_WINDOWS_ALL_LIVE"))
}

/// The window size in use: [`WINDOW`], or `BAREMETAL_POOL_WINDOW_MIB=<n>` (a power of two from 1
/// to 1024). A multiple of the title's 64 KiB page and of the host's 16 KiB page. 1 MiB windows
/// over a Series S title's 7.8 GiB need about 7,800 view pairs ([`super::addr::PAIRS`]).
pub fn window() -> u64 {
    static W: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *W.get_or_init(|| {
        std::env::var("BAREMETAL_POOL_WINDOW_MIB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|n| n.is_power_of_two() && (1..=1024).contains(n))
            .map_or(WINDOW, |n| n << 20)
    })
}

/// The window that pool offset `at` is in.
pub fn of(at: u64) -> u64 {
    at / window()
}

/// The bytes of a pool of `len` that window `w`'s buffer covers: `(from, size)`, the window alone,
/// clipped to the pool. Not the next window too: a buffer is resident in full, so a buffer over
/// two windows filled the next one's pages, which the look then took for the title's writes and
/// made live in turn (32 live windows to 269 in two minutes, s35); and Metal counts each buffer
/// whole, so overlapping buffers counted the same pages twice against the working set (27
/// out-of-memory errors, s35).
pub fn buffer_span(len: u64, w: u64) -> (u64, u64) {
    let from = w * window();
    (from, (from + window()).min(len).saturating_sub(from))
}

/// Whether `[at, at + size)` of a pool of `len` lies in the buffer of the window `at` is in.
pub fn fits(len: u64, at: u64, size: u64) -> bool {
    let (from, n) = buffer_span(len, of(at));
    at < len && at.saturating_add(size.max(1)) <= from + n
}

/// The live windows of each pool.
#[derive(Default, Debug)]
pub struct Live {
    pools: HashMap<usize, Vec<bool>>,
    /// Changes whenever a window becomes live or a pool goes: what a page table was built for.
    pub version: u64,
    /// Windows GPU work named (a buffer view, a root view, a span over them): never left out.
    named: std::collections::HashSet<(usize, u64)>,
    /// Windows left out of the page table ([`textures_out`]).
    excluded: std::collections::HashSet<(usize, u64)>,
    /// Pools whose trap page the GPU wrote: none of their windows is left out again.
    trapped: std::collections::HashSet<usize>,
    /// Changes whenever `excluded` does: what a page table was built for.
    pub excluded_version: u64,
}

impl Live {
    /// Window `w` of pool `pool` (of `len` bytes) is live from now on. Whether it was not before.
    pub fn mark(&mut self, pool: usize, len: u64, w: u64) -> bool {
        let n = len.div_ceil(window()) as usize;
        let windows = self.pools.entry(pool).or_insert_with(|| vec![false; n]);
        match windows.get_mut(w as usize) {
            Some(live) if !*live => {
                *live = true;
                self.version += 1;
                true
            }
            _ => false,
        }
    }

    pub fn is_live(&self, pool: usize, w: u64) -> bool {
        self.pools.get(&pool).and_then(|v| v.get(w as usize)).copied().unwrap_or(false)
    }

    /// Pool `pool` went: its windows are forgotten.
    pub fn release(&mut self, pool: usize) {
        if self.pools.remove(&pool).is_some() {
            self.version += 1;
        }
        self.named.retain(|&(p, _)| p != pool);
        self.trapped.remove(&pool);
        let before = self.excluded.len();
        self.excluded.retain(|&(p, _)| p != pool);
        if self.excluded.len() != before {
            self.excluded_version += 1;
        }
    }

    /// GPU work named window `w` of pool `pool`: it is live, and never left out again. Whether it
    /// was left out until now (the page table must show it before that work runs).
    pub fn mark_named(&mut self, pool: usize, len: u64, w: u64) -> bool {
        self.mark(pool, len, w);
        self.name(pool, w)
    }

    /// [`Self::mark_named`] without marking the window live (a span over it: its own buffer).
    pub fn name(&mut self, pool: usize, w: u64) -> bool {
        if !self.named.insert((pool, w)) {
            return false;
        }
        let was = self.excluded.remove(&(pool, w));
        if was {
            self.excluded_version += 1;
        }
        was
    }

    /// Whether window `w` of pool `pool` is left out of the page table.
    pub fn is_excluded(&self, pool: usize, w: u64) -> bool {
        self.excluded.contains(&(pool, w))
    }

    /// Leaves out the windows of `want` from now on, less those GPU work named and those of
    /// trapped pools; the others go back in. Returns the windows newly left out.
    pub fn exclude(&mut self, want: std::collections::HashSet<(usize, u64)>) -> Vec<(usize, u64)> {
        let want: std::collections::HashSet<(usize, u64)> =
            want.into_iter().filter(|k| !self.named.contains(k) && !self.trapped.contains(&k.0)).collect();
        if want == self.excluded {
            return Vec::new();
        }
        let mut added: Vec<(usize, u64)> = want.difference(&self.excluded).copied().collect();
        added.sort_unstable();
        self.excluded = want;
        self.excluded_version += 1;
        added
    }

    /// Windows `back` go back into the page table (memory written there since they were left out).
    /// Whether any was out.
    pub fn include(&mut self, back: &[(usize, u64)]) -> bool {
        let before = self.excluded.len();
        for k in back {
            self.excluded.remove(k);
        }
        let changed = self.excluded.len() != before;
        if changed {
            self.excluded_version += 1;
        }
        changed
    }

    /// The GPU wrote pool `pool`'s trap page: its windows go back in and stay in.
    pub fn trap_hit(&mut self, pool: usize) {
        self.trapped.insert(pool);
        let before = self.excluded.len();
        self.excluded.retain(|&(p, _)| p != pool);
        if self.excluded.len() != before {
            self.excluded_version += 1;
        }
    }

    /// Windows left out now, and bytes.
    pub fn excluded_count(&self) -> usize {
        self.excluded.len()
    }

    /// Live windows over every pool.
    pub fn count(&self) -> usize {
        self.pools.values().map(|v| v.iter().filter(|&&l| l).count()).sum()
    }

    /// Windows of pool `pool` not live yet (all of them for a pool not seen yet).
    fn dead(&self, pool: usize, len: u64) -> Vec<u64> {
        let n = len.div_ceil(window());
        match self.pools.get(&pool) {
            Some(v) => (0..n).filter(|&w| !v.get(w as usize).copied().unwrap_or(false)).collect(),
            None => (0..n).collect(),
        }
    }
}

/// Marks live the windows of pool `pool` (its own mapping at `base`, `len` bytes) that have a
/// page in memory: the title wrote there. Returns how many became live.
pub fn look(live: &mut Live, pool: usize, base: usize, len: u64) -> u64 {
    let mut made = 0;
    for w in live.dead(pool, len) {
        made += u64::from(look_window(live, pool, base, len, w));
    }
    made
}

/// [`look`] for window `w` alone (a window a mapping change reached). Whether it became live.
pub fn look_window(live: &mut Live, pool: usize, base: usize, len: u64, w: u64) -> bool {
    let from = w * window();
    if from >= len || live.is_live(pool, w) {
        return false;
    }
    let size = window().min(len - from);
    resident(base + from as usize, size as usize) && live.mark(pool, len, w)
}

/// Every 10 s: the bytes of the pools (`pools`: id, own mapping, length), of the title's mappings
/// of them (`mapped`), of the live windows, and of the pools' pages in memory.
pub fn census(live: &Live, pools: &[(usize, usize, u64)], mapped: u64) {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(10)) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    let w = window();
    let (mut total, mut live_bytes, mut in_memory) = (0u64, 0u64, 0u64);
    for &(id, base, len) in pools {
        total += len;
        live_bytes += (0..len.div_ceil(w)).filter(|&i| live.is_live(id, i)).map(|i| w.min(len - i * w)).sum::<u64>();
        in_memory += resident_bytes(base, len as usize);
    }
    tracing::info!(
        pools_mib = total >> 20,
        mapped_mib = mapped >> 20,
        live_mib = live_bytes >> 20,
        in_memory_mib = in_memory >> 20,
        live_windows = live.count(),
        "pool windows (BAREMETAL_POOL_WINDOWS)"
    );
}

/// Bytes of `[at, at + len)` in memory.
#[cfg(target_os = "macos")]
fn resident_bytes(at: usize, len: usize) -> u64 {
    unsafe extern "C" {
        fn mincore(addr: *mut u8, len: usize, vec: *mut i8) -> i32;
    }
    const HOST_PAGE: usize = 1 << 14;
    let mut vec = vec![0i8; len.div_ceil(HOST_PAGE)];
    // SAFETY: a pool's own mapping (host-page aligned), `vec` has a byte a page.
    if unsafe { mincore(at as *mut u8, len, vec.as_mut_ptr()) } != 0 {
        return 0;
    }
    vec.iter().filter(|&&b| b & 1 != 0).count() as u64 * HOST_PAGE as u64
}

#[cfg(not(target_os = "macos"))]
fn resident_bytes(_at: usize, _len: usize) -> u64 {
    0
}

/// Whether a page of `[at, at + len)` (host-page aligned) is in memory.
#[cfg(target_os = "macos")]
fn resident(at: usize, len: usize) -> bool {
    unsafe extern "C" {
        fn mincore(addr: *mut u8, len: usize, vec: *mut i8) -> i32;
    }
    const HOST_PAGE: usize = 1 << 14;
    let pages = len.div_ceil(HOST_PAGE);
    let mut vec = vec![0i8; pages];
    // SAFETY: `at..at + len` is the pool's own mapping (host-page aligned), `vec` has a byte a page.
    let ok = unsafe { mincore(at as *mut u8, len, vec.as_mut_ptr()) } == 0;
    // A range the kernel would not answer for is taken as in use (a window too many, never one too few).
    !ok || vec.iter().any(|&b| b & 1 != 0)
}

#[cfg(not(target_os = "macos"))]
fn resident(_at: usize, _len: usize) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_buffer_covers_its_window_and_the_next_one_inside_the_pool() {
        let w = window();
        let len = 3 * w + (1 << 20);
        assert_eq!(buffer_span(len, 0), (0, w));
        assert_eq!(buffer_span(len, 2), (2 * w, w));
        assert_eq!(buffer_span(len, 3), (3 * w, 1 << 20));
        assert_eq!(of(w - 1), 0);
        assert_eq!(of(w), 1);
        // A view inside a window fits; one that reaches into the next window does not.
        assert!(fits(len, w - 16, 16));
        assert!(!fits(len, w - 16, 17));
        assert!(fits(len, 2 * w, w));
        // Past the pool's end, nothing fits.
        assert!(!fits(len, len - 4, 8));
        assert!(!fits(len, len, 1));
        // Every buffer starts on a 64 KiB title page and a 16 KiB host page.
        for v in 0..4 {
            assert_eq!(buffer_span(len, v).0 % (1 << 16), 0);
        }
    }

    #[test]
    fn windows_become_live_once_and_go_with_their_pool() {
        let w = window();
        let len = 4 * w;
        let mut live = Live::default();
        assert!(live.mark(7, len, 1));
        let v = live.version;
        assert!(!live.mark(7, len, 1), "marked again: nothing changes");
        assert_eq!(live.version, v);
        assert!(!live.mark(7, len, 9), "past the pool: nothing");
        assert!(live.is_live(7, 1) && !live.is_live(7, 0) && !live.is_live(8, 1));
        assert_eq!(live.dead(7, len), [0, 2, 3]);
        assert_eq!(live.count(), 1);
        live.release(7);
        assert!(!live.is_live(7, 1));
        assert_ne!(live.version, v);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn look_marks_only_the_windows_the_title_wrote() {
        unsafe extern "C" {
            fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
            fn munmap(addr: *mut u8, len: usize) -> i32;
        }
        // macOS: PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE.
        const RW: i32 = 0x1 | 0x2;
        const ANON_PRIVATE: i32 = 0x1000 | 0x0002;
        let w = window() as usize;
        let len = 3 * w;
        // SAFETY: a fresh anonymous mapping of `len` bytes, unmapped below.
        let base = unsafe { mmap(std::ptr::null_mut(), len, RW, ANON_PRIVATE, -1, 0) };
        assert_ne!(base as isize, -1);
        // One byte written in the middle window only.
        // SAFETY: inside the mapping.
        unsafe { (base as *mut u8).add(w + 12345).write(1) };
        let mut live = Live::default();
        assert_eq!(look(&mut live, 3, base as usize, len as u64), 1);
        assert!(live.is_live(3, 1) && !live.is_live(3, 0) && !live.is_live(3, 2));
        assert_eq!(look(&mut live, 3, base as usize, len as u64), 0, "looked again: nothing new");
        // SAFETY: the mapping made above.
        unsafe { munmap(base, len) };
    }
}
