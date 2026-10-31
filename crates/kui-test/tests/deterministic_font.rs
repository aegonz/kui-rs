//! The bundled deterministic font ([`kui_test::fonts`]) makes text
//! measurement bit-identical across CI hosts and developer machines.
//!
//! These tests prove two things:
//!
//! 1. **The font actually shapes.** Wrapping a width-constrained string
//!    adds lines, and an ellipsized single line fits its constraint —
//!    behaviour the no-measurer estimate path (which ignores `max_width`)
//!    and an empty font db (zero-width glyphs) both cannot produce. So a
//!    green wrap/ellipsis assertion here is not vacuous.
//! 2. **It is deterministic.** A known string measures to a pinned width,
//!    independent of whatever fonts the host happens to have installed —
//!    because the only face in the system is the bundled Tuffy font.

use kui::component::AnyView;
use kui::component::primitives::TextView;
use kui::style::TextStyle;
use kui::text::TextMeasurer;
use kui::{InteractionModifiers, LayoutModifiers};
use kui_test::{Harness, fonts};

fn style(font_size: f32) -> TextStyle {
    TextStyle {
        font_size,
        ..TextStyle::default()
    }
}

/// A non-empty string shapes to a non-zero width — the bundled face is a
/// real, loadable font, not tofu.
#[test]
fn bundled_font_measures_nonzero_width() {
    let m = fonts::text_measurer();
    let w = m.measure("Hello", &style(16.0), None).width;
    assert!(
        w > 0.0,
        "bundled font must shape to non-zero width, got {w}"
    );
}

/// Wrapping a long string at a narrow width produces MULTIPLE visual
/// lines. The estimate fallback (`TextElement::estimate_size`) ignores
/// `max_width` and an empty font db measures zero width — neither can
/// grow the height, so this assertion is only green when real shaping
/// runs against the bundled font.
#[test]
fn bundled_font_wraps_long_text_into_multiple_lines() {
    let m = fonts::text_measurer();
    let s = style(16.0);
    let text = "the quick brown fox jumps over the lazy dog";

    let unwrapped = m.measure(text, &s, None);
    let wrapped = m.measure(text, &s, Some(80.0));

    assert!(
        unwrapped.width > 80.0,
        "precondition: the unwrapped text ({}) must exceed the wrap width",
        unwrapped.width
    );
    assert!(
        wrapped.width <= 80.5,
        "wrapped width must fit the 80px constraint, got {}",
        wrapped.width
    );
    assert!(
        wrapped.height > unwrapped.height,
        "wrapping must add lines: wrapped.height={} must exceed unwrapped.height={}",
        wrapped.height,
        unwrapped.height
    );
}

/// A single-line ellipsized string is truncated until it fits the width
/// constraint. The ellipsis binary search shapes candidates against the
/// bundled font, so a fit here proves real measurement (the estimate path
/// would return the full natural width, far over the constraint).
#[test]
fn bundled_font_ellipsizes_single_line_to_fit() {
    let m = fonts::text_measurer();
    let s = style(16.0).single_line();
    let text = "Determinism across CI hosts and developer machines";

    let natural = m.measure(text, &s, None);
    let clipped = m.measure(text, &s, Some(60.0));

    assert!(
        natural.width > 60.0,
        "precondition: the natural text ({}) must exceed the constraint",
        natural.width
    );
    assert!(
        clipped.width <= 60.0,
        "ellipsized text must fit the 60px constraint, got {}",
        clipped.width
    );
    assert!(
        clipped.width > 0.0,
        "the ellipsis itself must fit at 60px, got {}",
        clipped.width
    );
}

/// Cross-host determinism pin: the bundled font yields a fixed width for a
/// known string. This value is host-INDEPENDENT precisely because it comes
/// from the vendored Tuffy face, not whatever sans-serif the host happens
/// to resolve. If the vendored font is swapped, this fails on purpose.
#[test]
fn bundled_font_metrics_are_pinned() {
    let m = fonts::text_measurer();
    let w = m.measure("Determinism", &style(16.0), None).width;
    // Measured width of "Determinism" at 16px in the bundled Tuffy face
    // (cosmic-text 0.19, ceiled to whole pixels by `measure_buffer`). A
    // fixed font + pinned locale make this identical on every host.
    const EXPECTED: f32 = 82.0;
    assert!(
        (w - EXPECTED).abs() < 0.5,
        "Tuffy measured width drifted: got {w}, expected ~{EXPECTED}"
    );
}

/// Generic-family aliasing: default text (`Family::SansSerif`, when no
/// `font_family` is set) resolves to the bundled face, so an explicit
/// `font_family(FAMILY)` measures identically. Confirms the bundled font
/// is installed as the sole fallback.
#[test]
fn default_family_aliases_to_bundled_font() {
    let m = fonts::text_measurer();
    let default = m.measure("Sample", &style(16.0), None);
    let explicit = m.measure(
        "Sample",
        &TextStyle {
            font_family: Some(fonts::FAMILY.to_string()),
            font_size: 16.0,
            ..TextStyle::default()
        },
        None,
    );
    assert_eq!(
        default,
        explicit,
        "SansSerif must alias to the bundled family {}",
        fonts::FAMILY
    );
}

/// Lay out a width-constrained `TextView` and return its final height,
/// with the deterministic measurer present or absent.
fn wrapped_text_height(deterministic: bool) -> f32 {
    let text = "the quick brown fox jumps over the lazy dog one more time";
    let mut builder = Harness::builder().legacy_pump().size(400.0, 400.0);
    if deterministic {
        builder = builder.deterministic_font();
    }
    let mut h = builder.build(move || -> Box<dyn AnyView> {
        Box::new(
            TextView::new(text)
                .font_size(16.0)
                .frame_width(80.0)
                .key("subject"),
        )
    });
    h.pump_until_idle();
    h.find_by_key("subject").bounds_or_zero().height()
}

/// The `deterministic_font()` builder injects a real measurer: a
/// width-constrained `TextView` wraps into many lines. Without it, layout
/// falls back to the estimate, which ignores `max_width` and stays one
/// line tall — vacuously green for any wrap/ellipsis assertion. This
/// contrast is the whole reason the deterministic font exists.
#[test]
fn deterministic_font_enables_real_wrapping() {
    let estimate = wrapped_text_height(false);
    let bundled = wrapped_text_height(true);
    assert!(
        bundled > estimate * 2.0,
        "deterministic font must wrap into multiple lines (bundled height={bundled}) \
         while the no-measurer estimate stays ~one line (estimate height={estimate})"
    );
}

/// The builder convenience actually places a `TextMeasurer` in the
/// container environment, where `TextElement::layout` reads it.
#[test]
fn deterministic_font_inserts_measurer_into_environment() {
    let mut h = Harness::builder()
        .legacy_pump()
        .deterministic_font()
        .build(|| Box::new(TextView::new("x")) as Box<dyn AnyView>);
    h.pump_until_idle();
    assert!(
        h.environment().get::<TextMeasurer>().is_some(),
        "deterministic_font() must insert a TextMeasurer into the environment"
    );
}
