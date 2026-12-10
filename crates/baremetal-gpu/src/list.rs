//! Command allocators and command lists.
//!
//! The title's inlined code writes packets into a list only while its put
//! pointer is below a limit, and calls the list's method otherwise. Our
//! lists keep the pointer and every limit at zero, so every command reaches
//! the table as a call.
//!
//! Each list records onto a host command list as its methods are called
//! (decision 0007); draw state lives in `crate::draw`. Methods not
//! written yet log once with their caller, so a run lists what to do next.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::mem::offset_of;

use crate::object::{
    self, ALLOCATOR, E_INVALIDARG, HRESULT, Iid, LIST, Object, S_OK, Table, This, guid,
};
use crate::queue::Written;
use crate::resource::PAGEABLE_IIDS;

const ALLOCATOR_IIDS: [Iid; 4] = [
    guid(
        0x6102dee4,
        0xaf59,
        0x4b09,
        [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// The list interfaces up to `ID3D12GraphicsCommandList6` (the table has
/// all their slots): those whose ids are the same as on PC, the console's
/// own List5 and List6 (the title asks for List6), then the
/// device child's.
const LIST_IIDS: [Iid; 10] = [
    guid(
        0x7116d91c,
        0xe7e4,
        0x47ce,
        [0xb8, 0xc6, 0xec, 0x81, 0x68, 0xf4, 0x37, 0xe5],
    ),
    guid(
        0x5b160d0f,
        0xac1b,
        0x4185,
        [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
    ),
    guid(
        0x553103fb,
        0x1fe7,
        0x4557,
        [0xbb, 0x38, 0x94, 0x6d, 0x7d, 0x0e, 0x7c, 0xa7],
    ),
    guid(
        0x38c3e585,
        0xff17,
        0x412c,
        [0x91, 0x50, 0x4f, 0xc6, 0xf9, 0xd7, 0x2a, 0x28],
    ),
    guid(
        0x6fda83a7,
        0xb84c,
        0x4e38,
        [0x9a, 0xc8, 0xc7, 0xbd, 0x22, 0x01, 0x6b, 0x3d],
    ),
    guid(
        0x8754318e,
        0xd3a9,
        0x4541,
        [0x98, 0xcf, 0x64, 0x5b, 0x50, 0xdc, 0x48, 0x74],
    ),
    guid(
        0x55050859,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    guid(
        0xc3827890,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Allocator {
    object: Object,
    kind: u32,
}

/// The layout the title's inlined code reads.
#[repr(C)]
struct List {
    object: Object,
    kind: u32,
    /// The put pointer, then the plain, draw, API and unbiased API limits:
    /// all zero, so every inline check fails.
    put: [u64; 5],
    reserved: [u32; 64],
    /// State the inline code keeps for building packets; unused by us. At 0x140 four bytes of
    /// flags (shader memory dirty, wave32 pipeline, last draw indexed, predication used), then
    /// the root packet headers of each root parameter for graphics (0x144) and compute (0x344),
    /// then a copy of the bound pipeline's 32-byte packet (0x544), whose second word (0x548)
    /// says whether it uses the hardware GS or HS stage: what the title's state flush
    /// (title+0x32786) writes and tests.
    cpu_state: [u8; 4],
    graphics_root_headers: [u32; 128],
    compute_root_headers: [u32; 128],
    pipeline_shadow: [u32; 8],
    /// Room past the console's fields, which end at 0x564 in the kit we read; kept so that a
    /// later layout's additions do not reach our fields.
    newer: [u32; 256],
    /// Ours, after the console layout: memory handed out by
    /// [`allocate_upload`], kept until the list is reset; the host list the
    /// calls record into (decision 0007), and the draw state the title set.
    uploads: std::sync::Mutex<Vec<Upload>>,
    /// The command allocator the list records with: its upload memory is freed with that
    /// allocator's reset ([`give_to_allocator`]).
    #[cfg(not(windows))]
    allocator: std::sync::atomic::AtomicUsize,
    /// The host lists the calls record into, in order: one, and one more
    /// for every wait the title records after commands ([`wait`]). Shared
    /// with the queues that hold them until their waits hold
    /// (`crate::hold`), so they outlive a list the title releases first.
    #[cfg(windows)]
    hosts: std::sync::Mutex<Vec<std::sync::Arc<crate::host::HostList>>>,
    /// Which of them the calls record into.
    #[cfg(windows)]
    segment: std::sync::atomic::AtomicUsize,
    #[cfg(windows)]
    state: std::sync::Mutex<crate::draw::State>,
    /// The native host's recording of this list (macOS); taken after the host's lock.
    #[cfg(target_os = "macos")]
    native: std::sync::Mutex<crate::native::glue::MetalList>,
}
const _: () = assert!(offset_of!(List, put) == 0x18);

/// A title list's recording on the native host.
#[cfg(target_os = "macos")]
pub(crate) fn native<'a>(this: This) -> &'a std::sync::Mutex<crate::native::glue::MetalList> {
    // SAFETY: the title passes one of our lists.
    unsafe { &(*this.cast::<List>()).native }
}
const _: () = assert!(offset_of!(List, pipeline_shadow) == 0x544);

/// Runs `f` with the host list and draw state of a title list, if there
/// is a host GPU.
#[cfg(windows)]
pub(crate) fn with_state(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    let Some(list) = host_list(this) else { return };
    // SAFETY: the title passes one of our lists.
    let state = unsafe { &(*this.cast::<List>()).state };
    f(list, &mut state.lock().unwrap_or_else(|e| e.into_inner()));
}

/// The host list a title list's calls record into (its current segment),
/// if there is a host GPU.
#[cfg(windows)]
pub(crate) fn host_list<'a>(this: This) -> Option<&'a crate::host::HostList> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes one of our lists.
    let list = unsafe { &*this.cast::<List>() };
    let k = list.segment.load(std::sync::atomic::Ordering::Relaxed);
    let hosts = list.hosts.lock().unwrap_or_else(|e| e.into_inner());
    let current: *const crate::host::HostList = std::sync::Arc::as_ptr(hosts.get(k)?);
    // SAFETY: the list holds this host list until it is reset or released
    // (an `Arc` does not move it), and the title records into a list from
    // one thread at a time.
    Some(unsafe { &*current })
}

/// A title list's host lists, in order: what a submission of it runs.
#[cfg(windows)]
pub(crate) fn segments(this: This) -> Vec<std::sync::Arc<crate::host::HostList>> {
    if this.is_null() {
        return Vec::new();
    }
    // SAFETY: the title passes one of our lists.
    let list = unsafe { &*this.cast::<List>() };
    let k = list.segment.load(std::sync::atomic::Ordering::Relaxed);
    let hosts = list.hosts.lock().unwrap_or_else(|e| e.into_inner());
    hosts.iter().take(k + 1).cloned().collect()
}

/// Waits recorded after commands: the title list goes on in a new host
/// list, which runs once the wait holds.
static CUTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Lists reset or released while a queue still held some of their host
/// lists: D3D12 lets a list be reset as soon as it is submitted (the
/// title does, 0-21 times a world frame).
static EARLY_RESETS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Cuts and early resets since the last call (the frame line).
pub(crate) fn take_cuts() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (CUTS.swap(0, Relaxed), EARLY_RESETS.swap(0, Relaxed))
}

/// `Wait32BitValueX(address, comparison, reference, mask, flags)` and
/// `Wait64BitValueX(address, comparison, reference, flags)`: the GPU waits
/// until the value compares true. Recorded at the start of the current host
/// list, or, after commands, at the start of a new one the rest of the
/// title list records into (the queue runs each once its waits hold,
/// `crate::hold`); bottom-of-pipe writes recorded before it land when the
/// part before it has run.
extern "system" fn wait32(this: This, address: u64, comparison: u32, reference: u32, mask: u32, _flags: u32) {
    wait(this, crate::hold::ValueWait { address, bytes: 4, comparison, reference: u64::from(reference), mask: u64::from(mask) });
}
pub(crate) extern "system" fn wait64(this: This, address: u64, comparison: u32, reference: u64, _flags: u32) {
    wait(this, crate::hold::ValueWait { address, bytes: 8, comparison, reference, mask: u64::MAX });
}

fn wait(this: This, wait: crate::hold::ValueWait) {
    #[cfg(windows)]
    {
        let Some(current) = host_list(this) else { return };
        if !current.is_empty() {
            let Some(next) = next_segment(this) else { return };
            CUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            current.close();
            // SAFETY: the title passes one of our lists.
            let list = unsafe { &*this.cast::<List>() };
            list.state.lock().unwrap_or_else(|e| e.into_inner()).cut(next);
            next.defer_wait(wait);
            return;
        }
        current.defer_wait(wait);
    }
    #[cfg(target_os = "macos")]
    crate::native::glue::wait_value(
        this,
        crate::native::title::Wait {
            address: wait.address,
            bytes: wait.bytes,
            comparison: wait.comparison,
            reference: wait.reference,
            mask: wait.mask,
        },
    );
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (this, wait);
}

/// Moves a title list's recording on to its next host list (made, or one
/// it held since an earlier recording, reset then): that host list.
#[cfg(windows)]
fn next_segment<'a>(this: This) -> Option<&'a crate::host::HostList> {
    // SAFETY: the title passes one of our lists.
    let list = unsafe { &*this.cast::<List>() };
    let k = list.segment.load(std::sync::atomic::Ordering::Relaxed) + 1;
    let mut hosts = list.hosts.lock().unwrap_or_else(|e| e.into_inner());
    if hosts.len() <= k {
        let made = crate::host::host()?.new_list().ok()?;
        hosts.push(std::sync::Arc::new(made));
    }
    list.segment.store(k, std::sync::atomic::Ordering::Relaxed);
    let next: *const crate::host::HostList = std::sync::Arc::as_ptr(&hosts[k]);
    drop(hosts);
    // SAFETY: as in `host_list`.
    Some(unsafe { &*next })
}

/// After the title list's last submission: its host lists start again,
/// and a host list a queue still holds (`crate::hold`) is left to the
/// queue and replaced. The last one left so, which should keep what the
/// title list owned.
#[cfg(windows)]
fn restart(this: This) -> Option<std::sync::Arc<crate::host::HostList>> {
    // SAFETY: the title passes one of our lists.
    let list = unsafe { &*this.cast::<List>() };
    let used = list.segment.swap(0, std::sync::atomic::Ordering::Relaxed);
    let mut hosts = list.hosts.lock().unwrap_or_else(|e| e.into_inner());
    let mut left = None;
    for (k, h) in hosts.iter_mut().enumerate() {
        if std::sync::Arc::strong_count(h) > 1 {
            EARLY_RESETS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tracing::debug!(segment = k, "a list reset while a queue still holds part of it: that part keeps its own host list");
            let spare = SPARE.lock().unwrap_or_else(|e| e.into_inner()).pop();
            match spare.map(Ok).or_else(|| crate::host::host().map(|host| host.new_list())) {
                Some(Ok(fresh)) => left = Some(std::mem::replace(h, std::sync::Arc::new(fresh))),
                _ => continue,
            }
        } else if k <= used {
            h.reset();
        }
    }
    left
}

/// Host lists [`restart`] left to a queue, back once they ran: the next
/// ones it hands out (a host list and its allocators are not free to make;
/// The title resets up to 21 lists a frame while they are held).
#[cfg(windows)]
static SPARE: std::sync::Mutex<Vec<crate::host::HostList>> = std::sync::Mutex::new(Vec::new());

/// A host list a queue has run: one no title list holds any more is reset
/// and kept for [`restart`].
#[cfg(windows)]
pub(crate) fn recycle(list: std::sync::Arc<crate::host::HostList>) {
    const KEPT: usize = 64;
    if let Ok(list) = std::sync::Arc::try_unwrap(list) {
        list.reset();
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        if spare.len() < KEPT {
            spare.push(list);
        }
    }
}

/// What a title list owned that the host list a queue still holds, if any,
/// may read: its upload memory (list 0x4a0) and its draw state's dynamic
/// descriptor slots and title-memory page table. Freed once that host list
/// (the list's last held one, so the last to run) is gone.
#[cfg(windows)]
fn leave(to: Option<std::sync::Arc<crate::host::HostList>>, uploads: Vec<Upload>, state: crate::draw::State) {
    struct Kept(#[allow(dead_code)] Vec<Upload>, #[allow(dead_code)] crate::draw::State);
    // SAFETY: only dropped, with the host list, after it has run.
    unsafe impl Send for Kept {}
    if let Some(held) = to {
        let kept = Kept(uploads, state);
        held.defer_after(move || {
            let _ = &kept;
        });
    }
}

/// Upload memory (list 0x4a0) of lists reset or released, by the command allocator they recorded
/// with: freed at that allocator's reset or release, as D3D12 frees a list's memory, which the
/// title does only once the GPU has run what was recorded (the work may still be held for a fence
/// or running at the list's own reset; Windows keeps it with the host list that runs it, [`leave`]).
#[cfg(not(windows))]
static GIVEN: std::sync::Mutex<Vec<(usize, Vec<Upload>)>> = std::sync::Mutex::new(Vec::new());

#[cfg(not(windows))]
fn give_to_allocator(allocator: usize, uploads: Vec<Upload>) {
    if uploads.is_empty() {
        return;
    }
    let mut given = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    match given.iter_mut().find(|(a, _)| *a == allocator) {
        Some((_, kept)) => kept.extend(uploads),
        None => given.push((allocator, uploads)),
    }
}

/// Frees the upload memory given to `allocator` ([`give_to_allocator`]).
#[cfg(not(windows))]
fn allocator_frees(allocator: usize) {
    let freed = {
        let mut given = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
        given.iter().position(|(a, _)| *a == allocator).map(|i| given.swap_remove(i))
    };
    drop(freed);
}

pub(crate) extern "system" fn create_allocator(
    _: This,
    kind: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let allocator = Box::new(Allocator {
        object: Object::new(&ALLOCATOR_FUNCTIONS),
        kind,
    });
    object::hand_out(ALLOCATOR, allocator, iid, &ALLOCATOR_IIDS, out)
}

/// Lists start open, as in D3D12.
pub(crate) extern "system" fn create_list(
    _: This,
    _nodes: u32,
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    new_list(kind, allocator, pipeline, iid, out)
}

/// The console's list creation: type, flags, node mask and barrier batch
/// size in a description.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ListDesc {
    kind: u32,
    flags: u32,
    nodes: u32,
    barrier_batch: u32,
}

pub(crate) extern "system" fn create_list_x(
    _: This,
    desc: *const ListDesc,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "console command list");
    new_list(desc.kind, allocator, pipeline, iid, out)
}

fn new_list(
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    new_list_as(crate::device::newer(), kind, allocator, pipeline, iid, out)
}

/// A list with the older titles' layout, or the newer ones'.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn test_list(newer: bool, pipeline: This) -> This {
    let mut allocator = std::ptr::null();
    assert_eq!(
        create_allocator(std::ptr::null(), 2, &ALLOCATOR_IIDS[0], &mut allocator),
        S_OK
    );
    let mut list = std::ptr::null();
    assert_eq!(
        new_list_as(newer, 2, allocator, pipeline, &LIST_IIDS[0], &mut list),
        S_OK
    );
    list
}

fn new_list_as(
    newer: bool,
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    tracing::debug!(kind, "command list");
    let list = Box::new(List {
        object: if newer {
            Object::new(&NEWER_LIST_FUNCTIONS)
        } else {
            Object::new(&LIST_FUNCTIONS)
        },
        kind,
        put: [0; 5],
        reserved: [0; 64],
        cpu_state: [0; 4],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        newer: [0; 256],
        uploads: Default::default(),
        #[cfg(not(windows))]
        allocator: std::sync::atomic::AtomicUsize::new(allocator as usize),
        #[cfg(target_os = "macos")]
        native: Default::default(),
        #[cfg(windows)]
        hosts: std::sync::Mutex::new(
            crate::host::host()
                .and_then(|h| match h.new_list() {
                    Ok(list) => Some(std::sync::Arc::new(list)),
                    Err(e) => {
                        tracing::warn!(error = %e, "no host command list");
                        None
                    }
                })
                .into_iter()
                .collect(),
        ),
        #[cfg(windows)]
        segment: Default::default(),
        #[cfg(windows)]
        state: {
            let mut state = crate::draw::State::default();
            state.set_pipeline(pipeline);
            std::sync::Mutex::new(state)
        },
    });
    let hr = object::hand_out(LIST, list, iid, &LIST_IIDS, out);
    if hr == S_OK {
        crate::pipeline::bound(pipeline);
        #[cfg(target_os = "macos")]
        {
            // SAFETY: handed out just now.
            let made = unsafe { *out };
            crate::native::glue::set_pipeline(made, pipeline);
        }
    }
    hr
}

extern "system" fn allocator_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &ALLOCATOR_IIDS).then_some(this);
    object::answer(ALLOCATOR, iid, found, out)
}
extern "system" fn allocator_release(this: This) -> u32 {
    object::release_boxed_with::<Allocator>(this, |_| {
        #[cfg(not(windows))]
        allocator_frees(this as usize);
    })
}
/// Commands are recorded elsewhere; what lists recorded with it handed out (upload memory) goes.
extern "system" fn allocator_reset(this: This) -> HRESULT {
    #[cfg(not(windows))]
    allocator_frees(this as usize);
    #[cfg(windows)]
    let _ = this;
    S_OK
}

#[cfg(all(test, target_os = "macos"))]
pub(crate) fn new_for_native_test() -> This {
    let mut out = std::ptr::null();
    assert_eq!(new_list_as(false, 0, 1usize as This, std::ptr::null(), &LIST_IIDS[0], &mut out), S_OK);
    out
}

#[cfg(all(test, target_os = "macos"))]
pub(crate) fn free_for_native_test(this: This) {
    let _ = list_release(this);
}

extern "system" fn list_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(LIST, iid, object::is(iid, &LIST_IIDS).then_some(this), out)
}
extern "system" fn list_release(this: This) -> u32 {
    object::release_boxed_with::<List>(this, |list| {
        // A queue may still hold some of its host lists; they are its own, and
        // the last of them takes what the list owned.
        #[cfg(windows)]
        {
            let held = list.hosts.lock().unwrap_or_else(|e| e.into_inner()).iter().rfind(|h| std::sync::Arc::strong_count(h) > 1).cloned();
            if held.is_some() {
                EARLY_RESETS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tracing::debug!("a list released while a queue still holds part of it: that part runs on its own");
                let uploads = std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()));
                let state = std::mem::take(&mut *list.state.lock().unwrap_or_else(|e| e.into_inner()));
                leave(held, uploads, state);
            }
        }
        #[cfg(not(windows))]
        {
            let uploads = std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()));
            give_to_allocator(list.allocator.load(std::sync::atomic::Ordering::Relaxed), uploads);
        }
        // Its recording holds `Rc`s of the native host: dropped under the host's lock.
        // Uploads were moved out above so `Upload::drop` never runs under `TITLE`.
        #[cfg(target_os = "macos")]
        crate::native::glue::locked(|| {
            let recording = std::mem::take(&mut *list.native.lock().unwrap_or_else(|e| e.into_inner()));
            drop(recording);
        });
    })
}
extern "system" fn list_type(this: This) -> u32 {
    // SAFETY: `this` is one of our lists.
    unsafe { (*this.cast::<List>()).kind }
}
extern "system" fn close(this: This) -> HRESULT {
    #[cfg(windows)]
    if let Some(host) = host_list(this) {
        host.close();
    }
    S_OK
}
extern "system" fn reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // A queue may still hold what the list recorded (`restart`, `leave`).
    // SAFETY: the title passes one of our lists.
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    let uploads = std::mem::take(&mut *uploads.lock().unwrap_or_else(|e| e.into_inner()));
    #[cfg(windows)]
    {
        let held = restart(this);
        // SAFETY: the title passes one of our lists.
        let mut state = unsafe { &(*this.cast::<List>()).state }.lock().unwrap_or_else(|e| e.into_inner());
        let old = std::mem::take(&mut *state);
        state.reset(pipeline);
        drop(state);
        leave(held, uploads, old);
    }
    #[cfg(not(windows))]
    {
        // SAFETY: the title passes one of our lists.
        let list = unsafe { &*this.cast::<List>() };
        let recorded_with = list.allocator.swap(allocator as usize, std::sync::atomic::Ordering::Relaxed);
        give_to_allocator(recorded_with, uploads);
    }
    crate::pipeline::bound(pipeline);
    #[cfg(target_os = "macos")]
    {
        crate::native::glue::reset_list(this);
        crate::native::glue::set_pipeline(this, pipeline);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = this;
    S_OK
}

/// A resource barrier as titles pass it: type, flags, then a resource and
/// either a subresource and two states (transition) or a second resource
/// (aliasing). The same layout as the host's.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Barrier {
    kind: u32,
    flags: u32,
    first: This,
    second: u64,
    last: u64,
}

/// The barrier on host resources, or `None` if it names a resource the host
/// GPU does not have (buffers so far).
#[cfg(windows)]
fn host_barrier(list: &crate::host::HostList, b: &Barrier) -> Option<Barrier> {
    use windows::core::Interface;
    let host = |r: This| crate::resource::host_resource(r).map(|h| h.as_raw().cast_const().cast());
    match b.kind {
        0 => {
            // A split barrier's first half: its second half transitions.
            const BEGIN_ONLY: u32 = 1;
            if b.flags & BEGIN_ONLY != 0 {
                return None;
            }
            // shortcut: whole resources, from the state the list tracked
            // (`HostList::transition`); subresources are not told apart.
            let wanted = crate::host::texture_state(b.last as u32);
            let (texture, before) = list.transition(b.first, wanted)?;
            Some(Barrier {
                kind: 0,
                flags: 0,
                first: texture.as_raw().cast_const().cast(),
                second: 0xffff_ffff | (u64::from(before) << 32),
                last: u64::from(crate::host::legal_state(&texture, wanted)),
            })
        }
        1 => Some(Barrier {
            first: if b.first.is_null() {
                b.first
            } else {
                host(b.first)?
            },
            second: if b.second == 0 {
                0
            } else {
                host(b.second as This)? as u64
            },
            ..*b
        }),
        2 => Some(Barrier {
            first: if b.first.is_null() {
                b.first
            } else {
                host(b.first)?
            },
            ..*b
        }),
        _ => None,
    }
}

/// An unordered access barrier on every resource: earlier shader writes
/// finish before later work reads or writes.
const UAV_BARRIER: Barrier = Barrier {
    kind: 2,
    flags: 0,
    first: std::ptr::null(),
    second: 0,
    last: 0,
};

#[cfg(target_os = "macos")]
fn native_barrier_orders(b: &Barrier, elide_read_only: bool) -> bool {
    const BEGIN_ONLY: u32 = 1;
    // D3D12_RESOURCE_STATES: vertex/constant, index, depth, shader resource,
    // indirect argument, copy source and resolve source.
    const READ_ONLY: u32 = 0x1 | 0x2 | 0x20 | 0x40 | 0x80 | 0x200 | 0x800 | 0x2000;
    if b.kind != 0 {
        return true;
    }
    if b.flags & BEGIN_ONLY != 0 {
        return false;
    }
    let read_only = |state: u32| state != 0 && state & !READ_ONLY == 0;
    !elide_read_only || b.flags != 0 || !read_only((b.second >> 32) as u32) || !read_only(b.last as u32)
}

/// Returns the console's barrier "actions" (none).
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    #[cfg(target_os = "macos")]
    if count > 0 && !barriers.is_null() {
        static ELIDE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let elide = *ELIDE.get_or_init(|| baremetal_core::switches::BARRIER_LEGACY_READ_ONLY.on());
        // SAFETY: the title passes `count` barriers.
        let slice = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        let kept = slice.iter().any(|b| native_barrier_orders(b, elide));
        if crate::native::pass_on() {
            crate::native::glue::pass_note_barrier(this, &describe_barriers(slice, kept));
        }
        if kept {
            crate::native::glue::barrier(this);
        }
    }
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && !barriers.is_null()
    {
        // SAFETY: the title passes `count` barriers.
        let barriers = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("barrier kinds {:?}", barriers.iter().map(|b| b.kind).collect::<Vec<_>>()));
        let mut host: Vec<Barrier> = barriers
            .iter()
            .filter_map(|b| host_barrier(list, b))
            .collect();
        // Buffers have host copies, not resources the barrier can name:
        // a barrier on one waits for every shader write before it.
        if barriers.iter().any(|b| {
            b.kind != 1 && !b.first.is_null() && crate::resource::buffer_bytes(b.first).is_some()
        }) {
            host.push(UAV_BARRIER);
        }
        if !host.is_empty() {
            use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
            const _: () = assert!(size_of::<Barrier>() == size_of::<D3D12_RESOURCE_BARRIER>());
            // SAFETY: the same layout; borrowed resource pointers, never
            // released through this slice.
            let host = unsafe {
                std::slice::from_raw_parts(
                    host.as_ptr().cast::<D3D12_RESOURCE_BARRIER>(),
                    host.len(),
                )
            };
            // SAFETY: an open list and live resources.
            unsafe { list.list.ResourceBarrier(host) };
        }
    }
    0
}

/// `ResourceBarrier` as the pass trace writes it: each barrier's kind (`t` transition with its
/// states, `alias`, `uav`), flags and resource (0 for all), and whether the host orders on it.
#[cfg(target_os = "macos")]
fn describe_barriers(barriers: &[Barrier], kept: bool) -> String {
    let each: Vec<String> = barriers
        .iter()
        .map(|b| {
            let what = match b.kind {
                0 => format!("t{:#x}>{:#x}", b.second >> 32, b.last as u32),
                1 => "alias".into(),
                2 => "uav".into(),
                k => format!("k{k}"),
            };
            format!("{what}:f{}:{:#x}", b.flags, b.first as usize)
        })
        .collect();
    format!("api=ResourceBarrier kept={kept} b=[{}]", each.join(" "))
}

/// Moves a title texture's host copy to `state` in the list, if needed.
#[cfg(windows)]
pub(crate) fn ensure_state(list: &crate::host::HostList, resource: This, state: u32) {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES as State;
    if let Some((texture, before)) = list.transition(resource, state) {
        let state = crate::host::legal_state(&texture, state);
        let barrier = crate::host::transition(&texture, State(before as i32), State(state as i32));
        // SAFETY: an open list and a live texture.
        unsafe { list.list.ResourceBarrier(&[barrier]) };
    }
}

#[cfg(windows)]
const COPY_DEST: u32 = 0x400;
#[cfg(windows)]
const COPY_SOURCE: u32 = 0x800;

/// `len` bytes at `offset` of a title buffer, if they are inside it.
#[cfg(windows)]
fn buffer_range(buffer: This, offset: u64, len: u64) -> Option<*mut u8> {
    let (data, size) = crate::resource::buffer_bytes(buffer)?;
    let end = offset.checked_add(len)?;
    if end > size {
        tracing::warn!(offset, len, size, "copy outside its buffer");
        return None;
    }
    // SAFETY: inside the buffer, checked above.
    Some(unsafe { data.add(offset as usize) })
}

/// Buffer to buffer: both are host memory, copied at submission.
extern "system" fn copy_buffer_region(
    this: This,
    dst: This,
    dst_offset: u64,
    src: This,
    src_offset: u64,
    len: u64,
) {
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && let Some(to) = buffer_range(dst, dst_offset, len)
        && let Some(from) = buffer_range(src, src_offset, len)
    {
        list.defer_copy(to, from, len as usize);
    }
    #[cfg(target_os = "macos")]
    crate::native::glue::copy_buffer(this, (dst, dst_offset), (src, src_offset), len);
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (this, dst, dst_offset, src, src_offset, len);
}

extern "system" fn copy_resource(this: This, dst: This, src: This) {
    #[cfg(windows)]
    {
        let Some(list) = host_list(this) else {
            return;
        };
        if let (Some(to), Some(from)) = (
            crate::resource::host_resource(dst),
            crate::resource::host_resource(src),
        ) {
            if crate::texture::title_written(&from) {
                crate::texture::upload(list, src, &from);
            }
            ensure_state(list, dst, COPY_DEST);
            ensure_state(list, src, COPY_SOURCE);
            crate::texture::host_writes(list, dst);
            #[cfg(feature = "diagnostics")]
            list.note_op(|| format!("copy resource {src:?} to {dst:?}"));
            // SAFETY: an open list and live textures.
            unsafe { list.list.CopyResource(&to, &from) };
        } else if let (Some((to, a)), Some((from, b))) = (
            crate::resource::buffer_bytes(dst),
            crate::resource::buffer_bytes(src),
        ) {
            list.defer_copy(to, from, a.min(b) as usize);
        }
    }
    #[cfg(target_os = "macos")]
    if let (Some((to, a)), Some((from, b))) = (
        crate::resource::buffer_bytes(dst),
        crate::resource::buffer_bytes(src),
    ) {
        crate::native::glue::copy_memory(this, to as u64, from as u64, a.min(b));
    } else if !crate::native::glue::copy_texture_resource(this, dst, src) {
        crate::native::glue::dropped_op("CopyResource", dst, src);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (this, dst, src);
}

extern "system" fn copy_resource_x(this: This, dst: This, src: This, _flags: u32) {
    copy_resource(this, dst, src);
}

/// A copy location as titles pass it, laid out as the host's: a resource,
/// then a subresource index (type 0) or a placed footprint (type 1).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CopyLocation {
    pub(crate) resource: This,
    pub(crate) kind: u32,
    pub(crate) footprint: crate::resource::PlacedFootprint,
}

/// Texture to texture on the GPU; buffer to texture through an upload
/// buffer filled at submission; texture to buffer through readback memory
/// ([`read_back`]).
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    #[cfg(target_os = "macos")]
    // SAFETY: the title passes both locations and an optional box (null is tolerated).
    if let (Some(&d), Some(&s)) = unsafe { (dst.as_ref(), src.as_ref()) } {
        let b = unsafe { source_box.as_ref().copied() };
        if !crate::native::glue::copy_texture_region(this, d, [x, y, z], s, b) {
            crate::native::glue::dropped_op("CopyTextureRegion", d.resource, s.resource);
        }
    }
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Direct3D12::{D3D12_BOX, D3D12_TEXTURE_COPY_LOCATION};
        use windows::core::Interface;
        const FOOTPRINT: u32 = 1;
        // SAFETY: the title passes both locations (null is tolerated).
        let (Some(list), Some(&dst), Some(&src)) =
            (host_list(this), unsafe { dst.as_ref() }, unsafe {
                src.as_ref()
            })
        else {
            return;
        };
        let Some(to) = crate::resource::host_resource(dst.resource) else {
            if dst.kind == FOOTPRINT && src.kind != FOOTPRINT {
                read_back(list, &dst, [x, y, z], &src, source_box);
            }
            return;
        };
        let mut from = src;
        let _upload; // keeps the source alive while this call records it
        #[cfg(feature = "diagnostics")]
        let mut read = None;
        if src.kind == FOOTPRINT {
            let (Some(host), Some(bytes)) = (crate::host::host(), src.footprint.bytes()) else {
                return;
            };
            let Some(data) = buffer_range(src.resource, src.footprint.offset, bytes) else {
                return;
            };
            let Some((buffer, staging)) = list.upload(host, bytes) else {
                return;
            };
            // The list owns this mapped D3D12 upload buffer. Wine can report
            // its address as MEM_FREE, so use the host-upload path.
            list.defer_fill(staging, data, bytes as usize);
            from.resource = buffer.as_raw().cast_const().cast();
            from.footprint.offset = 0;
            #[cfg(feature = "diagnostics")]
            {
                // SAFETY: a live buffer.
                read = Some((unsafe { buffer.GetGPUVirtualAddress() }, bytes));
            }
            _upload = buffer;
        } else {
            let Some(texture) = crate::resource::host_resource(src.resource) else {
                return;
            };
            if crate::texture::title_written(&texture) {
                crate::texture::upload(list, src.resource, &texture);
            }
            ensure_state(list, src.resource, COPY_SOURCE);
            from.resource = texture.as_raw().cast_const().cast();
        }
        ensure_state(list, dst.resource, COPY_DEST);
        crate::texture::host_writes(list, dst.resource);
        let mut to_location = dst;
        to_location.resource = to.as_raw().cast_const().cast();
        let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
        #[cfg(feature = "diagnostics")]
        {
            let text = || {
                // SAFETY: a live texture; the box is the title's or null.
                let (d, b) = unsafe { (to.GetDesc(), host_box.map(|b| *b)) };
                format!(
                    "copy to {:?} {}x{} f{} sub/kind {} at {x},{y},{z} from {:?} kind {} footprint {:?} box {b:?}",
                    dst.resource,
                    d.Width,
                    d.Height,
                    d.Format.0,
                    dst.kind,
                    src.resource,
                    src.kind,
                    (src.kind == FOOTPRINT).then_some(src.footprint)
                )
            };
            match read {
                Some(range) => list.note_read(text, range),
                None => list.note_op(text),
            }
        }
        const _: () =
            assert!(size_of::<CopyLocation>() == size_of::<D3D12_TEXTURE_COPY_LOCATION>());
        // SAFETY: an open list; both locations in the host's layout, naming
        // live resources; the box is the title's (same layout).
        unsafe {
            list.list.CopyTextureRegion(
                (&raw const to_location).cast(),
                x,
                y,
                z,
                (&raw const from).cast(),
                host_box,
            )
        };
    }
    #[cfg(not(windows))]
    let _ = (this, dst, x, y, z, src, source_box);
}

#[cfg(test)]
impl CopyLocation {
    /// A placed footprint in `resource` (tests).
    pub(crate) fn placed(resource: This, footprint: crate::resource::PlacedFootprint) -> Self {
        Self { resource, kind: 1, footprint }
    }
    /// Subresource 0 of `resource` (tests).
    pub(crate) fn whole(resource: This) -> Self {
        Self { resource, kind: 0, footprint: crate::resource::PlacedFootprint::new(0, 0, 0, 0, 0) }
    }
}

#[cfg(target_os = "macos")]
impl CopyLocation {
    /// Subresource `index` of `resource` (the index shares the footprint's first dword).
    pub(crate) fn sub(resource: This, index: u32) -> Self {
        let footprint = crate::resource::PlacedFootprint { offset: index.into(), format: 0, width: 0, height: 0, depth: 0, row_pitch: 0 };
        Self { resource, kind: 0, footprint }
    }
}

/// Texture read backs since the last frame-rate line: how many, bytes
/// (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) static READ_BACKS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// (texture, buffer) pairs read back so far, each logged once (diagnostics).
#[cfg(feature = "diagnostics")]
static READ_BACK_PAIRS: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());

/// Texture to buffer (a read back): the region is copied on the host into
/// readback memory laid out as the title's footprint, and once the list has
/// run its rows go into the title's buffer (the title reads them on the CPU
/// after its fence).
#[cfg(windows)]
pub(crate) fn read_back(list: &crate::host::HostList, dst: &CopyLocation, at: [u32; 3], src: &CopyLocation, source_box: *const [u32; 6]) {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BOX, D3D12_RESOURCE_DIMENSION_TEXTURE3D, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
    };
    use windows::core::Interface;
    macro_rules! refused {
        ($why:literal) => {{
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(concat!("texture to buffer copy refused: ", $why)));
            return;
        }};
    }
    let (Some(host), Some(texture)) = (crate::host::host(), crate::resource::host_resource(src.resource)) else {
        refused!("no host texture");
    };
    // SAFETY: the title's box (same layout as the host's) or null; a live texture.
    let (b, desc) = unsafe { (source_box.cast::<D3D12_BOX>().as_ref(), texture.GetDesc()) };
    let size = match b {
        Some(b) => [b.right.saturating_sub(b.left), b.bottom.saturating_sub(b.top), b.back.saturating_sub(b.front)],
        None => {
            // A subresource index shares the footprint's first dword.
            let mip = src.footprint.offset as u32 % u32::from(desc.MipLevels.max(1));
            let depth = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { u32::from(desc.DepthOrArraySize) } else { 1 };
            [((desc.Width >> mip) as u32).max(1), (desc.Height >> mip).max(1), (depth >> mip).max(1)]
        }
    };
    // The host takes footprints of 256-byte pitches only (as the console).
    if !dst.footprint.row_pitch.is_multiple_of(256) {
        refused!("a row pitch not a multiple of 256");
    }
    // shortcut: depth and stencil planes copy out in typeless formats of
    // their own; refused until a title is seen reading one back.
    if desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 != 0 {
        refused!("a depth or stencil texture");
    }
    // The host copies into a footprint only within a buffer that holds all
    // of it, so readback memory spans the footprint, not just the region.
    let (Some(rows), Some(len)) = (dst.footprint.rows(at, size), dst.footprint.bytes()) else {
        refused!("a region outside its footprint");
    };
    let (Some(title), Some((buffer, data))) = (buffer_range(dst.resource, dst.footprint.offset, len), list.readback(host, len)) else {
        return;
    };
    if crate::texture::title_written(&texture) {
        crate::texture::upload(list, src.resource, &texture);
    }
    ensure_state(list, src.resource, COPY_SOURCE);
    let (mut to, mut from) = (*dst, *src);
    to.resource = buffer.as_raw().cast_const().cast();
    to.footprint.offset = 0;
    from.resource = texture.as_raw().cast_const().cast();
    #[cfg(feature = "diagnostics")]
    {
        let text = || {
            let mem = crate::resource::texture_memory(src.resource).map_or(0, |(at, _)| at as usize);
            format!(
                "read back {:?} (mem {mem:#x}, {}x{} f{} sub {}) {size:?} at {at:?} into {:?}+{:#x}, {len} bytes",
                src.resource,
                desc.Width,
                desc.Height,
                desc.Format.0,
                src.footprint.offset as u32,
                dst.resource,
                dst.footprint.offset
            )
        };
        READ_BACKS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        READ_BACKS[1].fetch_add(len, std::sync::atomic::Ordering::Relaxed);
        let pair = (src.resource as usize, dst.resource as usize);
        let mut seen = READ_BACK_PAIRS.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.contains(&pair) {
            seen.push(pair);
            tracing::info!("a texture read back (first of this pair): {}", text());
        }
        list.note_op(text);
    }
    // SAFETY: an open list; both locations in the host's layout, naming live
    // resources; the region lies in the footprint (checked).
    unsafe {
        list.list.CopyTextureRegion(
            (&raw const to).cast(),
            at[0],
            at[1],
            at[2],
            (&raw const from).cast(),
            b.map(std::ptr::from_ref),
        )
    };
    let (data, title) = (data as usize, title as usize);
    list.defer_after(move || {
        for &(at, n) in &rows {
            let (at, n) = (at as usize, n as usize);
            let _writing = crate::watch::writing(title + at, n);
            crate::host::write_mapped((title + at) as *mut u8, (data + at) as *const u8, n);
        }
    });
}

#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

extern "system" fn resolve(
    this: This,
    dst: This,
    dst_sub: u32,
    src: This,
    src_sub: u32,
    format: u32,
) {
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && let (Some(to), Some(from)) = (
            crate::resource::host_resource(dst),
            crate::resource::host_resource(src),
        )
    {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOLVE_MODE_AVERAGE, ID3D12GraphicsCommandList1,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        use windows::core::Interface;
        const RESOLVE_DEST: u32 = 0x1000;
        const RESOLVE_SOURCE: u32 = 0x2000;
        ensure_state(list, dst, RESOLVE_DEST);
        ensure_state(list, src, RESOLVE_SOURCE);
        crate::texture::host_writes(list, dst);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("resolve {src:?} to {dst:?} format {format}"));
        // SAFETY: an open list and live textures; the region is inside both.
        unsafe {
            let (a, b) = (to.GetDesc(), from.GetDesc());
            let format = DXGI_FORMAT(format as i32);
            if (a.Width, a.Height) == (b.Width, b.Height) {
                list.list
                    .ResolveSubresource(&to, dst_sub, &from, src_sub, format);
            } else if let Ok(list1) = list.list.cast::<ID3D12GraphicsCommandList1>() {
                // The console clips a larger source to the destination.
                let rect = RECT {
                    left: 0,
                    top: 0,
                    right: a.Width.min(b.Width) as i32,
                    bottom: a.Height.min(b.Height) as i32,
                };
                list1.ResolveSubresourceRegion(
                    &to,
                    dst_sub,
                    0,
                    0,
                    &from,
                    src_sub,
                    Some(&rect),
                    format,
                    D3D12_RESOLVE_MODE_AVERAGE,
                );
            }
        }
    }
    #[cfg(target_os = "macos")]
    if !crate::native::glue::resolve(this, dst, dst_sub, src, src_sub) {
        crate::native::glue::dropped_op("ResolveSubresource", dst, src);
    }
    #[cfg(not(windows))]
    let _ = (this, dst, dst_sub, src, src_sub, format);
}

pub(crate) use baremetal_backend::resources::ClearRect as Rect;

extern "system" fn clear_rtv(
    this: This,
    handle: u64,
    color: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    #[cfg(windows)]
    {
        let (Some(list), Some(record)) = (host_list(this), crate::descriptor::rtv_record(handle))
        else {
            return;
        };
        let (Some(texture), Some(host)) = (
            crate::resource::host_resource(record.resource),
            crate::host::host(),
        ) else {
            return;
        };
        // SAFETY: the title passes four floats (null is tolerated).
        let Some(color) = (unsafe { color.as_ref() }) else {
            return;
        };
        let rects = (count > 0 && !rects.is_null()).then(|| {
            // SAFETY: the title passes `count` rectangles, laid out as the host's.
            unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
        });
        const RENDER_TARGET: u32 = 0x4;
        let rtv = host.rtv(&texture, record.desc().as_ref());
        // SAFETY: an open list, a fresh view of a live texture.
        unsafe {
            if let Some((_, before)) = list.transition(record.resource, RENDER_TARGET) {
                use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES as State;
                list.list.ResourceBarrier(&[crate::host::transition(
                    &texture,
                    State(before as i32),
                    State(RENDER_TARGET as i32),
                )]);
            }
            list.list.ClearRenderTargetView(rtv, color, rects);
        }
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: the title passes four floats (null is tolerated).
        if let Some(&color) = unsafe { color.as_ref() } {
            let rects = if count == 0 || rects.is_null() {
                &[]
            } else {
                // SAFETY: the title passes an array of `count` D3D12_RECTs.
                unsafe { std::slice::from_raw_parts(rects, count as usize) }
            };
            crate::native::glue::clear_rtv(this, handle, color, rects);
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (this, handle, color, count, rects);
}

/// `ClearDepthStencilView(handle, flags, depth, stencil, count, rects)`;
/// flags: 1 depth, 2 stencil.
/// The title calls this with the depth in `xmm3`: Windows x64 on every target that can say so
/// (on the native macOS path the bridge keeps the registers as they are for it).
#[cfg(target_arch = "x86_64")]
extern "efiapi" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    clear_dsv_impl(this, handle, flags, depth, stencil, count, rects);
}

#[cfg(not(target_arch = "x86_64"))]
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    clear_dsv_impl(this, handle, flags, depth, stencil, count, rects);
}

/// The methods of ours that take floats in the Windows registers, by address (see
/// [`crate::object::set_bridge`]).
pub(crate) fn win64_methods() -> Vec<usize> {
    #[cfg(target_arch = "x86_64")]
    return vec![clear_dsv as *const () as usize];
    #[cfg(not(target_arch = "x86_64"))]
    Vec::new()
}

/// See [`crate::object::list_slots`].
pub(crate) fn list_slots() -> Vec<(usize, usize)> {
    METHODS.iter().chain(&MORE_METHODS).map(|&(slot, f)| (slot, f as usize)).collect()
}

/// See [`crate::object::method_sigs`].
pub(crate) fn method_sigs() -> Vec<(usize, &'static str)> {
    // `clear_dsv(this, handle, flags, depth, stencil, count, rects)`.
    vec![(clear_dsv as *const () as usize, "iiifbii>v")]
}

fn clear_dsv_impl(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_FLAGS;
        let (Some(list), Some(record)) = (host_list(this), crate::descriptor::dsv_record(handle))
        else {
            return;
        };
        let (Some(texture), Some(host)) = (
            crate::resource::host_resource(record.resource),
            crate::host::host(),
        ) else {
            return;
        };
        let rects = (count > 0 && !rects.is_null()).then(|| {
            // SAFETY: the title passes `count` rectangles, laid out as the host's.
            unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
        });
        const DEPTH_WRITE: u32 = 0x10;
        ensure_state(list, record.resource, DEPTH_WRITE);
        let dsv = host.dsv(&texture, record.depth_desc().as_ref());
        // SAFETY: an open list, a fresh view of a live texture.
        unsafe {
            list.list.ClearDepthStencilView(
                dsv,
                D3D12_CLEAR_FLAGS(flags as i32 & 3),
                depth,
                stencil,
                rects,
            )
        };
    }
    #[cfg(target_os = "macos")]
    {
        let _ = rects;
        crate::native::glue::clear_dsv(this, handle, flags, depth, stencil, count);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (this, handle, flags, depth, stencil, count, rects);
}

/// `CopyMemoryToMemoryX(destination, source, size, flags)`: GPU addresses
/// are title memory, copied at submission like buffer copies (`copy_mapped`:
/// an unmapped source page reads as zeros). Ranges that overlap are moved
/// with `memmove`, which the kernel's copy does not promise to do, once
/// both are known to be committed, as work that writes the destination.
extern "system" fn copy_memory(this: This, dst: u64, src: u64, len: u64, _flags: u32) {
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && dst != 0
        && src != 0
    {
        if src.abs_diff(dst) >= len {
            list.defer_copy(dst as *mut u8, src as *const u8, len as usize);
        } else {
            let len = len as usize;
            list.defer(dst as usize, len, move || {
                if crate::texture::committed(src as *const u8, len)
                    && crate::texture::committed(dst as *const u8, len)
                {
                    // SAFETY: both ranges are committed title memory.
                    unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, len) };
                }
            });
        }
    }
    #[cfg(target_os = "macos")]
    if dst != 0 && src != 0 {
        crate::native::glue::copy_memory(this, dst, src, len);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (this, dst, src, len);
}

/// `DriverHintX(feature, value)`: no hints for the host.
extern "system" fn driver_hint(_: This, _feature: u64, _value: u64) -> u64 {
    0
}

/// `DispatchX` flag `USE_THREAD_DIMENSIONS` (GDK reference, `D3D12XBOX_DISPATCH_FLAGS`): the
/// counts are threads, not groups, so the last group in a dimension is partial.
const DISPATCH_THREADS: u32 = 0x20;
/// `DispatchX` flag `W32` (same reference): the program runs in 32-lane waves, which its own
/// header says too.
const DISPATCH_WAVE32: u32 = 0x8000;

/// `BAREMETAL_TRACE_DISPATCH_FLAGS=1`: the flags of dispatches are logged,
/// each value once, so one the host does not honour shows.
pub(crate) fn trace_dispatch_flags() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("BAREMETAL_TRACE_DISPATCH_FLAGS").is_some())
}

/// Whether a dispatch with these `DispatchX` flags gives thread counts.
fn thread_counts(flags: u32) -> bool {
    flags & DISPATCH_THREADS != 0
}

/// Under [`trace_dispatch_flags`]: the first `DispatchX` with each flags
/// value, and its bits the host does not know.
fn trace_dispatch_x(flags: u32, counts: [u32; 3]) {
    static SEEN: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
    if !trace_dispatch_flags() {
        return;
    }
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&flags) {
        seen.push(flags);
        let unknown = flags & !(DISPATCH_THREADS | DISPATCH_WAVE32);
        tracing::warn!(
            flags = format!("{flags:#x}"),
            unknown = format!("{unknown:#x}"),
            ?counts,
            "DispatchX: the first dispatch with these flags"
        );
    }
}

/// `DispatchX(x, y, z, flags)`: a dispatch with console flags (the
/// ray-tracing builder dispatches this way). With [`DISPATCH_THREADS`] the
/// host runs whole groups, rounded up, of a translation whose threads past
/// the counts start with EXEC off (`native::glue::dispatch_threads`).
extern "system" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    trace_dispatch_x(flags, [x, y, z]);
    let threads = thread_counts(flags);
    #[cfg(windows)]
    {
        // shortcut: the D3D12 host runs the counts as groups, so the threads
        // past them write where they should not (the native host's crash in
        // The title's prologue); give it the native host's
        // translation (`Options::thread_counts`) before relying on it.
        if threads {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("DispatchX with thread counts runs them as group counts"));
        }
        state::dispatch(this, x, y, z);
    }
    #[cfg(target_os = "macos")]
    {
        count_dispatch();
        if threads {
            crate::native::glue::dispatch_threads(this, [x, y, z]);
        } else {
            crate::native::glue::dispatch(this, x, y, z);
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (this, x, y, z, threads);
        count_dispatch();
    }
}

/// `BeginQuery`/`EndQuery(heap, type, index)`: queries are answered when
/// resolved.
extern "system" fn query_mark(_: This, _heap: This, _kind: u32, _index: u32) {}

/// `ResolveQueryData(heap, type, first, count, buffer, offset)`: writes
/// each query's result into the buffer once the list has run. Timestamps
/// (type 2) are the GPU clock then; occlusion counts (0) say a million
/// samples passed and binary occlusion (1) visible, so nothing is culled
/// by a query.
/// shortcut: query results are synthesized on the CPU, use host query samples when a title needs measured GPU results.
extern "system" fn resolve_queries(
    this: This,
    _heap: This,
    kind: u32,
    _first: u32,
    count: u32,
    buffer: This,
    offset: u64,
) {
    const OCCLUSION: u32 = 0;
    const BINARY: u32 = 1;
    const TIMESTAMP: u32 = 2;
    const PIPELINE_STATISTICS: u32 = 3;
    let Some((data, size)) = crate::resource::buffer_bytes(buffer) else {
        return;
    };
    let (what, bytes) = match kind {
        OCCLUSION => (Written::Value(1 << 20), 8),
        BINARY => (Written::Value(1), 8),
        TIMESTAMP => (Written::GpuTimestamp, 8),
        PIPELINE_STATISTICS => (Written::Value(0), 88),
        _ => (Written::Value(0), 16),
    };
    let Some(end) = offset.checked_add(u64::from(count) * bytes) else {
        return;
    };
    if end > size {
        return;
    }
    for i in 0..u64::from(count) {
        // Wider results are written as 8-byte pieces.
        for piece in 0..bytes / 8 {
            // SAFETY: inside the buffer, checked above.
            let at = unsafe { data.add((offset + i * bytes + piece * 8) as usize) };
            let what = if piece == 0 { what } else { Written::Value(0) };
            defer_write(this, at as u64, what, 8);
        }
    }
}

/// IUnknown 3, object 4, device child 1, allocator 2.
static ALLOCATOR_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<ALLOCATOR, 24>());
    f[0] = allocator_query as *const ();
    f[2] = allocator_release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = allocator_reset as *const (); // 0x40
    f[9] = object::ignore as *const (); // 0x48 allocation callback
    Table::new("allocator", f)
};

extern "system" fn set_pipeline(this: This, pipeline: This) {
    crate::pipeline::bound(pipeline);
    #[cfg(windows)]
    with_state(this, |_, state| state.set_pipeline(pipeline));
    #[cfg(target_os = "macos")]
    crate::native::glue::set_pipeline(this, pipeline);
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = this;
}

/// Pipeline syncs: waits for earlier work and cache flushes, at the top or
/// bottom of the pipe `(flags, control, address, size)`.
/// Guess (`docs/native-host-2.md`): console list slots `0x418` and `0x420`
/// order prior GPU work before subsequent dispatches, so on Metal (where
/// compute dispatches in a pass run concurrently up to a barrier) they record
/// a barrier.
extern "system" fn sync(this: This, _flags: u32, _control: u32, _address: u64, _size: u64) {
    #[cfg(target_os = "macos")]
    if crate::native::pass_on() {
        crate::native::glue::pass_note_barrier(this, &format!("api=Sync kept=true flags={_flags:#x} control={_control:#x}"));
    }
    #[cfg(target_os = "macos")]
    crate::native::glue::barrier(this);
    #[cfg(not(target_os = "macos"))]
    let _ = this;
}

/// Reset with console flags `(allocator, pipeline, flags)`; the flags only
/// tune the console's command memory.
extern "system" fn reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    reset(this, allocator, pipeline)
}

/// Newer lists' 0x4a0 `(size, alignment) -> pointer`: memory the list
/// owns until it is reset, which the CPU writes and the GPU reads at the
/// same address; null on failure. The title's BVH builder puts
/// its instance descriptions there (and wrote through our old
/// `E_NOTIMPL` as a pointer).
extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size)
        .ok()
        .and_then(|s| s.checked_add(align))
    else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let Some(block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let at = unsafe { start.add(start.align_offset(align)) };
    // SAFETY: the title passes one of our lists.
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
    at
}

/// Memory [`allocate_upload`] hands out, zeroed, freed when the list is
/// reset. On Windows it lies in [4 GiB, 2^40), where translated shaders
/// find title memory by address (`crate::memory`; the console's GPU
/// addresses have 40 bits), and is a buffer of its own to the host copies
/// (`crate::shadow`), so its copy is exactly it.
struct Upload {
    #[cfg(windows)]
    at: usize,
    #[cfg(windows)]
    len: usize,
    /// The host's heap, when there are no graphics blocks (`resource::use_graphics_blocks`).
    #[cfg(not(windows))]
    block: Vec<u8>,
    /// A graphics block and the routine that frees it.
    #[cfg(not(windows))]
    graphics: Option<(*mut u8, crate::resource::GraphicsFree)>,
}

impl Upload {
    #[cfg(windows)]
    fn new(len: usize) -> Option<Upload> {
        use windows_sys::Win32::System::Memory::{
            MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER, MEM_RESERVE,
            MemExtendedParameterAddressRequirements, PAGE_READWRITE, VirtualAlloc2,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        let mut requirements = MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: (1usize << 32) as *mut _,
            HighestEndingAddress: ((1usize << 40) - 1) as *mut _,
            Alignment: 0,
        };
        let mut parameter = MEM_EXTENDED_PARAMETER::default();
        parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
        parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
        // Watched like the title's pools: copies take only written pages.
        // SAFETY: a fresh allocation; the parameter points at `requirements`,
        // which outlives the call.
        let at = unsafe {
            VirtualAlloc2(
                std::ptr::null_mut(),
                std::ptr::null(),
                len,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
                &mut parameter,
                1,
            )
        } as usize;
        if at == 0 {
            return None;
        }
        crate::shadow::register(at, at as u64, len as u64);
        UPLOADS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        UPLOADS[1].fetch_add(len as u64, std::sync::atomic::Ordering::Relaxed);
        Some(Upload { at, len })
    }

    /// Graphics memory the native host's GPU reaches at the same address, else the host's heap.
    #[cfg(not(windows))]
    fn new(len: usize) -> Option<Upload> {
        if let Some((alloc, free)) = crate::resource::graphics_blocks() {
            let at = alloc(len, 16);
            if !at.is_null() {
                // SAFETY: a block of `len` bytes, reused, so zeroed here.
                unsafe { at.write_bytes(0, len) };
                return Some(Upload { block: Vec::new(), graphics: Some((at, free)) });
            }
        }
        let block = vec![0; len];
        if crate::native::silent::on() {
            // On the host heap the GPU reads this memory as zeros (#138).
            let at = block.as_ptr() as u64;
            crate::native::silent::note("upload", "list 0x4a0", 0, at, crate::native::silent::class(at, false));
        }
        Some(Upload { block, graphics: None })
    }

    fn start(&self) -> *mut u8 {
        #[cfg(windows)]
        return self.at as *mut u8;
        #[cfg(not(windows))]
        return match self.graphics {
            Some((at, _)) => at,
            None => self.block.as_ptr().cast_mut(),
        };
    }
}

#[cfg(not(windows))]
impl Drop for Upload {
    fn drop(&mut self) {
        if let Some((at, free)) = self.graphics {
            free(at);
        }
    }
}

#[cfg(windows)]
impl Drop for Upload {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
        crate::shadow::unregister(self.at, self.at as u64);
        UPLOADS[0].fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        UPLOADS[1].fetch_sub(self.len as u64, std::sync::atomic::Ordering::Relaxed);
        // Not guarded any more: memory allocated here next is new.
        crate::watch::title_memory_remapped(self.at, self.len);
        // SAFETY: our allocation; lists that still use its copy hold that.
        unsafe { VirtualFree(self.at as *mut _, 0, MEM_RELEASE) };
    }
}

// SAFETY: plain memory, handed out once.
unsafe impl Send for Upload {}

/// Live list upload blocks and their bytes (the statistics).
#[cfg(windows)]
pub(crate) static UPLOADS: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// Draw state the host has no use for (root signatures: ours come with
/// the pipeline; depth bounds, depth order and shading rate hints): any
/// arguments, nothing returned.
extern "system" fn ignored_state(_: This) {}

/// The title's draw state (decision 0007, step 3), kept for its draws or
/// set on the host list at once. Without a host GPU these do nothing.
#[cfg(windows)]
mod state {
    use super::{This, with_state};
    use crate::draw::{IndexView, VertexView};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

    /// `count` items at `items`, or none.
    fn items<'a, T>(items: *const T, count: u32) -> &'a [T] {
        if items.is_null() || count == 0 {
            return &[];
        }
        // SAFETY: the title passes `count` items.
        unsafe { std::slice::from_raw_parts(items, count as usize) }
    }

    pub(super) extern "system" fn topology(this: This, topology: u32) {
        with_state(this, |list, s| s.set_topology(list, topology));
    }
    pub(super) extern "system" fn viewports(
        this: This,
        count: u32,
        viewports: *const D3D12_VIEWPORT,
    ) {
        with_state(this, |list, s| s.viewports(list, items(viewports, count)));
    }
    pub(super) extern "system" fn scissors(this: This, count: u32, rects: *const RECT) {
        with_state(this, |list, s| s.scissors(list, items(rects, count)));
    }
    pub(super) extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
        // SAFETY: the title passes four floats or null.
        with_state(this, |list, s| s.blend_factor(list, unsafe { factor.as_ref() }));
    }
    pub(super) extern "system" fn stencil_ref(this: This, reference: u32) {
        with_state(this, |list, s| s.stencil_ref(list, reference));
    }
    pub(super) extern "system" fn heaps(this: This, count: u32, heaps: *const This) {
        with_state(this, |_, s| s.set_heaps(items(heaps, count)));
    }
    /// `ClearUnorderedAccessViewUint(GPU handle, CPU handle, resource,
    /// values, rectangle count, rectangles)`.
    pub(super) extern "system" fn clear_unordered_uint(
        this: This,
        _gpu: u64,
        cpu: u64,
        _resource: This,
        values: *const [u32; 4],
        count: u32,
        rects: *const RECT,
    ) {
        clear_unordered(this, cpu, values, false, items(rects, count));
    }
    /// `ClearUnorderedAccessViewFloat`, the same with four floats.
    pub(super) extern "system" fn clear_unordered_float(
        this: This,
        _gpu: u64,
        cpu: u64,
        _resource: This,
        values: *const [u32; 4],
        count: u32,
        rects: *const RECT,
    ) {
        clear_unordered(this, cpu, values, true, items(rects, count));
    }
    fn clear_unordered(this: This, cpu: u64, values: *const [u32; 4], float: bool, rects: &[RECT]) {
        // SAFETY: the title passes four values (null is tolerated).
        let Some(&values) = (unsafe { values.as_ref() }) else {
            return;
        };
        with_state(this, |list, s| {
            s.clear_unordered(list, cpu, values, float, rects);
        });
    }
    pub(super) extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
        with_state(this, |_, s| s.set_table(true, slot, handle));
    }
    pub(super) extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
        with_state(this, |_, s| s.set_table(false, slot, handle));
    }
    pub(super) extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
        with_state(this, |_, s| s.set_constants(true, slot, &[value], offset));
    }
    pub(super) extern "system" fn graphics_constant(
        this: This,
        slot: u32,
        value: u32,
        offset: u32,
    ) {
        with_state(this, |_, s| s.set_constants(false, slot, &[value], offset));
    }
    pub(super) extern "system" fn compute_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        with_state(this, |_, s| {
            s.set_constants(true, slot, items(values, count), offset)
        });
    }
    pub(super) extern "system" fn graphics_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        with_state(this, |_, s| {
            s.set_constants(false, slot, items(values, count), offset)
        });
    }
    /// Root constant buffer, shader resource and unordered access views.
    pub(super) extern "system" fn compute_view(this: This, slot: u32, address: u64) {
        with_state(this, |_, s| s.set_view(true, slot, address));
    }
    pub(super) extern "system" fn graphics_view(this: This, slot: u32, address: u64) {
        with_state(this, |_, s| s.set_view(false, slot, address));
    }
    pub(super) extern "system" fn index_buffer(this: This, view: *const IndexView) {
        // SAFETY: the title passes a view or null.
        with_state(this, |_, s| s.set_index_buffer(unsafe { view.as_ref() }));
    }
    pub(super) extern "system" fn vertex_buffers(
        this: This,
        start: u32,
        count: u32,
        views: *const VertexView,
    ) {
        with_state(this, |_, s| {
            if views.is_null() {
                s.clear_vertex_buffers(start, count);
            } else {
                s.set_vertex_buffers(start, items(views, count));
            }
        });
    }
    /// `(count, handles, one range, depth)`: with one range, the handles
    /// follow the first at the render target view size (128 bytes).
    pub(super) extern "system" fn targets(
        this: This,
        count: u32,
        handles: *const u64,
        one_range: i32,
        depth: *const u64,
    ) {
        let handles: Vec<u64> = if one_range != 0 && !handles.is_null() {
            // SAFETY: the title passes the first handle.
            let first = unsafe { *handles };
            (0..u64::from(count)).map(|i| first + 128 * i).collect()
        } else {
            items(handles, count).to_vec()
        };
        // SAFETY: the title passes a handle or null.
        let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
        with_state(this, |list, s| s.set_targets(list, &handles, depth));
    }
    pub(super) extern "system" fn draw(
        this: This,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        super::count_draw();
        with_state(this, |list, s| {
            s.draw(list, vertices, instances, first, first_instance)
        });
    }
    pub(super) extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
        super::count_dispatch();
        with_state(this, |list, s| s.dispatch(list, x, y, z));
    }
    /// `DispatchMesh(x, y, z)` (the PC method of List6); the title's mesh
    /// programs take `x` groups only.
    pub(super) extern "system" fn dispatch_mesh(this: This, x: u32, y: u32, z: u32) {
        super::count_draw();
        if y * z != 1 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(x, y, z, "a mesh dispatch with y or z groups"));
        }
        with_state(this, |list, s| s.dispatch_mesh(list, x));
    }
    /// `DispatchMeshX(x, flags, indirect arguments, payload)`: `x` groups of the mesh stage
    /// (see [`super::MeshX`]). An amplification launch, or an argument address without one, is
    /// dropped: the address is where the console's amplification stage writes records, not
    /// records to read. A payload address is still ignored, as before.
    pub(super) extern "system" fn dispatch_mesh_x(
        this: This,
        x: u32,
        flags: u64,
        indirect: u64,
        payload: u64,
    ) {
        super::count_draw();
        match super::mesh_x(flags, indirect, payload) {
            super::MeshX::Mesh | super::MeshX::MeshWithPayload => {
                with_state(this, |list, s| s.dispatch_mesh(list, x));
            }
            kind => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!(?kind, flags, "mesh dispatches the host cannot run dropped"));
            }
        }
    }
    pub(super) extern "system" fn draw_indexed(
        this: This,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        super::count_draw();
        with_state(this, |list, s| {
            s.draw_indexed(list, indices, instances, first, base, first_instance)
        });
    }
}

/// On the native host: the calls it runs are recorded, the rest is ignored.
#[cfg(target_os = "macos")]
mod state {
    use super::{Rect, This};
    use crate::native::glue;

    /// `count` items at `items`, or none.
    fn items<'a, T>(items: *const T, count: u32) -> &'a [T] {
        if items.is_null() || count == 0 {
            return &[];
        }
        // SAFETY: the title passes `count` items.
        unsafe { std::slice::from_raw_parts(items, count as usize) }
    }

    pub(super) use super::native_mesh as dispatch_mesh;
    pub(super) use super::native_mesh_x as dispatch_mesh_x;

    /// `ClearUnorderedAccessViewUint(GPU handle, CPU handle, resource, values, rectangle
    /// count, rectangles)`: the view the title made at the CPU handle, cleared to the values.
    pub(super) extern "system" fn clear_unordered_uint(
        this: This,
        _gpu: u64,
        cpu: u64,
        _resource: This,
        values: *const [u32; 4],
        count: u32,
        rects: *const Rect,
    ) {
        // SAFETY: the title passes four values (null is tolerated).
        if let Some(&values) = unsafe { values.as_ref() } {
            crate::native::glue::clear_unordered(this, cpu, values, false, items(rects, count));
        }
    }

    /// `ClearUnorderedAccessViewFloat`, the same with four floats.
    pub(super) extern "system" fn clear_unordered_float(
        this: This,
        _gpu: u64,
        cpu: u64,
        _resource: This,
        values: *const [u32; 4],
        count: u32,
        rects: *const Rect,
    ) {
        // SAFETY: as above.
        if let Some(&values) = unsafe { values.as_ref() } {
            crate::native::glue::clear_unordered(this, cpu, values, true, items(rects, count));
        }
    }

    /// `(count, handles, one range, depth)`: with one range, the handles follow the first at the
    /// render target view size (128 bytes).
    pub(super) extern "system" fn targets(
        this: This,
        count: u32,
        handles: *const u64,
        one_range: i32,
        depth: *const u64,
    ) {
        let handles: Vec<u64> = if one_range != 0 && !handles.is_null() {
            // SAFETY: the title passes the first handle.
            let first = unsafe { *handles };
            (0..u64::from(count)).map(|i| first + 128 * i).collect()
        } else {
            items(handles, count).to_vec()
        };
        // SAFETY: the title passes a handle or null.
        let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
        glue::targets(this, &handles, depth);
    }

    pub(super) extern "system" fn draw(this: This, vertices: u32, instances: u32, first: u32, first_instance: u32) {
        super::count_draw();
        glue::draw(this, vertices, instances, first, first_instance);
    }
    pub(super) extern "system" fn draw_indexed(
        this: This,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        super::count_draw();
        glue::draw_indexed(this, indices, instances, first, base, first_instance);
    }
    pub(super) extern "system" fn topology(this: This, topology: u32) {
        glue::topology(this, topology);
    }
    /// `D3D12_VIEWPORT`: top left, size, depth range.
    pub(super) extern "system" fn viewports(this: This, count: u32, viewports: *const [f32; 6]) {
        glue::viewports(this, items(viewports, count).first().copied());
    }
    /// `D3D12_RECT`: left, top, right, bottom.
    pub(super) extern "system" fn scissors(this: This, count: u32, rects: *const [i32; 4]) {
        glue::scissors(this, items(rects, count).first().copied());
    }
    pub(super) extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
        // SAFETY: the title passes four floats or null.
        glue::blend_factor(this, unsafe { factor.as_ref() }.copied());
    }
    pub(super) extern "system" fn stencil_ref(this: This, reference: u32) {
        glue::stencil_ref(this, reference);
    }
    /// `D3D12_INDEX_BUFFER_VIEW`: address, size, format (DXGI `R32_UINT` is 42).
    pub(super) extern "system" fn index_buffer(this: This, view: *const (u64, u32, u32)) {
        // SAFETY: the title passes a view or null.
        glue::index_buffer(
            this,
            unsafe { view.as_ref() }
                .filter(|v| v.0 != 0 && v.1 != 0)
                .map(|v| (v.0, v.1, v.2 == 42)),
        );
    }
    /// `D3D12_VERTEX_BUFFER_VIEW`: address, size, stride.
    pub(super) extern "system" fn vertex_buffers(
        this: This,
        start: u32,
        count: u32,
        views: *const glue::VertexBufferView,
    ) {
        // D3D12 has 32 input slots. A null views pointer unbinds the requested range.
        let count = count.min(32u32.saturating_sub(start));
        glue::vertex_buffers(this, start, count, items(views, count));
    }

    pub(super) extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
        super::count_dispatch();
        glue::dispatch(this, x, y, z);
    }
    pub(super) extern "system" fn heaps(this: This, count: u32, heaps: *const This) {
        glue::set_heaps(this, items(heaps, count));
    }
    pub(super) extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
        glue::root_table(this, true, slot, handle);
    }
    pub(super) extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
        glue::root_table(this, false, slot, handle);
    }
    pub(super) extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
        glue::root_constants(this, true, slot, offset, &[value]);
    }
    pub(super) extern "system" fn graphics_constant(this: This, slot: u32, value: u32, offset: u32) {
        glue::root_constants(this, false, slot, offset, &[value]);
    }
    pub(super) extern "system" fn compute_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        glue::root_constants(this, true, slot, offset, items(values, count));
    }
    pub(super) extern "system" fn graphics_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        glue::root_constants(this, false, slot, offset, items(values, count));
    }
    pub(super) extern "system" fn compute_view(this: This, slot: u32, address: u64) {
        glue::root_view(this, true, slot, address);
    }
    pub(super) extern "system" fn graphics_view(this: This, slot: u32, address: u64) {
        glue::root_view(this, false, slot, address);
    }
}

/// Without a host GPU every draw state call is ignored.
#[cfg(not(any(windows, target_os = "macos")))]
mod state {
    use super::This;
    pub(super) use super::dispatch;
    pub(super) use super::draw;
    pub(super) use super::draw as draw_indexed;
    pub(super) extern "system" fn dispatch_mesh(_: This, _: u32, _: u32, _: u32) {}
    pub(super) extern "system" fn dispatch_mesh_x(_: This, _: u32, _: u64, _: u64, _: u64) {}
    pub(super) use super::ignored_state as blend_factor;
    pub(super) use super::ignored_state as clear_unordered_float;
    pub(super) use super::ignored_state as clear_unordered_uint;
    pub(super) use super::ignored_state as compute_constant;
    pub(super) use super::ignored_state as compute_constants;
    pub(super) use super::ignored_state as compute_table;
    pub(super) use super::ignored_state as compute_view;
    pub(super) use super::ignored_state as graphics_constant;
    pub(super) use super::ignored_state as graphics_constants;
    pub(super) use super::ignored_state as graphics_table;
    pub(super) use super::ignored_state as graphics_view;
    pub(super) use super::ignored_state as heaps;
    pub(super) use super::ignored_state as index_buffer;
    pub(super) use super::ignored_state as scissors;
    pub(super) use super::ignored_state as stencil_ref;
    pub(super) use super::ignored_state as targets;
    pub(super) use super::ignored_state as topology;
    pub(super) use super::ignored_state as vertex_buffers;
    pub(super) use super::ignored_state as viewports;
}

fn count_draw() {
    DRAWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Draws counted on hosts without a graphics backend.
#[cfg(not(any(windows, target_os = "macos")))]
extern "system" fn draw(_: This) {
    count_draw();
}

/// Indirect executions dropped so far.
#[cfg(target_os = "macos")]
pub(crate) fn indirect_dropped() -> u64 {
    INDIRECT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(target_os = "macos")]
extern "system" fn native_mesh(this: This, x: u32, y: u32, z: u32) {
    count_draw();
    crate::native::glue::dispatch_mesh(this, [x, y, z], None);
}

/// What a `DispatchMeshX(x, flags, indirect, payload)` launches. From the GDK reference
/// (`docs/native-host.md`, "Indirect mesh dispatches"): every console mesh launch is
/// one-dimensional, `x` groups; flags 1 launches the bound pipeline's amplification stage
/// instead of its mesh stage; `indirect` is where an amplification launch WRITES its
/// `DISPATCH_MESH_X` records (a later `ExecuteIndirect` runs them) and is 0 for a mesh launch;
/// `payload` is where an amplification launch writes its payload, or where a mesh launch reads one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) enum MeshX {
    /// `x` groups of the mesh stage, nothing else.
    Mesh,
    /// The mesh stage with a payload the title wrote at that address.
    MeshWithPayload,
    /// The amplification stage, writing records and payloads for a later `ExecuteIndirect`.
    Amplification,
    /// Flags the reference does not name, or an argument address without an amplification launch.
    Malformed,
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) fn mesh_x(flags: u64, indirect: u64, payload: u64) -> MeshX {
    const AMPLIFICATION: u64 = 1;
    match (flags, indirect, payload) {
        (AMPLIFICATION, _, _) => MeshX::Amplification,
        (0, 0, 0) => MeshX::Mesh,
        (0, 0, _) => MeshX::MeshWithPayload,
        _ => MeshX::Malformed,
    }
}

#[cfg(target_os = "macos")]
extern "system" fn native_mesh_x(this: This, x: u32, flags: u64, indirect: u64, payload: u64) {
    count_draw();
    // The console payload ABI is not a D3D amplification shader. Never discard a payload
    // silently, read an amplification stage's output address as group counts, or reinterpret
    // unknown flags as ordinary group counts.
    let (why, short) = match mesh_x(flags, indirect, payload) {
        MeshX::Mesh => return crate::native::glue::dispatch_mesh(this, [x, 1, 1], None),
        MeshX::MeshWithPayload => ("a mesh dispatch with a console payload (DispatchMeshX payload address)", "NoPipeline (DispatchMeshX payload)"),
        MeshX::Amplification => ("an amplification launch (DispatchMeshX flags 1)", "NoPipeline (DispatchMeshX amplification)"),
        MeshX::Malformed => (
            "a DispatchMeshX with unknown flags, or an argument address and no amplification launch",
            "NoPipeline (DispatchMeshX flags)",
        ),
    };
    crate::kit::note("DispatchMeshX refused:", || format!("flags {flags:#x} payload {payload:#x} indirect {}", indirect != 0));
    crate::native::glue::warn_once(why);
    crate::native::glue::trace_mesh_refused_on(this, short);
    crate::native::glue::refuse_mesh(crate::native::title::MeshRefusal::NoPipeline, indirect != 0);
}

/// `ExecuteIndirect(signature, max count, arguments, offset, count buffer,
/// offset)`. The title's signatures (title+0x2479466, 2026-11-24)
/// hold one argument each: draw (stride 16), indexed draw (20), dispatch
/// (12), mesh dispatch (12), and the console's single-pass dispatch, type
/// 105 (stride 12: the three group counts; its flags live in the
/// signature, the title passes none), run as a plain dispatch. They run
/// through the host's indirect execution (`State::execute_indirect`), and
/// on the native host as Metal indirect draws and dispatches that read the
/// records in title memory (`native::glue::execute_indirect`).
/// shortcut: signatures that change root arguments are dropped (logged
/// once per signature).
extern "system" fn execute_indirect(
    this: This,
    signature: This,
    max: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
) {
    count_draw();
    let Some((stride, args)) = crate::signature::layout(signature) else {
        return;
    };
    // The call has no flags and a type-105 record is three counts: whether
    // the console takes them as threads anywhere is not known.
    if let [[105, words @ ..]] = args
        && trace_dispatch_flags()
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!(?words, "an indirect dispatch of type 105 runs its counts as group counts"));
    }
    if crate::signature::command(stride, args).is_none() {
        let types: Vec<u32> = args.iter().map(|a| a[0]).collect();
        crate::kit::note("indirect signature not run:", || format!("stride {stride} argument types {types:?}"));
    }
    let address = crate::resource::buffer_bytes(arguments).map(|(p, _)| p as u64 + offset);
    let counter = crate::resource::buffer_bytes(count).map(|(p, _)| p as u64 + count_offset);
    let mut ran = false;
    #[cfg(windows)]
    if let ([[kind, ..]], Some(address)) = (args, address)
        && (count.is_null() || counter.is_some())
    {
        const DISPATCH: u32 = 2;
        const DISPATCH_SINGLE: u32 = 105;
        let kind = if *kind == DISPATCH_SINGLE {
            DISPATCH
        } else {
            *kind
        };
        with_state(this, |list, s| {
            ran = s.execute_indirect(list, (kind, stride, max), address, counter);
        });
    }
    // A count buffer (D3D12 runs min(count, max) records) is read on the GPU too: each record
    // past it is turned into one that does nothing first (`baremetal_metal` gates them).
    #[cfg(target_os = "macos")]
    if let (Some(command), Some(address), true) = (
        crate::signature::command(stride, args),
        address,
        count.is_null() || counter.is_some(),
    ) {
        ran = crate::native::glue::execute_indirect(this, command, stride, max, address, counter);
    }
    #[cfg(windows)]
    if !ran {
        #[cfg(all(windows, feature = "diagnostics"))]
        crate::pipeline::note_why(format!(
            "indirect signature {args:?}: arguments in a buffer {}, count in a buffer {}",
            address.is_some(),
            count.is_null() || counter.is_some()
        ));
    }
    if ran {
        return;
    }
    INDIRECT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(target_os = "macos")]
    crate::native::glue::trace_reason("an indirect execution of a signature the host does not run");
    #[cfg(target_os = "macos")]
    if crate::native::glue::tracing_targets() {
        crate::native::glue::trace_drop_pipe(format!("indirect {args:?} under {:?}", bound_pipeline(this)), 1);
    }
    static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&(signature as usize)) {
        seen.push(signature as usize);
        tracing::warn!(
            stride,
            ?args,
            max,
            address = ?address.map(|a| format!("{a:#x}")),
            counted = !count.is_null(),
            bound = ?bound_pipeline(this),
            "indirect execution dropped (first time for this signature)"
        );
    }
}

/// The shaders of the pipeline list `this` has bound (native host), for the drop warning.
#[cfg(target_os = "macos")]
fn bound_pipeline(this: This) -> Option<Vec<String>> {
    let p = crate::native::glue::with_list(this, |_, l| l.pipeline)?;
    crate::pipeline::native_stages(p as This).map(|(s, g)| {
        let mut v: Vec<String> = s.iter().map(|(st, sh)| format!("{st} {}", sh.hash)).collect();
        v.push(format!("graphics state: {}", g.is_some()));
        v
    })
}

#[cfg(not(target_os = "macos"))]
fn bound_pipeline(_: This) -> Option<Vec<String>> {
    None
}

/// Indirect executions dropped since the last call.
pub(crate) fn take_indirect() -> u64 {
    INDIRECT.swap(0, std::sync::atomic::Ordering::Relaxed)
}
static INDIRECT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn count_dispatch() {
    DISPATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}
#[cfg(not(any(windows, target_os = "macos")))]
extern "system" fn dispatch(_: This) {
    count_dispatch();
}
static DRAWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DISPATCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Draws (any kind, mesh and indirect included) and compute dispatches
/// recorded since the last call.
pub(crate) fn take_counts() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (DRAWS.swap(0, Relaxed), DISPATCHES.swap(0, Relaxed))
}


#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct BarrierGroup {
    kind: u32,
    count: u32,
    barriers: *const u8,
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct TextureBarrier {
    sync_before: u32,
    sync_after: u32,
    access_before: u32,
    access_after: u32,
    layout_before: u32,
    layout_after: u32,
    resource: This,
    subresources: [u32; 6],
    flags: u32,
}

#[cfg(target_os = "macos")]
const _: () = assert!(size_of::<BarrierGroup>() == 16);
#[cfg(target_os = "macos")]
const _: () = assert!(size_of::<TextureBarrier>() == 64);

/// `Barrier` as the pass trace writes it: each group's kind (`global`, `texture`, `buffer`) and
/// each barrier's sync and access before and after (texture: layouts too) and resource, and
/// whether the host orders on it.
#[cfg(target_os = "macos")]
fn describe_groups(groups: &[BarrierGroup], orders: bool) -> String {
    let mut out = format!("api=Barrier kept={orders} g=[");
    for g in groups {
        let (name, stride) = match g.kind {
            0 => ("global", 16),
            1 => ("texture", 64),
            2 => ("buffer", 40),
            _ => ("other", 0),
        };
        out.push_str(&format!("{name}:{}{{", g.count));
        for i in 0..if stride == 0 || g.barriers.is_null() { 0 } else { g.count as usize } {
            // SAFETY: the title passes `g.count` barriers of the group's size; each starts with
            // four u32 (sync and access before and after), a texture's layouts follow them, and
            // a buffer's or texture's resource is at 16 or 24.
            let (w, layouts, res) = unsafe {
                let b = g.barriers.add(i * stride);
                let w: [u32; 4] = std::ptr::read_unaligned(b.cast());
                let (layouts, res) = match g.kind {
                    1 => (Some(std::ptr::read_unaligned(b.add(16).cast::<[u32; 2]>())), std::ptr::read_unaligned(b.add(24).cast::<usize>())),
                    2 => (None, std::ptr::read_unaligned(b.add(16).cast::<usize>())),
                    _ => (None, 0),
                };
                (w, layouts, res)
            };
            out.push_str(&format!("s{:#x}>{:#x} a{:#x}>{:#x}", w[0], w[1], w[2], w[3]));
            if let Some([before, after]) = layouts {
                out.push_str(&format!(" l{before:#x}>{after:#x}"));
            }
            out.push_str(&format!(" {res:#x};"));
        }
        out.push_str("} ");
    }
    out.push(']');
    out
}

/// The enhanced barriers `(group count, groups)`: buffer, texture and
/// global barriers with layouts instead of states. Every host use of a
/// title texture (clears, copies) moves its host copy to the state it needs
/// first, so only their ordering matters: one barrier on every shader
/// write (the title's buffer barriers order compute passes).
extern "system" fn barrier_groups(this: This, count: u32, _groups: *const u8) {
    #[cfg(target_os = "macos")]
    if count > 0 && !_groups.is_null() {
        const GLOBAL_GROUP: u32 = 0;
        const TEXTURE_GROUP: u32 = 1;
        const BUFFER_GROUP: u32 = 2;
        const LAYOUT_UNDEFINED: u32 = u32::MAX;
        const FLAG_DISCARD: u32 = 0x1;
        let ownership = crate::native::textures::barrier_ownership();
        let mut orders = false;
        // SAFETY: the title passes `count` 16-byte barrier groups.
        let groups = unsafe { std::slice::from_raw_parts(_groups.cast::<BarrierGroup>(), count as usize) };
        for g in groups {
            if g.count == 0 || g.barriers.is_null() {
                continue;
            }
            match g.kind {
                GLOBAL_GROUP | BUFFER_GROUP => orders = true,
                TEXTURE_GROUP => {
                    // SAFETY: texture barrier group with `g.count` 64-byte entries.
                    let tbs = unsafe {
                        std::slice::from_raw_parts(g.barriers.cast::<TextureBarrier>(), g.count as usize)
                    };
                    for tb in tbs {
                        if tb.sync_before != 0 {
                            orders = true;
                        }
                        if ownership && (tb.layout_before == LAYOUT_UNDEFINED || (tb.flags & FLAG_DISCARD) != 0) {
                            crate::native::glue::barrier_gpu_owned(tb.resource);
                        }
                    }
                }
                _ => orders = true,
            }
        }
        if crate::native::pass_on() {
            crate::native::glue::pass_note_barrier(this, &describe_groups(groups, orders));
        }
        if orders {
            crate::native::glue::barrier(this);
        }
    }
    #[cfg(windows)]
    if count > 0
        && let Some(list) = host_list(this)
    {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
        // Which kinds of barriers (0 global, 1 texture, 2 buffer) and how many.
        #[cfg(feature = "diagnostics")]
        if !_groups.is_null() {
            // SAFETY: the title passes `count` groups of 16 bytes: kind, count, pointer.
            let groups = unsafe { std::slice::from_raw_parts(_groups.cast::<[u32; 4]>(), count as usize) };
            list.note_op(|| format!("barrier groups {:?}", groups.iter().map(|g| (g[0], g[1])).collect::<Vec<_>>()));
        }
        // SAFETY: the same layout; no resource named.
        let barrier =
            unsafe { std::mem::transmute::<Barrier, D3D12_RESOURCE_BARRIER>(UAV_BARRIER) };
        // SAFETY: an open list.
        unsafe { list.list.ResourceBarrier(&[barrier]) };
    }
    #[cfg(not(windows))]
    let _ = (this, count);
}

/// The bottom-of-pipe value writes `(address, value, flush, flags)`, 32 and
/// 64 bits: done when the list has run, as the GPU would. Flag 1 writes the
/// GPU timestamp instead (64-bit form), flag 2 the system timestamp.
extern "system" fn write32(this: This, address: u64, value: u32, _flush: u32, _flags: u32) {
    defer_write(this, address, Written::Value(u64::from(value)), 4);
}
pub(crate) extern "system" fn write64(this: This, address: u64, value: u64, _flush: u32, flags: u32) {
    const GPU_TIMESTAMP: u32 = 1;
    const SYSTEM_TIMESTAMP: u32 = 2;
    let what = match flags {
        GPU_TIMESTAMP => Written::GpuTimestamp,
        SYSTEM_TIMESTAMP => Written::SystemTimestamp,
        _ => Written::Value(value),
    };
    defer_write(this, address, what, 8);
}

fn defer_write(this: This, address: u64, what: Written, bytes: usize) {
    if address == 0 {
        return;
    }
    #[cfg(windows)]
    if let Some(list) = host_list(this) {
        list.defer_write(address as *mut u8, what, bytes);
        return;
    }
    #[cfg(target_os = "macos")]
    // shortcut: native timestamps are sampled while recording, use calibrated Metal counter samples for GPU completion timing.
    if crate::native::glue::write_value(this, address, what.value(), bytes) {
        return;
    }
    let _ = this;
    // Without a host GPU nothing runs later: write now.
    what.write(address as *mut u8, bytes);
}

/// The list methods by their slot in older titles' lists (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, list 1, graphics list 96
/// (59 as on PC, then console ones), then versions 1-6 (6 + 1 + 1 + 11 + 3
/// + 13): 140 slots.
const METHODS: [(usize, *const ()); 52] = [
    (0, list_query as *const ()),
    (2, list_release as *const ()),
    (7, object::parent_device as *const ()),      // 0x38
    (8, list_type as *const ()),                  // 0x40
    (9, close as *const ()),                      // 0x48
    (10, reset as *const ()),                     // 0x50
    (12, state::draw as *const ()),               // 0x60 instanced
    (13, state::draw_indexed as *const ()),       // 0x68 indexed
    (14, state::dispatch as *const ()),           // 0x70
    (15, copy_buffer_region as *const ()),        // 0x78
    (16, copy_texture_region as *const ()),       // 0x80
    (17, copy_resource as *const ()),             // 0x88
    (19, resolve as *const ()),                   // 0x98
    (20, state::topology as *const ()),           // 0xa0
    (21, state::viewports as *const ()),          // 0xa8
    (22, state::scissors as *const ()),           // 0xb0
    (23, state::blend_factor as *const ()),       // 0xb8
    (24, state::stencil_ref as *const ()),        // 0xc0
    (25, set_pipeline as *const ()),              // 0xc8
    (26, barrier as *const ()),                   // 0xd0
    (32, state::heaps as *const ()),              // 0x100
    (33, ignored_state as *const ()),             // 0x108 compute root signature
    (34, ignored_state as *const ()),             // 0x110 graphics root signature
    (35, state::compute_table as *const ()),      // 0x118
    (36, state::graphics_table as *const ()),     // 0x120
    (37, state::compute_constant as *const ()),   // 0x128
    (38, state::graphics_constant as *const ()),  // 0x130
    (39, state::compute_constants as *const ()),  // 0x138
    (40, state::graphics_constants as *const ()), // 0x140
    (41, state::compute_view as *const ()),       // 0x148 CBV
    (42, state::graphics_view as *const ()),      // 0x150 CBV
    (43, state::compute_view as *const ()),       // 0x158 SRV
    (44, state::graphics_view as *const ()),      // 0x160 SRV
    (45, state::compute_view as *const ()),       // 0x168 UAV
    (46, state::graphics_view as *const ()),      // 0x170 UAV
    (47, state::index_buffer as *const ()),       // 0x178
    (48, state::vertex_buffers as *const ()),     // 0x180
    (50, state::targets as *const ()),            // 0x190
    (51, clear_dsv as *const ()),                 // 0x198
    (52, clear_rtv as *const ()),                 // 0x1a0
    (59, execute_indirect as *const ()),          // 0x1d8 indirect
    (60, copy_memory as *const ()),               // 0x1e0
    (68, ignored_state as *const ()),             // 0x220 depth bounds
    (69, write32 as *const ()),                   // 0x228
    (70, write64 as *const ()),                   // 0x230
    (71, wait32 as *const ()),                    // 0x238 (newer 0x248)
    (72, wait64 as *const ()),                    // 0x240 (newer 0x250)
    (73, ignored_state as *const ()),             // 0x248 pixel shader depth order
    (83, copy_texture_region_x as *const ()),     // 0x298
    (84, copy_resource_x as *const ()),           // 0x2a0
    (124, ignored_state as *const ()),            // 0x3e0 shading rate
    (127, state::dispatch_mesh as *const ()),     // 0x3f8 mesh dispatch
];
/// The rest of [`METHODS`], kept apart only to stay readable.
const MORE_METHODS: [(usize, *const ()); 12] = [
    (53, state::clear_unordered_uint as *const ()), // 0x1a8
    (54, state::clear_unordered_float as *const ()), // 0x1b0
    (55, ignored_state as *const ()),               // 0x1b8 DiscardResource
    (28, query_mark as *const ()),                  // 0xe0 BeginQuery
    (29, query_mark as *const ()),                  // 0xe8 EndQuery
    (30, resolve_queries as *const ()),             // 0xf0
    (78, dispatch_x as *const ()),                  // 0x270
    (98, state::dispatch_mesh_x as *const ()),      // 0x310
    (99, driver_hint as *const ()),                 // 0x318
    // Pipeline syncs at the top and bottom of the pipe, 0x408 and 0x410.
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, reset_x as *const ()), // 0x448
];

/// Newer titles' lists have two more methods in the console part of the
/// base list, after the clears (0x198/0x1a0 as before) and before
/// ExecuteIndirect, which moved from 0x1d8 to 0x1e8: every slot from 0x1d8
/// on is two later (taken here as starting exactly at 0x1d8). The GDK reference (#40) names the
/// two: InsertGpuMarker and InsertTimingMarker, after EndEvent; its 2026.10 list table is this
/// newer layout, and every slot bound here has the method it names there. Inferred first from
/// the title's call shapes: ExecuteIndirect 0x1e8, bottom-of-pipe
/// writes 0x238/0x240, waits 0x248/0x250, depth bounds 0x230, shading rate
/// 0x3f0/0x400, syncs 0x418/0x420, ResetX 0x458 (asserts on failure).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 59 { slot + 2 } else { slot }
}

extern "system" fn sample_mask_x(_this: This, _mask: u64) {
    #[cfg(target_os = "macos")]
    crate::native::glue::sample_mask(_this, _mask);
}

/// Methods only newer titles' lists have. 0x490: the enhanced barrier
/// `(group count, groups)`, with 16-byte groups `(type, count, barriers)`
/// and 40-byte buffer barriers (title+0x95e0 builds them). 0x470 `(u64)`,
/// called from the title's state flush with its result unused: the GDK reference's
/// OMSetSampleMaskX, a quad sample mask.
/// Guess: in the 2026.10 reference Barrier is 0x488 and AllocateFromCommandAllocatorX 0x498, one
/// slot before where the title calls them (0x490, 0x4a0). So the title's layout has one method
/// more between OMSetSampleMaskX (0x470) and Barrier, and its OMSetFrontAndBackStencilRef would
/// be 0x498 (not bound: a call to it logs as a missing method).
const NEWER_METHODS: [(usize, *const ()); 3] = [
    (142, sample_mask_x as *const ()),
    (146, barrier_groups as *const ()),
    (148, allocate_upload as *const ()),
];

const fn list_table(newer: bool) -> [*const (); 160] {
    let mut f = object::d3d12_object(object::missing_table::<LIST, 160>());
    let mut i = 0;
    while i < METHODS.len() + MORE_METHODS.len() {
        let (slot, method) = if i < METHODS.len() {
            METHODS[i]
        } else {
            MORE_METHODS[i - METHODS.len()]
        };
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    let mut i = 0;
    while newer && i < NEWER_METHODS.len() {
        f[NEWER_METHODS[i].0] = NEWER_METHODS[i].1;
        i += 1;
    }
    f
}

/// Every slot up to the limit exists and logs, for the methods newer
/// titles add.
static LIST_FUNCTIONS: Table<160> = Table::new("list", list_table(false));
static NEWER_LIST_FUNCTIONS: Table<160> = Table::new("list", list_table(true));

#[cfg(test)]
mod layout_tests {
    /// The offsets the console's inline code uses (the kit's command-list class).
    #[test]
    fn the_inline_state_sits_where_the_console_keeps_it() {
        use std::mem::offset_of;
        assert_eq!(offset_of!(super::List, cpu_state), 0x140);
        assert_eq!(offset_of!(super::List, graphics_root_headers), 0x144);
        assert_eq!(offset_of!(super::List, compute_root_headers), 0x344);
        assert_eq!(offset_of!(super::List, pipeline_shadow), 0x544);
        assert_eq!(offset_of!(super::List, newer), 0x564);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::slot;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tracing::{Event, Metadata, Subscriber, span};

    /// A list's upload memory is a graphics block when the runtime gives them: the native host's
    /// GPU reads it at its CPU address (the ray-tracing structure builder's geometry descriptions;
    /// from the host heap they lay above 2^40, where it read zeros). Zeroed, and given back with
    /// the upload.
    #[cfg(not(windows))]
    #[test]
    fn upload_memory_is_a_graphics_block_and_is_zeroed() {
        use std::sync::Mutex;
        static HANDED: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        static FREED: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        // A block with its length in the 16 bytes before it, dirty, as a reused one is.
        fn alloc(len: usize, _align: usize) -> *mut u8 {
            let layout = std::alloc::Layout::from_size_align(len + 16, 16).unwrap();
            // SAFETY: a non-zero layout.
            let at = unsafe { std::alloc::alloc(layout) };
            // SAFETY: `len + 16` bytes.
            unsafe {
                at.cast::<usize>().write(len);
                at.add(16).write_bytes(0xAB, len);
            }
            HANDED.lock().unwrap().push(at as usize + 16);
            // SAFETY: inside the block.
            unsafe { at.add(16) }
        }
        fn free(at: *mut u8) {
            FREED.lock().unwrap().push(at as usize);
            // SAFETY: as `alloc` made it.
            unsafe {
                let start = at.sub(16);
                let len = start.cast::<usize>().read();
                std::alloc::dealloc(start, std::alloc::Layout::from_size_align(len + 16, 16).unwrap());
            }
        }
        // Whether `at` was pushed to `list` after its first `mark` entries. The allocator hands
        // a freed block straight back, so an address can be there already from earlier.
        fn since(list: &Mutex<Vec<usize>>, mark: usize, at: usize) -> bool {
            list.lock().unwrap()[mark..].contains(&at)
        }
        let len = |list: &Mutex<Vec<usize>>| list.lock().unwrap().len();
        crate::resource::use_graphics_blocks(alloc, free);
        let handed = len(&HANDED);
        let upload = Upload::new(100).unwrap();
        let at = upload.start();
        assert!(since(&HANDED, handed, at as usize), "not a graphics block: {at:p}");
        // SAFETY: 100 bytes of the upload.
        assert!(unsafe { std::slice::from_raw_parts(at, 100) }.iter().all(|&b| b == 0));
        let freed = len(&FREED);
        drop(upload);
        assert!(since(&FREED, freed, at as usize), "given back with the upload");
        // A list's reset gives it to the allocator it recorded with, whose reset frees it.
        let kept = Upload::new(64).unwrap();
        let at = kept.start() as usize;
        let freed = len(&FREED);
        give_to_allocator(0x1234_5000, vec![kept]);
        assert!(!since(&FREED, freed, at), "freed at the list's reset");
        allocator_frees(0x1234_5000);
        assert!(since(&FREED, freed, at), "kept past the allocator's reset");
    }

    #[test]
    fn dispatch_x_flags_say_when_the_counts_are_threads() {
        // The ray-tracing node writers' flags, with and without the 32-lane wave bit.
        assert!(thread_counts(0x20));
        assert!(thread_counts(0x8020));
        assert!(!thread_counts(0));
        assert!(!thread_counts(0x8000));
    }

    /// The GDK reference's `DispatchMeshX` launches (#40): flags 1 is an amplification launch
    /// whose argument address is an output, and a mesh launch has no argument address.
    #[test]
    fn dispatch_mesh_x_launches_follow_the_reference() {
        assert_eq!(mesh_x(0, 0, 0), MeshX::Mesh);
        assert_eq!(mesh_x(0, 0, 0x1_0000), MeshX::MeshWithPayload);
        assert_eq!(mesh_x(1, 0x2_0000, 0x3_0000), MeshX::Amplification);
        assert_eq!(mesh_x(1, 0, 0), MeshX::Amplification);
        // An argument address on a mesh launch is not records to read.
        assert_eq!(mesh_x(0, 0x2_0000, 0), MeshX::Malformed);
        assert_eq!(mesh_x(2, 0, 0), MeshX::Malformed);
    }

    /// Exercise the title-facing ABI and real descriptor lookup.
    #[cfg(target_os = "macos")]
    #[test]
    fn native_dsv_clear_rejects_rectangles_and_unrepresented_views() {
        // Looks at the list's commands as the calls record them: the direct recording.
        let _direct = crate::native::glue::direct_recording();
        if baremetal_metal::msc::converter_for_test().is_none() {
            return;
        }
        use crate::resource::{HeapProperties, ResourceDesc, create_committed};
        let null = std::ptr::null();
        let heap = [1u32, 0, 0, 0, 0];
        let mut allocator = null;
        assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), S_OK);
        let mut list = null;
        assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[0], &mut list), S_OK);
        let mut storage = [0u64; 14];
        let handle = storage.as_mut_ptr() as u64;
        let rect = Rect { left: 1, top: 1, right: 2, bottom: 2 };
        let release = |o| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        // Resource dimension, height, samples, mips, DSV dimension, full-clear support.
        for (dimension, height, samples, mips, view_dimension, supported) in [
            (3u64, 16, 1, 2, 3, true),
            (2, 1, 1, 2, 1, true),
            (3, 16, 4, 1, 5, false),
        ] {
            // Public D3D12_RESOURCE_DESC ABI: one layer, D32_FLOAT_S8X24_UINT,
            // ALLOW_DEPTH_STENCIL. Multisampled resources have just one mip.
            let desc = [dimension, 0, 16, height | (1 << 32) | (mips << 48),
                20 | (samples << 32), 0, 2];
            let mut resource = null;
            assert_eq!(create_committed(null, heap.as_ptr().cast::<HeapProperties>(), 0,
                desc.as_ptr().cast::<ResourceDesc>(), 0x10, null.cast(),
                &PAGEABLE_IIDS[0], &mut resource), S_OK);
            for flags in [1, 2, 3] {
                for (view, count, rectangles, expected) in [
                    (Some([20, view_dimension, 0, 0, 0, 0]), 1, &rect as *const Rect, false),
                    (Some([20, view_dimension, 0, 0, 0, 0]), 1, null.cast(), false),
                    (Some([20, view_dimension, 0, 1, 0, 0]), 0, null.cast(), supported),
                    (Some([20, view_dimension + 1, 0, 0, 1, 1]), 0, null.cast(), false),
                    (Some([20, 0, 0, 0, 0, 0]), 0, null.cast(), false),
                    (Some([20, view_dimension, 0, 0, 0, 0]), 0, &rect as *const Rect, supported),
                    (None, 0, null.cast(), supported),
                ] {
                    crate::native::glue::with_list(list, |_, l| l.list.reset()).expect("Metal device");
                    crate::descriptor::create_dsv(null, resource,
                        view.as_ref().map_or(null.cast(), std::ptr::from_ref), handle);
                    clear_dsv(list, handle, flags, 0.25, 173, count, rectangles);
                    let recorded = crate::native::glue::with_list(list, |_, l| !l.list.is_empty()).unwrap();
                    assert_eq!(recorded, expected, "dimension={dimension}, samples={samples}, flags={flags}, view={view:?}, count={count}");
                }
            }
            release(resource);
        }
        release(list);
        release(allocator);
    }

    struct PipelineBinds(Arc<AtomicUsize>);

    impl Subscriber for PipelineBinds {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.is_event()
                && metadata.target() == "baremetal_gpu::pipeline"
                && metadata.fields().field("pipeline").is_some()
                && metadata.fields().field("frame").is_some()
        }

        fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
            unreachable!()
        }

        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
        fn enter(&self, _: &span::Id) {}
        fn exit(&self, _: &span::Id) {}

        fn event(&self, event: &Event<'_>) {
            if self.enabled(event.metadata()) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    #[test]
    fn lists_bind_the_initial_pipeline_on_creation() {
        use crate::pipeline::{ComputeHead, create_compute};

        // A synthetic compute description matching the public ABI.
        #[repr(C)]
        struct ComputeDesc {
            root: This,
            code: *const u8,
            size: usize,
        }

        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(
            create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let desc = ListDesc {
            kind: 0,
            flags: 0,
            nodes: 0,
            barrier_batch: 0,
        };
        let bytes = [0xa5, 0xb6, 0xc7];
        let compute = ComputeDesc {
            root: null,
            code: bytes.as_ptr(),
            size: bytes.len(),
        };
        let compute = std::ptr::from_ref(&compute).cast::<ComputeHead>();
        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        let binds = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing::Dispatch::new(PipelineBinds(binds.clone()));

        tracing::dispatcher::with_default(&subscriber, || {
            for console in [false, true] {
                let create = |pipeline, out| {
                    if console {
                        create_list_x(null, &desc, allocator, pipeline, &LIST_IIDS[1], out)
                    } else {
                        create_list(null, 0, 0, allocator, pipeline, &LIST_IIDS[1], out)
                    }
                };
                let mut pipeline = null;
                let mut list = null;
                assert_eq!(
                    create_compute(null, compute, &PAGEABLE_IIDS[0], &mut pipeline),
                    S_OK
                );
                let before = binds.load(Ordering::Relaxed);

                assert_eq!(create(null, &mut list), S_OK);
                assert_eq!(binds.load(Ordering::Relaxed), before);
                assert_eq!(release(list), 0);

                assert_eq!(create(pipeline, &mut list), S_OK);
                assert_eq!(binds.load(Ordering::Relaxed), before + 1);
                assert_eq!(release(list), 0);
                assert_eq!(release(pipeline), 0);
            }
        });
        assert_eq!(release(allocator), 0);
    }

    /// List methods are traced and profiled as `list!<slot>`, apart from the device's.
    #[test]
    fn list_tables_are_named_list() {
        for table in [&LIST_FUNCTIONS, &NEWER_LIST_FUNCTIONS] {
            // SAFETY: a `Table`'s slots.
            assert_eq!(unsafe { crate::object::table_header(table.f.as_ptr()) }, (160, "list"));
        }
    }

    /// ClearUnorderedAccessViewUint/Float and DiscardResource come before
    /// the methods newer lists insert: the AMD upscaler calls them there.
    #[test]
    fn unordered_access_clears_have_the_same_slots_in_both_layouts() {
        for table in [&LIST_FUNCTIONS, &NEWER_LIST_FUNCTIONS] {
            assert_eq!(table.f[0x1a8 / 8], state::clear_unordered_uint as *const ());
            assert_eq!(
                table.f[0x1b0 / 8],
                state::clear_unordered_float as *const ()
            );
            // The empty ignored_state may have separate addresses in different codegen
            // units. Compare stored entries: DiscardResource uses the ignored root-signature
            // handler, rather than a fresh function-pointer coercion in this test's unit.
            assert_eq!(table.f[0x1b8 / 8], table.f[0x108 / 8]);
        }
    }

    #[test]
    fn every_inline_command_falls_back_to_the_table() {
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(
            create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut list = null;
        let hr = create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list);
        assert_eq!(hr, S_OK);
        // What the title's inline draw checks: put < draw limit.
        // SAFETY: the list is 0x560 bytes.
        let (put, draw_limit, api_limit) = unsafe {
            let at = |o: usize| list.cast::<u8>().add(o).cast::<u64>().read();
            (at(0x18), at(0x28), at(0x30))
        };
        assert!(put >= draw_limit && put >= api_limit);
        // The console's ID3D12GraphicsCommandList6, as the title asks.
        let mut same = null;
        assert_eq!(list_query(list, &LIST_IIDS[7], &mut same), S_OK);
        assert_eq!(same, list);
        assert_eq!(slot::<extern "system" fn(This) -> u32>(list, 0x10)(list), 1);
        assert_eq!(slot::<extern "system" fn(This) -> u32>(list, 0x40)(list), 0);
        assert_eq!(
            slot::<extern "system" fn(This) -> HRESULT>(list, 0x48)(list),
            S_OK
        );
        // List-owned upload memory: aligned, writable, below 2^40 (where
        // shaders find title memory), gone at reset.
        let p = allocate_upload(list, 40, 0x100);
        assert!(!p.is_null() && (p as usize).is_multiple_of(0x100));
        #[cfg(windows)]
        assert!((1 << 32..1 << 40).contains(&(p as usize)), "{p:p}");
        // SAFETY: 40 bytes were handed out.
        unsafe { p.write_bytes(0xab, 40) };
        assert!(
            allocate_upload(list, 8, 0x30).is_null(),
            "not a power of two"
        );
        assert_eq!(reset(list, allocator, null), S_OK);
        assert!(
            // SAFETY: the list is ours.
            unsafe { &(*list.cast::<List>()).uploads }
                .lock()
                .unwrap()
                .is_empty()
        );
        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        assert_eq!(release(list), 0);
        assert_eq!(release(allocator), 0);
    }

    /// An offset near `u64::MAX` must not overflow and write outside the
    /// query destination buffer.
    #[test]
    fn resolve_queries_rejects_overflowing_offset() {
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(
            create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut list = null;
        assert_eq!(
            create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list),
            S_OK
        );
        let buffer = crate::resource::test_buffer(64);
        // Used to overflow `offset + count * 8` (panic in debug, wrap in release).
        resolve_queries(list, null, 0, 0, 2, buffer, u64::MAX - 8);
        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        for object in [buffer, list, allocator] {
            assert_eq!(release(object), 0);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn optional_legacy_barrier_elision_keeps_hazards_and_split_ends() {
        let read = Barrier { kind: 0, flags: 0, first: std::ptr::null(), second: 0x82u64 << 32, last: 0x200 };
        assert!(native_barrier_orders(&read, false));
        assert!(!native_barrier_orders(&read, true));
        for flags in [1, 2, 4] {
            assert_eq!(native_barrier_orders(&Barrier { flags, ..read }, true), flags != 1);
        }
        for state in [0, 4, 8, 0x10, 0x100, 0x400, 0x1000, 0x400000, 0x80000000] {
            assert!(native_barrier_orders(&Barrier { last: state, ..read }, true));
            assert!(native_barrier_orders(&Barrier { second: state << 32, ..read }, true));
        }
        assert!(native_barrier_orders(&Barrier { kind: 1, ..read }, true));
        assert!(native_barrier_orders(&UAV_BARRIER, true));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn barriers_and_syncs_mark_the_native_list_while_discard_and_split_begin_do_not() {
        // Looks at the list's commands as the calls record them: the direct recording.
        let _direct = crate::native::glue::direct_recording();
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), S_OK);
        let mut list = null;
        assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list), S_OK);
        let cmds_len = || {
            crate::native::glue::with_list(list, |_, l| l.list.cmd_count()).expect("Metal device")
        };
        let reset_cmds = || {
            crate::native::glue::with_list(list, |_, l| l.list.reset()).expect("Metal device");
        };

        // Split-barrier BEGIN_ONLY does not order yet; UAV / transition completion does, and deduplicates.
        reset_cmds();
        let split_begin = Barrier { kind: 0, flags: 1, first: null, second: 0, last: 0 };
        barrier(list, 1, &split_begin);
        assert_eq!(cmds_len(), 0);
        barrier(list, 1, &UAV_BARRIER);
        barrier(list, 1, &UAV_BARRIER);
        assert_eq!(cmds_len(), 1);

        // Enhanced barriers: `sync_before == 0` texture init does not order; `sync_before != 0` and buffer/global do.
        reset_cmds();
        let tex_init = TextureBarrier {
            sync_before: 0,
            sync_after: 4,
            access_before: 0,
            access_after: 2,
            layout_before: u32::MAX,
            layout_after: 1,
            resource: null,
            subresources: [0; 6],
            flags: 0,
        };
        let g_init = BarrierGroup { kind: 1, count: 1, barriers: (&raw const tex_init).cast() };
        barrier_groups(list, 1, (&raw const g_init).cast());
        assert_eq!(cmds_len(), 0);

        let tex_sync = TextureBarrier { sync_before: 8, ..tex_init };
        let g_sync = BarrierGroup { kind: 1, count: 1, barriers: (&raw const tex_sync).cast() };
        barrier_groups(list, 1, (&raw const g_sync).cast());
        assert_eq!(cmds_len(), 1);

        reset_cmds();
        let dummy_buf = [0u8; 40];
        let g_buf = BarrierGroup { kind: 2, count: 1, barriers: dummy_buf.as_ptr() };
        barrier_groups(list, 1, (&raw const g_buf).cast());
        assert_eq!(cmds_len(), 1);

        // Console pipeline syncs (`0x418` / `0x420`) record a barrier.
        reset_cmds();
        sync(list, 1, 0, 0, 0);
        assert_eq!(cmds_len(), 1);

        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        assert_eq!(release(list), 0);
        assert_eq!(release(allocator), 0);
    }

    /// Teardown on `Release` must run only after the atomic `1 -> 0` decrement,
    /// never while `refs` is still live (otherwise a racing `AddRef` keeps a
    /// torn-down object alive).
    #[cfg(not(windows))]
    #[test]
    fn allocator_release_tears_down_only_after_last_ref_decrement() {
        use std::sync::atomic::{AtomicU32, Ordering};

        static SEEN_REFS: AtomicU32 = AtomicU32::new(u32::MAX);
        fn probe_free(at: *mut u8) {
            let allocator: This = at.cast();
            let current = crate::object::refs(allocator);
            SEEN_REFS.store(current, Ordering::SeqCst);
            if current != 0 {
                // The object is still alive: a concurrent `AddRef` keeps it
                // alive past the teardown that already freed its uploads.
                crate::object::add_ref(allocator);
            }
        }

        SEEN_REFS.store(u32::MAX, Ordering::SeqCst);
        let mut allocator = std::ptr::null();
        assert_eq!(
            create_allocator(std::ptr::null(), 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        give_to_allocator(
            allocator as usize,
            vec![Upload {
                block: Vec::new(),
                graphics: Some((allocator.cast_mut().cast(), probe_free)),
            }],
        );
        let release = slot::<extern "system" fn(This) -> u32>(allocator, 0x10);
        let remaining = release(allocator);
        let seen = SEEN_REFS.load(Ordering::SeqCst);
        if remaining > 0 {
            // Release the extra reference taken during the buggy teardown so the
            // allocator box is not leaked if the assertion below fails.
            assert_eq!(release(allocator), 0);
        }
        assert_eq!(
            seen, 0,
            "allocator teardown ran while refs was still {seen} (remaining after Release: {remaining})"
        );
        assert_eq!(remaining, 0);
    }

    /// Two threads concurrently releasing the last two references of a list or
    /// allocator must still run teardown once on the `1 -> 0` transition
    /// (neither skipping teardown when both observe `refs == 2`).
    #[cfg(not(windows))]
    #[test]
    fn concurrent_list_and_allocator_release_always_runs_teardown() {
        use std::sync::Barrier;
        use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

        static FREED: AtomicUsize = AtomicUsize::new(0);
        fn count_free(_: *mut u8) {
            FREED.fetch_add(1, Ordering::SeqCst);
        }

        const ROUNDS: usize = 500;
        let start = Barrier::new(2);
        let done = Barrier::new(2);
        let target = AtomicUsize::new(0);
        let worker_ret = AtomicU32::new(u32::MAX);
        let mut failure: Option<String> = None;

        std::thread::scope(|s| {
            s.spawn(|| loop {
                start.wait();
                let ptr = target.load(Ordering::Acquire);
                if ptr == 0 {
                    break;
                }
                let obj = ptr as This;
                let release = slot::<extern "system" fn(This) -> u32>(obj, 0x10);
                worker_ret.store(release(obj), Ordering::Release);
                done.wait();
            });

            for round in 0..ROUNDS {
                FREED.store(0, Ordering::SeqCst);
                let null = std::ptr::null();
                let mut allocator = null;
                assert_eq!(
                    create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
                    S_OK
                );
                let mut list = null;
                assert_eq!(
                    create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list),
                    S_OK
                );
                // SAFETY: `list` is one of our lists.
                unsafe { &(*list.cast::<List>()).uploads }
                    .lock()
                    .unwrap()
                    .push(Upload {
                        block: Vec::new(),
                        graphics: Some((std::ptr::null_mut(), count_free)),
                    });
                assert_eq!(crate::object::add_ref(list), 2);
                assert_eq!(crate::object::add_ref(allocator), 2);

                // Race the final two `Release` calls on `list`.
                target.store(list as usize, Ordering::Release);
                let list_release_fn = slot::<extern "system" fn(This) -> u32>(list, 0x10);
                start.wait();
                let main_ret = list_release_fn(list);
                done.wait();
                let mut rets = [main_ret, worker_ret.load(Ordering::Acquire)];
                rets.sort_unstable();
                assert_eq!(rets, [0, 1]);
                let freed_after_list = FREED.load(Ordering::SeqCst);
                if freed_after_list != 0 {
                    // Clean up the allocator before failing.
                    let alloc_rel = slot::<extern "system" fn(This) -> u32>(allocator, 0x10);
                    assert_eq!(alloc_rel(allocator), 1);
                    assert_eq!(alloc_rel(allocator), 0);
                    failure = Some(format!(
                        "round {round}: list upload was dropped on list Release instead of handed to allocator (freed={freed_after_list})"
                    ));
                    break;
                }

                // Race the final two `Release` calls on `allocator`.
                target.store(allocator as usize, Ordering::Release);
                let alloc_release_fn = slot::<extern "system" fn(This) -> u32>(allocator, 0x10);
                start.wait();
                let main_ret = alloc_release_fn(allocator);
                done.wait();
                let mut rets = [main_ret, worker_ret.load(Ordering::Acquire)];
                rets.sort_unstable();
                assert_eq!(rets, [0, 1]);
                let freed_after_alloc = FREED.load(Ordering::SeqCst);
                if freed_after_alloc != 1 {
                    allocator_frees(allocator as usize);
                    failure = Some(format!(
                        "round {round}: allocator teardown was skipped on concurrent Release (freed={freed_after_alloc})"
                    ));
                    break;
                }
            }

            target.store(0, Ordering::Release);
            start.wait();
        });

        if let Some(msg) = failure {
            panic!("{msg}");
        }
    }

    /// The pass trace's `kind=title-barrier` line says which title barrier was called, on what,
    /// and whether the host kept it (#329: is there a barrier between two dispatches?).
    #[cfg(target_os = "macos")]
    #[test]
    fn the_pass_trace_describes_each_title_barrier_and_whether_it_is_kept() {
        let uav = Barrier { kind: 2, flags: 0, first: std::ptr::null(), second: 0, last: 0 };
        let begin = Barrier { kind: 0, flags: 1, first: 0x1000 as This, second: 0x8 << 32, last: 0x800 };
        assert_eq!(
            describe_barriers(&[uav, begin], true),
            "api=ResourceBarrier kept=true b=[uav:f0:0x0 t0x8>0x800:f1:0x1000]"
        );
        let mut buffer = [0u8; 40];
        buffer[..16].copy_from_slice(&[0x10u32, 0x10, 0x8, 0x8].map(u32::to_le_bytes).concat());
        buffer[16..24].copy_from_slice(&0x2000usize.to_le_bytes());
        let global = [0u32, 0x10, 0, 0x8];
        let groups = [
            BarrierGroup { kind: 2, count: 1, barriers: buffer.as_ptr() },
            BarrierGroup { kind: 0, count: 1, barriers: global.as_ptr().cast() },
        ];
        assert_eq!(
            describe_groups(&groups, true),
            "api=Barrier kept=true g=[buffer:1{s0x10>0x10 a0x8>0x8 0x2000;} global:1{s0x0>0x10 a0x0>0x8 0x0;} ]"
        );
    }
}
