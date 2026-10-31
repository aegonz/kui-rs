//! End-to-end coverage for [`kui::truncating_text_with_tooltip`]: a single-line
//! text view that ellipsizes to its available width and, *only when it is
//! actually clipped*, shows a tooltip with the full text.
//!
//! The gate is the whole point. A name that fits its cell shows no tooltip and
//! emits no overlay; a name that is truncated shows a follow-cursor tooltip of
//! the full string. These tests drive the real view through the harness with
//! the bundled deterministic font so truncation is a real measurement (not the
//! width-ignoring estimate fallback, which would make every assertion vacuous —
//! see `deterministic_font.rs`).
//!
//! "Tooltip shown" is asserted on the rendered primitive stream: the overlay
//! draws a SECOND copy of the full string (the in-cell label always renders the
//! full content; the truncation is a glyph-level clip, so the count of
//! full-string text primitives is 1 with no tooltip and 2 with one). The
//! cursor-follow *position* is asserted at the container level in the kui crate
//! (`overlay/views` + the tooltip container suite), where `Placement::Point` is
//! observable; here we assert presence/absence and the gate.

use std::time::Duration;

use kui::component::{AnyView, LayoutModifiers};
use kui::state::Observable;
use kui::truncating_text_with_tooltip;
use kui::{Reactive, ReactiveContext};
use kui_test::Harness;

/// A company name far too long to fit a 90px cell at the default font size.
const LONG_NAME: &str = "A very long company name that will not fit";

/// Build a harness rendering the truncating text inside a fixed-width frame.
/// The frame is the "cell" whose width decides whether the text is clipped.
fn harness_with_cell_width(cell_width: f32) -> Harness {
    harness_with_cell_width_and_delay(cell_width, Duration::ZERO)
}

fn harness_with_cell_width_and_delay(cell_width: f32, tooltip_delay: Duration) -> Harness {
    Harness::builder()
        .size(400.0, 200.0)
        .deterministic_font()
        .build(move || -> Box<dyn AnyView> {
            Box::new(
                truncating_text_with_tooltip(LONG_NAME)
                    .tooltip_delay(tooltip_delay)
                    .frame_width(cell_width)
                    .frame_height(24.0),
            )
        })
}

/// Count rendered text primitives whose content is the full name. The in-cell
/// label always contributes 1 (truncation is a glyph clip, not a content
/// rewrite); the overlay tooltip, when shown, contributes a second copy.
fn full_name_copies(h: &mut Harness) -> usize {
    h.snapshot()
        .text_primitives()
        .iter()
        .filter(|t| &*t.content == LONG_NAME)
        .count()
}

#[test]
fn tooltip_armed_only_when_truncated() {
    // NARROW cell: the long name is clipped. The in-cell label renders the full
    // content (1 copy); hovering adds the overlay tooltip (a 2nd copy).
    let mut narrow = harness_with_cell_width(90.0);
    narrow.pump_until_idle();
    assert_eq!(
        full_name_copies(&mut narrow),
        1,
        "before hover only the in-cell label renders the full name"
    );
    narrow.move_mouse(20.0, 12.0);
    narrow.pump_until_idle();
    assert_eq!(
        full_name_copies(&mut narrow),
        2,
        "a truncated name must show a tooltip carrying the FULL text on hover \
         (in-cell label + overlay copy)"
    );

    // WIDE cell: the SAME name fits, so hovering must show NO tooltip — the
    // full-name copy count stays at the single in-cell label.
    let mut wide = harness_with_cell_width(600.0);
    wide.pump_until_idle();
    let baseline = full_name_copies(&mut wide);
    assert_eq!(baseline, 1, "the in-cell label renders once when it fits");
    wide.move_mouse(20.0, 12.0);
    wide.pump_until_idle();
    assert_eq!(
        full_name_copies(&mut wide),
        baseline,
        "a name that FITS must not arm a tooltip: hovering must not add an \
         overlay copy of the full text"
    );
}

#[test]
fn tooltip_shows_only_while_hovering_the_truncated_cell() {
    // Truncated + hover shows the tooltip; moving the pointer off the cell
    // dismisses it. (Presence/absence; the follow-cursor *position* is pinned in
    // the kui container suite where Placement::Point is observable.)
    let mut h = harness_with_cell_width(90.0);
    h.pump_until_idle();

    h.move_mouse(20.0, 12.0);
    h.pump_until_idle();
    assert_eq!(
        full_name_copies(&mut h),
        2,
        "the tooltip shows while hovering the truncated cell"
    );

    // Move the pointer well off the cell into empty space.
    h.move_mouse(380.0, 190.0);
    h.pump_until_idle();
    assert_eq!(
        full_name_copies(&mut h),
        1,
        "the tooltip dismisses once the pointer leaves the cell"
    );
}

/// The timer fires at its deadline, and the frame that shows the tooltip is
/// the first one after it.
#[test]
fn delayed_tooltip_shows_in_the_first_frames_after_its_deadline() {
    const PERIOD: Duration = Duration::from_nanos(8_333_333);
    let delay = Duration::from_millis(500);
    let mut h = harness_with_cell_width_and_delay(90.0, delay);
    h.pump_until_idle();

    let hovered_at = h.now();
    h.move_mouse(20.0, 12.0);
    assert_eq!(full_name_copies(&mut h), 1);

    // The hover's input frame starts the timer at `hovered_at` (a pointer
    // event in a free slot produces at once). One slot of slack on each
    // side covers a timer that reads the frame's time instead.
    let deadline = hovered_at + delay;
    while h.now() + PERIOD * 2 <= deadline {
        h.pump();
        assert_eq!(
            full_name_copies(&mut h),
            1,
            "the delayed tooltip must stay hidden {:?} after the hover",
            h.now() - hovered_at,
        );
    }
    for _ in 0..3 {
        if full_name_copies(&mut h) == 2 {
            break;
        }
        h.pump();
    }
    assert_eq!(
        full_name_copies(&mut h),
        2,
        "the tooltip must show within two slots of its 500 ms deadline",
    );
}

#[test]
fn relayout_from_clipped_to_fits_disarms_tooltip() {
    // Re-layout the SAME element from narrow (clipped) to wide (fits) must
    // DISARM the tooltip: hovering after the widen must show no overlay copy of
    // the full text. The cell width is driven by an observable so flipping it
    // re-lays out the existing element rather than spinning up a fresh tree.
    let cell_width = Observable::new(90.0_f32);
    let cell_for_factory = cell_width.clone();
    let mut h = Harness::builder()
        .size(400.0, 200.0)
        .deterministic_font()
        .build(move || -> Box<dyn AnyView> {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let w = ctx.read(&cell_for_factory);
                truncating_text_with_tooltip(LONG_NAME)
                    .tooltip_delay(Duration::ZERO)
                    .frame_width(w)
                    .frame_height(24.0)
            }))
        });
    h.pump_until_idle();

    // Narrow: clipped -> hovering shows the tooltip (2 copies).
    h.move_mouse(20.0, 12.0);
    h.pump_until_idle();
    assert_eq!(
        full_name_copies(&mut h),
        2,
        "precondition: the 90px cell is clipped, so the tooltip shows on hover"
    );

    // Move the pointer away so the tooltip dismisses, then widen the cell so the
    // name fits. This re-lays out the same element from clipped to fitting.
    h.move_mouse(380.0, 190.0);
    h.pump_until_idle();
    cell_width.set(600.0);
    h.pump_until_idle();

    let baseline = full_name_copies(&mut h);
    assert_eq!(
        baseline, 1,
        "after the widen the in-cell label fits and renders once"
    );
    h.move_mouse(20.0, 12.0);
    h.pump_until_idle();
    assert_eq!(
        full_name_copies(&mut h),
        baseline,
        "after re-layout from clipped to fitting, the tooltip must be DISARMED: \
         hovering must not add an overlay copy of the full text"
    );
}
