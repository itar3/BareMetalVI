//! Shared plumbing for every baremetal crate and tool.
//!
//! * [`config`]: where the user's files live (never inside the repository).
//! * [`policy`]: the runtime half of rule #1, refusing to write
//!   game-derived data into the source tree.
//! * [`logging`]: one tracing setup for all binaries.
//! * [`switch`]: on/off `BAREMETAL_*` environment switches (`env_on!`).
//! * [`switches`]: the registry of every `BAREMETAL_*` switch (`docs/switches.md`).
//! * [`trace_counters`]: counters one crate keeps for another's trace.

pub mod config;
pub mod logging;
pub mod policy;
pub mod switch;
pub mod switches;
pub mod trace_counters;

/// `BAREMETAL_HOST_QOS=1` (#609): puts the calling host thread (one of those that drive a frame: native
/// submit and host, probes, texture scan, drawables) in the user-interactive QoS class on macOS. The
/// title's threads keep `BAREMETAL_TITLE_QOS`: promoting all of them starved these threads on an M4 Pro
/// (4.4 fps to 0.1). Elsewhere, and with the switch off, it does nothing.
pub fn promote_host_thread() {
    #[cfg(target_os = "macos")]
    if switches::HOST_QOS.on() {
        /// `QOS_CLASS_USER_INTERACTIVE` in <sys/qos.h>.
        const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(qos: u32, relative_priority: i32) -> i32;
        }
        lift_default_role();
        // SAFETY: changes only the calling thread's scheduling class.
        unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
    }
}

/// With `BAREMETAL_HOST_QOS` (7 Dec): a process in the default Darwin role (one started from a background
/// session, or headless: no window ever makes it focal) has every thread capped at the default QoS (base
/// priority 31): user-interactive asks succeed and do nothing. Such a process takes the role a frontmost app
/// has (UI_FOCAL: user-interactive threads at 47, also those promoted before). A role the system gave (a
/// window's focal or non-focal role) is left as it is. Checked at each host thread's start: the app's own
/// start-up can set the role back to the default.
#[cfg(target_os = "macos")]
fn lift_default_role() {
    /// `PRIO_DARWIN_ROLE`, `PRIO_DARWIN_ROLE_DEFAULT` and `PRIO_DARWIN_ROLE_UI_FOCAL` in <sys/resource.h>.
    const PRIO_DARWIN_ROLE: i32 = 6;
    const ROLE_DEFAULT: i32 = 0;
    const ROLE_UI_FOCAL: i32 = 1;
    unsafe extern "C" {
        fn getpriority(which: i32, who: u32) -> i32;
        fn setpriority(which: i32, who: u32, prio: i32) -> i32;
    }
    // SAFETY: reads and sets the calling process's own role.
    let role = unsafe { getpriority(PRIO_DARWIN_ROLE, 0) };
    if role == ROLE_DEFAULT {
        let rc = unsafe { setpriority(PRIO_DARWIN_ROLE, 0, ROLE_UI_FOCAL) };
        static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            eprintln!("baremetal: process role was the default (QoS capped at default): set to UI focal (rc {rc}, BAREMETAL_HOST_QOS)");
        }
    }
}

pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};
pub use switch::{env_flag, env_on};

pub mod fast_hash;
pub mod heap_profile;
