//! Reads title texture memory and stages data for the host upload.
use super::*;

impl Job {
    /// Reads its memory into `tiled` (kept from job to job: a fresh buffer each time maps and
    /// faults in new pages) and detiles it unless it is what the host texture holds.
    pub(super) fn read(&self, tiled: &mut Vec<u8>) -> Ready {
        let started = std::time::Instant::now();
        // Sampled before the whole read: a write between the two is then a change to the next
        // probe, not part of what it compares with.
        let probe = probe_hash(
            Some(&self.pools),
            self.memory,
            self.size,
            Some(&self.layout),
            false,
            self.partial,
            tiled,
        );
        if tiled.len() < self.size {
            tiled.resize(self.size, 0);
        }
        let tiled = &mut tiled[..self.size];
        let unreadable = read_into(Some(&self.pools), self.memory, tiled, self.partial);
        let read = started.elapsed();
        let hash = crate::native::content_hash::hash(tiled);
        let hashed = started.elapsed();
        let changed = self.last != Some(hash);
        if changed && env_set!("BAREMETAL_DIAG_ABA") {
            note_aba(self.key, &self.layout, tiled, hash, unreadable);
        }
        let addressable = self.layout.addressable();
        // A texture the host holds keeps the mips the title has unmapped (`BAREMETAL_KEEP_UNREADABLE`,
        // on unless 0; [`unreadable_mips`]): zeros are not uploaded over them.
        let kept = if unreadable && changed && self.uploaded_mips != 0 && keep_unreadable() {
            unreadable_mips(&self.pools, self.memory, &self.layout)
        } else {
            0
        };
        // LOCAL DIAG (not for commit, BAREMETAL_DIAG_KEEP_ZERO_MIPS=1): the black-flash intervention
        // test: a level that had content and reads all zeros now is kept as the host has it, as an
        // unmapped one is (the title re-streaming it: zeros until its data is written back).
        let kept = if changed && self.uploaded_mips != 0 && env_set!("BAREMETAL_DIAG_KEEP_ZERO_MIPS") {
            let zero = zero_mips_of(tiled, &self.layout) & self.uploaded_mips & !kept;
            if zero != 0 {
                note_kept_zero(self.key, &self.layout, zero);
            }
            kept | zero
        } else {
            kept
        };
        let blank = changed && addressable && kept == 0 && is_all_zero(tiled);
        #[cfg(target_os = "macos")]
        let mut comparison = self
            .snapshot
            .as_ref()
            .filter(|_| changed)
            .map(|snapshot| snapshot.compare(self, tiled, unreadable, blank));
        #[cfg(target_os = "macos")]
        // Row bands would carry the zeros of the kept mips: the levels are chosen below instead.
        let bands = comparison.as_mut().and_then(|c| c.bands.take()).filter(|_| kept == 0);
        #[cfg(target_os = "macos")]
        let row_base = bands.as_ref().and(self.last);
        #[cfg(not(target_os = "macos"))]
        let bands: Option<(Vec<Level>, u32)> = None;
        let levels = changed.then(|| {
            if let Some((bands, mips)) = bands {
                (bands, mips, Ok(()))
            } else if blank && self.uploaded_mips == 0 {
                // Guess: fresh host textures start zeroed (`MTLStorageMode::Shared`; Metal does not
                // document it, see docs/native-host.md), so a never-uploaded
                // all-zero texture needs neither staging allocation, CPU detile, nor `replaceRegion`.
                (Vec::new(), 0, Ok(()))
            } else {
                detile_changed_keeping(
                    &self.layout,
                    self.dimension,
                    self.format,
                    tiled,
                    self.uploaded_mips,
                    self.skip,
                    kept,
                )
            }
        });
        Ready {
            #[cfg(target_os = "macos")]
            comparison,
            #[cfg(target_os = "macos")]
            row_base,
            key: self.key,
            serial: self.serial,
            bytes: self.size,
            hash,
            probe,
            unreadable,
            kept,
            blank,
            levels,
            cost: [read, hashed - read, started.elapsed() - hashed],
        }
    }
}


/// LOCAL DIAG: the levels (bit `m` for `m < 32`; the tail's levels together) whose bytes are all
/// zero in every slice of `tiled`, as [`unreadable_mips`] splits a texture's memory.
fn zero_mips_of(tiled: &[u8], layout: &Layout) -> u32 {
    let slice_size = layout.slice_size as usize;
    let mips = layout.mips.len().min(32);
    let tail = layout.first_tail_mip as usize;
    let tail_end = if tail == 0 { slice_size } else if tail < layout.mips.len() { layout.mips[tail - 1].offset as usize } else { 0 };
    let mut mask = 0u32;
    for mip in 0..mips {
        let (start, end) = if mip >= tail {
            (0, tail_end)
        } else {
            let end = if mip > 0 { layout.mips[mip - 1].offset as usize } else { slice_size };
            (layout.mips[mip].offset as usize, end)
        };
        if end <= start {
            continue;
        }
        if (0..layout.slices as usize).all(|s| tiled.get(s * slice_size + start..s * slice_size + end).is_some_and(is_all_zero)) {
            mask |= 1 << mip;
        }
    }
    mask
}

/// LOCAL DIAG: levels kept over zeros, counted and logged once a second with the keys.
fn note_kept_zero(key: usize, layout: &Layout, mask: u32) {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};
    static KEPT: std::sync::Mutex<Option<(u64, HashMap<usize, (u64, String)>, Option<Instant>)>> = std::sync::Mutex::new(None);
    let mut g = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let (n, by, logged) = g.get_or_insert_with(|| (0, HashMap::new(), None));
    *n += 1;
    let d = &layout.desc;
    by.entry(key).or_insert_with(|| (0, format!("{}x{} mips {} kept {mask:#x}", d.width, d.height, layout.mips.len()))).0 += 1;
    let now = Instant::now();
    if logged.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1)) {
        return;
    }
    *logged = Some(now);
    let mut top: Vec<_> = by.iter().map(|(k, (c, s))| (*c, *k, s.clone())).collect();
    top.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let top: Vec<String> = top.iter().take(6).map(|(c, k, s)| format!("{k:#x} {s} x{c}")).collect();
    tracing::info!(kept = *n, "zero levels kept over content since the last line: {}", top.join(" | "));
    *n = 0;
    by.clear();
}


/// LOCAL DIAG (not for commit, `BAREMETAL_DIAG_ABA=1`): what the middle state of a content flip
/// (A, then B, then A again within a second) holds: per level, the share of 4 KiB blocks all zero in
/// A and in B, whether B's read had unmapped memory, and how many blocks differ.
fn note_aba(key: usize, layout: &Layout, tiled: &[u8], hash: crate::native::content_hash::Hash, unreadable: bool) {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};
    type State = (crate::native::content_hash::Hash, Vec<(u32, u32)>, bool, Instant, Vec<u64>);
    static HISTORY: std::sync::Mutex<Option<HashMap<usize, [Option<State>; 2]>>> = std::sync::Mutex::new(None);
    static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    const BLOCK: usize = 4096;
    let slice_size = layout.slice_size as usize;
    let mips = layout.mips.len().min(32);
    let tail = layout.first_tail_mip as usize;
    let tail_end = if tail == 0 { slice_size } else if tail < layout.mips.len() { layout.mips[tail - 1].offset as usize } else { 0 };
    // Per level: (blocks, zero blocks); and a coarse block hash list to count blocks that differ.
    let mut profile = Vec::new();
    for mip in 0..mips {
        let (start, end) = if mip >= tail {
            if mip > tail { break; }
            (0, tail_end)
        } else {
            let end = if mip > 0 { layout.mips[mip - 1].offset as usize } else { slice_size };
            (layout.mips[mip].offset as usize, end)
        };
        let (mut blocks, mut zero) = (0u32, 0u32);
        for s in 0..layout.slices as usize {
            let Some(bytes) = tiled.get(s * slice_size + start..s * slice_size + end) else { continue };
            for b in bytes.chunks(BLOCK) {
                blocks += 1;
                zero += u32::from(is_all_zero(b));
            }
        }
        profile.push((blocks, zero));
    }
    let sums: Vec<u64> = tiled.chunks(BLOCK).map(|b| b.iter().fold(0u64, |a, &x| a.wrapping_mul(31).wrapping_add(u64::from(x)))).collect();
    let now = Instant::now();
    let mut g = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    if map.len() > 1 << 17 {
        map.clear();
    }
    let h = map.entry(key).or_insert([None, None]);
    if let ([Some(a), Some(b)], true) = (&*h, true)
        && a.0 == hash
        && b.0 != hash
        && now.saturating_duration_since(a.3) < Duration::from_secs(1)
        && LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3000
    {
        let differ = a.4.iter().zip(&b.4).filter(|(x, y)| x != y).count();
        let levels: Vec<String> = a.1.iter().zip(&b.1).enumerate()
            .filter(|(_, (pa, pb))| pa != pb)
            .map(|(m, (pa, pb))| format!("L{m}: zero {}/{} -> {}/{}", pa.1, pa.0, pb.1, pb.0))
            .collect();
        let d = &layout.desc;
        tracing::info!(
            key = format!("{key:#x}"),
            "content flip A,B,A: {}x{} levels {} slices {}; B unmapped {}; blocks differing {differ}/{}; B held {:.0} ms; levels whose zero blocks changed: [{}]",
            d.width, d.height, layout.mips.len(), layout.slices, b.2, a.4.len(),
            now.saturating_duration_since(b.3).as_secs_f64() * 1000.0,
            levels.join(", ")
        );
    }
    *h = [h[1].take(), Some((hash, profile, unreadable, now, sums))];
}
