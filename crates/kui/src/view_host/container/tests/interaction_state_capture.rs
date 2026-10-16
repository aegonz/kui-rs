//! Hover, press and focus feedback of a control reaches the screen through a
//! repaint boundary.
//!
//! A control keeps its interaction state in element state and paints from it.
//! A change of that state changes what the control paints while the view that
//! describes it compares equal, so the control's rebuild reports no change. A
//! boundary above the control holds a capture of its old paint and must take
//! a new one all the same.

use super::*;
use crate::composites::{ButtonStyle, CheckboxStyle, Disclosure, DisclosureStyle, List};
use crate::render::BoundaryCaptureId;

const HOVERED: Color = Color::rgb(1, 2, 3);
const PRESSED: Color = Color::rgb(3, 2, 1);
const FOCUSED: Stroke = Stroke::new(Color::rgb(2, 3, 1), 1.0);

fn hovered_fills(primitives: &[Primitive]) -> usize {
    rects_with_fill(primitives, HOVERED).len()
}

fn pressed_fills(primitives: &[Primitive]) -> usize {
    rects_with_fill(primitives, PRESSED).len()
}

fn focus_keylines(primitives: &[Primitive]) -> usize {
    rects_with_stroke(primitives, FOCUSED).len()
}

/// A button whose hovered and pressed fills and focus keyline are colours
/// nothing else on the stage paints.
fn marked_button() -> Button<TextView> {
    Button::text("go").style(ButtonStyle {
        background_hovered: HOVERED,
        background_pressed: PRESSED,
        focus_keyline: Some(FOCUSED),
        ..ButtonStyle::default()
    })
}

fn pointer_to(container: &mut ViewContainer, x: f32, y: f32) {
    container.handle_input(InputEvent::MouseMoved {
        x,
        y,
        timestamp: EventTimestamp::now(),
    });
}

fn pointer_leaves(container: &mut ViewContainer) {
    container.handle_input(InputEvent::MouseLeft {
        timestamp: EventTimestamp::now(),
    });
}

fn button(container: &mut ViewContainer, pressed: bool, x: f32, y: f32) {
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed,
        x,
        y,
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
}

/// One input step and the number of marks the frame after it must record.
type Step<'a> = (&'a str, &'a dyn Fn(&mut ViewContainer), usize);

/// Run the frame the container asks for and record it: the marks it paints
/// and, when the stage has a boundary, that boundary's capture.
fn frame(
    container: &mut ViewContainer,
    marks: fn(&[Primitive]) -> usize,
) -> (usize, Option<BoundaryCaptureId>) {
    container.rebuild();
    if container.needs_layout() {
        container.layout();
    }
    let recorded = container.render_recorded();
    let capture = recorded
        .boundary_slices()
        .first()
        .map(|slice| slice.capture_id);
    (marks(recorded.primitives()), capture)
}

/// Mount `stage` beside a fixed rect, bare and then inside a repaint boundary,
/// and run `steps` against each. Bare, every step must paint its number of
/// marks, which shows that the steps drive the control. Inside the boundary
/// the same numbers must be painted, a step that changes the number must take
/// a new capture, and the quiet frame after every step must replay it.
fn feedback_is_painted_through_a_boundary(
    stage: fn() -> Box<dyn AnyView>,
    marks: fn(&[Primitive]) -> usize,
    steps: &[Step<'_>],
) {
    for bounded in [false, true] {
        let (handle, wake) = test_runtime_and_channel();
        let factory: ViewFactory = Box::new(move || {
            let stage = HStack::new((
                DynView::new(stage()),
                RectView::filled(Color::BLUE).size(17.0, 19.0),
            ));
            if bounded {
                Box::new(stage.repaint_boundary())
            } else {
                Box::new(stage)
            }
        });
        let mut container = ViewContainer::new(factory, handle, wake);
        container.resize(Size::new(300.0, 200.0));
        container.handle_input(InputEvent::WindowFocusGained {
            timestamp: EventTimestamp::now(),
        });
        let (mut painted, mut capture) = frame(&mut container, marks);
        assert_eq!(painted, 0, "at rest (boundary: {bounded})");
        assert_eq!(capture.is_some(), bounded);

        for (name, step, expected) in steps {
            step(&mut container);
            let (now, taken) = frame(&mut container, marks);
            assert_eq!(now, *expected, "{name} (boundary: {bounded})");
            if bounded && now != painted {
                assert_ne!(taken, capture, "{name}: a change of paint is captured");
            }
            let (quiet, replayed) = frame(&mut container, marks);
            assert_eq!(
                quiet, *expected,
                "{name}, quiet frame (boundary: {bounded})"
            );
            assert_eq!(replayed, taken, "{name}: an unchanged stage replays");
            (painted, capture) = (now, taken);
        }
    }
}

#[test]
fn button_hover_is_painted_through_a_boundary() {
    feedback_is_painted_through_a_boundary(
        || Box::new(marked_button()),
        hovered_fills,
        &[
            ("pointer enters", &|c| pointer_to(c, 5.0, 5.0), 1),
            ("pointer leaves", &pointer_leaves, 0),
            ("pointer enters again", &|c| pointer_to(c, 5.0, 5.0), 1),
            (
                "pointer moves off the button",
                &|c| pointer_to(c, 290.0, 190.0),
                0,
            ),
        ],
    );
}

#[test]
fn button_press_is_painted_through_a_boundary() {
    feedback_is_painted_through_a_boundary(
        || Box::new(marked_button()),
        pressed_fills,
        &[
            ("pointer enters", &|c| pointer_to(c, 5.0, 5.0), 0),
            ("press", &|c| button(c, true, 5.0, 5.0), 1),
            ("release", &|c| button(c, false, 5.0, 5.0), 0),
        ],
    );
}

#[test]
fn button_keyboard_focus_is_painted_through_a_boundary() {
    feedback_is_painted_through_a_boundary(
        || Box::new(marked_button()),
        focus_keylines,
        &[
            (
                "tab focuses the button",
                &|c| {
                    c.handle_input(keyboard_key_event(
                        Key::Named(NamedKey::Tab),
                        PhysicalKey::Unidentified,
                        Modifiers::empty(),
                    ));
                },
                1,
            ),
            (
                "a pointer press hides the keyline",
                &|c| button(c, true, 5.0, 5.0),
                0,
            ),
        ],
    );
}

#[test]
fn hover_of_a_button_in_a_list_row_is_painted_through_a_boundary() {
    feedback_is_painted_through_a_boundary(
        || Box::new(List::new(vec![0, 1, 2], |_| marked_button())),
        hovered_fills,
        &[
            (
                "pointer enters the first row",
                &|c| pointer_to(c, 5.0, 5.0),
                1,
            ),
            ("pointer leaves", &pointer_leaves, 0),
        ],
    );
}

#[test]
fn disclosure_header_hover_is_painted_through_a_boundary() {
    feedback_is_painted_through_a_boundary(
        || {
            let fixture = crate::test_redraw::test_redraw_harness();
            Box::new(
                Disclosure::new(fixture.binding(false), TextView::new("header"), Empty).style(
                    DisclosureStyle {
                        header_background_hovered: HOVERED,
                        ..DisclosureStyle::default()
                    },
                ),
            )
        },
        hovered_fills,
        &[
            ("pointer enters the header", &|c| pointer_to(c, 5.0, 5.0), 1),
            ("pointer leaves", &pointer_leaves, 0),
        ],
    );
}

#[test]
fn checkbox_hover_is_painted_through_a_boundary() {
    feedback_is_painted_through_a_boundary(
        || {
            let fixture = crate::test_redraw::test_redraw_harness();
            Box::new(Checkbox::new(fixture.binding(false)).style(CheckboxStyle {
                background_hovered: HOVERED,
                ..CheckboxStyle::default()
            }))
        },
        hovered_fills,
        &[
            ("pointer enters", &|c| pointer_to(c, 5.0, 5.0), 1),
            ("pointer leaves", &pointer_leaves, 0),
        ],
    );
}

/// One input step and whether it writes a cell of the control.
type QuietStep<'a> = (&'a str, &'a dyn Fn(&mut ViewContainer), bool);

/// Mount `stage` beside a fixed rect inside a repaint boundary and run
/// `steps` against it. A step that writes a cell of the control `owner` picks
/// out marks the control for rebuild, and no step marks it for paint. The
/// frame after each step paints what the frame before it painted and replays
/// the boundary's capture.
fn unpainted_state_leaves_the_boundary_replaying(
    stage: fn() -> Box<dyn AnyView>,
    owner: fn(&dyn crate::component::AnyElement) -> bool,
    steps: &[QuietStep<'_>],
) {
    fn find(
        element: &dyn crate::component::AnyElement,
        owner: fn(&dyn crate::component::AnyElement) -> bool,
    ) -> Option<ElementId> {
        if owner(element) {
            return Some(element.element_id());
        }
        element
            .children()
            .iter()
            .find_map(|child| find(child.as_ref(), owner))
    }
    fn painted(container: &mut ViewContainer) -> (Vec<Primitive>, Option<BoundaryCaptureId>) {
        container.rebuild();
        if container.needs_layout() {
            container.layout();
        }
        let recorded = container.render_recorded();
        let capture = recorded
            .boundary_slices()
            .first()
            .map(|slice| slice.capture_id);
        (recorded.primitives().to_vec(), capture)
    }

    let (handle, wake) = test_runtime_and_channel();
    let factory: ViewFactory = Box::new(move || {
        Box::new(
            HStack::new((
                DynView::new(stage()),
                RectView::filled(Color::BLUE).size(17.0, 19.0),
            ))
            .repaint_boundary(),
        )
    });
    let mut container = ViewContainer::new(factory, handle, wake);
    container.resize(Size::new(300.0, 200.0));
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    let (at_rest, first) = painted(&mut container);
    assert!(first.is_some());
    let id = find(container.reconciler.root().unwrap(), owner).expect("the control is mounted");

    for (name, step, writes) in steps {
        step(&mut container);
        let registry = container.dirty_registry();
        let (written, paint_marked) = (registry.is_dirty(id), registry.is_paint_only(id));
        let (now, capture) = painted(&mut container);
        assert_eq!(now, at_rest, "{name}: the paint is unchanged");
        assert_eq!(capture, first, "{name}: the boundary replays");
        assert_eq!(written, *writes, "{name}: a cell of the control is written");
        assert!(!paint_marked, "{name}: nothing paints from the cell");
    }
}

fn tab(container: &mut ViewContainer) {
    container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Tab),
        PhysicalKey::Unidentified,
        Modifiers::empty(),
    ));
}

#[test]
fn stepper_keyboard_focus_leaves_the_boundary_above_it_replaying() {
    use crate::composites::{SliderRange, Stepper, StepperElement};

    unpainted_state_leaves_the_boundary_replaying(
        || {
            let fixture = crate::test_redraw::test_redraw_harness();
            Box::new(Stepper::new(
                fixture.binding(3.0),
                SliderRange::new(0.0, 10.0),
            ))
        },
        |element| element.as_any().is::<StepperElement>(),
        &[
            ("tab focuses the stepper", &tab, true),
            (
                "a pointer press between the buttons hides the focus",
                &|c| {
                    button(c, true, 50.0, 5.0);
                    button(c, false, 50.0, 5.0);
                },
                true,
            ),
        ],
    );
}

#[test]
fn link_keyboard_focus_and_hover_leave_the_boundary_above_it_replaying() {
    use crate::composites::{Link, LinkElement};

    unpainted_state_leaves_the_boundary_replaying(
        || Box::new(Link::new("documentation")),
        |element| element.as_any().is::<LinkElement>(),
        &[
            ("tab focuses the link", &tab, true),
            (
                "the pointer enters the link",
                &|c| {
                    pointer_to(c, 5.0, 5.0);
                    assert!(c.hover.id().is_some(), "the link is hovered");
                },
                false,
            ),
            (
                "the pointer leaves",
                &|c| {
                    pointer_leaves(c);
                    assert!(c.hover.id().is_none());
                },
                false,
            ),
        ],
    );
}
