//! Which texture copies shaders read, told by the shaders themselves
//! (`BAREMETAL_SHADER_READ_MARKS=1`; `baremetal_shader::emit`, "Read marks").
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
//! names for the submission. The cold path of the budget ([`Title::keep_to_budget`]) then gives up
//! only copies nothing read for [`COLD_AFTER`], and only while macOS is short of memory
//! ([`COLD_FREE_PERCENT`]): heavy scenes name ~7 GB of copies, and paging them is what made the
//! intro crawl (1.3 s frames) and a window run freeze (GPU time-outs at 0.1 GB free).
//!
//! [`NativeHost::lock_words`]: crate::native::host::NativeHost
//! [`Tracked::used`]: super::Tracked
//! [`Tracked::last_named_epoch`]: super::Tracked

#[cfg(target_os = "macos")]
use super::bake::Work;
use crate::native::host::DescriptorBackend;
use crate::native::title::Title;
use baremetal_backend::resources::PresentBackend;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::{AcqRel, Relaxed}};
use std::time::{Duration, Instant};

/// How long nothing (shader mark, table, constant the bake scan found, copy) may have read a copy
/// before the budget's cold path may give it up: turning away and back keeps a scene's copies.
pub(crate) const COLD_AFTER: Duration = Duration::from_secs(30);

/// Below this much free memory (macOS's percent, `kern.memorystatus_level`) the cold path gives up
/// copies: the headless intro sits at 12-21% and its paging stall set in at 9-12% (5 Dec).
pub(crate) const COLD_FREE_PERCENT: u32 = 15;

/// How often the marks are taken while no copy is given up and no budget check is due: the stamps
/// only need to be much finer than [`COLD_AFTER`].
const TAKE_EVERY: Duration = Duration::from_millis(250);

/// The first word of the read marks in the buffer bound at `u1` of the memory space, and how many
/// words they take (one bit per heap index).
const FIRST_WORD: usize = (baremetal_shader::emit::VIEW_READS / 32) as usize;
const WORDS: usize = (baremetal_shader::emit::HEAP_VIEWS / 32) as usize;

/// Copies the cold path gave up since the trace's last line, and their bytes.
static COLD_GIVEN_UP: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// What the host keeps of the read marks.
pub(crate) struct State {
    /// Whether shaders mark their reads (`BAREMETAL_SHADER_READ_MARKS=1`).
    pub(crate) on: bool,
    /// When the marks were taken last.
    taken: Option<Instant>,
    /// Each sync's budget serial and time, oldest first, back to the newest sync at least
    /// [`COLD_AFTER`] old: what "not read for that long" is in submissions.
    syncs: VecDeque<(u64, Instant)>,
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
}

impl Default for State {
    fn default() -> Self {
        State {
            on: crate::native::shaders::read_marks_on(),
            taken: None,
            syncs: VecDeque::new(),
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
    /// At a sync, before the budget decides: notes the sync's time and, when due, takes the
    /// shaders' read marks ([`Self::take_read_marks_now`]): at every sync while copies are given
    /// up (one read again is made for the next submission) or a budget check is due, else every
    /// [`TAKE_EVERY`].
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
            || self.host.any_evicted()
            || self.read_marks.taken.is_none_or(|t| now.saturating_duration_since(t) >= TAKE_EVERY);
        if due {
            self.read_marks.taken = Some(now);
            self.take_read_marks_now();
        }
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
        for heap in &heaps {
            let mut unshown = Vec::new();
            for &index in marked.iter().take_while(|&&i| i < heap.count) {
                let Some(key) = heap.shown(index) else {
                    unshown.push(index);
                    continue;
                };
                let owner = self.owner_of(key);
                let owner = sharing.get(&owner).copied().unwrap_or(owner);
                if let Some(t) = self.textures.get_mut(&owner) {
                    t.used = t.used.max(serial);
                    t.last_named_epoch = t.last_named_epoch.max(epoch);
                    stamped += 1;
                }
            }
            if !unshown.is_empty() {
                unshown_all += unshown.len() as u64;
                made += self.make_marked(heap, &unshown);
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

    /// The newest budget serial a copy's last use may be at for the cold path to give it up now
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

    /// The cold path gave up `keys` (`BAREMETAL_TRACE_TEXTURE_SYNC` counts them).
    pub(crate) fn note_cold_given_up(&self, keys: &[usize]) {
        let bytes: u64 = keys.iter().filter_map(|k| self.textures.get(k)).map(|t| t.host_bytes).sum();
        COLD_GIVEN_UP[0].fetch_add(keys.len() as u64, Relaxed);
        COLD_GIVEN_UP[1].fetch_add(bytes, Relaxed);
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
            cold_given_up = take(&COLD_GIVEN_UP[0]),
            cold_given_up_mib = take(&COLD_GIVEN_UP[1]) >> 20,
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

    fn texture(t: &mut Title<Recording>, key: usize, mem: &mut Vec<Vec<u8>>) {
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: 64,
            height: 64,
            depth: 1,
            mips: 1,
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
                dimension: Dimension::Tex2d,
                format: 28,
                width: 64,
                height: 64,
                depth_or_layers: 1,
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

    /// A marked entry stamps the copy it shows used and at the newest epoch; with memory short, the
    /// cold path then keeps it and gives up the copy an entry only shows, once no use of it is
    /// 30 s recent. With memory to spare, or the marks off, nothing new goes.
    #[test]
    fn marked_copies_stay_and_unread_shown_ones_go_only_when_memory_is_short() {
        let mut t = Title::new(Recording::default(), Arc::new(PoolTable::default()));
        let mut mem = Vec::new();
        texture(&mut t, 1, &mut mem);
        texture(&mut t, 2, &mut mem);
        let heap = t.host.heap(HeapKind::Resource, 0x1000, 8).unwrap();
        heap.shows(3, Some(1));
        heap.shows(5, Some(2));
        t.set_texture_budget(1);
        t.cold_heap_evict = true;
        t.read_marks.on = true;
        t.read_marks.free = Some(50);
        // Two old syncs: one 40 s ago at serial 100, one now at 400.
        let now = Instant::now();
        t.read_marks.note_sync(100, now.checked_sub(Duration::from_secs(40)).unwrap());
        for key in [1, 2] {
            t.textures.get_mut(&key).unwrap().used = 90;
        }
        t.gpu_epoch = 7;
        t.retired_epoch = 9;
        t.budget.serial = 399;
        mark(&t, 3);
        t.take_read_marks_now();
        assert_eq!(t.textures[&1].used, 400, "marked: used at this sync");
        assert_eq!(t.textures[&1].last_named_epoch, 7, "marked: at the newest submitted epoch");
        assert_eq!(t.textures[&2].used, 90, "not marked: untouched");

        // Plenty free: the cold path gives up nothing.
        t.budget.next_check = 0;
        t.keep_to_budget();
        assert!(t.textures.contains_key(&2), "memory to spare: a shown copy stays");

        // Memory short: the unread shown copy goes, the marked one stays (its epoch retired too).
        t.read_marks.free = Some(10);
        t.retired_epoch = 20;
        t.budget.serial = 499;
        t.budget.next_check = 0;
        t.keep_to_budget();
        assert!(!t.textures.contains_key(&2), "unread for 30 s with memory short: given up");
        assert!(t.host.is_evicted(2));
        assert!(t.textures.contains_key(&1), "read 0 s ago: kept");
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
