//! `BAREMETAL_TRACE_MEMORY` lines beside the texture and buffer breakdowns (#670): how much of
//! the title's pools the title shows the host and how much of them is in memory, the texture
//! copies whose last upload was blank, and the descriptor view table. The switch page says what
//! each line means. Called from `Title::trace_memory`.

use super::super::host::{DescriptorBackend, NativeHost};
use super::TextureInfo;
use baremetal_formats::texture::Dimension;
use super::super::title::Title;
use crate::descriptor::View;
use baremetal_backend::resources::PresentBackend;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

fn mib(b: u64) -> u64 {
    b >> 20
}

pub(super) fn report<B: PresentBackend + DescriptorBackend>(title: &Title<B>) {
    tracing::info!("memory by kind: pools: {}", pools(&title.host));
    let (spans, bytes) = super::super::host::span_pruning::retired_totals();
    tracing::info!(spans, bytes, "memory by kind: idle spans queued for retirement");
    tracing::info!("memory by kind: blank textures: {}", blank(title));
    tracing::info!("memory by kind: copy fates: {}", copy_fates(title));
    tracing::info!("memory by kind: read ages: {}", read_ages(title));
    tracing::info!("memory by kind: duplicates: {}", duplicates(title));
    tracing::info!("memory by kind: target sharing: {}", target_sharing(title));
    dump_targets_once(title);
    tracing::info!("memory by kind: levels the title dropped: {}", levels_dropped_by_title(title));
    tracing::info!("memory by kind: sampled levels: {}", sampled_levels(title));
    tracing::info!("memory by kind: title memory by use: {}", title_memory_by_use(title));
    tracing::info!("memory by kind: streaming: {}", streaming());
    tracing::info!("memory by kind: metal ledger: {}", baremetal_metal::ledger::report(title.host.backend.allocated_bytes()));
    tracing::info!("memory by kind: heap profile: {}", baremetal_core::heap_profile::report(20));
    tracing::info!("memory by kind: guest stacks: {}", baremetal_core::heap_profile::extra());
    tracing::info!(
        "memory by kind: views: {}; placed shapes named inline: {}",
        crate::descriptor::with_views(census),
        crate::descriptor::placed_shapes()
    );
    let [gc, gb, cc, cb] = crate::pipeline::held_by_kind();
    let back = crate::pipeline::read_backs();
    tracing::info!(
        "memory by kind: shader containers held: graphics {gc} ({} MiB), compute {cc} ({} MiB); read back from disk {}, title memory {}, failed {}",
        mib(gb as u64),
        mib(cb as u64),
        back[0],
        back[1],
        back[2],
    );
}

/// The title's pools: their bytes, the bytes the title shows the host now (each once), and their
/// pages in memory now.
fn pools<B: DescriptorBackend>(host: &NativeHost<B>) -> String {
    let tables = host.memory().mappings().1;
    let mut shown: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
    let mut bases: HashMap<usize, (usize, usize)> = HashMap::new();
    for (_, len, p, offset) in &tables {
        shown.entry(p.id).or_default().push((*offset, offset + len));
        bases.insert(p.id, (p.base, p.len));
    }
    let pool_bytes: u64 = bases.values().map(|&(_, len)| len as u64).sum();
    let shown_bytes: u64 = shown.into_values().map(|r| union_bytes(r) as u64).sum();
    let resident: u64 = bases
        .values()
        .map(|&(base, len)| resident_bytes(base, len))
        .sum();
    format!(
        "{} mapped ({} MiB), {} MiB shown by the title, {} MiB in memory",
        bases.len(),
        mib(pool_bytes),
        mib(shown_bytes),
        mib(resident),
    )
}

/// The texture copies (each once) whose last upload was blank.
/// Census periods a copy has been unshown, in buckets: under one, one, two to three, four to nine,
/// ten or more (or never seen shown).
fn idle_bucket(periods: u64) -> usize {
    match periods {
        0 => 0,
        1 => 1,
        2..=3 => 2,
        4..=9 => 3,
        _ => 4,
    }
}

/// LOCAL DIAG: what the texture copies are for. Shown (a heap entry shows it, or a submission being
/// made names it), or unshown: for how many census periods (since last seen shown), and what
/// keeps the budget from giving it up (the first of `Title::evictable`'s conditions it fails).
/// And the copies shown again since the last census, by how many censuses they were unshown at:
/// what giving up unshown copies would cost in copies made again.
fn copy_fates<B: PresentBackend + DescriptorBackend>(title: &Title<B>) -> String {
    use std::sync::Mutex;
    static STATE: Mutex<Option<(u64, HashMap<usize, u64>)>> = Mutex::new(None);
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let (census, last) = state.get_or_insert_with(|| (0, HashMap::new()));
    *census += 1;
    let now = *census;
    let mut shown = (0u64, 0u64);
    let mut idle = [(0u64, 0u64); 5];
    // evictable, not memory-only (target, depth, GPU-written, unordered), held elsewhere,
    // read lately, aliased.
    let mut blocked = [(0u64, 0u64); 5];
    let mut reshown = [(0u64, 0u64); 5];
    let mut blank = (0u64, 0u64);
    for (&key, t) in title.textures.iter() {
        let bytes = t.host_bytes;
        if title.host.texture_in_use(key) || title.budget.named.contains_key(&key) {
            shown.0 += 1;
            shown.1 += bytes;
            if let Some(&seen) = last.get(&key)
                && now - seen > 1
            {
                let b = idle_bucket(now - seen - 1);
                reshown[b].0 += 1;
                reshown[b].1 += bytes;
            }
            last.insert(key, now);
            continue;
        }
        let since = last.get(&key).map_or(u64::MAX, |&seen| now - seen);
        let b = idle_bucket(since);
        idle[b].0 += 1;
        idle[b].1 += bytes;
        if t.blank {
            blank.0 += 1;
            blank.1 += bytes;
        }
        let why = if !title.holds_only_memory(key, t) {
            1
        } else if Rc::strong_count(&t.texture) > 2 {
            2
        } else if title.heap_read_lately(key) {
            3
        } else if title.texture_paths.aliases.contains_key(&key) {
            4
        } else {
            0
        };
        blocked[why].0 += 1;
        blocked[why].1 += bytes;
    }
    last.retain(|k, _| title.textures.contains_key(k));
    let list = |a: &[(u64, u64); 5]| {
        a.iter().map(|&(n, b)| format!("{n} ({} MiB)", mib(b))).collect::<Vec<_>>().join(" / ")
    };
    format!(
        "given up after {} s unused so far {} ({} MiB), for bursts so far {} ({} MiB), by the mark rule so far {} ({} MiB, {} marks), given-up copies made again so far {} ({} MiB title); shown {} ({} MiB); unshown by censuses since last shown (<1 / 1 / 2-3 / 4-9 / 10+ or never) {}; unshown by what keeps them (evictable / target-depth-GPU-written-unordered / held elsewhere / read lately / aliased) {}; unshown blank {} ({} MiB); shown again since the last census, by censuses unshown (<1 / 1 / 2-3 / 4-9 / 10+) {}",
        title.budget.idle_after.unwrap_or(super::IDLE_AFTER).as_secs(),
        super::IDLE_GIVEN_UP[0].load(std::sync::atomic::Ordering::Relaxed),
        mib(super::IDLE_GIVEN_UP[1].load(std::sync::atomic::Ordering::Relaxed)),
        super::BURST_GIVEN_UP[0].load(std::sync::atomic::Ordering::Relaxed),
        mib(super::BURST_GIVEN_UP[1].load(std::sync::atomic::Ordering::Relaxed)),
        super::MARK_GIVEN_UP[0].load(std::sync::atomic::Ordering::Relaxed),
        mib(super::MARK_GIVEN_UP[1].load(std::sync::atomic::Ordering::Relaxed)),
        super::MARK_GIVEN_UP[2].load(std::sync::atomic::Ordering::Relaxed),
        super::MADE_AGAIN_SO_FAR[0].load(std::sync::atomic::Ordering::Relaxed),
        mib(super::MADE_AGAIN_SO_FAR[1].load(std::sync::atomic::Ordering::Relaxed)),
        shown.0,
        mib(shown.1),
        list(&idle),
        list(&blocked),
        blank.0,
        mib(blank.1),
        list(&reshown)
    )
}

/// LOCAL DIAG: copies listed in the game's tables (an entry shows them) by how long since a shader
/// mark, a table, the bake scan or a copy last read them (`Tracked::diag_read`; with
/// `BAREMETAL_SHADER_READ_MARKS=1` every read is seen): what releasing listed copies nothing reads
/// could win. And the listed copies unread for 30 s or more at the last census that were read
/// since: what such a release would have to make again.
fn read_ages<B: PresentBackend + DescriptorBackend>(title: &Title<B>) -> String {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static STATE: Mutex<Option<HashMap<usize, (u64, bool)>>> = Mutex::new(None);
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let last = state.get_or_insert_with(HashMap::new);
    let now = Instant::now();
    let clock = &title.budget.idle_clock;
    // How long ago serial `s` was, at most (the newest idle check at or before it); `None`: older
    // than the clock reaches.
    let ago = |s: u64| clock.iter().rev().find(|&&(at, _)| at <= s).map(|&(_, t)| now.saturating_duration_since(t));
    let mut listed = [0u64; 6];
    let mut unlisted = 0u64;
    let (mut reread, mut reread_bytes) = (0u64, 0u64);
    for (&key, t) in title.textures.iter() {
        let bytes = t.host_bytes;
        if !title.host.texture_in_use(key) {
            unlisted += bytes;
            continue;
        }
        let bucket = if t.diag_read == 0 {
            5
        } else {
            match ago(t.diag_read) {
                Some(d) if d < Duration::from_secs(10) => 0,
                Some(d) if d < Duration::from_secs(30) => 1,
                Some(d) if d < Duration::from_secs(60) => 2,
                Some(d) if d < Duration::from_secs(120) => 3,
                _ => 4,
            }
        };
        listed[bucket] += bytes;
        if let Some(&(prev, cold)) = last.get(&key)
            && cold
            && t.diag_read > prev
        {
            reread += 1;
            reread_bytes += bytes;
        }
        last.insert(key, (t.diag_read, (2..=5).contains(&bucket)));
    }
    last.retain(|k, _| title.textures.contains_key(k));
    format!(
        "listed copies by time since last read (<10 s / 10-30 s / 30-60 s / 1-2 min / 2 min+ / never) {} MiB; unlisted {} MiB; listed and unread for 30 s+ at the last census, read since: {} ({} MiB)",
        listed.iter().map(|&b| mib(b).to_string()).collect::<Vec<_>>().join(" / "),
        mib(unlisted),
        reread,
        mib(reread_bytes)
    )
}

/// LOCAL DIAG: copies whose texture data is identical to another copy's. Candidates share the
/// hash of their last upload and their shape (which may cover only the levels a copy holds); each
/// candidate's whole texture memory is then hashed (every other census, at most 2 GiB) to confirm.
/// What sharing one copy among identical ones would save, by format; and confirmed members whose
/// memory changed since they were last hashed (a shared copy would have to split then).
/// LOCAL DIAG (not for commit): render targets and depth by where the title placed them. Targets
/// whose title memory overlaps share it on the console (the title aliases transient targets in
/// one place, never using two that overlap at once); here each has a host texture of its own.
/// Groups: targets connected by overlapping title ranges (addresses). Per group, the smallest
/// heap that keeps apart every two targets the title keeps apart (which may be in use together):
/// in start order, each at the end of the furthest earlier target that ends before it starts in
/// title memory; the heap is the furthest end (the heaviest chain of title-disjoint targets).
fn target_sharing<B: PresentBackend + DescriptorBackend>(title: &Title<B>) -> String {
    // By physical place (pool, offset): the title maps one pool's pages under several addresses,
    // so targets at different addresses share memory (T1 vs T2, 5 Dec).
    let pools = title.host.memory();
    let mut seen = std::collections::HashSet::new();
    let mut placed: Vec<(usize, u64, u64, u64)> = Vec::new();
    let (mut targets, mut target_host, mut unplaced, mut unplaced_host) = (0u64, 0u64, 0u64, 0u64);
    for t in title.textures.values() {
        if !t.info.render_target() || !seen.insert(std::rc::Rc::as_ptr(&t.texture)) {
            continue;
        }
        let host = title.host.backend.texture_bytes(&t.texture);
        targets += 1;
        target_host += host;
        let size = t.info.size as u64;
        let ranges = pools.pool_ranges(t.info.memory as u64, size);
        if ranges.len() == 1 && ranges[0].2 >= size {
            placed.push((ranges[0].0, ranges[0].1, ranges[0].1 + size, host));
        } else {
            unplaced += 1;
            unplaced_host += host;
        }
    }
    placed.sort_unstable();
    let (mut groups, mut grouped, mut grouped_host, mut heaps, mut spans) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut best: Vec<(u64, usize, u64, u64)> = Vec::new();
    let mut i = 0;
    while i < placed.len() {
        let (pool, start, mut end, _) = placed[i];
        let mut j = i + 1;
        while j < placed.len() && placed[j].0 == pool && placed[j].1 < end {
            end = end.max(placed[j].2);
            j += 1;
        }
        if j - i >= 2 {
            let members = &placed[i..j];
            let host: u64 = members.iter().map(|m| m.3).sum();
            // In start order: a target goes after every earlier one that ends before it starts.
            let mut ends: Vec<(u64, u64)> = Vec::with_capacity(members.len());
            let mut heap = 0u64;
            for &(_, s, e, h) in members {
                let offset = ends.iter().filter(|&&(te, _)| te <= s).map(|&(_, he)| he).max().unwrap_or(0);
                ends.push((e, offset + h));
                heap = heap.max(offset + h);
            }
            groups += 1;
            grouped += (j - i) as u64;
            grouped_host += host;
            heaps += heap;
            spans += end - start;
            best.push((host.saturating_sub(heap), j - i, host, heap));
        }
        i = j;
    }
    best.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let top: Vec<String> =
        best.iter().take(5).map(|b| format!("{} targets {} MiB -> heap {} MiB", b.1, b.2 >> 20, b.3 >> 20)).collect();
    format!(
        "targets and depth {targets} ({} MiB host); sharing pool memory: {groups} groups of {grouped} targets ({} MiB host, pool span {} MiB); heaps keeping apart what the title keeps apart {} MiB, saves {} MiB; not in one pool range {unplaced} ({} MiB); fix 1 so far: {} targets made in shared blocks, {} of them made ahead and used, {} MiB saved; biggest: {}",
        target_host >> 20,
        grouped_host >> 20,
        spans >> 20,
        heaps >> 20,
        grouped_host.saturating_sub(heaps) >> 20,
        unplaced_host >> 20,
        super::SHARED_TARGETS[0].load(std::sync::atomic::Ordering::Relaxed),
        super::SHARED_TARGETS[1].load(std::sync::atomic::Ordering::Relaxed),
        super::SHARED_TARGETS[2].load(std::sync::atomic::Ordering::Relaxed) >> 20,
        top.join(", ")
    )
}

/// LOCAL DIAG (not for commit): with `BAREMETAL_DIAG_DUMP_TARGETS=1`, once (the first census with
/// at least 700 targets): every render target and depth texture, one line each, for working out a
/// shared layout offline (fix 1): title address and size, pool and offset, format, shape, levels,
/// host bytes, when made, whether GPU-written or aliased.
fn dump_targets_once<B: PresentBackend + DescriptorBackend>(title: &Title<B>) {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !env_set!("BAREMETAL_DIAG_DUMP_TARGETS") || DONE.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let targets: Vec<(&usize, &super::Tracked<B>)> = title.textures.iter().filter(|(_, t)| t.info.render_target()).collect();
    if targets.len() < 700 {
        return;
    }
    DONE.store(true, std::sync::atomic::Ordering::Relaxed);
    let pools = title.host.memory();
    for (&key, t) in targets {
        let i = &t.info;
        let origin = pools.pool_ranges(i.memory as u64, i.size as u64);
        let first = origin.first().map_or((0, 0), |r| (r.0, r.1));
        tracing::info!(
            "target dump: key {key:#x} at {:#x} size {} pool {} off {:#x} ranges {} fmt {} {}x{}x{} mips {} flags {:#x} host {} made {} gpu_written {} aliased {} shared_copy {}",
            i.memory as u64,
            i.size,
            first.0,
            first.1,
            origin.len(),
            i.format,
            i.width,
            i.height,
            i.depth_or_layers,
            i.layout.mips.len(),
            i.flags,
            title.host.backend.texture_bytes(&t.texture),
            t.made_at,
            t.gpu_written,
            title.texture_paths.aliases.contains_key(&key),
            std::rc::Rc::strong_count(&t.texture)
        );
    }
}

/// LOCAL DIAG (not for commit): levels a sampled copy still holds that the title has dropped
/// since the copy was made (fix 2's measure). (a) Unmapped or sampled by no view now: what the
/// copy would leave off if made now ([`Title::sampled_levels_to_leave_off`], else
/// [`super::unmapped_leading_mips`]). (b) Overwritten: from its finest kept level down, levels whose
/// title memory a later-made copy overlaps (the title placed another texture there; a later copy
/// of exactly the same range is taken for a second view of the same bytes, not a new texture).
/// Bytes are host bytes: the copy now minus the copy without those levels.
fn levels_dropped_by_title<B: PresentBackend + DescriptorBackend>(title: &Title<B>) -> String {
    use super::{host_texture_bytes, unmapped_leading_mips};
    let pools = title.host.memory();
    let mut ranges: Vec<(u64, u64, u64)> = title
        .textures
        .values()
        .map(|t| (t.info.memory as u64, t.info.memory as u64 + t.info.size as u64, t.made_at))
        .collect();
    ranges.sort_unstable();
    let mut reach = Vec::with_capacity(ranges.len());
    let mut far = 0u64;
    for r in &ranges {
        far = far.max(r.1);
        reach.push(far);
    }
    // Whether a copy made after `made` overlaps [a, b), other than one of `own` (start, end).
    let overwritten = |a: u64, b: u64, made: u64, own: (u64, u64)| -> bool {
        let mut i = ranges.partition_point(|r| r.0 < b);
        let mut steps = 0;
        while i > 0 && steps < 4096 {
            i -= 1;
            steps += 1;
            if reach[i] <= a {
                break;
            }
            let (s, e, m) = ranges[i];
            if e > a && m > made && (s, e) != own {
                return true;
            }
        }
        false
    };
    let bytes_without = |info: &super::TextureInfo, n: usize| info.host_desc_without(n).map_or(0, |d| host_texture_bytes(&d));
    let (mut scanned, mut na, mut ba, mut nb, mut bb, mut whole, mut bw, mut both, mut bu) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut nm, mut bm) = (0u64, 0u64);
    for (&key, t) in title.textures.iter() {
        if !title.holds_only_memory(key, t) {
            continue;
        }
        let Some(desc) = t.info.desc() else { continue };
        scanned += 1;
        let mips = desc.mips as usize;
        let now = title
            .sampled_levels_to_leave_off(key, &t.info, &pools)
            .unwrap_or_else(|| if title.full.contains(&key) { 0 } else { unmapped_leading_mips(&t.info, &pools) });
        let kept = bytes_without(&t.info, t.dropped);
        let a = now > t.dropped;
        if a {
            na += 1;
            ba += kept.saturating_sub(bytes_without(&t.info, now));
            // LOCAL DIAG: how much of (a) the mappings alone explain (the rest: views).
            let unmapped = unmapped_leading_mips(&t.info, &pools).min(mips.saturating_sub(1));
            if unmapped > t.dropped {
                nm += 1;
                bm += kept.saturating_sub(bytes_without(&t.info, unmapped));
            }
        }
        let layout = &t.info.layout;
        let limit = (layout.first_tail_mip as usize).min(mips.saturating_sub(1));
        let (mem, slice) = (t.info.memory as u64, layout.slice_size);
        let own = (mem, mem + t.info.size as u64);
        let mut k = 0usize;
        for level in t.dropped..limit {
            let start = layout.mips[level].offset;
            let end = if level > 0 { layout.mips[level - 1].offset } else { slice };
            if start >= end {
                break;
            }
            let slices = layout.slices.clamp(1, 64) as u64;
            if (0..slices).any(|s| overwritten(mem + s * slice + start, mem + s * slice + end, t.made_at, own)) {
                k += 1;
            } else {
                break;
            }
        }
        if k > 0 {
            nb += 1;
            if t.dropped + k >= mips {
                whole += 1;
                bw += kept;
                bb += kept;
            } else {
                bb += kept.saturating_sub(bytes_without(&t.info, t.dropped + k));
            }
        }
        if a && k > 0 {
            both += 1;
        }
        let gone = now.max(t.dropped + k);
        if gone > t.dropped {
            bu += if gone >= mips { kept } else { kept.saturating_sub(bytes_without(&t.info, gone)) };
        }
    }
    let mib = |b: u64| b >> 20;
    format!(
        "sampled copies scanned {scanned}; unmapped or sampled by no view since made: {na} copies ({} MiB in those levels); overwritten by a later texture: {nb} copies ({} MiB in those levels; {whole} wholly, {} MiB); both {both}; all together {} MiB; fix 2a so far: {} copies made again without levels the title dropped ({} MiB freed), trimmed copies now {}; of (a) by mappings alone {nm} copies ({} MiB); fix 2a backlog {}",
        mib(ba),
        mib(bb),
        mib(bw),
        mib(bu),
        super::FOLLOWED[0].load(std::sync::atomic::Ordering::Relaxed),
        mib(super::FOLLOWED[1].load(std::sync::atomic::Ordering::Relaxed)),
        title.trimmed.len(),
        mib(bm),
        title.budget.follow_later.len()
    )
}

fn duplicates<B: PresentBackend + DescriptorBackend>(title: &Title<B>) -> String {
    use crate::native::content_hash::{Hash, hash};
    use std::sync::Mutex;
    static STATE: Mutex<Option<(u64, HashMap<usize, Hash>)>> = Mutex::new(None);
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let (census, last) = state.get_or_insert_with(|| (0, HashMap::new()));
    *census += 1;
    if *census % 2 == 1 {
        return "(every other census)".into();
    }
    let mut groups: HashMap<(Hash, String), Vec<usize>> = HashMap::new();
    for (&key, t) in title.textures.iter() {
        let Some(h) = t.last else { continue };
        let i = &t.info;
        let shape = format!("{}:{}:{}x{}x{}:{}", i.format, i.size, i.width, i.height, i.depth_or_layers, i.layout.mips.len());
        groups.entry((h, shape)).or_default().push(key);
    }
    let pools = title.host.memory();
    let mut budget: u64 = 2 << 30;
    let (mut candidate_groups, mut candidates) = (0u64, 0u64);
    let (mut extra, mut extra_bytes, mut hashed, mut changed) = (0u64, 0u64, 0u64, 0u64);
    let mut by_format: HashMap<String, (u64, u64)> = HashMap::new();
    for keys in groups.values().filter(|k| k.len() > 1) {
        candidate_groups += 1;
        candidates += keys.len() as u64;
        let mut full: HashMap<Hash, Vec<usize>> = HashMap::new();
        for &k in keys {
            let t = &title.textures[&k];
            let size = t.info.size as u64;
            if budget < size {
                break;
            }
            // SAFETY: the mapping is linear over the whole range while the pool table is locked.
            let h = pools.with_linear_mapping(t.info.memory as u64, size, |_, ptr, _| unsafe {
                hash(std::slice::from_raw_parts(ptr, size as usize))
            });
            if let Some(h) = h {
                budget -= size;
                hashed += size;
                if last.insert(k, h).is_some_and(|prev| prev != h) {
                    changed += 1;
                }
                full.entry(h).or_default().push(k);
            }
        }
        for same in full.values().filter(|v| v.len() > 1) {
            let bytes: u64 = same.iter().map(|k| title.textures[k].host_bytes).sum();
            let saved = bytes - bytes / same.len() as u64;
            extra += same.len() as u64 - 1;
            extra_bytes += saved;
            let f = by_format.entry(format!("{}", title.textures[&same[0]].info.format)).or_default();
            f.0 += same.len() as u64 - 1;
            f.1 += saved;
        }
    }
    last.retain(|k, _| title.textures.contains_key(k));
    let mut formats: Vec<(String, (u64, u64))> = by_format.into_iter().collect();
    formats.sort_by_key(|f| std::cmp::Reverse(f.1.1));
    format!(
        "candidate groups {} ({} copies); confirmed duplicates {} copies, sharing would save {} MiB host; by format (format: copies, MiB) {}; hashed {} MiB; confirmed members whose memory changed since last hashed {}",
        candidate_groups,
        candidates,
        extra,
        mib(extra_bytes),
        formats.iter().take(8).map(|(f, (n, b))| format!("{f}: {n}, {}", mib(*b))).collect::<Vec<_>>().join("; "),
        mib(hashed),
        changed
    )
}

fn blank<B: PresentBackend + DescriptorBackend>(title: &Title<B>) -> String {
    let mut seen = HashSet::new();
    let (mut count, mut host, mut bytes) = (0u64, 0u64, 0u64);
    for t in title.textures.values() {
        if t.blank && t.last.is_some() && seen.insert(Rc::as_ptr(&t.texture)) {
            count += 1;
            host += title.host.backend.texture_bytes(&t.texture);
            bytes += t.info.size as u64;
        }
    }
    format!(
        "blank at their last upload {count} ({} MiB host, {} MiB title)",
        mib(host),
        mib(bytes)
    )
}

/// Memory-only texture copies against the finest level any heap entry may sample
/// (`host::sampled_levels`): host bytes in levels no view can sample (the title's views clamp them
/// off; it streamed those mips out), of them in textures whose top side is a power of two, and the
/// copies no entry shows.
fn sampled_levels<B: PresentBackend + DescriptorBackend>(title: &Title<B>) -> String {
    let finest = super::super::host::sampled_levels::finest_sampled(&title.host);
    let (samplers, min_above, max_below, sampler_lods) = super::super::host::sampled_levels::sampler_limits(&title.host);
    let (mut entries, mut clamped_textures) = (0u64, 0u64);
    for &(n, level) in finest.values() {
        entries += u64::from(n);
        clamped_textures += u64::from(level > 0);
    }
    let (mut memory_only, mut memory_bytes) = (0u64, 0u64);
    let (mut over, mut over_now, mut over_bytes, mut over_pow2) = (0u64, 0u64, 0u64, 0u64);
    let mut by_levels = [0u64; 4];
    let mut by_levels_bytes = [0u64; 4];
    let (mut unshown, mut unshown_bytes) = (0u64, 0u64);
    for (&key, t) in &title.textures {
        if !title.holds_only_memory(key, t) || title.texture_paths.aliases.contains_key(&key) {
            continue;
        }
        memory_only += 1;
        memory_bytes += t.host_bytes;
        let Some(&(_, level)) = finest.get(&key) else {
            unshown += 1;
            unshown_bytes += t.host_bytes;
            continue;
        };
        let levels = t.info.layout.mips.len().max(1);
        let need = (level as usize).min(levels - 1);
        if need <= t.dropped {
            continue;
        }
        let bytes = |n: usize| t.info.host_desc_without(n).map_or(0, |d| super::host_texture_bytes(&d));
        let saved = bytes(t.dropped).saturating_sub(bytes(need));
        over += 1;
        over_now += t.host_bytes;
        over_bytes += saved;
        let side = 1u32 << need;
        if t.info.width % side == 0 && t.info.height % side == 0 {
            over_pow2 += saved;
        }
        let b = (need - t.dropped).min(4) - 1;
        by_levels[b] += 1;
        by_levels_bytes[b] += saved;
    }
    format!(
        "textures shown by entries {} ({entries} entries, {clamped_textures} clamped finer than level 0); memory-only copies {memory_only} ({} MiB); holding levels no view samples {over} ({} MiB host, {} MiB in those levels, {} MiB of it with sides a multiple of 2^level); by levels over 1/2/3/4+: {}/{}/{}/{} ({}/{}/{}/{} MiB); shown by no entry {unshown} ({} MiB); samplers {samplers}, with a minimum LOD above 0 {min_above}, a maximum below 15 {max_below} (LOD limits: {sampler_lods})",
        finest.len(),
        mib(memory_bytes),
        mib(over_now),
        mib(over_bytes),
        mib(over_pow2),
        by_levels[0],
        by_levels[1],
        by_levels[2],
        by_levels[3],
        mib(by_levels_bytes[0]),
        mib(by_levels_bytes[1]),
        mib(by_levels_bytes[2]),
        mib(by_levels_bytes[3]),
        mib(unshown_bytes),
    )
}

/// Title textures made and released since the last line: (count, bytes) each.
static TEXTURES_MADE: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The title made (`made`) or released a texture of `bytes` (`BAREMETAL_TRACE_MEMORY` streaming line).
pub(crate) fn note_texture(made: bool, bytes: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let i = if made { 0 } else { 2 };
    TEXTURES_MADE[i].fetch_add(1, Relaxed);
    TEXTURES_MADE[i + 1].fetch_add(bytes as u64, Relaxed);
}

/// What the title streamed since the last line: textures made and released (count, MiB).
fn streaming() -> String {
    use std::sync::atomic::Ordering::Relaxed;
    let [made, made_bytes, gone, gone_bytes] = std::array::from_fn(|i| TEXTURES_MADE[i].swap(0, Relaxed));
    format!(
        "since the last line, textures made {made} ({} MiB of title memory), released {gone} ({} MiB)",
        mib(made_bytes),
        mib(gone_bytes)
    )
}

/// The title's pools by use, each 4 KiB page counted once by its highest user, from the highest:
/// texture levels views may sample; render-target, depth, unordered-access or GPU-written textures;
/// texture levels no view samples (streamed out, or a texture no entry shows or not yet made);
/// buffer views of heap entries and span buffers; mapped and named by none of those (the title's
/// CPU data, or GPU access by address alone: root views, vertex and index buffers, structures);
/// allocated and mapped nowhere. Then the pages mapped at more than one address.
fn title_memory_by_use<B: PresentBackend + DescriptorBackend>(title: &Title<B>) -> String {
    const PAGE: usize = 4096;
    const UNMAPPED: u8 = 0;
    const MAPPED: u8 = 1;
    const VIEWS: u8 = 2;
    const UNSAMPLED: u8 = 3;
    const WRITTEN: u8 = 4;
    const SAMPLED: u8 = 5;
    let table = title.host.memory();
    let (_, maps) = table.mappings();
    struct Pool {
        class: Vec<u8>,
        maps: Vec<u8>,
    }
    let mut pools: HashMap<usize, Pool> = HashMap::new();
    // (address, length, pool, offset), by address.
    let mut by_va: Vec<(usize, usize, usize, usize)> = Vec::with_capacity(maps.len());
    for (va, len, p, off) in &maps {
        let pool = pools.entry(p.id).or_insert_with(|| Pool { class: vec![UNMAPPED; p.len.div_ceil(PAGE)], maps: vec![0; p.len.div_ceil(PAGE)] });
        let end = (off + len).div_ceil(PAGE).min(pool.class.len());
        for page in off / PAGE..end {
            pool.maps[page] = pool.maps[page].saturating_add(1);
            pool.class[page] = pool.class[page].max(MAPPED);
        }
        by_va.push((*va, *len, p.id, *off));
    }
    by_va.sort_unstable();
    let mut mark = |va: u64, len: u64, class: u8| {
        let (va, end) = (va as usize, (va + len) as usize);
        // The first mapping that ends after `va`.
        let mut i = by_va.partition_point(|m| m.0 + m.1 <= va);
        while i < by_va.len() && by_va[i].0 < end {
            let (mva, mlen, id, off) = by_va[i];
            let (from, to) = (va.max(mva), end.min(mva + mlen));
            if let Some(pool) = pools.get_mut(&id) {
                let last = (off + to - mva).div_ceil(PAGE).min(pool.class.len());
                for page in (off + from - mva) / PAGE..last {
                    pool.class[page] = pool.class[page].max(class);
                }
            }
            i += 1;
        }
    };
    let finest = super::super::host::sampled_levels::finest_sampled(&title.host);
    let texture = |info: &TextureInfo, finest: Option<u32>, mark: &mut dyn FnMut(u64, u64, u8)| {
        let base = info.memory as u64;
        let layout = &info.layout;
        let levels = layout.mips.len();
        if info.dimension == Dimension::Tex3d || !layout.addressable() || levels < 2 || layout.slice_size == 0 {
            mark(base, info.size as u64, if finest.is_some() { SAMPLED } else { UNSAMPLED });
            return;
        }
        let finest = finest.map_or(levels, |f| f as usize);
        let limit = (layout.first_tail_mip as usize).min(levels - 1);
        let slice = layout.slice_size;
        for s in 0..u64::from(layout.slices.max(1)) {
            let at = base + s * slice;
            for mip in 0..limit {
                let start = layout.mips[mip].offset;
                let end = if mip > 0 { layout.mips[mip - 1].offset } else { slice };
                if end > start {
                    mark(at + start, end - start, if mip < finest { UNSAMPLED } else { SAMPLED });
                }
            }
            // The coarse levels and the tail lie below the last full level's offset.
            let tail_end = if limit > 0 { layout.mips[limit - 1].offset } else { slice };
            if tail_end > 0 {
                mark(at, tail_end, if limit < finest { UNSAMPLED } else { SAMPLED });
            }
        }
    };
    for (&key, t) in &title.textures {
        if !title.holds_only_memory(key, t) {
            mark(t.info.memory as u64, t.info.size as u64, WRITTEN);
        } else {
            texture(&t.info, finest.get(&key).map(|&(_, level)| level), &mut mark);
        }
    }
    for info in title.pending.values() {
        mark(info.memory as u64, info.size as u64, UNSAMPLED);
    }
    let (views, spans) = super::super::host::memory_map::gpu_buffer_ranges(&title.host);
    for &(va, len) in views.iter().chain(spans.iter()) {
        mark(va, len, VIEWS);
    }
    let mut bytes = [0u64; 6];
    let (mut aliased, mut extra) = (0u64, 0u64);
    for pool in pools.values() {
        for (&c, &m) in pool.class.iter().zip(&pool.maps) {
            bytes[c as usize] += PAGE as u64;
            if m > 1 {
                aliased += PAGE as u64;
                extra += u64::from(m - 1) * PAGE as u64;
            }
        }
    }
    format!(
        "{} pools ({} MiB) in 4 KiB pages by their highest user: texture levels views may sample {} MiB; render-target/depth/UAV/GPU-written textures {} MiB; texture levels no view samples (streamed out, unshown or not made yet) {} MiB; buffer views and spans {} MiB; mapped, named by none of these (CPU data or GPU access by address alone) {} MiB; allocated, mapped nowhere {} MiB; pages mapped at 2+ addresses {} MiB ({} MiB more mappings); buffer views {} ({} MiB, overlaps counted), spans {}",
        pools.len(),
        mib(bytes.iter().sum()),
        mib(bytes[SAMPLED as usize]),
        mib(bytes[WRITTEN as usize]),
        mib(bytes[UNSAMPLED as usize]),
        mib(bytes[VIEWS as usize]),
        mib(bytes[MAPPED as usize]),
        mib(bytes[UNMAPPED as usize]),
        mib(aliased),
        mib(extra),
        views.len(),
        mib(views.iter().map(|&(_, l)| l).sum()),
        spans.len(),
    )
}

/// The view table's entries by kind, the free ones, and of the views of memory (`Placed`, kept
/// for the run) how many distinct addresses and descriptions without the address they hold, and
/// per word of the resource and view descriptions how many distinct values (what makes them
/// distinct).
fn census(list: &[(View, u32)], free: usize) -> String {
    let mut kinds = [0usize; 6];
    let (mut addresses, mut shapes) = (HashSet::new(), HashSet::new());
    let mut words: Vec<HashSet<u32>> = vec![HashSet::new(); 30];
    for (view, _) in list {
        let k = match view {
            View::Constant(..) => 0,
            View::Shader(..) => 1,
            View::Unordered(..) => 2,
            View::Sampler(_) => 3,
            View::ConsoleSampler(_) => 4,
            View::Placed(uav, res, d) => {
                addresses.insert((d[10], d[11]));
                let mut shape = *d;
                (shape[10], shape[11]) = (0, 0);
                shapes.insert((*uav, *res, shape));
                for (n, w) in res.iter().chain(d.iter()).enumerate() {
                    words[n].insert(*w);
                }
                5
            }
        };
        kinds[k] += 1;
    }
    let spread: Vec<String> = words
        .iter()
        .enumerate()
        .filter(|(_, w)| w.len() > 1)
        .map(|(n, w)| {
            format!(
                "{}{}={}",
                if n < 14 { "r" } else { "v" },
                if n < 14 { n } else { n - 14 },
                w.len()
            )
        })
        .collect();
    format!(
        "entries {} (constant {}, shader {}, unordered {}, sampler {}, console sampler {}, placed {}), free {free}; placed: {} addresses, {} without the address; distinct values per word: {}",
        list.len(),
        kinds[0],
        kinds[1],
        kinds[2],
        kinds[3],
        kinds[4],
        kinds[5],
        addresses.len(),
        shapes.len(),
        spread.join(" "),
    )
}

/// Bytes covered by ranges `[start, end)`, each byte once.
fn union_bytes(mut ranges: Vec<(usize, usize)>) -> usize {
    ranges.sort_unstable();
    let (mut total, mut reached) = (0, 0);
    for (start, end) in ranges {
        let start = start.max(reached);
        if end > start {
            total += end - start;
            reached = end;
        }
    }
    total
}

/// Bytes of `[base, base + len)` in memory now (`mincore`, one byte per page of the process's own
/// size: 4 KiB under Rosetta, 16 KiB native on arm64); 0 where it cannot tell.
fn resident_bytes(base: usize, len: usize) -> u64 {
    unsafe extern "C" {
        // The signature `windows.rs` declares it with (one declaration per symbol in a crate).
        fn mincore(addr: *mut u8, len: usize, vec: *mut i8) -> i32;
        fn getpagesize() -> i32;
    }
    // SAFETY: no arguments, no state.
    let page = usize::try_from(unsafe { getpagesize() }).unwrap_or(4096).max(4096);
    if base == 0 || len == 0 {
        return 0;
    }
    let mut vec = vec![0i8; len.div_ceil(page)];
    // SAFETY: the pool's own mapping, which stays while the host holds the pool (mincore only
    // reads its residency); vec has one byte per page.
    if unsafe { mincore(base as *mut u8, len, vec.as_mut_ptr()) } != 0 {
        return 0;
    }
    vec.iter().filter(|&&v| v & 1 != 0).count() as u64 * page as u64
}

#[cfg(test)]
#[test]
fn union_bytes_counts_overlapping_and_repeated_ranges_once() {
    assert_eq!(
        union_bytes(vec![(0, 10), (5, 15), (20, 30), (20, 30), (22, 25)]),
        25
    );
    assert_eq!(union_bytes(Vec::new()), 0);
}
