//! A promoted boundary's raster snapshot holds whole pixels of the frame, and
//! is composited only where its texels are the frame's pixels.

use std::time::Duration;

use super::boundary_blocks::{
    assert_same_frame, frame_difference_beyond_a_step, gpu, hit_slice, reference,
};
use super::*;
use crate::layout::{Point, Rect, Transform2D};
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
/// pixel grid and is put back on it: over the whole physical pixels the
/// body's paint bounds reach, moved by a whole number of them.
///
/// The bodies here have paint bounds a quarter of a pixel off the grid. Drawn
/// from those bounds as they are, the snapshot holds the body a quarter of a
/// pixel from where the frame's pixels sample it, and the composite, which
/// samples between texels, mixes each pixel with its neighbour: the blue
/// column comes out as two columns of red and blue. One body lies three
/// quarters of a pixel off: it paints the pixel that holds its bounds' far
/// corner, which a snapshot only as long as the bounds, rounded up, leaves
/// out.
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
