//! A promoted boundary's raster snapshot holds every whole pixel of the frame
//! its body colours, and is composited only where its texels are the frame's
//! pixels.

use std::time::Duration;

use super::boundary_blocks::{
    assert_same_frame, frame_difference_beyond_a_step, gpu, hit_slice, reference,
};
use super::*;
use crate::layout::{CornerRadii, Point, Rect, Transform2D};
use crate::render::primitives::{GroupPrimitive, PathCommand, PathPrimitive, RectPrimitive};
use crate::style::{Color, Stroke};

/// A red rect whose bounds lie a quarter of a pixel off the pixel grid, with
/// a blue column one pixel wide in it, `(dx, dy)` from where the tests
/// capture it. Every pixel it paints is opaque and of one colour, and no
/// edge of it passes through a pixel's centre.
fn rects_between_pixels(dx: f32, dy: f32) -> Vec<Primitive> {
    vec![
        Primitive::filled_rect(
            Rect::from_xywh(60.25 + dx, 10.25 + dy, 20.0, 12.0),
            Color::RED,
        ),
        Primitive::filled_rect(
            Rect::from_xywh(65.25 + dx, 10.25 + dy, 1.0, 12.0),
            Color::BLUE,
        ),
    ]
}

/// [`rects_between_pixels`] three quarters of a pixel off the grid instead
/// of a quarter. The red rect's bounds, 60.75 to 80.75, end in a pixel whose
/// centre they hold, so it paints column 80: the pixels it paints run one
/// past its left corner's pixel plus its width.
fn rects_three_quarters_off_the_grid(dx: f32, dy: f32) -> Vec<Primitive> {
    rects_between_pixels(dx + 0.5, dy + 0.5)
}

/// [`rects_between_pixels`] with a blue line one pixel wide down a whole
/// coordinate of the red rect: the line's own bounds end half a pixel either
/// side of it, and its two columns are antialiased against the red.
fn rects_and_a_line_between_pixels(dx: f32, dy: f32) -> Vec<Primitive> {
    let mut body = rects_between_pixels(dx, dy);
    body.push(Primitive::line(
        Point::new(72.0 + dx, 12.0 + dy),
        Point::new(72.0 + dx, 20.0 + dy),
        Stroke::new(Color::BLUE, 1.0),
    ));
    body
}

/// How many of the last frame's batches composite a raster snapshot, and how
/// many draw from the boundary buffers.
fn composited_and_replayed_batches(renderer: &UnifiedRenderer) -> (usize, usize) {
    let count = |wanted: fn(&DrawBatch) -> bool| {
        renderer
            .scratch_batches
            .iter()
            .filter(|batch| wanted(batch))
            .count()
    };
    (
        count(|batch| matches!(batch, DrawBatch::RasterCacheComposite { .. })),
        count(|batch| matches!(batch, DrawBatch::BoundaryGeometry { .. })),
    )
}

/// A snapshot is a picture of a boundary's retained geometry, and the
/// composite puts one texel of it on one pixel of the frame. That shows what
/// the geometry draws only when the picture was drawn on the frame's own
/// pixel grid and is put back on it: over every whole physical pixel the
/// body colours, moved by a whole number of them.
///
/// The bodies here have paint bounds a quarter of a pixel off the grid. Drawn
/// from those bounds as they are, the snapshot holds the body a quarter of a
/// pixel from where the frame's pixels sample it, and the composite, which
/// samples between texels, mixes each pixel with its neighbour: the blue
/// column comes out as two columns of red and blue. One body lies three
/// quarters of a pixel off: it paints the pixel that holds its bounds' far
/// corner, one past its first pixel plus its length rounded up. The
/// snapshot's margin for antialiased edges ([`GEOMETRY_REACH_PX`]) runs past
/// that pixel, and no body colours the margin's last one, so a snapshot one
/// pixel short there shows the same frame: the device-free tests of
/// `snapshot_size` pin how long a snapshot is.
///
/// [`GEOMETRY_REACH_PX`]: super::super::boundary_raster_cache::GEOMETRY_REACH_PX
///
/// Every frame is compared with the same primitives drawn where the boundary
/// stands, with no boundary at all. The boundary is populated, replayed
/// three times (the third replay captures the snapshot) and composited where
/// it was captured. Then it moves: by a whole number of pixels, where the
/// snapshot is composited; by half a pixel more, where no texel is a pixel
/// and its geometry is replayed; and on to whole pixels again, where the
/// snapshot the third replay made is composited once more.
///
/// The frames are compared exactly, but for the composited ones of the body
/// with a line: its antialiased pixels may be a step of a channel away
/// ([`frame_difference_beyond_a_step`]). Sampled between texels they are
/// more than a hundred steps away.
#[test]
fn a_snapshot_is_composited_only_where_its_texels_are_the_frame_s_pixels() {
    type Body = fn(f32, f32) -> Vec<Primitive>;

    let Some(fixture) = gpu() else { return };
    let bodies: [(&str, Body, usize, bool); 3] = [
        ("opaque rects", rects_between_pixels, 1, false),
        (
            "opaque rects three quarters off",
            rects_three_quarters_off_the_grid,
            1,
            false,
        ),
        ("rects and a line", rects_and_a_line_between_pixels, 2, true),
    ];
    let mut failures = Vec::new();
    for (what, body, segments, antialiased) in bodies {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(Duration::MAX);
        let primitives = body(0.0, 0.0);
        let slice = hit_slice(0..primitives.len());
        let id = slice.boundary_id;
        let mut check = |renderer: &mut UnifiedRenderer,
                         frame: &str,
                         delta: Option<(f32, f32)>,
                         batches: (usize, usize)| {
            let (dx, dy) = delta.unwrap_or_default();
            let want = reference(&fixture, &body(dx, dy));
            let slice = match delta {
                Some((dx, dy)) => drifted(slice, Transform2D::translate(dx, dy)),
                None => slice,
            };
            let got = render_drift_frame(&fixture, renderer, &primitives, &[slice]);
            let drawn = composited_and_replayed_batches(renderer);
            let difference = if antialiased && drawn.0 > 0 {
                frame_difference_beyond_a_step(&got, &want)
            } else {
                frame_difference(&got, &want)
            };
            if let Some(difference) = difference {
                failures.push(format!("{what}, {frame}: {difference}"));
            }
            if drawn != batches {
                failures.push(format!(
                    "{what}, {frame}: {drawn:?} batches composite a snapshot and replay \
                     geometry, expected {batches:?}"
                ));
            }
        };

        check(&mut renderer, "the populating frame", None, (0, 0));
        for frame in ["the first replay", "the second replay", "the third replay"] {
            check(&mut renderer, frame, None, (0, segments));
        }
        assert!(
            renderer.boundary_raster_cache.contains(id),
            "{what}: the third replay captured the snapshot"
        );
        let captured_in = renderer
            .boundary_raster_cache
            .get(id)
            .map(|s| s.captured_frame);
        check(
            &mut renderer,
            "composited where it was captured",
            None,
            (1, 0),
        );
        check(
            &mut renderer,
            "moved by whole pixels",
            Some((30.0, 7.0)),
            (1, 0),
        );
        check(
            &mut renderer,
            "moved by half a pixel more",
            Some((30.5, 7.0)),
            (0, segments),
        );
        check(
            &mut renderer,
            "moved on to whole pixels",
            Some((31.0, 8.0)),
            (1, 0),
        );
        assert_eq!(
            renderer
                .boundary_raster_cache
                .get(id)
                .map(|s| s.captured_frame),
            captured_in,
            "{what}: the snapshot the third replay made, kept through the moves"
        );
        assert_eq!(renderer.boundary_populations, 1, "{what}");
        assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The same at two physical pixels to the logical one: a snapshot holds
/// whole physical pixels, so a move by half a logical pixel is a move by a
/// whole pixel of the frame, and the snapshot is composited there. A move by
/// a quarter of a logical pixel is not.
#[test]
fn at_scale_two_a_snapshot_is_composited_after_a_move_by_half_a_logical_pixel() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let (width, height) = DRIFT_VIEWPORT;
    // The body at an eighth of a logical pixel off the grid: a quarter of a
    // physical one.
    let body = |dx: f32| {
        vec![
            Primitive::filled_rect(Rect::from_xywh(20.125 + dx, 5.125, 20.0, 12.0), Color::RED),
            Primitive::filled_rect(Rect::from_xywh(25.125 + dx, 5.125, 0.5, 12.0), Color::BLUE),
        ]
    };
    let frame = |renderer: &mut UnifiedRenderer,
                 primitives: &[Primitive],
                 slices: &[crate::render::BoundarySlice]| {
        let (texture, view) = scissor_test_target(&fixture, width, height);
        render_scissor_test_frame_at_scale(
            &fixture,
            renderer,
            &texture,
            &view,
            primitives,
            slices,
            Size::new(width as f32, height as f32),
            2.0,
        );
        read_target_rgba(&fixture, &texture, width, height)
    };
    let primitives = body(0.0);
    let slice = hit_slice(0..primitives.len());
    for (what, dx, batches) in [
        ("the populating frame", 0.0, (0, 0)),
        ("the first replay", 0.0, (0, 1)),
        ("the second replay", 0.0, (0, 1)),
        ("the third replay", 0.0, (0, 1)),
        ("composited where it was captured", 0.0, (1, 0)),
        ("moved by half a logical pixel", 10.5, (1, 0)),
        ("moved by a quarter of one more", 10.75, (0, 1)),
    ] {
        let want = frame(&mut reference_renderer(&fixture), &body(dx), &[]);
        let moved = if dx == 0.0 {
            slice
        } else {
            drifted(slice, Transform2D::translate(dx, 0.0))
        };
        let got = frame(&mut renderer, &primitives, &[moved]);
        assert_same_frame(&got, &want, what);
        assert_eq!(
            composited_and_replayed_batches(&renderer),
            batches,
            "{what}"
        );
    }
    assert_eq!(renderer.boundary_populations, 1);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// A red path of two segments, stroked 3 px wide, `(dx, dy)` from where the
/// test captures it: a miter join at (40, 10), butt caps at (20, 10) and at
/// (30, 22). The stroke reaches past the path's points on every side but the
/// bottom, and the join's tip lies about 3.5 px from its point.
fn stroked_path(dx: f32, dy: f32) -> Vec<Primitive> {
    vec![Primitive::Path(
        PathPrimitive::new(vec![
            PathCommand::MoveTo(Point::new(20.0 + dx, 10.0 + dy)),
            PathCommand::LineTo(Point::new(40.0 + dx, 10.0 + dy)),
            PathCommand::LineTo(Point::new(30.0 + dx, 22.0 + dy)),
        ])
        .stroke(Stroke::new(Color::RED, 3.0)),
    )]
}

/// A blue rect with rounded corners on whole coordinates: its antialiased
/// edge colours the pixels just outside its bounds.
fn rounded_rect(dx: f32, dy: f32) -> Vec<Primitive> {
    vec![Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(20.0 + dx, 10.0 + dy, 20.0, 10.0))
            .fill(Color::BLUE)
            .corner_radii(CornerRadii::all(3.0)),
    )]
}

/// A blue line 2 px wide along a whole coordinate: its bounds end at its
/// stroke's edges, and its antialiased edge colours the pixels past them.
fn line_on_a_whole_coordinate(dx: f32, dy: f32) -> Vec<Primitive> {
    vec![Primitive::line(
        Point::new(20.0 + dx, 15.0 + dy),
        Point::new(40.0 + dx, 15.0 + dy),
        Stroke::new(Color::BLUE, 2.0),
    )]
}

/// What a body draws reaches past its paint bounds: a path's are those of
/// its points, and its stroke lies half its width to either side of them
/// and farther at a miter join; and every pipeline that antialiases an edge
/// colours pixels past the outline it draws. A snapshot of the paint bounds
/// alone would leave all of that out of the composited frame: the stroke's
/// ink past the points, and the edge pixels of the rounded rect and of the
/// line.
///
/// Each body is a boundary of its own, at one and at two physical pixels to
/// the logical one. Its frames are compared with the same primitives drawn
/// with no boundary: the replays exactly, the composited frames within a
/// step ([`frame_difference_beyond_a_step`]). The bodies move by an even
/// number of physical pixels: a rounded rect's antialiased edge depends on
/// which pixels the GPU shades together, in two-by-two quads, and its
/// snapshot is composited only after an even move
/// ([`a_snapshot_of_a_rounded_rect_is_composited_only_an_even_number_of_pixels_away`]).
#[test]
fn a_snapshot_holds_what_its_body_draws_past_its_paint_bounds() {
    type Body = fn(f32, f32) -> Vec<Primitive>;

    let Some(fixture) = gpu() else { return };
    let (width, height) = DRIFT_VIEWPORT;
    let frame = |renderer: &mut UnifiedRenderer,
                 primitives: &[Primitive],
                 slices: &[crate::render::BoundarySlice],
                 scale: f32| {
        let (texture, view) = scissor_test_target(&fixture, width, height);
        render_scissor_test_frame_at_scale(
            &fixture,
            renderer,
            &texture,
            &view,
            primitives,
            slices,
            Size::new(width as f32, height as f32),
            scale,
        );
        read_target_rgba(&fixture, &texture, width, height)
    };
    let bodies: [(&str, Body); 3] = [
        ("a stroked path", stroked_path),
        ("a rounded rect", rounded_rect),
        ("a line", line_on_a_whole_coordinate),
    ];
    let mut failures = Vec::new();
    for scale in [1.0, 2.0] {
        for (what, body) in bodies {
            let (mut renderer, errors) = renderer_with_error_counter(&fixture);
            renderer.set_population_budget(Duration::MAX);
            let primitives = body(0.0, 0.0);
            let slice = hit_slice(0..primitives.len());
            for (frame_name, delta, batches) in [
                ("the populating frame", None, (0, 0)),
                ("the first replay", None, (0, 1)),
                ("the second replay", None, (0, 1)),
                ("the third replay", None, (0, 1)),
                ("composited where it was captured", None, (1, 0)),
                ("moved by whole pixels", Some((30.0, 8.0)), (1, 0)),
            ] {
                let (dx, dy) = delta.unwrap_or_default();
                let want = frame(&mut reference_renderer(&fixture), &body(dx, dy), &[], scale);
                let slice = match delta {
                    Some((dx, dy)) => drifted(slice, Transform2D::translate(dx, dy)),
                    None => slice,
                };
                let got = frame(&mut renderer, &primitives, &[slice], scale);
                let drawn = composited_and_replayed_batches(&renderer);
                let difference = if drawn.0 > 0 {
                    frame_difference_beyond_a_step(&got, &want)
                } else {
                    frame_difference(&got, &want)
                };
                if let Some(difference) = difference {
                    failures.push(format!("{what} at {scale}x, {frame_name}: {difference}"));
                }
                if drawn != batches {
                    failures.push(format!(
                        "{what} at {scale}x, {frame_name}: {drawn:?} batches composite a \
                         snapshot and replay geometry, expected {batches:?}"
                    ));
                }
            }
            assert_eq!(renderer.boundary_populations, 1, "{what} at {scale}x");
            assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A GPU shades a triangle's fragments in two-by-two quads that begin on
/// the even pixels of the target, and a rounded rect's antialiased edge
/// takes its width from how its distance to the edge changes across the
/// quad. A snapshot whose first pixel is odd draws the body in other quads
/// than the frame does, and its edge pixels come out other than the frame
/// draws them, by up to 27 levels of a channel, wherever the snapshot is
/// composited an even number of pixels from where it was captured.
///
/// The rounded rect is captured one physical pixel right of
/// [`rounded_rect`]'s place, at one and at two physical pixels to the
/// logical one, and composited there.
#[test]
fn a_snapshot_begins_on_a_pixel_the_frame_s_quads_begin_on() {
    let Some(fixture) = gpu() else { return };
    let (width, height) = DRIFT_VIEWPORT;
    let frame = |renderer: &mut UnifiedRenderer,
                 primitives: &[Primitive],
                 slices: &[crate::render::BoundarySlice],
                 scale: f32| {
        let (texture, view) = scissor_test_target(&fixture, width, height);
        render_scissor_test_frame_at_scale(
            &fixture,
            renderer,
            &texture,
            &view,
            primitives,
            slices,
            Size::new(width as f32, height as f32),
            scale,
        );
        read_target_rgba(&fixture, &texture, width, height)
    };
    let mut failures = Vec::new();
    for scale in [1.0_f32, 2.0] {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(Duration::MAX);
        let primitives = rounded_rect(1.0 / scale, 0.0);
        let slice = hit_slice(0..primitives.len());
        let want = frame(&mut reference_renderer(&fixture), &primitives, &[], scale);
        for (frame_name, batches) in [
            ("the populating frame", (0, 0)),
            ("the first replay", (0, 1)),
            ("the second replay", (0, 1)),
            ("the third replay", (0, 1)),
            ("composited where it was captured", (1, 0)),
        ] {
            let got = frame(&mut renderer, &primitives, &[slice], scale);
            let drawn = composited_and_replayed_batches(&renderer);
            let difference = if drawn.0 > 0 {
                frame_difference_beyond_a_step(&got, &want)
            } else {
                frame_difference(&got, &want)
            };
            if let Some(difference) = difference {
                failures.push(format!("at {scale}x, {frame_name}: {difference}"));
            }
            if drawn != batches {
                failures.push(format!(
                    "at {scale}x, {frame_name}: {drawn:?} batches composite a snapshot and \
                     replay geometry, expected {batches:?}"
                ));
            }
        }
        assert_eq!(renderer.boundary_populations, 1, "at {scale}x");
        assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A snapshot begins on an even pixel, as the quads the GPU shades in do, so
/// a rounded rect's edge in it is the frame's wherever the snapshot is
/// composited an even number of physical pixels from where it was captured.
/// Composited an odd number away, on either axis, its texels lie on other
/// quads than the frame draws the body on, and the edge pixels differ by up
/// to 27 levels of a channel. A snapshot that holds a rounded rect is
/// composited only after an even move, and any other whole move replays the
/// retained geometry, which draws the edge as the frame does.
///
/// [`rounded_rect`] at one and at two physical pixels to the logical one,
/// moved by even and by odd numbers of physical pixels. The replays are
/// compared exactly, the composited frames within a step
/// ([`frame_difference_beyond_a_step`]).
#[test]
fn a_snapshot_of_a_rounded_rect_is_composited_only_an_even_number_of_pixels_away() {
    let Some(fixture) = gpu() else { return };
    let (width, height) = DRIFT_VIEWPORT;
    let frame = |renderer: &mut UnifiedRenderer,
                 primitives: &[Primitive],
                 slices: &[crate::render::BoundarySlice],
                 scale: f32| {
        let (texture, view) = scissor_test_target(&fixture, width, height);
        render_scissor_test_frame_at_scale(
            &fixture,
            renderer,
            &texture,
            &view,
            primitives,
            slices,
            Size::new(width as f32, height as f32),
            scale,
        );
        read_target_rgba(&fixture, &texture, width, height)
    };
    let mut failures = Vec::new();
    for scale in [1.0_f32, 2.0] {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        renderer.set_population_budget(Duration::MAX);
        let primitives = rounded_rect(0.0, 0.0);
        let slice = hit_slice(0..primitives.len());
        // Each move in physical pixels.
        for (frame_name, moved_px, batches) in [
            ("the populating frame", None, (0, 0)),
            ("the first replay", None, (0, 1)),
            ("the second replay", None, (0, 1)),
            ("the third replay", None, (0, 1)),
            ("composited where it was captured", None, (1, 0)),
            (
                "moved by an even number of pixels",
                Some((60.0, 14.0)),
                (1, 0),
            ),
            ("moved by an odd number down", Some((60.0, 15.0)), (0, 1)),
            ("moved by an odd number across", Some((61.0, 14.0)), (0, 1)),
            (
                "moved by an odd number on both axes",
                Some((61.0, 15.0)),
                (0, 1),
            ),
            ("moved on by an even number", Some((62.0, 16.0)), (1, 0)),
        ] {
            let (dx, dy) = moved_px.map_or((0.0, 0.0), |(x, y): (f32, f32)| (x / scale, y / scale));
            let want = frame(
                &mut reference_renderer(&fixture),
                &rounded_rect(dx, dy),
                &[],
                scale,
            );
            let slice = match moved_px {
                Some(_) => drifted(slice, Transform2D::translate(dx, dy)),
                None => slice,
            };
            let got = frame(&mut renderer, &primitives, &[slice], scale);
            let drawn = composited_and_replayed_batches(&renderer);
            let difference = if drawn.0 > 0 {
                frame_difference_beyond_a_step(&got, &want)
            } else {
                frame_difference(&got, &want)
            };
            if let Some(difference) = difference {
                failures.push(format!("at {scale}x, {frame_name}: {difference}"));
            }
            if drawn != batches {
                failures.push(format!(
                    "at {scale}x, {frame_name}: {drawn:?} batches composite a snapshot and \
                     replay geometry, expected {batches:?}"
                ));
            }
        }
        assert_eq!(renderer.boundary_populations, 1, "at {scale}x");
        assert_eq!(renderer.boundary_raster_captures, 1, "at {scale}x");
        assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The raster cache keeps its snapshots within a byte budget, and a capture
/// that takes it past the budget evicts the snapshot composited least
/// recently: among snapshots all composited in the capture's frame, any one
/// of them, the new one too. The evicted boundary keeps its entry and
/// replays its retained geometry from then on, and no new snapshot of it is
/// captured while the entry lives. A new one would evict a snapshot that is
/// composited on every frame, whose boundary would queue a capture in turn:
/// a capture pass and a scratch texture every few frames for as long as the
/// boundaries stay on screen.
///
/// The budget holds two snapshots, and three boundaries of one size are
/// composited on every frame.
#[test]
fn a_boundary_whose_snapshot_was_evicted_replays_its_geometry() {
    use crate::render::layer::raster_cache_state::PROMOTION_THRESHOLD;

    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let square =
        |x: f32, color: Color| Primitive::filled_rect(Rect::from_xywh(x, 10.0, 20.0, 20.0), color);
    let a = hit_slice(0..1);
    let b = hit_slice(1..2);
    let c = hit_slice(2..3);
    let two = [square(10.0, Color::RED), square(60.0, Color::GREEN)];
    let three = [
        square(10.0, Color::RED),
        square(60.0, Color::GREEN),
        square(110.0, Color::BLUE),
    ];

    // A and B are populated, hit three times (the third captures them) and
    // composited.
    for _ in 0..=PROMOTION_THRESHOLD {
        render_drift_frame(&fixture, &mut renderer, &two, &[a, b]);
    }
    render_drift_frame(&fixture, &mut renderer, &two, &[a, b]);
    assert_eq!(
        composited_and_replayed_batches(&renderer),
        (2, 0),
        "A and B are composited"
    );
    assert_eq!(renderer.boundary_raster_captures, 2);
    let two_snapshots = renderer.boundary_raster_cache.total_bytes();
    renderer
        .boundary_raster_cache
        .set_budget_bytes_for_test(two_snapshots);

    // C is populated and hit three times: the third captures it, and the
    // budget keeps two of the three snapshots.
    for _ in 0..=PROMOTION_THRESHOLD {
        render_drift_frame(&fixture, &mut renderer, &three, &[a, b, c]);
    }
    assert_eq!(renderer.boundary_raster_captures, 3);
    assert_eq!(renderer.boundary_raster_cache.len(), 2);

    let want = reference(&fixture, &three);
    let mut drawn = Vec::new();
    for frame in 0..16 {
        let got = render_drift_frame(&fixture, &mut renderer, &three, &[a, b, c]);
        assert_same_frame(&got, &want, &format!("frame {frame} after C's capture"));
        drawn.push(composited_and_replayed_batches(&renderer));
    }
    assert_eq!(
        drawn,
        [(2, 1); 16],
        "two snapshots composited and the third boundary's geometry replayed, \
         frame by frame"
    );
    assert_eq!(
        renderer.boundary_raster_captures, 3,
        "no new snapshot is captured"
    );
    assert_eq!(renderer.boundary_populations, 3);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// `raster_composites` counts the batches the main passes composited from a
/// raster snapshot, so a test can tell which path drew a frame (K4b-o). The
/// boundary is populated, replayed three times (the third replay captures
/// the snapshot) and then composited from the snapshot twice: the count
/// stays at zero for four frames, then rises by one a frame.
#[test]
fn raster_composites_counts_the_snapshot_composites_the_main_passes_drew() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let primitives = rects_between_pixels(0.0, 0.0);
    let slice = hit_slice(0..primitives.len());
    let mut counts = Vec::new();
    for _ in 0..6 {
        let before = renderer.raster_composites();
        render_drift_frame(&fixture, &mut renderer, &primitives, &[slice]);
        let after = renderer.raster_composites();
        counts.push((after - before, after));
    }
    assert_eq!(counts, [(0, 0), (0, 0), (0, 0), (0, 0), (1, 1), (1, 2)]);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// A composite is counted when a main pass receives its batch, not when it
/// is queued: a frame that runs no main pass draws no composite and counts
/// none. `render` queues none in such a frame today, so the job is queued by
/// hand after the boundary is promoted, the way a hit of it queues one, and
/// the frame after it has a viewport with no height.
#[test]
fn raster_composites_counts_nothing_for_a_frame_without_a_main_pass() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let primitives = rects_between_pixels(0.0, 0.0);
    let slice = hit_slice(0..primitives.len());
    for _ in 0..5 {
        render_drift_frame(&fixture, &mut renderer, &primitives, &[slice]);
    }
    assert_eq!(
        renderer.raster_composites(),
        1,
        "the fifth frame composited"
    );

    let (width, height) = DRIFT_VIEWPORT;
    let mut batches = Vec::new();
    assert!(renderer.emit_raster_cache_composite(
        &slice,
        [0.0, 0.0],
        UnifiedVertex::NO_CLIP,
        Size::new(width as f32, height as f32),
        &mut batches,
    ));
    let (texture, view) = scissor_test_target(&fixture, width, height);
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &primitives,
        &[slice],
        Size::new(width as f32, 0.0),
    );
    assert!(
        renderer.scratch_boundary_raster_composite_jobs.is_empty(),
        "the frame without a main pass dropped the job"
    );
    assert_eq!(renderer.raster_composites(), 1);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// [`render_drift_frame`] with `damage`: the main passes draw only inside the
/// damage rects' scissors.
fn render_damaged_drift_frame(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    primitives: &[Primitive],
    slices: &[crate::render::BoundarySlice],
    damage: &[Rect],
) -> Vec<u8> {
    let (width, height) = DRIFT_VIEWPORT;
    let (texture, view) = scissor_test_target(fixture, width, height);
    let mut encoder = fixture
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kui damaged drift frame encoder"),
        });
    renderer.render(
        &mut encoder,
        &view,
        &texture,
        primitives,
        Size::new(width as f32, height as f32),
        1.0,
        Some(damage),
        slices,
    );
    fixture.queue.submit(std::iter::once(encoder.finish()));
    let _ = fixture.device.poll(wgpu::PollType::wait_indefinitely());
    renderer.finalize_frame();
    read_target_rgba(fixture, &texture, width, height)
}

/// A composite is counted when a main pass receives its batch, whether or
/// not the frame's damage leaves it a pixel to draw. The boundary sits under
/// a clip, so its composite is scissored to the clip. The sixth frame's one
/// damage rect lies below the clip: the frame queues the composite, draws
/// none of it, and counts it.
#[test]
fn raster_composites_counts_a_composite_the_damage_leaves_undrawn() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let primitives = vec![Primitive::Group(
        GroupPrimitive::with_primitives(rects_between_pixels(0.0, 0.0))
            .clip(Rect::from_xywh(50.0, 0.0, 40.0, 40.0)),
    )];
    let slice = hit_slice(0..primitives.len());
    let width = DRIFT_VIEWPORT.0;
    let mut rgba = Vec::new();
    for _ in 0..5 {
        rgba = render_drift_frame(&fixture, &mut renderer, &primitives, &[slice]);
    }
    assert_eq!(
        renderer.raster_composites(),
        1,
        "the fifth frame composited"
    );
    assert_eq!(paint_at(&rgba, width, 70, 15), Paint::Red);

    let rgba = render_damaged_drift_frame(
        &fixture,
        &mut renderer,
        &primitives,
        &[slice],
        &[Rect::from_xywh(0.0, 80.0, 20.0, 20.0)],
    );
    assert_eq!(
        composited_and_replayed_batches(&renderer),
        (1, 0),
        "the damaged frame queued the composite"
    );
    assert_eq!(
        paint_at(&rgba, width, 70, 15),
        Paint::Neither,
        "the damaged frame drew none of it"
    );
    assert_eq!(renderer.raster_composites(), 2);
    assert_eq!(errors.load(std::sync::atomic::Ordering::Relaxed), 0);
}
