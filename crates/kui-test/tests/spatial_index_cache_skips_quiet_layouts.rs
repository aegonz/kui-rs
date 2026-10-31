//! Regression: when a frame neither rebuilds the tree nor relayouts,
//! `rebuild_spatial_index` must NOT re-collect entries — cached
//! indices are reused. Allocates ~720 fewer entries per frame on
//! the chart_replay_spy_baseline scene per dhat profiling.
//!
//! Phase 1.2 of the allocation-reduction plan adds the cache; this
//! test pins the contract that the cache fires on quiet frames.

use kui::component::{AnyView, BuildContext, DirtyFlags, Element, LayoutCtx, View};
use kui::frame::Lane;
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Size};
use kui::render::RenderContext;
use kui_test::Harness;

/// A trivial leaf view that:
/// - has a stable element id (so `tree_version` does not advance
///   between rebuilds for the same view);
/// - reports `participates_in_hit_testing() == true` (so the spatial
///   index has at least one entry to collect);
/// - never mutates from one rebuild to the next (so the reconciler's
///   "subtree changed" signal stays false on every steady-state
///   rebuild attempt).
#[derive(Clone)]
struct StableTreeView {
    id: ElementId,
}

impl View for StableTreeView {
    type Element = StableTreeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        StableTreeElement {
            id: self.id,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        // Clear the rebuild flag; signal "nothing changed" so the
        // reconciler does NOT bump `tree_version`.
        element.dirty.clear_all();
        false
    }
}

struct StableTreeElement {
    id: ElementId,
    dirty: DirtyFlags,
}

impl Element for StableTreeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let size = Size::new(
            if constraints.has_bounded_width() {
                constraints.max.width
            } else {
                100.0
            },
            if constraints.has_bounded_height() {
                constraints.max.height
            } else {
                100.0
            },
        );
        constraints.constrain(size)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }
}

// layout-engine-v2 Phase 6 (the incremental dirty-list driver) has landed:
// quiet frames short-circuit at `ViewContainer::layout`'s `!needs_layout`
// guard, so the post-layout `rebuild_spatial_index` is never reached and the
// cached indices survive untouched. This pins `delta == 0` across 5 quiet frames.
#[test]
fn spatial_index_cache_skips_quiet_frames() {
    let view = StableTreeView {
        id: ElementId::new(),
    };
    let mut h = Harness::new(move || -> Box<dyn AnyView> { Box::new(view.clone()) });
    h.pump_until_idle();

    let after_mount = h.spatial_index_rebuild_invocations();
    assert!(
        after_mount > 0,
        "initial mount should rebuild the spatial index (got {after_mount} rebuilds)"
    );

    // Five quiet frames — no view changes, no input dispatched. Each is a
    // paint frame something outside the tree asked for, so it runs the
    // rebuild and layout passes. The reconciler should NOT detect any
    // subtree change, so `tree_version` stays put. `ViewContainer::layout`
    // should short-circuit at its `!needs_layout` guard before reaching
    // `rebuild_spatial_index`. Even if some path inside the frame does call
    // `rebuild_spatial_index`, the cache should hit on matching
    // `tree_version` and `layout_changed_since_last_index_rebuild == false`.
    //
    // If the cache wiring is broken, every frame that does reach
    // `rebuild_spatial_index` will execute the rebuild body and bump
    // the counter. Catch that.
    let published = h.frames_rendered();
    for _ in 0..5 {
        h.request_frame(Lane::Paint);
        h.pump();
    }
    assert_eq!(h.frames_rendered(), published + 5, "five quiet frames ran");

    let after_quiet = h.spatial_index_rebuild_invocations();
    let delta = after_quiet - after_mount;
    // Strict expectation: quiet frames must not trigger any rebuild.
    // `ViewContainer::layout` short-circuits at its `!needs_layout`
    // guard on quiet frames, so `rebuild_spatial_index` is never
    // entered. Even if some future change makes the harness invoke
    // `rebuild_spatial_index` defensively, the cache check on
    // `tree_version` + `layout_changed_since_last_index_rebuild`
    // should turn each call into a no-op.
    assert_eq!(
        delta, 0,
        "5 quiet frames yielded {delta} spatial-index rebuilds; expected \
         0. after_mount = {after_mount}, after_quiet = {after_quiet}. \
         A non-zero delta means either: (a) the layout short-circuit \
         is not engaging and the post-layout `rebuild_spatial_index` \
         is reached but the tree_version cache check is failing, or \
         (b) some other code path is calling `rebuild_spatial_index` \
         without honoring the cache."
    );
}
