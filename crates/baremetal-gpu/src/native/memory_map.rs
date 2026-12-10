//! `BAREMETAL_TRACE_MEMORY`: what the host knows of the title memory GPU work names by address
//! (the memory census, `textures/memory_trace.rs`): the ranges heap entries show as buffer views
//! (shader-resource, unordered-access and constant buffer views over title memory), and the ranges
//! span buffers show (views crossing a pool window's end).

use super::{DescriptorBackend, NativeHost};

/// The title ranges `(address, bytes)` the resource heaps' entries show as buffer views over title
/// memory now, and the ranges of the span buffers.
pub(crate) fn gpu_buffer_ranges<B: DescriptorBackend>(host: &NativeHost<B>) -> (Vec<(u64, u64)>, Vec<(u64, u64)>) {
    let mut views = Vec::new();
    for heap in host.heaps.borrow().iter() {
        for (_, &(addr, len, _)) in heap.title_views.borrow().iter() {
            if addr != 0 && len != 0 {
                views.push((addr, len));
            }
        }
    }
    let spans = host.spans.borrow().keys().map(|&(start, size)| (start as u64, size as u64)).collect();
    (views, spans)
}
