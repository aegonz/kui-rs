//! Wrapper-modifier reachability and gating through PRODUCTION dispatch
//! (audit C-010 / C-011 / C-012).
//!
//! Every test here drives `ViewContainer::handle_input` — the same path
//! the window task takes — instead of calling `on_event` / `on_gesture`
//! directly on a wrapper element. The audit found that the wrapper unit
//! tests dispatch at the wrapper (a path production takes only on the
//! no-interactive-hit root-walk fallback), so the suite could not see
//! that:
//!
//! - interaction wrappers (`.on_hover`, `.on_press_change`, `.on_drop`)
//!   were dead config when wrapping hit-testing content (C-010): the
//!   deepest hit-test target shadows the wrapper, which only implemented
//!   the target-phase `on_event`;
//! - gating wrappers (`.disabled`, `.hidden`,
//!   `.allows_hit_testing(false)`, `.content_shape`) were bypassed by
//!   both the three-phase channel and the gesture channel (C-011) —
//!   `Button::text("Save").on_tap(save).disabled(true)` ran `save()`;
//! - `Clickable` consumed in-bounds matching-button taps it had no
//!   callback for (C-012): the second rapid click on a plain `.on_tap`
//!   target was silently dropped and stacked `.on_tap`/`.on_double_tap`
//!   wrappers lost a gesture in either order.

use super::*;
use crate::component::interactive::Clickable;
use crate::component::layout::{HitShape, ZStack};
use crate::layout::EdgeInsets;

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

fn moved(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseMoved {
        x,
        y,
        timestamp: EventTimestamp::now(),
    }
}

/// Press + release at `(x, y)` with real-now timestamps: two of these in
/// a row land INSIDE the recognizer's 300 ms multi-tap window, so the
/// second click's Tap reports `count == 2` (the C-012 shape).
fn click(container: &mut ViewContainer, x: f32, y: f32) {
    container.handle_input(mouse_press(x, y));
    container.handle_input(mouse_release(x, y));
}

/// Press + release with timestamps pushed `offset` past real "now", so
/// successive clicks land OUTSIDE the 300 ms multi-tap window and each
/// Tap reports `count == 1`.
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

/// Window-space centre of the first accessibility node with `role`
/// (same helper as `gesture_claimed_release.rs`): resolves control
/// positions without hard-coding composite-internal layout.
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

fn ready_container(view_factory: ViewFactory, size: Size) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(size);
    container.rebuild();
    container.layout();
    container
}

// ---------------------------------------------------------------------------
// C-010: interaction wrappers must be reachable over hit-testing content
// ---------------------------------------------------------------------------

/// `.on_hover` wrapping hit-testing content (the doc example
/// `RectView::new().on_hover(..)`) must fire through production
/// dispatch: the Rect leaf wins the hit test, and the Hoverable ancestor
/// observes the synthesized PointerEntered / MouseLeft on the path.
#[test]
fn on_hover_fires_when_wrapping_hit_testing_content() {
    let enters = Arc::new(AtomicUsize::new(0));
    let leaves = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let enters = Arc::clone(&enters);
        let leaves = Arc::clone(&leaves);
        move || {
            let enters = Arc::clone(&enters);
            let leaves = Arc::clone(&leaves);
            Box::new(
                RectView::filled(Color::RED)
                    .size(200.0, 100.0)
                    .on_hover(move |hovered| {
                        if hovered {
                            enters.fetch_add(1, Ordering::SeqCst);
                        } else {
                            leaves.fetch_add(1, Ordering::SeqCst);
                        }
                    }),
            )
        }
    });
    let mut container = ready_container(view_factory, Size::new(800.0, 600.0));

    container.handle_input(moved(10.0, 10.0));
    assert_eq!(
        enters.load(Ordering::SeqCst),
        1,
        ".on_hover must fire on enter even when a hit-testing child \
         shadows the Hoverable wrapper (audit C-010)",
    );

    // Repeated moves inside must not re-fire.
    container.handle_input(moved(50.0, 40.0));
    assert_eq!(enters.load(Ordering::SeqCst), 1);
    assert_eq!(leaves.load(Ordering::SeqCst), 0);

    container.handle_input(moved(700.0, 500.0));
    assert_eq!(
        leaves.load(Ordering::SeqCst),
        1,
        ".on_hover must fire on leave when the cursor exits the wrapped \
         content (audit C-010)",
    );
}

/// `.on_press_change` wrapping hit-testing content must observe the
/// Press lifecycle through production dispatch (down on press, up on
/// release), and the release must not leak capture (audit C-007
/// invariant preserved).
#[test]
fn on_press_change_fires_when_wrapping_hit_testing_content() {
    let presses: Arc<parking_lot::Mutex<Vec<bool>>> = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let view_factory: ViewFactory = Box::new({
        let presses = Arc::clone(&presses);
        move || {
            let presses = Arc::clone(&presses);
            Box::new(
                RectView::filled(Color::BLUE)
                    .size(200.0, 100.0)
                    .on_press_change(move |is_down| {
                        presses.lock().push(is_down);
                    }),
            )
        }
    });
    let mut container = ready_container(view_factory, Size::new(800.0, 600.0));

    container.handle_input(mouse_press(20.0, 20.0));
    assert_eq!(
        *presses.lock(),
        vec![true],
        ".on_press_change must observe press-down through production \
         dispatch even when a hit-testing child shadows the wrapper \
         (audit C-010)",
    );

    container.handle_input(mouse_release(20.0, 20.0));
    assert_eq!(
        *presses.lock(),
        vec![true, false],
        ".on_press_change must observe the release",
    );
    assert!(
        container.interaction_state().captured().is_none(),
        "the press-wrapper capture must not outlive the pointer-up \
         (audit C-007 invariant)",
    );
}

/// `.on_drop` wrapping hit-testing content: the positional FileDropped
/// event targets the deepest hit-test leaf; the Droppable ancestor must
/// still receive it (deepest `.on_drop` wins).
#[test]
fn on_drop_fires_when_wrapping_hit_testing_content() {
    let drops = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let drops = Arc::clone(&drops);
        move || {
            let drops = Arc::clone(&drops);
            Box::new(RectView::filled(Color::GREEN).size(200.0, 100.0).on_drop(
                move |_path, _pos| {
                    drops.fetch_add(1, Ordering::SeqCst);
                },
            ))
        }
    });
    let mut container = ready_container(view_factory, Size::new(800.0, 600.0));

    container.handle_input(InputEvent::FileDropped {
        path: std::path::PathBuf::from("/tmp/report.csv"),
        x: 30.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        ".on_drop must fire when wrapping hit-testing content (audit C-010)",
    );
}

/// Modifier-order symmetry: Hoverable over Clickable AND Clickable over
/// Hoverable must both deliver hover and tap. Before the fix, whichever
/// wrapper sat above the deepest hit-testing element was dead config,
/// so order silently flipped behavior.
#[test]
fn hover_and_tap_work_in_both_modifier_orders() {
    for hover_outermost in [true, false] {
        let hovers = Arc::new(AtomicUsize::new(0));
        let taps = Arc::new(AtomicUsize::new(0));
        let view_factory: ViewFactory = Box::new({
            let hovers = Arc::clone(&hovers);
            let taps = Arc::clone(&taps);
            move || {
                let hovers = Arc::clone(&hovers);
                let taps = Arc::clone(&taps);
                let rect = RectView::filled(Color::WHITE).size(200.0, 100.0);
                let on_hover = move |h: bool| {
                    if h {
                        hovers.fetch_add(1, Ordering::SeqCst);
                    }
                };
                let on_tap = move || {
                    taps.fetch_add(1, Ordering::SeqCst);
                };
                if hover_outermost {
                    Box::new(rect.on_tap(on_tap).on_hover(on_hover)) as Box<dyn AnyView>
                } else {
                    Box::new(rect.on_hover(on_hover).on_tap(on_tap)) as Box<dyn AnyView>
                }
            }
        });
        let mut container = ready_container(view_factory, Size::new(800.0, 600.0));

        container.handle_input(moved(15.0, 15.0));
        assert_eq!(
            hovers.load(Ordering::SeqCst),
            1,
            "hover must fire with hover_outermost = {hover_outermost} (audit C-010)",
        );
        click(&mut container, 15.0, 15.0);
        assert_eq!(
            taps.load(Ordering::SeqCst),
            1,
            "tap must fire with hover_outermost = {hover_outermost}",
        );
    }
}

// ---------------------------------------------------------------------------
// C-011: gating wrappers must gate the production channels
// ---------------------------------------------------------------------------

/// The audit-verified doc example: `Button::text("Save")
/// .on_tap(save).disabled(!form_valid)` must NOT run `save()` while
/// disabled. Before the fix the Tap bubbled to the Clickable regardless
/// of the Disabled wrapper.
#[test]
fn disabled_tap_handler_does_not_fire() {
    let saves = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let saves = Arc::clone(&saves);
        move || {
            let saves = Arc::clone(&saves);
            Box::new(
                Button::text("Save")
                    .on_tap(move || {
                        saves.fetch_add(1, Ordering::SeqCst);
                    })
                    .disabled(true),
            )
        }
    });
    let mut container = ready_container(view_factory, Size::new(240.0, 64.0));

    let center = center_of_role(&mut container, accesskit::Role::Button);
    click(&mut container, center.x, center.y);
    assert_eq!(
        saves.load(Ordering::SeqCst),
        0,
        "`.on_tap(save).disabled(true)` must not run save() on click \
         (audit C-011)",
    );
}

/// Sanity twin of the test above: with `disabled(false)` the same
/// topology fires, proving the harness actually delivers the click.
#[test]
fn disabled_false_tap_handler_still_fires() {
    let saves = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let saves = Arc::clone(&saves);
        move || {
            let saves = Arc::clone(&saves);
            Box::new(
                Button::text("Save")
                    .on_tap(move || {
                        saves.fetch_add(1, Ordering::SeqCst);
                    })
                    .disabled(false),
            )
        }
    });
    let mut container = ready_container(view_factory, Size::new(240.0, 64.0));

    let center = center_of_role(&mut container, accesskit::Role::Button);
    click(&mut container, center.x, center.y);
    assert_eq!(saves.load(Ordering::SeqCst), 1);
}

/// Disabled = non-interactive but still OCCLUDING (SwiftUI/DOM
/// semantics): a click on a disabled control must neither activate it
/// nor fall through to an interactive element visually behind it.
#[test]
fn disabled_control_occludes_content_behind_it() {
    let back_taps = Arc::new(AtomicUsize::new(0));
    let front_taps = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let back_taps = Arc::clone(&back_taps);
        let front_taps = Arc::clone(&front_taps);
        move || {
            let back_taps = Arc::clone(&back_taps);
            let front_taps = Arc::clone(&front_taps);
            Box::new(ZStack::new((
                RectView::filled(Color::BLACK)
                    .size(200.0, 100.0)
                    .on_tap(move || {
                        back_taps.fetch_add(1, Ordering::SeqCst);
                    }),
                RectView::filled(Color::WHITE)
                    .size(200.0, 100.0)
                    .on_tap(move || {
                        front_taps.fetch_add(1, Ordering::SeqCst);
                    })
                    .disabled(true),
            )))
        }
    });
    let mut container = ready_container(view_factory, Size::new(800.0, 600.0));

    click(&mut container, 50.0, 50.0);
    assert_eq!(
        front_taps.load(Ordering::SeqCst),
        0,
        "the disabled front control must not activate (audit C-011)",
    );
    assert_eq!(
        back_taps.load(Ordering::SeqCst),
        0,
        "the disabled front control must still occlude the element \
         behind it — disabled swallows, it does not pass through",
    );
}

/// `.allows_hit_testing(false)` = transparent to hits: clicks pass
/// through the decorative front layer to the interactive element behind.
#[test]
fn allows_hit_testing_false_passes_clicks_through() {
    let back_taps = Arc::new(AtomicUsize::new(0));
    let front_taps = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let back_taps = Arc::clone(&back_taps);
        let front_taps = Arc::clone(&front_taps);
        move || {
            let back_taps = Arc::clone(&back_taps);
            let front_taps = Arc::clone(&front_taps);
            Box::new(ZStack::new((
                RectView::filled(Color::BLACK)
                    .size(200.0, 100.0)
                    .on_tap(move || {
                        back_taps.fetch_add(1, Ordering::SeqCst);
                    }),
                RectView::filled(Color::WHITE)
                    .size(200.0, 100.0)
                    .on_tap(move || {
                        front_taps.fetch_add(1, Ordering::SeqCst);
                    })
                    .allows_hit_testing(false),
            )))
        }
    });
    let mut container = ready_container(view_factory, Size::new(800.0, 600.0));

    click(&mut container, 50.0, 50.0);
    assert_eq!(
        front_taps.load(Ordering::SeqCst),
        0,
        "a subtree under .allows_hit_testing(false) must not receive \
         clicks (audit C-011)",
    );
    assert_eq!(
        back_taps.load(Ordering::SeqCst),
        1,
        ".allows_hit_testing(false) must be transparent to hits: the \
         click lands on the element behind",
    );
}

/// `.hidden()` = not hit-testable at all: the hidden subtree neither
/// activates nor occludes.
#[test]
fn hidden_content_is_not_hittable() {
    let back_taps = Arc::new(AtomicUsize::new(0));
    let front_taps = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let back_taps = Arc::clone(&back_taps);
        let front_taps = Arc::clone(&front_taps);
        move || {
            let back_taps = Arc::clone(&back_taps);
            let front_taps = Arc::clone(&front_taps);
            Box::new(ZStack::new((
                RectView::filled(Color::BLACK)
                    .size(200.0, 100.0)
                    .on_tap(move || {
                        back_taps.fetch_add(1, Ordering::SeqCst);
                    }),
                RectView::filled(Color::WHITE)
                    .size(200.0, 100.0)
                    .on_tap(move || {
                        front_taps.fetch_add(1, Ordering::SeqCst);
                    })
                    .hidden(true),
            )))
        }
    });
    let mut container = ready_container(view_factory, Size::new(800.0, 600.0));

    click(&mut container, 50.0, 50.0);
    assert_eq!(
        front_taps.load(Ordering::SeqCst),
        0,
        "hidden content must not receive clicks (audit C-011)",
    );
    assert_eq!(
        back_taps.load(Ordering::SeqCst),
        1,
        "hidden content must not occlude: it looks like empty space",
    );
}

/// `.content_shape(..)` must gate the wrapped subtree's activation
/// region through production dispatch: clicks inside the shape fire,
/// clicks inside the rect but outside the shape do not.
#[test]
fn content_shape_hit_region_is_honored() {
    let taps = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let taps = Arc::clone(&taps);
        move || {
            let taps = Arc::clone(&taps);
            Box::new(
                RectView::filled(Color::WHITE)
                    .size(100.0, 100.0)
                    .on_tap(move || {
                        taps.fetch_add(1, Ordering::SeqCst);
                    })
                    .content_shape(HitShape::Inset(EdgeInsets::all(20.0))),
            )
        }
    });
    let mut container = ready_container(view_factory, Size::new(800.0, 600.0));

    // Inside the inset shape.
    click_at_time_offset(&mut container, 50.0, 50.0, Duration::ZERO);
    assert_eq!(
        taps.load(Ordering::SeqCst),
        1,
        "a click inside the declared shape must fire",
    );

    // Inside the wrapper rect but outside the 20 px inset. Spaced past
    // the multi-tap window so this is a fresh single tap.
    click_at_time_offset(&mut container, 5.0, 5.0, Duration::from_millis(400));
    assert_eq!(
        taps.load(Ordering::SeqCst),
        1,
        "a click outside the declared shape must NOT fire (audit C-011)",
    );
}

// ---------------------------------------------------------------------------
// C-012: Clickable must consume only taps it actually handled
// ---------------------------------------------------------------------------

/// Two rapid clicks on a plain `.on_tap` target must yield TWO
/// activations. Before the fix, the second click's `Tap { count: 2 }`
/// was consumed by the count-2 arm even though no double-click callback
/// existed — peers (DOM/SwiftUI/Flutter) fire every click.
#[test]
fn rapid_double_click_on_plain_on_tap_fires_twice() {
    let taps = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let taps = Arc::clone(&taps);
        move || {
            let taps = Arc::clone(&taps);
            Box::new(
                RectView::filled(Color::WHITE)
                    .size(200.0, 100.0)
                    .on_tap(move || {
                        taps.fetch_add(1, Ordering::SeqCst);
                    }),
            )
        }
    });
    let mut container = ready_container(view_factory, Size::new(800.0, 600.0));

    // Two clicks inside the 300 ms multi-tap window: the second Tap
    // reports count == 2.
    click(&mut container, 50.0, 50.0);
    click(&mut container, 50.0, 50.0);
    assert_eq!(
        taps.load(Ordering::SeqCst),
        2,
        "every rapid click on a plain .on_tap target must activate \
         (audit C-012: the count-2 tap was silently swallowed)",
    );
}

/// Stacked `.on_tap` + `.on_double_tap` wrappers must compose in BOTH
/// orders: two rapid clicks yield one single-tap activation (first
/// click) and one double-tap activation (second click), with no gesture
/// silently lost.
#[test]
fn stacked_tap_and_double_tap_compose_in_both_orders() {
    for tap_innermost in [true, false] {
        let taps = Arc::new(AtomicUsize::new(0));
        let doubles = Arc::new(AtomicUsize::new(0));
        let view_factory: ViewFactory = Box::new({
            let taps = Arc::clone(&taps);
            let doubles = Arc::clone(&doubles);
            move || {
                let taps = Arc::clone(&taps);
                let doubles = Arc::clone(&doubles);
                let rect = RectView::filled(Color::WHITE).size(200.0, 100.0);
                let single = move || {
                    taps.fetch_add(1, Ordering::SeqCst);
                };
                let double = move || {
                    doubles.fetch_add(1, Ordering::SeqCst);
                };
                if tap_innermost {
                    Box::new(rect.on_tap(single).on_double_tap(double)) as Box<dyn AnyView>
                } else {
                    Box::new(rect.on_double_tap(double).on_tap(single)) as Box<dyn AnyView>
                }
            }
        });
        let mut container = ready_container(view_factory, Size::new(800.0, 600.0));

        click(&mut container, 50.0, 50.0);
        click(&mut container, 50.0, 50.0);
        assert_eq!(
            taps.load(Ordering::SeqCst),
            1,
            "single-tap callback must fire exactly once (first click) \
             with tap_innermost = {tap_innermost} (audit C-012)",
        );
        assert_eq!(
            doubles.load(Ordering::SeqCst),
            1,
            "double-tap callback must fire on the second rapid click \
             with tap_innermost = {tap_innermost} (audit C-012)",
        );
    }
}

/// A bare `Clickable::new(..)` (no callbacks) must not be a tap sink:
/// the tap bubbles past it to an outer handler.
#[test]
fn bare_clickable_does_not_consume_taps() {
    let taps = Arc::new(AtomicUsize::new(0));
    let view_factory: ViewFactory = Box::new({
        let taps = Arc::clone(&taps);
        move || {
            let taps = Arc::clone(&taps);
            Box::new(
                Clickable::new(RectView::filled(Color::WHITE).size(200.0, 100.0)).on_tap(
                    move || {
                        taps.fetch_add(1, Ordering::SeqCst);
                    },
                ),
            )
        }
    });
    let mut container = ready_container(view_factory, Size::new(800.0, 600.0));

    click(&mut container, 50.0, 50.0);
    assert_eq!(
        taps.load(Ordering::SeqCst),
        1,
        "a bare Clickable::new() must not swallow taps meant for outer \
         handlers (audit C-012)",
    );
}
