//! `HEAP_LIVE_RANGE`: byte ranges of a copy that are the copied buffer's own pages, shared in whole
//! pages (the copies of descriptor heaps and their side tables: see `baremetal_metal::live_pages`).

/// The kernel's page size on Apple silicon: pages are shared whole.
pub const PAGE: usize = 1 << 14;

/// `ranges` (byte ranges, any order) cut to `len` and rounded inward to whole pages: sorted, with
/// overlapping or adjacent ones merged and empty ones dropped.
pub fn whole_pages(ranges: &[(usize, usize)], len: usize) -> Vec<(usize, usize)> {
    let mut pages: Vec<(usize, usize)> = ranges
        .iter()
        .map(|&(lo, hi)| (lo.next_multiple_of(PAGE), hi.min(len) / PAGE * PAGE))
        .filter(|(lo, hi)| hi > lo)
        .collect();
    pages.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(pages.len());
    for (lo, hi) in pages {
        match merged.last_mut() {
            Some((_, end)) if lo <= *end => *end = (*end).max(hi),
            _ => merged.push((lo, hi)),
        }
    }
    merged
}

/// `runs` (offset, length) without the bytes in `shared` (sorted, disjoint: [`whole_pages`]), and how
/// many bytes were left out. A copy brought up to date takes only what it does not share.
pub fn clip_runs(runs: Vec<(usize, usize)>, shared: &[(usize, usize)]) -> (Vec<(usize, usize)>, usize) {
    if shared.is_empty() {
        return (runs, 0);
    }
    let mut out = Vec::with_capacity(runs.len());
    let mut left_out = 0;
    for (off, len) in runs {
        let end = off + len;
        let mut at = off;
        for &(lo, hi) in shared {
            if hi <= at {
                continue;
            }
            if lo >= end {
                break;
            }
            if lo > at {
                out.push((at, lo - at));
            }
            let stop = hi.min(end);
            left_out += stop - lo.max(at);
            at = stop;
            if at >= end {
                break;
            }
        }
        if at < end {
            out.push((at, end - at));
        }
    }
    (out, left_out)
}
