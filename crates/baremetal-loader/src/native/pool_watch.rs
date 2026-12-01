//! `BAREMETAL_WATCH_POOL`: an exact write watch on one range of title memory, for #9 (which code
//! frees the pooled object a lookup job still holds).
//!
//! The range's pages are kept read-only. A write to them faults; the signal handler hands the
//! fault here first ([`on_write_fault`]): the writer's registers, a copy of the top of its stack
//! and the 32-bit word it is about to change are put in a ring, the page is opened, and the trap
//! flag is set in the saved `rflags`. The store runs; the single-step trap that follows comes here
//! too ([`on_step`]): the new value is read, the page closed again and the trap flag put back as
//! the thread had it. So every title store into the range is seen, but for stores another thread
//! makes in the one instruction while the page is open. Rosetta delivers the trap flag's traps
//! (checked on an M5 Max, macOS 26.5). A thread off the ring's reader drains it, unwinds the
//! writers' stacks and keeps, per 32-bit word, its last writes ([`history`]).
//!
//! Signal safety: the fault and trap paths read and write atomics and fixed arrays, copy memory
//! and call `mprotect`; no lock, no allocation, no logging.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use super::seh::context::{Context, RSP};
use super::seh::unwind;

unsafe extern "C" {
    fn mprotect(addr: *mut std::ffi::c_void, len: usize, prot: i32) -> i32;
    fn pthread_self() -> usize;
    fn pthread_mach_thread_np(thread: usize) -> u32;
    fn mach_absolute_time() -> u64;
}
const READ: i32 = 1;
const READ_WRITE: i32 = 3;
/// The host's page size, set at the first arm.
static PAGE: AtomicUsize = AtomicUsize::new(0x1000);

/// Thread-state words (macOS order) of `x86_thread_state64_t`.
pub const T_RSP: usize = 7;
pub const T_RIP: usize = 16;
pub const T_RFLAGS: usize = 17;
const TRAP_FLAG: u64 = 0x100;

/// Stack words copied per write: enough for the title's chains of #9 (about ten frames).
const STACK_WORDS: usize = 448;
/// Writes the ring holds before the reader drains them.
const RING: usize = 4096;
/// Threads that can be between a write fault and its step at once.
const PENDING: usize = 128;

/// One ring entry: its state, and the write it holds. Only the thread that claimed the entry
/// through `state` borrows `write`: a fault's thread from 1 to 3, the reader at 3.
struct Hit {
    /// 0 free, 1 being written, 2 fault taken (waiting for the step), 3 done.
    state: AtomicU32,
    write: UnsafeCell<Seen>,
}

/// One write, as the signal handler saw it.
#[repr(C)]
struct Seen {
    port: u32,
    time: u64,
    addr: usize,
    before: u32,
    after: u32,
    regs: [u64; 21],
    stack_words: usize,
    stack: [u64; STACK_WORDS],
}

static ON: AtomicBool = AtomicBool::new(false);
static START: AtomicUsize = AtomicUsize::new(0);
static END: AtomicUsize = AtomicUsize::new(0);
static RING_AT: AtomicPtr<Hit> = AtomicPtr::new(std::ptr::null_mut());
static NEXT: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static UNSTEPPED: AtomicU64 = AtomicU64::new(0);
static EARLY: AtomicU64 = AtomicU64::new(0);
/// Per thread between fault and step: its port (0: free), the page, the ring index and whether
/// its trap flag was set before (bit 63).
static PEND_PORT: [AtomicU32; PENDING] = [const { AtomicU32::new(0) }; PENDING];
static PEND_PAGE: [AtomicUsize; PENDING] = [const { AtomicUsize::new(0) }; PENDING];
/// The ring index of a pending write that kept nothing.
const NO_HIT: u64 = u64::MAX >> 1;
static PEND_HIT: [AtomicU64; PENDING] = [const { AtomicU64::new(NO_HIT) }; PENDING];
/// The faulting store's `rip`: a trap while `rip` is still there came before the store ran.
static PEND_RIP: [AtomicU64; PENDING] = [const { AtomicU64::new(0) }; PENDING];

/// Whether a range is watched: the signal handler's one check when the watch is off.
pub fn active() -> bool {
    ON.load(Ordering::Relaxed)
}

fn page() -> usize {
    PAGE.load(Ordering::Relaxed)
}

fn pages() -> (usize, usize) {
    let (s, e) = (START.load(Ordering::Acquire), END.load(Ordering::Acquire));
    (s & !(page() - 1), (e + page() - 1) & !(page() - 1))
}

fn me() -> u32 {
    // SAFETY: reads the calling thread's own pthread record.
    unsafe { pthread_mach_thread_np(pthread_self()) }
}

/// A write fault at `addr`, with the thread's saved state words (`regs`, writable: the trap flag
/// is set in them) and its stack's bounds (`stack`: limit and base, `(0, 0)` if not known; the top
/// of the stack is copied only when `rsp` is inside them). True when the fault was the watch's and
/// the store is to run again. Signal safe.
///
/// # Safety
/// `regs` is the faulting thread's saved thread state (21 words) in the signal's machine context,
/// and `stack` the bounds of that thread's stack, all of it mapped.
pub unsafe fn on_write_fault(addr: usize, regs: *mut u64, (stack_limit, stack_base): (usize, usize)) -> bool {
    if !active() {
        return false;
    }
    let (lo, hi) = pages();
    if !(lo..hi).contains(&addr) {
        return false;
    }
    let page = addr & !(self::page() - 1);
    let port = me();
    // SAFETY: the caller's machine context.
    let words = unsafe { std::slice::from_raw_parts_mut(regs, 21) };
    let ring = RING_AT.load(Ordering::Acquire);
    let mut hit_index = NO_HIT;
    let exact = (START.load(Ordering::Relaxed)..END.load(Ordering::Relaxed)).contains(&addr);
    if exact && !ring.is_null() {
        let i = NEXT.fetch_add(1, Ordering::Relaxed) % RING as u64;
        // SAFETY: the ring has RING entries for the life of the process.
        let entry = unsafe { &*ring.add(i as usize) };
        if entry
            .state
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            // SAFETY: claimed (1): no other thread touches the write until it is 3.
            let hit = unsafe { &mut *entry.write.get() };
            hit.port = port;
            // SAFETY: no arguments.
            hit.time = unsafe { mach_absolute_time() };
            hit.addr = addr;
            // SAFETY: the word is in the watched range (readable).
            hit.before = unsafe { ((addr & !3) as *const u32).read_volatile() };
            hit.regs.copy_from_slice(words);
            let rsp = words[T_RSP] as usize & !7;
            // Only from inside the thread's stack: an rsp below its limit (the guard page, the
            // emergency stack, another stack while gs holds this TEB) is not copied.
            let n = if (stack_limit..stack_base).contains(&rsp) { ((stack_base - rsp) / 8).min(STACK_WORDS) } else { 0 };
            // SAFETY: this thread's own stack, from its rsp (checked inside it) up to its base.
            unsafe { std::ptr::copy_nonoverlapping(rsp as *const u64, hit.stack.as_mut_ptr(), n) };
            hit.stack_words = n;
            entry.state.store(2, Ordering::Release);
            hit_index = i;
        } else {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
    // Its own slot if it has one (a store that faulted again before its step), else a free one.
    let own = (0..PENDING).find(|&k| PEND_PORT[k].load(Ordering::Acquire) == port);
    let slot = own.or_else(|| {
        (0..PENDING).find(|&k| PEND_PORT[k].compare_exchange(0, port, Ordering::AcqRel, Ordering::Relaxed).is_ok())
    });
    match slot {
        Some(k) => {
            // Whether the thread had the trap flag set before the watch touched it. A store that
            // faults again before its step has the flag the first fault set: the first fault's
            // record of it holds.
            let tf = match own {
                Some(_) => PEND_HIT[k].load(Ordering::Acquire) >> 63 == 1,
                None => words[T_RFLAGS] & TRAP_FLAG != 0,
            };
            // A store that faults again before its step (another thread's step closed the page
            // first): its earlier record is dropped, this one has the same `before`.
            let old = PEND_HIT[k].load(Ordering::Acquire) & !(1 << 63);
            if old < RING as u64 && !ring.is_null() && old != hit_index {
                // SAFETY: an entry this thread claimed before.
                let _ = unsafe { &*ring.add(old as usize) }.state.compare_exchange(2, 0, Ordering::AcqRel, Ordering::Relaxed);
            }
            PEND_PAGE[k].store(page, Ordering::Relaxed);
            PEND_RIP[k].store(words[T_RIP], Ordering::Relaxed);
            PEND_HIT[k].store(hit_index | (tf as u64) << 63, Ordering::Release);
            words[T_RFLAGS] |= TRAP_FLAG;
        }
        // No room to step: the page stays open until the next arm (counted).
        None => {
            UNSTEPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
    // SAFETY: a page of the watched range, made writable again.
    unsafe { mprotect(page as *mut _, self::page(), READ_WRITE) };
    true
}

/// A single-step trap: true when it was the step after a watched write (the page is closed
/// again, the new value noted and the trap flag put back as it was). Signal safe.
///
/// # Safety
/// As for [`on_write_fault`].
pub unsafe fn on_step(regs: *mut u64) -> bool {
    if !active() {
        return false;
    }
    let port = me();
    let Some(k) = (0..PENDING).find(|&k| PEND_PORT[k].load(Ordering::Acquire) == port) else {
        return false;
    };
    let (page, packed) = (PEND_PAGE[k].load(Ordering::Relaxed), PEND_HIT[k].load(Ordering::Acquire));
    // SAFETY: the caller's machine context.
    let words = unsafe { std::slice::from_raw_parts_mut(regs, 21) };
    // Under Rosetta the trap can come before the store has run again: still at the store, the
    // page stays open and the trap flag set, for the trap after it.
    if words[T_RIP] == PEND_RIP[k].load(Ordering::Relaxed) {
        EARLY.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    if packed >> 63 == 0 {
        words[T_RFLAGS] &= !TRAP_FLAG;
    }
    let i = packed & !(1 << 63);
    let ring = RING_AT.load(Ordering::Acquire);
    if i != NO_HIT && !ring.is_null() {
        // SAFETY: the ring has RING entries for the life of the process.
        let entry = unsafe { &*ring.add(i as usize) };
        // SAFETY: an entry this thread claimed in `on_write_fault` (2): its write is still ours.
        let hit = unsafe { &mut *entry.write.get() };
        // SAFETY: the word is in the watched range (readable).
        hit.after = unsafe { ((hit.addr & !3) as *const u32).read_volatile() };
        entry.state.store(3, Ordering::Release);
    }
    PEND_HIT[k].store(NO_HIT, Ordering::Relaxed);
    PEND_PORT[k].store(0, Ordering::Release);
    let (lo, hi) = pages();
    if (lo..hi).contains(&page) {
        // SAFETY: a page of the watched range, closed again.
        unsafe { mprotect(page as *mut _, self::page(), READ) };
    }
    true
}

/// One kept write, unwound.
#[derive(Debug, Clone)]
pub struct Write {
    pub port: u32,
    pub time: u64,
    pub before: u32,
    pub after: u32,
    /// Image offsets of the writer's chain, the writing instruction first.
    pub chain: Vec<usize>,
}

/// Per 32-bit word (its address), its last writes, newest last.
static HISTORY: Mutex<Option<std::collections::HashMap<usize, Vec<Write>>>> = Mutex::new(None);
const KEPT: usize = 6;

/// Watches `start..end` from now on (the pages around it read-only), and starts the reader once.
/// A later call moves the watch.
pub fn arm(start: usize, end: usize) {
    static READER: OnceLock<()> = OnceLock::new();
    if RING_AT.load(Ordering::Acquire).is_null() {
        let ring: Box<[Hit]> = (0..RING)
            .map(|_| Hit {
                state: AtomicU32::new(0),
                write: UnsafeCell::new(Seen {
                    port: 0,
                    time: 0,
                    addr: 0,
                    before: 0,
                    after: 0,
                    regs: [0; 21],
                    stack_words: 0,
                    stack: [0; STACK_WORDS],
                }),
            })
            .collect();
        RING_AT.store(Box::leak(ring).as_mut_ptr(), Ordering::Release);
    }
    PAGE.store(baremetal_platform::mem::page_size(), Ordering::Relaxed);
    let old = pages();
    START.store(start, Ordering::Release);
    END.store(end, Ordering::Release);
    ON.store(true, Ordering::Release);
    let (lo, hi) = pages();
    // SAFETY: title read-write memory the caller named; a write to it faults and comes here.
    unsafe { mprotect(lo as *mut _, hi - lo, READ) };
    if old.1 > old.0 && old != (lo, hi) {
        for p in (old.0..old.1).step_by(page()).filter(|p| !(lo..hi).contains(p)) {
            // SAFETY: a page this watch closed.
            unsafe { mprotect(p as *mut _, page(), READ_WRITE) };
        }
    }
    READER.get_or_init(|| {
        std::thread::spawn(|| loop {
            drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        });
    });
}

/// The range watched now, if any.
pub fn range() -> Option<(usize, usize)> {
    active().then(|| (START.load(Ordering::Acquire), END.load(Ordering::Acquire)))
}

/// Takes the finished writes out of the ring into [`HISTORY`].
fn drain() {
    // One drain at a time (the reader's and a caller's of `history`), so each write is filed once
    // and a caller sees every write finished before it asked.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let ring = RING_AT.load(Ordering::Acquire);
    if ring.is_null() {
        return;
    }
    let mut done = Vec::new();
    for i in 0..RING {
        // SAFETY: the ring's entries live for the process.
        let entry = unsafe { &*ring.add(i) };
        if entry.state.load(Ordering::Acquire) != 3 {
            continue;
        }
        // SAFETY: done (3): the fault's thread has let go of it, and the reader is only one.
        let hit = unsafe { &*entry.write.get() };
        let mut ctx = Context::zeroed();
        ctx.set_from_thread_state(&hit.regs);
        let chain = unwound(&ctx, hit);
        done.push((hit.addr & !3, Write { port: hit.port, time: hit.time, before: hit.before, after: hit.after, chain }));
        entry.state.store(0, Ordering::Release);
    }
    if done.is_empty() {
        return;
    }
    done.sort_by_key(|d| d.1.time);
    let mut h = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let map = h.get_or_insert_with(Default::default);
    for (at, w) in done {
        let list = map.entry(at).or_default();
        list.push(w);
        if list.len() > KEPT {
            list.remove(0);
        }
    }
}

/// The writer's chain over its copied stack (as the thread dump unwinds a stopped thread's).
fn unwound(ctx: &Context, hit: &Seen) -> Vec<usize> {
    let mut copy = hit.stack[..hit.stack_words].to_vec();
    let low = ctx.gpr[RSP] & !7;
    let high = low + 8 * copy.len() as u64;
    let at = copy.as_ptr() as u64;
    let moved = |v: &mut u64| {
        if (low..high).contains(v) {
            *v = *v - low + at;
        }
    };
    copy.iter_mut().for_each(moved);
    let mut ctx = *ctx;
    ctx.gpr.iter_mut().for_each(moved);
    let chain = super::seh::backtrace(ctx, Some((at as usize, at as usize + 8 * copy.len())));
    let base = chain.first().and_then(|&pc| unwind::image_base_of(pc)).unwrap_or(0);
    chain.iter().map(|&pc| pc.wrapping_sub(base)).collect()
}

/// The kept writes of the 32-bit word at `at`, oldest first (after draining the ring).
pub fn history(at: usize) -> Vec<Write> {
    drain();
    HISTORY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&(at & !3)).cloned())
        .unwrap_or_default()
}

/// Writes seen so far, writes the full ring dropped, faults that could not be stepped, and traps
/// that came before their store ran.
pub fn counts() -> (u64, u64, u64, u64) {
    (
        NEXT.load(Ordering::Relaxed),
        DROPPED.load(Ordering::Relaxed),
        UNSTEPPED.load(Ordering::Relaxed),
        EARLY.load(Ordering::Relaxed),
    )
}

/// Nanoseconds of `mach_absolute_time` ticks.
pub fn ticks_to_ns(t: u64) -> u64 {
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }
    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> i32;
    }
    let mut tb = Timebase { numer: 1, denom: 1 };
    // SAFETY: a valid out pointer.
    unsafe { mach_timebase_info(&mut tb) };
    (t as u128 * tb.numer as u128 / tb.denom.max(1) as u128) as u64
}

/// Now, in `mach_absolute_time` ticks.
pub fn now() -> u64 {
    // SAFETY: no arguments.
    unsafe { mach_absolute_time() }
}

/// Where `BAREMETAL_WATCH_POOL` finds the generation words: `d<rva>` a pool descriptor at
/// image+rva, `p<rva>` an image qword pointing at a descriptor, `g<rva>` an image qword pointing
/// at the generation words themselves; then the bytes to watch (hex, default 0x20000).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    kind: u8,
    rva: usize,
    len: usize,
}

/// Parses `BAREMETAL_WATCH_POOL`'s value.
pub fn parse(v: &str) -> Option<Spec> {
    let mut it = v.split(',');
    let first = it.next()?.trim();
    let kind = *first.as_bytes().first()?;
    if !matches!(kind, b'd' | b'p' | b'g') {
        return None;
    }
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let rva = hex(&first[1..])?;
    let len = match it.next() {
        Some(l) => hex(l).filter(|&l| l > 0)?,
        None => 0x2_0000,
    };
    Some(Spec { kind, rva, len })
}

/// The generation words' address the spec names now, read through `read` (qwords).
pub fn resolve(spec: Spec, image: usize, read: &dyn Fn(usize) -> Option<usize>) -> Option<usize> {
    let at = image + spec.rva;
    let words = match spec.kind {
        b'd' => read(at + 0x28)?,
        b'p' => read(read(at)? + 0x28)?,
        _ => read(at)?,
    };
    (words >= 0x1_0000 && words.is_multiple_of(4)).then_some(words)
}

/// `BAREMETAL_WATCH_POOL=<d|p|g><hex rva>[,<hex bytes>]` (#9): every half second the generation
/// words' address is read where the spec says, and the watch is (re)armed on it when it changes.
/// Pool descriptor layout (from runs, #9): slots at +0, stride at +8, generation words at +0x28.
pub fn start(image: usize) {
    let Ok(v) = baremetal_core::switches::WATCH_POOL.var() else { return };
    let Some(spec) = parse(&v) else {
        tracing::warn!("BAREMETAL_WATCH_POOL={v}: not <d|p|g><hex rva>[,<hex bytes>]; nothing watched");
        return;
    };
    tracing::warn!("BAREMETAL_WATCH_POOL: waiting for the generation words named by {spec:?}");
    std::thread::spawn(move || {
        let mut armed = 0usize;
        loop {
            if let Some(at) = resolve(spec, image, &|a| super::dump::read_checked(a))
                && at != armed
                && super::dump::read_checked(at).is_some()
            {
                arm(at, at + spec.len);
                tracing::warn!(
                    "BAREMETAL_WATCH_POOL: watching {at:#x}..{:#x} (the generation words named by {spec:?})",
                    at + spec.len
                );
                armed = at;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

/// Ends the watch: its pages writable again.
pub fn disarm() {
    if !active() {
        return;
    }
    let (lo, hi) = pages();
    ON.store(false, Ordering::Release);
    // SAFETY: the pages this watch closed.
    unsafe { mprotect(lo as *mut _, hi - lo, READ_WRITE) };
}

#[cfg(test)]
mod tests {
    use baremetal_platform::mem::{self, Protect};

    use super::*;

    fn protection(at: usize) -> Protect {
        mem::query(at).expect("mapped").protect
    }

    /// The watch is one per process: its tests take turns.
    static ONE: Mutex<()> = Mutex::new(());

    #[test]
    fn a_store_that_faults_again_before_its_step_leaves_the_trap_flag_as_the_thread_had_it() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let page = mem::page_size();
        // SAFETY: fresh memory of this test's.
        let p = unsafe { mem::alloc(None, page, Protect::READ_WRITE) }.unwrap() as usize;
        arm(p + 0x40, p + 0x80);
        for had in [0, TRAP_FLAG] {
            // Made-up registers of this thread, as a signal's machine context holds them.
            let mut regs = [0u64; 21];
            regs[T_RFLAGS] = had;
            regs[T_RIP] = 0x1000;
            // SAFETY: the registers are ours; no stack is copied (no bounds given).
            assert!(unsafe { on_write_fault(p + 0x40, regs.as_mut_ptr(), (0, 0)) });
            assert_ne!(regs[T_RFLAGS] & TRAP_FLAG, 0, "the step's flag is set");
            // Another thread's step closed the page before this store ran: it faults again, now
            // with the flag the first fault set.
            // SAFETY: the watched page.
            unsafe { mprotect(p as *mut _, page, READ) };
            // SAFETY: as above.
            assert!(unsafe { on_write_fault(p + 0x40, regs.as_mut_ptr(), (0, 0)) });
            // The store ran: the trap after it puts the flag back as the thread had it.
            regs[T_RIP] = 0x1004;
            // SAFETY: as above.
            assert!(unsafe { on_step(regs.as_mut_ptr()) });
            assert_eq!(regs[T_RFLAGS] & TRAP_FLAG, had, "the flag as the thread had it");
            // The slot is free again: a later trap of this thread is not the watch's.
            // SAFETY: as above.
            assert!(!unsafe { on_step(regs.as_mut_ptr()) });
        }
        disarm();
    }

    #[test]
    fn a_stack_pointer_outside_the_threads_stack_is_not_copied() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let page = mem::page_size();
        // SAFETY: fresh memory of this test's.
        let p = unsafe { mem::alloc(None, page, Protect::READ_WRITE) }.unwrap() as usize;
        arm(p + 0x40, p + 0x80);
        let mut regs = [0u64; 21];
        regs[T_RIP] = 0x1000;
        // Below the stack's limit and unmapped: copying from it would fault.
        regs[T_RSP] = 0x10;
        let stack = (0x7000_0000_0000, 0x7000_0010_0000);
        // SAFETY: the registers are ours; the bounds are made up and the copy must skip them.
        assert!(unsafe { on_write_fault(p + 0x48, regs.as_mut_ptr(), stack) });
        regs[T_RIP] = 0x1004;
        // SAFETY: as above.
        assert!(unsafe { on_step(regs.as_mut_ptr()) });
        let h = history(p + 0x48);
        assert_eq!(h.len(), 1, "the write is kept");
        assert!(h[0].chain.len() <= 1, "nothing to unwind: {:x?}", h[0].chain);
        disarm();
    }

    /// Threads faulting at once each claim their own ring entry (the claim is the state's CAS;
    /// the entry's write is borrowed only after it) while the reader drains: no write is lost or
    /// filed twice. Fewer writes per word than [`KEPT`], so a write filed twice is not trimmed.
    #[test]
    fn writes_of_threads_faulting_at_once_are_each_kept_once() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let page = mem::page_size();
        // SAFETY: fresh memory of this test's.
        let p = unsafe { mem::alloc(None, page, Protect::READ_WRITE) }.unwrap() as usize;
        arm(p, p + 0x100);
        const WRITES: usize = 3;
        const { assert!(WRITES < KEPT) };
        let threads: Vec<_> = (0..8)
            .map(|t| {
                std::thread::spawn(move || {
                    for _ in 0..WRITES {
                        // Made-up registers, as in the tests above.
                        let mut regs = [0u64; 21];
                        regs[T_RIP] = 0x1000;
                        // SAFETY: the registers are ours; no stack is copied (no bounds given).
                        assert!(unsafe { on_write_fault(p + 8 * t, regs.as_mut_ptr(), (0, 0)) });
                        regs[T_RIP] = 0x1004;
                        // SAFETY: as above.
                        assert!(unsafe { on_step(regs.as_mut_ptr()) });
                    }
                    me()
                })
            })
            .collect();
        let ports: Vec<u32> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        for (t, port) in ports.into_iter().enumerate() {
            let h = history(p + 8 * t);
            assert_eq!(h.len(), WRITES, "thread {t}'s writes, each once");
            assert!(
                h.iter().all(|w| w.port == port),
                "thread {t}'s writes name it"
            );
            assert!(
                h.windows(2).all(|w| w[0].time < w[1].time),
                "thread {t}'s writes are distinct"
            );
        }
        disarm();
    }

    #[test]
    fn the_spec_names_the_generation_words_three_ways() {
        assert_eq!(parse("d1000"), Some(Spec { kind: b'd', rva: 0x1000, len: 0x2_0000 }));
        assert_eq!(parse("p0x2000,400"), Some(Spec { kind: b'p', rva: 0x2000, len: 0x400 }));
        assert_eq!(parse("x1000"), None);
        assert_eq!(parse("g1000,0"), None);
        let mem: std::collections::HashMap<usize, usize> =
            [(0x5_1000 + 0x28, 0x9_0000), (0x5_2000, 0x7_0000), (0x7_0028, 0x9_4000), (0x5_3000, 0x9_8000)].into();
        let read = |a: usize| mem.get(&a).copied();
        let at = |s: &str| resolve(parse(s).unwrap(), 0x5_0000, &read);
        assert_eq!(at("d1000"), Some(0x9_0000));
        assert_eq!(at("p2000"), Some(0x9_4000));
        assert_eq!(at("g3000"), Some(0x9_8000));
        assert_eq!(at("g4000"), None, "nothing there yet");
    }

    #[test]
    fn every_store_into_the_range_is_kept_with_its_values_and_the_page_closes_again() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        crate::native::seh::signal::install();
        let page = mem::page_size();
        // SAFETY: fresh memory of this test's.
        let p = unsafe { mem::alloc(None, 2 * page, Protect::READ_WRITE) }.unwrap() as usize;
        let word = p + 0x40;
        arm(p + 0x40, p + 0x80);
        assert_eq!(protection(p), Protect::READ);
        let (seen, ..) = counts();
        for v in 1..=3u32 {
            // SAFETY: inside the allocation; the watch opens the page for the store.
            unsafe { (word as *mut u32).write_volatile(v << 17 | 0x1ffff) };
            // Closed again after each store's step: the next one faults too.
            assert_eq!(protection(p), Protect::READ, "closed after store {v}");
        }
        // Another thread's store is seen the same way.
        std::thread::spawn(move || {
            // SAFETY: as above.
            unsafe { (word as *mut u32).write_volatile(4 << 17 | 0x12) }
        })
        .join()
        .unwrap();
        // The same page outside the range: lands, nothing kept, closed again.
        // SAFETY: as above.
        unsafe { ((p + 0x200) as *mut u64).write_volatile(7) };
        // SAFETY: as above.
        assert_eq!(unsafe { ((p + 0x200) as *const u64).read_volatile() }, 7);
        assert_eq!(protection(p), Protect::READ);
        let h = history(word);
        let values: Vec<(u32, u32)> = h.iter().map(|w| (w.before, w.after)).collect();
        assert_eq!(
            values,
            [(0, 1 << 17 | 0x1ffff), (1 << 17 | 0x1ffff, 2 << 17 | 0x1ffff), (2 << 17 | 0x1ffff, 3 << 17 | 0x1ffff), (3 << 17 | 0x1ffff, 4 << 17 | 0x12)]
        );
        assert_ne!(h[0].port, h[3].port, "the other thread's store names that thread");
        assert!(h.windows(2).all(|w| w[0].time <= w[1].time));
        assert!(counts().0 >= seen + 4, "stores into the range fault");
        assert_eq!(counts().2, 0, "every store was stepped");
        // The trap flag is not left set: plain code runs on with no trap.
        let x = std::hint::black_box(1) + 1;
        assert_eq!(x, 2);
        disarm();
        assert_eq!(protection(p), Protect::READ_WRITE);
        // SAFETY: as above; no fault now.
        unsafe { (word as *mut u32).write_volatile(9) };
        assert_eq!(history(word).len(), 4);
    }
}
