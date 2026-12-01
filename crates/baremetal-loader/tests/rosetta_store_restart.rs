//! Which faulting stores Rosetta restarts (#559).
//!
//! Write-fault page tracking keeps pages read-only and lets the signal handler open a page when a
//! store faults on it; the store then runs again from the start, as it does on the hardware. That
//! only works if every store the title makes restarts. Rosetta is known not to restart some
//! vector stores (docs/macos.md, #1, #50), and another port found the rule to be: only
//! `VMASKMOV*` / `VPMASKMOV*` stores whose fault is not on their first element. This probe
//! measures it, per instruction class, on the Mac it runs on.
//!
//! Each case is one instruction run in a child process (a crash or a hang ends that case only).
//! The instruction touches two 16 KiB regions that meet at a boundary `X`: one writable, the
//! other read-only (stores) or not accessible at all (loads). The handler records the fault,
//! opens the page at the fault address and returns, as a write watch's handler would. The case
//! then compares memory around `X` and the instruction's register results with a run of the same
//! instruction at the same address with nothing protected.
//!
//! `rosetta_restarts_what_it_did_when_measured` checks every case against the rule measured on
//! macOS 26.7.3 ([`Rule`], #559); about a second, as Rosetta aborts at once where it cannot
//! restart. The rule is a floor: a newer Rosetta may restart more stores (each such case is
//! printed, with the macOS version, and passes), but must not restart fewer. `cargo test --target
//! x86_64-apple-darwin -p baremetal-loader --test rosetta_store_restart -- --ignored --nocapture`
//! prints the whole table, with a second way to handle each store's fault (the handler finishes
//! the store and skips the instruction).
#![cfg(all(target_os = "macos", target_arch = "x86_64"))]

use std::arch::asm;
use std::fmt::Write as _;
use std::io::Read as _;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Marks a child on its command line; the next argument is the case it runs (`17`, or
/// `17:complete` for [`Mode::Complete`]). With `--exact`, neither matches a test name, so the
/// child runs only the test it names.
const CHILD: &str = "rosetta-store-restart-child";
/// The protected and the writable region: 16 KiB, the host page, so the protection is exact
/// whatever page size Rosetta reports (4 KiB).
const REGION: usize = 16 << 10;
/// What memory holds before a store.
const FILL: u8 = 0xEE;
/// Faults after which a case counts as a refault loop.
const LIMIT: usize = 64;
/// How long a case may run.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Bytes compared on each side of the boundary.
const WINDOW: usize = 256;

unsafe extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
    fn sigaction(signal: i32, action: *const SigAction, old: *mut SigAction) -> i32;
    fn write(fd: i32, buf: *const u8, len: usize) -> isize;
    fn _exit(code: i32) -> !;
    fn getpagesize() -> i32;
    fn sysctlbyname(
        name: *const u8,
        old: *mut u8,
        oldlen: *mut usize,
        new: *const u8,
        newlen: usize,
    ) -> i32;
}

const PROT_NONE: i32 = 0;
const PROT_READ: i32 = 1;
const PROT_RW: i32 = 3;
const MAP_PRIVATE: i32 = 0x2;
const MAP_ANON: i32 = 0x1000;
const SIGBUS: i32 = 10;
const SIGSEGV: i32 = 11;
const SA_SIGINFO: i32 = 0x40;

#[repr(C)]
struct SigAction {
    handler: usize,
    mask: u32,
    flags: i32,
}

// The macOS x86-64 signal records, as `seh::signal` reads them.
const INFO_ADDR: usize = 24;
const UC_MCONTEXT: usize = 48;
const MC_ERR: usize = 4;
const MC_FAULT_ADDR: usize = 8;
const MC_RIP: usize = 16 + 16 * 8;

/// What an instruction reads and leaves: the source (or gather indices), the mask, the
/// destination register before and after, the mask register after, and `rcx`, `rdi`, `rsi`
/// after a `rep` instruction (the last two relative to where they started).
#[repr(C, align(32))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Io {
    src: [u8; 128],
    mask: [u8; 32],
    out: [u8; 32],
    out2: [u8; 32],
    gp: [u64; 4],
}

/// Runs the case's instruction on `at` and `io`; returns the instruction's address and the
/// address after it.
type Run = unsafe fn(usize, *mut Io) -> (usize, usize);

/// A vector instruction on `ymm0` (source or indices), `ymm1` (mask) and `ymm2` (destination),
/// with `{at}` its memory operand.
macro_rules! vector {
    ($name:ident, $insn:literal) => {
        #[target_feature(enable = "avx2")]
        unsafe fn $name(at: usize, io: *mut Io) -> (usize, usize) {
            let (rip, end): (usize, usize);
            // SAFETY: `io` is the caller's; `at` is memory the case set up for this instruction.
            unsafe {
                asm!(
                    "vmovdqu ymm0, [{io}]",
                    "vmovdqu ymm1, [{io} + 128]",
                    "vmovdqu ymm2, [{io} + 160]",
                    "lea {rip}, [rip + 2f]",
                    "lea {end}, [rip + 3f]",
                    "2:",
                    $insn,
                    "3:",
                    "vmovdqu [{io} + 160], ymm2",
                    "vmovdqu [{io} + 192], ymm1",
                    "vzeroupper",
                    io = in(reg) io,
                    at = in(reg) at,
                    rip = out(reg) rip,
                    end = out(reg) end,
                    out("ymm0") _,
                    out("ymm1") _,
                    out("ymm2") _,
                    options(nostack),
                )
            };
            (rip, end)
        }
    };
}

/// A string instruction: `rdi` = `at`, `rsi` = the source, `rcx` = `$count`, `rax` = the
/// source's first 8 bytes.
macro_rules! string {
    ($name:ident, $insn:literal, $count:expr) => {
        unsafe fn $name(at: usize, io: *mut Io) -> (usize, usize) {
            let (rip, end): (usize, usize);
            let (rcx, rdi, rsi): (u64, usize, usize);
            // SAFETY: as for `vector!`; the direction flag is clear (the ABI's).
            unsafe {
                asm!(
                    "mov rax, [rsi]",
                    "lea {rip}, [rip + 2f]",
                    "lea {end}, [rip + 3f]",
                    "2:",
                    $insn,
                    "3:",
                    rip = out(reg) rip,
                    end = out(reg) end,
                    inout("rdi") at => rdi,
                    inout("rsi") io as usize => rsi,
                    inout("rcx") $count as u64 => rcx,
                    out("rax") _,
                    options(nostack),
                )
            };
            // SAFETY: the caller's.
            unsafe { (*io).gp = [rcx, (rdi - at) as u64, (rsi - io as usize) as u64, 0] };
            (rip, end)
        }
    };
}

vector!(vmaskmovps_st_x, "vmaskmovps [{at}], xmm1, xmm0");
vector!(vmaskmovps_st_y, "vmaskmovps [{at}], ymm1, ymm0");
vector!(vmaskmovpd_st_x, "vmaskmovpd [{at}], xmm1, xmm0");
vector!(vmaskmovpd_st_y, "vmaskmovpd [{at}], ymm1, ymm0");
vector!(vpmaskmovd_st_x, "vpmaskmovd [{at}], xmm1, xmm0");
vector!(vpmaskmovd_st_y, "vpmaskmovd [{at}], ymm1, ymm0");
vector!(vpmaskmovq_st_x, "vpmaskmovq [{at}], xmm1, xmm0");
vector!(vpmaskmovq_st_y, "vpmaskmovq [{at}], ymm1, ymm0");
vector!(vmovdqu_st_y, "vmovdqu [{at}], ymm0");
vector!(vmovups_st_y, "vmovups [{at}], ymm0");
vector!(vmovupd_st_y, "vmovupd [{at}], ymm0");
vector!(vmovdqu_st_x, "vmovdqu [{at}], xmm0");
vector!(movups_st, "movups [{at}], xmm0");
vector!(vcvtps2ph_st, "vcvtps2ph xmmword ptr [{at}], ymm0, 0");
vector!(vcvtps2ph_st_x, "vcvtps2ph qword ptr [{at}], xmm0, 0");
vector!(vextractf128_st, "vextractf128 xmmword ptr [{at}], ymm0, 1");
vector!(vextracti128_st, "vextracti128 xmmword ptr [{at}], ymm0, 1");
vector!(vmaskmovps_ld_x, "vmaskmovps xmm2, xmm1, [{at}]");
vector!(vmaskmovps_ld_y, "vmaskmovps ymm2, ymm1, [{at}]");
vector!(vpmaskmovd_ld_y, "vpmaskmovd ymm2, ymm1, [{at}]");
vector!(vpmaskmovq_ld_y, "vpmaskmovq ymm2, ymm1, [{at}]");
vector!(vmovdqu_ld_y, "vmovdqu ymm2, [{at}]");
vector!(vpgatherdd_x, "vpgatherdd xmm2, [{at} + xmm0*4], xmm1");
vector!(vpgatherdd_y, "vpgatherdd ymm2, [{at} + ymm0*4], ymm1");
vector!(vgatherdps_y, "vgatherdps ymm2, [{at} + ymm0*4], ymm1");
vector!(vpgatherqq_y, "vpgatherqq ymm2, [{at} + ymm0*8], ymm1");
string!(rep_stosb, "rep stosb", 64);
string!(rep_stosd, "rep stosd", 16);
string!(rep_stosq, "rep stosq", 8);
string!(rep_movsb, "rep movsb", 64);
string!(rep_movsd, "rep movsd", 16);
string!(rep_movsq, "rep movsq", 8);

/// `maskmovdqu` and its VEX form, which store to `[rdi]`.
macro_rules! maskmovdqu {
    ($name:ident, $insn:literal) => {
        unsafe fn $name(at: usize, io: *mut Io) -> (usize, usize) {
            let (rip, end): (usize, usize);
            // SAFETY: as for `vector!`.
            unsafe {
                asm!(
                    "movdqu xmm0, [{io}]",
                    "movdqu xmm1, [{io} + 128]",
                    "lea {rip}, [rip + 2f]",
                    "lea {end}, [rip + 3f]",
                    "2:",
                    $insn,
                    "3:",
                    io = in(reg) io,
                    rip = out(reg) rip,
                    end = out(reg) end,
                    in("rdi") at,
                    out("xmm0") _,
                    out("xmm1") _,
                    options(nostack),
                )
            };
            (rip, end)
        }
    };
}
maskmovdqu!(maskmovdqu, "maskmovdqu xmm0, xmm1");
maskmovdqu!(vmaskmovdqu, "vmaskmovdqu xmm0, xmm1");

/// A plain 8-byte store.
unsafe fn mov_st(at: usize, io: *mut Io) -> (usize, usize) {
    let (rip, end): (usize, usize);
    // SAFETY: as for `vector!`.
    unsafe {
        asm!(
            "mov {t}, [{io}]",
            "lea {rip}, [rip + 2f]",
            "lea {end}, [rip + 3f]",
            "2:",
            "mov [{at}], {t}",
            "3:",
            io = in(reg) io,
            at = in(reg) at,
            t = out(reg) _,
            rip = out(reg) rip,
            end = out(reg) end,
            options(nostack),
        )
    };
    (rip, end)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A masked store (`vmaskmov*`, `vpmaskmov*`, `maskmovdqu`).
    MaskedStore,
    /// Any other store.
    Store,
    /// A masked load.
    MaskedLoad,
    /// A gather.
    Gather,
    /// A plain load.
    Load,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Src {
    Pattern,
    Index32,
    Index64,
}

/// What Rosetta did with a fault of the instruction, as measured on macOS 26.7.3 (M4 Max). A
/// newer Rosetta may restart where this says it aborts (#559).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rule {
    /// Restarts wherever the fault falls.
    Always,
    /// Restarts only when element 0 (by address, masked off or not) is on the faulting page;
    /// otherwise Rosetta aborts the process.
    FirstElement,
    /// A 32-byte store: restarts unless its first 16 bytes are writable and the fault falls in
    /// the second 16.
    FirstHalf,
    /// Never restarts: Rosetta aborts the process whatever the fault's position.
    Never,
}

struct Insn {
    name: &'static str,
    run: Run,
    kind: Kind,
    /// Element size and count: where the boundary falls, and what the mask picks.
    elem: usize,
    lanes: usize,
    src: Src,
    rule: Rule,
}

const fn insn(
    name: &'static str,
    run: Run,
    kind: Kind,
    (elem, lanes): (usize, usize),
    rule: Rule,
) -> Insn {
    Insn {
        name,
        run,
        kind,
        elem,
        lanes,
        src: Src::Pattern,
        rule,
    }
}

const fn gather(name: &'static str, run: Run, (elem, lanes): (usize, usize), src: Src) -> Insn {
    Insn {
        name,
        run,
        kind: Kind::Gather,
        elem,
        lanes,
        src,
        rule: Rule::FirstElement,
    }
}

use Kind::*;
use Rule::*;
const INSNS: &[Insn] = &[
    insn(
        "vmaskmovps m128",
        vmaskmovps_st_x,
        MaskedStore,
        (4, 4),
        FirstElement,
    ),
    insn(
        "vmaskmovps m256",
        vmaskmovps_st_y,
        MaskedStore,
        (4, 8),
        FirstElement,
    ),
    insn(
        "vmaskmovpd m128",
        vmaskmovpd_st_x,
        MaskedStore,
        (8, 2),
        FirstElement,
    ),
    insn(
        "vmaskmovpd m256",
        vmaskmovpd_st_y,
        MaskedStore,
        (8, 4),
        FirstElement,
    ),
    insn(
        "vpmaskmovd m128",
        vpmaskmovd_st_x,
        MaskedStore,
        (4, 4),
        FirstElement,
    ),
    insn(
        "vpmaskmovd m256",
        vpmaskmovd_st_y,
        MaskedStore,
        (4, 8),
        FirstElement,
    ),
    insn(
        "vpmaskmovq m128",
        vpmaskmovq_st_x,
        MaskedStore,
        (8, 2),
        FirstElement,
    ),
    insn(
        "vpmaskmovq m256",
        vpmaskmovq_st_y,
        MaskedStore,
        (8, 4),
        FirstElement,
    ),
    insn("maskmovdqu", maskmovdqu, MaskedStore, (1, 16), Always),
    insn("vmaskmovdqu", vmaskmovdqu, MaskedStore, (1, 16), Always),
    insn("vmovdqu m256", vmovdqu_st_y, Store, (4, 8), FirstHalf),
    insn(
        "vmovdqu m256 (by byte)",
        vmovdqu_st_y,
        Store,
        (1, 32),
        FirstHalf,
    ),
    insn("vmovups m256", vmovups_st_y, Store, (4, 8), FirstHalf),
    insn("vmovupd m256", vmovupd_st_y, Store, (8, 4), FirstHalf),
    insn("vmovdqu m128", vmovdqu_st_x, Store, (4, 4), Always),
    insn("movups m128", movups_st, Store, (4, 4), Always),
    insn("mov m64", mov_st, Store, (1, 8), Always),
    insn("vcvtps2ph m128", vcvtps2ph_st, Store, (2, 8), Never),
    insn("vcvtps2ph m64", vcvtps2ph_st_x, Store, (2, 4), Never),
    insn("vextractf128 m128", vextractf128_st, Store, (4, 4), Always),
    insn("vextracti128 m128", vextracti128_st, Store, (4, 4), Always),
    insn("rep stosb", rep_stosb, Store, (1, 64), Always),
    insn("rep stosd", rep_stosd, Store, (4, 16), Always),
    insn("rep stosq", rep_stosq, Store, (8, 8), Always),
    insn("rep movsb", rep_movsb, Store, (1, 64), Always),
    insn("rep movsd", rep_movsd, Store, (4, 16), Always),
    insn("rep movsq", rep_movsq, Store, (8, 8), Always),
    insn(
        "vmaskmovps load m128",
        vmaskmovps_ld_x,
        MaskedLoad,
        (4, 4),
        FirstElement,
    ),
    insn(
        "vmaskmovps load m256",
        vmaskmovps_ld_y,
        MaskedLoad,
        (4, 8),
        FirstElement,
    ),
    insn(
        "vpmaskmovd load m256",
        vpmaskmovd_ld_y,
        MaskedLoad,
        (4, 8),
        FirstElement,
    ),
    insn(
        "vpmaskmovq load m256",
        vpmaskmovq_ld_y,
        MaskedLoad,
        (8, 4),
        FirstElement,
    ),
    insn("vmovdqu load m256", vmovdqu_ld_y, Load, (4, 8), Always),
    gather("vpgatherdd xmm", vpgatherdd_x, (4, 4), Src::Index32),
    gather("vpgatherdd ymm", vpgatherdd_y, (4, 8), Src::Index32),
    gather("vgatherdps ymm", vgatherdps_y, (4, 8), Src::Index32),
    gather("vpgatherqq ymm", vpgatherqq_y, (8, 4), Src::Index64),
];

/// How a case ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    /// It faulted, the handler opened the page, and the instruction ran again correctly.
    Restarted,
    /// It did not fault and did what the reference did.
    NoFault,
    /// Rosetta aborted the process ("unexpectedly need to EmulateForward") before the handler ran.
    Abort,
    /// Anything else: wrong data, a hang, another crash.
    Other,
}

/// What a case should do: under Rosetta by the rule measured, else as the hardware does.
/// `None` where either is allowed.
fn expect(i: &Insn, s: &Shape, rosetta: bool) -> Option<Class> {
    if !s.faults(i.lanes) {
        // `maskmovdqu` may fault on masked-off bytes (implementation specific); Rosetta does.
        return match i.name.ends_with("maskmovdqu") {
            true if rosetta => Some(Class::Restarted),
            true => None,
            false => Some(Class::NoFault),
        };
    }
    if !rosetta {
        return Some(Class::Restarted);
    }
    let first_protected = s.protected(0);
    let restarts = match i.rule {
        Always => true,
        FirstElement => first_protected,
        FirstHalf => first_protected || s.k * i.elem < 16,
        Never => false,
    };
    Some(if restarts {
        Class::Restarted
    } else {
        Class::Abort
    })
}

/// Where the boundary falls and which elements are active. With `low` the region below the
/// boundary is the protected one (elements `< k` on it), else the one above (elements `>= k`).
#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    low: bool,
    k: usize,
    active: u64,
}

impl Shape {
    fn protected(&self, lane: usize) -> bool {
        if self.low {
            lane < self.k
        } else {
            lane >= self.k
        }
    }

    /// Whether the hardware faults: an active element on the protected region.
    fn faults(&self, lanes: usize) -> bool {
        (0..lanes).any(|i| self.active >> i & 1 != 0 && self.protected(i))
    }

    fn describe(&self, lanes: usize) -> String {
        let all = mask(0..lanes);
        let on = if !self.low && self.k == 0 {
            "all on P".to_string()
        } else if self.low {
            format!("P|W, el 0-{} on P", self.k - 1)
        } else {
            format!("W|P, el {}+ on P", self.k)
        };
        let active = if self.active == all {
            "all active".to_string()
        } else if self.active == 0 {
            "none active".to_string()
        } else {
            let on: Vec<usize> = (0..lanes).filter(|i| self.active >> i & 1 != 0).collect();
            format!("active {}", ranges(&on))
        };
        format!("{on}, {active}")
    }
}

/// `0,1,2,5` as `0-2,5`.
fn ranges(n: &[usize]) -> String {
    let mut out = Vec::new();
    let mut i = 0;
    while i < n.len() {
        let mut j = i;
        while j + 1 < n.len() && n[j + 1] == n[j] + 1 {
            j += 1;
        }
        out.push(if j > i + 1 {
            format!("{}-{}", n[i], n[j])
        } else if j == i + 1 {
            format!("{},{}", n[i], n[j])
        } else {
            n[i].to_string()
        });
        i = j + 1;
    }
    out.join(",")
}

fn mask(lanes: std::ops::Range<usize>) -> u64 {
    lanes.fold(0, |m, i| m | 1 << i)
}

/// The shapes tried for an instruction.
fn shapes(i: &Insn) -> Vec<Shape> {
    let n = i.lanes;
    let all = mask(0..n);
    let mid = n / 2;
    let mut out = vec![
        Shape {
            low: false,
            k: 0,
            active: all,
        },
        Shape {
            low: true,
            k: mid,
            active: all,
        },
        Shape {
            low: false,
            k: 1,
            active: all,
        },
        Shape {
            low: false,
            k: mid,
            active: all,
        },
        Shape {
            low: false,
            k: n - 1,
            active: all,
        },
    ];
    if i.kind == Store && n >= 4 {
        // Either side of the middle: where a wide store split in two halves would differ.
        out.extend([
            Shape {
                low: false,
                k: mid - 1,
                active: all,
            },
            Shape {
                low: false,
                k: mid + 1,
                active: all,
            },
        ]);
    }
    if matches!(i.kind, MaskedStore | MaskedLoad | Gather) {
        out.extend([
            // The first and last element active, the boundary between them.
            Shape {
                low: false,
                k: mid,
                active: 1 | 1 << (n - 1),
            },
            // The first active element on the protected region, the ones before masked off.
            Shape {
                low: false,
                k: mid,
                active: mask(mid..n),
            },
            // Only elements on the writable region active.
            Shape {
                low: false,
                k: mid,
                active: mask(0..mid),
            },
            Shape {
                low: false,
                k: mid,
                active: 0,
            },
            // Element 0 masked off, the first active one writable, a later one protected.
            Shape {
                low: false,
                k: mid,
                active: mask(1..n),
            },
        ]);
    }
    let mut unique = Vec::new();
    for s in out {
        if !unique.contains(&s) {
            unique.push(s);
        }
    }
    unique
}

fn cases() -> Vec<(&'static Insn, Shape)> {
    INSNS
        .iter()
        .flat_map(|i| shapes(i).into_iter().map(move |s| (i, s)))
        .collect()
}

// What the handler saw (one case per process).
static PROT_LO: AtomicUsize = AtomicUsize::new(0);
static PROT_HI: AtomicUsize = AtomicUsize::new(0);
static PAGE: AtomicUsize = AtomicUsize::new(0);
static FAULTS: AtomicUsize = AtomicUsize::new(0);
static OUTSIDE: AtomicUsize = AtomicUsize::new(0);
static FIRST_ADDR: AtomicUsize = AtomicUsize::new(0);
static FIRST_RIP: AtomicUsize = AtomicUsize::new(0);
static FIRST_ERR: AtomicUsize = AtomicUsize::new(0);
// The other way to handle the fault (`Mode::Complete`): where the window starts, what it should
// hold, and the address after the instruction.
static WINDOW_AT: AtomicUsize = AtomicUsize::new(0);
static WANT: AtomicUsize = AtomicUsize::new(0);
static END: AtomicUsize = AtomicUsize::new(0);

/// What the handler does with a fault.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Opens the page and returns: the instruction runs again (a write watch).
    Restart,
    /// Opens the protected region, writes what the store should have written, and resumes
    /// after the instruction (a handler that finishes the store itself).
    Complete,
}

/// Writes `label` and `v` in hex to stdout. Signal safe.
fn put_hex(label: &[u8], v: usize) {
    let mut buf = [0u8; 64];
    buf[..label.len()].copy_from_slice(label);
    let mut n = label.len();
    for shift in (0..16).rev() {
        buf[n] = b"0123456789abcdef"[v >> (shift * 4) & 0xF];
        n += 1;
    }
    // SAFETY: a buffer of ours.
    unsafe { write(1, buf.as_ptr(), n) };
}

/// Records the fault (also on stdout, which outlives an abort), then handles it per [`Mode`].
unsafe extern "C" fn on_fault(_signal: i32, info: *mut u8, uc: *mut u8) {
    // SAFETY: the kernel's `siginfo_t` and machine context for this signal.
    let (mc, si_addr, err, fault, rip) = unsafe {
        let mc = uc.add(UC_MCONTEXT).cast::<*mut u8>().read();
        (
            mc,
            info.add(INFO_ADDR).cast::<usize>().read(),
            mc.add(MC_ERR).cast::<u32>().read(),
            mc.add(MC_FAULT_ADDR).cast::<u64>().read(),
            mc.add(MC_RIP).cast::<usize>().read(),
        )
    };
    let addr = if fault != 0 { fault as usize } else { si_addr };
    put_hex(b"FAULT addr=", addr);
    put_hex(b" rip=", rip);
    // SAFETY: a buffer of ours.
    unsafe { write(1, b"\n".as_ptr(), 1) };
    let n = FAULTS.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 {
        FIRST_ADDR.store(addr, Ordering::Relaxed);
        FIRST_RIP.store(rip, Ordering::Relaxed);
        FIRST_ERR.store(err as usize, Ordering::Relaxed);
    }
    let (lo, hi) = (
        PROT_LO.load(Ordering::Relaxed),
        PROT_HI.load(Ordering::Relaxed),
    );
    if n >= LIMIT {
        put_hex(b"RESULT loop addr=", addr);
        put_hex(b" rip=", rip);
        // SAFETY: ends this child.
        unsafe {
            write(1, b"\n".as_ptr(), 1);
            _exit(3);
        }
    }
    let want = WANT.load(Ordering::Relaxed);
    if want != 0 {
        // SAFETY: the case's own regions; `want` is a leaked window of `2 * WINDOW` bytes, and
        // the saved rip is the thread state's.
        unsafe {
            mprotect(lo as *mut u8, hi - lo, PROT_RW);
            let at = WINDOW_AT.load(Ordering::Relaxed) as *mut u8;
            std::ptr::copy_nonoverlapping(want as *const u8, at, 2 * WINDOW);
            mc.add(MC_RIP)
                .cast::<usize>()
                .write(END.load(Ordering::Relaxed));
        }
        return;
    }
    let page = PAGE.load(Ordering::Relaxed);
    // SAFETY: the case's own regions.
    unsafe {
        if (lo..hi).contains(&addr) {
            mprotect((addr & !(page - 1)) as *mut u8, page, PROT_RW);
        } else {
            OUTSIDE.fetch_add(1, Ordering::Relaxed);
            mprotect(lo as *mut u8, hi - lo, PROT_RW);
        }
    }
}

fn install() {
    for signal in [SIGSEGV, SIGBUS] {
        let action = SigAction {
            handler: on_fault as *const () as usize,
            mask: 0,
            flags: SA_SIGINFO,
        };
        // SAFETY: a valid action.
        let installed = unsafe { sigaction(signal, &action, std::ptr::null_mut()) };
        assert_eq!(installed, 0);
    }
}

fn io_for(i: &Insn, s: &Shape) -> Io {
    let mut io = Io {
        src: std::array::from_fn(|j| 0x40 + j as u8),
        mask: [0; 32],
        out: [0xCC; 32],
        out2: [0; 32],
        gp: [0; 4],
    };
    match i.src {
        Src::Pattern => {}
        Src::Index32 => {
            for l in 0..8 {
                io.src[l * 4..l * 4 + 4].copy_from_slice(&(l as u32).to_le_bytes());
            }
        }
        Src::Index64 => {
            for l in 0..4 {
                io.src[l * 8..l * 8 + 8].copy_from_slice(&(l as u64).to_le_bytes());
            }
        }
    }
    for l in 0..i.lanes {
        if s.active >> l & 1 != 0 {
            let at = l * i.elem;
            if at < 32 {
                io.mask[at..at + i.elem].fill(0xFF);
            }
        }
    }
    io
}

/// Runs case `index` and prints its `RESULT` line.
fn child(index: usize, mode: Mode) {
    let cases = cases();
    // Run whatever CPUID says: Rosetta runs AVX2 code without advertising it (the header says
    // what it advertises), as the title's code does.
    let (i, s) = cases[index];
    // SAFETY: a fresh private mapping.
    let p = unsafe {
        mmap(
            std::ptr::null_mut(),
            4 * REGION,
            PROT_RW,
            MAP_PRIVATE | MAP_ANON,
            -1,
            0,
        )
    };
    assert!(!p.is_null() && p as isize != -1);
    let base = (p as usize + REGION - 1) & !(REGION - 1);
    let x = base + REGION;
    let at = x - s.k * i.elem;
    let (lo, hi) = if s.low { (base, x) } else { (x, x + REGION) };
    let load = matches!(i.kind, MaskedLoad | Gather | Load);
    // Memory is touched through raw pointers only: the instruction writes it behind Rust's back.
    let fill = || {
        for j in 0..2 * REGION {
            let b = if load { (j * 7 + 0x13) as u8 } else { FILL };
            // SAFETY: inside the mapping, writable here.
            unsafe { ((base + j) as *mut u8).write_volatile(b) };
        }
    };
    let window = || -> Vec<u8> {
        (x - WINDOW..x + WINDOW)
            // SAFETY: inside the mapping, readable here.
            .map(|a| unsafe { (a as *const u8).read_volatile() })
            .collect()
    };

    // The reference: nothing protected.
    fill();
    let mut want = io_for(i, &s);
    // SAFETY: `at` lies inside the mapping with room for the instruction.
    let (_, end) = unsafe { (i.run)(at, &mut want) };
    let want_mem = window();

    fill();
    // SAFETY: plain libc call.
    PAGE.store(unsafe { getpagesize() } as usize, Ordering::Relaxed);
    PROT_LO.store(lo, Ordering::Relaxed);
    PROT_HI.store(hi, Ordering::Relaxed);
    if mode == Mode::Complete {
        WINDOW_AT.store(x - WINDOW, Ordering::Relaxed);
        END.store(end, Ordering::Relaxed);
        WANT.store(want_mem.clone().leak().as_ptr() as usize, Ordering::Relaxed);
    }
    install();
    println!("BOUNDARY x={x:x}");
    let prot = if load { PROT_NONE } else { PROT_READ };
    // SAFETY: a region of the mapping above.
    assert_eq!(unsafe { mprotect(lo as *mut u8, hi - lo, prot) }, 0);
    let mut got = io_for(i, &s);
    // SAFETY: as above; a fault opens the page.
    let (rip, _) = unsafe { (i.run)(at, &mut got) };
    // SAFETY: as above.
    assert_eq!(unsafe { mprotect(lo as *mut u8, hi - lo, PROT_RW) }, 0);
    let got_mem = window();

    let faults = FAULTS.load(Ordering::Relaxed);
    let mut line = format!("RESULT faults={faults}");
    if faults > 0 {
        let addr = FIRST_ADDR.load(Ordering::Relaxed);
        let _ = write!(line, " addr={:+}", addr as isize - x as isize);
        let _ = write!(line, " rip_ok={}", FIRST_RIP.load(Ordering::Relaxed) == rip);
        let _ = write!(
            line,
            " write={}",
            FIRST_ERR.load(Ordering::Relaxed) & 2 != 0
        );
        let _ = write!(line, " outside={}", OUTSIDE.load(Ordering::Relaxed));
    }
    let diff: Vec<isize> = (0..2 * WINDOW)
        .filter(|&j| want_mem[j] != got_mem[j])
        .map(|j| j as isize - WINDOW as isize)
        .collect();
    if diff.is_empty() {
        line.push_str(" mem=ok");
    } else {
        let _ = write!(line, " mem={}..{}", diff[0], diff[diff.len() - 1] + 1);
    }
    let regs = want == got;
    let _ = write!(line, " regs={}", if regs { "ok" } else { "diff" });
    if !regs {
        let _ = write!(line, " gp={:?}/{:?}", &got.gp[..3], &want.gp[..3]);
    }
    println!("{line}");
}

/// What one case did.
struct Outcome {
    faults: Option<usize>,
    addr: Option<String>,
    result: String,
    class: Class,
}

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split(' ')
        .find_map(|f| f.strip_prefix(key).and_then(|f| f.strip_prefix('=')))
}

fn run_case(test: &str, index: usize, mode: Mode) -> Outcome {
    let which = match mode {
        Mode::Restart => index.to_string(),
        Mode::Complete => format!("{index}:complete"),
    };
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            test,
            CHILD,
            &which,
            "--nocapture",
            "--include-ignored",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if start.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let (mut out, mut err) = (String::new(), String::new());
    let _ = child.stdout.take().unwrap().read_to_string(&mut out);
    let _ = child.stderr.take().unwrap().read_to_string(&mut err);
    let rosetta = err
        .lines()
        .find(|l| l.contains("rosetta error"))
        .map(|l| format!(" ({})", l.split(" x86_rip=").next().unwrap_or(l).trim()));
    // libtest prints the test's name without a newline before the test's own output.
    let after =
        |key: &'static str| move |l: &str| l.find(key).map(|at| l[at + key.len()..].to_string());
    let line = out.lines().find_map(after("RESULT "));
    let line = line.as_deref();
    // The handler's own lines, which a process that died afterwards still printed.
    let seen: Vec<String> = out.lines().filter_map(after("FAULT ")).collect();
    let hex = |s: &str| usize::from_str_radix(s, 16).ok();
    let x = out
        .lines()
        .find_map(after("BOUNDARY "))
        .and_then(|b| hex(field(&b, "x")?));
    let first = seen.first().and_then(|f| {
        let a = hex(field(f, "addr")?)?;
        Some(format!("X{:+}", a.wrapping_sub(x?) as isize))
    });
    let Some(status) = status else {
        return Outcome {
            faults: Some(seen.len()),
            addr: first,
            result: format!("hang{}", rosetta.unwrap_or_default()),
            class: Class::Other,
        };
    };
    let Some(line) = line else {
        let how = match status.signal() {
            Some(4) => "crash (SIGILL)".to_string(),
            Some(6) => "abort (SIGABRT)".to_string(),
            Some(10) => "crash (SIGBUS)".to_string(),
            Some(11) => "crash (SIGSEGV)".to_string(),
            Some(sig) => format!("crash (signal {sig})"),
            None => format!("exit {:?}", status.code()),
        };
        let abort = status.signal() == Some(6) && rosetta.is_some() && seen.is_empty();
        return Outcome {
            faults: Some(seen.len()),
            addr: first,
            result: format!("{how}{}", rosetta.unwrap_or_default()),
            class: if abort { Class::Abort } else { Class::Other },
        };
    };
    if line.starts_with("loop") {
        return Outcome {
            faults: Some(LIMIT),
            addr: None,
            result: format!("refault loop ({line})"),
            class: Class::Other,
        };
    }
    let faults: usize = field(line, "faults").unwrap().parse().unwrap();
    let done = match mode {
        Mode::Restart => "restarted",
        Mode::Complete => "completed",
    };
    let mut result = match (field(line, "mem"), field(line, "regs")) {
        (Some("ok"), Some("ok")) => match faults {
            0 => "ok, no fault".to_string(),
            1 => done.to_string(),
            n => format!("{done} after {n} faults"),
        },
        (Some("ok"), _) => format!(
            "wrong registers ({})",
            field(line, "gp").unwrap_or("vector")
        ),
        (Some(m), Some("ok")) => format!("wrong data (bytes {m})"),
        (Some(m), _) => format!("wrong data (bytes {m}) and registers"),
        _ => line.to_string(),
    };
    let mut class = match (field(line, "mem"), field(line, "regs"), faults) {
        (Some("ok"), Some("ok"), 0) => Class::NoFault,
        (Some("ok"), Some("ok"), _) => Class::Restarted,
        _ => Class::Other,
    };
    if field(line, "rip_ok") == Some("false") {
        result.push_str(", fault rip wrong");
        class = Class::Other;
    }
    if field(line, "outside").is_some_and(|n| n != "0") {
        result.push_str(", fault outside P");
        class = Class::Other;
    }
    if !status.success() {
        let _ = write!(result, ", then {status}");
        class = Class::Other;
    }
    Outcome {
        faults: Some(faults),
        addr: field(line, "addr").map(|a| format!("X{a}")),
        result,
        class,
    }
}

/// Runs `which` cases, eight at a time.
fn run_cases(test: &str, which: &[(usize, Mode)]) -> Vec<Outcome> {
    let next = AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<Outcome>>> =
        which.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                loop {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(index, mode)) = which.get(n) else {
                        break;
                    };
                    *results[n].lock().unwrap() = Some(run_case(test, index, mode));
                }
            });
        }
    });
    results
        .into_iter()
        .map(|r| r.into_inner().unwrap().unwrap())
        .collect()
}

fn sysctl(name: &str) -> Option<Vec<u8>> {
    let name = format!("{name}\0");
    let mut buf = vec![0u8; 256];
    let mut len = buf.len();
    // SAFETY: a buffer of `len` bytes and a NUL-terminated name.
    let ok = unsafe {
        sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr(),
            &mut len,
            std::ptr::null(),
            0,
        )
    } == 0;
    ok.then(|| {
        buf.truncate(len);
        buf
    })
}

fn translated() -> bool {
    sysctl("sysctl.proc_translated").is_some_and(|v| v.first() == Some(&1))
}

/// The macOS version, e.g. `26.7.3`.
fn os_version() -> String {
    Command::new("sw_vers")
        .args(["-productVersion"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            let v = sysctl("kern.osproductversion")?;
            Some(
                String::from_utf8_lossy(&v)
                    .trim_end_matches('\0')
                    .to_string(),
            )
        })
        .unwrap_or_default()
}

fn header() -> String {
    let os = os_version();
    let build = Command::new("sw_vers")
        .args(["-buildVersion"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let cpu = sysctl("machdep.cpu.brand_string")
        .map(|v| {
            String::from_utf8_lossy(&v)
                .trim_end_matches('\0')
                .to_string()
        })
        .unwrap_or_default();
    format!(
        "macOS {os} ({build}), translated (Rosetta): {}, cpu as reported: {cpu}, avx: {}, avx2: {}",
        translated(),
        is_x86_feature_detected!("avx"),
        is_x86_feature_detected!("avx2"),
    )
}

/// Prints every case as a Markdown table.
#[test]
#[ignore = "prints a table; the other test checks the same cases"]
fn which_faulting_stores_rosetta_restarts() {
    if as_child() {
        return;
    }
    println!("{}", header());
    let cases = cases();
    // Every case restarted; the stores also completed by the handler (not `rep`, whose
    // registers the handler would have to finish too).
    let complete = |i: &Insn| matches!(i.kind, MaskedStore | Store) && !i.name.starts_with("rep");
    let mut runs: Vec<(usize, Mode)> = (0..cases.len()).map(|c| (c, Mode::Restart)).collect();
    runs.extend(
        (0..cases.len())
            .filter(|&c| complete(cases[c].0))
            .map(|c| (c, Mode::Complete)),
    );
    let outcomes = run_cases("which_faulting_stores_rosetta_restarts", &runs);
    let completed = |c: usize| {
        runs.iter()
            .zip(&outcomes)
            .find(|((r, m), _)| *r == c && *m == Mode::Complete)
            .map_or("-", |(_, o)| o.result.as_str())
    };
    println!(
        "| Instruction | Case | Faults on hardware | Faults | First fault | Handler opens the page \
         and returns | Handler writes the result and skips the instruction |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- |");
    for (c, ((i, s), o)) in cases.iter().zip(&outcomes).enumerate() {
        println!(
            "| `{}` | {} | {} | {} | {} | {} | {} |",
            i.name,
            s.describe(i.lanes),
            if s.faults(i.lanes) { "yes" } else { "no" },
            o.faults.map_or("-".into(), |n| n.to_string()),
            o.addr.as_deref().unwrap_or("-"),
            o.result,
            completed(c),
        );
    }
}

/// Every case, checked against the rule measured on macOS 26.7.3 (M4 Max), or against the
/// hardware's when not under Rosetta. Under Rosetta the rule is a floor: a case measured as an
/// abort that now restarts correctly is printed and passes, as #559 needs to know which stores
/// still abort; a case measured as a restart that now aborts, and any other difference, fails.
#[test]
fn rosetta_restarts_what_it_did_when_measured() {
    if as_child() {
        return;
    }
    let rosetta = translated();
    if !rosetta && !is_x86_feature_detected!("avx2") {
        // An x86-64 Mac without AVX2: most cases would end in SIGILL, which says nothing of #559.
        println!("skipped: not under Rosetta and the CPU has no AVX2");
        return;
    }
    let cases = cases();
    let runs: Vec<(usize, Mode)> = (0..cases.len()).map(|c| (c, Mode::Restart)).collect();
    let outcomes = run_cases("rosetta_restarts_what_it_did_when_measured", &runs);
    let os = os_version();
    let mut wrong = Vec::new();
    for ((i, s), o) in cases.iter().zip(&outcomes) {
        let Some(want) = expect(i, s, rosetta) else {
            continue;
        };
        if o.class == want {
            continue;
        }
        let case = s.describe(i.lanes);
        // `Restarted` means the memory and registers came out right, so this is an improvement.
        if rosetta && want == Class::Abort && o.class == Class::Restarted {
            println!(
                "`{}`, {case}: measured abort, now restarts (macOS {os})",
                i.name
            );
            continue;
        }
        wrong.push(format!(
            "`{}`, {case}: expected {want:?}, got {}",
            i.name, o.result
        ));
    }
    assert!(
        wrong.is_empty(),
        "{}\n{} cases restart less than, or differ from, the rule measured for #559; \
         `-- --ignored which_faulting_stores_rosetta_restarts` prints the whole table:\n{}",
        header(),
        wrong.len(),
        wrong.join("\n"),
    );
}

/// In a child: runs the case named after [`CHILD`] on the command line and returns true.
fn as_child() -> bool {
    let mut args = std::env::args().skip_while(|arg| arg != CHILD);
    if args.next().is_none() {
        return false;
    }
    // A marked child never falls through to the parent's loop, which would spawn children itself.
    let which = args.next().expect("a case after the child marker");
    let (index, mode) = match which.split_once(':') {
        Some((index, "complete")) => (index, Mode::Complete),
        _ => (which.as_str(), Mode::Restart),
    };
    child(index.parse().unwrap(), mode);
    true
}
