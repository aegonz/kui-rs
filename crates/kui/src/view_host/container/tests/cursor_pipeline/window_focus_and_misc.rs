//! Window-focus revalidation + dirty-walk skipping + scroll invalidation.

use super::support::*;

#[test]
fn window_focus_gained_invalidates_stale_cursor_target() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(
                    TextField::new(value.clone())
                        .placeholder("Email")
                        .frame_size(200.0, 34.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(20.0, 17.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Text,
    );
    assert!(container.interaction_state().hovered().is_some());
    container
        .interaction_state_mut()
        .acknowledge_cursor_change();

    assert!(container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    }));

    assert!(container.interaction_state().cursor_position().is_none());
    assert!(container.interaction_state().hovered().is_none());
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Default,
        "native focus re-entry without a fresh MouseMoved must not preserve a stale text cursor",
    );
    assert!(
        container.interaction_state().cursor_changed(),
        "WindowTask should reapply the default cursor after native focus re-entry",
    );
}

#[test]
fn window_focus_gained_reapplies_default_cursor_without_stale_target() {
    let mut container = test_container();
    container
        .interaction_state_mut()
        .acknowledge_cursor_change();

    assert!(!container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    }));

    assert!(container.interaction_state().cursor_position().is_none());
    assert!(container.interaction_state().hovered().is_none());
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Default,
    );
    assert!(
        container.interaction_state().cursor_changed(),
        "native focus re-entry should force host cursor application even when logical state is already default",
    );
}

#[test]
fn disabled_text_field_resolves_to_not_allowed_cursor() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(
                    TextField::new(value.clone())
                        .disabled(true)
                        .frame_size(200.0, 34.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(20.0, 17.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::NotAllowed,
    );
}

#[test]
fn secure_text_field_pointer_cursor_over_reveal_toggle_in_main_tree() {
    let (handle, tx) = test_runtime_and_channel();
    let value = Arc::new(parking_lot::Mutex::new(String::new()));
    let value_factory = value.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let _ = &value_factory;
                let v = ctx.state(0, String::new);
                Box::new(
                    TextField::new(v.clone())
                        .secure(true)
                        .frame_size(200.0, 34.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    // The reveal toggle sits ~22px wide just inside the right padding
    // (so for a 200×34 field with padding.right=8, the toggle covers
    // x∈[170, 192]). Aim for the centre of that window.
    container.handle_input(moved(181.0, 17.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Pointer,
        "the eye-icon reveal toggle is a pointer affordance, not text",
    );
}

/// Regression: a parent reactive scope that subscribes to a focus state must be
/// able to rebuild without losing focus on the focused descendant.
///
/// This is the SwiftUI `@FocusState` / React `useState` invariant: the
/// surrounding view re-renders when state changes, but the focused
/// element's id is preserved across the in-place reconcile, so focus
/// survives.
///
/// Mirrors the client-app rename-tab scenario:
///
/// 1. Initial state: a non-focusable view (HStack with text, analogous
///    to a tab label).
/// 2. State change: replace it with an auto-focused TextField (analogous
///    to entering rename mode). Tree mutates; focus is acquired.
/// 3. The acquired focus dirties the narrow reactive scope through an
///    explicit tracked read; a second benign rebuild runs.
/// 4. Focus must survive the second rebuild and keystrokes must still
///    land in the field.
#[test]
fn focus_survives_in_place_parent_rebuild() {
    let (handle, tx) = test_runtime_and_channel();
    let value_capture: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let editing_capture: Arc<parking_lot::Mutex<Option<Binding<bool>>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let view_factory: ViewFactory = Box::new({
        let value_capture = value_capture.clone();
        let editing_capture = editing_capture.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.state(0, String::new);
                    let editing = ctx.state(1, || false);
                    let focus = ctx.focus(2);
                    // The scope depends explicitly on focus so framework
                    // `set_focused(true)` invalidates this boundary without
                    // forcing root reconciliation.
                    let _focus_is_active = ctx.read(&focus);
                    *value_capture.lock() = Some(value.clone());
                    *editing_capture.lock() = Some(editing.clone());

                    let editing_now = ctx.read(&editing).unwrap_or(false);
                    // Mirror client-app's tab strip: a list of siblings where
                    // exactly one becomes a TextField when editing. The other
                    // siblings stay as HStacks across the rebuild.
                    let edited_child: Box<dyn AnyView> = if editing_now {
                        Box::new(
                            TextField::new(value.clone())
                                .focus_state(focus.clone())
                                .auto_focus(true)
                                .frame_size(200.0, 34.0),
                        )
                    } else {
                        Box::new(HStack::new((TextView::new("label-edited"),)))
                    };
                    let sibling_a: Box<dyn AnyView> =
                        Box::new(HStack::new((TextView::new("sibling-a"),)));
                    let sibling_b: Box<dyn AnyView> =
                        Box::new(HStack::new((TextView::new("sibling-b"),)));
                    Box::new(HStack::new((
                        DynView::new(sibling_a),
                        DynView::new(edited_child),
                        DynView::new(sibling_b),
                    )))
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

    // Phase 1: enter "rename mode" — the tree mutates from HStack to
    // TextField (mount), and the layout pass auto-focuses the field.
    editing_capture
        .lock()
        .as_ref()
        .expect("editing binding captured")
        .set(true);
    container.rebuild();
    container.layout();
    let focused_after_mount = container
        .focused_element()
        .expect("auto_focus should focus the freshly-mounted TextField");

    // Phase 2: the framework's set_focused(true) dirtied the narrow
    // reactive scope through its explicit focus read. A subsequent rebuild
    // + layout must not drop focus.
    let _ = container.rebuild();
    container.layout();

    let focused_after_rebuild = container.focused_element().expect(
        "focus must survive the post-focus rebuild triggered by \
         set_focused() dirtying the subscribed reactive scope",
    );
    assert_eq!(
        focused_after_mount.element_id, focused_after_rebuild.element_id,
        "focused element id must be preserved across the post-focus rebuild",
    );

    // Final proof: keystrokes still land in the field.
    container.handle_input(keyboard_text_event("x"));
    let _ = container.rebuild();
    container.layout();
    let typed = value_capture
        .lock()
        .as_ref()
        .expect("value binding captured")
        .unwrap_get();
    assert_eq!(
        typed, "x",
        "keyboard input must reach the still-focused field"
    );
}

// ====================================================================
// Cursor invalidation token regression tests
// ====================================================================

#[derive(Clone)]
struct CountingCursorView {
    id: ElementId,
    style: CursorStyle,
    calls: Arc<AtomicUsize>,
}

struct CountingCursorElement {
    id: ElementId,
    style: CursorStyle,
    calls: Arc<AtomicUsize>,
}

impl View for CountingCursorView {
    type Element = CountingCursorElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        CountingCursorElement {
            id: self.id,
            style: self.style,
            calls: self.calls.clone(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for CountingCursorElement {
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

    fn cursor_style_at(&self, _local_pos: Point, _bounds: Rect) -> Option<CursorStyle> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Some(self.style)
    }
}

#[test]
fn per_move_walk_skipped_when_position_unchanged() {
    let id = ElementId::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_view = calls.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(CountingCursorView {
            id,
            style: CursorStyle::Crosshair,
            calls: calls_for_view.clone(),
        })
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    let baseline = calls.load(Ordering::Relaxed);

    container.handle_input(moved(20.0, 20.0));
    let after_first = calls.load(Ordering::Relaxed);
    assert!(
        after_first > baseline,
        "first MouseMoved must walk the cursor path",
    );

    container.handle_input(moved(20.0, 20.0));
    container.handle_input(moved(20.0, 20.0));
    let after_repeats = calls.load(Ordering::Relaxed);
    assert_eq!(
        after_repeats, after_first,
        "repeated MouseMoved at the same position must skip the walk",
    );

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Crosshair,
    );
}

#[test]
fn per_move_walk_runs_when_dirty_even_at_same_position() {
    let id = ElementId::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_view = calls.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(CountingCursorView {
            id,
            style: CursorStyle::Crosshair,
            calls: calls_for_view.clone(),
        })
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(20.0, 20.0));
    let after_first = calls.load(Ordering::Relaxed);

    container.interaction_state_mut().invalidate_cursor();
    container.handle_input(moved(20.0, 20.0));
    let after_dirty = calls.load(Ordering::Relaxed);

    assert!(
        after_dirty > after_first,
        "invalidate_cursor must force the walk even at an unchanged position",
    );
}

#[test]
fn capture_release_marks_cursor_dirty_for_next_move() {
    let id = ElementId::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_view = calls.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(CountingCursorView {
            id,
            style: CursorStyle::Crosshair,
            calls: calls_for_view.clone(),
        })
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(30.0, 20.0));
    let before = calls.load(Ordering::Relaxed);

    // Simulate capture begin (priority changes from hover → capture).
    container.interaction_state_mut().request_capture(id);
    assert!(
        container.interaction_state_mut().take_cursor_dirty(),
        "request_capture must invalidate cursor before next paint",
    );
    // Restore the dirty flag (test consumed it above only to assert).
    container.interaction_state_mut().invalidate_cursor();

    // Capture release without pointer movement: the priority returns
    // to hover, so the cursor must re-walk on the next move at the
    // same position.
    container.interaction_state_mut().release_capture();
    container.handle_input(moved(30.0, 20.0));
    let after = calls.load(Ordering::Relaxed);

    assert!(
        after > before,
        "release_capture must force a fresh walk for the same position",
    );
}

#[test]
fn cursor_invalidates_on_scroll_under_stationary_pointer() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(VStack::new((
                RectView::new()
                    .fill(Color::RED)
                    .size(120.0, 60.0)
                    .cursor(CursorStyle::Crosshair),
                RectView::new()
                    .fill(Color::GREEN)
                    .size(120.0, 60.0)
                    .cursor(CursorStyle::Move),
            )))
            .frame_size(120.0, 60.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();

    // Hover the first item at (50, 30); cursor must resolve to Crosshair.
    container.handle_input(moved(50.0, 30.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Crosshair,
        "first item should drive Crosshair before any scroll",
    );

    // Scroll the content up by 60px, pinning the second item at viewport
    // y∈[0, 60]. The pointer remains at (50, 30) — no MouseMoved fires.
    container.handle_pointer_signal_input(PointerSignalEvent::Scroll {
        delta: crate::input::ScrollDelta::Pixels { x: 0.0, y: -60.0 },
        x: 50.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Move,
        "scrolling new content under a stationary pointer must update the cursor",
    );
}

impl EventHandler for CapturingCursorElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::MouseButton { pressed: true, .. } => {
                EventOutcome::capture_current(&EventContext::test_default())
            }
            InputEvent::MouseButton { pressed: false, .. } => EventOutcome::release(),
            _ => EventOutcome::ignored(),
        }
    }
}
