//! Damage-trace bench for DynView-style subtree swaps with a
//! background fill — reproducer scaffold for the client-app scrub
//! widget symptom (picker → idle transition leaves the new background
//! fill partially unpainted on the right).
//!
//! What it does:
//! 1. Builds an `HStack` wrapped in `.background(RectView)`. The
//!    HStack's child count is gated by an `Observable<bool>`:
//!    `false` → 1 child (compact, ~232 px wide background),
//!    `true`  → 4 children (wide, ~856 px wide background).
//! 2. Pumps the harness, captures `frame1` primitives (compact).
//! 3. Seeds a `PrimitiveDamageTracker` against `frame1`.
//! 4. Flips the observable, pumps again, captures `frame2` (wide).
//! 5. Diffs `frame2` against the tracker and asserts the bounding
//!    damage rect's width covers the new wide background.
//!
//! The assertion is the symptom predicate: if the damage region
//! covers only the OLD (compact) bounds after the swap, the GPU side
//! re-tessellates only that region and the new background's right
//! half stays unpainted — which is exactly what Image #4 shows in
//! client-app after the picker → idle transition.
//!
//! Per-frame diff diagnostics emit via
//! `target = "kui::damage::primitives"` at TRACE level. To see them:
//!
//!   RUST_LOG=kui::damage::primitives=trace \
//!     cargo test -p kui-test --test damage_subtree_swap -- --nocapture
//!
//! Note: the workspace's `tracing = { features =
//! ["release_max_level_info"] }` compiles `trace!`/`debug!` out in
//! release builds, so to see traces from `client-app`'s running
//! binary either build without `--release` or temporarily lift the
//! workspace tracing feature.

use kui::component::layout::{HStack, VStack};
use kui::component::primitives::RectView;
use kui::component::{LayoutModifiers, VisualModifiers};
use kui::damage::PrimitiveDamageTracker;
use kui::layout::{EdgeInsets, HorizontalAlignment, Size, VerticalAlignment};
use kui::render::RecordedPrimitives;
use kui::state::Observable;
use kui::style::Color;
use kui::{AnyView, DynView, Reactive, ReactiveContext};
use kui_test::Harness;

#[test]
fn dynview_swap_damage_covers_new_wider_bounds() {
    // 1000 × 200 viewport. Compact: 1 child = 200 + 2*16 (insets) = 232 px.
    // Wide: 4 children + 3*8 spacing + 2*16 insets = 856 px.
    let viewport = Size::new(1000.0, 200.0);
    let wide_flag = Observable::new(false);
    let wide_for_view = wide_flag.clone();

    let mut h = Harness::builder()
        .legacy_pump()
        .size(viewport.width, viewport.height)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let wide = ctx.read(&wide_for_view);
                let children: Vec<Box<dyn AnyView>> = if wide {
                    (0..4)
                        .map(|_| {
                            Box::new(RectView::filled(Color::WHITE).size(200.0, 32.0))
                                as Box<dyn AnyView>
                        })
                        .collect()
                } else {
                    vec![Box::new(RectView::filled(Color::WHITE).size(200.0, 32.0))
                        as Box<dyn AnyView>]
                };
                DynView::new(Box::new(
                    HStack::new(children)
                        .spacing(8.0)
                        .alignment(VerticalAlignment::Center)
                        .padding_insets(EdgeInsets::symmetric(10.0, 16.0))
                        .background(RectView::filled(Color::rgba(0xff, 0xc0, 0x00, 0xff))),
                ))
            }))
        });

    // Seed: render compact frame and store as the tracker's previous.
    h.pump_until_idle();
    let mut tracker = PrimitiveDamageTracker::new();
    let frame1 = h.render();
    // First diff is the "initial frame" path → full-viewport damage,
    // not a useful signal. We only care about the swap-frame diff.
    let _ = tracker.diff_and_replace(&frame1, viewport);
    eprintln!("[damage-trace] compact frame: {} primitives", frame1.len());

    // Swap to wide.
    wide_flag.set(true);
    h.pump_until_idle();
    let frame2 = h.render();
    let damage = tracker.diff_and_replace(&frame2, viewport);
    eprintln!(
        "[damage-trace] wide frame:    {} primitives; damage_rects={}; bounds={:?}",
        frame2.len(),
        damage.rects().len(),
        damage.bounding_rect(),
    );
    for (i, rect) in damage.rects().iter().enumerate() {
        eprintln!("    rect[{i}] = {rect:?}");
    }

    let bounds = damage
        .bounding_rect()
        .expect("frame 2 should produce non-empty damage after the swap");
    assert!(
        bounds.size.width >= 600.0,
        "damage bounds width {} px should cover the NEW wide background (~856 px); \
         a width that only covers the OLD compact bounds (~232 px) reproduces the \
         client-app scrub-widget symptom",
        bounds.size.width,
    );
}

/// Inverse direction: wide → compact. The shrink case is the natural
/// pair of the grow case above. If the bug is "damage region uses the
/// new (smaller) bounds instead of the union", the old wide
/// background's right half stays stale after the swap — the symmetric
/// failure mode.
#[test]
fn dynview_swap_damage_covers_old_wider_bounds_on_shrink() {
    let viewport = Size::new(1000.0, 200.0);
    let wide_flag = Observable::new(true);
    let wide_for_view = wide_flag.clone();

    let mut h = Harness::builder()
        .legacy_pump()
        .size(viewport.width, viewport.height)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let wide = ctx.read(&wide_for_view);
                let children: Vec<Box<dyn AnyView>> = if wide {
                    (0..4)
                        .map(|_| {
                            Box::new(RectView::filled(Color::WHITE).size(200.0, 32.0))
                                as Box<dyn AnyView>
                        })
                        .collect()
                } else {
                    vec![Box::new(RectView::filled(Color::WHITE).size(200.0, 32.0))
                        as Box<dyn AnyView>]
                };
                DynView::new(Box::new(
                    HStack::new(children)
                        .spacing(8.0)
                        .alignment(VerticalAlignment::Center)
                        .padding_insets(EdgeInsets::symmetric(10.0, 16.0))
                        .background(RectView::filled(Color::rgba(0xff, 0xc0, 0x00, 0xff))),
                ))
            }))
        });

    h.pump_until_idle();
    let mut tracker = PrimitiveDamageTracker::new();
    let frame1 = h.render();
    let _ = tracker.diff_and_replace(&frame1, viewport);
    eprintln!("[damage-trace] wide frame:    {} primitives", frame1.len());

    wide_flag.set(false);
    h.pump_until_idle();
    let frame2 = h.render();
    let damage = tracker.diff_and_replace(&frame2, viewport);
    eprintln!(
        "[damage-trace] compact frame: {} primitives; damage_rects={}; bounds={:?}",
        frame2.len(),
        damage.rects().len(),
        damage.bounding_rect(),
    );
    for (i, rect) in damage.rects().iter().enumerate() {
        eprintln!("    rect[{i}] = {rect:?}");
    }

    let bounds = damage
        .bounding_rect()
        .expect("frame 2 should produce non-empty damage after the swap");
    assert!(
        bounds.size.width >= 600.0,
        "damage bounds width {} px should still cover the OLD wide background (~856 px) \
         so the area it occupied gets cleared; a smaller width reproduces the inverse \
         of the client-app symptom (stale pixels left behind by a shrinking subtree)",
        bounds.size.width,
    );
}

/// Production layout: chart-shaped sibling above (uses
/// `.repaint_boundary()`, contributing a `BoundarySlice` to the
/// recorded frame) + scrub-shaped sibling below (raw, no boundary,
/// with a `.background()`). The frame's boundary-slice list is
/// non-empty so damage diff routes through `diff_segmented`, which is
/// the production code path for the actual client-app frame.
///
/// The assertion is the same shape as the flat variants — the damage
/// rect's width after the swap must cover the new wide background
/// extent. If `diff_segmented` mis-handles the `diff_tail` portion
/// (where the swapping non-boundary subtree lives), this catches it.
#[test]
fn diff_segmented_swap_with_sibling_boundary_damages_full_new_bounds() {
    let viewport = Size::new(1000.0, 400.0);
    let wide_flag = Observable::new(false);
    let wide_for_view = wide_flag.clone();

    let mut h = Harness::builder()
        .legacy_pump()
        .size(viewport.width, viewport.height)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let wide = ctx.read(&wide_for_view);
                let children: Vec<Box<dyn AnyView>> = if wide {
                    (0..4)
                        .map(|_| {
                            Box::new(RectView::filled(Color::WHITE).size(200.0, 32.0))
                                as Box<dyn AnyView>
                        })
                        .collect()
                } else {
                    vec![Box::new(RectView::filled(Color::WHITE).size(200.0, 32.0))
                        as Box<dyn AnyView>]
                };
                // Chart-shaped: a wide RectView wrapped in
                // `.repaint_boundary()` — stable across both swaps, so
                // its slice should be a `cache_hit` on frame 2 and
                // contribute no damage.
                let chart_proxy: Box<dyn AnyView> = Box::new(
                    RectView::filled(Color::rgb(0x12, 0x18, 0x22))
                        .size(900.0, 280.0)
                        .repaint_boundary(),
                );
                // Scrub-shaped: HStack with .background(), no boundary.
                let scrub: Box<dyn AnyView> = Box::new(
                    HStack::new(children)
                        .spacing(8.0)
                        .alignment(VerticalAlignment::Center)
                        .padding_insets(EdgeInsets::symmetric(10.0, 16.0))
                        .background(RectView::filled(Color::rgba(0xff, 0xc0, 0x00, 0xff))),
                );
                DynView::new(Box::new(
                    VStack::new(vec![chart_proxy, scrub])
                        .spacing(8.0)
                        .alignment(HorizontalAlignment::Leading),
                ))
            }))
        });

    h.pump_until_idle();
    let mut tracker = PrimitiveDamageTracker::new();
    let (frame1_prims, frame1_ids, frame1_slices) = h.render_owned_recording();
    eprintln!(
        "[damage-trace] compact frame: {} primitives, {} slices",
        frame1_prims.len(),
        frame1_slices.len(),
    );
    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&frame1_prims, &frame1_ids, &frame1_slices),
        viewport,
    );

    wide_flag.set(true);
    h.pump_until_idle();
    let (frame2_prims, frame2_ids, frame2_slices) = h.render_owned_recording();
    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&frame2_prims, &frame2_ids, &frame2_slices),
        viewport,
    );
    eprintln!(
        "[damage-trace] wide frame:    {} primitives, {} slices; damage_rects={}; bounds={:?}",
        frame2_prims.len(),
        frame2_slices.len(),
        damage.rects().len(),
        damage.bounding_rect(),
    );
    for (i, rect) in damage.rects().iter().enumerate() {
        eprintln!("    rect[{i}] = {rect:?}");
    }

    let bounds = damage
        .bounding_rect()
        .expect("frame 2 should produce non-empty damage after the swap");
    assert!(
        bounds.size.width >= 600.0,
        "diff_segmented bounds width {} px should cover the new wide background (~856 px); \
         a width that only covers the OLD compact bounds (~232 px) means `diff_tail` failed \
         to mark the non-boundary scrub-widget subtree's new primitives as appearance damage",
        bounds.size.width,
    );
}
