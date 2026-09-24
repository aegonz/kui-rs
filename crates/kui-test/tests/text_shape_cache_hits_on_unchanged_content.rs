//! Regression: the kui text-shape cache stack must absorb every
//! re-measurement of unchanged text. samply profiling of the live
//! `client-terminal` binary (May 2026, SPY 1x replay) attributed 41%
//! of every render-thread frame to `TextMeasurer::measure_with_metrics`
//! — three call sites (damage tracker 48.5%, `TextElement::layout`
//! 38.1%, `stable_text_slot` 8.8%) all re-shaped unchanged content.
//!
//! The fix has two layers:
//!
//! 1. A process-wide `kui::text::ShapeCache` keyed on `(font_id,
//!    size_q, scale_q, locale_hash, content_hash, content_len)`. Every
//!    `measure_with_metrics` call consults it; only cache misses
//!    invoke cosmic_text.
//! 2. A per-element `cached_metrics` slot on `TextElement` so the
//!    layout pass over an unchanged view skips even the
//!    function-call + key-hash overhead. The damage tracker (which
//!    does not have a per-element cache) hits the global cache
//!    instead.
//!
//! This test pins both layers:
//!
//! - **Direct cache call**: repeatedly calling
//!   `measure_with_metrics` on the same string produces exactly one
//!   miss and N-1 hits.
//! - **Steady-state pump**: 10 quiet frames against a view containing
//!   the same text produce ZERO new misses on the global cache. Hits
//!   may or may not register (depending on whether the per-element
//!   cache absorbs every call), but the global cache must NOT see a
//!   new miss — that would mean cosmic_text re-shaped, which is
//!   exactly the regression we are guarding against.
//!
//! See ADR-019 for the rationale and design alternatives.

use kui::component::AnyView;
use kui::component::primitives::TextView;
use kui::environment::Environment;
use kui::style::TextStyle;
use kui::text::TextMeasurer;
use kui_test::Harness;

#[test]
fn shape_cache_hits_on_repeated_direct_measure() {
    // Pure-cache invariant: same inputs → same `ShapeKey` → cache hit.
    // No view tree involved; this would catch a key-derivation bug
    // even if the View wiring were broken.
    let measurer = TextMeasurer::new();
    let cache = measurer.shape_cache();
    let style = TextStyle::default();
    let content = "Hello, world!";

    // First call: miss.
    let first = measurer.measure_with_metrics(content, &style, None);
    assert_eq!(cache.miss_count(), 1, "first measure should miss");
    assert_eq!(cache.hit_count(), 0, "first measure should not hit");
    let first_size = first.size;

    // Next 9 calls: all hits, all returning the same metrics.
    for i in 0..9 {
        let m = measurer.measure_with_metrics(content, &style, None);
        assert_eq!(
            m.size, first_size,
            "iteration {i}: cached metrics differ from first measurement"
        );
    }
    assert_eq!(
        cache.miss_count(),
        1,
        "9 repeated measures produced new misses; cache wiring is broken"
    );
    assert_eq!(
        cache.hit_count(),
        9,
        "9 repeated measures produced {} hits; expected exactly 9",
        cache.hit_count()
    );
}

#[test]
fn shape_cache_hits_on_unchanged_text() {
    // Steady-state pump invariant: a view whose text doesn't change
    // must not produce a single new cache MISS across many pumps.
    // (Hit count is a soft signal — the per-element cache on
    // `TextElement` can absorb the layout call entirely, leaving the
    // global cache silent in pure-kui-test runs. Production runs see
    // hits via the damage tracker, which is not active in kui-test.)
    let measurer = TextMeasurer::new();
    let mut env = Environment::new();
    env.insert(measurer.clone());

    let mut h = Harness::builder()
        .environment(env)
        .build(|| -> Box<dyn AnyView> { Box::new(TextView::new("Hello, world!".to_string())) });
    h.pump_until_idle();

    let cache = measurer.shape_cache();
    let misses_before = cache.miss_count();
    let hits_before = cache.hit_count();
    assert!(
        misses_before > 0,
        "expected at least one miss during initial mount + layout \
         (mounted view contains 'Hello, world!' which must shape \
         once); got misses_before={misses_before}, hits_before={hits_before}. \
         If misses_before is zero the TextMeasurer in the env may not \
         have been consulted at all — check whether the TextElement \
         layout pass found the measurer."
    );

    // 10 quiet frames — no view changes, no input dispatched.
    for _ in 0..10 {
        h.pump();
    }

    let misses_after = cache.miss_count();
    let hits_after = cache.hit_count();
    assert_eq!(
        misses_after,
        misses_before,
        "10 quiet frames produced {} new misses on the global ShapeCache; \
         the cache should hit every time text/style/max_width is unchanged. \
         before: hits={hits_before} misses={misses_before}; \
         after: hits={hits_after} misses={misses_after}.",
        misses_after - misses_before
    );
}
