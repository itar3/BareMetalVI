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

/// The calling thread took TITLE.
pub fn holder_set() {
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
