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
        // SAFETY: changes only the calling thread's scheduling class.
        unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
    }
}

pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};
pub use switch::{env_flag, env_on};

pub mod fast_hash;
