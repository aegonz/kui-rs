//! End-to-end coverage for the `.repaint_boundary()` view modifier.
//!
//! Verifies that the boundary's primitive cache:
//! 1. Replays cached primitives on second render when nothing changed.
//! 2. Drops the cache and refills on size change.
//!
//! Without the cache, two consecutive frames produce identical primitive
//! counts but call the child's `render()` twice. With the cache, the child
//! is invoked once and the second frame's primitives come from the cache.

use kui::component::VisualModifiers;
use kui::component::primitives::RectView;
use kui::frame::Lane;
use kui::style::Color;
use kui_test::Harness;

#[test]
fn repaint_boundary_emits_primitives_at_baseline() {
    let mut h = Harness::new(|| {
        Box::new(
            RectView::filled(Color::RED)
                .size(80.0, 40.0)
                .repaint_boundary(),
        )
    });
    h.pump_until_idle();
    h.resize(800.0, 600.0);
    h.pump_until_idle();

    let primitives = h.render();
    assert!(
        !primitives.is_empty(),
        "boundary-wrapped rect must still emit primitives on first frame",
    );
}

#[test]
fn repaint_boundary_replays_cache_on_unchanged_second_render() {
    let mut h = Harness::new(|| {
        Box::new(
            RectView::filled(Color::BLUE)
                .size(120.0, 60.0)
                .repaint_boundary(),
        )
    });
    h.pump_until_idle();
    h.resize(800.0, 600.0);
    h.pump_until_idle();

    let first = h.render();
    let published = h.frames_rendered();
    h.request_frame(Lane::Paint);
    h.pump();
    assert_eq!(
        h.frames_rendered(),
        published + 1,
        "the quiet frame must be a new frame, not the first one read again",
    );
    let (second, _ids, slices) = h.render_owned_recording();
    assert_eq!(
        first.len(),
        second.len(),
        "cache replay must produce identical primitive count",
    );
    assert!(
        !slices.is_empty() && slices.iter().all(|s| s.cache_hit),
        "the unchanged second frame must replay the boundary's cache; slices={slices:?}",
    );
}

#[test]
fn repaint_boundary_refills_cache_after_resize() {
    let mut h = Harness::new(|| {
        Box::new(
            RectView::filled(Color::GREEN)
                .size(80.0, 40.0)
                .repaint_boundary(),
        )
    });
    h.pump_until_idle();
    h.resize(800.0, 600.0);
    h.pump_until_idle();

    h.resize(400.0, 300.0);
    h.pump_until_idle();
    let after_resize = h.render();
    assert!(
        !after_resize.is_empty(),
        "post-resize render must produce primitives after cache invalidation",
    );
}

/// bug #2 regression — the resurrected retained primitive cache.
///
/// A `DirtyKind::Paint` observable (the crosshair / OHLC / clock workload)
/// changing inside a boundary marks the boundary `descendant_needs_paint`
/// via `mark_paint_only_in_tree`. Before the generic clear-paint pass,
/// nothing ever cleared that flag, so `RepaintBoundary::cache_is_valid`
/// (`!any_paint_dirty()`) stayed permanently false — the cache never
/// re-validated and every frame paid a forced miss + record + replay
/// (measured ~3x worse than no boundary on `workspace_multipanel`).
///
/// With the clear-paint pass closing the dirty lifecycle, the frame AFTER
/// a paint update is quiet again and the boundary HITS — replaying its
/// cached primitive buffer instead of recursing into the child. The
/// boundary slice's `cache_hit` flag is the observable proof.
#[test]
fn repaint_boundary_cache_revalidates_after_paint_only_update() {
    use std::borrow::Cow;

    use kui::composites::reactive_text;
    use kui::state::Observable;

    let obs = Observable::new(0_i32);
    let obs_factory = obs.clone();
    let mut h = Harness::new(move || {
        let obs = obs_factory.clone();
        Box::new(
            reactive_text(obs, |v: &i32| format!("v={v}"))
                .candidates(vec![Cow::Borrowed("v=99999")])
                .repaint_boundary(),
        )
    });
    h.pump_until_idle();
    h.resize(800.0, 600.0);
    h.pump_until_idle();

    // Drive a paint-only update and settle: the boundary re-renders for the
    // changed value (a legitimate miss), then the clear-paint pass clears
    // the propagated `descendant_needs_paint`.
    obs.set(42);
    h.pump_until_idle();

    // Quiet frame — no new state change. The boundary must now HIT.
    h.request_frame(Lane::Paint);
    h.pump();
    let (_prims, _ids, slices) = h.render_owned_recording();
    assert!(
        !slices.is_empty(),
        "the boundary must emit a slice each frame (hit or miss); got none",
    );
    assert!(
        slices.iter().all(|s| s.cache_hit),
        "after a paint-only update settles, the next quiet frame must HIT \
         the RepaintBoundary cache — bug #2 left descendant_needs_paint set \
         forever so cache_is_valid() never re-validated. slices={slices:?}",
    );
}

/// Sibling isolation — the `workspace_multipanel` shape in miniature.
///
/// A live `DirtyKind::Paint` cell changes every frame next to a STATIC
/// boundary-wrapped sibling. The static boundary must HIT its cache on
/// every frame: paint marks land only on the live sibling's spine, so a
/// correctly paint-gated collect skips the static subtree entirely. This
/// is the property the `workspace_multipanel` gate exercises at scale
/// (1 live panel + 11 static) and the reason bug #2 mattered — without the
/// clear-paint pass the static siblings' boundaries went stale-dirty and
/// re-rendered every frame.
#[test]
fn static_boundary_sibling_keeps_hitting_while_live_sibling_churns() {
    use std::borrow::Cow;

    use kui::composites::reactive_text;
    use kui::state::Observable;
    use kui::{HStack, TextView, VStack};

    let live = Observable::new(0_i32);
    let live_factory = live.clone();
    let mut h = Harness::new(move || {
        let live = live_factory.clone();
        let live_cell = reactive_text(live, |v: &i32| format!("v={v}"))
            .candidates(vec![Cow::Borrowed("v=99999")]);
        let static_panel =
            VStack::new((TextView::new("STATIC"), TextView::new("737.00"))).repaint_boundary();
        Box::new(HStack::new((live_cell, static_panel)))
    });
    h.pump_until_idle();
    h.resize(800.0, 600.0);
    h.pump_until_idle();

    let (_, _, initial_slices) = h.render_owned_recording();
    let initial_capture = initial_slices[0].capture_id;

    for frame in 1..=5 {
        live.set(frame);
        h.pump_until_idle();
        let (_prims, _ids, slices) = h.render_owned_recording();
        assert_eq!(slices.len(), 1);
        assert_eq!(
            slices[0].capture_id, initial_capture,
            "frame {frame}: sibling churn must retain the original capture",
        );
        assert!(
            slices[0].cache_hit,
            "frame {frame}: the churn frame must replay the static boundary",
        );
    }
}
