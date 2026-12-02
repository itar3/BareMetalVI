//! `BAREMETAL_RAY_SKIP`: ray passes left out while nothing builds the ray-tracing structures.
//!
//! With the structure builder off (`BAREMETAL_BVH_BUILDER` unset, the default) the title's ray
//! queries walk structures that were never built, and the host's empty-scene fallback has every
//! ray miss. Two kinds of pass then do harm the picture cannot keep:
//!
//! - the local lights' shadow rays (`CS_RaytraceShadows_Mixed`, `CS_TraceShadowRays_*`): the lamps'
//!   shadows are the shadow maps' unless a ray finds the light blocked, and a ray that hits nothing
//!   marks every texel lit, so no lamp casts a shadow (the prison cell: no shadow under the bunks,
//!   the table or the people, while the lamps' shadow maps hold their casters' depth);
//! - the screen probes' ray activation (`CS_ScreenProbes_ActivateRays`): it chooses the rays the
//!   probes trace from what the structures hold.
//!
//! Left out, those dispatches are not recorded at all (not bound, not run), and the passes after
//! them keep what the shadow maps and the probes' earlier state give. The reflection resolves
//! (`CS_RaytracingResolve_*`) can be named too. In a run where the builder runs nothing is left
//! out. The idea and the program names are VIctory's (`VICTORY_RAY_SKIP`, from cool_fox's
//! `left_out`; ApplePickerVI's launcher default `activate,shadow`); the code is this host's.
//!
//! Values: unset, empty, `0` or `off`: nothing is left out. `1` or `on`: the activation and the
//! shadow rays. Otherwise a comma list of `activate`, `shadow` and `resolve`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// The reflection resolves, one program per material.
pub(crate) const RESOLVE: u8 = 1;
/// The screen probes' ray activation.
pub(crate) const ACTIVATE: u8 = 2;
/// The local lights' shadow rays.
pub(crate) const SHADOW: u8 = 4;

/// The programs' names as their shader containers hold them, with the part each is.
pub(crate) const NAMES: [(u8, &[u8]); 4] = [
    (RESOLVE, b"CS_RaytracingResolve"),
    (ACTIVATE, b"CS_ScreenProbes_ActivateRays"),
    (SHADOW, b"CS_RaytraceShadows_Mixed"),
    (SHADOW, b"CS_TraceShadowRays"),
];

/// The parts `value` turns on.
pub(crate) fn parts_of(value: Option<&str>) -> u8 {
    let value = value.map(str::trim).unwrap_or_default();
    if value.is_empty() || value == "0" || value.eq_ignore_ascii_case("off") {
        return 0;
    }
    let mut parts = 0;
    for part in value.split(',').map(str::trim) {
        parts |= match part.to_ascii_lowercase().as_str() {
            "1" | "on" => ACTIVATE | SHADOW,
            "activate" => ACTIVATE,
            "shadow" => SHADOW,
            "resolve" => RESOLVE,
            _ => {
                tracing::warn!(part, "BAREMETAL_RAY_SKIP: not a part (activate, shadow, resolve)");
                0
            }
        };
    }
    parts
}

/// The parts left out in this run: none while the builder runs.
fn parts() -> u8 {
    static PARTS: OnceLock<u8> = OnceLock::new();
    *PARTS.get_or_init(|| {
        let parts = parts_of(std::env::var("BAREMETAL_RAY_SKIP").ok().as_deref());
        if parts == 0 {
            return 0;
        }
        if super::shaders::builder_runs() {
            tracing::info!("BAREMETAL_RAY_SKIP: the structure builder runs, so no ray pass is left out");
            return 0;
        }
        tracing::info!(activate = parts & ACTIVATE != 0, shadow = parts & SHADOW != 0, resolve = parts & RESOLVE != 0, "BAREMETAL_RAY_SKIP: ray passes left out");
        parts
    })
}

static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// Whether the dispatches of compute pipeline `ray_part` (`crate::pipeline::ray_part`) are left
/// out; counts them (`count` groups or records).
pub(crate) fn left_out(ray_part: u8, count: u32) -> bool {
    let out = ray_part & parts() != 0;
    if out {
        LEFT_OUT.fetch_add(u64::from(count.max(1)), Ordering::Relaxed);
    }
    out
}

/// Dispatches left out so far.
pub(crate) fn left_out_count() -> u64 {
    LEFT_OUT.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_read_as_victory_names_them() {
        assert_eq!(parts_of(None), 0);
        assert_eq!(parts_of(Some("")), 0);
        assert_eq!(parts_of(Some("0")), 0);
        assert_eq!(parts_of(Some("off")), 0);
        assert_eq!(parts_of(Some("1")), ACTIVATE | SHADOW);
        assert_eq!(parts_of(Some("on")), ACTIVATE | SHADOW);
        assert_eq!(parts_of(Some("shadow")), SHADOW);
        assert_eq!(parts_of(Some("activate, shadow")), ACTIVATE | SHADOW);
        assert_eq!(parts_of(Some("resolve,activate,shadow")), RESOLVE | ACTIVATE | SHADOW);
        assert_eq!(parts_of(Some("bogus")), 0);
    }
}
