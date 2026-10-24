//! RP-8 (K4b-k): a rounded rect drawn a whole number of physical pixels
//! from another place shows the same pixels, that many pixels over.
//!
//! An antialiasing width taken from `fwidth` of the distance to the edge
//! fails this. The GPU takes that derivative across the two-by-two quad it
//! shades a pixel in, and the quads begin on the target's even pixels, so a
//! corner's edge pixels come out other than they do one pixel over: by up
//! to 58 levels of a channel here at 1x and 76 at 2x (measured at
//! `a47e7430`). `rounded_rect.wgsl` takes the width from the gradient of
//! the distance field at the pixel itself.
//!
//! Each frame is compared with the frame of the rects where they started,
//! moved by the same pixels, within one level of a channel (RP-8's bound),
//! at one and at two physical pixels to the logical one. A move of two
//! pixels on both axes is the control: it keeps every pixel in the same
//! place within its quad, so a width taken across the quad passes it too.

#![cfg(all(feature = "pixels", target_os = "macos"))]

use image::RgbaImage;
use image::imageops::crop_imm;
use kui::layout::{CornerRadii, Rect, Size};
use kui::render::{Primitive, RectPrimitive};
use kui::style::{Color, Stroke};
use kui_test::golden_corpus::golden_renderer;
use kui_test::goldens::diff_images;

/// The frame, in logical pixels.
const VIEW: Size = Size::new(48.0, 40.0);

/// Moves in physical pixels: three that change a pixel's place within its
/// quad, and the control, which does not.
const MOVES: [(u32, u32); 4] = [(1, 0), (0, 1), (1, 1), (2, 2)];

/// A blue fill with equal corners and a red stroke with four different
/// ones, `(dx, dy)` logical pixels from their place.
fn rounded_rects(dx: f32, dy: f32) -> Vec<Primitive> {
    vec![
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(6.0 + dx, 5.0 + dy, 20.0, 12.0))
                .fill(Color::BLUE)
                .corner_radii(CornerRadii::all(5.0)),
        ),
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(8.0 + dx, 21.0 + dy, 30.0, 14.0))
                .stroke(Stroke::new(Color::RED, 2.0))
                .corner_radii(CornerRadii::new(7.0, 2.0, 5.0, 3.0)),
        ),
    ]
}

/// The part of `image` from `(dx, dy)` on, two columns and two rows short
/// of its size: in a frame drawn `(dx, dy)` pixels over, the part that the
/// unmoved frame's own window, from `(0, 0)`, shows unmoved.
fn window(image: &RgbaImage, (dx, dy): (u32, u32)) -> RgbaImage {
    let (width, height) = image.dimensions();
    crop_imm(image, dx, dy, width - 2, height - 2).to_image()
}

#[test]
fn a_rounded_rect_moved_by_whole_pixels_shows_the_same_pixels_moved() {
    let mut failures = Vec::new();
    for scale in [1.0_f32, 2.0] {
        let mut renderer = golden_renderer();
        let mut frame =
            |dx: f32, dy: f32| renderer.render_to_image(&rounded_rects(dx, dy), &[], VIEW, scale);
        let still = window(&frame(0.0, 0.0), (0, 0));
        for (dx, dy) in MOVES {
            let moved = frame(dx as f32 / scale, dy as f32 / scale);
            let diff = diff_images(&still, &window(&moved, (dx, dy)), 1);
            if diff.differing_pixels > 0 {
                failures.push(format!(
                    "at {scale}x, moved ({dx}, {dy}) px: {} pixels differ by more than one \
                     level, the most by {}, the first at {:?} of the unmoved frame",
                    diff.differing_pixels, diff.max_channel_delta, diff.first_difference
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
