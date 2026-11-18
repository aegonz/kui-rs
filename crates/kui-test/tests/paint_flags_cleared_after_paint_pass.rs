//! Regression for bug #2 (the `needs_paint` twin of the `needs_layout`
//! never-cleared bug): the framework's paint pass must clear
//! `DirtyFlags::needs_paint` after rendering an element, so a subsequent
//! quiet frame observes the element paint-clean.
//!
//! Before the fix, `needs_paint` was cleared in exactly one place
//! (`RepaintBoundary::rebuild`, the boundary's own flag). Every other
//! element built via `DirtyFlags::needs_rebuild()` (which sets
//! `needs_paint = true`) had nothing clear it — so once paint-dirty it
//! stayed paint-dirty forever. That permanently invalidated every
//! `RepaintBoundary` upstream (`cache_is_valid` reads `any_paint_dirty()`),
//! making the retained primitive cache a guaranteed miss + record + replay
//! every frame (measured 3x worse on `workspace_multipanel`).
//!
//! The probe element below deliberately does NOT clear its own flags in
//! `rebuild` (unlike the `RawFieldView` in `event_outcome_auto_paint.rs`,
//! which works around the missing clear by hand). It records
//! `self.dirty.needs_paint` at the start of every `render()`; the test
//! asserts the framework drives it clean.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kui::component::{AnyView, BuildContext, DirtyFlags, Element, LayoutCtx, View};
use kui::frame::Lane;
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Size};
use kui::render::RenderContext;
use kui_test::Harness;

struct PaintProbeElement {
    id: ElementId,
    /// `self.dirty.needs_paint`, snapshotted at the START of each render.
    observed_needs_paint: Arc<AtomicBool>,
    render_count: Arc<AtomicUsize>,
    dirty: DirtyFlags,
}

#[derive(Clone)]
struct PaintProbeView {
    id: ElementId,
    observed_needs_paint: Arc<AtomicBool>,
    render_count: Arc<AtomicUsize>,
}

impl View for PaintProbeView {
    type Element = PaintProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        PaintProbeElement {
            id: self.id,
            observed_needs_paint: self.observed_needs_paint.clone(),
            render_count: self.render_count.clone(),
            // Built dirty: `needs_rebuild()` implies `needs_layout` and
            // `needs_paint`. Nothing in THIS element ever clears them —
            // the framework's passes must (rebuild clears rebuild, layout
            // clears layout, and — the bug under test — paint must clear
            // paint).
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.observed_needs_paint = self.observed_needs_paint.clone();
        element.render_count = self.render_count.clone();
        // Intentionally NO `element.dirty.clear_*()` here. The whole point
        // is to observe the framework clearing `needs_paint`.
        false
    }
}

impl Element for PaintProbeElement {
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

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {
        self.observed_needs_paint
            .store(self.dirty.needs_paint(), Ordering::Relaxed);
        self.render_count.fetch_add(1, Ordering::Relaxed);
    }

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

/// Minimal flagged leaf for the I2 tree-shape tests below: stable id,
/// dirty tracking, self-cleaning rebuild (so warmup leaves it clean).
#[derive(Clone)]
struct FlagLeafView {
    id: ElementId,
}

struct FlagLeafElement {
    id: ElementId,
    dirty: DirtyFlags,
}

impl View for FlagLeafView {
    type Element = FlagLeafElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        FlagLeafElement {
            id: self.id,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for FlagLeafElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(10.0, 10.0))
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

/// Audit I2, end to end at the container seam: a pure paint tick — a
/// `DirtyKind::Paint` registry mark with no recompose, no input, no
/// layout work; the idle-dashboard hot path — must mark via the
/// dirty-path index (O(depth) visits) and clear via the scoped walk
/// (visits bounded by the marked path's fanout), as must the frame after an
/// input that set no paint flag, while a frame that ran layout still pays
/// (and needs) the full-tree clear. The relational assertion (scoped ≪
/// full) keeps the pin robust to tree-shape drift in the harness wrappers.
#[test]
fn pure_paint_tick_marks_and_clears_in_o_changed_visits() {
    use kui::component::{DirtyKind, VStack};

    const FAN: usize = 8;
    let leaf_ids: Vec<Vec<ElementId>> = (0..FAN)
        .map(|_| (0..FAN).map(|_| ElementId::new()).collect())
        .collect();
    let total_leaves = (FAN * FAN) as u64;

    let ids_f = leaf_ids.clone();
    let mut h = Harness::new(move || -> Box<dyn AnyView> {
        let mids: Vec<Box<dyn AnyView>> = ids_f
            .iter()
            .map(|ids| {
                let leaves: Vec<Box<dyn AnyView>> = ids
                    .iter()
                    .map(|id| Box::new(FlagLeafView { id: *id }) as Box<dyn AnyView>)
                    .collect();
                Box::new(VStack::new(leaves)) as Box<dyn AnyView>
            })
            .collect();
        Box::new(VStack::new(mids))
    });
    h.pump_until_idle();
    // Settle: the warmup frames recomposed (full clears); one quiet
    // frame establishes the clean baseline.
    h.request_frame(Lane::Paint);
    h.pump();

    // ── Pure paint tick ──
    // The mark wakes the loop, so `pump()` runs the production frame that
    // routes it: both the index-routed mark and the scoped clear land
    // inside it.
    let target = leaf_ids[FAN / 2][FAN / 2];
    h.dirty_registry()
        .mark_dirty_with_kind(target, DirtyKind::Paint);
    let mark_before = h.paint_mark_visits();
    let scoped_before = h.paint_clear_visits();
    h.pump();
    let mark_visits = h.paint_mark_visits() - mark_before;
    let scoped_visits = h.paint_clear_visits() - scoped_before;
    assert!(
        mark_visits > 0,
        "the paint tick must have routed through paint marking"
    );
    assert!(
        mark_visits < total_leaves / 2,
        "a single paint mark must navigate the cached path, not walk \
         the tree: {mark_visits} visits for a {total_leaves}-leaf tree"
    );

    // ── Input frame: a dispatch that marks nothing keeps the scoped walk ──
    // The move is ignored by every leaf, so no handler set a paint flag and
    // the frame after it clears as cheaply as the paint tick did.
    let timestamp = h.next_timestamp();
    let _ = h.dispatch(kui::component::InputEvent::MouseMoved {
        x: 5.0,
        y: 5.0,
        timestamp,
    });
    let input_before = h.paint_clear_visits();
    h.request_frame(Lane::Paint);
    h.pump();
    let input_visits = h.paint_clear_visits() - input_before;
    assert!(
        input_visits < total_leaves,
        "a dispatch that set no paint flag must not force the full-tree clear: \
         visited {input_visits} of a tree with {total_leaves} leaves"
    );

    // ── Resize frame: a real layout pass must force the full walk ──
    // Layout-implied paint marks carry no ancestor aggregate.
    h.resize(640.0, 480.0);
    let full_before = h.paint_clear_visits();
    h.pump();
    let full_visits = h.paint_clear_visits() - full_before;

    assert!(
        full_visits > total_leaves,
        "a frame that ran layout must take the full-tree clear (layout-implied \
         paint marks carry no ancestor aggregate): visited {full_visits} of a \
         tree with {total_leaves} leaves"
    );
    assert!(
        scoped_visits * 2 < full_visits,
        "a pure paint tick must clear via the scoped walk: scoped \
         {scoped_visits} visits vs full {full_visits}"
    );
}

#[test]
fn paint_pass_clears_needs_paint_so_next_quiet_frame_is_clean() {
    let id = ElementId::new();
    let observed = Arc::new(AtomicBool::new(false));
    let render_count = Arc::new(AtomicUsize::new(0));

    let id_f = id;
    let observed_f = observed.clone();
    let count_f = render_count.clone();
    let mut h = Harness::new(move || -> Box<dyn AnyView> {
        Box::new(PaintProbeView {
            id: id_f,
            observed_needs_paint: observed_f.clone(),
            render_count: count_f.clone(),
        })
    });
    h.pump_until_idle();

    // Two quiet frames with no intervening state change. The element was
    // built paint-dirty; the first paint pass services it and MUST clear
    // `needs_paint`, so the second paint pass observes it clean.
    h.request_frame(Lane::Paint);
    h.pump();
    h.request_frame(Lane::Paint);
    h.pump();

    assert!(
        render_count.load(Ordering::Relaxed) >= 2,
        "probe element must have rendered at least twice",
    );
    assert!(
        !observed.load(Ordering::Relaxed),
        "after a paint pass with no new state change, the framework must \
         have cleared needs_paint (bug #2: nothing but RepaintBoundary's \
         own rebuild ever cleared it, so paint-dirty elements stayed dirty \
         forever and the retained primitive cache could never re-validate)",
    );
}
