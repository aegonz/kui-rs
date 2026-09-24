//! Post-rebuild hover reconciliation for a STATIONARY pointer.
//!
//! After any `tree_changed` rebuild, `finalize_rebuild` nulls the cached
//! hover path. The only place hover is re-resolved afterwards is
//! `refresh_hover_path_after_layout` (run post-layout). It must reconcile
//! hover to the element actually under the cursor even when no element was
//! previously hovered (`hovered() == None`) — e.g. right after mount, after
//! a scene change, or while an unrelated sibling subtree rebuilds on a 1Hz
//! tick. Without that, the element under a never-moved pointer is "dead":
//! its cursor stays `Default` and it never receives `PointerEntered` until
//! the pointer physically moves.

use super::support::*;

/// A stationary pointer sits over an interactive element while an UNRELATED
/// sibling subtree rebuilds (`tree_changed`) on a 1Hz tick, with no prior
/// `MouseMoved` having entered the element (`hovered() == None`, e.g. a
/// settings modal just closed under the pointer). Every tick nulls the
/// global hover path; the post-layout refresh must re-establish hover so the
/// element's cursor does not flicker back to `Default` each tick.
#[test]
fn stationary_hover_survives_unrelated_sibling_rebuild() {
    let (handle, tx) = test_runtime_and_channel();
    // `tick` dirties the ROOT (VStack), which rebuilds the second child's
    // text every tick. The hovered RectView child has no reactive dep of
    // its own, so it is dirty-skipped — but `finalize_rebuild` still nulls
    // the global hover path on every `tree_changed` frame.
    let tick = Observable::new(0u32);
    let tick_for_view = tick.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let n = ctx.read(&tick_for_view);
                Box::new(VStack::new((
                    RectView::new()
                        .size(120.0, 40.0)
                        .cursor(CursorStyle::Crosshair),
                    TextView::new(format!("tick {n}")),
                ))) as Box<dyn AnyView>
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    // Pointer is over the RectView (laid out first, at the top) but no
    // MouseMoved was delivered, so `hovered() == None` — the gate the bug
    // early-returns on.
    container
        .interaction_state_mut()
        .set_cursor_position(Some(Point::new(20.0, 20.0)));

    // The unrelated sibling (the tick text) rebuilds. Pointer does NOT move.
    for _ in 0..3 {
        tick.set(tick.peek() + 1);
        container.rebuild();
        container.layout();

        assert!(
            container.interaction_state().hovered().is_some(),
            "an unrelated sibling rebuild must reconcile the stationary hover",
        );
        assert_eq!(
            container.interaction_state().current_cursor(),
            CursorStyle::Crosshair,
            "cursor must resolve across an unrelated rebuild (no 1Hz flicker to Default)",
        );
    }
}

/// A stationary pointer is positioned over an interactive element with
/// `hovered() == None` (no `MouseMoved` has happened — the "dead after
/// mount / scene change / settings-modal-closed-under-pointer" case). A
/// rebuild + layout must establish hover and resolve the element's cursor
/// WITHOUT a synthetic `MouseMoved`.
#[test]
fn stationary_pointer_resolves_hover_after_rebuild_without_mouse_move() {
    let (handle, tx) = test_runtime_and_channel();
    // A scene flip: while `covered` is true the pointer sits over a plain
    // (cursor-less) rect; flipping it false swaps in the interactive rect
    // under the same stationary pointer — a genuine `tree_changed` rebuild,
    // modelling a settings modal closing to reveal an element under the
    // pointer.
    let covered = Observable::new(true);
    let covered_for_view = covered.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                if ctx.read(&covered_for_view) {
                    Box::new(RectView::filled(Color::RED).size(120.0, 40.0)) as Box<dyn AnyView>
                } else {
                    Box::new(
                        RectView::new()
                            .size(120.0, 40.0)
                            .cursor(CursorStyle::Crosshair),
                    ) as Box<dyn AnyView>
                }
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    // Pointer is positioned over the content, but no MouseMoved was ever
    // delivered, so `hovered()` is None and the hover path is None — the gate
    // the bug early-returns on. (The covering rect has no cursor area, so
    // there is nothing interactive to hover yet.)
    container
        .interaction_state_mut()
        .set_cursor_position(Some(Point::new(20.0, 20.0)));
    assert!(
        container.interaction_state().hovered().is_none(),
        "precondition: no MouseMoved and a cursor-less cover means nothing is hovered yet",
    );

    // The scene change swaps the interactive rect under the stationary
    // pointer. The post-layout refresh must establish hover and resolve its
    // cursor without a synthetic MouseMoved.
    covered.set(false);
    container.rebuild();
    container.layout();

    assert!(
        container.interaction_state().hovered().is_some(),
        "rebuild/layout must establish hover for a stationary pointer over an element",
    );
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Crosshair,
        "stationary pointer must resolve the element's cursor without a MouseMoved",
    );
}
