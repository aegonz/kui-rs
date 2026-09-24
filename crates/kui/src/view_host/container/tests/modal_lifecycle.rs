//! Modal/popup overlay lifecycle: dismissal, escape handling, focus interactions.

use super::*;

fn advance_layout_frame(container: &mut ViewContainer, time: std::time::Instant) {
    container.set_animation_time(time);
    container.scheduler().clone().handle_begin_frame(time);
    container.layout();
    container.scheduler().handle_post_frame_callbacks();
}

#[test]
fn completed_overlay_entry_exit_prunes_incrementally() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Empty.with_modal(true, || {
            Empty
                .animated_opacity(
                    1.0,
                    crate::animation::AnimationSpec::tween(
                        std::time::Duration::from_millis(160),
                        crate::animation::Curve::Linear,
                    ),
                )
                .initial_opacity(0.0)
        }))
    });
    let start = std::time::Instant::now();
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.set_animation_time(start);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.scheduler().clone().handle_begin_frame(start);
    container.scheduler().handle_post_frame_callbacks();
    let baseline_full_passes = container.full_relayout_passes();
    let (content_id, barrier_id) = {
        let layer = container.overlay_layer().expect("layer");
        let overlay_id = layer.entries()[0].id;
        let content_id = layer
            .element_for(overlay_id)
            .map(AnyElement::element_id)
            .expect("overlay content");
        let barrier_id = Element::children(layer)
            .iter()
            .find_map(|child| {
                let child = child.as_element();
                child
                    .as_any()
                    .is::<crate::overlay::BarrierElement>()
                    .then(|| child.element_id())
            })
            .expect("modal barrier");
        (content_id, barrier_id)
    };
    let owner_before_dismiss = container.layout_owner_node_ids_snapshot();
    assert!(owner_before_dismiss.contains(&content_id));
    assert!(owner_before_dismiss.contains(&barrier_id));
    for pressed in [true, false] {
        container.handle_input(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed,
            x: 10.0,
            y: 10.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        });
    }
    assert!(container.overlay_layer().expect("layer").entries()[0].exiting);

    advance_layout_frame(&mut container, start);
    advance_layout_frame(
        &mut container,
        start + std::time::Duration::from_millis(220),
    );

    assert!(container.overlay_layer().expect("layer").is_empty());
    let owner_after_completion = container.layout_owner_node_ids_snapshot();
    let live_after_completion: rustc_hash::FxHashSet<_> =
        container.id_to_path.keys().copied().collect();
    assert!(owner_after_completion.is_subset(&live_after_completion));
    assert!(!owner_after_completion.contains(&content_id));
    assert!(!owner_after_completion.contains(&barrier_id));
    assert!(!container.id_to_path.contains_key(&content_id));
    assert!(!container.id_to_path.contains_key(&barrier_id));
    assert_eq!(
        container.full_relayout_passes(),
        baseline_full_passes,
        "completed overlay-entry pruning must replay only the scoped layer",
    );
}

#[test]
fn completed_main_tree_retained_removal_still_forces_full_layout() {
    use crate::component::data::If;

    let (handle, tx) = test_runtime_and_channel();
    let visible = Observable::new(true);
    let view_visible = visible.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            If::new(
                ctx.read(&view_visible),
                RectView::new()
                    .size(80.0, 40.0)
                    .animated_opacity(
                        1.0,
                        crate::animation::AnimationSpec::tween(
                            std::time::Duration::from_millis(20),
                            crate::animation::Curve::Linear,
                        ),
                    )
                    .initial_opacity(0.0),
                Empty,
            )
        }))
    });
    let start = std::time::Instant::now();
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.set_animation_time(start);
    container.resize(Size::new(320.0, 160.0));
    container.rebuild();
    container.layout();
    advance_layout_frame(&mut container, start);
    advance_layout_frame(&mut container, start + std::time::Duration::from_millis(40));

    visible.set(false);
    container.rebuild();
    container.layout();
    let before_completed_prune = container.full_relayout_passes();
    let exit_start = start + std::time::Duration::from_millis(40);
    advance_layout_frame(&mut container, exit_start);
    advance_layout_frame(
        &mut container,
        exit_start + std::time::Duration::from_millis(40),
    );

    assert_eq!(
        container.full_relayout_passes(),
        before_completed_prune + 1,
        "completed retained removal inside the unified main tree remains a full-layout fallback",
    );
}

#[test]
fn popup_and_modal_barriers_remain_full_window_under_scoped_layout() {
    use crate::overlay::{BarrierBehavior, OverlayRoute, Placement};

    for popup_geometry in [true, false] {
        let (handle, tx) = test_runtime_and_channel();
        let shown = Observable::new(false);
        let view_shown = shown.clone();
        let view_factory: ViewFactory = Box::new(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let visible = ctx.read(&view_shown);
                Empty.overlay_stack(move |stack| {
                    if visible {
                        let route = if popup_geometry {
                            OverlayRoute::popup(
                                Rect::from_xywh(40.0, 40.0, 100.0, 30.0),
                                Placement::BottomStart,
                                Arc::new(|| Box::new(Empty)),
                            )
                        } else {
                            OverlayRoute::modal(Arc::new(|| Box::new(Empty)))
                        }
                        .barrier(BarrierBehavior::Modal {
                            backdrop: Some(Color::rgba(0, 0, 0, 102)),
                        });
                        stack.push(7, route);
                    }
                })
            }))
        });
        let mut container = ViewContainer::new(view_factory, handle, tx);
        let window = Size::new(640.0, 480.0);
        container.resize(window);
        container.rebuild();
        container.layout();
        let baseline_full_passes = container.full_relayout_passes();

        shown.set(true);
        container.rebuild();
        container.layout();

        let layer = container.overlay_layer().expect("layer");
        let barrier_bounds: Vec<_> = Element::children(layer)
            .iter()
            .zip(Element::cached_child_bounds(layer))
            .filter_map(|(child, bounds)| {
                child
                    .as_element()
                    .as_any()
                    .is::<crate::overlay::BarrierElement>()
                    .then_some(*bounds)
            })
            .collect();
        assert_eq!(barrier_bounds, vec![Rect::new(Point::ZERO, window)]);
        assert_eq!(
            container.full_relayout_passes(),
            baseline_full_passes,
            "{} insertion must keep its full-window barrier while using scoped layout",
            if popup_geometry { "popup" } else { "modal" },
        );
    }
}

#[test]
fn test_container_dismisses_modal_from_backdrop_click() {
    let (handle, tx) = test_runtime_and_channel();
    let dismissed = Arc::new(AtomicBool::new(false));

    let view_factory: ViewFactory = Box::new({
        let dismissed = dismissed.clone();
        move || {
            Box::new(
                Empty
                    .with_modal(true, || Empty)
                    .on_dismiss({
                        let dismissed = dismissed.clone();
                        move || {
                            dismissed.store(true, Ordering::SeqCst);
                        }
                    })
                    .dismiss_on_backdrop(true),
            )
        }
    });

    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    assert_eq!(container.overlay_layer().expect("layer").len(), 1);
    assert!(
        container
            .overlay_layer()
            .expect("layer")
            .has_blocking_overlay()
    );

    // Click in the top-left corner — well inside the window-sized
    // backdrop but outside the centered modal content. The unified
    // spatial index resolves this hit to the modal's `BarrierElement`,
    // whose press-release state machine drives the dismiss request.
    let press_event = InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    };
    let release_event = InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    };

    // `handle_input` already drains dismiss requests, so the on_dismiss
    // callback fires as a side effect of the release event.
    container.handle_input(press_event);
    container.handle_input(release_event);

    assert!(dismissed.load(Ordering::SeqCst));
    assert!(container.overlay_layer().expect("layer").is_empty());
}

#[test]
fn awaiting_layout_release_cancels_backdrop_press_without_dismissal() {
    let (handle, tx) = test_runtime_and_channel();
    let dismissed = Arc::new(AtomicBool::new(false));
    let factory_dismissed = Arc::clone(&dismissed);
    let view_factory: ViewFactory = Box::new(move || {
        let dismissed = Arc::clone(&factory_dismissed);
        Box::new(
            Empty
                .with_modal(true, || Empty)
                .dismiss_on_backdrop(true)
                .on_dismiss(move || dismissed.store(true, Ordering::SeqCst)),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    let backdrop_event = |pressed| InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    };
    container.handle_input(backdrop_event(true));

    // Unrestricted layer access represents a possible topology mutation and
    // enters AwaitingLayout even when this fixture does not mutate the layer.
    {
        let _layer = container.overlay_layer_mut().expect("layer");
    }
    container.handle_input(backdrop_event(false));
    assert!(
        !dismissed.load(Ordering::SeqCst),
        "a release in the positional safe-miss epoch must not dismiss",
    );

    container.layout();
    container.handle_input(backdrop_event(false));
    assert!(
        !dismissed.load(Ordering::SeqCst),
        "the safe-missed release must cancel the old barrier press flag",
    );

    container.handle_input(backdrop_event(true));
    container.handle_input(backdrop_event(false));
    assert!(
        dismissed.load(Ordering::SeqCst),
        "a fresh authoritative backdrop click must still dismiss",
    );
}

#[test]
fn test_modal_dismisses_in_one_click_even_if_rebuild_happens_between_press_and_release() {
    // Regression: a rebuild between backdrop press and release must update
    // barrier config in place. Replacing the mounted BarrierElement would
    // erase its press state and effectively eat the first click.
    use crate::state::Observable;
    let (handle, tx) = test_runtime_and_channel();
    let modal_open = Observable::new(true);
    // Extra watched observable that we mutate between the press and
    // the release; mutation marks the factory dirty and forces a
    // rebuild, which used to reset the barrier mid-click.
    let unrelated = Observable::new(0u32);
    let dismissed = Arc::new(AtomicBool::new(false));

    let view_factory: ViewFactory = Box::new({
        let modal_open = modal_open.clone();
        let unrelated = unrelated.clone();
        let dismissed = Arc::clone(&dismissed);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let is_open = ctx.read(&modal_open);
                    let _ = ctx.read(&unrelated);
                    let dismiss_flag = Arc::clone(&dismissed);
                    let modal_open_for_dismiss = modal_open.clone();
                    Box::new(
                        Empty
                            .with_modal(is_open, || {
                                VStack::new((TextView::new("Hi"),))
                                    .padding(14.0)
                                    .frame_width(360.0)
                                    .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                            })
                            .on_dismiss(move || {
                                dismiss_flag.store(true, Ordering::SeqCst);
                                modal_open_for_dismiss.set(false);
                            }),
                    )
                })
            }))
        }
    });

    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    assert!(
        container
            .overlay_layer()
            .expect("layer")
            .has_blocking_overlay()
    );

    // Press on the backdrop.
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    // Mid-click rebuild trigger: an unrelated reactive write.
    unrelated.set(1);
    container.rebuild();
    container.layout();

    // Release on the backdrop.
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    assert!(
        dismissed.load(Ordering::SeqCst),
        "AUDIT: a rebuild between press and release must not eat the click — \
         barrier press flags must survive `update_overlay -> sync_barrier`"
    );
}

#[test]
fn test_modal_opened_via_button_click_dismisses_on_first_backdrop_click() {
    // Reproduces the user-reported "click twice to dismiss" symptom: open
    // a modal by clicking a button, then click the backdrop. With the
    // production rebuild path reaches `update_overlay -> sync_barrier`;
    // the old replacement behavior blew away the press/release state
    // machine if a rebuild raced the click.
    use crate::state::Observable;
    let (handle, tx) = test_runtime_and_channel();
    let modal_open = Observable::new(false);
    let dismissed = Arc::new(AtomicBool::new(false));

    let view_factory: ViewFactory = Box::new({
        let modal_open = modal_open.clone();
        let dismissed = Arc::clone(&dismissed);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let is_open = ctx.read(&modal_open);
                    let dismiss_flag = Arc::clone(&dismissed);
                    let modal_open_for_button = modal_open.clone();
                    let modal_open_for_dismiss = modal_open.clone();
                    Box::new(
                        Button::text("Open")
                            .on_click(move || modal_open_for_button.set(true))
                            .with_modal(is_open, || {
                                VStack::new((TextView::new("Hi"),))
                                    .padding(14.0)
                                    .frame_width(360.0)
                                    .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                            })
                            .on_dismiss(move || {
                                dismiss_flag.store(true, Ordering::SeqCst);
                                modal_open_for_dismiss.set(false);
                            }),
                    )
                })
            }))
        }
    });

    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    // Step 1: open the modal by clicking the button.
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 40.0,
        y: 20.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 40.0,
        y: 20.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    // Drive the rebuild that the button's `on_click` triggered.
    container.rebuild();
    container.layout();
    assert!(
        container
            .overlay_layer()
            .expect("layer")
            .has_blocking_overlay(),
        "modal must be visible after the button click rebuild"
    );

    // Step 2: a single press+release on the backdrop (top-left corner is
    // outside the centered modal content). This must dismiss in ONE
    // click sequence — that is the user's reported regression.
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    assert!(
        dismissed.load(Ordering::SeqCst),
        "AUDIT: a single backdrop click must dismiss a freshly-opened modal"
    );
}

#[test]
fn test_blocking_modal_with_text_field_auto_focuses_first_field_on_show() {
    let (handle, tx) = test_runtime_and_channel();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let view_factory: ViewFactory = Box::new({
        let value_binding = Arc::clone(&value_binding);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, String::new);
                    *value_binding.lock() = Some(value.clone());
                    let value_for_modal = value.clone();
                    Box::new(Empty.with_modal(true, move || {
                        VStack::new((
                            TextField::new(value_for_modal.clone()).placeholder("Email"),
                            Button::text("Submit"),
                        ))
                        .padding(14.0)
                        .frame_width(360.0)
                        .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                    }))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    // The first focusable element inside the modal is the TextField.
    // Auto-focus must fire on show (during `sync_declarative_overlays`)
    // so the user can type immediately after the modal appears,
    // matching HTML <dialog>.showModal() and SwiftUI sheet behaviour.
    container.rebuild();
    container.layout();
    let focused = container.focus_manager().focused();
    assert!(
        focused.is_some(),
        "auto-focus must focus the first focusable element on modal show"
    );
}

#[test]
fn test_blocking_modal_with_no_focusable_content_leaves_focus_alone() {
    // A purely presentational modal (no focusable children) must not
    // crash and must leave any prior focus alone. The barrier's
    // ScopeRoot still traps Tab, so leaving the prior focused element
    // alone is safe — the user just can't interact with it via
    // keyboard while the modal is up.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Empty.with_modal(true, || {
            VStack::new((TextView::new("Notice"),))
                .padding(14.0)
                .frame_width(360.0)
                .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    container.rebuild();
    container.layout();
    assert!(
        container.focus_manager().focused().is_none(),
        "modal with no focusable content must not synthesize focus on a non-existent element"
    );
}

#[test]
fn test_modal_show_then_dismiss_restores_prior_focus() {
    // A button outside the modal is the "opener". When the modal opens
    // (via clicking the button), focus moves to the button. When the
    // modal dismisses, focus must restore to that button — exactly
    // matching HTML <dialog> and SwiftUI sheet conventions.
    use crate::state::Observable;
    let (handle, tx) = test_runtime_and_channel();
    let modal_open = Observable::new(false);
    let view_factory: ViewFactory = Box::new({
        let modal_open = modal_open.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let is_open = ctx.read(&modal_open);
                    let modal_open_for_button = modal_open.clone();
                    let modal_open_for_dismiss = modal_open.clone();
                    Box::new(
                        Button::text("Open")
                            .on_click(move || modal_open_for_button.set(true))
                            .with_modal(is_open, || {
                                VStack::new((TextView::new("Hi"),))
                                    .padding(14.0)
                                    .frame_width(360.0)
                                    .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                            })
                            .on_dismiss(move || modal_open_for_dismiss.set(false)),
                    )
                })
            }))
        }
    });

    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    // Click the button → focuses the button + opens the modal.
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 40.0,
        y: 20.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 40.0,
        y: 20.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    let opener_id = container
        .focus_manager()
        .focused()
        .map(|t| t.element_id)
        .expect("button should be focused after the click that opened the modal");

    container.rebuild();
    container.layout();
    assert!(
        container
            .overlay_layer()
            .expect("layer")
            .has_blocking_overlay()
    );

    // Dismiss via Esc.
    container.handle_input(escape_press_event());
    container.rebuild();
    container.layout();

    let restored = container.focus_manager().focused().map(|t| t.element_id);
    assert_eq!(
        restored,
        Some(opener_id),
        "focus must restore to the opener after the modal dismisses"
    );
}

#[test]
fn test_modal_dismiss_clears_focus_when_no_prior_focus_was_set() {
    // The pre-modal snapshot is empty (nothing was focused) — dismiss
    // must clear any focus the modal grabbed (e.g. via auto-focus once
    // gap 5 lands) rather than leave a dangling reference into the
    // about-to-unmount modal subtree.
    let (handle, tx) = test_runtime_and_channel();
    let dismissed = Arc::new(AtomicBool::new(false));
    let view_factory: ViewFactory = Box::new({
        let dismissed = Arc::clone(&dismissed);
        move || {
            Box::new(
                Empty
                    .with_modal(true, || {
                        VStack::new((TextView::new("Hi"),))
                            .padding(14.0)
                            .frame_width(360.0)
                            .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                    })
                    .on_dismiss({
                        let dismissed = Arc::clone(&dismissed);
                        move || {
                            dismissed.store(true, Ordering::SeqCst);
                        }
                    }),
            )
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    // No clicks before dismissal — pre-modal focus snapshot is None.
    container.handle_input(escape_press_event());
    container.rebuild();
    container.layout();

    assert!(dismissed.load(Ordering::SeqCst));
    assert!(
        container.focus_manager().focused().is_none(),
        "an empty pre-modal snapshot must leave focus cleared on dismiss"
    );
}

fn escape_press_event() -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::Escape),
            physical_key: PhysicalKey::Code(PhysicalKeyCode::Escape),
            modifiers: Modifiers::empty(),
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    }
}

#[test]
fn test_escape_dismisses_topmost_blocking_modal_and_runs_on_dismiss() {
    let (handle, tx) = test_runtime_and_channel();
    let dismissed = Arc::new(AtomicBool::new(false));
    let view_factory: ViewFactory = Box::new({
        let dismissed = Arc::clone(&dismissed);
        move || {
            Box::new(
                Empty
                    .with_modal(true, || {
                        VStack::new((TextView::new("Hi"),))
                            .padding(14.0)
                            .frame_width(360.0)
                            .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                    })
                    .on_dismiss({
                        let dismissed = Arc::clone(&dismissed);
                        move || {
                            dismissed.store(true, Ordering::SeqCst);
                        }
                    }),
            )
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    container.handle_input(escape_press_event());

    assert!(
        dismissed.load(Ordering::SeqCst),
        "Esc must dismiss the topmost blocking modal"
    );
}

#[test]
fn test_escape_dismisses_topmost_non_blocking_popup_and_runs_on_dismiss() {
    let (handle, tx) = test_runtime_and_channel();
    let dismissed = Arc::new(AtomicBool::new(false));
    let view_factory: ViewFactory = Box::new({
        let dismissed = Arc::clone(&dismissed);
        move || {
            Box::new(
                TextView::new("Search")
                    .frame_size(120.0, 30.0)
                    .with_popup(true, || TextView::new("AAPL").frame_size(160.0, 32.0))
                    .on_dismiss({
                        let dismissed = Arc::clone(&dismissed);
                        move || dismissed.store(true, Ordering::SeqCst)
                    }),
            )
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    container.handle_input(escape_press_event());

    assert!(
        dismissed.load(Ordering::SeqCst),
        "Esc must dismiss the topmost non-blocking popup"
    );
}

#[test]
fn escape_targets_topmost_route_across_barrier_policies() {
    let (handle, tx) = test_runtime_and_channel();
    let modal_dismissed = Arc::new(AtomicBool::new(false));
    let popup_dismissed = Arc::new(AtomicBool::new(false));
    let view_factory: ViewFactory = Box::new({
        let modal_dismissed = Arc::clone(&modal_dismissed);
        let popup_dismissed = Arc::clone(&popup_dismissed);
        move || {
            let modal_dismissed = Arc::clone(&modal_dismissed);
            let popup_dismissed = Arc::clone(&popup_dismissed);
            Box::new(Empty.overlay_stack(move |stack| {
                let modal_dismissed = Arc::clone(&modal_dismissed);
                stack.push(
                    1,
                    crate::overlay::OverlayRoute::modal(Arc::new(|| Box::new(Empty)))
                        .on_pop(move || modal_dismissed.store(true, Ordering::SeqCst)),
                );
                let popup_dismissed = Arc::clone(&popup_dismissed);
                stack.push(
                    2,
                    crate::overlay::OverlayRoute::popup(
                        Rect::from_xywh(20.0, 20.0, 80.0, 30.0),
                        crate::overlay::Placement::BottomStart,
                        Arc::new(|| Box::new(Empty.frame_size(100.0, 40.0))),
                    )
                    .on_pop(move || popup_dismissed.store(true, Ordering::SeqCst)),
                );
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    let entries = container.overlay_layer().expect("layer").entries();
    assert!(matches!(entries[0].kind, OverlayKind::Modal));
    assert!(matches!(entries[1].kind, OverlayKind::Popup { .. }));
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    container.handle_input(escape_press_event());

    assert!(
        popup_dismissed.load(Ordering::SeqCst),
        "Esc must dismiss the topmost route even when a lower route has a blocking barrier",
    );
    assert!(
        !modal_dismissed.load(Ordering::SeqCst),
        "Esc must not punch through the top popup to a lower modal",
    );
}

#[test]
fn escape_opt_out_on_top_route_protects_every_lower_route() {
    let (handle, tx) = test_runtime_and_channel();
    let modal_dismissed = Arc::new(AtomicBool::new(false));
    let popup_dismissed = Arc::new(AtomicBool::new(false));
    let view_factory: ViewFactory = Box::new({
        let modal_dismissed = Arc::clone(&modal_dismissed);
        let popup_dismissed = Arc::clone(&popup_dismissed);
        move || {
            let modal_dismissed = Arc::clone(&modal_dismissed);
            let popup_dismissed = Arc::clone(&popup_dismissed);
            Box::new(Empty.overlay_stack(move |stack| {
                let modal_dismissed = Arc::clone(&modal_dismissed);
                stack.push(
                    1,
                    crate::overlay::OverlayRoute::modal(Arc::new(|| Box::new(Empty)))
                        .on_pop(move || modal_dismissed.store(true, Ordering::SeqCst)),
                );
                let popup_dismissed = Arc::clone(&popup_dismissed);
                stack.push(
                    2,
                    crate::overlay::OverlayRoute::popup(
                        Rect::from_xywh(20.0, 20.0, 80.0, 30.0),
                        crate::overlay::Placement::BottomStart,
                        Arc::new(|| Box::new(Empty.frame_size(100.0, 40.0))),
                    )
                    .dismiss_on_escape(false)
                    .on_pop(move || popup_dismissed.store(true, Ordering::SeqCst)),
                );
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    container.handle_input(escape_press_event());

    assert!(!popup_dismissed.load(Ordering::SeqCst));
    assert!(
        !modal_dismissed.load(Ordering::SeqCst),
        "a top route that opts out of Esc dismissal must prevent punch-through to lower routes",
    );
}

#[test]
fn test_escape_with_no_blocking_modal_routes_normally() {
    // No active modal — Esc must NOT be silently consumed; it should
    // fall through to focused-element keyboard routing. With nothing
    // focused the routed result is `Ignored`, so the event reports as
    // unhandled.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Empty));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    let handled = container.handle_input(escape_press_event());
    assert!(!handled);
}

#[test]
fn test_escape_does_not_dismiss_when_dismiss_on_escape_disabled() {
    let (handle, tx) = test_runtime_and_channel();
    let dismissed = Arc::new(AtomicBool::new(false));
    let view_factory: ViewFactory = Box::new({
        let dismissed = Arc::clone(&dismissed);
        move || {
            Box::new(
                Empty
                    .with_modal(true, || {
                        VStack::new((TextView::new("Hi"),))
                            .padding(14.0)
                            .frame_width(360.0)
                            .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                    })
                    .dismiss_on_escape(false)
                    .on_dismiss({
                        let dismissed = Arc::clone(&dismissed);
                        move || {
                            dismissed.store(true, Ordering::SeqCst);
                        }
                    }),
            )
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    container.handle_input(escape_press_event());

    assert!(
        !dismissed.load(Ordering::SeqCst),
        ".dismiss_on_escape(false) must opt the modal out of Esc dismissal"
    );
    assert!(
        container
            .overlay_layer()
            .expect("layer")
            .has_blocking_overlay()
    );
}

#[test]
fn test_press_on_backdrop_then_release_on_content_does_not_dismiss() {
    // Models the documented `BarrierElement::cancel_press` invariant in
    // `overlay/PROPAGATION.md`. Without the fix in
    // `cancel_modal_barrier_press_for_path`, the press flag set during a
    // press-on-backdrop persists across a drag-into-content release —
    // and the *next* press-on-content + release-on-backdrop combo would
    // mis-fire dismiss because the stale flag survived.
    let (handle, tx) = test_runtime_and_channel();
    let dismissed = Arc::new(AtomicBool::new(false));
    let view_factory: ViewFactory = Box::new({
        let dismissed = Arc::clone(&dismissed);
        move || {
            Box::new(
                Empty
                    .with_modal(true, || {
                        VStack::new((TextView::new("Hi"),))
                            .padding(14.0)
                            .frame_width(360.0)
                            .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                    })
                    .on_dismiss({
                        let dismissed = Arc::clone(&dismissed);
                        move || {
                            dismissed.store(true, Ordering::SeqCst);
                        }
                    }),
            )
        }
    });

    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    // Step 1: press on the backdrop — barrier records `press_started`.
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    // Step 2: now press on the modal *content*. This second press would
    // be treated by the barrier as still "pressed" without the cancel
    // wiring, leaving the flag set forever. The router must clear the
    // barrier's flag before the content press lands.
    let content_bounds = container.overlay_layer().expect("layer").entries()[0]
        .bounds
        .expect("overlay laid out");
    let content_x = content_bounds.origin.x + 30.0;
    let content_y = content_bounds.origin.y + 25.0;
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: content_x,
        y: content_y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: content_x,
        y: content_y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    // Step 3: release on the backdrop. With the cancel in place the
    // barrier sees the release without a preceding press it owns, so
    // dismiss is NOT requested. Without the cancel the stale flag from
    // step 1 would still be set and this release would mis-fire.
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    assert!(
        !dismissed.load(Ordering::SeqCst),
        "press on content must clear the barrier's stale press flag"
    );
    assert!(
        container
            .overlay_layer()
            .expect("layer")
            .has_blocking_overlay(),
        "modal must still be visible"
    );
}

#[test]
fn test_modal_dismiss_retains_overlay_until_animated_opacity_and_barrier_both_settle() {
    // Production modals (e.g. the sign-in modal in `src/main.rs`) wrap
    // their content in `.animated_opacity(...)`. Dismiss must keep the
    // overlay entry mounted until BOTH the content's fade-out and the
    // barrier's exit transition settle, otherwise the scrim either
    // hangs around with no content or snaps off before the content has
    // faded — both of which produce the user-reported "click did
    // nothing" feel.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Empty.with_modal(true, move || {
            VStack::new((TextView::new("Hi"),))
                .padding(14.0)
                .frame_width(360.0)
                .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b)))
                .animated_opacity(
                    1.0,
                    crate::animation::AnimationSpec::tween(
                        std::time::Duration::from_millis(160),
                        crate::animation::Curve::EaseOut,
                    ),
                )
                .initial_opacity(0.0)
        }))
    });

    let start = std::time::Instant::now();
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.set_animation_time(start);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    // Prime the binding's frame clock at `start`. The exit controllers
    // registered by `barrier.begin_exit` (inside `handle_input(release)`
    // below) anchor their epoch lazily to the first frame that fires
    // them — the explicit anchor pump after the dismiss below — so the
    // 220 ms completion budget below is measured from `start`.
    container.scheduler().clone().handle_begin_frame(start);
    container.scheduler().handle_post_frame_callbacks();
    assert_eq!(container.overlay_layer().expect("layer").len(), 1);

    // Backdrop click: press + release both on the scrim.
    let press = InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    };
    let release = InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 10.0,
        y: 10.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    };
    container.handle_input(press);
    container.handle_input(release);

    // Entry remains mounted in `exiting` state — the content is fading
    // and the barrier is fading on the same transaction.
    let layer = container.overlay_layer().expect("layer");
    assert_eq!(layer.len(), 1, "entry must persist during exit transition");
    assert!(
        layer.entries()[0].exiting,
        "entry must be marked exiting after dismiss"
    );

    // Advance the clock past the longer of the two animations
    // (`AnimatedOpacity` uses 160 ms; `BarrierElement::begin_exit` uses
    // the default 180 ms). Each frame must pair `handle_begin_frame` /
    // `handle_post_frame_callbacks` on the scheduler so push-based controllers tick.
    // `prune_completed_removals` is driven by `layout()` and must hold
    // the entry until both halves settle.
    let pump_at = |container: &mut ViewContainer, t: std::time::Instant| {
        container.set_animation_time(t);
        container.scheduler().clone().handle_begin_frame(t);
        container.layout();
        container.scheduler().handle_post_frame_callbacks();
    };

    // Anchor frame: both exit tickers anchor their epoch to the first
    // frame that fires them (lazy epoch), reporting elapsed 0 here, so
    // the fades run on the `start`-based timeline the pumps below assume.
    pump_at(&mut container, start);
    pump_at(&mut container, start + std::time::Duration::from_millis(80));
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "mid-flight: neither fade is done; entry still mounted"
    );

    pump_at(
        &mut container,
        start + std::time::Duration::from_millis(165),
    );
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "content fade is done at 160ms but barrier still has 15+ ms left"
    );

    pump_at(
        &mut container,
        start + std::time::Duration::from_millis(220),
    );
    assert!(
        container.overlay_layer().expect("layer").is_empty(),
        "after both halves complete, the layer prunes the entry"
    );
}

#[test]
fn test_hover_hit_testing_works_with_hidden_modal_wrapper() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            RectView::new()
                .size(200.0, 120.0)
                .with_modal(false, || Empty),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    let moved = InputEvent::MouseMoved {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp::now(),
    };
    let _ = container.handle_input(moved);

    assert!(
        container.interaction_state().hovered().is_some(),
        "Expected hovered element under cursor when modal is hidden"
    );
}
