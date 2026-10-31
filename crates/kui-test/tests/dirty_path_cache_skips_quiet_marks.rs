//! Regression: when a frame neither rebuilds the tree nor remounts an
//! element, `DirtyPathIndex::rebuild` must NOT re-collect entries —
//! the cached map is reused. Saves ~313 allocs/frame on the
//! chart_replay_spy_baseline scene per dhat profiling.
//!
//! Phase 1.3 of the allocation-reduction plan adds the cache; this
//! test pins the contract that quiet frames leave the rebuild counter
//! flat. Mirror of `spatial_index_cache_skips_quiet_layouts.rs`.

use kui::component::{AnyView, BuildContext, DirtyFlags, Element, LayoutCtx, View};
use kui::frame::Lane;
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Size};
use kui::render::RenderContext;
use kui_test::Harness;

/// Trivial leaf view with a stable element id. The reconciler's
/// "subtree changed" signal stays false on every steady-state
/// rebuild attempt, so `tree_version` does not advance, so the
/// dirty-path cache hits.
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
}

// layout-engine-v2 Phase 6 (the incremental dirty-list driver) has landed:
// clean rebuilds no longer bump `tree_version`, so `DirtyPathIndex::rebuild`
// short-circuits at its cache check on quiet frames. This pins `delta == 0`
// across 5 quiet frames.
#[test]
fn dirty_path_cache_skips_quiet_marks() {
    let view = StableTreeView {
        id: ElementId::new(),
    };
    let mut h = Harness::new(move || -> Box<dyn AnyView> { Box::new(view.clone()) });
    h.pump_until_idle();

    let after_mount = h.dirty_path_rebuild_invocations();
    assert!(
        after_mount > 0,
        "initial mount should rebuild the dirty-path index (got {after_mount} rebuilds)"
    );

    // Five quiet frames — no view changes, no dirty marks dispatched.
    // Each is a paint frame something outside the tree asked for, so it
    // runs the rebuild that consults the cache. The reconciler should not
    // detect any subtree change, so `tree_version` stays put, so
    // `DirtyPathIndex::rebuild` short-circuits at its cache check.
    let published = h.frames_rendered();
    for _ in 0..5 {
        h.request_frame(Lane::Paint);
        h.pump();
    }
    assert_eq!(h.frames_rendered(), published + 5, "five quiet frames ran");

    let after_quiet = h.dirty_path_rebuild_invocations();
    let delta = after_quiet - after_mount;
    assert_eq!(
        delta, 0,
        "5 quiet frames yielded {delta} dirty-path rebuilds; expected 0. \
         after_mount = {after_mount}, after_quiet = {after_quiet}. \
         A non-zero delta means the tree_version cache check is not \
         firing — likely either (a) `tree_version` is being bumped on \
         clean rebuilds, or (b) `DirtyPathIndex::invalidate()` is \
         being called from a quiet-frame code path."
    );
}
