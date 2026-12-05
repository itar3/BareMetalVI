#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use baremetal_loader::native::teb::{self, OFF_STACK_BASE, OFF_STACK_LIMIT};
use std::sync::atomic::{AtomicUsize, Ordering};

unsafe extern "C" {
    fn mincore(addr: *const std::ffi::c_void, len: usize, vec: *mut std::ffi::c_char) -> i32;
    fn msync(addr: *mut std::ffi::c_void, len: usize, flags: i32) -> i32;
}

/// Whether all of `[lo, hi)` is mapped: `msync` fails (ENOMEM) on a range with unmapped pages,
/// where `mincore` reports them as not in RAM.
fn mapped(lo: usize, hi: usize) -> bool {
    const MS_ASYNC: i32 = 1;
    // SAFETY: msync only checks the range and schedules write-back of a mapped one.
    unsafe { msync(lo as *mut _, hi - lo, MS_ASYNC) == 0 }
}

// The stack published in a real thread's TEB, observed by the pages the kernel reports for it:
// an RSS check would depend on what else the process touches.
static STACK_LIMIT: AtomicUsize = AtomicUsize::new(0);
static STACK_BASE: AtomicUsize = AtomicUsize::new(0);

/// The kernel's state byte for each 16 KiB page of `[lo, hi)`, or `None` when the range is not
/// mapped (`mincore` fails).
fn page_states(lo: usize, hi: usize) -> Option<Vec<u8>> {
    let mut states = vec![0 as std::ffi::c_char; (hi - lo) / 0x4000];
    // SAFETY: mincore only reads the page tables and writes one byte per page into `states`.
    let ok = unsafe { mincore(lo as *const _, hi - lo, states.as_mut_ptr()) } == 0;
    ok.then(|| states.into_iter().map(|s| s as u8).collect())
}

/// A lifted thread's guest stack takes no memory until it is used (its deepest page is not in
/// RAM: the stack is mapped, not written), and the thread's exit unmaps it.
#[test]
fn a_guest_stack_takes_memory_only_where_used_and_exit_unmaps_it() {
    std::thread::spawn(|| {
        let teb = teb::current();
        // SAFETY: both fields are initialized and aligned in this thread's live TEB.
        let (limit, base) = unsafe {
            (
                teb.add(OFF_STACK_LIMIT).cast::<usize>().read(),
                teb.add(OFF_STACK_BASE).cast::<usize>().read(),
            )
        };
        assert_ne!(limit, 0);
        assert_eq!(limit % 0x4000, 0);
        assert_eq!(base - limit, 16 << 20);
        STACK_LIMIT.store(limit, Ordering::Relaxed);
        STACK_BASE.store(base, Ordering::Relaxed);
        assert!(mapped(limit, base), "the guest stack is mapped while the thread runs");
        let states = page_states(limit, base).expect("page states of the guest stack");
        assert_eq!(states[0] & 1, 0, "the deepest page of an unused stack is not in RAM");
    })
    .join()
    .unwrap();
    let (limit, base) = (STACK_LIMIT.load(Ordering::Relaxed), STACK_BASE.load(Ordering::Relaxed));
    assert!(!mapped(limit, base), "thread exit unmapped the guest stack");
}
