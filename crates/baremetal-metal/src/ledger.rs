//! `BAREMETAL_TRACE_MEMORY`: a ledger of every Metal resource the host makes, by the site that made
//! it: how many are alive and their bytes, and how many were made since the last line.
//!
//! A resource counts as alive until Metal deallocates it, not until the host lets go: each one
//! carries an associated object (a block holding a guard) that the Objective-C runtime releases
//! when the resource is deallocated, and the guard's drop takes it off the ledger. So a resource
//! the host has let go of that unfinished command buffers still hold stays on the ledger, and
//! Metal's own `currentAllocatedSize` less the ledger's total is what no site here made (Metal's
//! internal allocations, or a site not hooked).
//!
//! Wraps of title memory (`newBufferWithBytesNoCopy`) take no new memory, but Metal counts their
//! length in `currentAllocatedSize`; they have their own sites so the two kinds stay apart.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};

/// Where a Metal resource was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    /// A texture for a title texture that is only sampled.
    TextureSampled,
    /// A render-target or unordered-access texture.
    TextureTarget,
    /// A depth-stencil texture.
    TextureDepth,
    /// A texture made over a buffer's memory: counted, with no bytes (Metal's `allocatedSize` for one
    /// is the whole buffer's, which the buffer's own site counts).
    TextureOverBuffer,
    /// The rectangular-clear texture.
    ClearTexture,
    /// A no-copy wrap of a title pool or pool window.
    PoolWrap,
    /// A no-copy wrap of title pages stitched into one span.
    SpanWrap,
    /// A no-copy wrap of a title alias range.
    AliasWrap,
    /// A no-copy wrap made by a probe.
    ProbeWrap,
    /// A host-memory buffer (`host_buffer`).
    HostBuffer,
    /// A descriptor heap's argument buffer.
    DescriptorHeap,
    /// A static sampler table.
    SamplerTable,
    /// A gate buffer (one a gated pass).
    Gate,
    /// A staging buffer for a private texture's copy.
    PrivateStaging,
    /// A scratch buffer for a copy between texture formats.
    CopyScratch,
    /// A readback buffer.
    Readback,
    /// Presentation buffers.
    Present,
    /// Small fixed buffers (statistics, counters).
    Small,
}

const SITES: [Site; 18] = [
    Site::TextureSampled,
    Site::TextureTarget,
    Site::TextureDepth,
    Site::TextureOverBuffer,
    Site::ClearTexture,
    Site::PoolWrap,
    Site::SpanWrap,
    Site::AliasWrap,
    Site::ProbeWrap,
    Site::HostBuffer,
    Site::DescriptorHeap,
    Site::SamplerTable,
    Site::Gate,
    Site::PrivateStaging,
    Site::CopyScratch,
    Site::Readback,
    Site::Present,
    Site::Small,
];

/// Alive (count, bytes) per site.
static LIVE: [[AtomicI64; 2]; 18] = [const { [const { AtomicI64::new(0) }; 2] }; 18];
/// Made since the last line (count, bytes) per site.
static MADE: [[AtomicU64; 2]; 18] = [const { [const { AtomicU64::new(0) }; 2] }; 18];

fn index(site: Site) -> usize {
    SITES.iter().position(|&s| s == site).expect("every site is listed")
}

/// Whether the ledger runs (`BAREMETAL_TRACE_MEMORY` set). The first call starts [`monitor`].
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("BAREMETAL_TRACE_MEMORY").is_some();
        if on {
            let _ = std::thread::Builder::new().name("memory monitor".into()).spawn(monitor);
        }
        on
    })
}

/// Once a second, on its own thread (a stalled title stops syncing; this does not): what is alive
/// per site, Metal's `currentAllocatedSize` and what is not on the ledger, the process footprint
/// and its compressed part, and malloc in use. Cheap reads only (counters, `task_info`, `mstats`).
fn monitor() {
    let device = objc2_metal::MTLCreateSystemDefaultDevice();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let allocated = device.as_ref().map_or(0, |d| objc2_metal::MTLDevice::currentAllocatedSize(&**d) as u64);
        let mut sites = Vec::new();
        for (i, site) in SITES.iter().enumerate() {
            let b = LIVE[i][1].load(Relaxed);
            if b >> 20 != 0 {
                sites.push(format!("{site:?} {}", b >> 20));
            }
        }
        let (total, wrapped) = live_bytes();
        let (footprint, compressed) = footprint();
        #[repr(C)]
        struct Mstats {
            bytes_total: usize,
            chunks_used: usize,
            bytes_used: usize,
            chunks_free: usize,
            bytes_free: usize,
        }
        unsafe extern "C" {
            fn mstats() -> Mstats;
        }
        // SAFETY: reads malloc's own counters of every zone.
        let malloc = unsafe { mstats() };
        tracing::info!(
            "memory each second: footprint {} MiB (compressed or swapped {}), malloc {} MiB; Metal allocated {} MiB, ledger new {} wraps {} not on it {} MiB; alive MiB: {}",
            footprint >> 20,
            compressed >> 20,
            malloc.bytes_used >> 20,
            allocated >> 20,
            (total - wrapped) >> 20,
            wrapped >> 20,
            (allocated as i64 - total) >> 20,
            sites.join(", ")
        );
    }
}

/// The process footprint and its compressed or swapped part (`TASK_VM_INFO`), in bytes.
fn footprint() -> (u64, u64) {
    const TASK_VM_INFO: u32 = 22;
    // SAFETY: returns the caller's own task port.
    #[allow(deprecated, reason = "the process's own task port without adding a dependency")]
    let task = unsafe { libc::mach_task_self() };
    let mut info = [0u64; 64];
    let mut count = 128u32;
    // SAFETY: a local buffer of `count` 32-bit words for `TASK_VM_INFO`.
    let kr = unsafe { libc::task_info(task, TASK_VM_INFO, info.as_mut_ptr().cast(), &mut count) };
    if kr != libc::KERN_SUCCESS || count < 38 {
        return (0, 0);
    }
    (info[18], info[15])
}

/// Takes a resource off the ledger when the runtime releases it with the resource.
struct Guard {
    site: usize,
    bytes: i64,
}

impl Drop for Guard {
    fn drop(&mut self) {
        LIVE[self.site][0].fetch_sub(1, Relaxed);
        LIVE[self.site][1].fetch_sub(self.bytes, Relaxed);
    }
}

#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    fn objc_setAssociatedObject(object: *mut std::ffi::c_void, key: *const std::ffi::c_void, value: *mut std::ffi::c_void, policy: usize);
}

/// The associated-object key (its address).
static KEY: u8 = 0;
/// `OBJC_ASSOCIATION_RETAIN_NONATOMIC`.
const RETAIN_NONATOMIC: usize = 1;

/// Puts the Metal object `object` (any Objective-C object: a texture, a buffer) on the ledger under
/// `site` with `bytes`, until it is deallocated. Nothing unless the ledger runs.
pub fn track<T: objc2::Message + ?Sized>(object: &T, site: Site, bytes: u64) {
    if on() {
        record(object, site, bytes);
    }
}

/// [`track`] whether or not the ledger runs.
fn record<T: objc2::Message + ?Sized>(object: &T, site: Site, bytes: u64) {
    let i = index(site);
    let bytes = bytes as i64;
    LIVE[i][0].fetch_add(1, Relaxed);
    LIVE[i][1].fetch_add(bytes, Relaxed);
    MADE[i][0].fetch_add(1, Relaxed);
    MADE[i][1].fetch_add(bytes as u64, Relaxed);
    let guard = Guard { site: i, bytes };
    let block = block2::RcBlock::new(move || {
        let _ = &guard;
    });
    // SAFETY: `object` is a live Objective-C object; the runtime retains the block with it and
    // releases it when the object is deallocated (the guard's drop then runs, on that thread: the
    // counters are atomic). The block is an Objective-C object.
    unsafe {
        objc_setAssociatedObject(
            (object as *const T).cast_mut().cast(),
            (&raw const KEY).cast(),
            block2::RcBlock::as_ptr(&block).cast(),
            RETAIN_NONATOMIC,
        );
    }
}

/// `BAREMETAL_TRACE_SIMULATE_IGNORED=<seconds>` (LOCAL DIAG, memory analysis M3): from that many
/// seconds after start, every title submission fails as Metal fails them once it ignores a process
/// for its GPU errors (`kIOGPUCommandBufferCallbackErrorSubmissionsIgnored`): an empty command
/// buffer is committed in its place and its completion pays what it owed from the CPU. Nothing
/// hangs; the host and the title go on as they do in that state, for the ledger to watch.
pub fn simulate_ignored() -> bool {
    static AFTER: OnceLock<Option<f64>> = OnceLock::new();
    AFTER
        .get_or_init(|| std::env::var("BAREMETAL_TRACE_SIMULATE_IGNORED").ok().and_then(|v| v.trim().parse::<f64>().ok()))
        .is_some_and(|after| crate::metal::since_start() >= after)
}

/// Alive bytes on the ledger, and of them the wraps of title memory (no new memory).
pub fn live_bytes() -> (i64, i64) {
    let wraps = [Site::PoolWrap, Site::SpanWrap, Site::AliasWrap, Site::ProbeWrap, Site::TextureOverBuffer];
    let mut total = 0;
    let mut wrapped = 0;
    for (i, site) in SITES.iter().enumerate() {
        let b = LIVE[i][1].load(Relaxed);
        total += b;
        if wraps.contains(site) {
            wrapped += b;
        }
    }
    (total, wrapped)
}

/// One line: per site with anything alive or made, alive count and MiB, and made since the last
/// line (count, MiB); then the totals against Metal's `currentAllocatedSize` (`allocated`).
pub fn report(allocated: u64) -> String {
    let mut parts = Vec::new();
    for (i, site) in SITES.iter().enumerate() {
        let (n, b) = (LIVE[i][0].load(Relaxed), LIVE[i][1].load(Relaxed));
        let (mn, mb) = (MADE[i][0].swap(0, Relaxed), MADE[i][1].swap(0, Relaxed));
        if n != 0 || mn != 0 {
            parts.push(format!("{site:?} {n} ({} MiB; made {mn}, {} MiB)", b >> 20, mb >> 20));
        }
    }
    let (total, wrapped) = live_bytes();
    format!(
        "{}; ledger {} MiB alive ({} MiB of it wraps of title memory, {} MiB new memory); Metal allocated {} MiB, not on the ledger {} MiB",
        parts.join(", "),
        total >> 20,
        wrapped >> 20,
        (total - wrapped) >> 20,
        allocated >> 20,
        (allocated as i64 - total) >> 20
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_metal::{MTLDevice, MTLResourceOptions};

    /// A buffer on the ledger leaves it when Metal deallocates it (the associated guard runs), not
    /// before: alive bytes go up by its length and back down once the last reference goes.
    #[test]
    fn a_resource_leaves_the_ledger_when_metal_deallocates_it() {
        let Some(dev) = objc2_metal::MTLCreateSystemDefaultDevice() else { return };
        let i = index(Site::Readback);
        let before = (LIVE[i][0].load(Relaxed), LIVE[i][1].load(Relaxed));
        let buf = dev.newBufferWithLength_options(65536, MTLResourceOptions::StorageModeShared).expect("a buffer");
        record(&*buf, Site::Readback, 65536);
        let held = buf.clone();
        drop(buf);
        assert_eq!((LIVE[i][0].load(Relaxed), LIVE[i][1].load(Relaxed)), (before.0 + 1, before.1 + 65536), "still referenced: on the ledger");
        drop(held);
        assert_eq!((LIVE[i][0].load(Relaxed), LIVE[i][1].load(Relaxed)), before, "deallocated: off the ledger");
    }
}
