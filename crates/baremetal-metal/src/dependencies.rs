//! Same-queue conflicts for work whose indirect accesses Metal cannot track on its own
//! (`BAREMETAL_NATIVE_DEPENDENCY_SYNC`): with residency sets, encoders do not name what they reach
//! through a heap or by address, so the host orders a pass only after the earlier passes whose
//! resources it may conflict with, instead of after every earlier pass.

use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) enum Resource {
    Buffer(usize),
    Texture(usize),
    /// Separate no-copy wrappers can name aliases of the same title-owned pages.
    TitleMemory,
    /// A block of memory several textures share ([`baremetal_backend::resources::ResourceBackend::create_texture_group`]):
    /// work on any of them is ordered as on one resource.
    Heap(usize),
}

#[derive(Default)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct Accesses {
    pub(crate) opaque: bool,
    reads: HashSet<Resource>,
    writes: HashSet<Resource>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Accesses {
    pub(crate) fn read(&mut self, resource: Resource) {
        self.reads.insert(resource);
    }

    pub(crate) fn write(&mut self, resource: Resource) {
        self.writes.insert(resource);
    }

    pub(crate) fn extend(&mut self, other: &Self) {
        self.opaque |= other.opaque;
        self.reads.extend(other.reads.iter().copied());
        self.writes.extend(other.writes.iter().copied());
    }

    pub(crate) fn conflicts(&self, earlier: &Self) -> bool {
        self.opaque
            || earlier.opaque
            || !self.reads.is_disjoint(&earlier.writes)
            || !self.writes.is_disjoint(&earlier.writes)
            || !self.writes.is_disjoint(&earlier.reads)
    }
}

/// Keep direct dependencies even through intervening writers. An encoder can fail or encode
/// nothing, in which case it cannot provide the fence its consumers had expected.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn predecessors(passes: &[Accesses]) -> Vec<Vec<usize>> {
    passes
        .iter()
        .enumerate()
        .map(|(i, pass)| {
            passes[..i]
                .iter()
                .enumerate()
                .filter_map(|(j, earlier)| pass.conflicts(earlier).then_some(j))
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accesses(read: &[Resource], write: &[Resource]) -> Accesses {
        let mut result = Accesses::default();
        for &resource in read {
            result.read(resource);
        }
        for &resource in write {
            result.write(resource);
        }
        result
    }

    #[test]
    fn orders_raw_war_and_waw_but_leaves_independent_reads_and_writes_free() {
        let a = Resource::Texture(1);
        let b = Resource::Texture(2);
        let passes = [
            accesses(&[], &[a]),
            accesses(&[], &[b]),
            accesses(&[a], &[]),
            accesses(&[a], &[]),
            accesses(&[], &[a]),
        ];
        assert_eq!(
            predecessors(&passes),
            [vec![], vec![], vec![0], vec![0], vec![0, 2, 3]]
        );
    }

    #[test]
    fn keeps_all_possible_aliases_and_opaque_work_ordered() {
        let a = Resource::TitleMemory;
        let t = Resource::Texture(1);
        let passes = [
            accesses(&[], &[a]),
            accesses(&[a], &[]),
            Accesses {
                opaque: true,
                ..Accesses::default()
            },
            accesses(&[], &[t]),
        ];
        assert_eq!(
            predecessors(&passes),
            [vec![], vec![0], vec![0, 1], vec![2]]
        );
    }

    #[test]
    fn a_submission_carries_its_passes_dependencies() {
        let a = Resource::Buffer(1);
        let b = Resource::Texture(1);
        let mut submission = accesses(&[a], &[]);
        submission.extend(&accesses(&[], &[b]));
        assert!(submission.conflicts(&accesses(&[], &[a])));
        assert!(submission.conflicts(&accesses(&[b], &[])));
        assert!(!submission.conflicts(&accesses(&[a], &[])));
    }
}
