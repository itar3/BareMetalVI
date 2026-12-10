//! `BAREMETAL_TRACE_HEAP=<KiB>`: an in-process sampled heap profiler for the host's own (Rust) heap:
//! which call sites hold how many live bytes. Nothing attaches to the process; the app installs
//! [`Profiler`] as its global allocator, and with the switch unset every call goes to the system
//! allocator after one flag check.
//!
//! One allocation is sampled per `<KiB>` KiB allocated on each thread (default 1024): its call stack
//! (libSystem's `backtrace`, frame pointers, no allocation) and size are kept until it is freed.
//! Each sample stands for `max(size, interval)` bytes, so the live bytes per call site are an
//! unbiased estimate of what that site holds. Metal's and the system frameworks' own allocations do
//! not go through Rust's allocator: the malloc total less this estimate is theirs.
//! [`report`] symbolizes the sites holding the most (`dladdr`, demangled) for the memory trace.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};

/// The global allocator: `A` (the system's unless the binary picks another, e.g. mimalloc), sampled
/// when [`init`] found the switch.
pub struct Profiler<A = System>(pub A);

static ENABLED: AtomicBool = AtomicBool::new(false);
static INTERVAL: AtomicU64 = AtomicU64::new(1 << 20);
/// Counting filter of sampled pointers: a free looks the table up only where it is nonzero.
static FILTER: [AtomicU8; 1 << 20] = [const { AtomicU8::new(0) }; 1 << 20];

thread_local! {
    /// Inside the profiler: its own allocations go straight to the system allocator.
    static INSIDE: Cell<bool> = const { Cell::new(false) };
    /// Bytes left on this thread before the next sample.
    static LEFT: Cell<i64> = const { Cell::new(1 << 20) };
}

const FRAMES: usize = 24;

struct Site {
    frames: [usize; FRAMES],
    depth: usize,
    live: u64,
    count: u64,
}

#[derive(Default)]
struct State {
    /// Sampled pointer -> (site, weight).
    live: HashMap<usize, (u64, u64)>,
    sites: HashMap<u64, Site>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// Reads `BAREMETAL_TRACE_HEAP` (KiB per sample; any non-number means 1024) and starts sampling.
/// Called once at startup, before threads that allocate much.
pub fn init() {
    let Some(v) = std::env::var_os("BAREMETAL_TRACE_HEAP") else { return };
    let kib = v.to_str().and_then(|s| s.trim().parse::<u64>().ok()).filter(|&k| k > 0).unwrap_or(1024);
    INTERVAL.store(kib << 10, Relaxed);
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(State::default());
    ENABLED.store(true, Relaxed);
}

fn slot(p: usize) -> usize {
    (p >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - 20)
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn backtrace(array: *mut *mut std::ffi::c_void, size: i32) -> i32;
}

fn capture(frames: &mut [usize; FRAMES]) -> usize {
    #[cfg(target_os = "macos")]
    {
        let mut raw = [std::ptr::null_mut(); FRAMES];
        // SAFETY: a local array of FRAMES pointers; backtrace writes at most that many.
        let n = unsafe { backtrace(raw.as_mut_ptr(), FRAMES as i32) }.max(0) as usize;
        for (f, r) in frames.iter_mut().zip(&raw[..n]) {
            *f = *r as usize;
        }
        n
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = frames;
        0
    }
}

/// Counts down this thread's bytes; samples allocation `p` of `size` when they run out.
fn note_alloc(p: *mut u8, size: usize) {
    if p.is_null() || !ENABLED.load(Relaxed) || INSIDE.with(Cell::get) {
        return;
    }
    let interval = INTERVAL.load(Relaxed) as i64;
    let left = LEFT.with(|l| {
        let v = l.get() - size as i64;
        l.set(if v <= 0 { v.rem_euclid(interval).max(1) } else { v });
        v
    });
    if left > 0 {
        return;
    }
    INSIDE.with(|i| i.set(true));
    let mut frames = [0usize; FRAMES];
    let depth = capture(&mut frames);
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &f in &frames[..depth] {
        hash = (hash ^ f as u64).wrapping_mul(0x100_0000_01b3);
    }
    let weight = (size as u64).max(interval as u64);
    if let Some(state) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let site = state.sites.entry(hash).or_insert(Site { frames, depth, live: 0, count: 0 });
        site.live += weight;
        site.count += 1;
        state.live.insert(p as usize, (hash, weight));
        FILTER[slot(p as usize)].fetch_add(1, Relaxed);
    }
    INSIDE.with(|i| i.set(false));
}

/// Takes freed allocation `p` off the samples if it was one.
fn note_free(p: *mut u8) {
    if !ENABLED.load(Relaxed) || INSIDE.with(Cell::get) || FILTER[slot(p as usize)].load(Relaxed) == 0 {
        return;
    }
    INSIDE.with(|i| i.set(true));
    if let Some(state) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        && let Some((hash, weight)) = state.live.remove(&(p as usize))
    {
        FILTER[slot(p as usize)].fetch_sub(1, Relaxed);
        if let Some(site) = state.sites.get_mut(&hash) {
            site.live -= weight;
            site.count -= 1;
        }
    }
    INSIDE.with(|i| i.set(false));
}

// SAFETY: every call goes to the inner allocator unchanged; sampling only records pointers.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Profiler<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout, passed on.
        let p = unsafe { self.0.alloc(layout) };
        note_alloc(p, layout.size());
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as above.
        let p = unsafe { self.0.alloc_zeroed(layout) };
        note_alloc(p, layout.size());
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        note_free(p);
        // SAFETY: a block this allocator handed out with this layout.
        unsafe { self.0.dealloc(p, layout) }
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note_free(p);
        // SAFETY: as `GlobalAlloc::realloc` requires, passed on.
        let q = unsafe { self.0.realloc(p, layout, new_size) };
        note_alloc(q, new_size);
        q
    }
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct DlInfo {
    fname: *const std::ffi::c_char,
    fbase: *mut std::ffi::c_void,
    sname: *const std::ffi::c_char,
    saddr: *mut std::ffi::c_void,
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn dladdr(addr: *const std::ffi::c_void, info: *mut DlInfo) -> i32;
}

/// Code address `at` as `<offset in its image>@<image file name>`, for offline symbolization with
/// line numbers and inlined calls (`atos -o <binary> -l 0x100000000 -i 0x100000000+<offset>`).
fn raw(at: usize) -> String {
    #[cfg(target_os = "macos")]
    {
        let mut info = DlInfo { fname: std::ptr::null(), fbase: std::ptr::null_mut(), sname: std::ptr::null(), saddr: std::ptr::null_mut() };
        // SAFETY: as in `symbol`.
        if unsafe { dladdr(at as *const _, &mut info) } != 0 && !info.fname.is_null() {
            // SAFETY: dladdr's image path, a NUL-terminated string of the loaded image.
            let path = unsafe { std::ffi::CStr::from_ptr(info.fname) }.to_string_lossy();
            let name = path.rsplit('/').next().unwrap_or("?").to_string();
            return format!("{:#x}@{name}", at - info.fbase as usize);
        }
    }
    format!("{at:#x}")
}

/// The function at code address `at`, demangled (legacy Rust mangling), or its address.
fn symbol(at: usize) -> String {
    #[cfg(target_os = "macos")]
    {
        let mut info = DlInfo { fname: std::ptr::null(), fbase: std::ptr::null_mut(), sname: std::ptr::null(), saddr: std::ptr::null_mut() };
        // SAFETY: a code address of this process; dladdr fills `info` or returns 0.
        if unsafe { dladdr(at as *const _, &mut info) } != 0 && !info.sname.is_null() {
            // SAFETY: dladdr's symbol name, a NUL-terminated string of the loaded image.
            let raw = unsafe { std::ffi::CStr::from_ptr(info.sname) }.to_string_lossy();
            return demangle(&raw);
        }
    }
    format!("{at:#x}")
}

/// `_ZN<len><name>...E` (legacy) or `_R...` (v0) as `a::b::c` without hashes and crate
/// disambiguators; other names as they are. v0 is read loosely: its identifiers in order.
pub fn demangle(raw: &str) -> String {
    if let Some(v0) = raw.trim_start_matches('_').strip_prefix('R') {
        return demangle_v0(v0).unwrap_or_else(|| raw.to_string());
    }
    let s = raw.trim_start_matches('_');
    let Some(mut rest) = s.strip_prefix("ZN") else { return raw.to_string() };
    let mut parts: Vec<String> = Vec::new();
    while let Some(c) = rest.chars().next() {
        if c == 'E' {
            break;
        }
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        let Ok(len) = rest[..digits].parse::<usize>() else { return raw.to_string() };
        let Some(part) = rest.get(digits..digits + len) else { return raw.to_string() };
        rest = &rest[digits + len..];
        let is_hash = part.len() == 17 && part.starts_with('h') && part[1..].chars().all(|c| c.is_ascii_hexdigit());
        if !is_hash {
            parts.push(
                part.replace("$LT$", "<").replace("$GT$", ">").replace("$u20$", " ").replace("$C$", ",").replace("$RF$", "&").replace("..", "::"),
            );
        }
    }
    parts.join("::")
}

/// The identifiers of a v0 symbol in order (`<decimal length><identifier>`), skipping crate
/// disambiguators (`Cs<base62>_`) and back-references (`B<base62>_`).
fn demangle_v0(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut parts: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'C' | b'B' if i + 1 < b.len() && (b[i] == b'B' || b[i + 1] == b's') => {
                // Skip to the terminating '_' of the disambiguator or back-reference.
                let start = if b[i] == b'C' { i + 2 } else { i + 1 };
                let end = b[start..].iter().position(|&c| c == b'_').map(|p| start + p + 1)?;
                if b[i] == b'C' {
                    // The crate name follows as an identifier.
                }
                i = end;
            }
            b'0'..=b'9' => {
                let digits = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
                let len: usize = s[i..i + digits].parse().ok()?;
                let start = i + digits;
                // A '_' separates an identifier starting with a digit or '_'.
                let start = if b.get(start) == Some(&b'_') { start + 1 } else { start };
                let ident = s.get(start..start + len)?;
                parts.push(ident);
                i = start + len;
            }
            _ => i += 1,
        }
    }
    (!parts.is_empty()).then(|| parts.join("::"))
}

/// Frames of the allocator and the containers that grow, not the code that asked.
fn plumbing(name: &str) -> bool {
    [
        "heap_profile", "__rust_", "alloc::", "core::", "hashbrown::", "std::collections", "RawVec", "<alloc", "<core", "<hashbrown",
        "backtrace", "malloc", "realloc",
    ]
    .iter()
    .any(|p| name.contains(p))
}

/// The `top` call sites holding the most live bytes (estimated), each with its first three frames
/// outside the allocator and containers; and the estimated total. Empty when not sampling.
pub fn report(top: usize) -> String {
    if !ENABLED.load(Relaxed) {
        return String::from("off (BAREMETAL_TRACE_HEAP)");
    }
    INSIDE.with(|i| i.set(true));
    let rows: Vec<([usize; FRAMES], usize, u64, u64)> = {
        let guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = guard.as_ref() else {
            INSIDE.with(|i| i.set(false));
            return String::new();
        };
        let mut rows: Vec<_> = state.sites.values().filter(|s| s.live > 0).map(|s| (s.frames, s.depth, s.live, s.count)).collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.2));
        rows
    };
    // Sites that share their first frames outside the plumbing are one owner; each keeps the raw
    // frames of its biggest site (offline symbolization: lines and inlined calls).
    let mut owners: HashMap<String, (u64, u64)> = HashMap::new();
    let mut raws: HashMap<String, (u64, String)> = HashMap::new();
    let mut total = 0u64;
    for (frames, depth, live, count) in &rows {
        total += live;
        let names: Vec<String> = frames[..*depth].iter().map(|&f| symbol(f)).filter(|n| !plumbing(n)).take(3).collect();
        let key = names.join(" < ");
        let e = owners.entry(key.clone()).or_default();
        e.0 += live;
        e.1 += count;
        let r = raws.entry(key).or_default();
        if *live > r.0 {
            *r = (*live, frames[..(*depth).min(12)].iter().map(|&f| raw(f)).collect::<Vec<_>>().join(","));
        }
    }
    let mut owners: Vec<(String, (u64, u64))> = owners.into_iter().collect();
    owners.sort_by_key(|o| std::cmp::Reverse((o.1).0));
    let lines: Vec<String> = owners
        .iter()
        .take(top)
        .enumerate()
        .map(|(i, (name, (live, n)))| {
            // The first eight owners also carry their raw frames.
            let frames = if i < 8 { raws.get(name).map_or(String::new(), |r| format!(" [raw {}]", r.1)) } else { String::new() };
            format!("{} MiB ({n} samples) {name}{frames}", live >> 20)
        })
        .collect();
    INSIDE.with(|i| i.set(false));
    format!("Rust heap about {} MiB live; by owner: {}", total >> 20, lines.join(" | "))
}

#[cfg(test)]
mod tests {
    use super::demangle;

    #[test]
    fn legacy_rust_names_demangle_without_their_hash() {
        assert_eq!(
            demangle("_ZN13baremetal_gpu6native8textures5Title7realize17h0123456789abcdefE"),
            "baremetal_gpu::native::textures::Title::realize"
        );
        assert_eq!(demangle("__ZN4core3ptr13drop_in_place17h0123456789abcdefE"), "core::ptr::drop_in_place");
        assert_eq!(demangle("_objc_msgSend"), "_objc_msgSend");
        assert_eq!(
            demangle("_RNvNtNtCs8Z1dwReXiiq_16baremetal_loader6native3teb7current"),
            "baremetal_loader::native::teb::current"
        );
        assert_eq!(
            demangle("_RNvNtCsfaYKDfvhKy0_13baremetal_gpu12shader_cache6decode"),
            "baremetal_gpu::shader_cache::decode"
        );
    }
}


/// LOCAL DIAG (not for commit): a report another crate adds to the memory census (the loader's
/// guest stacks, `baremetal_loader::native::teb::guest_stack_report`), set once.
static EXTRA: std::sync::OnceLock<fn() -> String> = std::sync::OnceLock::new();

/// LOCAL DIAG: sets the extra report (the first call wins).
pub fn set_extra(report: fn() -> String) {
    let _ = EXTRA.set(report);
}

/// LOCAL DIAG: the extra report, or "-" when none is set.
pub fn extra() -> String {
    EXTRA.get().map_or_else(|| "-".to_string(), |f| f())
}
