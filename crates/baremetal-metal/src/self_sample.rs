//! Local diagnostic `BAREMETAL_SELF_SAMPLE=<file>`: where the thread holding TITLE spends its time.
//!
//! A thread of its own wakes about every millisecond and, when a thread holds TITLE, stops it
//! (`thread_suspend`), reads its registers, walks its frame-pointer chain with checked reads
//! (`mach_vm_read_overwrite`: a bad frame pointer ends the walk instead of faulting) and lets it
//! go. Nothing is allocated while the holder is stopped (it may hold the allocator's lock). The
//! stacks are kept as return addresses and written as folded stacks (`a;b;c count`, leaf first)
//! every 20 s, with the main image's slide on the first line for `atos -l`. No external tool
//! attaches to the process.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// The Mach port of the thread holding TITLE, 0 when none does.
static HOLDER: AtomicU32 = AtomicU32::new(0);

fn path() -> Option<&'static str> {
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    PATH.get_or_init(|| std::env::var("BAREMETAL_SELF_SAMPLE").ok().filter(|p| !p.is_empty())).as_deref()
}

/// `BAREMETAL_SAMPLE_ALL=<file>[,<from s>,<to s>]`: every thread's stack (the title's own threads
/// included), about every 5 ms between the two times after the first TITLE take, kept by thread
/// (port and name) and written as folded stacks (`T<port>:<name>;a;b;c count`, leaf first) every
/// 10 s, after a header of the loaded images and their load addresses for `atos -o <image> -l`.
fn sample_all() -> Option<&'static (String, f64, f64)> {
    static ALL: OnceLock<Option<(String, f64, f64)>> = OnceLock::new();
    ALL.get_or_init(|| {
        let v = std::env::var("BAREMETAL_SAMPLE_ALL").ok().filter(|p| !p.is_empty())?;
        let mut parts = v.split(',');
        let path = parts.next()?.to_owned();
        let from = parts.next().and_then(|x| x.trim().parse().ok()).unwrap_or(0.0);
        let to = parts.next().and_then(|x| x.trim().parse().ok()).unwrap_or(f64::MAX);
        Some((path, from, to))
    })
    .as_ref()
}

/// LOCAL DIAG: whether a sampler wants the TITLE holder (also with frame-time tracing off).
pub fn on() -> bool {
    path().is_some() || sample_all().is_some()
}

/// The calling thread took TITLE.
pub fn holder_set() {
    if let Some(all) = sample_all() {
        static ALL_STARTED: std::sync::Once = std::sync::Once::new();
        ALL_STARTED.call_once(|| {
            let all = all.clone();
            let _ = std::thread::Builder::new().name("sample-all".into()).spawn(move || run_all(all));
        });
    }
    if path().is_none() {
        return;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("self-sample".into()).spawn(run);
    });
    // SAFETY: the calling thread's own port; no reference is taken.
    HOLDER.store(unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) }, Ordering::Release);
}

/// The calling thread lets go of TITLE.
pub fn holder_clear() {
    if path().is_some() {
        HOLDER.store(0, Ordering::Release);
    }
}

#[repr(C)]
#[derive(Default)]
struct ArmThreadState64 {
    x: [u64; 29],
    fp: u64,
    lr: u64,
    sp: u64,
    pc: u64,
    cpsr: u32,
    pad: u32,
}

const ARM_THREAD_STATE64: i32 = 6;
const ARM_THREAD_STATE64_COUNT: u32 = (std::mem::size_of::<ArmThreadState64>() / 4) as u32;
const DEPTH: usize = 64;

unsafe extern "C" {
    fn thread_suspend(thread: u32) -> i32;
    fn thread_resume(thread: u32) -> i32;
    fn thread_get_state(thread: u32, flavor: i32, state: *mut u32, count: *mut u32) -> i32;
    fn mach_vm_read_overwrite(task: u32, address: u64, size: u64, data: u64, out: *mut u64) -> i32;
    fn _dyld_get_image_vmaddr_slide(index: u32) -> isize;
    static mach_task_self_: u32;
}

/// Two words at `at` (a frame record: the caller's frame pointer, the return address), or `None`
/// where they cannot be read.
fn frame(at: u64) -> Option<[u64; 2]> {
    if at == 0 || at % 8 != 0 {
        return None;
    }
    let mut out = [0u64; 2];
    let mut got = 0u64;
    // SAFETY: a checked read of this task's memory into `out` (16 bytes).
    let r = unsafe { mach_vm_read_overwrite(mach_task_self_, at, 16, out.as_mut_ptr() as u64, &mut got) };
    (r == 0 && got == 16).then_some(out)
}

unsafe extern "C" {
    fn task_threads(task: u32, list: *mut *mut u32, count: *mut u32) -> i32;
    fn vm_deallocate(task: u32, address: usize, size: usize) -> i32;
    fn mach_port_deallocate(task: u32, name: u32) -> i32;
    fn _dyld_image_count() -> u32;
    fn _dyld_get_image_name(index: u32) -> *const std::ffi::c_char;
    fn _dyld_get_image_header(index: u32) -> *const std::ffi::c_void;
}

/// Thread `port`'s stack into `pcs` (leaf first): stopped, its registers read, its frame-pointer
/// chain walked with checked reads, let go. Nothing is allocated meanwhile. The frames read.
fn stack_of(port: u32, pcs: &mut [u64; DEPTH]) -> usize {
    let mut n = 0;
    // SAFETY: a thread of this process, stopped and let go here; between the two only its
    // registers are read and its stack through checked reads, and nothing is allocated.
    unsafe {
        if thread_suspend(port) != 0 {
            return 0;
        }
        let mut state = ArmThreadState64::default();
        let mut count = ARM_THREAD_STATE64_COUNT;
        if thread_get_state(port, ARM_THREAD_STATE64, (&raw mut state).cast(), &mut count) == 0 {
            pcs[0] = state.pc;
            pcs[1] = state.lr;
            n = 2;
            let mut fp = state.fp;
            while n < DEPTH {
                let Some([prev, ret]) = frame(fp) else { break };
                if ret == 0 {
                    break;
                }
                pcs[n] = ret;
                n += 1;
                if prev <= fp {
                    break;
                }
                fp = prev;
            }
        }
        thread_resume(port);
    }
    n
}

/// The name of the thread whose Mach port is `port`, if it has one.
fn thread_name(port: u32) -> String {
    let mut buf = [0u8; 64];
    // SAFETY: plain pthread queries for a thread of this process; the name is copied into `buf`.
    unsafe {
        let t = libc::pthread_from_mach_thread_np(port);
        if t == 0 || libc::pthread_getname_np(t, buf.as_mut_ptr().cast(), buf.len()) != 0 {
            return String::new();
        }
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).replace([';', ' '], "_")
}

fn run_all((path, from, to): (String, f64, f64)) {
    let start = std::time::Instant::now();
    let me = unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) };
    let mut stacks: HashMap<(u32, Vec<u64>), u64> = HashMap::new();
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut pcs = [0u64; DEPTH];
    let mut last_write = std::time::Instant::now();
    let mut rounds = 0u64;
    let mut done = false;
    while !done {
        std::thread::sleep(std::time::Duration::from_millis(5));
        let at = start.elapsed().as_secs_f64();
        if at < from {
            continue;
        }
        done = at > to;
        if !done {
            let (mut list, mut count) = (std::ptr::null_mut::<u32>(), 0u32);
            // SAFETY: the kernel hands back an array of this task's thread ports.
            if unsafe { task_threads(mach_task_self_, &mut list, &mut count) } == 0 && !list.is_null() {
                // SAFETY: `count` ports the kernel wrote.
                let ports: Vec<u32> = unsafe { std::slice::from_raw_parts(list, count as usize) }.to_vec();
                // SAFETY: the array the kernel allocated, and the send rights it gave.
                unsafe {
                    vm_deallocate(mach_task_self_, list as usize, count as usize * 4);
                }
                rounds += 1;
                for &port in &ports {
                    if port != me {
                        let n = stack_of(port, &mut pcs);
                        if n > 0 {
                            *stacks.entry((port, pcs[..n].to_vec())).or_insert(0) += 1;
                            names.entry(port).or_insert_with(|| thread_name(port));
                        }
                    }
                    // SAFETY: a send right task_threads gave.
                    unsafe { mach_port_deallocate(mach_task_self_, port) };
                }
            }
        }
        if done || last_write.elapsed().as_secs() >= 10 {
            last_write = std::time::Instant::now();
            let mut text = format!("# rounds {rounds} from {from} to {to}\n");
            // SAFETY: dyld's own image list, read as it is.
            unsafe {
                for i in 0.._dyld_image_count() {
                    let name = _dyld_get_image_name(i);
                    if name.is_null() {
                        continue;
                    }
                    let name = std::ffi::CStr::from_ptr(name).to_string_lossy();
                    text.push_str(&format!("# image {:#x} {}\n", _dyld_get_image_header(i) as usize, name));
                }
            }
            for ((port, stack), count) in &stacks {
                let s: Vec<String> = stack.iter().map(|a| format!("{a:#x}")).collect();
                let name = names.get(port).map_or("", String::as_str);
                text.push_str(&format!("T{port}:{name};{} {count}\n", s.join(";")));
            }
            let _ = std::fs::write(&path, text);
        }
    }
}

fn run() {
    let Some(path) = path() else { return };
    let mut stacks: HashMap<Vec<u64>, u64> = HashMap::new();
    let (mut sampled, mut idle) = (0u64, 0u64);
    let mut last_write = std::time::Instant::now();
    let mut pcs = [0u64; DEPTH];
    loop {
        std::thread::sleep(std::time::Duration::from_micros(900));
        let port = HOLDER.load(Ordering::Acquire);
        let me = unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) };
        if port == 0 || port == me {
            idle += 1;
        } else {
            let mut n = 0;
            // SAFETY: a thread of this process, stopped and let go here; between the two only its
            // registers are read and its stack through checked reads, and nothing is allocated.
            unsafe {
                if thread_suspend(port) == 0 {
                    let mut state = ArmThreadState64::default();
                    let mut count = ARM_THREAD_STATE64_COUNT;
                    if thread_get_state(port, ARM_THREAD_STATE64, (&raw mut state).cast(), &mut count) == 0 {
                        pcs[0] = state.pc;
                        pcs[1] = state.lr;
                        n = 2;
                        let mut fp = state.fp;
                        while n < DEPTH {
                            let Some([prev, ret]) = frame(fp) else { break };
                            if ret == 0 {
                                break;
                            }
                            pcs[n] = ret;
                            n += 1;
                            if prev <= fp {
                                break;
                            }
                            fp = prev;
                        }
                    }
                    thread_resume(port);
                }
            }
            if n > 0 {
                sampled += 1;
                *stacks.entry(pcs[..n].to_vec()).or_insert(0) += 1;
            }
        }
        if last_write.elapsed().as_secs() >= 20 && sampled > 0 {
            last_write = std::time::Instant::now();
            // SAFETY: plain dyld query for the main image.
            let slide = unsafe { _dyld_get_image_vmaddr_slide(0) };
            let mut text = format!("# slide {slide:#x} samples {sampled} idle {idle}\n");
            for (stack, count) in &stacks {
                let s: Vec<String> = stack.iter().map(|a| format!("{a:#x}")).collect();
                text.push_str(&format!("{} {count}\n", s.join(";")));
            }
            let _ = std::fs::write(path, text);
        }
    }
}
