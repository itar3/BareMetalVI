//! `BAREMETAL_POOL_WINDOWS_TEXTURES_OUT` (with `BAREMETAL_POOL_WINDOWS`, best with
//! `BAREMETAL_POOL_WINDOW_MIB=1`): pool windows that hold only textures leave the page table, so
//! their pages are no longer kept resident for the GPU.
//!
//! A texture's bytes in title memory are the console's layout of it. The GPU never samples them:
//! a draw samples the texture's host copy, which the host detiled from them. Yet the window
//! buffers that show title memory to shaders reading by address cover them, and every window
//! the page table names is resident (the heap's residency set keeps the buffers its pairs name),
//! so each texture took its bytes twice in wired memory: once in the window, once as its copy.
//! In the headless intro a 1 MiB window holds only textures for 2 to 3 GB of the 7.8 GB of
//! Series S pools at the heaviest moments (5 Dec, memory census).
//!
//! Every few seconds the title side works out the windows whose bytes the title maps all lie
//! under textures ([`windows_out`]) and hands them to the host
//! ([`crate::native::host::NativeHost::exclude_windows`]), which frees their pairs (every heap
//! shows the null view there at once), lets their buffers go once the work submitted before has
//! finished, and builds the next page tables with their pages showing the pool's trap page
//! instead. A window stays in when:
//! - GPU work named memory in it (a buffer view, a root view, a span: the host marks it), ever;
//! - a texture over it is changing: uploaded blank (a movie's planes before the movie decodes
//!   into them), rewritten in place (a glyph cache), or rewritten whole again and again (a movie's
//!   planes, which the GPU decodes into by address);
//! - any byte the title maps there is under no texture (a buffer, the title's own data);
//! - its pool's trap page was written: the GPU wrote memory the host had left out (checked here,
//!   every round; the pool's windows go back in for good).
//!
//! With `=1` the textures that count are the sampled ones (copies filled from title memory, and
//! textures not made yet); with `=2` render targets, depth and other textures the GPU writes count
//! too (their host textures hold what the GPU wrote; their title memory holds nothing it reads).
//!
//! Guess (marked): the title does not read a texture's bytes by address on the GPU. A read there
//! now returns zeros; a write lands in the trap page and puts the pool's windows back in.

use crate::native::host::DescriptorBackend;
use crate::native::title::Title;
use baremetal_backend::resources::PresentBackend;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// How often the windows left out are worked out again.
const EVERY: Duration = Duration::from_secs(2);
/// Uploads after which a texture counts as rewritten again and again (a movie's planes).
const REWRITTEN: u64 = 4;

/// Which textures count (`BAREMETAL_POOL_WINDOWS_TEXTURES_OUT`): 0 none (off), 1 sampled
/// textures, 2 also the ones the GPU writes.
pub(crate) fn level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| {
        if !crate::native::windows::textures_out() {
            return 0;
        }
        match std::env::var("BAREMETAL_POOL_WINDOWS_TEXTURES_OUT").as_deref() {
            Ok("2") => 2,
            _ => 1,
        }
    })
}

#[derive(Default)]
pub(crate) struct State {
    /// When the windows left out were last worked out.
    at: Option<Instant>,
    /// When the line below was last logged.
    logged: Option<Instant>,
}

/// The windows (pool, window index, windows of `w` bytes) every byte of which that `mapped`
/// names lies under `covering`, and that no `changing` range touches. Ranges are
/// `(pool, offset, len)` in the pools' own offsets.
pub(crate) fn windows_out(
    w: usize,
    mapped: &[(usize, usize, usize)],
    covering: &[(usize, usize, usize)],
    changing: &[(usize, usize, usize)],
) -> HashSet<(usize, u64)> {
    // Each range cut at the windows it crosses.
    fn per_window(w: usize, ranges: &[(usize, usize, usize)]) -> HashMap<(usize, u64), Vec<(usize, usize)>> {
        let mut out: HashMap<(usize, u64), Vec<(usize, usize)>> = HashMap::new();
        for &(pool, off, len) in ranges {
            let (mut a, end) = (off, off.saturating_add(len));
            while a < end {
                let win = a / w;
                let stop = end.min((win + 1) * w);
                out.entry((pool, win as u64)).or_default().push((a, stop));
                a = stop;
            }
        }
        out
    }
    // Sorted, merged.
    fn merged(mut r: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
        r.sort_unstable();
        let mut out: Vec<(usize, usize)> = Vec::with_capacity(r.len());
        for (a, b) in r {
            match out.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => out.push((a, b)),
            }
        }
        out
    }
    let busy: HashSet<(usize, u64)> = per_window(w, changing).into_keys().collect();
    let mut covered = per_window(w, covering);
    let mut out = HashSet::new();
    for (win, m) in per_window(w, mapped) {
        if busy.contains(&win) {
            continue;
        }
        let Some(c) = covered.remove(&win) else { continue };
        let c = merged(c);
        // Every mapped range inside one covered run.
        let all = merged(m).iter().all(|&(a, b)| {
            let i = c.partition_point(|&(_, end)| end <= a);
            c.get(i).is_some_and(|&(s, e)| s <= a && b <= e)
        });
        if all {
            out.insert(win);
        }
    }
    out
}

impl<B: DescriptorBackend + PresentBackend> Title<B> {
    /// At a sync, every [`EVERY`]: the windows that hold only textures leave the page table, the
    /// others go back in, and the trap pages are checked (module docs).
    pub(crate) fn texture_windows_out(&mut self) {
        let level = level();
        if level == 0 {
            return;
        }
        let now = Instant::now();
        if self.windows_out.at.is_some_and(|t| now.duration_since(t) < EVERY) {
            return;
        }
        self.windows_out.at = Some(now);
        self.host.check_traps();
        let started = Instant::now();
        let pools = self.host.memory();
        let w = crate::native::windows::window() as usize;
        let (_, maps) = pools.mappings();
        let mapped: Vec<(usize, usize, usize)> = maps.iter().map(|(_, len, p, off)| (p.id, *off, *len)).collect();
        let (mut covering, mut changing) = (Vec::new(), Vec::new());
        let place = |memory: *const u8, size: usize| -> Option<(usize, usize, usize)> {
            let (pool, ptr) = pools.resolve(memory as u64, size as u64)?;
            Some((pool.id, ptr as usize - pool.base, size))
        };
        for (&key, t) in &self.textures {
            let changing_now = self.texture_paths.aliases.contains_key(&key)
                || t.blank
                || t.partial_rewrites > 0
                || t.uploads >= REWRITTEN
                || self.glyph_keys.contains(&key);
            let gpu_side = !self.holds_only_memory(key, t);
            if changing_now || (gpu_side && level < 2) {
                // Where its first byte is, as far as its size reaches: generous on purpose.
                if let Some((pool, ptr)) = pools.resolve(t.info.memory as u64, 1) {
                    changing.push((pool.id, ptr as usize - pool.base, t.info.size));
                }
                continue;
            }
            if let Some(r) = place(t.info.memory, t.info.size) {
                covering.push(r);
            }
        }
        for info in self.pending.values() {
            if let Some(r) = place(info.memory, info.size) {
                covering.push(r);
            }
        }
        let out = windows_out(w, &mapped, &covering, &changing);
        let wanted = out.len();
        let went = self.host.exclude_windows(out);
        if self.windows_out.logged.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(10)) {
            self.windows_out.logged = Some(now);
            tracing::info!(
                level,
                left_out = self.host.excluded_windows(),
                wanted,
                went_now = went,
                window_kib = w >> 10,
                took_ms = started.elapsed().as_millis() as u64,
                "pool windows that hold only textures, left out of the page table (BAREMETAL_POOL_WINDOWS_TEXTURES_OUT)"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 1 << 20;

    /// A window wholly under textures goes out; one with a byte the title maps under no texture
    /// stays, as does one a changing texture touches; bytes the title does not map do not matter.
    #[test]
    fn only_windows_whose_mapped_bytes_are_all_textures_go_out() {
        // Pool 3: windows 0..4 mapped (window 3 only half).
        let mapped = [(3, 0, 3 * W + W / 2)];
        let covering = [
            (3, 0, W),                // window 0 whole
            (3, W, W / 2),            // window 1: first half
            (3, W + W / 2 + 64, W),   // window 1: second half less 64 bytes; window 2 whole...
            (3, 2 * W, W),            // window 2 whole
            (3, 3 * W, W / 2),        // window 3: the half the title maps
        ];
        let changing = [(3, 2 * W + 100, 10)];
        let out = windows_out(W, &mapped, &covering, &changing);
        assert!(out.contains(&(3, 0)), "under one texture");
        assert!(!out.contains(&(3, 1)), "64 bytes under none");
        assert!(!out.contains(&(3, 2)), "a changing texture touches it");
        assert!(out.contains(&(3, 3)), "the half the title maps is all texture");
        assert_eq!(out.len(), 2);
    }

    /// Two textures that meet cover a window between them; another pool's ranges do not count.
    #[test]
    fn textures_that_meet_cover_a_window_and_pools_stay_apart() {
        let mapped = [(1, 0, W), (2, 0, W)];
        let covering = [(1, 0, W / 3), (1, W / 3, W - W / 3), (1, 0, 0)];
        let out = windows_out(W, &mapped, &covering, &[]);
        assert_eq!(out, HashSet::from([(1, 0)]), "pool 2 has no texture");
    }
}
