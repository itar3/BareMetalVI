//! `BAREMETAL_DUMP_THREADS=<seconds>`: after that long, log what every title
//! thread is doing: in a host call (which import, from where in the title)
//! or in title code, with a call chain from the unwind tables. A debugging
//! aid for a title that stops making progress.

use std::time::Duration;

use super::bridge::{RCX_BELOW_RBP, traced_name};
use super::seh::context::{Context, RBP, RSP};
use super::seh::unwind;
use super::teb::{
    OFF_IN_HOST, OFF_IN_HOST_CTX, OFF_IN_HOST_RBP, OFF_IN_HOST_RET, OFF_STACK_BASE, OFF_STACK_LIMIT,
};

fn seconds() -> Option<u64> {
    static SECS: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *SECS.get_or_init(|| baremetal_core::switches::DUMP_THREADS.var().ok()?.parse().ok())
}

/// Whether the dump is asked for (imports then carry their names).
pub fn enabled() -> bool {
    seconds().is_some()
}

/// `BAREMETAL_WATCH_MEM=<hex address>`: every second, the qwords of the 4 KiB around the address
/// that changed since the last look are logged (data only; for finding what writes a flag).
pub fn start_mem_watch() {
    let Some(at) = baremetal_core::switches::WATCH_MEM.var()
        .ok()
        .and_then(|v| usize::from_str_radix(v.trim_start_matches("0x"), 16).ok())
    else {
        return;
    };
    std::thread::spawn(move || {
        let base = (at & !0xfff) as usize;
        let mut last: Vec<Option<usize>> = vec![None; 512];
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let mut lines = Vec::new();
            for (i, old) in last.iter_mut().enumerate() {
                let now = read_checked(base + i * 8);
                if *old != now && old.is_some() {
                    lines.push(format!("{:#x}: {:x?} -> {:x?}", base + i * 8, old, now));
                }
                *old = now;
            }
            if !lines.is_empty() {
                tracing::warn!("mem watch: {} changed: {}", lines.len(), lines[..lines.len().min(24)].join("; "));
            }
        }
    });
}

/// `BAREMETAL_HOLD_BYTE=<hex address>:<hex byte>`: keeps that byte of title
/// memory at the value, rewritten every 250 ms. Debugging aid, e.g. holding a
/// title watchdog's pause flag while slow storage stretches its init.
pub fn start_hold_byte() {
    let Some((at, value)) = baremetal_core::switches::HOLD_BYTE.var().ok().and_then(|v| {
        let (a, b) = v.split_once(':')?;
        Some((usize::from_str_radix(a.trim_start_matches("0x"), 16).ok()?, u8::from_str_radix(b, 16).ok()?))
    }) else {
        return;
    };
    tracing::warn!("holding byte {at:#x} at {value:#x}");
    std::thread::spawn(move || loop {
        // SAFETY: debugging aid; the address is title data the user named.
        unsafe { (at as *mut u8).write_volatile(value) };
        std::thread::sleep(Duration::from_millis(250));
    });
}

/// Starts the dumping thread if `BAREMETAL_DUMP_THREADS` is set.
pub fn start() {
    let Some(secs) = seconds() else { return };
    std::thread::spawn(move || {
        // 0: only at the title's first breakpoint or fatal fault (`report_at_fault`).
        if secs == 0 {
            return;
        }
        std::thread::sleep(Duration::from_secs(secs));
        report();
    });
}

/// How long a faulting thread waits for the dump it asked for.
const FAULT_WAIT: Duration = Duration::from_secs(60);

/// With `BAREMETAL_DUMP_THREADS=0`, the dump is taken once: when the title first hits a breakpoint
/// (its asserts, at the first chance) or an access violation (its fatal-error path writes to
/// address 0) or stack overflow that no handler took. `unhandled` says the dispatch is past
/// every handler.
pub fn report_at_fault(code: u32, unhandled: bool) {
    static TAKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if seconds() != Some(0) || !claim(&TAKEN, code, unhandled) {
        return;
    }
    // On a thread of its own, as the timed dump is: the faulting thread may hold host locks the
    // report takes (title code called back from a host call), so it only waits, and not for
    // ever: a fatal fault stays fatal if the dump hangs.
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        report();
        let _ = done.send(());
    });
    let _ = wait.recv_timeout(FAULT_WAIT);
}

/// Whether this fault takes the one dump. An access violation at the first chance does not: the
/// title's own handlers take some and go on, and the dump is for the one nobody takes. Never
/// waits: a second faulting thread goes on while the first one's dump is written.
fn claim(taken: &std::sync::atomic::AtomicBool, code: u32, unhandled: bool) -> bool {
    let wanted = match code {
        0x8000_0003 => true,
        // An access violation or a stack overflow nobody took (#541).
        0xC000_0005 | 0xC000_00FD => unhandled,
        _ => false,
    };
    wanted && !taken.swap(true, std::sync::atomic::Ordering::Relaxed)
}

fn report() {
    {
        tracing::warn!(
            "clzero/sse4a emulations so far: {}, cache-hint SIGILLs skipped: {}",
            super::seh::signal::EMULATED.load(std::sync::atomic::Ordering::Relaxed),
            super::seh::signal::CACHE_HINTS_SKIPPED.load(std::sync::atomic::Ordering::Relaxed),
        );
        if let Some((at, n)) = baremetal_core::switches::DUMP_MEM.var().ok().and_then(|v| {
            let (a, n) = v.split_once(',')?;
            Some((usize::from_str_radix(a.trim_start_matches("0x"), 16).ok()?, n.parse::<usize>().ok()?))
        }) {
            let words: Vec<String> = (0..n)
                .map(|i| read_checked(at + 8 * i).map_or("-".into(), |x| format!("{x:x}")))
                .collect();
            tracing::warn!("memory at {at:#x}: {}", words.join(" "));
        }
        if let Ok(list) = baremetal_core::switches::FIND_QWORD.var() {
            // `@<hex>`: the qword at that address (an object's method table pointer, say).
            let values: Vec<u64> = list
                .split(',')
                .filter_map(|v| match v.strip_prefix('@') {
                    Some(at) => read_checked(usize::from_str_radix(at, 16).ok()?).map(|x| x as u64),
                    None => u64::from_str_radix(v.trim_start_matches("0x"), 16).ok(),
                })
                .collect();
            find_qwords(&values);
        }
        super::bridge::report_callbacks();
        for line in collect() {
            tracing::warn!("{line}");
        }
    }
}

/// `BAREMETAL_FIND_QWORD=<hex>,<hex>,...` (with `BAREMETAL_DUMP_THREADS`): every aligned qword of
/// resident readable memory equal to one of the values is logged with the 0x100 bytes from it
/// (for finding heap objects by their method table, data only). `@<hex>` stands for the qword
/// at that address.
fn find_qwords(values: &[u64]) {
    let mut at = 0x1_0000usize;
    let mut found = 0;
    let mut chunk = vec![0u64; 0x2_0000];
    while let Some(r) = baremetal_platform::mem::next_region(at) {
        // A region that grows while we look is seen again from where we stopped.
        let (start, end) = (r.base.max(at), r.base + r.len);
        at = end;
        if r.protect.0 & 1 == 0 || found >= 64 {
            continue;
        }
        let mut p = start;
        while p < end && found < 64 {
            let n = (end - p).min(chunk.len() * 8);
            // Pages never touched would take minutes to read in huge reservations.
            if resident(p, n) && read_into(p, &mut chunk[..n / 8]) {
                for (i, &w) in chunk[..n / 8].iter().enumerate() {
                    // Not our own buffer or locals.
                    let own = chunk.as_ptr_range();
                    let near_stack = (p + 8 * i).abs_diff(&raw const found as usize) < 0x1_0000;
                    if values.contains(&w)
                        && !own.contains(&((p + 8 * i) as *const u64))
                        && !near_stack
                    {
                        let hit = p + 8 * i;
                        let words: Vec<String> = (0..32)
                            .map(|k| {
                                read_checked(hit + 8 * k).map_or("-".into(), |x| format!("{x:x}"))
                            })
                            .collect();
                        tracing::warn!("qword {w:#x} at {hit:#x}: {}", words.join(" "));
                        found += 1;
                    }
                }
            }
            p += n;
        }
    }
    tracing::warn!("qwords {values:x?}: {found} found");
}

/// Whether any page of the range is in memory.
fn resident(at: usize, len: usize) -> bool {
    unsafe extern "C" {
        fn mincore(addr: *const std::ffi::c_void, len: usize, vec: *mut u8) -> i32;
    }
    let page = baremetal_platform::mem::page_size();
    let (first, count) = page_span(at, len, page);
    let mut pages = vec![0u8; count];
    // SAFETY: `pages` has one byte per page the range touches, which is what `mincore` writes.
    let ok = unsafe { mincore(first as *const _, count * page, pages.as_mut_ptr()) } == 0;
    ok && pages.iter().any(|&b| b & 1 != 0)
}

/// The first page of `[at, at + len)` and how many pages it touches. `mincore` writes a byte for
/// each, from the page that holds `at`, so an unaligned range touches one more than `len` fills.
fn page_span(at: usize, len: usize, page: usize) -> (usize, usize) {
    let first = at & !(page - 1);
    (first, (at + len - first).div_ceil(page))
}

/// Reads `out.len()` qwords from `at`, if the kernel can.
pub(crate) fn read_into(at: usize, out: &mut [u64]) -> bool {
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn mach_vm_read_overwrite(
            task: u32,
            address: u64,
            size: u64,
            data: u64,
            out: *mut u64,
        ) -> i32;
    }
    let mut got = 0u64;
    let size = (out.len() * 8) as u64;
    // SAFETY: `out` is that many writable bytes; the kernel checks the source.
    let r = unsafe {
        mach_vm_read_overwrite(
            mach_task_self_,
            at as u64,
            size,
            out.as_mut_ptr() as u64,
            &mut got,
        )
    };
    r == 0 && got == size
}

pub(crate) use super::read_checked;

fn read(teb: usize, off: usize) -> usize {
    // SAFETY: inside a live TEB block.
    unsafe { ((teb + off) as *const usize).read() }
}

/// The most stack words copied from a stopped thread (1 MiB; a chain that goes above is cut).
const STACK_WORDS: usize = 0x2_0000;

/// What the dump needs of a thread that only exists while it is stopped.
struct Snapshot<'a> {
    /// The bridge's record of a host call: the target (0 in title code), the title's return
    /// address, the stub's context word and the bridge's `rbp`.
    in_host: [usize; 4],
    /// The registers, when the thread is not in a host call and they could be read.
    ctx: Option<Context>,
    /// The stack from `start` up, as it was.
    start: usize,
    stack: &'a [u64],
}

impl Snapshot<'_> {
    /// The qword the stopped thread had at `at` on its stack.
    fn word(&self, at: usize) -> Option<usize> {
        let i = at.checked_sub(self.start)? / 8;
        (at.is_multiple_of(8) && i < self.stack.len()).then(|| self.stack[i] as usize)
    }
}

/// Stops the thread, copies its registers and stack into `raw` and lets it go on. The stopped
/// thread may hold any lock (the unwind tables', the allocator's, the log's), so nothing between
/// the suspend and the resume locks, allocates or logs: only reads and kernel calls.
fn snapshot(teb: usize, port: super::threadctl::ThreadPort, raw: &mut [u64]) -> Option<Snapshot<'_>> {
    if !port.suspend() {
        return None;
    }
    let (limit, base) = (read(teb, OFF_STACK_LIMIT), read(teb, OFF_STACK_BASE));
    let in_host = [OFF_IN_HOST, OFF_IN_HOST_RET, OFF_IN_HOST_CTX, OFF_IN_HOST_RBP].map(|off| read(teb, off));
    let mut ctx = Context::zeroed();
    let have = in_host[0] == 0 && port.context(&mut ctx);
    // In a host call: from below the bridge's frame (the registers and arguments it pushed).
    let sp = if in_host[0] != 0 { in_host[3].wrapping_sub(RCX_BELOW_RBP) } else { ctx.gpr[RSP] as usize } & !7;
    let mut words = 0;
    if (limit..base).contains(&sp) {
        let n = ((base - sp) / 8).min(raw.len());
        if read_into(sp, &mut raw[..n]) {
            words = n;
        }
    }
    port.resume();
    Some(Snapshot { in_host, ctx: have.then_some(ctx), start: sp, stack: &raw[..words] })
}

/// The call chain from `ctx` over the copied stack. The unwinder reads memory at the addresses
/// the registers hold, so the copy is made to look like the stack it came from: every register
/// and stack word that points into the copied range (saved frame pointers, which the frames
/// above are found by) is moved by the distance to the copy. Return addresses point at images,
/// never into the stack, so the chain is the one the live stack would give.
fn chain_over(s: &Snapshot, mut ctx: Context) -> Vec<usize> {
    let mut copy = s.stack.to_vec();
    let (low, at) = (s.start as u64, copy.as_ptr() as usize);
    let high = low + 8 * copy.len() as u64;
    let moved = |v: &mut u64| {
        if (low..high).contains(v) {
            *v = (*v - low) + at as u64;
        }
    };
    copy.iter_mut().for_each(moved);
    ctx.gpr.iter_mut().for_each(moved);
    super::seh::backtrace(ctx, Some((at, at + 8 * copy.len())))
}

fn collect() -> Vec<String> {
    let me = super::threadctl::ThreadPort::current();
    let mut raw = vec![0u64; STACK_WORDS];
    let mut out = Vec::new();
    for (teb, port, id) in super::teb::live_threads() {
        if port == me {
            continue;
        }
        if let Some(s) = snapshot(teb, port, &mut raw) {
            out.push(describe(id, &s));
        }
    }
    out
}

/// One thread's line of the dump, from its snapshot (the thread runs again by now).
fn describe(id: u32, s: &Snapshot) -> String {
    let mut line = format!("thread {id}: ");
    let mut chain = Vec::new();
    let [target, ret, stub, rbp] = s.in_host;
    {
        if target != 0 {
            let name = traced_name(stub)
                .map_or(format!("host function {target:#x}"), |(dll, name, slot)| {
                    if name.is_empty() {
                        format!("{dll} method {slot:#x}")
                    } else {
                        format!("{dll}!{name}")
                    }
                });
            line += &format!("in {name}");
            // The bridge's frame: the title's rbp is at [rbp], the return
            // address at [rbp + 8], the title's rsp after it at rbp + 16.
            let mut ctx = Context::zeroed();
            ctx.rip = ret as u64;
            ctx.gpr[RSP] = (rbp + 16) as u64;
            ctx.gpr[RBP] = s.word(rbp).unwrap_or(0) as u64;
            chain = chain_over(s, ctx);
            // BAREMETAL_DUMP_REGS=1: the title's callee-saved registers at the call (the bridge
            // pushed them below its frame pointer) and the qwords they point at.
            if baremetal_core::switches::DUMP_REGS.on() {
                let regs: Vec<String> = ["rbx", "rdi", "rsi", "r12", "r13", "r14"]
                    .iter()
                    .enumerate()
                    .map(|(i, n)| {
                        let v = s.word(rbp - 8 * (i + 1)).unwrap_or(0);
                        // Not into the image: only data.
                        let words: Vec<String> = (0..4)
                            .filter(|_| !(0x1_4000_0000..0x1_4600_0000).contains(&v))
                            .map(|w| read_checked(v + 8 * w).map_or("-".into(), |x| format!("{x:x}")))
                            .collect();
                        format!("{n}={v:#x} [{}]", words.join(" "))
                    })
                    .collect();
                let arg = |off: usize| s.word(rbp - off).unwrap_or(0);
                line += &format!(" args {:#x} {:#x} regs {}", arg(RCX_BELOW_RBP), arg(RCX_BELOW_RBP - 8), regs.join(" "));
            }
            // BAREMETAL_DUMP_STACK=1: the title's stack words above the call, and 4 qwords behind
            // each that points at data (not at the image's code).
            if baremetal_core::switches::DUMP_STACK.on() && chain.len() > 2 && !read_all_bases(&chain) {
                let mut out = Vec::new();
                for i in 0..96 {
                    let at = rbp + 16 + 8 * i;
                    let Some(v) = s.word(at) else { break };
                    let data = (0x1_4600_0000..0x7fff_ffff_0000).contains(&v) && v & 7 == 0;
                    let words: Vec<String> = if data {
                        (0..4).map(|w| read_checked(v + 8 * w).map_or("-".into(), |x| format!("{x:x}"))).collect()
                    } else {
                        Vec::new()
                    };
                    out.push(format!("+{:#x}: {v:x} [{}]", 8 * i, words.join(" ")));
                }
                line += &format!(" stack {}", out.join(" | "));
            }
        } else if let Some(ctx) = s.ctx {
            if unwind::image_base_of(ctx.rip as usize).is_some() {
                line += "in title code";
                chain = chain_over(s, ctx);
            } else {
                line += &format!("in host code at {:#x}", ctx.rip);
            }
        }
        let base = chain.first().and_then(|&pc| unwind::image_base_of(pc)).unwrap_or(0);
        let offsets: Vec<usize> = chain.iter().map(|&pc| pc.wrapping_sub(base)).collect();
        format!("{line}, title image+ {offsets:x?}")
    }
}

/// The calling thread's title call chain (image offsets) while it is in a host call, for
/// diagnostics such as `BAREMETAL_TRACE_HANDLES`.
pub fn caller_chain() -> Vec<usize> {
    let teb = super::teb::current() as usize;
    if teb == 0 || read(teb, OFF_IN_HOST) == 0 {
        return Vec::new();
    }
    let rbp = read(teb, OFF_IN_HOST_RBP);
    let mut ctx = Context::zeroed();
    ctx.rip = read(teb, OFF_IN_HOST_RET) as u64;
    ctx.gpr[RSP] = (rbp + 16) as u64;
    // SAFETY: the bridge's own frame on this thread's stack.
    ctx.gpr[RBP] = unsafe { (rbp as *const u64).read() };
    let bounds = Some((read(teb, OFF_STACK_LIMIT), read(teb, OFF_STACK_BASE)));
    let chain = super::seh::backtrace(ctx, bounds);
    let base = chain.first().and_then(|&pc| unwind::image_base_of(pc)).unwrap_or(0);
    chain.iter().map(|&pc| pc.wrapping_sub(base)).collect()
}

/// The calling thread's title call chain formatted as `<module>+<rva:#x>` entries while inside a
/// host call (matching Windows `kernel::host::callers`).
pub fn caller_locations() -> Vec<String> {
    let teb = super::teb::current() as usize;
    if teb == 0 || read(teb, OFF_IN_HOST) == 0 {
        return Vec::new();
    }
    let rbp = read(teb, OFF_IN_HOST_RBP);
    let Some(saved_rbp) = (rbp != 0).then(|| read_checked(rbp)).flatten() else {
        return Vec::new();
    };
    let mut ctx = Context::zeroed();
    ctx.rip = read(teb, OFF_IN_HOST_RET) as u64;
    ctx.gpr[RSP] = (rbp + 16) as u64;
    ctx.gpr[RBP] = saved_rbp as u64;
    let bounds = Some((read(teb, OFF_STACK_LIMIT), read(teb, OFF_STACK_BASE)));
    super::seh::backtrace(ctx, bounds)
        .into_iter()
        .take(12)
        .map(|pc| match unwind::image_base_of(pc) {
            Some(base) => {
                let name = super::dll::find_base(base).map_or("image", |d| d.name.as_str());
                format!("{name}+{:#x}", pc.wrapping_sub(base))
            }
            None => format!("{pc:#x}"),
        })
        .collect()
}

/// Whether the chain is not the main wait loop's (the stack dump is for one thread).
fn read_all_bases(chain: &[usize]) -> bool {
    let base = chain.first().and_then(|&pc| unwind::image_base_of(pc)).unwrap_or(0);
    !chain.iter().any(|&pc| pc.wrapping_sub(base) == 0x1d83996)
}

/// A title code range the spin trace watches: a loop that, entered with the wrong data, never
/// leaves (#9: the title's object lookup, which has no exit for a handle that is in no group).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpinSite {
    pub name: &'static str,
    /// Absolute addresses, `start..end`.
    pub start: usize,
    pub end: usize,
}

static SPIN_SITES: std::sync::Mutex<Vec<SpinSite>> = std::sync::Mutex::new(Vec::new());
static SPIN_IMAGE: std::sync::Mutex<Option<(usize, usize)>> = std::sync::Mutex::new(None);

/// Registers the code ranges `BAREMETAL_TRACE_SPIN` watches (`baremetal-game`'s per-build list) in
/// the image at `image` (base, length).
pub fn add_spin_sites(image: (usize, usize), sites: &[SpinSite]) {
    *SPIN_IMAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(image);
    SPIN_SITES.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(sites);
}

/// How many samples in a row a thread must be inside a site before it is reported.
const SPIN_SAMPLES: u32 = 5;

/// `BAREMETAL_TRACE_SPIN=<ms>`'s interval, if set (0 or junk: 1000 ms).
fn spin_interval() -> Option<Duration> {
    let v = baremetal_core::switches::TRACE_SPIN.var().ok()?;
    let ms = v.trim().parse::<u64>().ok().filter(|&ms| ms > 0).unwrap_or(1000);
    Some(Duration::from_millis(ms))
}

/// Per thread, how many samples in a row found it in which site. A thread is reported once, when
/// its run reaches [`SPIN_SAMPLES`]; it is reported again only after it has left the site.
#[derive(Default)]
struct SpinTracker {
    runs: std::collections::HashMap<u32, (usize, u32)>,
}

impl SpinTracker {
    /// One sample of thread `id`: the index of the site its `rip` is in, if any. True when this
    /// sample makes the thread a spinner.
    fn observe(&mut self, id: u32, site: Option<usize>) -> bool {
        let Some(site) = site else {
            self.runs.remove(&id);
            return false;
        };
        let run = self.runs.entry(id).or_insert((site, 0));
        if run.0 != site {
            *run = (site, 0);
        }
        run.1 = run.1.saturating_add(1);
        run.1 == SPIN_SAMPLES
    }

    /// Forgets threads that are gone.
    fn keep(&mut self, live: &[u32]) {
        self.runs.retain(|id, _| live.contains(id));
    }
}

fn site_of(sites: &[SpinSite], rip: u64) -> Option<usize> {
    sites.iter().position(|s| (s.start..s.end).contains(&(rip as usize)))
}

/// Samples every title thread's `rip` once; returns the threads this sample made spinners, with
/// their site's index.
fn spin_sample(sites: &[SpinSite], tracker: &mut SpinTracker) -> Vec<(usize, super::threadctl::ThreadPort, u32, usize)> {
    let me = super::threadctl::ThreadPort::current();
    let threads = super::teb::live_threads();
    let mut found = Vec::new();
    for &(teb, port, id) in &threads {
        if port == me || !port.suspend() {
            continue;
        }
        let rip = port.rip();
        port.resume();
        let site = rip.and_then(|rip| site_of(sites, rip));
        if tracker.observe(id, site) {
            found.push((teb, port, id, site.unwrap_or(0)));
        }
    }
    tracker.keep(&threads.iter().map(|t| t.2).collect::<Vec<_>>());
    found
}

/// A pooled-object handle as the title's lookup builds it (#9, read from runs, not documented):
/// the slot in the low 17 bits, the pool id in bits 17 to 21, the generation from bit 22.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Handle {
    slot: u32,
    pool: u32,
    generation: u32,
}

impl Handle {
    fn of(k: u32) -> Handle {
        Handle { slot: k & 0x1_ffff, pool: (k >> 17) & 0x1f, generation: k >> 22 }
    }
}

/// A pool descriptor as the lookup reads it (#9, from runs): the slots' base at +0, the slot
/// stride at +8 and the generation words (32-bit, one a slot) through the pointer at +0x28.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PoolDesc {
    pub(crate) at: usize,
    pub(crate) base: usize,
    pub(crate) stride: usize,
    pub(crate) generations: usize,
}

pub(crate) fn pool_desc(at: usize, read: &dyn Fn(usize) -> Option<usize>) -> Option<PoolDesc> {
    if at < 0x1_0000 || !at.is_multiple_of(8) {
        return None;
    }
    let (base, stride, generations) = (read(at)?, read(at + 8)?, read(at + 0x28)?);
    let plausible = (8..=1 << 20).contains(&stride)
        && base >= 0x1_0000
        && generations >= 0x1_0000
        && generations.is_multiple_of(4)
        && read(base & !7).is_some();
    plausible.then_some(PoolDesc { at, base, stride, generations })
}

/// Which (handle, descriptor) pairs among the stopped thread's values agree with each other as
/// the lookup builds its key: the handle's slot's generation word holds the handle's generation
/// in its high bits. `values` are its registers and stack words. A live slot's word has its low 17
/// bits all set; a freed one holds a free-list link there (#9, from runs).
fn lookups(values: &[usize], read: &dyn Fn(usize) -> Option<usize>) -> Vec<(u32, Handle, PoolDesc, u32)> {
    let read32 = |at: usize| read(at & !7).map(|q| (q >> (8 * (at & 7))) as u32);
    let descs: Vec<PoolDesc> = values.iter().filter_map(|&v| pool_desc(v, read)).collect();
    let mut out = Vec::new();
    for &v in values {
        let k = v as u32;
        let h = Handle::of(k);
        if h.generation == 0 || h.generation > 0x3ff || h.slot == 0 {
            continue;
        }
        for d in &descs {
            let Some(word) = read32(d.generations + 4 * h.slot as usize) else { continue };
            if word >> 17 == h.generation && !out.iter().any(|o: &(u32, Handle, PoolDesc, u32)| o.0 == k && o.2 == *d) {
                out.push((k, h, *d, word));
            }
        }
    }
    out
}

/// Image offsets of the qwords in the image that hold `value`.
pub(crate) fn image_refs(value: usize, (base, len): (usize, usize)) -> Vec<usize> {
    let mut found = Vec::new();
    let mut chunk = vec![0u64; 0x2_0000];
    let mut at = base;
    while at < base + len && found.len() < 8 {
        let n = (base + len - at).min(chunk.len() * 8) / 8;
        if n == 0 {
            break;
        }
        if read_into(at, &mut chunk[..n]) {
            found.extend(chunk[..n].iter().enumerate().filter(|w| *w.1 as usize == value).map(|(i, _)| at - base + 8 * i));
        }
        at += n * 8;
    }
    found.truncate(8);
    found
}

/// Pool descriptors in the image, or pointed at by an image qword, whose generation word for one
/// of `handles` agrees with it (as [`lookups`] pairs them): the descriptors' addresses.
fn image_descriptors(handles: &[u32], (base, len): (usize, usize)) -> Vec<usize> {
    let heap = |q: u64| (0x1_0000..0x8000_0000_0000).contains(&q) && q & 7 == 0 && !(base as u64..(base + len) as u64).contains(&q);
    let read32 = |at: usize| read_checked(at & !7).map(|q| (q >> (8 * (at & 7))) as u32);
    let agrees = |d: &PoolDesc| {
        handles.iter().map(|&k| Handle::of(k)).any(|h| {
            read32(d.generations + 4 * h.slot as usize).is_some_and(|w| w >> 17 == h.generation)
                && h.slot as usize * d.stride < 1 << 34
        })
    };
    let mut found = Vec::new();
    let mut chunk = vec![0u64; 0x2_0000];
    let mut at = base;
    let mut seen = std::collections::HashSet::new();
    while at < base + len && found.len() < 16 {
        let n = ((base + len - at) / 8).min(chunk.len());
        if n < 6 || !read_into(at, &mut chunk[..n]) {
            at += n.max(1) * 8;
            continue;
        }
        for i in 0..n - 5 {
            let w = &chunk[i..i + 6];
            // A descriptor in the image itself.
            if heap(w[0]) && (8..=1 << 20).contains(&w[1]) && heap(w[5]) && w[5] & 3 == 0 {
                let d = PoolDesc { at: at + 8 * i, base: w[0] as usize, stride: w[1] as usize, generations: w[5] as usize };
                if agrees(&d) && seen.insert(d.at) {
                    found.push(d.at);
                }
            }
            // A pointer to one.
            if heap(w[0]) {
                let mut desc = [0u64; 6];
                if read_into(w[0] as usize, &mut desc)
                    && heap(desc[0])
                    && (8..=1 << 20).contains(&desc[1])
                    && heap(desc[5])
                {
                    let d = PoolDesc { at: w[0] as usize, base: desc[0] as usize, stride: desc[1] as usize, generations: desc[5] as usize };
                    if agrees(&d) && seen.insert(d.at) {
                        found.push(d.at);
                    }
                }
            }
        }
        at += (n - 5) * 8;
    }
    found
}

/// The descriptors among `words` (memory read from `at`) for `handle` whose slot holds one of
/// `objects` (a pointer inside the slot `base + slot * stride`) and whose generation word for the
/// slot agrees with the handle (`read32` reads it).
fn descriptors_in(
    words: &[u64],
    at: usize,
    handle: Handle,
    objects: &[usize],
    read32: &dyn Fn(usize) -> Option<u32>,
) -> Vec<PoolDesc> {
    let slot = handle.slot as u64;
    let mut found = Vec::new();
    for (i, w) in words.windows(6).enumerate() {
        let (base, stride, gens) = (w[0], w[1], w[5]);
        if !(8..=1 << 20).contains(&stride) || base < 0x1_0000 || gens < 0x1_0000 || gens & 3 != 0 {
            continue;
        }
        let Some(object) = base.checked_add(slot * stride) else { continue };
        if !objects.iter().any(|&o| (o as u64).wrapping_sub(object) < stride) {
            continue;
        }
        let d = PoolDesc { at: at + 8 * i, base: base as usize, stride: stride as usize, generations: gens as usize };
        if read32(d.generations + 4 * slot as usize).is_some_and(|w| w >> 17 == handle.generation) {
            found.push(d);
        }
    }
    found
}

/// The end of the user address space: no region past it is searched.
const USER_END: usize = 0x8000_0000_0000;

/// Pool descriptors in writable memory for `handle` whose slot holds one of `objects` and whose
/// generation word agrees ([`descriptors_in`]). A scan of every resident writable region (a
/// descriptor lives in the image's data or on the heap, never in read-only mappings such as the
/// shared cache): seconds, once.
fn memory_descriptors(handle: Handle, objects: &[usize]) -> Vec<PoolDesc> {
    let read32 = |at: usize| read_checked(at & !7).map(|q| (q >> (8 * (at & 7))) as u32);
    let writable = baremetal_platform::mem::Protect::READ_WRITE.0;
    let mut found = Vec::new();
    let mut chunk = vec![0u64; 0x2_0000];
    let own = chunk.as_ptr() as usize..chunk.as_ptr() as usize + chunk.len() * 8;
    let mut at = 0x1_0000usize;
    while at < USER_END && found.len() < 8 {
        let Some(r) = baremetal_platform::mem::next_region(at) else { break };
        let (start, end) = (r.base.max(at), r.base.saturating_add(r.len).min(USER_END));
        if end <= at {
            break;
        }
        at = end;
        if r.protect.0 & writable != writable {
            continue;
        }
        let mut p = start;
        while p + 48 <= end {
            let n = ((end - p) / 8).min(chunk.len());
            if n < 6 {
                break;
            }
            if resident(p, n * 8) && read_into(p, &mut chunk[..n]) {
                found.extend(
                    descriptors_in(&chunk[..n], p, handle, objects, &read32).into_iter().filter(|d| !own.contains(&d.at)),
                );
            }
            p += (n - 5) * 8;
        }
    }
    found
}

/// The pool probe's lines for a spinner (`BAREMETAL_TRACE_SPIN`): numbers and addresses only.
fn pool_probe(s: &Snapshot, image: Option<(usize, usize)>) -> (Vec<String>, Vec<usize>) {
    let Some(ctx) = s.ctx else { return (vec!["pool probe: no registers".into()], Vec::new()) };
    let mut values: Vec<usize> = ctx.gpr.iter().map(|&v| v as usize).collect();
    values.extend(s.stack.iter().take(256).map(|&v| v as usize));
    let mut hits = lookups(&values, &|at| read_checked(at));
    let mut head = vec![format!(
        "pool probe: rcx {:#x} (as a handle: {:?}); registers {:x?}",
        ctx.gpr[1] as u32,
        Handle::of(ctx.gpr[1] as u32),
        ctx.gpr
    )];
    if hits.is_empty()
        && let Some(image) = image
    {
        // The descriptor is not in a register: look for it in the image, for the handles the
        // registers hold.
        let handles: Vec<u32> = ctx.gpr.iter().map(|&v| v as u32).filter(|&k| {
            let h = Handle::of(k);
            (1..=0x3ff).contains(&h.generation) && h.slot != 0
        }).collect();
        let descs = image_descriptors(&handles, image);
        head.push(format!(
            "pool probe: {} descriptor(s) in or named by the image agree: {:x?}",
            descs.len(),
            descs.iter().map(|&d| if (image.0..image.0 + image.1).contains(&d) { d - image.0 } else { d }).collect::<Vec<_>>()
        ));
        values.extend(descs);
        hits = lookups(&values, &|at| read_checked(at));
    }
    if hits.is_empty() {
        // Nor there: any descriptor in memory whose slot for the handle in rcx holds a pointer
        // the spinner has.
        let h = Handle::of(ctx.gpr[1] as u32);
        let objects: Vec<usize> = values.iter().copied().filter(|v| (0x1_0000..USER_END).contains(v)).collect();
        let found = memory_descriptors(h, &objects);
        head.push(format!(
            "pool probe: {} descriptor(s) in memory hold an object the spinner points at for rcx's handle: {:x?}",
            found.len(),
            found.iter().map(|d| (d.at, d.base, d.stride, d.generations)).collect::<Vec<_>>()
        ));
        values.extend(found.iter().map(|d| d.at));
        hits = lookups(&values, &|at| read_checked(at));
    }
    if hits.is_empty() {
        head.push("pool probe: no handle and pool descriptor agree".into());
        return (head, Vec::new());
    }
    let words = hits.iter().map(|(_, h, d, _)| d.generations + 4 * h.slot as usize).collect();
    let lines = hits.iter()
        .map(|(k, h, d, word)| {
            let refs = |v| image.map_or(Vec::new(), |i| image_refs(v, i));
            format!(
                "pool probe: handle {k:#x} (pool {} slot {:#x} generation {}): the slot's generation word {word:#x} \
                 (generation {}, {}) at {:#x}; descriptor {:#x} (slots {:#x}, stride {:#x}, generation words {:#x}); \
                 object {:#x}; image qwords holding the descriptor at image+ {:x?}, the generation words' address at image+ {:x?}",
                h.pool,
                h.slot,
                h.generation,
                word >> 17,
                if word & 0x1_ffff == 0x1_ffff { "live".to_string() } else { format!("free, link {:#x}", word & 0x1_ffff) },
                d.generations + 4 * h.slot as usize,
                d.at,
                d.base,
                d.stride,
                d.generations,
                d.base + d.stride * h.slot as usize,
                refs(d.at),
                refs(d.generations),
            )
        })
        .collect::<Vec<String>>();
    head.extend(lines);
    (head, words)
}

/// The kept writes of a generation word (`BAREMETAL_WATCH_POOL`), as lines.
fn word_history(at: usize, now: u64) -> Vec<String> {
    use super::pool_watch;
    if !pool_watch::range().is_some_and(|(s, e)| (s..e).contains(&at)) {
        return vec![format!("pool watch: {at:#x} is not watched")];
    }
    let (seen, dropped, unstepped, early) = pool_watch::counts();
    let mut lines = vec![format!(
        "pool watch: writes to {at:#x} (of {seen} faults, {dropped} dropped by a full ring, {unstepped} not stepped, {early} early traps):"
    )];
    for w in pool_watch::history(at) {
        let ago = pool_watch::ticks_to_ns(now.saturating_sub(w.time)) as f64 / 1e9;
        lines.push(format!(
            "pool watch:   {ago:.3} s before: thread port {:#x} wrote {:#x} -> {:#x} (generation {} -> {}, {}) from image+ {:x?}",
            w.port,
            w.before,
            w.after,
            w.before >> 17,
            w.after >> 17,
            if w.after & 0x1_ffff == 0x1_ffff { "live".to_string() } else { format!("free, link {:#x}", w.after & 0x1_ffff) },
            w.chain,
        ));
    }
    lines
}

/// `BAREMETAL_TRACE_SPIN=<ms>`: samples every title thread's `rip` at that interval. A thread
/// found inside one of the registered sites ([`add_spin_sites`]) on [`SPIN_SAMPLES`] samples in a
/// row is logged once (`spin: thread <id> in <site> ...`, with its title call chain), and the
/// first time this happens every thread's line is logged as `BAREMETAL_DUMP_THREADS` does.
pub fn start_spin_trace() {
    let Some(every) = spin_interval() else { return };
    let sites = SPIN_SITES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let image = *SPIN_IMAGE.lock().unwrap_or_else(|e| e.into_inner());
    if sites.is_empty() {
        tracing::warn!("BAREMETAL_TRACE_SPIN: no spin sites known for this build; nothing to watch");
        return;
    }
    tracing::warn!("BAREMETAL_TRACE_SPIN: watching {} site(s) every {} ms", sites.len(), every.as_millis());
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let mut tracker = SpinTracker::default();
        let mut raw = vec![0u64; STACK_WORDS];
        let mut spinners = 0usize;
        loop {
            std::thread::sleep(every);
            for (teb, port, id, site) in spin_sample(&sites, &mut tracker) {
                let s = &sites[site];
                spinners += 1;
                let now = super::pool_watch::now();
                let (line, (probe, words)) = snapshot(teb, port, &mut raw)
                    .map_or((String::new(), (Vec::new(), Vec::new())), |snap| (describe(id, &snap), pool_probe(&snap, image)));
                tracing::warn!(
                    "spin: thread {id} in {} (title image+{:#x}..{:#x}) for {} samples of {} ms, \
                     {:.1} s into the run ({spinners} so far): {line}",
                    s.name,
                    s.start - unwind::image_base_of(s.start).unwrap_or(0),
                    s.end - unwind::image_base_of(s.start).unwrap_or(0),
                    SPIN_SAMPLES,
                    every.as_millis(),
                    start.elapsed().as_secs_f64(),
                );
                for line in probe.into_iter().chain(words.iter().flat_map(|&w| word_history(w, now))) {
                    tracing::warn!("spin: thread {id} {line}");
                }
                if spinners == 1 {
                    for line in collect() {
                        tracing::warn!("spin dump: {line}");
                    }
                }
            }
        }
    });
}

/// `BAREMETAL_TRAP_WRITES=<hex page address>,<hex watched address>,...`: the page is kept read-only
/// and each title write to it faults here; a write to a watched address is logged with the
/// writer's title call chain. The page is opened for the faulting write and closed again a moment
/// later by a thread, so most writes are not seen (statistics only: look for rare writers).
pub fn write_trap(c: &Context, r: &super::seh::context::ExceptionRecord) -> bool {
    use std::sync::OnceLock;
    static SPEC: OnceLock<Option<(usize, Vec<usize>)>> = OnceLock::new();
    let spec = SPEC.get_or_init(|| {
        let v = baremetal_core::switches::TRAP_WRITES.var().ok()?;
        let mut it = v.split(',').filter_map(|x| usize::from_str_radix(x.trim_start_matches("0x"), 16).ok());
        let page = it.next()?;
        Some((page & !0xfff, it.collect()))
    });
    let Some((page, watched)) = spec else { return false };
    if r.code != 0xc000_0005 || r.information[0] != 1 || (r.information[1] as usize) & !0xfff != *page {
        return false;
    }
    let at = r.information[1] as usize;
    if watched.contains(&(at & !7)) {
        let base = unwind::image_base_of(c.rip as usize).unwrap_or(0);
        let chain = super::seh::backtrace(*c, None);
        let chain: Vec<usize> = chain.iter().map(|&pc| pc.wrapping_sub(base)).collect();
        tracing::warn!("write to {at:#x} from image+ {:x?}", chain);
    }
    unsafe extern "C" {
        fn mprotect(addr: *mut std::ffi::c_void, len: usize, prot: i32) -> i32;
    }
    // SAFETY: the page is the image's own data.
    unsafe { mprotect(*page as *mut _, 0x1000, 3) };
    true
}

/// Starts the thread that closes the trapped page again.
pub fn start_write_trap() {
    let Some(page) = baremetal_core::switches::TRAP_WRITES.var()
        .ok()
        .and_then(|v| usize::from_str_radix(v.split(',').next()?.trim_start_matches("0x"), 16).ok())
    else {
        return;
    };
    unsafe extern "C" {
        fn mprotect(addr: *mut std::ffi::c_void, len: usize, prot: i32) -> i32;
    }
    std::thread::spawn(move || {
        loop {
            // SAFETY: the image's own data page.
            unsafe { mprotect((page & !0xfff) as *mut _, 0x1000, 1) };
            std::thread::sleep(Duration::from_micros(300));
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn a_handled_access_violation_leaves_the_dump_for_the_fatal_one() {
        let taken = AtomicBool::new(false);
        // First chance: the title's handlers may still take it. Other codes never dump.
        assert!(!claim(&taken, 0xC000_0005, false));
        assert!(!claim(&taken, 0xC000_0005, false));
        assert!(!claim(&taken, 0xC000_001D, true));
        // Nobody took this one.
        assert!(claim(&taken, 0xC000_0005, true));
        // Once: not again for a later fault or breakpoint.
        assert!(!claim(&taken, 0xC000_0005, true));
        assert!(!claim(&taken, 0x8000_0003, false));
        // A breakpoint dumps at the first chance.
        assert!(claim(&AtomicBool::new(false), 0x8000_0003, false));
    }

    /// A stack overflow nobody takes is as fatal as such an access violation (#541).
    #[test]
    fn an_unhandled_stack_overflow_takes_the_dump() {
        let taken = AtomicBool::new(false);
        assert!(!claim(&taken, 0xC000_00FD, false));
        assert!(claim(&taken, 0xC000_00FD, true));
        assert!(!claim(&taken, 0xC000_00FD, true));
    }

    #[test]
    fn a_thread_holding_the_unwind_tables_is_snapshotted_and_let_go() {
        let (teb_tx, teb_rx) = channel();
        let (release_tx, release_rx) = channel::<()>();
        let holder = std::thread::spawn(move || {
            let teb = super::super::teb::current() as usize;
            let held = unwind::hold_tables();
            teb_tx.send(teb).unwrap();
            let _ = release_rx.recv();
            drop(held);
            // Stays live (and in the thread list) until the dump has its line.
            let _ = release_rx.recv();
        });
        let teb = teb_rx.recv().unwrap();
        let (snapped_tx, snapped_rx) = channel();
        let (line_tx, line_rx) = channel();
        std::thread::spawn(move || {
            let (_, port, id) =
                super::super::teb::live_threads().into_iter().find(|t| t.0 == teb).unwrap();
            let mut raw = vec![0u64; STACK_WORDS];
            let s = snapshot(teb, port, &mut raw).unwrap();
            snapped_tx.send((s.ctx.is_some(), s.stack.len())).unwrap();
            line_tx.send(describe(id, &s)).unwrap();
        });
        // The holder still has the lock: the snapshot must not have needed it.
        let (ctx, words) = snapped_rx
            .recv_timeout(Duration::from_secs(20))
            .expect("the snapshot waited for a lock the stopped thread holds");
        assert!(ctx && words > 0);
        // Unwinding and formatting come after, once the holder runs again and lets go.
        assert!(line_rx.recv_timeout(Duration::from_millis(200)).is_err());
        release_tx.send(()).unwrap();
        let line = line_rx.recv_timeout(Duration::from_secs(20)).expect("the thread was not resumed");
        assert!(line.contains("in host code at"), "{line}");
        drop(release_tx);
        holder.join().unwrap();
    }

    #[test]
    fn a_spinner_is_reported_once_per_stay_in_its_site() {
        let mut t = SpinTracker::default();
        for _ in 0..SPIN_SAMPLES - 1 {
            assert!(!t.observe(7, Some(0)));
        }
        assert!(t.observe(7, Some(0)));
        // Still there: not again.
        assert!(!t.observe(7, Some(0)));
        // Left, and came back: counted from the start.
        assert!(!t.observe(7, None));
        for _ in 0..SPIN_SAMPLES - 1 {
            assert!(!t.observe(7, Some(0)));
        }
        assert!(t.observe(7, Some(0)));
        // Another site starts another run; other threads count on their own.
        assert!(!t.observe(7, Some(1)));
        assert!(!t.observe(8, Some(1)));
        // A thread that went away is forgotten.
        t.keep(&[8]);
        assert!(!t.runs.contains_key(&7));
    }

    #[test]
    fn the_probe_pairs_a_handle_with_the_descriptor_whose_generation_word_agrees() {
        // Made-up memory: a descriptor at 0x10000 for slots at 0x20000 (stride 0x40) whose
        // generation words are at 0x30000; slot 3's word holds generation 2 and a link (freed).
        let mut mem = std::collections::HashMap::new();
        mem.insert(0x10000usize, 0x20000usize);
        mem.insert(0x10008, 0x40);
        mem.insert(0x10028, 0x30000);
        mem.insert(0x20000, 0);
        mem.insert(0x30008, ((2u64 << 17 | 0x5) as usize) << 32 | (1 << 17 | 0x1ffff));
        let read = |at: usize| mem.get(&at).copied();
        let freed = (2 << 22) | (4 << 17) | 3; // pool 4, slot 3, generation 2
        let stale = (1 << 22) | (4 << 17) | 3; // generation 1: not what the word holds now
        let hits = lookups(&[0x99, stale, 0x10000, freed], &read);
        assert_eq!(hits.len(), 1, "{hits:x?}");
        let (k, h, d, word) = hits[0];
        assert_eq!(k as usize, freed);
        assert_eq!(h, Handle { slot: 3, pool: 4, generation: 2 });
        assert_eq!((d.at, d.base, d.stride, d.generations), (0x10000, 0x20000, 0x40, 0x30000));
        assert_eq!(word, 2 << 17 | 5);
        // Slot 2's word (the low half of the same qword) is a live generation-1 slot.
        let live = (1 << 22) | (4 << 17) | 2;
        assert_eq!(lookups(&[0x10000, live], &read)[0].3, 1 << 17 | 0x1ffff);
        // No descriptor among the values: nothing.
        assert!(lookups(&[freed], &read).is_empty());
    }

    #[test]
    fn the_image_search_finds_a_descriptor_in_the_image_and_one_it_points_at() {
        // Generation words: slot 3 holds generation 2 (freed, a link).
        let mut gens = [0u32; 16];
        gens[3] = 2 << 17 | 5;
        let slots = vec![0u64; 64];
        // A descriptor on the "heap", and a made-up image holding an embedded one and a pointer.
        let heap_desc: Vec<u64> = vec![slots.as_ptr() as u64, 0x40, 0, 0, 0, gens.as_ptr() as u64];
        let mut image = vec![0u64; 64];
        image[8] = slots.as_ptr() as u64;
        image[9] = 0x40;
        image[13] = gens.as_ptr() as u64;
        image[30] = heap_desc.as_ptr() as u64;
        let range = (image.as_ptr() as usize, image.len() * 8);
        let handle = (2 << 22) | (4 << 17) | 3;
        let found = image_descriptors(&[handle], range);
        assert!(found.contains(&(range.0 + 8 * 8)), "{found:x?}");
        assert!(found.contains(&(heap_desc.as_ptr() as usize)), "{found:x?}");
        assert_eq!(found.len(), 2);
        // A handle of another generation: nothing agrees.
        assert!(image_descriptors(&[(1 << 22) | (4 << 17) | 3], range).is_empty());
    }

    #[test]
    fn the_memory_search_finds_the_descriptor_whose_slot_holds_the_object() {
        // Made-up memory: slots at 0x20000 (stride 0x40), generation words at 0x30000; slot 3's
        // word holds generation 6. The descriptor sits at word 2 of a window read from 0x9000.
        let read32 = |at: usize| (at == 0x30000 + 4 * 3).then_some(6 << 17 | 9);
        let words = [0x55, 0x1, 0x20000, 0x40, 0, 0, 0, 0x30000, 0x77];
        let object = 0x20000 + 3 * 0x40 + 0x10; // inside slot 3
        let h = Handle { slot: 3, pool: 4, generation: 6 };
        let found = descriptors_in(&words, 0x9000, h, &[0x1234, object], &read32);
        assert_eq!(found, [PoolDesc { at: 0x9010, base: 0x20000, stride: 0x40, generations: 0x30000 }]);
        // Not for an object in another slot, nor for another generation.
        assert!(descriptors_in(&words, 0x9000, h, &[0x20000], &read32).is_empty());
        assert!(descriptors_in(&words, 0x9000, Handle { generation: 5, ..h }, &[object], &read32).is_empty());
    }

    /// A range counts every page it touches, from the one holding its start (#167): before, an
    /// unaligned range got a byte too few, and `mincore` wrote past the buffer.
    #[test]
    fn a_range_counts_every_page_it_touches() {
        assert_eq!(page_span(0x4000, 0x2000, 0x1000), (0x4000, 2));
        assert_eq!(page_span(0x4008, 0x2000, 0x1000), (0x4000, 3));
        assert_eq!(page_span(0x4ff8, 16, 0x1000), (0x4000, 2));
        assert_eq!(page_span(0x4008, 16, 0x4000), (0x4000, 1));
    }

    #[test]
    fn the_memory_search_finds_a_descriptor_on_this_heap_and_stops_at_the_end_of_user_space() {
        let mut gens = [0u32; 16];
        gens[3] = 6 << 17 | 9;
        let slots = vec![0u64; 64];
        let object = slots.as_ptr() as usize + 3 * 0x40 + 0x10;
        let desc: Vec<u64> = vec![slots.as_ptr() as u64, 0x40, 0, 0, 0, gens.as_ptr() as u64];
        let found = memory_descriptors(Handle { slot: 3, pool: 4, generation: 6 }, &[object]);
        assert!(found.iter().any(|d| d.at == desc.as_ptr() as usize), "{found:x?}");
    }

    // A loop whose every instruction lies between two labels, in debug and release builds alike
    // (a Rust loop calls `AtomicBool::load` and `spin_loop` out of line when unoptimised, and its
    // `rip` is then often outside the function): spins until the byte at `rdi` is not 0.
    std::arch::global_asm!(
        ".p2align 4",
        ".globl _baremetal_test_spin_loop",
        "_baremetal_test_spin_loop:",
        "2:",
        "pause",
        "cmp byte ptr [rdi], 0",
        "je 2b",
        "ret",
        ".globl _baremetal_test_spin_loop_end",
        "_baremetal_test_spin_loop_end:",
    );
    unsafe extern "C" {
        fn baremetal_test_spin_loop(stop: *const AtomicBool);
        static baremetal_test_spin_loop_end: u8;
    }

    fn spin_until(stop: &AtomicBool) {
        // SAFETY: the loop only reads the flag's byte.
        unsafe { baremetal_test_spin_loop(stop) }
    }

    /// The test loop's code, `start..end`.
    fn spin_loop_range() -> (usize, usize) {
        let start = baremetal_test_spin_loop as *const () as usize;
        // Only the label's address is taken.
        let end = &raw const baremetal_test_spin_loop_end as usize;
        (start, end)
    }

    #[test]
    fn a_thread_spinning_in_a_site_is_found_and_a_waiting_one_is_not() {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let spinner = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                tx.send(super::super::teb::current() as usize).unwrap();
                spin_until(&stop);
            })
        };
        let (wtx, wrx) = channel();
        let (release, held) = channel::<()>();
        let waiter = std::thread::spawn(move || {
            wtx.send(super::super::teb::current() as usize).unwrap();
            let _ = held.recv();
        });
        let (spin_teb, wait_teb) = (rx.recv().unwrap(), wrx.recv().unwrap());
        let (start, end) = spin_loop_range();
        assert!(end > start && end - start < 0x40, "{start:#x}..{end:#x}");
        let sites = [SpinSite { name: "test loop", start, end }];
        let mut t = SpinTracker::default();
        let tid = |teb| super::super::teb::live_threads().into_iter().find(|x| x.0 == teb).unwrap().2;
        let (spin_id, wait_id) = (tid(spin_teb), tid(wait_teb));
        let mut found = Vec::new();
        for _ in 0..SPIN_SAMPLES + 2 {
            found.extend(spin_sample(&sites, &mut t).into_iter().map(|f| f.2));
            std::thread::sleep(Duration::from_millis(5));
        }
        stop.store(true, Ordering::Relaxed);
        release.send(()).unwrap();
        spinner.join().unwrap();
        waiter.join().unwrap();
        assert_eq!(found.iter().filter(|&&id| id == spin_id).count(), 1, "{found:?}");
        assert!(!found.contains(&wait_id));
    }

    #[test]
    fn the_chain_is_unwound_from_the_copied_stack() {
        let fake = unwind::tests::Fake::new();
        unwind::add_image(fake.base(), 0x1000, Some((0x200, 12)));
        // Two frames of the fake function (0x20 of locals, rbx, the return address), as they
        // were at an address that is not mapped here.
        let start = 0x7000_0000_1000usize;
        let mut stack = [0u64; 12];
        stack[4] = start as u64 + 0x40;
        stack[5] = fake.base() as u64 + 0x107;
        let s = Snapshot { in_host: [0; 4], ctx: None, start, stack: &stack };
        let mut ctx = Context::zeroed();
        ctx.rip = fake.base() as u64 + 0x105;
        ctx.gpr[RSP] = start as u64;
        assert_eq!(chain_over(&s, ctx), [fake.base() + 0x105, fake.base() + 0x107]);
        // The snapshot itself keeps the thread's own values.
        assert_eq!(s.word(start + 0x20), Some(start + 0x40));
        assert_eq!(s.word(start + 0x60), None);
        unwind::remove_image(fake.base());
    }
}
