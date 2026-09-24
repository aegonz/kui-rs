//! End-of-interaction obligations on gesture-claimed releases (audit
//! C-007).
//!
//! `route_event_inner` suppresses raw pointer routing when a gesture is
//! recognized and handled. That suppression must cover ROUTING only —
//! the obligations the raw release path owns still have to run:
//!
//! - an active [`PointerSession`](crate::interaction::PointerSession)
//!   for the released pointer ends on that release, and
//! - held pointer capture auto-releases on button-up (DOM parity:
//!   pointer capture is released on pointerup regardless of listener
//!   outcomes),
//!
//! even when an ancestor's `on_gesture` consumed the Tap. The shipped
//! topology that trips this on ordinary clicks is
//! `Checkbox::with_label` / `Switch::with_label`: the session-starting
//! control sits inside a `Clickable` whose Tap handler owns the toggle,
//! so before the fix every box click leaked the session + capture and
//! the leaked capture ate the next press on any other control.
//!
//! Also covered: capture/release requests carried by GESTURE outcomes
//! (`EventOutcome::capture_current` from `Pressable::on_gesture`) are
//! applied — they used to be dropped on the floor because only the raw
//! pointer path ran `apply_capture_request`.

use super::*;
use crate::composites::RadioButton;
use crate::gesture::PointerId;
use crate::interaction::{ElementId, PointerSession, SessionCtx, SessionEndReason, SessionHandler};

fn mouse_press(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

fn mouse_release(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

/// Press + release at `(x, y)` with timestamps pushed `offset` past
/// real "now", so successive clicks in one test land OUTSIDE the
/// recognizer's 300 ms multi-tap window. Without the spacing the second
/// click's Tap reports `count == 2` and `Clickable` swallows it (audit
/// C-012, a separate cluster) — this suite pins the session/capture
/// obligations, not the multi-tap swallow.
fn click_at_time_offset(container: &mut ViewContainer, x: f32, y: f32, offset: Duration) {
    for pressed in [true, false] {
        let mut timestamp = EventTimestamp::now();
        timestamp.instant += offset;
        container.handle_input(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed,
            x,
            y,
            modifiers: crate::input::Modifiers::default(),
            timestamp,
        });
    }
}

/// Window-space centre of the first accessibility node with `role`.
///
/// The a11y tree carries absolute bounds for every element-backed node,
/// so this resolves control positions without hard-coding the internal
/// layout of composed views (`with_label`'s HStack spacing etc.).
fn center_of_role(container: &mut ViewContainer, role: accesskit::Role) -> Point {
    let update = container.accessibility_tree_update();
    let bounds = update
        .nodes
        .iter()
        .find_map(|(_, node)| (node.role() == role).then(|| node.bounds()))
        .flatten()
        .unwrap_or_else(|| panic!("no accessibility node with role {role:?} carries bounds"));
    Point::new(
        ((bounds.x0 + bounds.x1) / 2.0) as f32,
        ((bounds.y0 + bounds.y1) / 2.0) as f32,
    )
}

/// Mounted controls whose release-style action is intentionally observable
/// outside the element. This lets lifecycle tests exercise the production
/// event path and then distinguish cleanup from an accidental commit.
struct ControlSessionRig {
    container: ViewContainer,
    button_clicks: Arc<AtomicUsize>,
    checked: Arc<parking_lot::Mutex<Option<Binding<bool>>>>,
    selection: Arc<parking_lot::Mutex<Option<Binding<u8>>>>,
    is_on: Arc<parking_lot::Mutex<Option<Binding<bool>>>>,
    centers: [Point; 4],
}

impl ControlSessionRig {
    fn new() -> Self {
        let button_clicks = Arc::new(AtomicUsize::new(0));
        let checked: Arc<parking_lot::Mutex<Option<Binding<bool>>>> =
            Arc::new(parking_lot::Mutex::new(None));
        let selection: Arc<parking_lot::Mutex<Option<Binding<u8>>>> =
            Arc::new(parking_lot::Mutex::new(None));
        let is_on: Arc<parking_lot::Mutex<Option<Binding<bool>>>> =
            Arc::new(parking_lot::Mutex::new(None));

        let (handle, tx) = test_runtime_and_channel();
        let view_factory: ViewFactory = Box::new({
            let button_clicks = Arc::clone(&button_clicks);
            let checked = Arc::clone(&checked);
            let selection = Arc::clone(&selection);
            let is_on = Arc::clone(&is_on);
            move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        let checked_binding = ctx.state(0, || false);
                        let selection_binding = ctx.state(1, || 0_u8);
                        let is_on_binding = ctx.state(2, || false);
                        *checked.lock() = Some(checked_binding.clone());
                        *selection.lock() = Some(selection_binding.clone());
                        *is_on.lock() = Some(is_on_binding.clone());

                        let button_clicks = Arc::clone(&button_clicks);
                        Box::new(VStack::new((
                            Button::text("Action").on_click(move || {
                                button_clicks.fetch_add(1, Ordering::SeqCst);
                            }),
                            Checkbox::new(checked_binding).accessibility_label("Checked"),
                            RadioButton::new(selection_binding, 1_u8)
                                .accessibility_label("Selected"),
                            Switch::new(is_on_binding).accessibility_label("Enabled"),
                        )))
                    })
                }))
            }
        });
        let mut container = ViewContainer::new(view_factory, handle, tx);
        container.resize(Size::new(260.0, 180.0));
        container.rebuild();
        container.layout();

        let centers = [
            center_of_role(&mut container, accesskit::Role::Button),
            center_of_role(&mut container, accesskit::Role::CheckBox),
            center_of_role(&mut container, accesskit::Role::RadioButton),
            center_of_role(&mut container, accesskit::Role::Switch),
        ];

        Self {
            container,
            button_clicks,
            checked,
            selection,
            is_on,
            centers,
        }
    }

    fn assert_no_control_committed(&self) {
        assert_eq!(self.button_clicks.load(Ordering::SeqCst), 0);
        assert!(
            !self
                .checked
                .lock()
                .clone()
                .expect("checkbox binding")
                .unwrap_get(),
            "checkbox cleanup must not toggle",
        );
        assert_eq!(
            self.selection
                .lock()
                .clone()
                .expect("radio binding")
                .unwrap_get(),
            0,
            "radio cleanup must not select",
        );
        assert!(
            !self
                .is_on
                .lock()
                .clone()
                .expect("switch binding")
                .unwrap_get(),
            "switch cleanup must not toggle",
        );
    }

    fn refocus(&mut self) {
        self.container.handle_input(InputEvent::WindowFocusGained {
            timestamp: EventTimestamp::now(),
        });
    }

    fn blur(&mut self) {
        self.container.handle_input(InputEvent::WindowFocusLost {
            timestamp: EventTimestamp::now(),
        });
    }
}

#[derive(Debug, Default)]
struct CleanupProbeSession;

impl SessionHandler for CleanupProbeSession {
    fn on_move(&mut self, _ctx: &mut SessionCtx<'_>) {}

    fn on_end(&mut self, _ctx: &mut SessionCtx<'_>, _reason: SessionEndReason) {}
}

fn displace_active_session(container: &mut ViewContainer, origin: Point) {
    container.begin_session_request_scope(true);
    let request = container
        .session_request_writer(true)
        .expect("live test election scope");
    let requester = ElementId::new();
    let request = request.bind_to(requester);
    assert!(request.request(PointerSession::cooperative(
        PointerId::mouse_button(MouseButton::Left),
        requester,
        origin,
        Box::new(CleanupProbeSession),
    )));
    let _ = container.finish_session_request_scope(EventTimestamp::now());
}

fn end_active_session_with_reason(
    container: &mut ViewContainer,
    cursor: Point,
    reason: SessionEndReason,
) {
    let mut session = container
        .interaction_state_mut()
        .end_session()
        .expect("mounted control session");
    let mut ctx = SessionCtx::new(cursor, session.holder).with_resolver(container);
    session.handler.on_end(&mut ctx, reason);
}

/// Window blur is a cancellation boundary, not a synthetic release. Every
/// release-committing control must clear its mounted press state without
/// invoking the user action or mutating its value.
#[test]
fn window_blur_cleans_mounted_control_sessions_without_committing() {
    let mut rig = ControlSessionRig::new();

    for index in 0..rig.centers.len() {
        rig.refocus();
        let center = rig.centers[index];
        rig.container.handle_input(mouse_press(center.x, center.y));
        assert!(
            rig.container.interaction_state().has_session(),
            "control {index} must start a pointer session",
        );

        rig.blur();

        assert!(
            !rig.container.interaction_state().has_session(),
            "blur must end control {index}'s session",
        );
        rig.assert_no_control_committed();
    }
}

/// Replacing an active session ends the old one with `ExternalCancel`. The
/// mounted control's handler must treat that displacement as cleanup-only,
/// exactly like blur, rather than as permission to commit its release action.
#[test]
fn displacement_cleans_mounted_control_sessions_without_committing() {
    let mut rig = ControlSessionRig::new();

    for index in 0..rig.centers.len() {
        rig.refocus();
        let center = rig.centers[index];
        rig.container.handle_input(mouse_press(center.x, center.y));
        assert!(
            rig.container.interaction_state().has_session(),
            "control {index} must start a pointer session",
        );

        displace_active_session(&mut rig.container, center);
        rig.assert_no_control_committed();

        // End the probe session and remove capture before testing the next
        // mounted control.
        rig.blur();
    }
}

/// The two remaining cleanup-only reasons are pinned directly against each
/// mounted control handler. A claimed release belongs to the claiming gesture;
/// a handler-requested end is an explicit cancellation boundary.
#[test]
fn claimed_and_handler_requested_endings_do_not_commit_mounted_controls() {
    for reason in [
        SessionEndReason::PointerUpClaimed,
        SessionEndReason::HandlerRequested,
    ] {
        let mut rig = ControlSessionRig::new();
        for index in 0..rig.centers.len() {
            rig.refocus();
            let center = rig.centers[index];
            rig.container.handle_input(mouse_press(center.x, center.y));
            end_active_session_with_reason(&mut rig.container, center, reason);
            rig.assert_no_control_committed();

            // Clear capture and the raw gesture lifecycle before exercising
            // the next mounted control.
            rig.blur();
        }
    }
}

/// Losing focus cancels the complete pointer interaction, including the raw
/// gesture lifecycle and its deadline. A later physical release is stale; it
/// must not tap, long-press, or poison the next fresh press.
#[test]
fn blur_refocus_and_stale_release_leave_no_pointer_interaction_state() {
    let clicks = Arc::new(AtomicUsize::new(0));
    let long_presses = Arc::new(AtomicUsize::new(0));
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new({
        let clicks = Arc::clone(&clicks);
        let long_presses = Arc::clone(&long_presses);
        move || {
            let clicks = Arc::clone(&clicks);
            let long_presses = Arc::clone(&long_presses);
            Box::new(
                Button::text("Hold")
                    .on_click(move || {
                        clicks.fetch_add(1, Ordering::SeqCst);
                    })
                    .on_long_press(Duration::from_secs(2), move || {
                        long_presses.fetch_add(1, Ordering::SeqCst);
                    }),
            )
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 80.0));
    container.rebuild();
    container.layout();
    let center = center_of_role(&mut container, accesskit::Role::Button);

    container.handle_input(mouse_press(center.x, center.y));
    assert!(container.interaction_state().has_session());
    assert!(container.interaction_state().captured().is_some());
    assert!(container.gesture_arena.has_active_press());
    assert!(container.gesture_target.is_some());
    assert!(container.long_press_deadline_armed.is_some());
    assert!(container.long_press_timer.is_some());

    container.handle_input(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });

    assert!(!container.interaction_state().has_session());
    assert!(container.interaction_state().captured().is_none());
    assert!(!container.gesture_arena.has_active_press());
    assert!(container.gesture_target.is_none());
    assert!(container.long_press_deadline_armed.is_none());
    assert!(container.long_press_timer.is_none());
    assert_eq!(clicks.load(Ordering::SeqCst), 0);

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(mouse_release(center.x, center.y));
    container.set_animation_time(std::time::Instant::now() + Duration::from_secs(3));
    container.rebuild();
    assert_eq!(
        clicks.load(Ordering::SeqCst),
        0,
        "stale release must not click"
    );
    assert_eq!(
        long_presses.load(Ordering::SeqCst),
        0,
        "the cancelled press must not fire from its old deadline",
    );

    click_at_time_offset(
        &mut container,
        center.x,
        center.y,
        Duration::from_millis(400),
    );
    assert_eq!(
        clicks.load(Ordering::SeqCst),
        1,
        "the fresh press after refocus must not be swallowed",
    );
}

/// Pan/zoom routing has its own identity latch, independent from the raw
/// press recognizer. Blur must cancel that latch too so later OS-delivered
/// Update/End events cannot resume delivery into the pre-blur target.
#[test]
fn window_blur_clears_pan_zoom_latch_before_late_update_and_end() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(RectView::new().frame_size(120.0, 600.0)).frame_size(120.0, 100.0),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(120.0, 100.0));
    container.rebuild();
    container.layout();

    let _ = container.handle_pointer_gesture_input(PointerGestureEvent::PanZoomStart {
        x: 40.0,
        y: 40.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.pointer_gesture_latch.is_some(),
        "PanZoomStart must establish the target latch",
    );

    container.handle_input(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });

    assert!(
        container.pointer_gesture_latch.is_none(),
        "blur must clear the PanZoom target latch",
    );
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    let update = container.handle_pointer_gesture_input(PointerGestureEvent::PanZoomUpdate {
        pan_delta: (0.0, -30.0),
        scale_delta: 0.0,
        x: 40.0,
        y: 40.0,
        timestamp: EventTimestamp::now(),
    });
    let end = container.handle_pointer_gesture_input(PointerGestureEvent::PanZoomEnd {
        x: 40.0,
        y: 40.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(
        !update.is_handled() && !end.is_handled(),
        "late PanZoom Update/End after blur must not reach the stale target",
    );
    assert!(container.pointer_gesture_latch.is_none());
}

/// A click on the checkbox BOX of `Checkbox::with_label` toggles exactly
/// once, and the box's press session + pointer capture end with the
/// release even though the wrapping `Clickable` handled the Tap.
///
/// Exactly-once matters as much as the leak: the session's
/// `on_end(PointerUp)` commit and the Clickable's Tap commit are the
/// same logical action, so a fix that ends the session with plain
/// `PointerUp` double-toggles (net no-op) — the release must end the
/// session as *claimed* (cleanup, no commit).
#[test]
fn checkbox_with_label_box_click_toggles_once_and_ends_session() {
    let (handle, tx) = test_runtime_and_channel();
    let checked: Arc<parking_lot::Mutex<Option<Binding<bool>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let view_factory: ViewFactory = Box::new({
        let checked = Arc::clone(&checked);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let binding = ctx.state(0, || false);
                    *checked.lock() = Some(binding.clone());
                    Box::new(Checkbox::new(binding).with_label("Stay signed in"))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 48.0));
    container.rebuild();
    container.layout();

    let box_center = center_of_role(&mut container, accesskit::Role::CheckBox);

    container.handle_input(mouse_press(box_center.x, box_center.y));
    assert!(
        container.interaction_state().has_session(),
        "sanity: the box press starts the checkbox press session",
    );
    assert!(
        container.interaction_state().captured().is_some(),
        "sanity: the box press acquires pointer capture",
    );

    container.handle_input(mouse_release(box_center.x, box_center.y));

    let checked = checked.lock().clone().expect("factory must run");
    assert!(
        checked.unwrap_get(),
        "a box click must toggle the checkbox exactly once — a double commit \
         (Clickable Tap + session PointerUp release) nets to a no-op",
    );
    assert!(
        !container.interaction_state().has_session(),
        "the Tap handled by with_label's Clickable must not leak the box's \
         press session (audit C-007)",
    );
    assert!(
        container.interaction_state().captured().is_none(),
        "pointer capture must auto-release on pointer-up even when a gesture \
         handler consumed the release (audit C-007)",
    );

    // Round trip: a second box click (outside the multi-tap window, so
    // it is a fresh single Tap) must toggle back off.
    click_at_time_offset(
        &mut container,
        box_center.x,
        box_center.y,
        Duration::from_millis(400),
    );
    assert!(
        !checked.unwrap_get(),
        "the second box click must toggle the checkbox back off",
    );
    assert!(
        !container.interaction_state().has_session(),
        "the second click must not leak a session either (audit C-007)",
    );
}

/// Same contract for `Switch::with_label` — the other shipped
/// session-under-Clickable topology.
#[test]
fn switch_with_label_box_click_toggles_once_and_ends_session() {
    let (handle, tx) = test_runtime_and_channel();
    let is_on: Arc<parking_lot::Mutex<Option<Binding<bool>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let view_factory: ViewFactory = Box::new({
        let is_on = Arc::clone(&is_on);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let binding = ctx.state(0, || false);
                    *is_on.lock() = Some(binding.clone());
                    Box::new(Switch::new(binding).with_label("Live updates"))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 56.0));
    container.rebuild();
    container.layout();

    let knob_center = center_of_role(&mut container, accesskit::Role::Switch);

    container.handle_input(mouse_press(knob_center.x, knob_center.y));
    assert!(
        container.interaction_state().has_session(),
        "sanity: the switch press starts its press session",
    );

    container.handle_input(mouse_release(knob_center.x, knob_center.y));

    let is_on = is_on.lock().clone().expect("factory must run");
    assert!(
        is_on.unwrap_get(),
        "a switch click must toggle exactly once — a double commit nets to a no-op",
    );
    assert!(
        !container.interaction_state().has_session(),
        "the Tap handled by with_label's Clickable must not leak the switch's \
         press session (audit C-007)",
    );
    assert!(
        container.interaction_state().captured().is_none(),
        "pointer capture must auto-release on the claimed pointer-up (audit C-007)",
    );
}

/// The leaked capture from a gesture-claimed release must not eat the
/// NEXT press: after clicking a `Checkbox::with_label` box, a click on a
/// sibling button has to fire.
///
/// Before the fix the checkbox kept pointer capture past the release, so
/// the button's press routed to the captured checkbox (out of bounds →
/// ignored), the button never started its press session, and its
/// `on_click` never fired — the classic "lost click" from the audit.
#[test]
fn leaked_capture_must_not_eat_the_next_press_on_a_sibling_button() {
    let (handle, tx) = test_runtime_and_channel();
    let clicked = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let clicked = Arc::clone(&clicked);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let binding = ctx.state(0, || false);
                    let clicked = Arc::clone(&clicked);
                    Box::new(VStack::new((
                        Checkbox::new(binding).with_label("Notify"),
                        Button::text("Save").on_click(move || {
                            clicked.fetch_add(1, Ordering::SeqCst);
                        }),
                    )))
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(240.0, 120.0));
    container.rebuild();
    container.layout();

    let box_center = center_of_role(&mut container, accesskit::Role::CheckBox);
    let button_center = center_of_role(&mut container, accesskit::Role::Button);

    // Click the checkbox box: before the fix this leaked the checkbox's
    // session + capture (the wrapper's Clickable claimed the Tap).
    container.handle_input(mouse_press(box_center.x, box_center.y));
    container.handle_input(mouse_release(box_center.x, box_center.y));

    // The button click must land.
    container.handle_input(mouse_press(button_center.x, button_center.y));
    container.handle_input(mouse_release(button_center.x, button_center.y));
    assert_eq!(
        clicked.load(Ordering::SeqCst),
        1,
        "the button click after a checkbox box click must fire — a leaked \
         pointer capture from the gesture-claimed release eats the button's \
         press (audit C-007)",
    );
}

/// `EventOutcome::capture_current` returned from an `on_gesture` handler
/// must actually capture, and the matching `EventOutcome::release` (plus
/// the pointer-up auto-release) must drop it.
///
/// `Pressable` is the in-tree producer: its `Press::Started` arm
/// requests capture and its `Press::Ended`/`Cancelled` arms release.
/// Before the fix these requests were dead — only the raw pointer path
/// applied capture requests, and gesture outcomes never reached it.
#[test]
fn pressable_gesture_capture_request_is_applied() {
    let (handle, tx) = test_runtime_and_channel();
    let presses: Arc<parking_lot::Mutex<Vec<bool>>> = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let view_factory: ViewFactory = Box::new({
        let presses = Arc::clone(&presses);
        move || {
            let presses = Arc::clone(&presses);
            // TextView does not participate in hit testing, so the
            // Pressable wrapper is the deepest interactive element and
            // receives the Press gesture lifecycle directly.
            Box::new(TextView::new("hold me").on_press_change(move |is_down| {
                presses.lock().push(is_down);
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 60.0));
    container.rebuild();
    container.layout();

    container.handle_input(mouse_press(10.0, 8.0));
    assert_eq!(
        *presses.lock(),
        vec![true],
        "sanity: Press::Started must reach the Pressable wrapper",
    );
    assert!(
        container.interaction_state().captured().is_some(),
        "EventOutcome::capture_current from an on_gesture handler must \
         actually acquire pointer capture (audit C-007: gesture outcomes' \
         capture requests were dropped)",
    );

    container.handle_input(mouse_release(10.0, 8.0));
    assert_eq!(
        *presses.lock(),
        vec![true, false],
        "sanity: Press::Ended must reach the Pressable wrapper",
    );
    assert!(
        container.interaction_state().captured().is_none(),
        "Press::Ended's release request (and the pointer-up auto-release) \
         must drop capture",
    );
}
