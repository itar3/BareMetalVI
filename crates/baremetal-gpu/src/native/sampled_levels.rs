//! The finest title mip level each texture's shader-resource views may sample.
//!
//! A title streaming a texture's finer mips out keeps samples off them with each view's
//! `ResourceMinLODClamp` (and `MostDetailedMip`), and places other resources in the memory those
//! mips had. A level no view can sample holds nothing the title shows.

use super::{DescriptorBackend, NativeHost};
use crate::native::descriptors::{Decoded, decode};
use baremetal_backend::resources::HeapKind;
use baremetal_core::fast_hash::HashMap;

/// Every title texture a resource heap entry shows now: how many entries show it, and the finest
/// title level any of them may sample (`first + floor(clamp)`, in the texture's own levels).
/// Entries the title no longer uses but has not overwritten count too.
pub(crate) fn finest_sampled<B: DescriptorBackend>(host: &NativeHost<B>) -> HashMap<usize, (u32, u32)> {
    let mut out: HashMap<usize, (u32, u32)> = HashMap::default();
    let resources = host.resources.borrow();
    for heap in host.heaps.borrow().iter() {
        if heap.kind != HeapKind::Resource {
            continue;
        }
        let step = NativeHost::<B>::step(heap.kind);
        for (index, key) in heap.shown_entries() {
            let Some(view) = crate::descriptor::view(heap.start + index as u64 * step) else { continue };
            let level = match decode(&view, &resources) {
                Some(Decoded::Image { resource, mips, min_lod, .. }) if resource == key => {
                    mips.map_or(0, |(first, _)| first) + min_lod.floor() as u32
                }
                _ => continue,
            };
            let e = out.entry(key).or_insert((0, u32::MAX));
            e.0 += 1;
            e.1 = e.1.min(level);
        }
    }
    out
}

/// The finest title level any resource heap entry showing texture `key` may sample; `None` when no
/// entry shows it. An entry whose record cannot be decoded counts as level 0.
pub(crate) fn finest_sampled_of<B: DescriptorBackend>(host: &NativeHost<B>, key: usize) -> Option<u32> {
    let resources = host.resources.borrow();
    let mut finest: Option<u32> = None;
    for heap in host.heaps.borrow().iter() {
        if heap.kind != HeapKind::Resource {
            continue;
        }
        let step = NativeHost::<B>::step(heap.kind);
        for index in heap.entries_of(key) {
            let level = crate::descriptor::view(heap.start + index as u64 * step)
                .and_then(|view| match decode(&view, &resources) {
                    Some(Decoded::Image { resource, mips, min_lod, .. }) if resource == key => {
                        Some(mips.map_or(0, |(first, _)| first) + min_lod.floor() as u32)
                    }
                    _ => None,
                })
                .unwrap_or(0);
            finest = Some(finest.map_or(level, |f| f.min(level)));
            if level == 0 {
                return finest;
            }
        }
    }
    finest
}

/// The host writes an entry showing texture `resource` through a view of title levels `mips` (from
/// the first, with a minimum LOD clamp `min_lod` in the view's levels): with
/// `BAREMETAL_TEXTURE_SAMPLED_LEVELS=1`, a view that may sample a level the copy was made without is
/// noted, and the copy is made again with it at the next sync ([`NativeHost::take_finer`]).
pub(super) fn note_view<B: DescriptorBackend>(host: &NativeHost<B>, resource: usize, mips: Option<(u32, u32)>, min_lod: f32) {
    if !crate::native::shaders::sampled_levels_on() {
        return;
    }
    let finest = mips.map_or(0, |(first, _)| first as usize) + min_lod.max(0.0).floor() as usize;
    if finest < host.dropped_count(resource) {
        host.finer.borrow_mut().push(resource);
    }
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// Textures an entry may sample levels of that their copy was made without, noted since the
    /// last call ([`note_view`]), each once.
    pub(crate) fn take_finer(&self) -> Vec<usize> {
        let mut keys = std::mem::take(&mut *self.finer.borrow_mut());
        keys.sort_unstable();
        keys.dedup();
        keys
    }
}

/// The samplers in sampler heaps now: how many, how many with a minimum LOD above 0, and how many
/// with a maximum LOD below 15 (`BAREMETAL_TRACE_MEMORY`): a sampler's own limits apply from a
/// trimmed copy's first level, not the title's.
pub(crate) fn sampler_limits<B: DescriptorBackend>(host: &NativeHost<B>) -> (u32, u32, u32, String) {
    let resources = host.resources.borrow();
    let (mut all, mut min_above, mut max_below) = (0, 0, 0);
    let mut values: std::collections::BTreeMap<(u32, u32), u32> = Default::default();
    for heap in host.heaps.borrow().iter() {
        if heap.kind != HeapKind::Sampler {
            continue;
        }
        let step = NativeHost::<B>::step(heap.kind);
        for index in 0..heap.count.min(4096) {
            let Some(view) = crate::descriptor::view(heap.start + index as u64 * step) else { continue };
            if let Some(Decoded::Sampler { desc, .. }) = decode(&view, &resources) {
                all += 1;
                min_above += u32::from(desc.lod_min > 0.0);
                max_below += u32::from(desc.lod_max < 15.0);
                *values.entry((desc.lod_min.to_bits(), desc.lod_max.to_bits())).or_default() += 1;
            }
        }
    }
    let values = values.iter().map(|(&(lo, hi), n)| format!("{}..{} x{n}", f32::from_bits(lo), f32::from_bits(hi))).collect::<Vec<_>>().join(" ");
    (all, min_above, max_below, values)
}
