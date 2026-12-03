//! Coherent memory for the ray-tracing structure builder
//! ([`Options::builder_coherent`](crate::emit::Options); ported from
//! bulbulogludemir's VIctory-Metal fork, with his permission). The host sets
//! it for the builder's own compute programs only.
//!
//! The builder's top-level pass builds its tree from the leaves up: a group
//! spins on words another group stores and reads what a sibling's group wrote
//! before their shared atomic, with coherent (`glc`, `dlc`) loads that bypass
//! the console's per-core caches. A host GPU caches device reads per core, so
//! through a plain view the build reads stale bounds and links. Here every
//! title-memory access of such a program goes through the globally coherent
//! UAV of its view pair, each buffer or global atomic stands between two
//! global memory fences, and each coherent load follows one (which also keeps
//! a poll's load inside its loop).

use super::*;

/// Whether `p` has what the coherent memory is for: a buffer or global atomic, or a coherent
/// (`glc`, `dlc`) buffer or global load. A builder program with none of them does not read what
/// another group of its own dispatch wrote, so it keeps plain (cached) views: the coherent view
/// bypasses the GPU's caches on every access, and the builder runs whenever a level streams in
/// (3 Dec: its dispatches took the intro's loading bursts from ~78 to ~143 ms of GPU time a frame).
/// `BAREMETAL_BUILDER_COHERENT_ALL=1` makes every builder program coherent, as before.
pub(crate) fn needs_coherence(p: &Program) -> bool {
    if coherent_all() {
        return true;
    }
    p.blocks.iter().flat_map(|b| &b.insts).any(|inst| {
        let name = inst.name();
        name.starts_with("buffer_atomic")
            || name.starts_with("global_atomic")
            || match &inst.fields {
                Fields::Buffer { cache, .. } => name.starts_with("buffer_load") && (cache.glc || cache.dlc),
                Fields::Flat { cache, .. } => name.starts_with("global_load") && (cache.glc || cache.dlc),
                _ => false,
            }
    })
}

/// `BAREMETAL_BUILDER_COHERENT_ALL=1` (a translation switch): every builder program coherent.
fn coherent_all() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("BAREMETAL_BUILDER_COHERENT_ALL").as_deref() == Ok("1"))
}

impl Lower<'_> {
    /// Whether instruction `name` is an atomic fenced on both sides.
    pub(super) fn builder_fenced(&self, name: &str) -> bool {
        self.x.builder_coherent && (name.starts_with("buffer_atomic") || name.starts_with("global_atomic"))
    }

    /// Whether `inst` is a coherent buffer or global load (`glc` or `dlc`), fenced before.
    pub(super) fn builder_coherent_load(&self, inst: &Inst) -> bool {
        if !self.x.builder_coherent {
            return false;
        }
        let name = inst.name();
        match &inst.fields {
            Fields::Buffer { cache, .. } => name.starts_with("buffer_load") && (cache.glc || cache.dlc),
            Fields::Flat { cache, .. } => name.starts_with("global_load") && (cache.glc || cache.dlc),
            _ => false,
        }
    }

    /// A global memory fence (DXIL barrier mode 2, with the group's fence where the stage has
    /// groups).
    pub(super) fn builder_fence(&mut self) {
        let mode = if matches!(self.x.native.stage, HwStage::Cs | HwStage::Ms) { 2 | 8 } else { 2 };
        let (mode, void) = (self.s.m.i32(mode), self.s.t.void);
        self.s.op(self.cur, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
    }
}
