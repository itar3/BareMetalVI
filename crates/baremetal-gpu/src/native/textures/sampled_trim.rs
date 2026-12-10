//! `BAREMETAL_TEXTURE_SAMPLED_LEVELS=1`: a texture copy holds only the levels the title's views may
//! sample.
//!
//! The title streams a texture's finer mips out: each shader-resource view's `ResourceMinLODClamp`
//! (and `MostDetailedMip`) keeps samples off them, and other resources are placed in their memory.
//! The console then holds nothing for those levels. A copy made with every mapped level held them
//! all: in the headless intro's heavy shots (Series S profile, 5 Dec) 3.4-4.3 GiB of the 4.6-5.8
//! GiB of copies of sampled title textures were levels no view could sample, which with the pools
//! kept macOS's wired memory near Metal's working-set limit (GPU time-outs, paging).
//!
//! A copy is made, or made again, without the leading levels finer than the finest any heap entry
//! showing it may sample ([`finest_sampled_of`]): a new copy at the sync after it was made, before
//! its first fill (its levels hold nothing shown yet), and a filled one once that level has stayed
//! the same for [`STEADY`] (a texture the title is streaming in lowers its clamp a level at a time);
//! and with them
//! again as soon as an entry may sample them: the host notes such an entry when it writes it
//! ([`NativeHost::take_finer`]), and the copy is made again at the next sync, filled from title
//! memory, and shown before a submission that names it is encoded ([`Title::remake_copy`]). Until
//! then such an entry reads the copy's first level, as the title's own clamp was a moment before.
//!
//! The shaders answer in the title's levels (`emit`'s `Options::view_level_shift`, keyed by the
//! same switch): size queries, samples at an explicit level, loads at a level and LOD queries see
//! the title's levels, and only textures whose sides are multiples of `2^levels` left off are
//! trimmed, so a size query of a level the copy lacks is exact. Not answered so: a sampler's own
//! `MinLOD`/`MaxLOD` apply from the copy's first level (a sampler limit above 0, or below the
//! view's clamp, moves by the levels left off).
//!
//! [`NativeHost::take_finer`]: crate::native::host::NativeHost::take_finer

use super::{TextureInfo, UNORDERED_ACCESS, host_texture_bytes, unmapped_leading_mips};
use crate::native::host::DescriptorBackend;
use crate::native::host::sampled_levels::finest_sampled_of;
use crate::native::memory::PoolTable;
use crate::native::title::Title;
use baremetal_backend::resources::PresentBackend;
use baremetal_formats::texture::Dimension;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long the levels a filled copy should hold must have stayed the same, fewer than it has,
/// before it is made without the rest: a camera turn that streams a mip out and back in leaves it
/// alone. 8 s left a new shot's copies whole through its heaviest seconds (s4: -0.3 GB wired there
/// against -2.9 GB with new copies trimmed at once and 2 s).
pub(crate) const STEADY: Duration = Duration::from_secs(3);

/// How often copies are checked, and for how long at most each time (the checks of a round go on at
/// the next): a round of the heavy shots' ~30,000 copies (~0.5 us each) takes ~2.5 s, for ~0.6% of
/// the title's time. Checked at every sync (a frame has dozens), a 400 us share cost 12% (s3).
const CHECK_EVERY: Duration = Duration::from_millis(50);
const CHECK_FOR: Duration = Duration::from_micros(300);

/// A copy made again with levels this soon after it was made without them counts as churn in the log.
const SOON: Duration = Duration::from_secs(30);

/// How often the counts are logged.
const LOG_EVERY: Duration = Duration::from_secs(10);

/// What the title keeps for the trimming.
#[derive(Default)]
pub(crate) struct State {
    /// Copies still to check in this round, last first.
    queue: Vec<usize>,
    /// Copies seen holding levels no view samples: the levels to leave off then, and since when that
    /// has not changed.
    seen: HashMap<usize, (usize, Instant)>,
    /// When copies were last made without levels, for the churn count ([`SOON`]).
    trimmed_at: HashMap<usize, Instant>,
    /// Copies made since the last sync ([`Title::note_new_copy`]): checked at the next, when the
    /// entries that name them show them.
    fresh: Vec<usize>,
    /// [`STEADY`], shorter in tests, which also check at every sync ([`CHECK_EVERY`]).
    steady: Option<Duration>,
    /// When copies were checked last ([`CHECK_EVERY`]).
    checked_at: Option<Instant>,
    counts: Counts,
    logged: Option<Instant>,
}

#[derive(Default)]
struct Counts {
    trimmed: u64,
    freed: u64,
    regrown: u64,
    grown: u64,
    /// Regrown within [`SOON`] of being trimmed.
    soon: u64,
    checked: u64,
    check_time: Duration,
}

impl State {
    /// A steady time of `steady`, and checks at every sync.
    #[cfg(test)]
    pub(crate) fn steady_for_tests(&mut self, steady: Duration) {
        self.steady = Some(steady);
    }
}

/// Whether copies keep only the levels views may sample (`BAREMETAL_TEXTURE_SAMPLED_LEVELS=1`).
fn on() -> bool {
    crate::native::shaders::sampled_levels_on()
}

/// The most of `levels` leading levels whose leaving off keeps `info`'s sides whole multiples:
/// a size query of a level the copy lacks is then exact (`emit`, `view_level_shift`).
fn exact_levels(info: &TextureInfo, levels: usize) -> usize {
    (0..=levels.min(15)).rev().find(|&k| info.width % (1 << k) == 0 && info.height % (1 << k) == 0).unwrap_or(0)
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Leading levels to leave off title texture `key`'s copy now, with the switch: its unmapped
    /// leading levels ([`unmapped_leading_mips`]) and the levels finer than any heap entry showing it
    /// may sample; with no entry showing it, the levels its copy lacks now stay off (nothing samples
    /// it; an entry that shows it again has it made again with what it may sample, `note_view`).
    /// `None` when the switch is off or the texture is not one this trims.
    pub(super) fn sampled_levels_to_leave_off(&self, key: usize, info: &TextureInfo, pools: &PoolTable) -> Option<usize> {
        if !on() || !self.sampled_trimmable(key, info) {
            return None;
        }
        let unmapped = unmapped_leading_mips(info, pools);
        let levels = info.desc()?.mips;
        Some(match finest_sampled_of(&self.host, key) {
            Some(finest) => unmapped.max(exact_levels(info, (finest as usize).min(levels - 1))),
            None => unmapped.max(self.textures.get(&key).map_or(0, |t| t.dropped)),
        })
    }

    /// Whether `key`'s copy may be made without levels no view samples: a sampled-only 2D texture
    /// the host made a copy of its own for (not a target, depth, UAV, GPU-written, alias, or a copy
    /// others share or a GPU copy needs whole), and not one the budget's cold path trimmed.
    fn sampled_trimmable(&self, key: usize, info: &TextureInfo) -> bool {
        info.dimension == Dimension::Tex2d
            && info.layout.addressable()
            && !info.render_target()
            && info.flags & UNORDERED_ACCESS == 0
            && info.desc().is_some_and(|d| !d.format.is_depth() && d.mips >= 2)
            && !self.full.contains(&key)
            && !self.host.ever_unordered(key)
            && !self.texture_paths.aliases.contains_key(&key)
            && !self.shared.contains_key(&key)
            && self.textures.get(&key).is_none_or(|t| !t.gpu_written && t.host_bytes > 0)
            && !self.read_marks.trimmed(key)
            && !self.copies_of.values().any(|(owner, _)| *owner == key)
    }

    /// Each sync: copies an entry may sample levels of that they lack are made again with them;
    /// then a share of the copies is checked, and those holding levels no view samples for
    /// [`STEADY`] are made again without them.
    pub(super) fn keep_sampled_levels(&mut self) {
        if !on() {
            return;
        }
        let pools = self.host.memory();
        let started = Instant::now();
        for key in self.host.take_finer() {
            self.sampled.seen.remove(&key);
            self.resize_copy(key, &pools, true);
        }
        for key in std::mem::take(&mut self.sampled.fresh) {
            self.resize_copy(key, &pools, false);
        }
        if self.sampled.steady.is_none() && self.sampled.checked_at.is_some_and(|t| started.duration_since(t) < CHECK_EVERY) {
            self.sampled.counts.check_time += started.elapsed();
            self.log_sampled_levels();
            return;
        }
        self.sampled.checked_at = Some(started);
        if self.sampled.queue.is_empty() {
            self.sampled.queue = self.textures.keys().copied().collect();
            let live = &self.textures;
            self.sampled.seen.retain(|k, _| live.contains_key(k));
            self.sampled.trimmed_at.retain(|k, _| live.contains_key(k));
        }
        let mut checked = 0u64;
        while let Some(key) = self.sampled.queue.pop() {
            self.resize_copy(key, &pools, false);
            checked += 1;
            if checked % 16 == 0 && started.elapsed() >= CHECK_FOR {
                break;
            }
        }
        self.sampled.counts.checked += checked;
        self.sampled.counts.check_time += started.elapsed();
        self.log_sampled_levels();
    }

    /// Makes `key`'s copy again with the levels it should hold, when they differ: at once when it
    /// lacks levels (`grow_only`: only then), once it held levels no view samples for [`STEADY`]
    /// when it has too many.
    fn resize_copy(&mut self, key: usize, pools: &PoolTable, grow_only: bool) {
        let Some(t) = self.textures.get(&key) else { return };
        let (dropped, before) = (t.dropped, t.host_bytes);
        let Some(want) = self.sampled_levels_to_leave_off(key, &t.info, pools) else {
            self.sampled.seen.remove(&key);
            return;
        };
        if want == dropped || (grow_only && want > dropped) {
            self.sampled.seen.remove(&key);
            return;
        }
        // A copy made again that waits to be shown is not made smaller again meanwhile (made with
        // levels it lacks, it is: the new copy takes the swap's place).
        if want > dropped && self.read_marks.swapping(key) {
            return;
        }
        // A copy not filled yet shows nothing of its levels: made smaller at once, its first fill is
        // then of the levels it keeps.
        if want > dropped && t.uploads > 0 {
            let steady = self.sampled.steady.unwrap_or(STEADY);
            let now = Instant::now();
            let seen = self.sampled.seen.entry(key).or_insert((want, now));
            if seen.0 != want {
                *seen = (want, now);
            }
            if now.duration_since(seen.1) < steady {
                return;
            }
        }
        self.sampled.seen.remove(&key);
        // A filled copy made smaller keeps levels it already holds: copied on the GPU from it
        // ([`Title::shrink_copies`]), not read from title memory and converted again.
        if want > dropped && t.uploads > 0 {
            let after = t.info.host_desc_without(want).map_or(before, |d| super::host_texture_bytes(&d));
            self.shrink_copies(vec![(key, want)]);
            let c = &mut self.sampled.counts;
            c.trimmed += 1;
            c.freed += before.saturating_sub(after);
            self.sampled.trimmed_at.insert(key, Instant::now());
            return;
        }
        let Some(desc) = t.info.host_desc_without(want) else { return };
        let (partial, info_floor) = (t.partial, t.info.dropped_levels());
        let Ok(tex) = self.host.texture(&desc) else { return };
        // Filled at this sync, shown before the next submission that names it is encoded.
        self.remake_copy(key, tex, want, &desc, false);
        if want > info_floor {
            // Made whole as its levels are mapped or sampled again (`upgrade_trimmed_textures`).
            self.trimmed.insert(key);
        }
        let after = self.textures.get_mut(&key).map_or(before, |t| {
            t.partial = partial;
            t.host_bytes
        });
        let c = &mut self.sampled.counts;
        if want > dropped {
            c.trimmed += 1;
            c.freed += before.saturating_sub(after);
            self.sampled.trimmed_at.insert(key, Instant::now());
        } else {
            c.regrown += 1;
            c.grown += after.saturating_sub(before);
            if self.sampled.trimmed_at.remove(&key).is_some_and(|t| t.elapsed() < SOON) {
                c.soon += 1;
            }
        }
    }

    /// Title texture `key`'s copy was made ([`Title::realize`]): checked at the next sync.
    pub(super) fn note_new_copy(&mut self, key: usize) {
        if on() {
            self.sampled.fresh.push(key);
        }
    }

    /// Every [`LOG_EVERY`]: the copies made without levels no view samples and made whole again
    /// since the last line, and the bytes now left off all copies this trims.
    fn log_sampled_levels(&mut self) {
        if self.sampled.logged.is_some_and(|t| t.elapsed() < LOG_EVERY) {
            return;
        }
        self.sampled.logged = Some(Instant::now());
        let c = std::mem::take(&mut self.sampled.counts);
        let (mut copies, mut held, mut left_off) = (0u64, 0u64, 0u64);
        for t in self.textures.values().filter(|t| t.dropped > t.info.dropped_levels() && t.host_bytes > 0) {
            copies += 1;
            held += t.host_bytes;
            left_off += t.info.host_desc_without(t.info.dropped_levels()).map_or(0, |d| host_texture_bytes(&d)).saturating_sub(t.host_bytes);
        }
        tracing::info!(
            trimmed = c.trimmed,
            freed_mib = c.freed >> 20,
            regrown = c.regrown,
            grown_mib = c.grown >> 20,
            regrown_soon = c.soon,
            checked = c.checked,
            check_ms = c.check_time.as_millis() as u64,
            copies,
            held_mib = held >> 20,
            left_off_mib = left_off >> 20,
            "sampled levels: copies made without levels no view samples, and with them again, since the last line; copies without leading levels now"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::View;
    use crate::native::host::mirror_tests::Recording;
    use baremetal_backend::resources::HeapKind;
    use baremetal_formats::texture::{Desc, Layout, Swizzle};
    use std::sync::Arc;

    const KEY: usize = 0x5A3D_0040;

    /// A shader-resource view of `KEY`'s every level (RGBA8, 2D) clamped at `clamp`.
    fn srv(clamp: f32) -> View {
        View::Shader(KEY, Some([28, 4, 0, 0, 0, u32::MAX, 0, clamp.to_bits(), 0, 0]))
    }

    /// A 64x64 RGBA8 texture of `mips` levels (linear, outside the pools) made and realized as `KEY`.
    fn texture(t: &mut Title<Recording>, mips: u32, mem: &mut Vec<Vec<u8>>) {
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: 64,
            height: 64,
            depth: 1,
            mips,
            element_bytes: 4,
            block: 1,
            samples: 1,
            swizzle: Swizzle::LINEAR,
        })
        .unwrap();
        mem.push(vec![0u8; layout.size as usize]);
        let m = mem.last().unwrap();
        t.texture_created(
            KEY,
            TextureInfo { dimension: Dimension::Tex2d, format: 28, width: 64, height: 64, depth_or_layers: 1, flags: 0, layout, memory: m.as_ptr(), size: m.len() },
        );
        assert!(t.realize(KEY));
    }

    /// The GPU copies of copies made smaller have run (the recording backend signals nothing): the
    /// smaller copies show.
    fn finish_gpu_copies(t: &mut Title<Recording>) {
        use baremetal_backend::backend::ComputeBackend as _;
        if let Some((fence, value)) = t.shrink_queue.as_ref().map(|(_, f, v)| (f.clone(), *v)) {
            t.host.backend.signal(&fence, value);
        }
        t.finish_shrinks();
    }

    /// A texture made over memory a copy covers, whose only view no longer samples the levels
    /// there: the copy is made smaller at the next sync, not after the steady time.
    #[test]
    fn a_copy_whose_memory_the_title_reuses_drops_the_levels_no_view_samples_at_once() {
        let _on = crate::native::shaders::force_sampled_levels();
        let mut mem = Vec::new();
        let records = [0u32; 8 * 4];
        let start = records.as_ptr() as u64;
        let mut t = Title::new(Recording::default(), Arc::new(crate::native::memory::PoolTable::default()));
        let _heap = t.host.heap(HeapKind::Resource, start, 4).unwrap();
        texture(&mut t, 4, &mut mem);
        t.textures.get_mut(&KEY).unwrap().uploads = 1;
        crate::descriptor::record(start, srv(2.0));
        assert!(t.host.mirror(start).unwrap());
        t.keep_sampled_levels();
        t.follow_title_levels();
        assert_eq!(t.textures[&KEY].dropped, 0, "not for the steady time yet, nothing placed over it");
        // The title places another texture in the copy's memory.
        let info = t.textures[&KEY].info.clone();
        t.texture_created(KEY + 0x100, TextureInfo { size: 4096, ..info });
        t.follow_title_levels();
        finish_gpu_copies(&mut t);
        assert_eq!(t.textures[&KEY].dropped, 2, "the levels no view samples go at once");
        crate::descriptor::forget(KEY);
    }

    /// With the switch, a copy whose only view is clamped at level 2 is made again without its top
    /// two levels once that held for the steady time, and shown once filled; a view written later
    /// that may sample level 1 has it made again with level 1 at the next sync.
    #[test]
    fn a_copy_loses_the_levels_no_view_samples_and_gets_them_back_when_one_may() {
        let _on = crate::native::shaders::force_sampled_levels();
        let mut mem = Vec::new();
        let records = [0u32; 8 * 4];
        let start = records.as_ptr() as u64;
        let mut t = Title::new(Recording::default(), Arc::new(crate::native::memory::PoolTable::default()));
        let _heap = t.host.heap(HeapKind::Resource, start, 4).unwrap();
        texture(&mut t, 4, &mut mem);
        assert_eq!(t.textures[&KEY].dropped, 0, "no view yet: every level");
        t.textures.get_mut(&KEY).unwrap().uploads = 1;
        crate::descriptor::record(start, srv(2.0));
        assert!(t.host.mirror(start).unwrap());
        t.keep_sampled_levels();
        assert_eq!(t.textures[&KEY].dropped, 0, "not for the steady time yet");
        t.sampled.steady_for_tests(Duration::ZERO);
        t.keep_sampled_levels();
        assert_eq!(t.host.dropped_count(KEY), 0, "the whole copy shows until the small one is filled");
        finish_gpu_copies(&mut t);
        assert_eq!(t.textures[&KEY].dropped, 2, "made again without the two levels no view samples");
        assert_eq!(t.host.dropped_count(KEY), 2, "filled: the small copy shows");
        // A view that may sample level 1 (clamp 1.5): noted when written, made again at the next sync.
        crate::descriptor::record(start + 32, srv(1.5));
        assert!(t.host.mirror(start + 32).unwrap());
        t.keep_sampled_levels();
        assert_eq!(t.textures[&KEY].dropped, 1, "made again with level 1");
        crate::descriptor::forget(KEY);
    }

    /// A texture streaming in lowers its clamp a level at a time: the steady time starts again at
    /// each change, so the copy is not made again at every step.
    #[test]
    fn a_clamp_that_changes_starts_the_steady_time_again() {
        let _on = crate::native::shaders::force_sampled_levels();
        let mut mem = Vec::new();
        let records = [0u32; 8 * 4];
        let start = records.as_ptr() as u64;
        let mut t = Title::new(Recording::default(), Arc::new(crate::native::memory::PoolTable::default()));
        let _heap = t.host.heap(HeapKind::Resource, start, 4).unwrap();
        texture(&mut t, 4, &mut mem);
        t.textures.get_mut(&KEY).unwrap().uploads = 1;
        t.sampled.steady_for_tests(Duration::from_millis(200));
        crate::descriptor::record(start, srv(3.0));
        assert!(t.host.mirror(start).unwrap());
        t.keep_sampled_levels();
        std::thread::sleep(Duration::from_millis(150));
        // The title streams level 2 in: the same entry now clamps at 2.
        crate::descriptor::record(start, srv(2.0));
        assert!(t.host.mirror(start).unwrap());
        t.keep_sampled_levels();
        std::thread::sleep(Duration::from_millis(100));
        t.keep_sampled_levels();
        assert_eq!(t.textures[&KEY].dropped, 0, "250 ms seen, but only 100 ms at clamp 2: left whole");
        std::thread::sleep(Duration::from_millis(150));
        t.keep_sampled_levels();
        finish_gpu_copies(&mut t);
        assert_eq!(t.textures[&KEY].dropped, 2, "clamp 2 for 250 ms: made without two levels");
        crate::descriptor::forget(KEY);
    }

    /// A copy made without levels that no entry shows any more keeps the levels it has when the pool
    /// table changes (`upgrade_trimmed_textures` made it whole before: a full fill for a copy nothing
    /// samples).
    #[test]
    fn a_trimmed_copy_no_entry_shows_stays_as_it_is_when_the_pools_change() {
        use crate::native::memory::{PoolInfo, PoolObserver, PoolTable};
        let _on = crate::native::shaders::force_sampled_levels();
        let mut mem = Vec::new();
        let records = [0u32; 8 * 4];
        let start = records.as_ptr() as u64;
        let pools = Arc::new(PoolTable::default());
        let mut t = Title::new(Recording::default(), pools.clone());
        let heap = t.host.heap(HeapKind::Resource, start, 4).unwrap();
        texture(&mut t, 4, &mut mem);
        t.textures.get_mut(&KEY).unwrap().uploads = 1;
        t.sampled.steady_for_tests(Duration::ZERO);
        crate::descriptor::record(start, srv(2.0));
        assert!(t.host.mirror(start).unwrap());
        t.keep_sampled_levels();
        finish_gpu_copies(&mut t);
        assert_eq!(t.textures[&KEY].dropped, 2);
        assert!(t.trimmed.contains(&KEY));
        // No entry shows it any more; then the pool table changes.
        heap.take_entries(KEY);
        let pool_mem = vec![0u8; 0x10000];
        let pool = PoolInfo { id: 3, base: pool_mem.as_ptr() as usize, len: pool_mem.len(), memory_entry: None };
        pools.pool_created(&pool);
        pools.mapped(0x7_0000_0000, 0x10000, &pool, 0);
        t.upgrade_trimmed_textures();
        assert_eq!(t.textures[&KEY].dropped, 2, "not made whole for nothing");
        crate::descriptor::forget(KEY);
    }

    /// A copy not filled yet is made without the levels no view samples at the next sync, without
    /// the steady time: nothing of it shows yet.
    #[test]
    fn a_new_copy_not_filled_yet_is_made_smaller_at_once() {
        let _on = crate::native::shaders::force_sampled_levels();
        let mut mem = Vec::new();
        let records = [0u32; 8 * 4];
        let start = records.as_ptr() as u64;
        let mut t = Title::new(Recording::default(), Arc::new(crate::native::memory::PoolTable::default()));
        let _heap = t.host.heap(HeapKind::Resource, start, 4).unwrap();
        texture(&mut t, 4, &mut mem);
        assert_eq!(t.textures[&KEY].uploads, 0);
        crate::descriptor::record(start, srv(2.0));
        assert!(t.host.mirror(start).unwrap());
        t.keep_sampled_levels();
        assert_eq!(t.textures[&KEY].dropped, 2, "not filled: made smaller without waiting");
        crate::descriptor::forget(KEY);
    }

    /// Off, nothing changes: the same views leave the copy whole.
    #[test]
    fn without_the_switch_a_copy_keeps_every_level() {
        // Copies that keep every level: `BAREMETAL_TEXTURE_SAMPLED_LEVELS` (play) trims them (its own tests).
        let _all_levels = crate::native::shaders::sampled_levels_off();
        let mut mem = Vec::new();
        let records = [0u32; 8 * 4];
        let start = records.as_ptr() as u64;
        let mut t = Title::new(Recording::default(), Arc::new(crate::native::memory::PoolTable::default()));
        let _heap = t.host.heap(HeapKind::Resource, start, 4).unwrap();
        texture(&mut t, 4, &mut mem);
        crate::descriptor::record(start, srv(2.0));
        assert!(t.host.mirror(start).unwrap());
        t.sampled.steady_for_tests(Duration::ZERO);
        t.keep_sampled_levels();
        assert_eq!(t.textures[&KEY].dropped, 0);
        assert!(t.host.take_finer().is_empty());
        crate::descriptor::forget(KEY);
    }

    /// Only levels whose leaving off keeps both sides whole multiples go: 64x48 keeps its 5th level
    /// (48 is not a multiple of 32), 64x64 loses it.
    #[test]
    fn only_levels_that_keep_the_sides_whole_multiples_are_left_off() {
        let info = |w: u32, h: u32| TextureInfo {
            dimension: Dimension::Tex2d,
            format: 28,
            width: w,
            height: h,
            depth_or_layers: 1,
            flags: 0,
            layout: Layout::new(&Desc { dimension: Dimension::Tex2d, width: w, height: h, depth: 1, mips: 6, element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::LINEAR }).unwrap(),
            memory: std::ptr::null(),
            size: 0,
        };
        assert_eq!(exact_levels(&info(64, 48), 5), 4);
        assert_eq!(exact_levels(&info(64, 64), 5), 5);
        assert_eq!(exact_levels(&info(100, 64), 3), 2);
    }
}
