//! End-to-end coverage for `.repaint_boundary()` INSIDE a `ScrollView`
//! clip (audit C-020).
//!
//! Pre-C-020, `RenderContext::with_repaint_boundary_slice` suppressed
//! slice recording whenever the clip stack was non-empty, because
//! `pop_clip` drained every primitive recorded since the matching push
//! into one `Primitive::Group` — a flat `start..end` slice would have
//! pointed at garbage. ScrollView and VirtualGrid both `push_clip`
//! around ALL their content, so wrapping a row/cell in a
//! `RepaintBoundary` inside any scrollable silently no-opped (token
//! `None`): no damage-skip, no GPU geometry replay, no raster
//! promotion — and a cache-valid boundary replayed under a drifted
//! scroll transform emitted its captured-position bytes with the
//! translate delta annotation dropped on the floor.
//!
//! Post-C-020, `pop_clip` preserves each boundary slice as its own
//! clipped group and remaps the slice to cover it, so:
//! 1. a boundary inside a ScrollView records a slice (token `Some`),
//! 2. a quiet frame replays it with `cache_hit = true`,
//! 3. that cache-hit frame produces ZERO damage, and
//! 4. scrolling still moves the content (drift under a clip degrades
//!    to a cache miss + re-capture, never a frozen replay).

use kui::component::layout::VStack;
use kui::component::primitives::RectView;
use kui::component::{AnyView, VisualModifiers};
use kui::composites::ScrollView;
use kui::damage::PrimitiveDamageTracker;
use kui::frame::Lane;
use kui::layout::Size;
use kui::render::{Primitive, RecordedPrimitives};
use kui::style::Color;
use kui_test::Harness;

const VIEWPORT_W: f32 = 400.0;
const VIEWPORT_H: f32 = 300.0;

/// A vertical scroller whose content is taller than the viewport, with
/// the FIRST row wrapped in a repaint boundary. The boundary row is
/// fully visible at scroll offset zero.
fn scroll_with_boundary_row() -> Box<dyn AnyView> {
    Box::new(ScrollView::vertical(VStack::new((
        RectView::filled(Color::RED)
            .size(VIEWPORT_W, 80.0)
            .repaint_boundary(),
        RectView::filled(Color::GREEN).size(VIEWPORT_W, 600.0),
    ))))
}

fn settled_harness() -> Harness {
    let mut h = Harness::new(|| scroll_with_boundary_row());
    h.pump_until_idle();
    h.resize(VIEWPORT_W, VIEWPORT_H);
    // The settle's frames capture the boundary (a miss).
    h.pump_until_idle();
    h
}

/// Run a quiet frame, one a window draws when something outside the tree
/// asks for it, and check that it is a new frame: a slot that publishes
/// nothing leaves the last frame captured, so every later read would look
/// at that frame again.
#[track_caller]
fn quiet_frame(h: &mut Harness, label: &str) {
    let published = h.frames_rendered();
    h.request_frame(Lane::Paint);
    h.pump();
    assert_eq!(
        h.frames_rendered(),
        published + 1,
        "{label}: the quiet frame must be a new frame, not the last one read again",
    );
}

/// World-space bounds of every red leaf rect, recursing through clip
/// groups. The boundary row is the only red content in the fixture.
fn red_rect_origins(primitives: &[Primitive]) -> Vec<(f32, f32)> {
    fn walk(primitives: &[Primitive], out: &mut Vec<(f32, f32)>) {
        for primitive in primitives {
            match primitive {
                Primitive::Rect(rect) => {
                    let fill_is_red = rect
                        .fill
                        .as_ref()
                        .is_some_and(|paint| paint.as_solid() == Some(Color::RED));
                    if fill_is_red {
                        let origin = rect.world_bounds().origin;
                        out.push((origin.x, origin.y));
                    }
                }
                Primitive::Group(group) => walk(&group.primitives, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(primitives, &mut out);
    out
}

/// Headline (audit C-020): a `RepaintBoundary` inside a ScrollView clip
/// must record a slice — pre-fix the clip gate suppressed it and the
/// entire slice-dependent GPU pipeline was structurally unreachable
/// inside any scrollable.
#[test]
fn boundary_inside_scroll_view_records_a_slice() {
    let mut h = settled_harness();

    let (_prims, _ids, slices) = h.render_owned_recording();
    assert!(
        !slices.is_empty(),
        "a RepaintBoundary inside a ScrollView clip must record a \
         BoundarySlice; an empty slice list means the clip gate is still \
         suppressing slice emission (audit C-020)",
    );
}

/// A quiet frame after the capture must replay the boundary cache
/// (`cache_hit = true` on the recorded slice).
#[test]
fn quiet_frame_inside_scroll_view_hits_the_boundary_cache() {
    let mut h = settled_harness();
    // A quiet frame: nothing changed since the capture.
    quiet_frame(&mut h, "quiet frame");

    let (_prims, _ids, slices) = h.render_owned_recording();
    assert!(
        !slices.is_empty(),
        "quiet frame must still record the boundary's slice; got none",
    );
    assert!(
        slices.iter().all(|slice| slice.cache_hit),
        "a no-change frame must replay the clipped boundary from cache \
         (cache_hit = true); slices={slices:?}",
    );
}

/// The damage payoff: diffing two identical quiet frames through the
/// segmented tracker must yield zero damage, with the cache-hit slice
/// letting the tracker skip the per-primitive diff for the boundary's
/// range entirely.
#[test]
fn quiet_frame_cache_hit_slice_produces_zero_damage() {
    let mut h = settled_harness();

    quiet_frame(&mut h, "first quiet frame");
    let (prims_a, ids_a, slices_a) = h.render_owned_recording();
    quiet_frame(&mut h, "second quiet frame");
    let (prims_b, ids_b, slices_b) = h.render_owned_recording();
    assert!(
        slices_b.iter().all(|slice| slice.cache_hit),
        "second quiet frame must be a cache hit; slices={slices_b:?}",
    );

    let viewport = Size::new(VIEWPORT_W, VIEWPORT_H);
    let mut tracker = PrimitiveDamageTracker::new();
    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&prims_a, &ids_a, &slices_a),
        viewport,
    );
    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&prims_b, &ids_b, &slices_b),
        viewport,
    );
    assert!(
        damage.is_empty(),
        "two identical quiet frames with a cache-hit clipped boundary \
         slice must produce zero damage; got {damage:?}",
    );
}

/// Pixel pin (audit C-020): boundary content overflowing the scroll
/// viewport must stay clipped on EVERY frame flavor — the cache-miss
/// capture, the snapshot-tessellation frame, and the retained
/// GPU-geometry replay frame (which clips via the slice wrapper's
/// scissor rather than a clip group in the stream).
#[cfg(feature = "pixels")]
mod pixel_pins {
    use kui::component::primitives::RectView;
    use kui::component::{AnyView, LayoutModifiers, VisualModifiers};
    use kui::composites::ScrollView;
    use kui::style::Color;
    use kui_test::Harness;

    const WINDOW: f32 = 200.0;
    const SCROLL_VIEWPORT_H: f32 = 100.0;
    const CONTENT_H: f32 = 400.0;

    fn red_dominant(pixel: &image::Rgba<u8>) -> bool {
        let [r, g, b, a] = pixel.0;
        a > 128 && r > 100 && r > g.saturating_mul(2) && r > b.saturating_mul(2)
    }

    /// Vertical span (max - min row) of red-dominant pixels.
    fn red_row_span(img: &image::RgbaImage) -> Option<(u32, u32)> {
        let mut min_y = None;
        let mut max_y = None;
        for (_, y, pixel) in img.enumerate_pixels() {
            if red_dominant(pixel) {
                min_y = Some(min_y.map_or(y, |m: u32| m.min(y)));
                max_y = Some(max_y.map_or(y, |m: u32| m.max(y)));
            }
        }
        Some((min_y?, max_y?))
    }

    #[test]
    fn overflowing_boundary_content_stays_clipped_across_cache_states() {
        let mut h = Harness::builder()
            .size(WINDOW, WINDOW)
            .build(|| -> Box<dyn AnyView> {
                Box::new(
                    ScrollView::vertical(
                        RectView::filled(Color::RED)
                            .size(WINDOW, CONTENT_H)
                            .repaint_boundary(),
                    )
                    .frame_size(WINDOW, SCROLL_VIEWPORT_H),
                )
            });

        // Frame 1: cache-miss capture. Frame 2: framework cache hit,
        // GPU snapshot (tessellate + mirror into retained slots).
        // Frame 3: framework cache hit, GPU replay from retained slots
        // (scissor comes from the slice wrapper's clip).
        // Frame 1 is the harness's first frame, which captures the
        // boundary. Its geometry moves the root from the zero-size Compact
        // class to Regular, and that size-class change asks for one more
        // frame, which replays the capture, so the pin does not settle
        // first. Frames 2 and 3 are each asked for as a quiet frame. Frame 2
        // is also that follow-up frame, so a lost request shows at frame 3.
        // `render_to_image` draws the captured frame, so each frame's cache
        // state is checked before its pixels.
        h.pump();
        assert_eq!(
            h.frames_rendered(),
            1,
            "cache-miss capture: the harness's first slot must publish its first frame",
        );
        let frames = [
            ("cache-miss capture", false),
            ("GPU snapshot", true),
            ("GPU slot replay", true),
        ];
        for (frame, (label, cache_hit)) in frames.into_iter().enumerate() {
            if frame > 0 {
                super::quiet_frame(&mut h, label);
            }
            let in_cache_state = h.inspect_frame(|recorded| {
                let slices = recorded.boundary_slices();
                !slices.is_empty() && slices.iter().all(|slice| slice.cache_hit == cache_hit)
            });
            assert!(
                in_cache_state,
                "{label}: the frame must record the boundary's slice with cache_hit = {cache_hit}",
            );
            let img = h.render_to_image();
            let (min_y, max_y) = red_row_span(&img)
                .unwrap_or_else(|| panic!("{label}: the red boundary row must be visible"));
            let span = max_y - min_y;
            assert!(
                // 100px viewport + a couple of rows of AA slack.
                span <= SCROLL_VIEWPORT_H as u32 + 2,
                "{label}: red content must be clipped to the {SCROLL_VIEWPORT_H}px \
                 scroll viewport; got rows {min_y}..={max_y} (span {span}) — \
                 content bleeding past the viewport means the slice lost its \
                 clip (audit C-020)",
            );
        }
    }
}

/// Correctness pin: scrolling must MOVE the boundary-wrapped content.
/// A cache-valid boundary whose outer transform drifted while inside a
/// clip must degrade to a re-capture (cache miss) — never replay its
/// captured-position bytes (the pre-C-020 tokenless replay dropped the
/// translate-delta annotation and froze the row on screen).
#[test]
fn scrolling_moves_boundary_wrapped_content() {
    let mut h = settled_harness();

    let before = red_rect_origins(&h.render());
    assert!(
        !before.is_empty(),
        "fixture must render the red boundary row before scrolling",
    );

    // Wheel-scroll down by 40 logical px over the scroller — the 80px
    // boundary row stays partially visible (world y in -40..40).
    h.scroll(0.0, -40.0, VIEWPORT_W / 2.0, VIEWPORT_H / 2.0);
    h.pump_until_idle();

    let after = red_rect_origins(&h.render());
    assert!(
        !after.is_empty(),
        "the red boundary row starts 80px tall at y=0 and must still be \
         partially visible after a 40px scroll",
    );
    let min_y_before = before.iter().map(|&(_, y)| y).fold(f32::INFINITY, f32::min);
    let min_y_after = after.iter().map(|&(_, y)| y).fold(f32::INFINITY, f32::min);
    assert!(
        min_y_after < min_y_before - 1.0,
        "scrolling down must move the boundary row up on screen: \
         min_y_before={min_y_before}, min_y_after={min_y_after} — equal \
         positions mean the boundary replayed frozen captured-position \
         bytes under the scroll transform (audit C-020)",
    );
}
