//! Frozen root → target chain computed once per dispatch.
//!
//! `EventPath` is the Chromium-style precomputation primitive that all
//! three phases (capture, target, bubble) walk. By snapshotting the
//! tree shape and absolute bounds for each ancestor up front, the
//! dispatcher guarantees that every phase sees the same geometry — no
//! mid-dispatch tree mutation can shift the path under a phase walk.
//!
//! The path is built once at the entry to `route_three_phase` and
//! consumed by capture (root → target-1), target (target), and
//! bubble (target-1 → root) walks. Element pointers are not
//! frozen — each phase still resolves the live mutable element by
//! index path, so handler invocation remains correct even if a prior
//! phase mutated subtree state.

use smallvec::SmallVec;

use crate::component::AnyElement;
use crate::interaction::ElementId;
use crate::layout::{Point, Rect};

use super::ViewContainer;

/// Inline capacity for the frozen path's `indices`/`nodes`. A path deeper than
/// this spills to the heap; 16 covers the overwhelming majority of dispatch
/// targets, so the steady-state pointer/keyboard hot path stays alloc-free.
const PATH_INLINE: usize = 16;

/// Frozen ancestor chain from root to target.
///
/// Indices give the canonical traversal path (`root.children[i0].children[i1]…`).
/// The `nodes` parallel slice has `indices.len() + 1` entries: one for
/// the root, one for each step. `nodes.last()` is the target.
#[derive(Debug, Clone)]
pub(super) struct EventPath {
    indices: SmallVec<[usize; PATH_INLINE]>,
    nodes: SmallVec<[PathNode; PATH_INLINE]>,
}

/// Frozen identity + absolute bounds for a single ancestor node.
#[derive(Debug, Clone, Copy)]
pub(super) struct PathNode {
    pub(super) id: Option<ElementId>,
    pub(super) bounds: Rect,
}

impl EventPath {
    pub(super) fn target_id(&self) -> Option<ElementId> {
        self.nodes.last().and_then(|n| n.id)
    }

    /// Index path from root to target (excludes the root itself).
    pub(super) fn target_indices(&self) -> &[usize] {
        &self.indices
    }

    /// Number of ancestor nodes between root and target inclusive.
    pub(super) fn depth(&self) -> usize {
        self.indices.len()
    }

    /// Frozen ancestor at `depth`. `depth = 0` is the root, `depth = depth()`
    /// is the target. Panics if `depth` exceeds `self.depth()`.
    pub(super) fn node_at(&self, depth: usize) -> PathNode {
        self.nodes[depth]
    }

    /// Index path prefix that resolves to the ancestor at `depth`.
    /// `depth = 0` returns an empty slice (root).
    pub(super) fn prefix(&self, depth: usize) -> &[usize] {
        &self.indices[..depth]
    }
}

impl ViewContainer {
    /// Build a frozen `EventPath` for the given target index path,
    /// verifying the resolved leaf's identity (audit G1 step 1).
    ///
    /// `expected_target` is the element id the caller's hit-test entry or
    /// path cache claims lives at `path`. Index paths are positional: a
    /// deep child-list change whose `StructureChanged` outcome was
    /// flattened to a bool through `reconcile_any` leaves
    /// `structural_version` pinned and every cached path pointing at
    /// whichever sibling NOW occupies those indices. Delivering there
    /// would hand the event to an element the user never interacted
    /// with. When the resolved leaf's id differs from the expected id —
    /// or the stale path no longer resolves at all — re-resolve the id
    /// against the live tree with a fresh walk (the same permissive
    /// `path_for_id` → tree-walk convention focus routing uses) and
    /// freeze the path from the element's true location. If the element
    /// is gone, return `None`: a miss is acceptable, a wrong-target
    /// delivery is not.
    ///
    /// Callers with no identity to verify (`None`) get the unverified
    /// positional resolution, matching the previous behavior.
    pub(super) fn build_event_path(
        &mut self,
        path: &[usize],
        expected_target: Option<ElementId>,
    ) -> Option<EventPath> {
        let resolved = self.build_event_path_at_indices(path);
        let Some(expected) = expected_target else {
            return resolved;
        };
        if let Some(event_path) = resolved
            && event_path.target_id() == Some(expected)
        {
            return Some(event_path);
        }
        // Stale cached path: mismatched leaf or no longer resolvable.
        // Re-resolve the expected element's current location.
        let fresh = self.walk_tree_for_element_id(expected)?;
        let event_path = self.build_event_path_at_indices(&fresh)?;
        (event_path.target_id() == Some(expected)).then_some(event_path)
    }

    /// Positional resolution of a frozen `EventPath` for the given index
    /// path, with no identity verification.
    ///
    /// Returns `None` if the path does not resolve to a live element. The
    /// walk reads `cached_child_bounds()` for each step and accumulates
    /// absolute origins identically to `element_at_path_mut_from_root`,
    /// so the bounds returned here equal what each phase would see if it
    /// re-resolved.
    fn build_event_path_at_indices(&mut self, path: &[usize]) -> Option<EventPath> {
        let root_bounds = self.root_bounds;
        let root = self.reconciler.root_mut()?;
        let mut nodes: SmallVec<[PathNode; PATH_INLINE]> = SmallVec::with_capacity(path.len() + 1);
        nodes.push(PathNode {
            id: Some(root.element_id()),
            bounds: root_bounds,
        });

        let mut current: &mut dyn AnyElement = root;
        let mut absolute_origin = root_bounds.origin;

        for &idx in path {
            let local_bounds = current.cached_child_bounds().get(idx).copied()?;
            absolute_origin = Point::new(
                absolute_origin.x + local_bounds.origin.x,
                absolute_origin.y + local_bounds.origin.y,
            );

            let children = current.children_mut();
            if idx >= children.len() {
                return None;
            }
            current = children[idx].as_mut();

            nodes.push(PathNode {
                id: Some(current.element_id()),
                bounds: Rect::new(absolute_origin, local_bounds.size),
            });
        }

        Some(EventPath {
            indices: SmallVec::from_slice(path),
            nodes,
        })
    }
}
