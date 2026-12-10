//! Which texture copies shaders read, told by the shaders themselves
//! (`BAREMETAL_SHADER_READ_MARKS=1`; `baremetal_shader::emit`, "Read marks"), and what the
//! texture budget does with copies nothing read for long.
//!
//! A program that reads a texture view it takes from the resource heap itself, at whatever index
//! it computes, sets the bit of that index in the read-mark words of the buffer the host binds at
//! `u1` of the memory space ([`NativeHost::lock_words`]). Reads through tables need no mark: the
//! host makes a table's slots for the draw and names them on the CPU ([`Title::keep_named`]). So
//! with the marks every copy a shader reads is known instead of guessed. The bake scan
//! (`bake.rs`) finds only indices kept in constants; the budget's cold path, trusting it, once
//! gave up water textures a compute pass reads at indices it computes, and the sea came out white
//! (headless intro, lighthouse shot, 5 Dec).
//!
//! At each sync, before the budget decides ([`Title::begin_sync`]), the host takes the marks. A
//! marked entry that shows a texture stamps its copy used at this sync ([`Tracked::used`]) and at
//! the newest submitted epoch ([`Tracked::last_named_epoch`]), so the copy outlives the work that
//! may have read it. A marked entry that shows none (its copy was given up, or never made) goes
//! through the bake scan's ensure path, which makes, mirrors and uploads the texture its record
//! names for the submission.
//!
//! The cold path of the budget ([`Title::keep_to_budget`]) then takes only copies nothing used for
//! [`COLD_AFTER`], and only while macOS is short of memory ([`COLD_FREE_PERCENT`]): heavy scenes
//! name ~7 GB of copies, and paging them is what made the intro crawl (1.3 s frames) and a window
//! run freeze (GPU time-outs at 0.1 GB free). With the marks such a copy is not freed but trimmed
//! to its small levels ([`COLD_TRIM_LEVELS`] fewer: a sixteenth of its bytes); used again it is
//! made whole. Both are copies made again ([`Title::remake_copy`]): filled from title memory at
//! their sync, and shown by the heap entries only from the next ([`Title::finish_swaps`]), so
//! work still running never reads a blank copy. At worst a read sees the trimmed copy, blurred,
//! for the syncs until the whole one shows; never black or white.
//!
//! [`NativeHost::lock_words`]: crate::native::host::NativeHost
//! [`Tracked::used`]: super::Tracked
//! [`Tracked::last_named_epoch`]: super::Tracked

#[cfg(target_os = "macos")]
use super::bake::Work;
use crate::native::host::DescriptorBackend;
use crate::native::title::Title;
use baremetal_backend::resources::PresentBackend;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::{AcqRel, Relaxed}};
use std::time::{Duration, Instant};

/// How long nothing (shader mark, table, constant the bake scan found, copy) may have used a copy
/// before the budget's cold path may take it: turning away and back keeps a scene's copies.
pub(crate) const COLD_AFTER: Duration = Duration::from_secs(30);

/// Below this much free memory (macOS's percent, `kern.memorystatus_level`) the cold path takes
/// copies: the headless intro sits at 12-21% and its paging stall set in at 9-12% (5 Dec).
pub(crate) const COLD_FREE_PERCENT: u32 = 15;

/// Levels a cold copy loses (with the marks): a sixteenth of its bytes stays. Copies of fewer than
/// three levels are left whole: one level would be too coarse, and one-level textures are mostly
/// data read by texel loads, which a smaller copy would not answer.
pub(crate) const COLD_TRIM_LEVELS: usize = 2;

/// Bytes of cold copies one check takes at most while memory is short (checks are
/// [`super::RECHECK`] submissions apart): a GiB is trimmed to 64 MiB, its small copies filled at
/// that sync.
pub(crate) const COLD_PER_CHECK: u64 = 1 << 30;

/// How often the marks are taken while no copy is given up or trimmed and no budget check is due:
/// the stamps only need to be much finer than [`COLD_AFTER`].
const TAKE_EVERY: Duration = Duration::from_millis(250);

/// The first word of the read marks in the buffer bound at `u1` of the memory space, and how many
/// words they take (one bit per heap index).
const FIRST_WORD: usize = (baremetal_shader::emit::VIEW_READS / 32) as usize;
const WORDS: usize = (baremetal_shader::emit::HEAP_VIEWS / 32) as usize;

/// Copies the cold path trimmed since the trace's last line, and the bytes that freed.
static COLD_TRIMMED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// What the host keeps of the read marks.
pub(crate) struct State {
    /// Whether shaders mark their reads (`BAREMETAL_SHADER_READ_MARKS=1`).
    pub(crate) on: bool,
    /// When the marks were taken last.
    taken: Option<Instant>,
    /// Each sync's budget serial and time, oldest first, back to the newest sync at least
    /// [`COLD_AFTER`] old: what "not used for that long" is in submissions.
    syncs: VecDeque<(u64, Instant)>,
    /// Copies the cold path trimmed (title texture keys): made whole again once used.
    cold_trimmed: HashSet<usize>,
    /// Copies made again ([`Title::remake_copy`]) whose entries still show the copy before them.
    swaps: HashSet<usize>,
    /// The free memory the cold gate sees instead of the system's (tests).
    #[cfg(test)]
    pub(crate) free: Option<u32>,
    /// Counters since the trace's last line (`BAREMETAL_TRACE_TEXTURE_SYNC`).
    counts: Counts,
    logged: Option<Instant>,
}

#[derive(Default)]
struct Counts {
    takes: u64,
    indices: u64,
    stamped: u64,
    unshown: u64,
    made: u64,
    ns: u64,
    untrimmable: u64,
    upgraded: u64,
    swapped: u64,
    kept_written: u64,
}

impl Default for State {
    fn default() -> Self {
        State {
            on: crate::native::shaders::read_marks_on(),
            taken: None,
            syncs: VecDeque::new(),
            cold_trimmed: HashSet::new(),
            swaps: HashSet::new(),
            #[cfg(test)]
            free: None,
            counts: Counts::default(),
            logged: None,
        }
    }
}

impl State {
    /// Notes a sync at budget serial `serial`, at `now`.
    fn note_sync(&mut self, serial: u64, now: Instant) {
        self.syncs.push_back((serial, now));
        // Keep the newest sync at least `COLD_AFTER` old at the front.
        while self.syncs.len() >= 2 && now.saturating_duration_since(self.syncs[1].1) >= COLD_AFTER {
            self.syncs.pop_front();
        }
    }

    /// The serial of the newest sync at least `age` (at most [`COLD_AFTER`]) before `now`: a copy
    /// last used at or before it was not used for `age`. `None` before any sync is that old.
    fn serial_at_least(&self, age: Duration, now: Instant) -> Option<u64> {
        self.syncs.iter().rev().find(|&&(_, t)| now.saturating_duration_since(t) >= age).map(|&(s, _)| s)
    }

    /// macOS's free memory in percent.
    fn free_percent(&self) -> Option<u32> {
        #[cfg(test)]
        if self.free.is_some() {
            return self.free;
        }
        #[cfg(target_os = "macos")]
        return baremetal_metal::memory_trace::memory_free_percent();
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// Whether the cold path trimmed title texture `key`'s copy (it is not a cold candidate again,
    /// and only use makes it whole).
    pub(crate) fn trimmed(&self, key: usize) -> bool {
        self.cold_trimmed.contains(&key)
    }

    /// Whether `key`'s copy was made again and its entries still show the copy before it.
    pub(crate) fn swapping(&self, key: usize) -> bool {
        !self.swaps.is_empty() && self.swaps.contains(&key)
    }

    /// `key`'s copy was made again: its entries show it from the sync after it was filled.
    pub(crate) fn swap_later(&mut self, key: usize) {
        self.swaps.insert(key);
    }
}

/// Whether the cold path can trim copy `t` ([`COLD_TRIM_LEVELS`] more of its top levels, at least
/// three levels to start with and one left): only such copies are cold candidates with the marks,
/// so copies left whole do not use up a check's bytes ([`COLD_PER_CHECK`]). As for copies made
/// without unmapped top levels (`unmapped_leading_mips`): never a volume (a smaller copy is made
/// with its width and height halved, not its depth) nor a layout the host cannot address.
pub(crate) fn trimmable<B: baremetal_backend::resources::ResourceBackend>(t: &super::Tracked<B>) -> bool {
    t.info.dimension != baremetal_formats::texture::Dimension::Tex3d
        && t.info.layout.addressable()
        && t.info.desc().is_some_and(|d| d.mips >= 3 && t.dropped + COLD_TRIM_LEVELS < d.mips)
}

/// Whether the cold path may take copy `t` with the marks on: one it can trim ([`trimmable`]) that
/// something used after it was made. A copy not used since it was made is the title's for work
/// still to come (streamed ahead of a shot): trimmed, its first reads would see the small copy,
/// and a shot's water read it so in its first frames and stayed white after the copy was whole
/// again (the headless intro's lighthouse shot, 5 Dec).
pub(crate) fn may_trim<B: baremetal_backend::resources::ResourceBackend>(t: &super::Tracked<B>) -> bool {
    trimmable(t) && t.used > t.made_at
}

/// Takes the marks of heap indices below `limit` from `words` (the read-mark words), in order of
/// index: a word with a mark is swapped for 0 at once, so a mark the GPU sets meanwhile stays for
/// the next take; a word read as 0 is left alone (a mark it gets now is seen next time).
fn take(words: &[AtomicU32], limit: usize) -> Vec<usize> {
    let mut out = Vec::new();
    for (w, word) in words.iter().enumerate().take(limit.div_ceil(32)) {
        if word.load(Relaxed) == 0 {
            continue;
        }
        let mut bits = word.swap(0, AcqRel);
        while bits != 0 {
            let index = w * 32 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if index < limit {
                out.push(index);
            }
        }
    }
    out
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// At a sync, before the budget decides: notes the sync's time, takes the shaders' read marks when due
    /// ([`Self::take_read_marks_now`]: at every sync while copies are given up or trimmed or a
    /// budget check is due, else every [`TAKE_EVERY`]), and makes trimmed copies used since whole.
    pub(crate) fn take_read_marks(&mut self) {
        if !self.read_marks.on {
            return;
        }
        let now = Instant::now();
        let serial = self.budget.serial.saturating_add(1);
        self.read_marks.note_sync(serial, now);
        let check_due = self.budget.limit > 0
            && self.budget.live > self.budget.limit
            && serial >= self.budget.next_check;
        let due = check_due
            || !self.read_marks.cold_trimmed.is_empty()
            || self.host.any_evicted()
            || self.read_marks.taken.is_none_or(|t| now.saturating_duration_since(t) >= TAKE_EVERY);
        if due {
            self.read_marks.taken = Some(now);
            self.take_read_marks_now();
        }
        self.make_used_trimmed_whole();
        self.trace_read_marks(now);
    }

    /// Takes the marks now. A marked entry that shows a texture stamps its copy used at this sync
    /// and at the newest submitted epoch; marked entries that show none go through the bake scan's
    /// ensure path (made, mirrored and uploaded for this submission).
    pub(crate) fn take_read_marks_now(&mut self) {
        let Some(buffer) = self.host.lock_words_made() else {
            return;
        };
        let started = Instant::now();
        let heaps = self.host.resource_heap_list();
        let limit = heaps.iter().map(|h| h.count).max().unwrap_or(0).min(WORDS * 32);
        // SAFETY: the buffer is at least `VIEW_WRITES_BYTES` long, past the read marks, and lives
        // while `buffer` does; the GPU only ORs bits into these words, and `AtomicU32` has the
        // layout of the `u32` they are.
        let words = unsafe { std::slice::from_raw_parts(buffer.ptr().cast::<AtomicU32>().add(FIRST_WORD), WORDS) };
        let marked = take(words, limit);
        let serial = self.budget.serial.saturating_add(1);
        let epoch = self.gpu_epoch;
        // A placed view that names a resource object's texture reads the object's copy.
        let sharing: HashMap<usize, usize> =
            self.shared.iter().flat_map(|(&object, views)| views.iter().map(move |&(_, key, _)| (key, object))).collect();
        let (mut stamped, mut unshown_all, mut made) = (0u64, 0u64, 0u64);
        let flicker = env_set!("BAREMETAL_DIAG_MARKS_NO_ENSURE");
        for heap in &heaps {
            let mut unshown = Vec::new();
            for &index in marked.iter().take_while(|&&i| i < heap.count) {
                if flicker {
                    self.note_flicker(heap, index);
                }
                let Some(key) = heap.shown(index) else {
                    unshown.push(index);
                    continue;
                };
                let owner = self.owner_of(key);
                let owner = sharing.get(&owner).copied().unwrap_or(owner);
                if let Some(t) = self.textures.get_mut(&owner) {
                    t.used = t.used.max(serial);
                    t.diag_read = serial; // LOCAL DIAG
                    t.last_named_epoch = t.last_named_epoch.max(epoch);
                    stamped += 1;
                }
            }
            if !unshown.is_empty() {
                unshown_all += unshown.len() as u64;
                // LOCAL DIAG (not for commit): BAREMETAL_DIAG_MARKS_NO_ENSURE=1 keeps the marks but
                // makes nothing for an entry that shows none: then each such read is classified by why
                // its entry showed nothing (the black-flash census, 6 Dec).
                if !env_set!("BAREMETAL_DIAG_MARKS_NO_ENSURE") {
                    made += self.make_marked(heap, &unshown);
                } else {
                    self.classify_unshown(heap, &unshown);
                }
            }
        }
        let c = &mut self.read_marks.counts;
        c.takes += 1;
        c.indices += marked.len() as u64;
        c.stamped += stamped;
        c.unshown += unshown_all;
        c.made += made;
        c.ns += started.elapsed().as_nanos() as u64;
    }

    /// Marked entries of `heap` that show no texture, through the bake scan's ensure path: the
    /// texture each one's record names is made, mirrored there and queued for upload. How many
    /// were made.
    #[cfg(target_os = "macos")]
    fn make_marked(&mut self, heap: &std::rc::Rc<crate::native::list::NativeHeap<B>>, indices: &[usize]) -> u64 {
        self.ensure_sources_in(heap, indices, "read marks", 1, Work::Marks, None).made as u64
    }

    #[cfg(not(target_os = "macos"))]
    fn make_marked(&mut self, _heap: &std::rc::Rc<crate::native::list::NativeHeap<B>>, _indices: &[usize]) -> u64 {
        0
    }

    /// The newest budget serial a copy's last use may be at for the cold path to take it now
    /// (`None`: no copy may go). With the marks: only while macOS has under
    /// [`COLD_FREE_PERCENT`] free and once a sync [`COLD_AFTER`] old is known. Without them any
    /// serial: `BAREMETAL_COLD_HEAP_EVICT` keeps its own rule.
    pub(crate) fn cold_use_limit(&self) -> Option<u64> {
        if !self.read_marks.on {
            return Some(u64::MAX);
        }
        if !self.read_marks.free_percent().is_some_and(|free| free < COLD_FREE_PERCENT) {
            return None;
        }
        self.read_marks.serial_at_least(COLD_AFTER, Instant::now())
    }

    /// Whether the next sync's budget check runs because memory is short (with the marks and the
    /// cold path on): the submission's tables are then named first ([`Self::names_wanted`]), so a
    /// copy it names is not taken.
    pub(crate) fn pressed_check_due(&self) -> bool {
        self.read_marks.on
            && self.cold_heap_evict
            && self.budget.serial.saturating_add(1) >= self.budget.next_check
            && self.read_marks.free_percent().is_some_and(|free| free < COLD_FREE_PERCENT)
    }

    /// The cold path chose `keys` (with the marks on): each copy is made again without
    /// [`COLD_TRIM_LEVELS`] more of its top levels, filled at this sync and shown from the next
    /// ([`Self::remake_copy`]). A copy of fewer than three levels stays whole.
    pub(crate) fn trim_cold_copies(&mut self, keys: Vec<usize>) {
        for key in keys {
            let Some(t) = self.textures.get(&key) else { continue };
            if !trimmable(t) {
                self.read_marks.counts.untrimmable += 1;
                continue;
            }
            let dropped = t.dropped + COLD_TRIM_LEVELS;
            let Some(small) = t.info.host_desc_without(dropped) else { continue };
            let (before, partial) = (t.host_bytes, t.partial);
            let Ok(tex) = self.host.texture(&small) else { continue };
            if env_set!("BAREMETAL_TRACE_TEXTURE_SYNC") {
                let t = &self.textures[&key];
                tracing::info!(
                    key = format_args!("{key:#x}"), dim = ?t.info.dimension, size = ?(t.info.width, t.info.height, t.info.depth_or_layers),
                    mips = t.info.layout.mips.len(), format = t.info.format, dropped = t.dropped, unused = self.budget.serial.saturating_sub(t.used),
                    bytes = t.host_bytes, "read marks: cold copy trimmed"
                );
            }
            self.remake_copy(key, tex, dropped, &small, false);
            self.read_marks.cold_trimmed.insert(key);
            // Its levels are all in title memory still: read as before.
            let after = self.textures.get_mut(&key).map_or(before, |t| {
                t.partial = partial;
                t.host_bytes
            });
            COLD_TRIMMED[0].fetch_add(1, Relaxed);
            COLD_TRIMMED[1].fetch_add(before.saturating_sub(after), Relaxed);
        }
    }

    /// Trimmed copies something used since the last sync (a mark, a table, a constant, a copy)
    /// are made whole again: filled at this sync, shown from the next.
    fn make_used_trimmed_whole(&mut self) {
        if self.read_marks.cold_trimmed.is_empty() {
            return;
        }
        let since = self.budget.serial;
        let used: Vec<usize> = self
            .read_marks
            .cold_trimmed
            .iter()
            .copied()
            .filter(|k| self.textures.get(k).is_none_or(|t| t.used >= since))
            .collect();
        let pools = self.host.memory();
        for key in used {
            self.read_marks.cold_trimmed.remove(&key);
            let Some(t) = self.textures.get(&key) else { continue };
            let whole = if self.full.contains(&key) { 0 } else { super::unmapped_leading_mips(&t.info, &pools) };
            if whole >= t.dropped {
                continue;
            }
            let (Some(desc), floor) = (t.info.host_desc_without(whole), t.info.dropped_levels()) else { continue };
            let Ok(tex) = self.host.texture(&desc) else {
                // Tried again at the next sync.
                self.read_marks.cold_trimmed.insert(key);
                continue;
            };
            if env_set!("BAREMETAL_TRACE_TEXTURE_SYNC") {
                tracing::info!(key = format_args!("{key:#x}"), whole, "read marks: trimmed copy made whole (used again)");
            }
            self.remake_copy(key, tex, whole, &desc, false);
            if whole > floor {
                // Its top levels are not mapped yet: made whole as they are (`upgrade_trimmed_textures`).
                self.trimmed.insert(key);
            }
            self.read_marks.counts.upgraded += 1;
        }
    }

    /// Copies made again ([`Self::remake_copy`]) and filled since show from now on: at each sync,
    /// and before a submission is encoded, after its uploads ran (the glue's submit), so the
    /// submission that named a trimmed copy draws the whole one and work still running never reads
    /// a copy not filled yet. One the GPU wrote meanwhile through the copy its entries show (it
    /// became a target) keeps that copy.
    pub(crate) fn finish_swaps(&mut self) {
        if self.read_marks.swaps.is_empty() {
            return;
        }
        for key in std::mem::take(&mut self.read_marks.swaps) {
            let Some(t) = self.textures.get(&key) else { continue };
            if t.gpu_written {
                if let Some(shown) = self.host.texture_at(key) {
                    let dropped = self.host.dropped_count(key);
                    let bytes = match self.host.backend.texture_bytes(&shown) {
                        0 => t.info.host_desc_without(dropped).map_or(t.host_bytes, |d| super::host_texture_bytes(&d)),
                        b => b,
                    };
                    let t = self.textures.get_mut(&key).expect("looked up above");
                    self.budget.live = self.budget.live.saturating_sub(t.host_bytes) + bytes;
                    (t.texture, t.dropped, t.host_bytes) = (shown, dropped, bytes);
                }
                self.read_marks.cold_trimmed.remove(&key);
                self.read_marks.counts.kept_written += 1;
                continue;
            }
            if t.uploads == 0 {
                // Not filled yet: its entries keep showing the copy before it.
                self.read_marks.swaps.insert(key);
                continue;
            }
            let (tex, dropped) = (t.texture.clone(), t.dropped);
            let Some(mips) = t.info.host_desc_without(dropped).map(|d| d.mips) else { continue };
            self.show_copy(key, &tex, dropped, mips);
            self.read_marks.counts.swapped += 1;
        }
    }

    /// `BAREMETAL_TRACE_TEXTURE_SYNC`: once a second, what the marks did and how many MiB of
    /// copies something used within 5 s and within [`COLD_AFTER`] (with the cold path on, a copy
    /// heap entries only show is not counted as used: then these are the copies really read).
    fn trace_read_marks(&mut self, now: Instant) {
        if !env_set!("BAREMETAL_TRACE_TEXTURE_SYNC")
            || self.read_marks.logged.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1))
        {
            return;
        }
        self.read_marks.logged = Some(now);
        let recent = self.read_marks.serial_at_least(Duration::from_secs(5), now);
        let cold = self.read_marks.serial_at_least(COLD_AFTER, now);
        let (mut all, mut within_5s, mut within_cold) = (0u64, 0u64, 0u64);
        for t in self.textures.values() {
            all += t.host_bytes;
            within_5s += if recent.is_none_or(|s| t.used > s) { t.host_bytes } else { 0 };
            within_cold += if cold.is_none_or(|s| t.used > s) { t.host_bytes } else { 0 };
        }
        let c = std::mem::take(&mut self.read_marks.counts);
        let take = |a: &AtomicU64| a.swap(0, Relaxed);
        tracing::info!(
            takes = c.takes,
            indices = c.indices,
            stamped = c.stamped,
            unshown = c.unshown,
            made_again = c.made,
            us = c.ns / 1000,
            used_5s_mib = within_5s >> 20,
            used_30s_mib = within_cold >> 20,
            copies_mib = all >> 20,
            free_percent = ?self.read_marks.free_percent(),
            trimmed = take(&COLD_TRIMMED[0]),
            trimmed_freed_mib = take(&COLD_TRIMMED[1]) >> 20,
            untrimmable = c.untrimmable,
            made_whole = c.upgraded,
            shown_after_fill = c.swapped,
            kept_written = c.kept_written,
            trimmed_now = self.read_marks.cold_trimmed.len(),
            cold_heap_evict = self.cold_heap_evict,
            "read marks in the last second"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::native::host::mirror_tests::Recording;
    use crate::native::memory::PoolTable;
    use crate::native::textures::TextureInfo;
    use baremetal_backend::resources::HeapKind;
    use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle};
    use std::rc::Rc;
    use std::sync::Arc;

    /// A word with marks is swapped for 0; a mark set after the take is the next take's; indices
    /// at or past the limit are dropped; words read as 0 are left alone.
    #[test]
    fn taking_marks_keeps_what_the_gpu_sets_after_the_take() {
        let words: Vec<AtomicU32> = (0..4).map(|_| AtomicU32::new(0)).collect();
        words[0].store(1 << 3 | 1 << 31, Relaxed);
        words[2].store(1 << 1, Relaxed);
        words[3].store(1 << 5 | 1 << 1, Relaxed);
        assert_eq!(take(&words, 96), [3, 31, 65]);
        assert!(words.iter().take(3).all(|w| w.load(Relaxed) == 0), "taken words are cleared");
        assert_eq!(words[3].load(Relaxed), 1 << 5 | 1 << 1, "a word past the limit is not read");
        // Index 97 is below a limit of 98; 101 is not, and goes with its word.
        assert_eq!(take(&words, 98), [97]);
        assert_eq!(words[3].load(Relaxed), 0);
        words[0].store(1 << 7, Relaxed);
        assert_eq!(take(&words, 96), [7]);
        assert_eq!(take(&words, 96), Vec::<usize>::new());
    }

    /// "Not used for 30 s" is the newest sync at least that old; none before a sync is.
    #[test]
    fn the_serial_a_time_ago_is_the_newest_sync_that_old() {
        let mut s = State { on: true, ..State::default() };
        let now = Instant::now();
        let ago = |secs: u64| now.checked_sub(Duration::from_secs(secs)).expect("the clock runs long enough");
        assert_eq!(s.serial_at_least(COLD_AFTER, now), None);
        for (serial, secs) in [(10, 50), (20, 35), (30, 31), (40, 10), (50, 1)] {
            s.note_sync(serial, ago(secs));
        }
        assert_eq!(s.serial_at_least(COLD_AFTER, now), Some(30));
        assert_eq!(s.serial_at_least(Duration::from_secs(5), now), Some(40));
        s.note_sync(60, now);
        assert_eq!(s.syncs.front().map(|&(s, _)| s), Some(30), "older syncs than the newest 30 s one go");
    }

    /// A 64x64 texture of `mips` levels made and realized as `key`.
    fn texture(t: &mut Title<Recording>, key: usize, mips: u32, mem: &mut Vec<Vec<u8>>) {
        texture_of(t, key, Dimension::Tex2d, mips, mem);
    }

    /// A 64x64 (x16 for a volume) texture of `dimension` and `mips` levels made and realized as `key`.
    fn texture_of(t: &mut Title<Recording>, key: usize, dimension: Dimension, mips: u32, mem: &mut Vec<Vec<u8>>) {
        let depth = if dimension == Dimension::Tex3d { 16 } else { 1 };
        let layout = Layout::new(&Desc {
            dimension,
            width: 64,
            height: 64,
            depth,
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
            key,
            TextureInfo {
                dimension,
                format: 28,
                width: 64,
                height: 64,
                depth_or_layers: depth,
                flags: 0,
                layout,
                memory: m.as_ptr(),
                size: m.len(),
            },
        );
        assert!(t.realize(key));
    }

    /// Sets the read mark of heap index `index` as a shader would.
    fn mark(t: &Title<Recording>, index: usize) {
        let words = t.host.lock_words().expect("the marks buffer");
        let bit = baremetal_shader::emit::VIEW_READS as usize + index;
        // SAFETY: a word of the marks buffer; nothing else writes it during the test.
        unsafe { (*words.ptr().cast::<AtomicU32>().add(bit / 32)).fetch_or(1 << (bit % 32), Relaxed) };
    }

    /// A title over budget with the cold path and the marks on, a sync 40 s ago at serial 100, the
    /// budget at serial 399, epochs to 9 retired, and copies `keys` (64x64, `mips` levels) shown at
    /// heap entries 3, 5, ... and last used at serial 90.
    fn cold_title(keys: &[usize], mips: u32, mem: &mut Vec<Vec<u8>>) -> Title<Recording> {
        let mut t = Title::new(Recording::default(), Arc::new(PoolTable::default()));
        let heap = t.host.heap(HeapKind::Resource, 0x1000, 16).unwrap();
        for (i, &key) in keys.iter().enumerate() {
            texture(&mut t, key, mips, mem);
            heap.shows(3 + 2 * i, Some(key));
            t.textures.get_mut(&key).unwrap().used = 90;
        }
        t.set_texture_budget(1);
        t.cold_heap_evict = true;
        t.read_marks.on = true;
        t.read_marks.free = Some(50);
        t.read_marks.note_sync(100, Instant::now().checked_sub(Duration::from_secs(40)).unwrap());
        (t.gpu_epoch, t.retired_epoch, t.budget.serial) = (7, 9, 399);
        t
    }

    /// A marked entry stamps the copy it shows used and at the newest epoch; with memory short, the
    /// cold path keeps it and takes the copy an entry only shows, once no use of it is 30 s
    /// recent. With memory to spare nothing is taken.
    #[test]
    fn marked_copies_stay_and_unread_shown_ones_go_only_when_memory_is_short() {
        let mut mem = Vec::new();
        let mut t = cold_title(&[1, 2], 4, &mut mem);
        mark(&t, 3);
        t.take_read_marks_now();
        assert_eq!(t.textures[&1].used, 400, "marked: used at this sync");
        assert_eq!(t.textures[&1].last_named_epoch, 7, "marked: at the newest submitted epoch");
        assert_eq!(t.textures[&2].used, 90, "not marked: untouched");

        // Plenty free: the cold path takes nothing.
        t.budget.next_check = 0;
        t.keep_to_budget();
        assert_eq!((t.textures[&1].dropped, t.textures[&2].dropped), (0, 0), "memory to spare: copies stay whole");

        // Memory short: the unread shown copy is trimmed, the marked one stays whole.
        t.read_marks.free = Some(10);
        t.retired_epoch = 20;
        t.budget.serial = 499;
        t.budget.next_check = 0;
        t.keep_to_budget();
        assert_eq!(t.textures[&2].dropped, COLD_TRIM_LEVELS, "unused for 30 s with memory short: trimmed");
        assert!(t.read_marks.trimmed(2) && !t.host.is_evicted(2), "trimmed, not given up");
        assert_eq!(t.textures[&1].dropped, 0, "used 0 s ago: whole");
    }

    /// A trimmed copy is filled before its entries show it (they show the whole one meanwhile, and
    /// `texture_of` answers with that one); read again, it is made whole the same way.
    #[test]
    fn a_trimmed_copy_shows_only_once_filled_and_comes_back_whole_when_read() {
        let mut mem = Vec::new();
        let mut t = cold_title(&[2], 4, &mut mem);
        // Weak: a strong reference held here would keep the copy from the cold path (work holds it).
        let whole = Rc::downgrade(&t.host.texture_at(2).unwrap());
        t.read_marks.free = Some(10);
        (t.retired_epoch, t.budget.serial, t.budget.next_check) = (20, 499, 0);
        t.keep_to_budget();
        assert_eq!(t.textures[&2].dropped, COLD_TRIM_LEVELS);
        assert!(t.unloaded.contains(&2), "filled at this sync");
        assert!(Rc::ptr_eq(&t.host.texture_at(2).unwrap(), &whole.upgrade().unwrap()), "entries show the whole copy until it is filled");
        assert_eq!(t.host.dropped_count(2), 0);
        // The next sync before the fill: still the whole copy.
        t.finish_swaps();
        t.take_read_marks();
        assert!(Rc::ptr_eq(&t.host.texture_at(2).unwrap(), &whole.upgrade().unwrap()));
        // Filled: from the next sync the entries show the small copy.
        t.textures.get_mut(&2).unwrap().uploads = 1;
        t.budget.serial += 1;
        t.finish_swaps();
        t.take_read_marks();
        let small = t.host.texture_at(2).unwrap();
        assert!(Rc::ptr_eq(&small, &t.textures[&2].texture));
        assert!(whole.upgrade().is_none(), "the whole copy is let go once the small one shows");
        assert_eq!(t.host.dropped_count(2), COLD_TRIM_LEVELS);
        // A shader reads it again: made whole, filled at this sync, shown from the next.
        mark(&t, 3);
        t.budget.serial += 1;
        t.finish_swaps();
        t.take_read_marks();
        assert!(!t.read_marks.trimmed(2));
        assert_eq!(t.textures[&2].dropped, 0, "made whole");
        assert!(Rc::ptr_eq(&t.host.texture_at(2).unwrap(), &small), "the small copy shows until the whole one is filled");
        // Copies and targets get the shown copy meanwhile, which the host's level count describes.
        assert!(Rc::ptr_eq(&t.texture_of(2).unwrap(), &small));
        t.textures.get_mut(&2).unwrap().uploads = 1;
        t.budget.serial += 1;
        t.finish_swaps();
        t.take_read_marks();
        assert!(Rc::ptr_eq(&t.host.texture_at(2).unwrap(), &t.textures[&2].texture));
        assert_eq!(t.host.dropped_count(2), 0);
    }

    /// The host levels (index, bytes) a sync of `key` uploads into its copy.
    fn uploaded_levels(t: &mut Title<Recording>, key: usize) -> Vec<(usize, usize)> {
        let prepared = crate::native::textures::prepare(&t.jobs(vec![key]));
        let mut levels = Vec::new();
        t.sync_apply_with(prepared, |_, _, l| levels.extend(l.iter().map(|l| (l.mip, l.texels.len()))));
        levels.sort_unstable();
        levels
    }

    /// While a copy made again waits to show, the sync fills it with its own levels, not with those
    /// of the copy its entries still show: trimmed, its first level holds the title's third;
    /// made whole again, every title level lands at its own index.
    #[test]
    fn a_copy_waiting_to_show_is_filled_with_its_own_levels() {
        let mut mem = Vec::new();
        let mut t = cold_title(&[2], 4, &mut mem);
        // Not blank: every level is uploaded (64x64 RGBA8: 16384, 4096, 1024, 256 bytes).
        mem[0].fill(0x5a);
        t.read_marks.free = Some(10);
        (t.retired_epoch, t.budget.serial, t.budget.next_check) = (20, 499, 0);
        t.keep_to_budget();
        assert_eq!((t.textures[&2].dropped, t.host.dropped_count(2)), (COLD_TRIM_LEVELS, 0), "trimmed, the whole copy shown");
        assert_eq!(uploaded_levels(&mut t, 2), [(0, 1024), (1, 256)], "title levels 2 and 3 into the trimmed copy's two");
        t.budget.serial += 1;
        t.finish_swaps();
        t.take_read_marks();
        assert_eq!(t.host.dropped_count(2), COLD_TRIM_LEVELS, "filled: the trimmed copy shows");
        // Read again: made whole while the trimmed copy shows.
        mark(&t, 3);
        t.budget.serial += 1;
        t.finish_swaps();
        t.take_read_marks();
        assert_eq!((t.textures[&2].dropped, t.host.dropped_count(2)), (0, COLD_TRIM_LEVELS), "whole, the trimmed copy shown");
        assert_eq!(uploaded_levels(&mut t, 2), [(0, 16384), (1, 4096), (2, 1024), (3, 256)], "every title level at its index");
        t.budget.serial += 1;
        t.finish_swaps();
        assert_eq!(t.host.dropped_count(2), 0, "filled: the whole copy shows");
    }

    /// With the marks, memory short runs the cold path under the budget too, and the check asks for
    /// the submission's table names first; with memory to spare nothing is checked there.
    #[test]
    fn memory_short_takes_cold_copies_under_the_budget_too() {
        let mut mem = Vec::new();
        let mut t = cold_title(&[2], 4, &mut mem);
        t.set_texture_budget(1 << 40);
        (t.retired_epoch, t.budget.serial, t.budget.next_check) = (20, 499, 500);
        assert!(!t.pressed_check_due(), "memory to spare");
        t.keep_to_budget();
        assert_eq!(t.textures[&2].dropped, 0, "under the budget with memory to spare: whole");
        t.read_marks.free = Some(10);
        t.budget.next_check = 501;
        assert!(t.pressed_check_due() && t.names_wanted(), "the tables are named before the check");
        t.keep_to_budget();
        assert_eq!(t.textures[&2].dropped, COLD_TRIM_LEVELS, "memory short: trimmed under the budget");
    }

    /// A copy of fewer than three levels is not trimmed (nor given up) by the cold path.
    #[test]
    fn copies_of_one_or_two_levels_stay_whole() {
        let mut mem = Vec::new();
        let mut t = cold_title(&[2], 1, &mut mem);
        let whole = Rc::downgrade(&t.host.texture_at(2).unwrap());
        t.read_marks.free = Some(10);
        (t.retired_epoch, t.budget.serial, t.budget.next_check) = (20, 499, 0);
        t.keep_to_budget();
        assert!(t.textures.contains_key(&2) && !t.host.is_evicted(2));
        assert_eq!(t.textures[&2].dropped, 0);
        assert!(Rc::ptr_eq(&t.host.texture_at(2).unwrap(), &whole.upgrade().unwrap()));
    }

    /// A copy nothing used since it was made stays whole however long it waits: the title made it
    /// for work still to come.
    #[test]
    fn a_copy_never_used_since_it_was_made_stays_whole() {
        let mut mem = Vec::new();
        let mut t = cold_title(&[2], 4, &mut mem);
        let made = t.textures[&2].made_at;
        t.textures.get_mut(&2).unwrap().used = made;
        t.read_marks.free = Some(10);
        (t.retired_epoch, t.budget.serial, t.budget.next_check) = (20, 499, 0);
        t.keep_to_budget();
        assert_eq!(t.textures[&2].dropped, 0, "never used: whole");
        t.textures.get_mut(&2).unwrap().used = made + 1;
        t.budget.next_check = 0;
        t.keep_to_budget();
        assert_eq!(t.textures[&2].dropped, COLD_TRIM_LEVELS, "used once, then 30 s cold: trimmed");
    }

    /// A volume is never trimmed: a smaller copy halves its width and height, not its depth, and
    /// such a copy came out wrong (the lighthouse shot's sea white, 5 Dec).
    #[test]
    fn a_cold_volume_stays_whole() {
        let mut mem = Vec::new();
        let mut t = cold_title(&[], 4, &mut mem);
        texture_of(&mut t, 2, Dimension::Tex3d, 4, &mut mem);
        t.host.heap_at(0x1000).expect("the heap").0.shows(3, Some(2));
        t.textures.get_mut(&2).unwrap().used = 90;
        t.read_marks.free = Some(10);
        (t.retired_epoch, t.budget.serial, t.budget.next_check) = (20, 499, 0);
        t.keep_to_budget();
        assert!(!trimmable(&t.textures[&2]));
        assert_eq!(t.textures[&2].dropped, 0, "a volume stays whole");
        assert!(!t.read_marks.trimmed(2));
    }

    /// Without the marks the cold path keeps its own rule (`cold_use_limit` sets no limit); with
    /// them and memory short, no copy may go before a sync 30 s old is known.
    #[test]
    fn the_cold_gate_needs_the_marks_short_memory_and_a_sync_30_s_old() {
        let mut t = Title::new(Recording::default(), Arc::new(PoolTable::default()));
        t.read_marks.on = false;
        assert_eq!(t.cold_use_limit(), Some(u64::MAX));
        t.read_marks.on = true;
        t.read_marks.free = Some(10);
        assert_eq!(t.cold_use_limit(), None, "no sync 30 s old yet");
        t.read_marks.note_sync(5, Instant::now().checked_sub(Duration::from_secs(31)).unwrap());
        assert_eq!(t.cold_use_limit(), Some(5));
        t.read_marks.free = Some(COLD_FREE_PERCENT);
        assert_eq!(t.cold_use_limit(), None, "not short of memory");
    }
}


/// LOCAL DIAG (not for commit): reads of entries that showed no texture, by why (the black-flash
/// census, with `BAREMETAL_SHADER_READ_MARKS=1 BAREMETAL_DIAG_MARKS_NO_ENSURE=1`): [title null (the
/// record names no texture), copy given up (evicted), not made yet (pending), made but not filled
/// (no upload), entry not showing its texture otherwise (mirror)], and the keys read most.
#[derive(Default)]
pub(crate) struct BlackReads {
    pub(crate) reasons: [u64; 6],
    pub(crate) keys: HashMap<usize, (u64, usize, String)>,
    pub(crate) logged: Option<Instant>,
}

pub(crate) static BLACK_READS: std::sync::Mutex<Option<BlackReads>> = std::sync::Mutex::new(None);

/// LOCAL DIAG (not for commit): per read heap entry, what it showed at the last take it was read
/// ((heap start, index) -> (key shown or 0, take)), and the flickers seen: an entry read while
/// showing a texture, then while showing none, then while showing it again within a second (what a
/// short black flash is to the host), by key with the reason it showed none.
#[derive(Default)]
pub(crate) struct Flickers {
    pub(crate) last: HashMap<(u64, usize), (usize, u64, Instant)>,
    pub(crate) went_null: HashMap<(u64, usize), (usize, Instant, usize)>,
    pub(crate) by_key: HashMap<usize, (u64, usize, String)>,
    pub(crate) count: u64,
    pub(crate) unfilled: u64,
    pub(crate) unfilled_keys: HashMap<usize, (u64, String)>,
    pub(crate) logged: Option<Instant>,
}

pub(crate) static FLICKERS: std::sync::Mutex<Option<Flickers>> = std::sync::Mutex::new(None);

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// LOCAL DIAG: classifies marked reads of entries that showed no texture ([`BlackReads`]) and,
    /// once a second, logs the counts since the last line with the frame and the keys read most.
    fn classify_unshown(&mut self, heap: &std::rc::Rc<crate::native::list::NativeHeap<B>>, indices: &[usize]) {
        let mut guard = BLACK_READS.lock().unwrap_or_else(|e| e.into_inner());
        let b = guard.get_or_insert_with(BlackReads::default);
        for &index in indices {
            let reason = match self.host.entry_texture(heap, index) {
                None => 0,
                Some((key, _)) => {
                    let r = if self.host.is_evicted(key) {
                        1
                    } else if self.pending.contains_key(&key) {
                        2
                    } else if self.textures.get(&key).is_some_and(|t| t.uploads == 0) {
                        3
                    } else if !self.textures.contains_key(&key) {
                        5
                    } else {
                        4
                    };
                    let shape = self
                        .textures
                        .get(&key)
                        .map(|t| &t.info)
                        .or_else(|| self.pending.get(&key))
                        .map_or_else(String::new, |i| format!("fmt {} {}x{}x{} mips {}", i.format, i.width, i.height, i.depth_or_layers, i.layout.mips.len()));
                    // LOCAL DIAG (BAREMETAL_DIAG_PLACED_FATE=1): for a key with no copy at all, why, as it is read.
                    let shape = if r == 5 && shape.is_empty() && !b.keys.contains_key(&key) && crate::native::glue::diag_placed_fate_on() {
                        match self.host.entry_texture(heap, index) {
                            Some((_, Some((address, res)))) => {
                                let info = crate::resource::placed_info(address, &res);
                                let mapped = self.host.memory().resolve(address, 1).is_some();
                                let owner = match self.placed.get(&address) {
                                    None => "none".to_string(),
                                    Some(&(o, _)) if o == key => "itself".to_string(),
                                    Some(&(o, _)) => format!("{o:#x} (made {})", self.textures.contains_key(&o)),
                                };
                                let view = info.as_ref().map_or_else(|| "REFUSED".to_string(), |i| format!("fmt {} dim {:?} {}x{}x{} mips {}", i.format, i.dimension, i.width, i.height, i.depth_or_layers, i.layout.mips.len()));
                                format!("[placed at {address:#x}: {view}; mapped {mapped}; owner {owner}; host knows {}; words {res:08x?}]", self.host.knows(key))
                            }
                            Some((_, None)) => "[object view: object texture never made]".to_string(),
                            None => "[entry gone]".to_string(),
                        }
                    } else {
                        shape
                    };
                    let e = b.keys.entry(key).or_insert((0, r, shape));
                    e.0 += 1;
                    e.1 = r;
                    r
                }
            };
            b.reasons[reason] += 1;
        }
        let now = Instant::now();
        if b.logged.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1)) {
            return;
        }
        b.logged = Some(now);
        let total: u64 = b.reasons.iter().sum();
        if total > 0 {
            const NAMES: [&str; 6] = ["title null", "given up", "not made yet", "not filled", "entry not showing it", "no copy"];
            let mut top: Vec<_> = b.keys.iter().map(|(&k, v)| (v.0, k, v.1, v.2.clone())).collect();
            top.sort_unstable_by(|a, c| c.0.cmp(&a.0));
            let top: Vec<String> = top.iter().take(6).map(|(n, k, r, s)| format!("{k:#x} {s} ({}) x{n}", NAMES[*r])).collect();
            tracing::info!(
                frame = crate::frame::current(),
                "black reads since the last line: {}; keys read most: {}",
                NAMES.iter().zip(b.reasons).map(|(n, c)| format!("{n} {c}")).collect::<Vec<_>>().join(", "),
                top.join(" | ")
            );
        }
        b.reasons = [0; 6];
        b.keys.clear();
    }
}


impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// LOCAL DIAG: follows a read entry's state across takes ([`Flickers`]); once a second, logs the
    /// flickers since the last line by key, shape and why the entry showed nothing.
    fn note_flicker(&mut self, heap: &std::rc::Rc<crate::native::list::NativeHeap<B>>, index: usize) {
        let mut guard = FLICKERS.lock().unwrap_or_else(|e| e.into_inner());
        let f = guard.get_or_insert_with(Flickers::default);
        let now = Instant::now();
        let take = self.read_marks.counts.takes;
        let shown = heap.shown(index).unwrap_or(0);
        let at = (heap.start, index);
        let prev = f.last.insert(at, (shown, take, now));
        match prev {
            Some((was, _, _)) if was != 0 && shown == 0 => {
                // Shown before, none now: why none.
                let reason = match self.host.entry_texture(heap, index) {
                    None => 0,
                    Some((key, _)) if key != was => 5,
                    Some((key, _)) => {
                        if self.host.is_evicted(key) {
                            1
                        } else if self.pending.contains_key(&key) {
                            2
                        } else if self.textures.get(&key).is_some_and(|t| t.uploads == 0) {
                            3
                        } else {
                            4
                        }
                    }
                };
                f.went_null.insert(at, (was, now, reason));
            }
            _ if shown != 0 => {
                if self.textures.get(&shown).is_some_and(|t| t.uploads == 0 && t.uploaded_mips != u32::MAX) {
                    f.unfilled += 1;
                    let shape = self.textures.get(&shown).map_or_else(String::new, |t| {
                        let i = &t.info;
                        format!("fmt {} {}x{}x{} mips {}", i.format, i.width, i.height, i.depth_or_layers, i.layout.mips.len())
                    });
                    f.unfilled_keys.entry(shown).or_insert((0, shape)).0 += 1;
                }
                if let Some((was, since, reason)) = f.went_null.remove(&at)
                    && was == shown
                    && now.saturating_duration_since(since) < Duration::from_secs(1)
                {
                    f.count += 1;
                    let shape = self
                        .textures
                        .get(&shown)
                        .map(|t| &t.info)
                        .map_or_else(String::new, |i| format!("fmt {} {}x{}x{} mips {}", i.format, i.width, i.height, i.depth_or_layers, i.layout.mips.len()));
                    let e = f.by_key.entry(shown).or_insert((0, reason, shape));
                    e.0 += 1;
                    e.1 = reason;
                }
            }
            _ => {}
        }
        if f.logged.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1)) {
            return;
        }
        f.logged = Some(now);
        if f.count > 0 {
            const WHY: [&str; 6] = ["record names no texture", "given up", "not made yet", "not filled", "entry not showing it", "record names another texture"];
            let mut top: Vec<_> = f.by_key.iter().map(|(&k, v)| (v.0, k, v.1, v.2.clone())).collect();
            top.sort_unstable_by(|a, c| c.0.cmp(&a.0));
            let top: Vec<String> = top.iter().take(6).map(|(n, k, r, s)| format!("{k:#x} {s} ({}) x{n}", WHY[*r])).collect();
            tracing::info!(frame = crate::frame::current(), flickers = f.count, "entry flickers since the last line: {}", top.join(" | "));
        }
        if f.unfilled > 0 {
            let mut top: Vec<_> = f.unfilled_keys.iter().map(|(&k, v)| (v.0, k, v.1.clone())).collect();
            top.sort_unstable_by(|a, c| c.0.cmp(&a.0));
            let top: Vec<String> = top.iter().take(6).map(|(n, k, s)| format!("{k:#x} {s} x{n}")).collect();
            tracing::info!(frame = crate::frame::current(), reads = f.unfilled, "reads of shown copies not filled yet since the last line: {}", top.join(" | "));
        }
        f.count = 0;
        f.by_key.clear();
        f.unfilled = 0;
        f.unfilled_keys.clear();
    }
}


/// LOCAL DIAG (not for commit, `BAREMETAL_DIAG_POP=1`): content events at a copy's upload: all
/// zeros uploaded over content it had ("blank over content"), and content going back to a hash it
/// had two uploads before within a second ("content flicker": A, B, A). Logged once a second.
#[derive(Default)]
pub(crate) struct ContentEvents {
    pub(crate) history: HashMap<usize, [(Option<crate::native::content_hash::Hash>, Instant); 2]>,
    pub(crate) blank_over: HashMap<usize, (u64, String)>,
    pub(crate) back: HashMap<usize, (u64, String)>,
    pub(crate) counts: [u64; 3],
    pub(crate) logged: Option<Instant>,
}

pub(crate) static CONTENT: std::sync::Mutex<Option<ContentEvents>> = std::sync::Mutex::new(None);

pub(crate) fn note_content(key: usize, info: &super::TextureInfo, blank: bool, uploads: u64, uploaded_mips: u32, hash: crate::native::content_hash::Hash, writes: bool) {
    let mut guard = CONTENT.lock().unwrap_or_else(|e| e.into_inner());
    let c = guard.get_or_insert_with(ContentEvents::default);
    let now = Instant::now();
    let shape = || format!("fmt {} {}x{}x{} mips {}", info.format, info.width, info.height, info.depth_or_layers, info.layout.mips.len());
    c.counts[0] += 1;
    if blank && uploads > 0 && uploaded_mips != 0 && writes {
        c.counts[1] += 1;
        c.blank_over.entry(key).or_insert_with(|| (0, shape())).0 += 1;
    }
    let h = c.history.entry(key).or_insert([(None, now); 2]);
    if uploads >= 2 && h[0].0 == Some(hash) && h[1].0 != Some(hash) && now.saturating_duration_since(h[0].1) < Duration::from_secs(1) {
        c.counts[2] += 1;
        c.back.entry(key).or_insert_with(|| (0, shape())).0 += 1;
    }
    // h[0]: two uploads ago, h[1]: the last one.
    *h = [h[1], (Some(hash), now)];
    if c.history.len() > 1 << 18 {
        c.history.clear();
    }
    if c.logged.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1)) {
        return;
    }
    c.logged = Some(now);
    if c.counts[1] + c.counts[2] > 0 {
        let top = |m: &HashMap<usize, (u64, String)>| {
            let mut v: Vec<_> = m.iter().map(|(&k, (n, s))| (*n, k, s.clone())).collect();
            v.sort_unstable_by(|a, b| b.0.cmp(&a.0));
            v.iter().take(5).map(|(n, k, s)| format!("{k:#x} {s} x{n}")).collect::<Vec<_>>().join(" | ")
        };
        tracing::info!(
            frame = crate::frame::current(),
            uploads = c.counts[0],
            blank_over_content = c.counts[1],
            content_back = c.counts[2],
            "content events since the last line: blank over content: {}; back to earlier content: {}",
            top(&c.blank_over),
            top(&c.back)
        );
    }
    c.counts = [0; 3];
    c.blank_over.clear();
    c.back.clear();
}


/// LOCAL DIAG (not for commit, `BAREMETAL_DIAG_POP=1`): events that replace what the GPU wrote in a
/// texture it writes (render target, UAV, or marked GPU-written): an upload of title memory into it,
/// or its copy made again. Counted by kind and key, logged once a second.
#[derive(Default)]
pub(crate) struct GpuWrittenEvents {
    pub(crate) by: HashMap<(&'static str, usize), (u64, String)>,
    pub(crate) count: u64,
    pub(crate) logged: Option<Instant>,
}

pub(crate) static GPU_WRITTEN: std::sync::Mutex<Option<GpuWrittenEvents>> = std::sync::Mutex::new(None);

pub(crate) fn note_gpu_written(what: &'static str, key: usize, info: &super::TextureInfo, blank: bool, gpu_written: bool) {
    let mut guard = GPU_WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    let g = guard.get_or_insert_with(GpuWrittenEvents::default);
    let now = Instant::now();
    g.count += 1;
    g.by.entry((what, key)).or_insert_with(|| {
        let rt = info.render_target();
        let uav = info.flags & super::UNORDERED_ACCESS != 0;
        (0, format!("fmt {} {}x{}x{} rt={rt} uav={uav} gpu_written={gpu_written} blank={blank}", info.format, info.width, info.height, info.depth_or_layers))
    }).0 += 1;
    if g.logged.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1)) {
        return;
    }
    g.logged = Some(now);
    let mut top: Vec<_> = g.by.iter().map(|((w, k), (n, s))| (*n, *w, *k, s.clone())).collect();
    top.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let top: Vec<String> = top.iter().take(6).map(|(n, w, k, s)| format!("{w} {k:#x} {s} x{n}")).collect();
    tracing::info!(frame = crate::frame::current(), events = g.count, "GPU-written texture events since the last line: {}", top.join(" | "));
    g.count = 0;
    g.by.clear();
}
