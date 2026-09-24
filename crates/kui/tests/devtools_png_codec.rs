//! The devtools `Screenshot` command writes its capture with
//! `image::RgbaImage::save` (`crates/kui/src/app/window_task.rs`), which
//! picks the codec from the file extension. `image` is built png-only
//! (QA-05), so this guard pins that the PNG codec stays enabled under the
//! `devtools` feature.

#![cfg(feature = "devtools")]

use image::{Rgba, RgbaImage};

#[test]
fn devtools_screenshots_encode_and_decode_png() {
    let mut frame = RgbaImage::from_pixel(3, 2, Rgba([10, 20, 30, 255]));
    frame.put_pixel(2, 1, Rgba([200, 100, 50, 128]));
    let path =
        std::env::temp_dir().join(format!("kui-devtools-png-codec-{}.png", std::process::id()));
    frame
        .save(&path)
        .expect("devtools screenshots are written as PNG");
    let decoded = image::open(&path).expect("the PNG decodes").to_rgba8();
    let _ = std::fs::remove_file(&path);
    assert_eq!(decoded, frame);
}
