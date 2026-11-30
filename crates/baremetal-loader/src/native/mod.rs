//! The native macOS path: map a title's PE image into a macOS process with
//! no Windows loader and no Wine, bind its imports against `baremetal-hle`,
//! and run it.
//!
//! * [`image`] maps, relocates and protects an image (any macOS host);
//! * [`teb`], [`bridge`] and [`run`] run x86-64 title code under Rosetta, in
//!   an x86-64 macOS process: the TEB at `gs:`, static TLS, and the
//!   Windows-to-System V calling-convention bridge;
//! * [`bind`] fills an image's IAT through those bridges.
//!
//! `docs/native-host.md` explains the design and the interfaces other
//! components (the Metal backend, the recompiler) code against.

pub mod dll;
mod image;
pub mod seh;

pub use image::{NativeImage, TlsTemplate};

#[cfg(target_arch = "x86_64")]
mod bind;
#[cfg(target_arch = "x86_64")]
pub mod bridge;
#[cfg(target_arch = "x86_64")]
pub mod dump;
mod run;
#[cfg(target_arch = "aarch64")]
pub mod guest;
#[cfg(target_arch = "x86_64")]
pub mod pool_watch;
#[cfg(target_arch = "x86_64")]
pub mod pool_trace;
#[cfg(target_arch = "x86_64")]
pub mod lookup_exit;
pub mod teb;
pub mod threadctl;

#[cfg(target_arch = "x86_64")]
pub use bind::bind_imports;
#[cfg(target_arch = "x86_64")]
pub use bridge::{
    bridged_copy_of, bridged_table, call_win64, declare_direct, declare_win64, exit_title_thread,
    expose_object, host_callbacks, is_bridged, is_title_code, with_host_gs,
};
#[cfg(target_arch = "aarch64")]
pub use guest::{call_win64, exit_title_thread, is_title_code};

/// The arm64 host has no bridge frames to walk: callers of title code are not known.
#[cfg(target_arch = "aarch64")]
pub mod dump {
    pub(crate) use super::read_checked;

    pub fn caller_chain() -> Vec<usize> {
        Vec::new()
    }
}

/// A qword at `at`, if the kernel says it can be read.
pub(crate) fn read_checked(at: usize) -> Option<usize> {
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn mach_vm_read_overwrite(task: u32, address: u64, size: u64, data: u64, out: *mut u64) -> i32;
    }
    let (mut v, mut got) = (0usize, 0u64);
    // SAFETY: `v` is 8 writable bytes; the kernel checks the source.
    let r = unsafe { mach_vm_read_overwrite(mach_task_self_, at as u64, 8, &raw mut v as u64, &mut got) };
    (r == 0 && got == 8).then_some(v)
}

pub use run::{
    attach, attach_dll, disable_thread_calls, register_dll_thread_notices,
    register_thread_callbacks, run_entry, run_entry_with, spawn_title_thread,
    spawn_title_thread_with,
};

/// Tests that use process-wide title state take turns under this lock (#148). Every title thread
/// a test starts calls the thread callbacks of every image another test registered, and that test
/// may unmap the image or free what its callbacks write to. `run_entry` sets the write watch's
/// image range, which decides what the watch's tests count as a site.
#[cfg(test)]
pub(crate) fn title_state_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
