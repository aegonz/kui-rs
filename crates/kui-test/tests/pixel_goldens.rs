//! Pixel goldens for the asymmetric corpus (KUI v2 V0).
//!
//! Captured on macOS Metal after the swash 0.2.10 bump. See
//! `kui_test::golden_corpus` for what each fixture covers and which goldens
//! encode known defects. Refresh after review with
//! `KUI_UPDATE_GOLDEN=1 cargo test -p kui-test --features pixels --test pixel_goldens`.
//!
//! macOS only: the goldens are Metal output. Other backends (lavapipe,
//! WARP) rasterize edges differently.

#![cfg(all(feature = "pixels", target_os = "macos"))]

use kui_test::golden_corpus::{
    GOLDEN_SCALES, asymmetric_corpus, golden_id, golden_renderer, render_fixture,
};
use kui_test::goldens::{PixelTolerance, assert_pixel_golden};

#[test]
fn asymmetric_corpus_matches_pixel_goldens() {
    for fixture in asymmetric_corpus() {
        for scale in GOLDEN_SCALES {
            let frame = render_fixture(&mut golden_renderer(), &fixture, scale);
            assert_pixel_golden(&golden_id(&fixture, scale), &frame, PixelTolerance::GPU);
        }
    }
}
