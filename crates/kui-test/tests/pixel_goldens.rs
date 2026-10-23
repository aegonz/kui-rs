//! Pixel goldens for the asymmetric corpus (KUI v2 V0).
//!
//! Captured on macOS Metal after the swash 0.2.10 bump. See
//! `kui_test::golden_corpus` for what each fixture covers and which goldens
//! encode known defects. Refresh after review with
//! `KUI_UPDATE_GOLDEN=1 cargo test -p kui-test --features pixels --test pixel_goldens`.
//! A refresh writes no golden the CPU oracle rejects, unless its fixture
//! lists a known defect (`golden_corpus::oracle_verdict`).
//!
//! macOS only: the goldens are Metal output. Other backends (lavapipe,
//! WARP) rasterize edges differently.

#![cfg(all(feature = "pixels", target_os = "macos"))]

use image::RgbaImage;
use kui_test::golden_corpus::{
    GOLDEN_SCALES, GoldenFixture, assert_corpus_golden, asymmetric_corpus, golden_renderer,
    render_fixture,
};
use kui_test::goldens::{PixelTolerance, diff_images};
use kui_test::pixels::PixelRenderer;

/// One frame of `fixture` at `scale`, drawn by `renderer`.
fn render_frame(renderer: &mut PixelRenderer, fixture: &GoldenFixture, scale: f32) -> RgbaImage {
    renderer.render_to_image(
        &fixture.primitives,
        &fixture.boundary_slices,
        fixture.logical_size,
        scale,
    )
}

#[test]
fn asymmetric_corpus_matches_pixel_goldens() {
    for fixture in asymmetric_corpus() {
        for scale in GOLDEN_SCALES {
            let frame = render_fixture(&mut golden_renderer(), &fixture, scale);
            assert_corpus_golden(&fixture, scale, &frame);
        }
    }
}

/// GPU-16 (present-path review PF-9), and the arbiter for the re-baselined
/// `adjacent_boundary_slices` goldens: a boundary annotation must not change
/// what a frame shows. Two adjacent cached slices, rendered for as many
/// frames as the fixture asks, show exactly what the same primitives show
/// with no slice at all, and both squares are there.
///
/// Before the fix the second slice kept no retained geometry (its only
/// batch had coalesced into the first slice's), so it was missing from the
/// first replay frame on, and the goldens recorded that.
#[test]
fn adjacent_cached_slices_show_what_the_same_primitives_show_unsliced() {
    let fixture = asymmetric_corpus()
        .into_iter()
        .find(|fixture| fixture.id == "adjacent_boundary_slices")
        .expect("the corpus has the adjacent-slices fixture");
    assert!(fixture.frames >= 3, "the fixture reaches a replay frame");
    for scale in GOLDEN_SCALES {
        let sliced = render_fixture(&mut golden_renderer(), &fixture, scale);
        let unsliced = golden_renderer().render_to_image(
            &fixture.primitives,
            &[],
            fixture.logical_size,
            scale,
        );
        let diff = diff_images(&unsliced, &sliced, PixelTolerance::EXACT.channel);
        assert_eq!(
            diff.differing_pixels, 0,
            "at {scale}x the sliced frame differs from the unsliced one: {diff:?}"
        );
        let at = |x: f32, y: f32| sliced.get_pixel((x * scale) as u32, (y * scale) as u32).0;
        assert_eq!(at(8.0, 8.0), [255, 0, 0, 255], "the red square at {scale}x");
        assert_eq!(
            at(48.0, 8.0),
            [0, 255, 0, 255],
            "the green square at {scale}x"
        );
    }
}

/// The arbiter for the `raster_promotion` goldens: a raster snapshot must
/// not change what a frame shows. The fixture's boundary is populated, hit
/// three times (the third hit captures its snapshot) and composited from the
/// snapshot in the frames after that, the last of which is compared. That
/// frame is composited from the snapshot: the renderer's
/// `raster_composites` rises by one across it (K4b-o). It shows what the
/// same primitives show with no slice at all, within one step of a channel
/// at the line's antialiased pixels, at both scales.
#[test]
fn a_promoted_boundary_shows_what_the_same_primitives_show_unsliced() {
    let fixture = asymmetric_corpus()
        .into_iter()
        .find(|fixture| fixture.id == "raster_promotion")
        .expect("the corpus has the raster-promotion fixture");
    assert!(
        fixture.frames >= 5,
        "the fixture reaches a composited frame"
    );
    for scale in GOLDEN_SCALES {
        let mut renderer = golden_renderer();
        for _ in 1..fixture.frames {
            let _ = render_frame(&mut renderer, &fixture, scale);
        }
        let before = renderer.raster_composites();
        let composited = render_frame(&mut renderer, &fixture, scale);
        assert_eq!(
            renderer.raster_composites() - before,
            1,
            "at {scale}x the compared frame is composited from the snapshot"
        );
        let unsliced = golden_renderer().render_to_image(
            &fixture.primitives,
            &[],
            fixture.logical_size,
            scale,
        );
        let diff = diff_images(&unsliced, &composited, 1);
        assert_eq!(
            diff.differing_pixels, 0,
            "at {scale}x the composited frame differs from the unsliced one: {diff:?}"
        );
    }
}
