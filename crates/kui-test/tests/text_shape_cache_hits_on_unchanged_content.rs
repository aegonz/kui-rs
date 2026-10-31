//! Regression: the shaped-text cache absorbs every re-measurement of
//! unchanged text. samply profiling of a live client app (May 2026)
//! attributed 41% of each render-thread frame to re-shaping unchanged
//! strings at three call sites (damage, `TextElement::layout`,
//! `stable_text_slot`). `ShapedTextCache` (one `TextKey` for layout,
//! damage and render) serves them all; `TextElement` also keeps a
//! one-slot cache of its last metrics.
//!
//! - **Direct calls**: measuring one string ten times is one miss and
//!   nine hits.
//! - **Steady-state frames**: ten quiet frames over unchanged text add no
//!   miss.

use kui::component::AnyView;
use kui::component::primitives::TextView;
use kui::environment::Environment;
use kui::frame::Lane;
use kui::style::TextStyle;
use kui::text::TextMeasurer;
use kui_test::Harness;

#[test]
fn shaped_text_cache_hits_on_repeated_direct_measure() {
    let measurer = TextMeasurer::new();
    let cache = measurer.shaped_text_cache();
    let style = TextStyle::default();
    let content = "Hello, world!";

    let first = measurer.measure_with_metrics(content, &style, None);
    assert_eq!(cache.miss_count(), 1, "first measure should miss");
    assert_eq!(cache.hit_count(), 0, "first measure should not hit");

    for i in 0..9 {
        let again = measurer.measure_with_metrics(content, &style, None);
        assert_eq!(
            again.size, first.size,
            "iteration {i}: cached metrics differ"
        );
    }
    assert_eq!(cache.miss_count(), 1, "repeated measures must not miss");
    assert_eq!(cache.hit_count(), 9, "expected exactly 9 hits");
}

#[test]
fn shaped_text_cache_hits_on_unchanged_text() {
    let measurer = TextMeasurer::new();
    let mut env = Environment::new();
    env.insert(measurer.clone());

    let mut harness = Harness::builder()
        .environment(env)
        .build(|| -> Box<dyn AnyView> { Box::new(TextView::new("Hello, world!".to_string())) });
    harness.pump_until_idle();

    let cache = measurer.shaped_text_cache();
    let misses_before = cache.miss_count();
    assert!(
        misses_before > 0,
        "mount must shape 'Hello, world!' once through the measurer in the environment"
    );

    // Each quiet frame is a paint frame something outside the tree asked
    // for, so it records the text again over the unchanged content.
    let published = harness.frames_rendered();
    for _ in 0..10 {
        harness.request_frame(Lane::Paint);
        harness.pump();
    }
    assert_eq!(
        harness.frames_rendered(),
        published + 10,
        "ten quiet frames ran"
    );

    assert_eq!(
        cache.miss_count(),
        misses_before,
        "ten quiet frames must not miss the shaped-text cache"
    );
}
