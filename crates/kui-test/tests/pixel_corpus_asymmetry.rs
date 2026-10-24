//! The pixel-golden corpus only guards against mirrored composites (GPU-15)
//! if a flipped frame cannot pass as a match. For every fixture at every
//! golden scale, the rendered frame must have visible content and must
//! differ from its own vertical and horizontal flips by far more than the
//! golden tolerance forgives.

#![cfg(feature = "pixels")]

use image::imageops::{flip_horizontal, flip_vertical};
use kui_test::golden_corpus::{
    GOLDEN_SCALES, asymmetric_corpus, golden_id, golden_renderer, render_fixture,
};
use kui_test::goldens::{PixelTolerance, diff_images};

/// A flip must change at least this multiple of the pixels the golden
/// tolerance forgives.
const MARGIN: u32 = 4;

#[test]
fn every_corpus_frame_is_visible_and_changes_under_flips() {
    let tolerance = PixelTolerance::GPU;
    let floor = tolerance.max_differing_pixels * MARGIN;
    for fixture in asymmetric_corpus() {
        for scale in GOLDEN_SCALES {
            let id = golden_id(&fixture, scale);
            let frame = render_fixture(&mut golden_renderer(), &fixture, scale);
            let painted = frame.pixels().filter(|pixel| pixel.0[3] > 0).count();
            assert!(painted > 0, "`{id}` rendered an empty frame");
            let vertical = diff_images(&frame, &flip_vertical(&frame), tolerance.channel);
            assert!(
                vertical.differing_pixels > floor,
                "`{id}` is vertically symmetric: a flip changes only {} pixels (need > {floor})",
                vertical.differing_pixels,
            );
            let horizontal = diff_images(&frame, &flip_horizontal(&frame), tolerance.channel);
            assert!(
                horizontal.differing_pixels > floor,
                "`{id}` is horizontally symmetric: a flip changes only {} pixels (need > {floor})",
                horizontal.differing_pixels,
            );
        }
    }
}

#[test]
fn corpus_ids_are_unique_and_file_name_safe() {
    let corpus = asymmetric_corpus();
    let mut ids: Vec<&str> = corpus.iter().map(|fixture| fixture.id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), corpus.len(), "duplicate fixture id");
    assert_eq!(
        corpus.len(),
        14,
        "the corpus has V0's 13 fixtures and the oracle plan's rounded rect"
    );
    for id in ids {
        assert!(
            id.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
            "fixture id `{id}` is not file-name safe",
        );
    }
}
