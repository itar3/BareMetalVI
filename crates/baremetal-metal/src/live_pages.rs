//! `HEAP_LIVE_RANGE`: memory part of which is another buffer's own pages.
//!
//! A queue's copy of a descriptor heap (`HEAP_COPIES`, see `gfx.rs`) is brought up to date at the
//! start of each of its submissions, so work behind a full queue reads the entries as the title wrote
//! them before it submitted. That is right for the entries the title writes once and keeps (a view
//! of a texture: the copies keep work from reading one written for later work, a texture not filled
//! yet, black for a frame), and wrong for its per-frame ring: the title rewrites those entries for
//! each frame's work, and the host mirrors some of them only while it prepares later submissions,
//! after the copy was brought up to date. A lamp whose light reads such an entry goes dark for a frame
//! (the lighting dips of 7 Dec). The ring's part of each copy is mapped to the heap's own pages, so it
//! is read as it is when the work runs, as without copies; the rest is copied.
//!
//! Metal reaches a buffer's memory through the pages mapped when it wrapped them
//! (`newBufferWithBytesNoCopy`), so the pages shared are chosen when the copy is made.

use std::ptr::NonNull;

use baremetal_backend::shared_pages::{whole_pages, PAGE};

const VM_FLAGS_ANYWHERE: i32 = 1;
const VM_FLAGS_OVERWRITE: i32 = 0x4000;
const VM_INHERIT_SHARE: u32 = 0;

unsafe extern "C" {
    fn mach_task_self() -> u32;
    fn mach_vm_allocate(task: u32, addr: *mut u64, size: u64, flags: i32) -> i32;
    fn mach_vm_deallocate(task: u32, addr: u64, size: u64) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn mach_vm_remap(
        target: u32,
        addr: *mut u64,
        size: u64,
        mask: u64,
        flags: i32,
        src_task: u32,
        src_addr: u64,
        copy: i32,
        cur: *mut i32,
        max: *mut i32,
        inherit: u32,
    ) -> i32;
}

/// A copy of a buffer's bytes whose [`Self::shared`] ranges are that buffer's own pages.
#[derive(Debug)]
pub struct SharedPages {
    /// Where it is mapped: on a page boundary.
    pub base: NonNull<u8>,
    /// The bytes mapped: the length rounded up to whole pages.
    pub size: usize,
    /// The byte ranges that are the buffer's own pages (sorted, disjoint, whole pages).
    pub shared: Vec<(usize, usize)>,
}

impl SharedPages {
    /// A copy of `master`'s `len` bytes whose `share` byte ranges, rounded inward to whole pages, are
    /// `master`'s own pages; the rest is copied now. None when no range covers a whole page, `master`
    /// is not on a page boundary or the kernel refuses: the caller makes a plain copy. Unmapped by
    /// [`free`].
    ///
    /// # Safety
    /// `master..master+len` is memory of this process, mapped at the call. The pages shared stay
    /// mapped here after `master`'s own mapping goes (the kernel keeps the memory while any mapping
    /// of it does).
    pub unsafe fn new(master: *const u8, len: usize, share: &[(usize, usize)]) -> Option<SharedPages> {
        let shared = whole_pages(share, len);
        if shared.is_empty() {
            return None;
        }
        if !(master as usize).is_multiple_of(PAGE) {
            tracing::warn!(at = format!("{master:p}"), len, "HEAP_LIVE_RANGE: a buffer not on a page boundary is copied whole");
            return None;
        }
        let size = len.next_multiple_of(PAGE);
        // SAFETY: Mach calls on this task's own memory: a new region, then pages of `master` (mapped,
        // by the caller's contract) mapped over parts of it; the copies stay inside both.
        unsafe {
            let task = mach_task_self();
            let mut at: u64 = 0;
            let r = mach_vm_allocate(task, &mut at, size as u64, VM_FLAGS_ANYWHERE);
            if r != 0 {
                tracing::warn!(r, size, "HEAP_LIVE_RANGE: no memory for a copy; a plain copy");
                return None;
            }
            for &(lo, hi) in &shared {
                let mut to = at + lo as u64;
                let (mut cur, mut max) = (0, 0);
                let r = mach_vm_remap(
                    task,
                    &mut to,
                    (hi - lo) as u64,
                    0,
                    VM_FLAGS_OVERWRITE,
                    task,
                    master as u64 + lo as u64,
                    0,
                    &mut cur,
                    &mut max,
                    VM_INHERIT_SHARE,
                );
                if r != 0 || to != at + lo as u64 {
                    tracing::warn!(r, lo, hi, "HEAP_LIVE_RANGE: pages not shared; a plain copy");
                    mach_vm_deallocate(task, at, size as u64);
                    return None;
                }
            }
            let base = at as *mut u8;
            let mut from = 0;
            for &(lo, hi) in shared.iter().chain(std::iter::once(&(len, len))) {
                if lo > from {
                    std::ptr::copy_nonoverlapping(master.add(from), base.add(from), lo - from);
                }
                from = from.max(hi);
            }
            Some(SharedPages { base: NonNull::new(base)?, size, shared })
        }
    }
}

/// Unmaps a region [`SharedPages::new`] made; the pages it shared stay their buffer's.
///
/// # Safety
/// `base..base+size` is such a region, and nothing reads it any more.
pub unsafe fn free(base: usize, size: usize) {
    // SAFETY: by the caller's contract.
    unsafe { mach_vm_deallocate(mach_task_self(), base as u64, size as u64) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pages of this process's own, page by page filled with their index.
    fn pages(n: usize) -> *mut u8 {
        let mut at: u64 = 0;
        // SAFETY: a new region of this task, written inside its bounds.
        unsafe {
            assert_eq!(mach_vm_allocate(mach_task_self(), &mut at, (n * PAGE) as u64, VM_FLAGS_ANYWHERE), 0);
            let p = at as *mut u8;
            for i in 0..n {
                std::ptr::write_bytes(p.add(i * PAGE), i as u8, PAGE);
            }
            p
        }
    }

    #[test]
    fn the_shared_pages_are_the_buffers_own_and_the_rest_a_copy() {
        let master = pages(6);
        // SAFETY: `master` is 6 pages of this process.
        let copy = unsafe { SharedPages::new(master, 6 * PAGE, &[(PAGE + 7, 4 * PAGE)]) }.expect("shared");
        assert_eq!(copy.shared, vec![(2 * PAGE, 4 * PAGE)], "rounded inward to whole pages");
        assert_eq!(copy.size, 6 * PAGE);
        let c = copy.base.as_ptr();
        // SAFETY: inside both regions.
        unsafe {
            for i in 0..6 {
                assert_eq!(*c.add(i * PAGE + 9), i as u8, "page {i} as it was");
            }
            *master.add(2 * PAGE + 100) = 0xa1;
            *master.add(PAGE + 100) = 0xb2;
            *c.add(3 * PAGE + 5) = 0xc3;
            assert_eq!(*c.add(2 * PAGE + 100), 0xa1, "a write to a shared page is read through the copy at once");
            assert_eq!(*c.add(PAGE + 100), 1, "a write to a page not shared is not");
            assert_eq!(*master.add(3 * PAGE + 5), 0xc3, "and the other way");
            free(copy.base.as_ptr() as usize, copy.size);
            assert_eq!(*master.add(2 * PAGE + 100), 0xa1, "the buffer keeps its pages");
            free(master as usize, 6 * PAGE);
        }
    }

    #[test]
    fn a_buffer_off_a_page_boundary_or_a_range_of_no_whole_page_is_not_shared() {
        let master = pages(4);
        // SAFETY: inside `master`'s 4 pages.
        unsafe {
            assert!(SharedPages::new(master.add(64), 3 * PAGE, &[(0, 3 * PAGE)]).is_none());
            assert!(SharedPages::new(master, 4 * PAGE, &[(10, PAGE + 10)]).is_none());
            free(master as usize, 4 * PAGE);
        }
    }
}
