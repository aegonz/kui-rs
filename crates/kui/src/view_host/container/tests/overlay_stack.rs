//! Tests for `view.overlay_stack(|b| { ... })` — the declarative
//! pages-style overlay-route builder.
//!
//! Where `.with_popup` / `.with_modal` each declare a single overlay,
//! `overlay_stack` lets one view declare any number of routes in one
//! place using the full [`OverlayRoute`] vocabulary (barriers, focus
//! scopes, pop-intercept, focus regions, …). Routes are diffed by a
//! user-supplied stable key so conditional pushes preserve identity
//! across rebuilds.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::overlay::{BarrierBehavior, FocusScopeBehavior, OverlayRoute, Placement};
use crate::state::Observable;

fn empty_input_modifiers() -> crate::input::Modifiers {
    crate::input::Modifiers::default()
}

fn press_at(container: &mut ViewContainer, x: f32, y: f32) {
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x,
        y,
        modifiers: empty_input_modifiers(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x,
        y,
        modifiers: empty_input_modifiers(),
        timestamp: EventTimestamp::now(),
    });
}

fn focus_first_user_view_target(container: &mut ViewContainer) -> ElementId {
    press_at(container, 20.0, 15.0);
    let target = container
        .focus_manager()
        .focused()
        .expect("pressing the user-view button must focus it");
    assert!(
        target.path.starts_with(&[0]),
        "the helper press must focus the user view; path={:?}",
        target.path
    );
    target.element_id
}

fn assert_focus_is_in_overlay(container: &ViewContainer, message: &str) {
    let layer = container.overlay_layer().expect("overlay layer");
    let entry = layer.entries().first().expect("overlay entry");
    let content_idx = layer.content_idx_for(entry.id).expect("content index");
    let focused = container
        .focus_manager()
        .focused()
        .expect("overlay content must be focused");
    assert!(
        focused.path.starts_with(&[1, content_idx]),
        "{message}; path={:?}",
        focused.path
    );
}

fn nested_isolated_overlay_stack() -> (
    ViewContainer,
    Observable<bool>,
    Observable<bool>,
    Arc<AtomicBool>,
    ElementId,
) {
    let (handle, tx) = test_runtime_and_channel();
    let show_lower = Observable::new(false);
    let show_upper = Observable::new(false);
    let upper_isolated = Arc::new(AtomicBool::new(true));
    let show_lower_view = show_lower.clone();
    let show_upper_view = show_upper.clone();
    let upper_isolated_view = Arc::clone(&upper_isolated);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let lower_is_visible = ctx.read(&show_lower_view);
                let upper_is_visible = ctx.read(&show_upper_view);
                let upper_isolated = Arc::clone(&upper_isolated_view);
                Box::new(
                    Button::text("Opener")
                        .frame_size(100.0, 40.0)
                        .overlay_stack(move |stack| {
                            if lower_is_visible {
                                stack.push(
                                    10,
                                    OverlayRoute::popup(
                                        Rect::from_xywh(20.0, 50.0, 80.0, 30.0),
                                        Placement::BottomStart,
                                        Arc::new(|| Box::new(Button::text("Lower action"))),
                                    )
                                    .barrier(BarrierBehavior::None)
                                    .focus_scope(FocusScopeBehavior::Isolated),
                                );
                            }
                            if upper_is_visible {
                                stack.push(
                                    20,
                                    OverlayRoute::popup(
                                        Rect::from_xywh(120.0, 50.0, 80.0, 30.0),
                                        Placement::BottomStart,
                                        Arc::new(|| Box::new(Button::text("Upper action"))),
                                    )
                                    .barrier(BarrierBehavior::None)
                                    .focus_scope(
                                        if upper_isolated.load(Ordering::SeqCst) {
                                            FocusScopeBehavior::Isolated
                                        } else {
                                            FocusScopeBehavior::Inherit
                                        },
                                    ),
                                );
                            }
                        }),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();
    let opener_id = focus_first_user_view_target(&mut container);
    (container, show_lower, show_upper, upper_isolated, opener_id)
}

fn show_nested_isolated_overlays(
    container: &mut ViewContainer,
    show_lower: &Observable<bool>,
    show_upper: &Observable<bool>,
) -> ElementId {
    show_lower.set(true);
    show_upper.set(true);
    container.rebuild();
    container.layout();
    assert_eq!(container.overlay_layer().unwrap().entries().len(), 2);
    container
        .focus_manager()
        .focused_element_id()
        .expect("the upper isolated route must own focus")
}

#[test]
fn overlay_stack_pushes_route_and_dispatches_dismissal() {
    let (handle, tx) = test_runtime_and_channel();
    let show_modal = Observable::new(true);
    let show_modal_view = show_modal.clone();
    let dismissed = Arc::new(AtomicBool::new(false));
    let dismissed_view = dismissed.clone();

    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let show = ctx.read(&show_modal_view);
                let dismissed = dismissed_view.clone();
                Box::new(crate::component::Empty.overlay_stack(move |b| {
                    if show {
                        let dismissed = dismissed.clone();
                        b.push(
                            0,
                            OverlayRoute::modal(Arc::new(|| {
                                Box::new(RectView::new().frame_size(120.0, 80.0))
                            }))
                            .on_pop(move || dismissed.store(true, Ordering::Relaxed)),
                        );
                    }
                }))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    // The modal is mounted; its barrier covers the window. A press
    // anywhere outside the content rect dismisses it via the modal
    // barrier path.
    press_at(&mut container, 5.0, 5.0);
    container.rebuild();
    container.layout();
    assert!(
        dismissed.load(Ordering::Relaxed),
        "barrier press on the route pushed by overlay_stack must fire \
         the route's on_pop callback"
    );
}

#[test]
fn overlay_stack_emits_multiple_routes_in_one_pass() {
    // Pushing two routes from the same closure must produce two
    // independent overlay mounts (not coalesce into one slot).
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(crate::component::Empty.overlay_stack(|b| {
            b.push(
                10,
                OverlayRoute::modal(Arc::new(|| {
                    Box::new(RectView::new().frame_size(120.0, 80.0))
                })),
            );
            b.push(
                20,
                OverlayRoute::modal(Arc::new(|| {
                    Box::new(RectView::new().frame_size(60.0, 60.0))
                })),
            );
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    // Inspect the layer directly: both modal routes pushed by
    // `overlay_stack` must materialize as separate `LayerEntry`s.
    let layer = container
        .overlay_layer()
        .expect("overlay layer is always present");
    assert_eq!(
        layer.entries().len(),
        2,
        "overlay_stack pushed 2 routes; both must mount as distinct entries"
    );
}

#[test]
fn popup_route_with_isolated_focus_scope_auto_focuses_its_content() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(crate::component::Empty.overlay_stack(|stack| {
            stack.push(
                1,
                OverlayRoute::popup(
                    Rect::from_xywh(20.0, 20.0, 80.0, 30.0),
                    Placement::BottomStart,
                    Arc::new(|| Box::new(Button::text("Popup action"))),
                )
                .barrier(BarrierBehavior::None)
                .focus_scope(FocusScopeBehavior::Isolated),
            );
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    let layer = container.overlay_layer().expect("overlay layer");
    let entry = layer.entries().first().expect("popup entry");
    let content_idx = layer.content_idx_for(entry.id).expect("content index");
    let focused = container
        .focus_manager()
        .focused()
        .expect("isolated popup must auto-focus its first focusable content");
    assert!(
        focused.path.starts_with(&[1, content_idx]),
        "isolated popup focus must land in the overlay content subtree; path={:?}",
        focused.path
    );
}

#[test]
fn modal_route_with_inherited_focus_scope_does_not_auto_focus_its_content() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(crate::component::Empty.overlay_stack(|stack| {
            stack.push(
                1,
                OverlayRoute::modal(Arc::new(|| Box::new(Button::text("Modal action"))))
                    .focus_scope(FocusScopeBehavior::Inherit),
            );
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    assert!(
        container.focus_manager().focused().is_none(),
        "FocusScopeBehavior::Inherit must not snapshot or auto-focus solely because geometry is modal"
    );
}

#[test]
fn same_key_route_inherit_to_isolated_saves_focus_and_auto_focuses_content() {
    let (handle, tx) = test_runtime_and_channel();
    let isolated = Observable::new(false);
    let isolated_view = isolated.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let focus_scope = if ctx.read(&isolated_view) {
                    FocusScopeBehavior::Isolated
                } else {
                    FocusScopeBehavior::Inherit
                };
                Box::new(Button::text("Opener").overlay_stack(move |stack| {
                    stack.push(
                        7,
                        OverlayRoute::popup(
                            Rect::from_xywh(20.0, 20.0, 80.0, 30.0),
                            Placement::BottomStart,
                            Arc::new(|| Box::new(Button::text("Popup action"))),
                        )
                        .barrier(BarrierBehavior::None)
                        .focus_scope(focus_scope),
                    );
                }))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    let opener_id = focus_first_user_view_target(&mut container);
    let overlay_id = container.overlay_layer().unwrap().entries()[0].id;

    isolated.set(true);
    container.rebuild();
    container.layout();

    assert_eq!(
        container.overlay_layer().unwrap().entries()[0].id,
        overlay_id,
        "a focus-policy change must update the existing same-key route"
    );
    assert_focus_is_in_overlay(
        &container,
        "Inherit -> Isolated must auto-focus the existing route's content",
    );
    assert_ne!(
        container.focus_manager().focused_element_id(),
        Some(opener_id),
        "focus must move away from the saved opener"
    );
}

fn inherited_route_transition_container() -> (ViewContainer, Observable<bool>, Observable<bool>) {
    let (handle, tx) = test_runtime_and_channel();
    let shown = Observable::new(false);
    let isolated = Observable::new(false);
    let shown_view = shown.clone();
    let isolated_view = isolated.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let shown = ctx.read(&shown_view);
                let focus_scope = if ctx.read(&isolated_view) {
                    FocusScopeBehavior::Isolated
                } else {
                    FocusScopeBehavior::Inherit
                };
                Box::new(
                    HStack::new((
                        Button::text("Mount opener").frame_size(100.0, 40.0),
                        Button::text("Current target").frame_size(100.0, 40.0),
                    ))
                    .overlay_stack(move |stack| {
                        if shown {
                            stack.push(
                                17,
                                OverlayRoute::popup(
                                    Rect::from_xywh(20.0, 60.0, 80.0, 30.0),
                                    Placement::BottomStart,
                                    Arc::new(|| Box::new(Button::text("Popup action"))),
                                )
                                .barrier(BarrierBehavior::None)
                                .focus_scope(focus_scope),
                            );
                        }
                    }),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();
    (container, shown, isolated)
}

#[test]
fn first_inherit_to_isolated_transition_refreshes_opener_from_external_focus() {
    let (mut container, shown, isolated) = inherited_route_transition_container();

    press_at(&mut container, 20.0, 20.0);
    let mount_opener = container
        .focus_manager()
        .focused_element_id()
        .expect("first underlying button must receive focus");

    shown.set(true);
    container.rebuild();
    container.layout();

    press_at(&mut container, 120.0, 20.0);
    let current_external = container
        .focus_manager()
        .focused_element_id()
        .expect("second underlying button must receive focus");
    assert_ne!(current_external, mount_opener);

    isolated.set(true);
    container.rebuild();
    container.layout();
    assert_focus_is_in_overlay(&container, "isolation must auto-focus the route");

    shown.set(false);
    container.rebuild();
    container.layout();

    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(current_external),
        "first isolation must snapshot the current external target, not the inherited route's mount-time opener"
    );
}

#[test]
fn first_inherit_to_isolated_transition_does_not_snapshot_route_content() {
    let (mut container, shown, isolated) = inherited_route_transition_container();

    press_at(&mut container, 20.0, 20.0);
    let mount_opener = container
        .focus_manager()
        .focused_element_id()
        .expect("underlying opener must receive focus");

    shown.set(true);
    container.rebuild();
    container.layout();
    let popup_bounds = container.overlay_layer().unwrap().entries()[0]
        .bounds
        .expect("layout must resolve popup bounds");
    press_at(
        &mut container,
        popup_bounds.origin.x + popup_bounds.width() / 2.0,
        popup_bounds.origin.y + popup_bounds.height() / 2.0,
    );
    assert_focus_is_in_overlay(&container, "popup click must focus route content");

    isolated.set(true);
    container.rebuild();
    container.layout();
    shown.set(false);
    container.rebuild();
    container.layout();

    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(mount_opener),
        "first isolation must retain its safe mount opener when focus is already inside the route"
    );
}

#[test]
fn conditional_removal_of_isolated_route_restores_opener_focus() {
    let (handle, tx) = test_runtime_and_channel();
    let shown = Observable::new(false);
    let shown_view = shown.clone();
    let dismiss_calls = Arc::new(AtomicUsize::new(0));
    let dismiss_calls_view = Arc::clone(&dismiss_calls);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let shown = ctx.read(&shown_view);
                let dismiss_calls = Arc::clone(&dismiss_calls_view);
                Box::new(Button::text("Opener").overlay_stack(move |stack| {
                    if shown {
                        let dismiss_calls = Arc::clone(&dismiss_calls);
                        stack.push(
                            7,
                            OverlayRoute::popup(
                                Rect::from_xywh(20.0, 20.0, 80.0, 30.0),
                                Placement::BottomStart,
                                Arc::new(|| Box::new(Button::text("Popup action"))),
                            )
                            .barrier(BarrierBehavior::None)
                            .focus_scope(FocusScopeBehavior::Isolated)
                            .on_pop(move || {
                                dismiss_calls.fetch_add(1, Ordering::SeqCst);
                            }),
                        );
                    }
                }))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    let opener_id = focus_first_user_view_target(&mut container);
    shown.set(true);
    container.rebuild();
    container.layout();
    assert_focus_is_in_overlay(&container, "isolated route must own focus while shown");

    shown.set(false);
    container.rebuild();
    container.layout();

    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(opener_id),
        "removing a declaratively requested isolated route must restore its opener"
    );
    assert_eq!(
        dismiss_calls.load(Ordering::SeqCst),
        1,
        "semantic conditional removal must invoke on_pop exactly once"
    );

    container.rebuild();
    container.layout();
    assert_eq!(
        dismiss_calls.load(Ordering::SeqCst),
        1,
        "later rebuilds must not re-fire a removed route's callback"
    );
}

#[test]
fn same_key_route_isolated_to_inherit_discards_snapshot_without_moving_focus() {
    let (handle, tx) = test_runtime_and_channel();
    let shown = Observable::new(false);
    let shown_view = shown.clone();
    let isolated = Arc::new(AtomicBool::new(true));
    let isolated_view = Arc::clone(&isolated);
    let content_builds = Arc::new(AtomicUsize::new(0));
    let content_builds_view = Arc::clone(&content_builds);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let shown = ctx.read(&shown_view);
                let isolated = Arc::clone(&isolated_view);
                let content_builds = Arc::clone(&content_builds_view);
                Box::new(Button::text("Opener").overlay_stack(move |stack| {
                    if shown {
                        let focus_scope = if isolated.load(Ordering::SeqCst) {
                            FocusScopeBehavior::Isolated
                        } else {
                            FocusScopeBehavior::Inherit
                        };
                        let content_builds = Arc::clone(&content_builds);
                        stack.push(
                            7,
                            OverlayRoute::popup(
                                Rect::from_xywh(20.0, 20.0, 80.0, 30.0),
                                Placement::BottomStart,
                                Arc::new(move || {
                                    content_builds.fetch_add(1, Ordering::SeqCst);
                                    Box::new(Button::text("Popup action"))
                                }),
                            )
                            .barrier(BarrierBehavior::None)
                            .focus_scope(focus_scope),
                        );
                    }
                }))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    let opener_id = focus_first_user_view_target(&mut container);
    shown.set(true);
    container.rebuild();
    container.layout();
    assert_focus_is_in_overlay(&container, "isolated route must auto-focus");
    let overlay_id = container.overlay_layer().unwrap().entries()[0].id;
    let overlay_focus_id = container
        .focus_manager()
        .focused_element_id()
        .expect("overlay content must be focused");
    assert_eq!(content_builds.load(Ordering::SeqCst), 1);

    // Consume the focus-state dirt created by auto-focus before isolating the
    // presentation-only update under test. The no-dirt fallback sync may
    // rebuild content here; the baseline below is what must remain unchanged.
    container.rebuild();
    container.layout();
    let content_builds_before_presentation = content_builds.load(Ordering::SeqCst);

    // Change a policy read by the provider without rebuilding the provider,
    // then model the input-dispatch sync flag so the generation-gated
    // presentation path runs without unrelated window-focus dirtiness.
    isolated.store(false, Ordering::SeqCst);
    container.overlay_sync_pending = true;
    container.rebuild();
    container.layout();

    let entry = &container.overlay_layer().unwrap().entries()[0];
    assert_eq!(
        entry.id, overlay_id,
        "the same-key route must retain identity"
    );
    assert_eq!(entry.focus_scope, FocusScopeBehavior::Inherit);
    assert_eq!(
        content_builds.load(Ordering::SeqCst),
        content_builds_before_presentation,
        "the focus-policy update must use the presentation-only path"
    );
    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(overlay_focus_id),
        "Isolated -> Inherit must not move current focus"
    );
    assert_eq!(
        container.focus_manager.restore_for_overlay(overlay_id),
        crate::interaction::OverlayFocusRestore::Unchanged,
        "Isolated -> Inherit must drain the old isolated-scope snapshot"
    );

    shown.set(false);
    container.rebuild();
    container.layout();

    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(opener_id),
        "once the inherited focused route disappears, ordinary removal focus restoration selects the surviving opener"
    );
}

#[test]
fn missing_isolated_entry_is_cleaned_before_same_key_replacement() {
    let (handle, tx) = test_runtime_and_channel();
    let shown = Observable::new(false);
    let shown_view = shown.clone();
    let dismiss_calls = Arc::new(AtomicUsize::new(0));
    let dismiss_calls_view = Arc::clone(&dismiss_calls);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let shown = ctx.read(&shown_view);
                let dismiss_calls = Arc::clone(&dismiss_calls_view);
                Box::new(
                    HStack::new((
                        Button::text("First opener").frame_size(100.0, 40.0),
                        Button::text("Second target").frame_size(100.0, 40.0),
                    ))
                    .overlay_stack(move |stack| {
                        if shown {
                            let dismiss_calls = Arc::clone(&dismiss_calls);
                            stack.push(
                                7,
                                OverlayRoute::popup(
                                    Rect::from_xywh(20.0, 50.0, 80.0, 30.0),
                                    Placement::BottomStart,
                                    Arc::new(|| Box::new(Button::text("Popup action"))),
                                )
                                .barrier(BarrierBehavior::None)
                                .focus_scope(FocusScopeBehavior::Isolated)
                                .on_pop(move || {
                                    dismiss_calls.fetch_add(1, Ordering::SeqCst);
                                }),
                            );
                        }
                    }),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    press_at(&mut container, 20.0, 20.0);
    let first_opener_id = container
        .focus_manager()
        .focused_element_id()
        .expect("first button must receive focus");

    shown.set(true);
    container.rebuild();
    container.layout();
    assert_focus_is_in_overlay(&container, "initial isolated route must auto-focus");
    let missing_id = container.overlay_layer().unwrap().entries()[0].id;

    // Model a layer-owned disappearance that bypasses declarative callbacks.
    // The request remains active and will immediately re-emit with the same key.
    container.overlay_layer_mut().unwrap().dismiss_all();
    assert!(container.overlay_layer().unwrap().is_empty());
    press_at(&mut container, 120.0, 20.0);
    let second_target_id = container
        .focus_manager()
        .focused_element_id()
        .expect("second button must receive focus");
    assert_ne!(second_target_id, first_opener_id);

    container.rebuild();
    container.layout();

    let replacement_id = container.overlay_layer().unwrap().entries()[0].id;
    assert_ne!(
        replacement_id, missing_id,
        "the missing entry must be replaced"
    );
    assert_focus_is_in_overlay(&container, "replacement isolated route must auto-focus");
    assert_eq!(
        dismiss_calls.load(Ordering::SeqCst),
        0,
        "defensive missing-entry cleanup must not synthesize on_dismiss"
    );
    assert_eq!(
        container.focus_manager.restore_for_overlay(missing_id),
        crate::interaction::OverlayFocusRestore::Unchanged,
        "the missing entry's old focus snapshot must be drained before replacement"
    );

    shown.set(false);
    container.rebuild();
    container.layout();
    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(first_opener_id),
        "replacement dismissal must restore the focus established by old-entry cleanup, not the intervening target"
    );
}

#[test]
fn removing_lower_isolated_route_preserves_upper_focus_and_splices_opener() {
    let (mut container, show_lower, show_upper, _upper_isolated, opener_id) =
        nested_isolated_overlay_stack();
    let upper_focus_id = show_nested_isolated_overlays(&mut container, &show_lower, &show_upper);

    show_lower.set(false);
    container.rebuild();
    container.layout();

    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(upper_focus_id),
        "removing a lower isolated route must not steal focus from the surviving upper route"
    );

    show_upper.set(false);
    container.rebuild();
    container.layout();

    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(opener_id),
        "dismissing the surviving upper route must restore the lower route's spliced opener"
    );
}

fn lower_transition_under_upper_container() -> (
    ViewContainer,
    Observable<bool>,
    Observable<bool>,
    Arc<AtomicBool>,
) {
    let (handle, tx) = test_runtime_and_channel();
    let shown = Observable::new(false);
    let lower_isolated = Observable::new(false);
    let shown_view = shown.clone();
    let lower_isolated_view = lower_isolated.clone();
    let upper_requested = Arc::new(AtomicBool::new(true));
    let upper_requested_view = Arc::clone(&upper_requested);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let shown = ctx.read(&shown_view);
                let lower_scope = if ctx.read(&lower_isolated_view) {
                    FocusScopeBehavior::Isolated
                } else {
                    FocusScopeBehavior::Inherit
                };
                let upper_requested = Arc::clone(&upper_requested_view);
                Box::new(
                    Button::text("Opener")
                        .frame_size(100.0, 40.0)
                        .overlay_stack(move |stack| {
                            if shown {
                                stack.push(
                                    31,
                                    OverlayRoute::popup(
                                        Rect::from_xywh(20.0, 60.0, 80.0, 30.0),
                                        Placement::BottomStart,
                                        Arc::new(|| Box::new(Button::text("Lower action"))),
                                    )
                                    .barrier(BarrierBehavior::None)
                                    .focus_scope(lower_scope),
                                );
                                if upper_requested.load(Ordering::SeqCst) {
                                    stack.push(
                                        32,
                                        OverlayRoute::popup(
                                            Rect::from_xywh(140.0, 60.0, 80.0, 30.0),
                                            Placement::BottomStart,
                                            Arc::new(|| Box::new(Button::text("Upper action"))),
                                        )
                                        .barrier(BarrierBehavior::None)
                                        .focus_scope(FocusScopeBehavior::Isolated),
                                    );
                                }
                            }
                        }),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();
    (container, shown, lower_isolated, upper_requested)
}

#[test]
fn isolating_lower_route_does_not_steal_focus_from_surviving_upper_route() {
    let (mut container, shown, lower_isolated, _upper_requested) =
        lower_transition_under_upper_container();
    focus_first_user_view_target(&mut container);

    shown.set(true);
    container.rebuild();
    container.layout();
    let upper_focus = container
        .focus_manager()
        .focused_element_id()
        .expect("upper isolated route must auto-focus");
    let upper_entry = &container.overlay_layer().unwrap().entries()[1];
    let upper_content_idx = container
        .overlay_layer()
        .unwrap()
        .content_idx_for(upper_entry.id)
        .expect("upper content index");
    assert!(
        container
            .focus_manager()
            .focused()
            .is_some_and(|target| target.path.starts_with(&[1, upper_content_idx])),
        "precondition: focus must belong to the upper route"
    );

    lower_isolated.set(true);
    container.rebuild();
    container.layout();

    let entries = container.overlay_layer().unwrap().entries();
    assert_eq!(entries[0].focus_scope, FocusScopeBehavior::Isolated);
    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(upper_focus),
        "a lower route's Inherit -> Isolated transition must not autofocus through a surviving upper route"
    );
}

#[test]
fn exiting_upper_route_does_not_suppress_lower_isolation_autofocus() {
    let (mut container, shown, lower_isolated, upper_requested) =
        lower_transition_under_upper_container();
    focus_first_user_view_target(&mut container);
    shown.set(true);
    container.rebuild();
    container.layout();

    let upper_id = container.overlay_layer().unwrap().entries()[1].id;
    container.restore_focus_for_overlay(upper_id);
    upper_requested.store(false, Ordering::SeqCst);
    container
        .declarative_overlays
        .retain(|_, state| state.overlay_id != upper_id);
    container
        .overlay_layer_mut()
        .unwrap()
        .get_mut(upper_id)
        .expect("upper entry")
        .exiting = true;

    lower_isolated.set(true);
    container.rebuild();
    container.layout();

    assert_focus_is_in_overlay(
        &container,
        "an exiting upper route must not suppress autofocus for the topmost active lower route",
    );
}

fn pump_overlay_animation(container: &mut ViewContainer, at: std::time::Instant) {
    container.set_animation_time(at);
    container.scheduler().clone().handle_begin_frame(at);
    container.layout();
    container.scheduler().handle_post_frame_callbacks();
}

#[test]
fn focused_inherited_route_restores_before_exit_can_become_a_new_opener() {
    let (handle, tx) = test_runtime_and_channel();
    let show_lower = Observable::new(false);
    let show_upper = Observable::new(false);
    let show_lower_view = show_lower.clone();
    let show_upper_view = show_upper.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let lower_visible = ctx.read(&show_lower_view);
                let upper_visible = ctx.read(&show_upper_view);
                Box::new(
                    Button::text("Opener")
                        .frame_size(100.0, 40.0)
                        .overlay_stack(move |stack| {
                            if lower_visible {
                                stack.push(
                                    41,
                                    OverlayRoute::popup(
                                        Rect::from_xywh(20.0, 60.0, 80.0, 30.0),
                                        Placement::BottomStart,
                                        Arc::new(|| {
                                            Box::new(
                                                Button::text("Lower action")
                                                    .animated_opacity(
                                                        1.0,
                                                        crate::animation::AnimationSpec::tween(
                                                            std::time::Duration::from_millis(160),
                                                            crate::animation::Curve::EaseOut,
                                                        ),
                                                    )
                                                    .initial_opacity(0.0),
                                            )
                                        }),
                                    )
                                    .barrier(BarrierBehavior::None)
                                    .focus_scope(FocusScopeBehavior::Inherit),
                                );
                            }
                            if upper_visible {
                                stack.push(
                                    42,
                                    OverlayRoute::popup(
                                        Rect::from_xywh(140.0, 60.0, 80.0, 30.0),
                                        Placement::BottomStart,
                                        Arc::new(|| Box::new(Button::text("Upper action"))),
                                    )
                                    .barrier(BarrierBehavior::None)
                                    .focus_scope(FocusScopeBehavior::Isolated),
                                );
                            }
                        }),
                )
            })
        }))
    });

    let start = std::time::Instant::now();
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.set_animation_time(start);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();
    let opener = focus_first_user_view_target(&mut container);

    show_lower.set(true);
    container.rebuild();
    container.layout();
    let lower_bounds = container.overlay_layer().unwrap().entries()[0]
        .bounds
        .expect("lower bounds");
    press_at(
        &mut container,
        lower_bounds.origin.x + lower_bounds.width() / 2.0,
        lower_bounds.origin.y + lower_bounds.height() / 2.0,
    );
    assert_focus_is_in_overlay(&container, "lower inherited content must own focus");

    show_lower.set(false);
    container.rebuild();
    container.layout();
    assert!(
        container.overlay_layer().unwrap().entries()[0].exiting,
        "animated lower content must remain mounted while exiting"
    );
    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(opener),
        "focus must leave inherited content before it becomes an exiting subtree"
    );

    show_upper.set(true);
    container.rebuild();
    container.layout();
    let upper_id = container.overlay_layer().unwrap().entries()[1].id;
    let upper_content_idx = container
        .overlay_layer()
        .unwrap()
        .content_idx_for(upper_id)
        .expect("upper content index");
    assert!(
        container
            .focus_manager()
            .focused()
            .is_some_and(|target| target.path.starts_with(&[1, upper_content_idx])),
        "upper isolated route must own focus"
    );

    pump_overlay_animation(&mut container, start);
    pump_overlay_animation(
        &mut container,
        start + std::time::Duration::from_millis(220),
    );

    show_upper.set(false);
    container.rebuild();
    container.layout();
    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(opener),
        "upper removal must restore the surviving opener, never pruned lower content"
    );
}

#[test]
fn focused_lower_removal_clears_before_unfocused_isolated_upper_dismisses() {
    let (handle, tx) = test_runtime_and_channel();
    let show_lower = Observable::new(false);
    let show_upper = Observable::new(false);
    let show_lower_view = show_lower.clone();
    let show_upper_view = show_upper.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let lower_visible = ctx.read(&show_lower_view);
                let upper_visible = ctx.read(&show_upper_view);
                Box::new(
                    Button::text("Opener")
                        .frame_size(100.0, 40.0)
                        .overlay_stack(move |stack| {
                            if lower_visible {
                                stack.push(
                                    51,
                                    OverlayRoute::popup(
                                        Rect::from_xywh(20.0, 60.0, 80.0, 30.0),
                                        Placement::BottomStart,
                                        Arc::new(|| Box::new(Button::text("Lower action"))),
                                    )
                                    .barrier(BarrierBehavior::None)
                                    .focus_scope(FocusScopeBehavior::Inherit),
                                );
                            }
                            if upper_visible {
                                stack.push(
                                    52,
                                    OverlayRoute::popup(
                                        Rect::from_xywh(140.0, 60.0, 80.0, 30.0),
                                        Placement::BottomStart,
                                        Arc::new(|| {
                                            Box::new(RectView::new().frame_size(80.0, 30.0))
                                        }),
                                    )
                                    .barrier(BarrierBehavior::None)
                                    .focus_scope(FocusScopeBehavior::Isolated),
                                );
                            }
                        }),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();
    let opener = focus_first_user_view_target(&mut container);

    show_lower.set(true);
    container.rebuild();
    container.layout();
    let lower_bounds = container.overlay_layer().unwrap().entries()[0]
        .bounds
        .expect("lower bounds");
    press_at(
        &mut container,
        lower_bounds.origin.x + lower_bounds.width() / 2.0,
        lower_bounds.origin.y + lower_bounds.height() / 2.0,
    );
    let lower_focus = container
        .focus_manager()
        .focused_element_id()
        .expect("lower content focus");

    show_upper.set(true);
    container.rebuild();
    container.layout();
    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(lower_focus),
        "unfocusable isolated upper content must leave focus in the lower route"
    );

    show_lower.set(false);
    container.rebuild();
    assert!(
        container.focus_manager().focused().is_none(),
        "semantic removal must clear lower focus before layout while the isolated upper defers restoration"
    );
    container.layout();

    show_upper.set(false);
    container.rebuild();
    container.layout();
    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(opener),
        "removing the upper isolated route must discharge the lower route's deferred opener"
    );
}

#[test]
fn removing_all_isolated_routes_in_one_rebuild_restores_the_ultimate_opener() {
    let (mut container, show_lower, show_upper, _upper_isolated, opener_id) =
        nested_isolated_overlay_stack();
    show_nested_isolated_overlays(&mut container, &show_lower, &show_upper);

    show_lower.set(false);
    show_upper.set(false);
    container.rebuild();
    container.layout();

    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(opener_id),
        "bulk declarative removal must unwind isolated routes top-to-bottom to the ultimate opener"
    );
}

#[test]
fn inherited_upper_route_still_shields_focus_when_lower_scope_is_removed() {
    let (mut container, show_lower, show_upper, upper_isolated, opener_id) =
        nested_isolated_overlay_stack();
    let upper_focus_id = show_nested_isolated_overlays(&mut container, &show_lower, &show_upper);

    upper_isolated.store(false, Ordering::SeqCst);
    container.overlay_sync_pending = true;
    container.rebuild();
    container.layout();
    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(upper_focus_id),
        "Isolated -> Inherit must retain focus in the live upper route"
    );

    show_lower.set(false);
    container.rebuild();
    container.layout();
    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(upper_focus_id),
        "removing the lower isolated scope must not restore behind the surviving inherited upper route"
    );

    show_upper.set(false);
    container.rebuild();
    container.layout();
    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(opener_id),
        "removing the inherited upper route should leave ordinary removal restoration at the opener"
    );
}

#[test]
fn always_inherited_upper_route_shields_focus_when_lower_scope_is_removed() {
    let (mut container, show_lower, show_upper, upper_isolated, opener_id) =
        nested_isolated_overlay_stack();
    upper_isolated.store(false, Ordering::SeqCst);
    show_lower.set(true);
    show_upper.set(true);
    container.rebuild();
    container.layout();

    let upper_bounds = container.overlay_layer().unwrap().entries()[1]
        .bounds
        .expect("upper inherited route must be laid out");
    press_at(
        &mut container,
        upper_bounds.origin.x + upper_bounds.width() / 2.0,
        upper_bounds.origin.y + upper_bounds.height() / 2.0,
    );
    let upper_focus_id = container
        .focus_manager()
        .focused_element_id()
        .expect("pressing upper inherited content must focus it");

    show_lower.set(false);
    container.rebuild();
    container.layout();
    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(upper_focus_id),
        "an always-Inherit upper route must guard its live focus from lower-scope restoration"
    );

    show_upper.set(false);
    container.rebuild();
    container.layout();
    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(opener_id),
        "ordinary removal restoration should select the opener after the inherited upper route disappears"
    );
}

#[test]
fn unfocused_inherited_upper_route_does_not_shield_lower_focus_restoration() {
    let (mut container, show_lower, show_upper, upper_isolated, opener_id) =
        nested_isolated_overlay_stack();
    upper_isolated.store(false, Ordering::SeqCst);
    show_lower.set(true);
    show_upper.set(true);
    container.rebuild();
    container.layout();

    let lower_entry = &container.overlay_layer().unwrap().entries()[0];
    let lower_content_idx = container
        .overlay_layer()
        .unwrap()
        .content_idx_for(lower_entry.id)
        .expect("lower content index");
    assert!(
        container
            .focus_manager()
            .focused()
            .is_some_and(|target| target.path.starts_with(&[1, lower_content_idx])),
        "the inherited upper route must leave focus in the lower isolated route"
    );

    show_lower.set(false);
    container.rebuild();
    container.layout();

    assert_eq!(
        container.focus_manager().focused_element_id(),
        Some(opener_id),
        "an inherited upper route that does not own focus must not suppress the lower route's opener restoration"
    );
}
