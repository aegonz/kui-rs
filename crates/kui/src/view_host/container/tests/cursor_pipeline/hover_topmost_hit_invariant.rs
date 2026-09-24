//! The topmost-hit invariant: after any tree change, the cached hover MUST
//! equal the topmost hit at the cursor. Hover liveness is decided by
//! RE-HIT-TESTING at the cursor — never by "the cached hover id still exists
//! somewhere in the rebuilt tree".
//!
//! This pins the scrub group-picker flicker / dead-button. The picker boxes a
//! sometimes-hit-testing body (`group_card_row` of `Button`s vs `empty_state`,
//! a non-hit-testing block) inside an ALWAYS-hit-testing `DynView` wrapper.
//! When the body type-swaps, the interactive leaf's `ElementId` churns while
//! the wrapper survives with a stable id. `finalize_rebuild`'s id-survival
//! check then keeps the stale wrapper path "live", which suppresses the
//! post-layout re-hit-test (`refresh_hover_path_after_layout` early-returns on
//! `path.is_some()`), so the live leaf under a STATIONARY pointer is never
//! re-entered and the cursor sticks at `Default`.
//!
//! The existing cursor_pipeline tests never modelled a hit-testing leaf
//! churning under a SURVIVING hit-testing ancestor — they hover a bare
//! top-level element with a stable, dirty-skipped id — so they pass vacuously.

use super::support::*;

use crate::component::data::DynView;

/// A hit-testing leaf with a distinctive `Crosshair` cursor and a
/// reconciler-assigned id (fresh on every `build`, stable across `rebuild`) —
/// modelling the group-picker `Button`, whose `ElementId` churns when the
/// picker body type-swaps.
#[derive(Clone)]
struct HoverLeafView;

struct HoverLeafElement {
    id: ElementId,
}

impl View for HoverLeafView {
    type Element = HoverLeafElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        HoverLeafElement {
            id: ElementId::new(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for HoverLeafElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(120.0, 40.0)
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
}

/// A NON-hit-testing block with the same bounds as the leaf — modelling the
/// picker's `empty_state` branch. A distinct `View` type from `HoverLeafView`
/// so the reconciler type-swaps (and churns the leaf id) rather than reusing
/// the element in place. Its explicit 120x40 size guarantees the surviving
/// `DynView` wrapper's bounds still cover the stationary cursor while this
/// branch is mounted, so the wrapper becomes the topmost hit (the strand).
#[derive(Clone)]
struct PassiveBlockView;

struct PassiveBlockElement {
    id: ElementId,
}

impl View for PassiveBlockView {
    type Element = PassiveBlockElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        PassiveBlockElement {
            id: ElementId::new(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for PassiveBlockElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(120.0, 40.0)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    // participates_in_hit_testing defaults to false: this leaf is invisible to
    // hit-testing, so while it is mounted the surviving DynView wrapper is the
    // topmost hit under the cursor.
}

/// A stationary pointer rests on a hit-testing leaf wrapped in an always-
/// hit-testing `DynView`. The body branch then type-swaps to a non-hit-testing
/// block and back, with NO further mouse input — each swap is a `tree_changed`
/// frame, exactly like the scrub picker recomposing.
///
/// After the swap-back the live leaf is once again the topmost hit directly
/// under the never-moved pointer. The invariant: the cached hover MUST equal
/// that topmost hit (`hit_test_interactive(cursor).id`) and the cursor MUST be
/// the leaf's `Crosshair` — not stranded on the surviving wrapper (whose id
/// merely still resolves) with a `Default` cursor.
///
/// Fails before the fix: hover stays latched on the `DynView` wrapper id while
/// the live leaf goes un-entered, and the cursor sticks at `Default`.
#[test]
fn hover_follows_topmost_hit_across_structural_body_swap() {
    let (handle, tx) = test_runtime_and_channel();

    // `show_leaf` selects the body branch: true -> hit-testing HoverLeafView,
    // false -> non-hit-testing PassiveBlockView. Watched at the root so each
    // flip recomposes and produces a genuine `tree_changed` frame.
    let show_leaf = Observable::new(true);
    let show_leaf_for_view = show_leaf.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let leaf = ctx.read(&show_leaf_for_view);
                let body: Box<dyn AnyView> = if leaf {
                    Box::new(HoverLeafView)
                } else {
                    Box::new(PassiveBlockView)
                };
                Box::new(VStack::new((
                    DynView::new(body),
                    TextView::new("footer".to_string()),
                ))) as Box<dyn AnyView>
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    // Genuinely hover the leaf (laid out first, at the top). A real MouseMoved
    // records the cursor position, resolves the Crosshair cursor, and caches
    // the hover path onto the leaf.
    let cursor = Point::new(20.0, 20.0);
    container.handle_input(moved(cursor.x, cursor.y));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Crosshair,
        "precondition: hovering the leaf resolves its Crosshair cursor",
    );
    let live = container.hit_test_interactive(cursor).map(|h| h.id);
    assert!(live.is_some(), "precondition: the leaf is the topmost hit");
    assert_eq!(
        container.hover.id(),
        live,
        "precondition: hover is the topmost hit (the leaf) after a real MouseMoved",
    );

    // Strand: swap the body to the non-hit-testing block, then back to the
    // hit-testing leaf — NO mouse input between or after. Each is a genuine
    // `tree_changed` rebuild + layout, mirroring the picker recomposing under
    // a stationary pointer.
    show_leaf.set(false);
    container.rebuild();
    container.layout();

    show_leaf.set(true);
    container.rebuild();
    container.layout();

    // The topmost-hit invariant. The live leaf is directly under the never-
    // moved pointer again, so it MUST be re-hovered and own the cursor.
    let topmost = container.hit_test_interactive(cursor).map(|h| h.id);
    assert!(
        topmost.is_some(),
        "the live leaf is the topmost hit under the stationary cursor after the swap-back",
    );
    assert_eq!(
        container.hover.id(),
        topmost,
        "hover must re-resolve to the topmost hit at the cursor after a tree change, not stay \
         stranded on a surviving ancestor whose id merely still exists",
    );
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Crosshair,
        "cursor must follow the live leaf, not stick at Default on the stranded wrapper",
    );
}
