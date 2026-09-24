//! High-frequency stress: the element under a STATIONARY pointer changes on
//! every rebuild, N times in a row. Each flip must produce exactly one
//! `PointerEntered` on the newly-topmost element and one `MouseLeft` on the
//! previously-topmost one — counts that scale linearly with the swap count and
//! never latch, drift, or stall.
//!
//! This generalizes `hover_topmost_hit_invariant` (which proves a single
//! structural swap) to the sustained churn the user flagged: "high frequency
//! changes to the element below the mouse". The regression it guards is the
//! original scrub flicker / dead-button — under id-survival the newly-topmost
//! element stopped being re-entered, so the enter count would fall short of N.
//!
//! Two overlapping, full-bleed `ZStack` leaves sit under the cursor. The
//! backdrop always hit-tests; the top leaf toggles its hit-testing each
//! rebuild. Both are STABLE elements (no churn), so both the enter AND the
//! leave can be counted on each — a churning leaf is destroyed on hide and
//! never receives its leave, which is why the topmost-hit toggles via a
//! hit-testing flip on a surviving element rather than a type-swap.

use super::support::*;

use crate::component::ZStack;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Always-hit-testing backdrop. Topmost (and hovered) whenever the top leaf is
/// NOT hit-testing. Counts its own enters/leaves.
#[derive(Clone)]
struct BackdropLeafView {
    id: ElementId,
    enters: Arc<AtomicUsize>,
    leaves: Arc<AtomicUsize>,
}

struct BackdropLeafElement {
    id: ElementId,
    enters: Arc<AtomicUsize>,
    leaves: Arc<AtomicUsize>,
}

impl View for BackdropLeafView {
    type Element = BackdropLeafElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        BackdropLeafElement {
            id: self.id,
            enters: self.enters.clone(),
            leaves: self.leaves.clone(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.id = self.id;
        element.enters = self.enters.clone();
        element.leaves = self.leaves.clone();
        false
    }
}

impl Element for BackdropLeafElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(800.0, 600.0)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn cursor_style(&self) -> Option<CursorStyle> {
        Some(CursorStyle::Crosshair)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

impl EventHandler for BackdropLeafElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::PointerEntered { .. } => {
                self.enters.fetch_add(1, Ordering::SeqCst);
            }
            InputEvent::MouseLeft { .. } => {
                self.leaves.fetch_add(1, Ordering::SeqCst);
            }
            _ => {}
        }
        EventOutcome::ignored()
    }
}

/// Stable top leaf whose hit-testing toggles with `hit`. When hit-testing it is
/// the topmost element (declared second in the ZStack → painted on top); when
/// not, the backdrop is. It survives every flip, so both its enter and its
/// leave are observable.
#[derive(Clone)]
struct TopSwapView {
    id: ElementId,
    hit: bool,
    enters: Arc<AtomicUsize>,
    leaves: Arc<AtomicUsize>,
}

struct TopSwapElement {
    id: ElementId,
    hit: bool,
    enters: Arc<AtomicUsize>,
    leaves: Arc<AtomicUsize>,
}

impl View for TopSwapView {
    type Element = TopSwapElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        TopSwapElement {
            id: self.id,
            hit: self.hit,
            enters: self.enters.clone(),
            leaves: self.leaves.clone(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        // Report `changed` when hit-testing flips so the reconcile reports a
        // tree change → `needs_layout` → spatial-index rebuild → post-layout
        // hover re-resolution. This is the toggle that moves the topmost hit
        // under the stationary pointer.
        let changed = element.hit != self.hit;
        element.id = self.id;
        element.hit = self.hit;
        element.enters = self.enters.clone();
        element.leaves = self.leaves.clone();
        changed
    }
}

impl Element for TopSwapElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(800.0, 600.0)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        self.hit
    }

    fn cursor_style(&self) -> Option<CursorStyle> {
        Some(CursorStyle::Move)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

impl EventHandler for TopSwapElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::PointerEntered { .. } => {
                self.enters.fetch_add(1, Ordering::SeqCst);
            }
            InputEvent::MouseLeft { .. } => {
                self.leaves.fetch_add(1, Ordering::SeqCst);
            }
            _ => {}
        }
        EventOutcome::ignored()
    }
}

/// Toggle the topmost hit under a never-moved pointer N times. Every show must
/// re-enter the top leaf and leave the backdrop; every hide must re-enter the
/// backdrop and leave the top leaf. The counts must equal N exactly — no
/// latching (counts < N) and no double-firing (counts > N).
#[test]
fn hover_enter_leave_counts_track_high_frequency_swaps() {
    let (handle, tx) = test_runtime_and_channel();

    let backdrop_id = ElementId::new();
    let top_id = ElementId::new();
    let bd_enter = Arc::new(AtomicUsize::new(0));
    let bd_leave = Arc::new(AtomicUsize::new(0));
    let top_enter = Arc::new(AtomicUsize::new(0));
    let top_leave = Arc::new(AtomicUsize::new(0));
    let visible = Observable::new(false);

    let (bd_enter_v, bd_leave_v) = (bd_enter.clone(), bd_leave.clone());
    let (top_enter_v, top_leave_v) = (top_enter.clone(), top_leave.clone());
    let visible_for_view = visible.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let hit = ctx.read(&visible_for_view);
                Box::new(ZStack::new((
                    BackdropLeafView {
                        id: backdrop_id,
                        enters: bd_enter_v.clone(),
                        leaves: bd_leave_v.clone(),
                    },
                    TopSwapView {
                        id: top_id,
                        hit,
                        enters: top_enter_v.clone(),
                        leaves: top_leave_v.clone(),
                    },
                ))) as Box<dyn AnyView>
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    // Establish hover on the backdrop (top hidden) with a real move — this
    // records the cursor position the post-layout refresh re-hit-tests against.
    let cursor = Point::new(400.0, 300.0);
    container.handle_input(moved(cursor.x, cursor.y));
    assert_eq!(
        container.hover.id(),
        Some(backdrop_id),
        "precondition: with the top leaf hidden, the backdrop is the topmost hit",
    );
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Crosshair,
        "precondition: the backdrop owns the cursor",
    );

    // Drop the establishing move's enter; count only swap-driven transitions.
    bd_enter.store(0, Ordering::SeqCst);
    bd_leave.store(0, Ordering::SeqCst);
    top_enter.store(0, Ordering::SeqCst);
    top_leave.store(0, Ordering::SeqCst);

    const N: usize = 64;
    for _ in 0..N {
        // Show the top leaf: topmost hit moves backdrop -> top. No mouse input.
        visible.set(true);
        container.rebuild();
        container.layout();

        // Hide the top leaf: topmost hit moves top -> backdrop. No mouse input.
        visible.set(false);
        container.rebuild();
        container.layout();
    }

    assert_eq!(
        top_enter.load(Ordering::SeqCst),
        N,
        "the top leaf must be re-entered once per show ({N}); a shortfall is the latched-hover \
         regression (newly-topmost element never re-entered)",
    );
    assert_eq!(
        bd_leave.load(Ordering::SeqCst),
        N,
        "the backdrop must be left once per show ({N})",
    );
    assert_eq!(
        bd_enter.load(Ordering::SeqCst),
        N,
        "the backdrop must be re-entered once per hide ({N})",
    );
    assert_eq!(
        top_leave.load(Ordering::SeqCst),
        N,
        "the top leaf must be left once per hide ({N})",
    );

    // Hover ends where it started: top hidden, backdrop topmost.
    assert_eq!(
        container.hover.id(),
        Some(backdrop_id),
        "after the final hide the backdrop is the topmost hit again",
    );
}
