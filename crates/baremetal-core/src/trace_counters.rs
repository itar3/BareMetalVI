//! Counters one crate keeps and another's trace reports.

use std::sync::atomic::AtomicI64;

/// `BAREMETAL_TRACE_MEMORY`: the title's live C runtime heap blocks (`malloc` and kin in
/// `baremetal-hle`'s UCRT) and their bytes as `malloc_size` counts them; zero unless the trace
/// is on.
pub static TITLE_CRT_HEAP: [AtomicI64; 2] = [const { AtomicI64::new(0) }; 2];
