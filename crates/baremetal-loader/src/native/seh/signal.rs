//! The signal handler: faults in title code become exceptions.
//!
//! The handler runs on the faulting thread (on its alternate stack, if
//! it has one, else below the signal frame) and does only this: tell title
//! code (GS = the TEB) from host code, copy the thread state into a
//! `CONTEXT` and an `EXCEPTION_RECORD` on the thread's own stack (on the
//! TEB's emergency stack after an overflow), and set the saved state to
//! enter `baremetal_exception_entry` there. Returning from
//! the handler is then the thread's jump into the dispatcher. A fault in
//! host code, or any other signal state, goes to the handler that was
//! installed before ours (Rust's stack-overflow handler, then the default).

use std::sync::Once;

use super::context::*;
use super::dispatch::entry_address;
use crate::native::teb::{
    OFF_EMERGENCY_BASE, OFF_EMERGENCY_LIMIT, OFF_SELF, OFF_STACK_BASE, OFF_STACK_LIMIT,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct SigAction {
    handler: usize,
    mask: u32,
    flags: i32,
}

unsafe extern "C" {
    fn sigaction(signal: i32, action: *const SigAction, old: *mut SigAction) -> i32;
}

const SIGILL: i32 = 4;
const SIGTRAP: i32 = 5;
const SIGFPE: i32 = 8;
const SIGBUS: i32 = 10;
const SIGSEGV: i32 = 11;
const SA_ONSTACK: i32 = 0x1;
const SA_SIGINFO: i32 = 0x40;
const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;
const SIGNALS: [i32; 5] = [SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGTRAP];

/// What each signal was set to before ours, for faults that are not ours.
static mut OLD: [SigAction; 32] = [SigAction {
    handler: 0,
    mask: 0,
    flags: 0,
}; 32];

/// Installs the handler, once per process.
pub fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        for signal in SIGNALS {
            let action = SigAction {
                handler: on_signal as *const () as usize,
                mask: 0,
                flags: SA_SIGINFO | SA_ONSTACK,
            };
            // SAFETY: a valid action; the old one is saved for chaining,
            // before any signal can reach the handler.
            unsafe {
                let old = (&raw mut OLD).cast::<SigAction>().add(signal as usize);
                sigaction(signal, &action, old);
            }
        }
    });
}

/// `siginfo_t` fields we read.
const INFO_CODE: usize = 8;
const INFO_ADDR: usize = 24;
/// `ucontext_t`'s pointer to the machine context.
const UC_MCONTEXT: usize = 48;
// The machine context: exception state (16 bytes), thread state (21
// words), float state (an 8-byte header, then the FXSAVE image).
const MC_ERR: usize = 4;
const MC_FAULT_ADDR: usize = 8;
const MC_THREAD: usize = 16;
const MC_FLOAT: usize = 16 + 168;
// Thread state words.
const T_RDI: usize = 4;
const T_RSI: usize = 5;
const T_RSP: usize = 7;
const T_RIP: usize = 16;
const T_RFLAGS: usize = 17;

/// The active TEB if GS currently points to one: slot 6 of the host's
/// thread-specific data (the TEB's `Self` offset) is zero in a host thread.
fn gs_teb() -> Option<usize> {
    let teb: usize;
    // SAFETY: reads the word at gs:[0x30], which exists in either layout.
    unsafe {
        std::arch::asm!("mov {}, gs:[0x30]", out(reg) teb, options(nostack, readonly, preserves_flags))
    };
    // SAFETY: a non-zero word there is a TEB, whose `Self` points back.
    (teb != 0 && unsafe { ((teb + OFF_SELF) as *const usize).read() } == teb).then_some(teb)
}

/// Minimum stack room required below `entry_rsp` so `baremetal_exception_entry`
/// and `dispatch` (plus any vectored or unhandled filter) never hit the guard page.
const DISPATCH_HEADROOM: usize = 32 << 10;

fn place_below(base_rsp: usize, here: usize) -> Option<(usize, usize, usize)> {
    let mut top = base_rsp.checked_sub(0x100)?;
    if here < base_rsp && base_rsp - here < 0x2_0000 {
        top = top.min(here.checked_sub(0x2000)?);
    }
    let ctx_at = top.checked_sub(size_of::<Context>())? & !0xF;
    let rec_at = ctx_at.checked_sub(size_of::<ExceptionRecord>())? & !0xF;
    let entry_rsp = rec_at.checked_sub(0x20)? & !0xF;
    Some((ctx_at, rec_at, entry_rsp))
}

fn choose_dispatch_stack(
    rsp: usize,
    here: usize,
    stack: (usize, usize),
    emergency: (usize, usize),
) -> Option<(usize, usize, usize)> {
    let fits = |(limit, base): (usize, usize), candidate_rsp: usize, entry_rsp: usize| {
        limit < base
            && candidate_rsp <= base
            && entry_rsp >= limit.saturating_add(DISPATCH_HEADROOM)
    };
    if let Some(placed @ (_, _, entry_rsp)) = place_below(rsp, here)
        && (fits(stack, rsp, entry_rsp) || fits(emergency, rsp, entry_rsp))
    {
        return Some(placed);
    }
    if emergency.0 < emergency.1
        && let Some(placed @ (_, _, entry_rsp)) = place_below(emergency.1, here)
        && entry_rsp >= emergency.0
    {
        return Some(placed);
    }
    place_below(rsp, here)
}

use crate::rosetta_loops::{cache_hint_len, clzero_loop_limit};

/// The thread-state slot (macOS order: rax rbx rcx rdx rdi rsi rbp rsp r8..r15) of a
/// register by its x86 encoding number.
fn slot(reg: usize) -> usize {
    [0, 2, 3, 1, 7, 6, 5, 4].get(reg).copied().unwrap_or(reg)
}

/// Wrapper around [`crate::rosetta_loops::cache_hint_loop`] returning
/// `(ptr_reg, limit_reg, inclusive, loop_len)`.
fn cache_hint_loop(code: &[u8]) -> Option<(usize, usize, bool, usize)> {
    let m = crate::rosetta_loops::cache_hint_loop(code)?;
    Some((m.ptr_reg, m.limit_reg, m.inclusive, m.loop_len))
}

/// Instructions emulated so far (`clzero`, SSE4a), for the thread dump.
pub static EMULATED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Unpatched `clwb` / `clflushopt` instructions or loops skipped via `SIGILL`.
pub static CACHE_HINTS_SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Runs an SSE4a `insertq` or `extrq` (AMD, not in Rosetta; register forms
/// only, as the instructions have no others) at the start of `code` on the
/// 16 XMM registers, and returns its length. The upper halves of the
/// destination are undefined after them; they are left as they were.
fn sse4a(code: &[u8], xmm: &mut [[u8; 16]; 16]) -> Option<usize> {
    let insert = match code.first()? {
        0xF2 => true,
        0x66 => false,
        _ => return None,
    };
    let mut i = 1;
    let rex = code
        .get(i)
        .filter(|b| *b & 0xF0 == 0x40)
        .copied()
        .unwrap_or(0);
    i += usize::from(rex != 0);
    let op = match code.get(i..i + 2)? {
        [0x0F, op @ (0x78 | 0x79)] => *op,
        _ => return None,
    };
    let modrm = *code.get(i + 2)?;
    if modrm >> 6 != 3 {
        return None;
    }
    let reg = usize::from(modrm >> 3 & 7 | (rex & 4) << 1);
    let rm = usize::from(modrm & 7 | (rex & 1) << 3);
    let low = |r: &[u8; 16]| u64::from_le_bytes(r[..8].try_into().unwrap());
    let (dst, len, idx, value, size) = match (insert, op) {
        (true, 0x78) => (
            reg,
            *code.get(i + 3)?,
            *code.get(i + 4)?,
            low(&xmm[rm]),
            i + 5,
        ),
        (true, _) => (reg, xmm[rm][8], xmm[rm][9], low(&xmm[rm]), i + 3),
        (false, 0x78) if reg & 7 == 0 => (rm, *code.get(i + 3)?, *code.get(i + 4)?, 0, i + 5),
        (false, 0x79) => (reg, xmm[rm][0], xmm[rm][1], 0, i + 3),
        _ => return None,
    };
    let (len, idx) = (u32::from(len & 63), u32::from(idx & 63));
    let mask = if len == 0 {
        u64::MAX
    } else {
        (1u64 << len) - 1
    };
    let old = low(&xmm[dst]);
    let new = if insert {
        old & !mask.wrapping_shl(idx) | (value & mask).wrapping_shl(idx)
    } else {
        old.wrapping_shr(idx) & mask
    };
    xmm[dst][..8].copy_from_slice(&new.to_le_bytes());
    Some(size)
}

/// # Safety
/// Called by the kernel with a valid `siginfo_t` and `ucontext_t`.
unsafe extern "C" fn on_signal(signal: i32, info: *mut u8, uc: *mut u8) {
    // `BAREMETAL_WATCH_POOL` (#9): an exact write watch; its write faults and the single steps
    // after them come here first. Off, this is one relaxed load.
    if crate::native::pool_watch::active() {
        // SAFETY: the kernel's machine context for this signal; the thread state is in it.
        let mc = unsafe { uc.add(UC_MCONTEXT).cast::<*mut u8>().read() };
        // SAFETY: as above.
        let regs = unsafe { mc.add(MC_THREAD).cast::<u64>() };
        if signal == SIGTRAP {
            // SAFETY: as above.
            if unsafe { crate::native::pool_watch::on_step(regs) } {
                return;
            }
        } else if signal == SIGSEGV || signal == SIGBUS {
            // SAFETY: as above.
            let (err, fault, si_addr) = unsafe {
                (
                    mc.add(MC_ERR).cast::<u32>().read(),
                    mc.add(MC_FAULT_ADDR).cast::<u64>().read(),
                    info.add(INFO_ADDR).cast::<usize>().read(),
                )
            };
            let at = if fault != 0 { fault as usize } else { si_addr };
            // SAFETY: inside this thread's validated TEB block.
            let stack = gs_teb().map_or((0, 0), |teb| unsafe {
                (((teb + OFF_STACK_LIMIT) as *const usize).read(), ((teb + OFF_STACK_BASE) as *const usize).read())
            });
            // SAFETY: as above; the TEB's stack bounds are this thread's mapped stack.
            if err & 2 != 0 && unsafe { crate::native::pool_watch::on_write_fault(at, regs, stack) } {
                return;
            }
        }
    }
    // A write into a page the diagnostic write watch keeps read-only (`BAREMETAL_TRACE_DESCRIPTORS
    // =sites`), whoever wrote: the watch reopens the page and the store runs again. Title and host
    // code alike, so a host write there is not fatal. Off, this is one relaxed load.
    if (signal == SIGSEGV || signal == SIGBUS) && baremetal_platform::watch::active() {
        // SAFETY: the kernel's `siginfo_t` and machine context for this signal.
        let (err, fault, si_addr, rip) = unsafe {
            let mc = uc.add(UC_MCONTEXT).cast::<*mut u8>().read();
            (
                mc.add(MC_ERR).cast::<u32>().read(),
                mc.add(MC_FAULT_ADDR).cast::<u64>().read(),
                info.add(INFO_ADDR).cast::<usize>().read(),
                mc.add(MC_THREAD + T_RIP * 8).cast::<u64>().read(),
            )
        };
        let at = if fault != 0 { fault as usize } else { si_addr };
        if err & 2 != 0 && baremetal_platform::watch::on_write_fault(at, rip as usize) {
            return;
        }
    }
    let Some(teb) = gs_teb() else {
        // SAFETY: the same arguments.
        return unsafe { chain(signal, info, uc) };
    };
    // SAFETY: inside this thread's validated TEB block.
    let (stack_base, stack_limit, emerg_base, emerg_limit) = unsafe {
        (
            ((teb + OFF_STACK_BASE) as *const usize).read(),
            ((teb + OFF_STACK_LIMIT) as *const usize).read(),
            ((teb + OFF_EMERGENCY_BASE) as *const usize).read(),
            ((teb + OFF_EMERGENCY_LIMIT) as *const usize).read(),
        )
    };
    // SAFETY: the kernel's machine context for this signal.
    let mc = unsafe { uc.add(UC_MCONTEXT).cast::<*mut u8>().read() };
    let word = |i: usize| -> u64 {
        // SAFETY: inside the thread state.
        unsafe { mc.add(MC_THREAD + i * 8).cast::<u64>().read() }
    };

    let mut ctx = Context::zeroed();
    ctx.context_flags = CONTEXT_FULL;
    let mut thread_state = [0u64; 21];
    for (i, w) in thread_state.iter_mut().enumerate() {
        *w = word(i);
    }
    ctx.set_from_thread_state(&thread_state);
    let rip = word(T_RIP);
    if signal == SIGILL {
        // SAFETY: rip is in the code that just trapped; 15 bytes is the
        // longest instruction and the page after is mapped or the read faults
        // like the instruction would have.
        let code = unsafe { std::slice::from_raw_parts(rip as *const u8, 15) };
        if code.starts_with(&[0x0F, 0x01, 0xFC]) {
            // clzero (AMD, not in Rosetta): zeroes the cache line at rax.
            EMULATED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let set = |i: usize, v: u64| {
                // SAFETY: inside the thread state.
                unsafe { mc.add(MC_THREAD + i * 8).cast::<u64>().write(v) }
            };
            let mut next = rip + 3;
            let mut rax = word(0);
            let line = (rax & !63) as *mut u8;
            // SAFETY: the instruction would have written this line.
            unsafe { line.write_bytes(0, 64) };
            // The title's memory clears are `clzero; add rax, 0x40; cmp rax, r;
            // jb back` over thousands of lines: one signal per line is too
            // slow, so the whole loop is done here.
            if let Some(reg) = clzero_loop_limit(code) {
                let limit = word(slot(reg));
                rax += 64;
                while rax < limit {
                    // SAFETY: the loop would have written each line.
                    unsafe { ((rax & !63) as *mut u8).write_bytes(0, 64) };
                    rax += 64;
                }
                set(0, rax);
                next = rip + 12;
                // The flags of its last `cmp rax, limit`: not below.
                let zero = u64::from(rax == limit) << 6;
                set(17, word(17) & !0x8d5 | zero | 0x2);
            }
            set(16, next);
            return;
        }
        if code.starts_with(&[0x0F, 0x01, 0xFA]) || code.starts_with(&[0x0F, 0x01, 0xFB]) {
            // monitorx and mwaitx (AMD, not in Rosetta) wait for a write to a
            // watched line, and may wake for any reason: the caller rereads
            // its flag, so yielding is a wait.
            if code[2] == 0xFB {
                std::thread::yield_now();
            }
            // SAFETY: the saved rip, past the instruction.
            unsafe { mc.add(MC_THREAD + T_RIP * 8).cast::<u64>().write(rip + 3) };
            return;
        }
        // The XMM registers in the float state's FXSAVE image (after its 8-byte header).
        // SAFETY: 16 registers of 16 bytes at offset 160 of the image.
        let xmm = unsafe { &mut *mc.add(MC_FLOAT + 8 + 160).cast::<[[u8; 16]; 16]>() };
        if let Some(len) = sse4a(code, xmm) {
            EMULATED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // SAFETY: the saved rip, past the instruction.
            unsafe {
                mc.add(MC_THREAD + T_RIP * 8)
                    .cast::<u64>()
                    .write(rip + len as u64)
            };
            return;
        }
        if let Some((p, limit, inclusive, len)) = cache_hint_loop(code) {
            // Write-backs do nothing here: the loop ends where it would have.
            CACHE_HINTS_SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let (start, limit) = (word(slot(p)), word(slot(limit)));
            let mut end = start.wrapping_add(64);
            if inclusive && limit >= end {
                end += (limit - end) / 64 * 64 + 64;
            } else if !inclusive && limit > end {
                end += (limit - end).div_ceil(64) * 64;
            }
            // SAFETY: inside the thread state.
            unsafe {
                let set = |i: usize, v: u64| mc.add(MC_THREAD + i * 8).cast::<u64>().write(v);
                set(slot(p), end);
                // The flags of its last `cmp p, limit`: not below, equal or above.
                set(
                    T_RFLAGS,
                    word(T_RFLAGS) & !0x8d5 | u64::from(end == limit) << 6 | 0x2,
                );
                set(T_RIP, rip + len as u64);
            }
            return;
        }
        if let Some(len) = cache_hint_len(code) {
            CACHE_HINTS_SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // SAFETY: the saved rip, past the hint.
            unsafe {
                mc.add(MC_THREAD + T_RIP * 8)
                    .cast::<u64>()
                    .write(rip + len as u64)
            };
            return;
        }
    }
    // The float state's FXSAVE image is `XMM_SAVE_AREA32`.
    // SAFETY: 512 bytes of float state follow the 8-byte header.
    unsafe {
        std::ptr::copy_nonoverlapping(mc.add(MC_FLOAT + 8), ctx.flt.as_mut_ptr().cast::<u8>(), 512)
    };
    let mxcsr = u32::from_le_bytes([ctx.flt[1][8], ctx.flt[1][9], ctx.flt[1][10], ctx.flt[1][11]]);
    ctx.mx_csr = mxcsr;

    // SAFETY: fields of the signal's own records.
    let (code, err, fault_addr, si_addr) = unsafe {
        (
            info.add(INFO_CODE).cast::<i32>().read(),
            mc.add(MC_ERR).cast::<u32>().read(),
            mc.add(MC_FAULT_ADDR).cast::<u64>().read(),
            info.add(INFO_ADDR).cast::<usize>().read(),
        )
    };
    let mut rec = ExceptionRecord::new(0, 0, rip as usize);
    match signal {
        SIGSEGV | SIGBUS => {
            let at = if fault_addr != 0 {
                fault_addr as usize
            } else {
                si_addr
            };
            let is_stack_guard = stack_limit > 0 && at < stack_limit && stack_limit - at <= 0x10_0000;
            rec.code = if is_stack_guard {
                EXCEPTION_STACK_OVERFLOW
            } else {
                EXCEPTION_ACCESS_VIOLATION
            };
            rec.number_parameters = 2;
            // 0 read, 1 write (bit 1 of the page-fault error code), 8 execute.
            rec.information[0] = if at == rip as usize {
                8
            } else {
                usize::from(err & 2 != 0)
            };
            rec.information[1] = at;
        }
        SIGILL => rec.code = EXCEPTION_ILLEGAL_INSTRUCTION,
        SIGFPE => {
            // macOS's `si_code` values (not Linux's).
            rec.code = match code {
                7 => EXCEPTION_INT_DIVIDE_BY_ZERO,
                8 => EXCEPTION_INT_OVERFLOW,
                1 => EXCEPTION_FLT_DIVIDE_BY_ZERO,
                2 => EXCEPTION_FLT_OVERFLOW,
                3 => EXCEPTION_FLT_UNDERFLOW,
                4 => EXCEPTION_FLT_INEXACT_RESULT,
                6 => EXCEPTION_ARRAY_BOUNDS_EXCEEDED,
                _ => EXCEPTION_FLT_INVALID_OPERATION,
            };
        }
        _ => {
            // `int3` leaves rip after it; Windows reports its address.
            // SAFETY: rip-1 is in the code that just trapped.
            let int3 = rip != 0 && unsafe { ((rip - 1) as *const u8).read() } == 0xCC;
            if int3 {
                rec.code = EXCEPTION_BREAKPOINT;
                rec.address = rip as usize - 1;
                // Windows x64 reports the int3 itself in the CONTEXT too; a
                // handler that continues must step past it.
                ctx.rip = rip - 1;
                rec.number_parameters = 1;
            } else {
                rec.code = EXCEPTION_SINGLE_STEP;
            }
        }
    }

    // Place `CONTEXT` and `EXCEPTION_RECORD` below the interrupted `rsp` when enough stack
    // headroom remains, or switch onto the TEB's emergency stack when `rsp` hit the guard page
    // or left `[stack_limit, stack_base)`.
    let rsp = word(T_RSP) as usize;
    let marker = 0u8;
    let here = std::ptr::from_ref(&marker) as usize;
    let Some((ctx_at, rec_at, entry_rsp)) = choose_dispatch_stack(
        rsp,
        here,
        (stack_limit, stack_base),
        (emerg_limit, emerg_base),
    ) else {
        // SAFETY: no writable dispatch stack available; chain to previous handler.
        return unsafe { chain(signal, info, uc) };
    };
    // SAFETY: inside a validated writable stack range (`stack` or `emergency`).
    unsafe {
        (ctx_at as *mut Context).write(ctx);
        (rec_at as *mut ExceptionRecord).write(rec);
        let set = |i: usize, v: u64| mc.add(MC_THREAD + i * 8).cast::<u64>().write(v);
        set(T_RIP, entry_address() as u64);
        set(T_RSP, entry_rsp as u64);
        set(T_RDI, ctx_at as u64);
        set(T_RSI, rec_at as u64);
        // Direction flag clear, as the ABI wants at an entry.
        set(T_RFLAGS, word(T_RFLAGS) & !0x400);
    }
}

/// Hands a signal that is not ours to the handler that was there before.
///
/// # Safety
/// Called from `on_signal` with its arguments.
unsafe fn chain(signal: i32, info: *mut u8, uc: *mut u8) {
    // SAFETY: written once at install, before any signal.
    let old = unsafe {
        (&raw const OLD)
            .cast::<SigAction>()
            .add(signal as usize)
            .read()
    };
    match old.handler {
        // Back to the default and return: the fault happens again and ends
        // the process.
        SIG_DFL => {
            let default = SigAction {
                handler: SIG_DFL,
                mask: 0,
                flags: 0,
            };
            // SAFETY: a valid action.
            unsafe { sigaction(signal, &default, std::ptr::null_mut()) };
        }
        SIG_IGN => {}
        handler if old.flags & SA_SIGINFO != 0 => {
            // SAFETY: the previous handler, called as the kernel would.
            let f: unsafe extern "C" fn(i32, *mut u8, *mut u8) =
                unsafe { std::mem::transmute(handler) };
            // SAFETY: as above.
            unsafe { f(signal, info, uc) };
        }
        handler => {
            // SAFETY: a plain handler.
            let f: unsafe extern "C" fn(i32) = unsafe { std::mem::transmute(handler) };
            // SAFETY: as above.
            unsafe { f(signal) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{cache_hint_len, cache_hint_loop, clzero_loop_limit, sse4a};

    #[test]
    fn cache_hint_loops_are_recognised() {
        // clwb [rax]; add rax, 0x40; cmp rax, rcx; jbe back
        let rax = [
            0x66, 0x0F, 0xAE, 0x30, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xC8, 0x76, 0xF3,
        ];
        assert_eq!(cache_hint_loop(&rax), Some((0, 1, true, 13)));
        // clwb [r9]; add r9, 0x40; cmp r9, rax; jbe back
        let r9 = [
            0x66, 0x41, 0x0F, 0xAE, 0x31, 0x49, 0x83, 0xC1, 0x40, 0x49, 0x39, 0xC1, 0x76, 0xF2,
        ];
        assert_eq!(cache_hint_loop(&r9), Some((9, 0, true, 14)));
        let mut other = rax;
        other[12] = 0xF0; // jumps elsewhere
        assert_eq!(cache_hint_loop(&other), None);
        assert_eq!(cache_hint_loop(&rax[..12]), None);
    }

    #[test]
    fn sse4a_inserts_and_extracts() {
        let mut xmm = [[0u8; 16]; 16];
        xmm[0] = [0xFF; 16];
        xmm[1][..8].copy_from_slice(&0x1234u64.to_le_bytes());
        // insertq xmm0, xmm1, 0x10, 0x10: bits 16..32 of xmm0 = low 16 of xmm1.
        assert_eq!(
            sse4a(&[0xF2, 0x0F, 0x78, 0xC1, 0x10, 0x10, 0x90], &mut xmm),
            Some(6)
        );
        assert_eq!(xmm[0][..8], 0xFFFF_FFFF_1234_FFFFu64.to_le_bytes());
        assert_eq!(xmm[0][8..], [0xFF; 8]);
        // extrq xmm0, 8, 16 (66 0F 78 /0): bits 16..24 to the bottom.
        assert_eq!(
            sse4a(&[0x66, 0x0F, 0x78, 0xC0, 0x08, 0x10], &mut xmm),
            Some(6)
        );
        assert_eq!(xmm[0][..8], 0x34u64.to_le_bytes());
        // insertq xmm9, xmm2 (F2 44 0F 79 CA): length and index from xmm2[64..80].
        xmm[2] = [0; 16];
        xmm[2][..8].copy_from_slice(&0xABu64.to_le_bytes());
        xmm[2][8] = 8;
        xmm[2][9] = 4;
        assert_eq!(sse4a(&[0xF2, 0x44, 0x0F, 0x79, 0xCA], &mut xmm), Some(5));
        assert_eq!(xmm[9][..8], 0xAB0u64.to_le_bytes());
        // A length of 0 means 64.
        assert_eq!(
            sse4a(&[0xF2, 0x0F, 0x78, 0xD9, 0x00, 0x00], &mut xmm),
            Some(6)
        );
        assert_eq!(xmm[3][..8], 0x1234u64.to_le_bytes());
        assert_eq!(sse4a(&[0xF2, 0x0F, 0x78, 0x01, 0x10, 0x10], &mut xmm), None); // memory form
        assert_eq!(sse4a(&[0x66, 0x0F, 0x78, 0xC8, 0x10, 0x10], &mut xmm), None); // extrq /1
    }

    #[test]
    fn the_clzero_loop_is_recognised() {
        let code = [
            0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x4C, 0x39, 0xD0, 0x72, 0xF4,
        ];
        assert_eq!(clzero_loop_limit(&code), Some(10)); // r10
        let rdx = [
            0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4,
        ];
        assert_eq!(clzero_loop_limit(&rdx), Some(2));
        assert_eq!(clzero_loop_limit(&code[..3]), None);
    }

    #[test]
    fn cache_hints_are_measured() {
        assert_eq!(
            cache_hint_len(&[0x66, 0x41, 0x0F, 0xAE, 0x31, 0x49]),
            Some(5)
        ); // clwb [r9]
        assert_eq!(
            cache_hint_len(&[0x66, 0x0F, 0xAE, 0x74, 0x24, 0x08]),
            Some(6)
        ); // clwb [rsp+8]
        assert_eq!(
            cache_hint_len(&[0x66, 0x0F, 0xAE, 0xB0, 1, 0, 0, 0]),
            Some(8)
        ); // disp32
        assert_eq!(
            cache_hint_len(&[0x66, 0x0F, 0xAE, 0x35, 1, 0, 0, 0]),
            Some(8)
        ); // rip+disp32
        assert_eq!(cache_hint_len(&[0x0F, 0xAE, 0x31]), None); // no 66: not ours
        assert_eq!(cache_hint_len(&[0x66, 0x0F, 0xAE, 0xF0]), None); // register form
    }
}

/// The write watch through the real handler: a host (Rust) store into a watched page lands, the
/// page is writable after it, and only a store inside a watched range counts as a site.
#[cfg(all(test, not(windows)))]
mod watch_tests {
    use baremetal_platform::mem::{self, Protect};
    use baremetal_platform::watch;

    fn protection(at: usize) -> Protect {
        mem::query(at).expect("mapped").protect
    }

    fn stores() -> u64 {
        watch::sites().0.iter().map(|s| s.1).sum()
    }

    /// The watch is one per process: its tests take turns, also with `run_entry`'s test, which
    /// sets the watch's image range.
    fn one() -> std::sync::MutexGuard<'static, ()> {
        crate::native::title_state_lock()
    }

    #[test]
    fn a_store_into_a_watched_page_lands_and_reopens_it() {
        let _one = one();
        super::install();
        let page = mem::page_size();
        // SAFETY: fresh memory of this test's.
        let p = unsafe { mem::alloc(None, 2 * page, Protect::READ_WRITE) }.unwrap() as usize;
        // Any instruction counts as the title's here, so this test's own stores are sites.
        watch::set_image(0, usize::MAX);
        let range = (p + 16, p + 48);
        watch::watch(&[range]);
        assert_eq!(protection(p), Protect::READ);
        let before = stores();
        // SAFETY: inside the allocation; the watch reopens the page for the store.
        unsafe { ((p + 16) as *mut u64).write_volatile(0x1122_3344) };
        // SAFETY: as above.
        assert_eq!(
            unsafe { ((p + 16) as *const u64).read_volatile() },
            0x1122_3344
        );
        assert_eq!(protection(p), Protect::READ_WRITE, "reopened by the store");
        assert_eq!(stores(), before + 1, "a store into the range is a site");
        // The page stays open until the next watch: no second fault, no second count.
        // SAFETY: as above.
        unsafe { ((p + 24) as *mut u64).write_volatile(1) };
        assert_eq!(stores(), before + 1);

        // Closed again: a store to the same page outside the range only reopens it.
        watch::watch(&[range]);
        assert_eq!(protection(p), Protect::READ);
        // SAFETY: as above.
        unsafe { ((p + 104) as *mut u64).write_volatile(7) };
        // SAFETY: as above.
        assert_eq!(unsafe { ((p + 104) as *const u64).read_volatile() }, 7);
        assert_eq!(protection(p), Protect::READ_WRITE);
        assert_eq!(stores(), before + 1, "outside the range: not a site");

        // The end of the watch leaves the pages writable.
        watch::watch(&[range]);
        watch::watch(&[]);
        assert!(!watch::active());
        assert_eq!(protection(p), Protect::READ_WRITE);
        // SAFETY: the allocation above.
        unsafe { mem::release(p as *mut u8, 2 * page) }.unwrap();
    }

    /// Stores into pages two alternating range sets share, while another thread swaps the sets
    /// as fast as it can: every fault must be the watch's. One that is not goes down the
    /// exception chain, which ends this test process (an update used to empty the published
    /// ranges while their pages were still read-only).
    #[test]
    fn stores_during_updates_never_escape_the_watch() {
        let _one = one();
        super::install();
        let page = mem::page_size();
        // SAFETY: fresh memory of this test's.
        let p = unsafe { mem::alloc(None, 2 * page, Protect::READ_WRITE) }.unwrap() as usize;
        watch::set_image(0, usize::MAX);
        let sets = [
            [(p, p + 64), (p + page, p + page + 64)],
            [(p + 128, p + 192), (p + page + 128, p + page + 192)],
        ];
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..20_000 {
                    watch::watch(&sets[i % 2]);
                }
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            });
            let mut n = 0u64;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                for at in [p + 8, p + 136, p + page + 8, p + page + 136] {
                    // SAFETY: inside the allocation; a fault reopens the page.
                    unsafe { (at as *mut u64).write_volatile(n) };
                }
                n += 1;
            }
        });
        watch::watch(&[]);
        assert!(!watch::active());
        assert_eq!(protection(p), Protect::READ_WRITE);
        assert_eq!(protection(p + page), Protect::READ_WRITE);
        // SAFETY: the allocation above.
        unsafe { mem::release(p as *mut u8, 2 * page) }.unwrap();
    }

    #[test]
    fn guard_page_and_invalid_rsp_faults_dispatch_on_the_teb_emergency_stack() {
        use super::super::context::{
            EXCEPTION_ACCESS_VIOLATION, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_STACK_OVERFLOW,
            ExceptionPointers, RBX, RSP,
        };
        use super::super::dispatch::{Handler, add_vectored_handler, remove_vectored_handler};
        use crate::native::bridge::call_win64;
        use crate::native::teb::{self, OFF_STACK_LIMIT};

        static SEEN: std::sync::Mutex<Vec<(u32, u64, usize)>> = std::sync::Mutex::new(Vec::new());

        extern "C" fn catch_bad_rsp(ptrs: *mut ExceptionPointers) -> i32 {
            // SAFETY: valid `EXCEPTION_POINTERS` supplied by `seh::dispatch`.
            unsafe {
                let rec = &*(*ptrs).record;
                let ctx = &mut *(*ptrs).context;
                if rec.code != EXCEPTION_STACK_OVERFLOW && rec.code != EXCEPTION_ACCESS_VIOLATION {
                    return 0;
                }
                SEEN.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((rec.code, ctx.gpr[RSP], rec.information[1]));
                ctx.gpr[RSP] = ctx.gpr[RBX];
                ctx.rip += 8;
                EXCEPTION_CONTINUE_EXECUTION
            }
        }

        let _one = one();
        SEEN.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let page = mem::page_size();
        // push rbx; mov rbx, rsp; mov rsp, rcx; mov qword ptr [rsp], 0; mov eax, 0x77; pop rbx; ret
        let code: [u8; 21] = [
            0x53, 0x48, 0x89, 0xE3, 0x48, 0x89, 0xCC, 0x48, 0xC7, 0x04, 0x24, 0x00, 0x00, 0x00,
            0x00, 0xB8, 0x77, 0x00, 0x00, 0x00, 0x5B,
        ];
        // SAFETY: fresh executable page for the test stub.
        let stub = unsafe {
            let p = mem::alloc(None, page, Protect::READ_WRITE).unwrap();
            std::ptr::copy_nonoverlapping(code.as_ptr(), p, code.len());
            p.add(code.len()).write(0xC3);
            mem::protect(p, page, Protect::READ_EXECUTE).unwrap();
            p as usize
        };
        let veh = add_vectored_handler(true, Handler::Host(catch_bad_rsp));
        let worker = baremetal_platform::thread::spawn("seh-emerg-probe", 1 << 20, move || {
            let teb = teb::current() as usize;
            // SAFETY: inside this thread's TEB.
            let stack_limit = unsafe { ((teb + OFF_STACK_LIMIT) as *const usize).read() };
            let guard_rsp = (stack_limit - 64) as u64;
            // SAFETY: `stub` follows the Windows ABI and the VEH resumes past the fault.
            let r1 = unsafe { call_win64(stub, &[guard_rsp]) };
            // SAFETY: as above, with an unmapped low `rsp`.
            let r2 = unsafe { call_win64(stub, &[0x100]) };
            assert_eq!((r1, r2), (0x77, 0x77));
            guard_rsp as u32
        })
        .unwrap();
        let low_guard = worker.join();
        assert!(remove_vectored_handler(veh));
        // SAFETY: allocated above.
        unsafe { mem::release(stub as *mut u8, page) }.unwrap();

        let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(seen.len(), 2, "{seen:x?}");
        assert_eq!(seen[0].0, EXCEPTION_STACK_OVERFLOW);
        assert_eq!(seen[0].1 as u32, low_guard);
        assert_eq!(seen[0].2 as u64, seen[0].1);
        assert_eq!(seen[1], (EXCEPTION_ACCESS_VIOLATION, 0x100, 0x100));
    }

    /// Title code that runs its thread's stack into the guard page, with no handler to take it
    /// (#541): the process ends with the fault line on stderr and an abort, not a silent
    /// exit 139 or a hang. The overflow ends the process, so it runs in a child: the test binary
    /// run again on this test alone, with `CHILD` on its command line.
    #[test]
    fn an_unhandled_stack_overflow_prints_the_fault_line() {
        // An extra test-name filter that, with `--exact`, matches no test: it only marks the child.
        const CHILD: &str = "stack-overflow-child";
        if std::env::args().any(|arg| arg == CHILD) {
            super::install();
            let page = mem::page_size();
            // again: sub rsp, 0x1000; mov qword ptr [rsp], 0; jmp again
            let code: [u8; 17] = [
                0x48, 0x81, 0xEC, 0x00, 0x10, 0x00, 0x00, 0x48, 0xC7, 0x04, 0x24, 0x00, 0x00, 0x00,
                0x00, 0xEB, 0xEF,
            ];
            // SAFETY: fresh executable page for the test stub.
            let stub = unsafe {
                let p = mem::alloc(None, page, Protect::READ_WRITE).unwrap();
                std::ptr::copy_nonoverlapping(code.as_ptr(), p, code.len());
                mem::protect(p, page, Protect::READ_EXECUTE).unwrap();
                p as usize
            };
            let worker = baremetal_platform::thread::spawn("seh-overflow", 1 << 20, move || {
                // SAFETY: the stub takes no arguments; it never returns.
                unsafe { crate::native::bridge::call_win64(stub, &[]) };
                0
            })
            .unwrap();
            worker.join();
            eprintln!("the overflow returned");
            std::process::exit(3);
        }
        use std::io::Read;
        use std::os::unix::process::ExitStatusExt;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "native::seh::signal::watch_tests::an_unhandled_stack_overflow_prints_the_fault_line",
                CHILD,
                "--nocapture",
                "--test-threads=1",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // A fault that cannot be delivered may also leave the child spinning: it gets a minute.
        let start = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if start.elapsed() > std::time::Duration::from_secs(60) {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let mut stderr = String::new();
        let _ = child.stderr.take().unwrap().read_to_string(&mut stderr);
        let status = status.unwrap_or_else(|| panic!("the child hung\n{stderr}"));
        assert_eq!(status.signal(), Some(6), "{status:?}\n{stderr}");
        assert!(
            stderr.contains("baremetal: unhandled exception 0xc00000fd"),
            "{stderr}"
        );
        assert!(
            stderr.contains("fault on ") && stderr.contains("code=0xc00000fd"),
            "{stderr}"
        );
    }
}
