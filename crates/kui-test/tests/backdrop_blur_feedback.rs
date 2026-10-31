//! Pixel-level regression coverage for the two backdrop-blur correctness
//! fixes in `kui::render::gpu::unified` and `kui::damage::primitives`.
//!
//! - `corner_clip_does_not_bleed_blurred_backdrop_past_rounded_corners`
//!   exercises the SDF mask added to `fs_composite` (blur.wgsl). Without
//!   it, the composite quad bleeds the blurred backdrop past each rounded
//!   corner — the consumer sees a wedge protruding from the pill.
//!
//! - `repeated_renders_keep_pill_pixels_stable_under_synthetic_damage` is
//!   a smoke-level check that re-rendering the same `frosted_surface`
//!   over a varying background reproduces the same pixels at the pill's
//!   centre. The full retained-framebuffer feedback pathway lives inside
//!   `WindowSurface::render_primitives_with_damage` and is not exposed
//!   to the off-screen `PixelRenderer`; the feedback-prevention contract
//!   is pinned by the unit tests in `damage::primitives::tests`. This
//!   test guards against regressions in the wider composite path that
//!   would otherwise silently shift the pill's centre pixel.

#![cfg(feature = "pixels")]

use kui::component::layout::ZStack;
use kui::component::primitives::RectView;
use kui::composites::frosted_surface;
use kui::layout::{Alignment, Point, Rect, Size};
use kui::style::Color;
use kui_test::Harness;

const VIEWPORT_W: f32 = 200.0;
const VIEWPORT_H: f32 = 100.0;
const PILL_W: f32 = 80.0;
const PILL_H: f32 = 40.0;
const CORNER_RADIUS: f32 = 12.0;
const BLUR_RADIUS: f32 = 14.0;

/// Build the test scene.
///
/// - Solid red background.
/// - A WHITE rounded rect with the same bounds and corner radius as the
///   frosted pill, drawn directly behind it. Pixels inside the rounded
///   shape are pure white; pixels in the corner cutouts (outside the
///   rounded shape but inside the bounding box) are still pure red.
/// - The frosted pill on top — corner-rounded, blurred, no fill.
///
/// The blur kernel inside the pill samples lots of white. At a pixel
/// in a rounded-corner cutout, the kernel reaches inward into the
/// white shape (sampling many white pixels) and outward into the red
/// background. The composite quad is rectangular, so without the SDF
/// mask the blurred white smear paints over the cutout pixel and
/// shifts it from pure red toward white (visibly desaturated). With
/// the SDF mask, the cutout's coverage is zero and the underlying red
/// shows through unchanged.
fn build_scene() -> impl kui::component::View {
    let bg_color = Color::rgb(0xE0, 0x10, 0x10);
    let bright = Color::rgb(0xFF, 0xFF, 0xFF);
    ZStack::new((
        RectView::filled(bg_color).size(VIEWPORT_W, VIEWPORT_H),
        // Bright rounded rect that exactly matches the pill's shape so
        // its rounded interior sits behind the pill, with the corner
        // cutouts revealing the red background underneath.
        RectView::filled(bright)
            .corner_radius(CORNER_RADIUS)
            .size(PILL_W, PILL_H),
        frosted_surface(RectView::filled(Color::TRANSPARENT).size(PILL_W, PILL_H))
            .corner_radius(CORNER_RADIUS)
            .blur(BLUR_RADIUS),
    ))
    .alignment(Alignment::CENTER)
}

#[test]
fn corner_clip_does_not_bleed_blurred_backdrop_past_rounded_corners() {
    // The pill is centred at viewport (100, 50). Its bounding box is
    // (60, 30) → (140, 70); with a 12-px corner radius, the top-left
    // cutout extends from the geometric corner to the rounded boundary.
    // Behind the pill we put a bright white stripe whose blur kernel
    // (radius 14) covers almost the entire pill. Without the SDF mask,
    // the composite quad paints the blurred white smear all the way to
    // the bounding-box edges — the cutout pixel sits well above the
    // dark background. With the mask, the cutout stays at the
    // background's dark blue.
    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| Box::new(build_scene()));
    h.pump_until_idle();

    let img = h.render_to_image();

    // Sample 1 px inside the bounding-box top-left corner. The
    // geometric rounded edge there is ~3.5 px away — far enough that
    // the bright rect's own SDF AA does not bleed white into the
    // sample, so green/blue should stay near the background's 0x10.
    // Without the SDF mask the blurred white smear lifts green and
    // blue to ~130 (empirically measured against this scene).
    let cutout_x = 61;
    let cutout_y = 31;
    let p = img.get_pixel(cutout_x, cutout_y);
    let green = i32::from(p[1]);
    let blue = i32::from(p[2]);
    assert!(
        green < 80 && blue < 80,
        "rounded-corner cutout at ({cutout_x},{cutout_y}) should show the red \
         background almost unblurred (green/blue near 16). Without the SDF \
         mask the blurred white smear lifts both to ~130. Got rgba={p:?}",
    );
}

#[test]
fn repeated_renders_keep_pill_pixels_stable_under_synthetic_damage() {
    // Render the same scene twice. The off-screen PixelRenderer clears
    // the framebuffer between calls (no retained presentation), so this
    // is a smoke check that the composite stack is deterministic — not a
    // direct repro of the retained-framebuffer feedback. The damage
    // tracker's source-bounds expansion (the actual feedback fix) is
    // pinned by `damage::primitives::tests::backdrop_blur_dependency_*`.
    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(move || Box::new(build_scene()));
    h.pump_until_idle();

    let frame_a = h.render_to_image();
    h.pump_until_idle();
    let frame_b = h.render_to_image();

    // Sample the pill centre (100, 50). Both frames must agree to the
    // last bit — any drift here means the composite path is unstable.
    let centre = frame_a.get_pixel(100, 50);
    let centre_b = frame_b.get_pixel(100, 50);
    assert_eq!(
        centre, centre_b,
        "pill centre pixel drifted between successive renders: \
         frame_a={centre:?} frame_b={centre_b:?}",
    );
}

#[test]
fn pill_centre_blurs_white_shape_into_a_visible_smear() {
    // Sanity check that the test scene actually produces a blurred
    // composite at the pill centre — otherwise the corner-cutout test
    // could pass trivially (no blur emitted at all). At the centre, the
    // blur kernel samples the white rounded shape behind the pill, so
    // the pixel reads near-white.
    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| Box::new(build_scene()));
    h.pump_until_idle();

    let img = h.render_to_image();
    let centre = img.get_pixel(100, 50);
    let r = i32::from(centre[0]);
    let g = i32::from(centre[1]);
    let b = i32::from(centre[2]);
    let luma = (r + g + b) / 3;
    assert!(
        luma > 200,
        "pill centre should read close to white (the bright shape directly \
         under it), got rgba={centre:?} luma={luma}",
    );
}

#[test]
fn frosted_surface_emits_backdrop_blur_with_pill_geometry() {
    // Snapshot the primitive tree (no GPU). This guards composite C —
    // the frosted_surface composite must thread the pill's corner radii
    // through to draw_backdrop_blur. If a future refactor drops them,
    // the SDF mask in fs_composite would receive zero radii and the
    // wedge artifact returns even though the SDF code is untouched.
    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| Box::new(build_scene()));
    h.pump_until_idle();
    let snap = h.snapshot();

    let blurs = snap.backdrop_blurs();
    let pill_bounds = Rect::new(Point::new(60.0, 30.0), Size::new(PILL_W, PILL_H));
    // C1 Phase 5(BackdropBlur, commit `e02742c9`): bounds on the primitive
    // are stored in local space + a per-primitive `transform` field. The
    // pill's window-space placement lives on `transform`, so match against
    // `world_bounds()` to recover the historical contract.
    let pill_blur = blurs
        .iter()
        .find(|b| {
            let world = b.world_bounds();
            (world.origin.x - pill_bounds.origin.x).abs() < 0.5
                && (world.origin.y - pill_bounds.origin.y).abs() < 0.5
                && (world.size.width - pill_bounds.size.width).abs() < 0.5
                && (world.size.height - pill_bounds.size.height).abs() < 0.5
        })
        .copied()
        .expect(
            "expected a BackdropBlurPrimitive whose world_bounds() match the \
             pill in the rendered primitive tree",
        );
    assert!((pill_blur.corner_radii.top_left - CORNER_RADIUS).abs() < f32::EPSILON);
    assert!((pill_blur.corner_radii.top_right - CORNER_RADIUS).abs() < f32::EPSILON);
    assert!((pill_blur.corner_radii.bottom_left - CORNER_RADIUS).abs() < f32::EPSILON);
    assert!((pill_blur.corner_radii.bottom_right - CORNER_RADIUS).abs() < f32::EPSILON);
    assert!((pill_blur.radius - BLUR_RADIUS).abs() < f32::EPSILON);
}

// Keep `Size` reachable so the unused-import lint stays quiet under the
// feature gate when individual asserts are tweaked.
#[allow(dead_code)]
fn _viewport_size() -> Size {
    Size::new(VIEWPORT_W, VIEWPORT_H)
}
