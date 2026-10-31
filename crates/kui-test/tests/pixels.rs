//! Pixel-rendering smoke tests for the `pixels` feature.
//!
//! These tests exercise [`Harness::render_to_image`], which uses wgpu's
//! software-fallback adapter to render a frame off-screen. The fallback
//! adapter (lavapipe on Linux, WARP on Windows, MoltenVK on macOS) is
//! ignored on systems where no compatible backend exists — those test
//! environments simply skip the file thanks to the cfg gate.

#![cfg(feature = "pixels")]

use kui::component::VisualModifiers;
use kui::component::layout::ZStack;
use kui::component::primitives::{RectView, TextView};
use kui::frame::Lane;
use kui::layout::Alignment;
use kui::style::Color;
use kui_test::Harness;

/// Run a quiet frame, one a window draws when something outside the tree
/// asks for it, and check that it replays every repaint boundary from the
/// boundary's cache. `render_to_image` renders the captured frame, so the
/// renderer sees a boundary's cache-hit replay and promotion paths only
/// through new frames that replay it.
#[track_caller]
fn quiet_frame_replaying_boundaries(h: &mut Harness, frame: usize) {
    let published = h.frames_rendered();
    h.request_frame(Lane::Paint);
    h.pump();
    assert_eq!(
        h.frames_rendered(),
        published + 1,
        "frame {frame}: the quiet frame must be a new frame, not the last one read again",
    );
    let replayed = h.inspect_frame(|recorded| {
        let slices = recorded.boundary_slices();
        !slices.is_empty() && slices.iter().all(|slice| slice.cache_hit)
    });
    assert!(
        replayed,
        "frame {frame}: the quiet frame must replay the boundary from its cache",
    );
}

#[test]
fn render_to_image_produces_a_nonempty_buffer() {
    let mut h = Harness::builder()
        .size(64.0, 64.0)
        .build(|| Box::new(RectView::filled(Color::RED).size(64.0, 64.0)));
    h.pump_until_idle();

    let img = h.render_to_image();
    assert_eq!(img.width(), 64);
    assert_eq!(img.height(), 64);
    // Sample the centre pixel. Software fallbacks aren't pixel-perfect
    // colour-accurate (no sRGB conformance on lavapipe etc.), so we
    // only assert "non-zero alpha and red-dominant" rather than exact
    // (255, 0, 0, 255).
    let centre = img.get_pixel(32, 32);
    assert!(
        centre[3] > 0,
        "centre pixel should be opaque after rendering a fully-covering rect, got {centre:?}",
    );
    assert!(
        centre[0] >= centre[1] && centre[0] >= centre[2],
        "centre pixel should be red-dominant, got {centre:?}",
    );
}

#[test]
fn render_to_image_with_empty_view_returns_transparent_buffer() {
    let mut h = Harness::builder()
        .size(8.0, 8.0)
        .build(|| Box::new(kui::component::Empty));
    h.pump_until_idle();

    let img = h.render_to_image();
    assert_eq!(img.width(), 8);
    assert_eq!(img.height(), 8);
    // Every pixel should be the clear color (transparent black).
    for (_, _, pixel) in img.enumerate_pixels() {
        assert_eq!(pixel[3], 0, "Empty view should produce a transparent frame");
    }
}

#[test]
fn render_to_image_respects_builder_size() {
    let mut h = Harness::builder()
        .size(40.0, 20.0)
        .build(|| Box::new(kui::component::Empty));
    h.pump_until_idle();
    let img = h.render_to_image();
    assert_eq!(img.width(), 40);
    assert_eq!(img.height(), 20);
}

/// Phase C.1.2.5 regression: a repaint-boundary's content must paint
/// on top of a pre-slice opaque primitive whose v2 per-primitive
/// depth slot is positive (= written into the depth buffer with the
/// opaque variant's depth-write).
///
/// Without the fix, the boundary's vertices carry `depth = 0.0`
/// placeholders from the legacy tessellator (the snapshot path of
/// `try_handle_boundary_slice` calls `tessellate_one_primitive`,
/// which doesn't know about v2's per-primitive depth slots; v2's
/// `emit_v2_batch` patches depths for normal batches but not boundary
/// slices). Under the v2 main pass's `GreaterEqual` depth test those
/// boundary fragments are rejected behind any positive pre-slice
/// depth — boundary content silently disappears in production charts.
///
/// Scene shape:
///   ZStack(
///     bg white rect,         // primitive 0, depth = 0
///     opaque red rect,       // primitive 1, depth = DEPTH_EPSILON > 0
///                            //               writes positive depth at its pixels
///     repaint_boundary(blue) // boundary, vertex depth = 0 (legacy tess)
///   )
///
/// At the pixel where blue overlaps red, the depth buffer holds
/// `DEPTH_EPSILON` after the red rect's opaque write. The boundary's
/// blue fragment at `depth = 0.0` fails `0.0 >= DEPTH_EPSILON`,
/// gets rejected, and the pixel stays red.
///
/// With the fix, boundary slice dispatches route through the
/// depth-noop pipeline variant (`Always` compare, no depth write),
/// so blue paints unconditionally in painter's order over red.
///
/// Phase C.3.3 removed the `KUI_NEW_DISPATCH` env gate; v2 dispatch
/// (with the depth-noop boundary-slice path) is now unconditional, so
/// this test no longer needs the `#[ignore]` workaround.
#[test]
fn boundary_slice_paints_over_pre_slice_opaque_under_v2() {
    const VIEWPORT_W: f32 = 100.0;
    const VIEWPORT_H: f32 = 100.0;
    const RED_W: f32 = 60.0;
    const RED_H: f32 = 60.0;
    const BLUE_W: f32 = 60.0;
    const BLUE_H: f32 = 60.0;

    let mut h = Harness::builder().size(VIEWPORT_W, VIEWPORT_H).build(|| {
        Box::new(
            ZStack::new((
                // Primitive 0: full-viewport white background.
                // Depth slot = 0.
                RectView::filled(Color::WHITE).size(VIEWPORT_W, VIEWPORT_H),
                // Primitive 1: opaque red square at the centre.
                // Depth slot = DEPTH_EPSILON > 0; under the
                // opaque variant this writes DEPTH_EPSILON to the
                // depth buffer at its pixels.
                RectView::filled(Color::RED).size(RED_W, RED_H),
                // Primitive 2: repaint-boundary wrapping a blue
                // square at the same centre. Tessellated through
                // the legacy path with vertex depth = 0; would be
                // rejected by `0.0 >= DEPTH_EPSILON` under
                // GreaterEqual without the depth-noop variant.
                RectView::filled(Color::BLUE)
                    .size(BLUE_W, BLUE_H)
                    .repaint_boundary(),
            ))
            .alignment(Alignment::CENTER),
        )
    });
    h.pump_until_idle();
    // The settled frame captured the boundary; the snapshot path this
    // test pins runs on the frame after it, the first to replay the
    // capture.
    quiet_frame_replaying_boundaries(&mut h, 1);

    let img = h.render_to_image();

    // Sample the centre pixel. With the fix, blue paints over red
    // (painter's algorithm via depth-noop): the centre pixel reads
    // blue-dominant. Without the fix, the centre stays red because
    // the boundary blue fragment was depth-rejected.
    //
    // Software fallback adapters aren't pixel-perfect colour-accurate
    // (no sRGB conformance on lavapipe etc.), so we don't assert
    // exact (0, 0, 255, 255). We assert blue > red AND blue > green,
    // which is sufficient to distinguish "blue painted" from "blue
    // missing" (the bug scenario leaves red, which inverts the
    // relation).
    let cx = (VIEWPORT_W / 2.0) as u32;
    let cy = (VIEWPORT_H / 2.0) as u32;
    let pixel = img.get_pixel(cx, cy);
    let red = i32::from(pixel[0]);
    let green = i32::from(pixel[1]);
    let blue = i32::from(pixel[2]);
    let alpha = i32::from(pixel[3]);
    assert!(
        alpha > 0,
        "centre pixel should be opaque, got rgba={pixel:?}"
    );
    assert!(
        blue > red && blue > green,
        "centre pixel should be blue-dominant (boundary content painted over \
         pre-slice opaque red), got rgba={pixel:?}. A red-dominant result \
         (r > b) reproduces the Phase C.1.2.5 bug: the boundary's `depth = 0.0` \
         vertices were depth-rejected against the red rect's positive depth \
         under `GreaterEqual`."
    );
}

/// Audit D5: the PROMOTED-boundary analogue of
/// [`boundary_slice_paints_over_pre_slice_opaque_under_v2`].
///
/// Pre-promotion, boundary content replays through the geometry
/// pipelines' DepthNoop variants (`Always` compare) — covered by the
/// test above. After `PROMOTION_THRESHOLD` consecutive cache-hit
/// frames the renderer snapshots the boundary into a raster texture
/// and switches to a composite quad via the static-graphic pipeline.
/// Pre-fix that dispatch bound the *Translucent* static-graphic
/// variant (`GreaterEqual` compare) with uniform `depth: 0.0` — the
/// quad's fragments were depth-rejected wherever ANY opaque primitive
/// wrote a positive depth this frame, so stable boundaries VANISHED
/// exactly when the promotion optimization kicked in (centre pixel
/// reverts to red on the promoted frame). The fix routes boundary
/// raster composites through a DepthNoop static-graphic variant.
///
/// The scene matches the pre-promotion test; we render enough frames
/// for promotion to engage and assert blue-dominance on EVERY frame.
#[test]
fn promoted_boundary_raster_composite_paints_over_opaque_content() {
    const VIEWPORT_W: f32 = 100.0;
    const VIEWPORT_H: f32 = 100.0;
    const RED_W: f32 = 60.0;
    const RED_H: f32 = 60.0;
    const BLUE_W: f32 = 60.0;
    const BLUE_H: f32 = 60.0;
    // The first frame captures the boundary and each later one is a
    // quiet frame that replays it. PROMOTION_THRESHOLD (3) cache-hit
    // frames arm the capture, one more frame composites from the
    // snapshot; render a couple beyond that so the promoted steady state
    // is exercised, not just the promotion edge.
    const FRAMES: usize = 8;

    let mut h = Harness::builder().size(VIEWPORT_W, VIEWPORT_H).build(|| {
        Box::new(
            ZStack::new((
                RectView::filled(Color::WHITE).size(VIEWPORT_W, VIEWPORT_H),
                // Opaque red square writes positive depth under the
                // opaque pipeline variant.
                RectView::filled(Color::RED).size(RED_W, RED_H),
                // Boundary-wrapped blue square on top: replayed from
                // cache after frame 1, promoted to a raster snapshot
                // after PROMOTION_THRESHOLD cache-hit frames.
                RectView::filled(Color::BLUE)
                    .size(BLUE_W, BLUE_H)
                    .repaint_boundary(),
            ))
            .alignment(Alignment::CENTER),
        )
    });
    h.pump_until_idle();

    let cx = (VIEWPORT_W / 2.0) as u32;
    let cy = (VIEWPORT_H / 2.0) as u32;
    for frame in 0..FRAMES {
        if frame > 0 {
            quiet_frame_replaying_boundaries(&mut h, frame);
        }
        let img = h.render_to_image();
        let pixel = img.get_pixel(cx, cy);
        let red = i32::from(pixel[0]);
        let green = i32::from(pixel[1]);
        let blue = i32::from(pixel[2]);
        assert!(
            blue > red && blue > green,
            "frame {frame}: centre pixel should stay blue-dominant across the \
             promotion lifecycle, got rgba={pixel:?}. A red-dominant result on a \
             post-promotion frame reproduces audit D5: the boundary raster \
             composite was bound to the GreaterEqual static-graphic pipeline \
             with uniform depth 0.0 and got depth-rejected against the opaque \
             red rect."
        );
    }
}

/// Audit E10: raster-snapshot sizing must include text extents.
///
/// `bounds_of_primitives` folded `Primitive::bounds()`, which is
/// `None` for `Text` — so a promoted text+geometry boundary sized its
/// raster snapshot from the geometry alone. The capture pass renders
/// the cached segments (which DO embed the text's glyph vertices)
/// into a texture sized `paint_bounds x scale`: every glyph pixel
/// outside the geometry extents was cropped at the snapshot edge.
/// Pre-promotion frames draw the text fine; the glyphs vanish exactly
/// when the promotion optimization kicks in.
///
/// Scene: a boundary containing a small blue square and a long text
/// run that extends far past the square on both sides. We render
/// through the promotion lifecycle (the first frame captures the
/// boundary, quiet frames replay it; PROMOTION_THRESHOLD = 3 cache-hit
/// frames arm the capture, one more composites) and assert on EVERY
/// frame that a band well outside the square but inside the text
/// extents still contains dark glyph pixels.
#[test]
fn promoted_boundary_keeps_text_extending_past_geometry() {
    const VIEWPORT_W: f32 = 140.0;
    const VIEWPORT_H: f32 = 60.0;
    const SQUARE: f32 = 16.0;
    const FRAMES: usize = 8;

    // The boundary content paints through a CanvasView: `draw_text` /
    // `fill_rect` emit BARE primitives (no Group wrapper), which keeps
    // the slice geometry-cacheable — `TextView` wraps its output in a
    // Group, which `slice_is_cacheable` rejects, so it can never reach
    // the promotion path this test pins.
    let mut h = Harness::builder().size(VIEWPORT_W, VIEWPORT_H).build(|| {
        use kui::LayoutModifiers;
        use kui::component::primitives::CanvasView;
        use kui::layout::{Point, Rect};
        use kui::style::TextStyle;
        Box::new(
            ZStack::new((
                RectView::filled(Color::WHITE).size(VIEWPORT_W, VIEWPORT_H),
                CanvasView::new(move |ctx, size| {
                    // Small blue square in the canvas centre.
                    ctx.fill_rect(
                        Rect::from_xywh(
                            (size.width - SQUARE) / 2.0,
                            (size.height - SQUARE) / 2.0,
                            SQUARE,
                            SQUARE,
                        ),
                        Color::BLUE,
                    );
                    // Long text run centred on the same point —
                    // glyphs extend far past the square on both
                    // sides.
                    let style = TextStyle::default()
                        .color(Color::BLACK)
                        .align(kui::layout::Align2::CENTER_CENTER);
                    ctx.draw_text(
                        "##########",
                        Point::new(size.width / 2.0, size.height / 2.0),
                        &style,
                    );
                })
                .frame_size(VIEWPORT_W, VIEWPORT_H)
                .repaint_boundary(),
            ))
            .alignment(Alignment::CENTER),
        )
    });
    h.pump_until_idle();

    // Probe a horizontal band through the text baseline, restricted to
    // x-coordinates well LEFT of the blue square (square spans
    // x = 62..78 in the 140-wide viewport; the 10-glyph run spans
    // roughly x = 25..115).
    let band_y = (VIEWPORT_H / 2.0) as u32;
    let square_left = ((VIEWPORT_W - SQUARE) / 2.0) as u32;
    for frame in 0..FRAMES {
        if frame > 0 {
            quiet_frame_replaying_boundaries(&mut h, frame);
        }
        let img = h.render_to_image();
        let mut min_brightness: i32 = 255 * 3;
        for x in 10..square_left.saturating_sub(6) {
            let p = img.get_pixel(x, band_y);
            let bright = i32::from(p[0]) + i32::from(p[1]) + i32::from(p[2]);
            min_brightness = min_brightness.min(bright);
        }
        assert!(
            min_brightness < 700,
            "frame {frame}: the text band left of the geometry should contain \
             dark glyph pixels on every frame of the promotion lifecycle, but \
             the darkest pixel had brightness {min_brightness}/765. An all-white \
             band on a post-promotion frame reproduces audit E10: the raster \
             snapshot was sized from geometry-only paint_bounds and cropped \
             the glyphs."
        );
    }
}

/// Audit E11: effect-group scratch sizing must include text extents.
///
/// `tessellate_blur_group` (and the shader/compositing/supersample
/// group paths) sized their offscreen scratch from the text-blind
/// `bounds_of_primitives` — `Primitive::bounds()` is `None` for
/// `Text`, so a blurred subtree whose glyphs extend past its geometry
/// cropped them at the scratch edge. The same E10 bug, one renderer
/// layer down: E10 fixed the raster-snapshot promotion path; this
/// pins the effect-group scratch path onto the same text-aware
/// `paint_bounds_of_primitives` authority.
///
/// Scene mirrors E10: a small blue square plus a long text run
/// extending far past it on both sides — wrapped in `.blur(3.0)`.
/// A band well left of the square (and of the geometry-derived
/// scratch + blur padding) must contain dark blurred-glyph pixels.
#[test]
fn blur_group_keeps_text_extending_past_geometry() {
    const VIEWPORT_W: f32 = 140.0;
    const VIEWPORT_H: f32 = 60.0;
    const SQUARE: f32 = 16.0;

    let mut h = Harness::builder().size(VIEWPORT_W, VIEWPORT_H).build(|| {
        use kui::LayoutModifiers;
        use kui::component::primitives::CanvasView;
        use kui::layout::{Point, Rect};
        use kui::style::TextStyle;
        Box::new(
            ZStack::new((
                RectView::filled(Color::WHITE).size(VIEWPORT_W, VIEWPORT_H),
                CanvasView::new(move |ctx, size| {
                    ctx.fill_rect(
                        Rect::from_xywh(
                            (size.width - SQUARE) / 2.0,
                            (size.height - SQUARE) / 2.0,
                            SQUARE,
                            SQUARE,
                        ),
                        Color::BLUE,
                    );
                    let style = TextStyle::default()
                        .color(Color::BLACK)
                        .align(kui::layout::Align2::CENTER_CENTER);
                    ctx.draw_text(
                        "##########",
                        Point::new(size.width / 2.0, size.height / 2.0),
                        &style,
                    );
                })
                .frame_size(VIEWPORT_W, VIEWPORT_H)
                .blur(3.0),
            ))
            .alignment(Alignment::CENTER),
        )
    });
    h.pump_until_idle();

    // Square spans x = 62..78; geometry-derived scratch + ceil(3) blur
    // padding ends at x = 59. The 10-glyph run spans roughly
    // x = 25..115, so 25..50 is comfortably outside the buggy scratch
    // yet inside the text extents.
    let img = h.render_to_image();
    let band_y = (VIEWPORT_H / 2.0) as u32;
    let mut min_brightness: i32 = 255 * 3;
    for x in 25..50 {
        let p = img.get_pixel(x, band_y);
        let bright = i32::from(p[0]) + i32::from(p[1]) + i32::from(p[2]);
        min_brightness = min_brightness.min(bright);
    }
    assert!(
        min_brightness < 700,
        "the blurred text band left of the geometry should contain dark glyph \
         pixels, but the darkest pixel had brightness {min_brightness}/765. An \
         all-white band reproduces audit E11: the blur scratch was sized from \
         text-blind bounds_of_primitives and cropped the glyphs at its edge."
    );
}

/// Regression for the v2 dispatcher's text classification bug.
///
/// Phase B's `batch_sort::pipeline_for` mapped `Primitive::Text` to
/// `PipelineTier::LineAA` — but `tessellate_text` writes glyph quads
/// into the **Unified** vertex buffer (with `GLYPH_ATLAS_HANDLE`
/// texture UVs). The legacy `tessellate_primitive_and_push_batch`
/// picked the pipeline from whichever scratch buffer received vertices,
/// so it always classified text as `Unified` and rendered correctly.
/// The v2 dispatcher reads `pipeline_for` directly, so it bound the
/// LineAA pipeline + LineAA vertex buffer — and the LineAA buffer had
/// no text data. Result: every text primitive painted blank.
///
/// The bug was latent until C.3.1 flipped `use_new_dispatch` to true
/// by default; before that, `pixels.rs` tests ran via the legacy path
/// which got the classification right. No previous test exercised
/// text rendering through `render_to_image`.
///
/// This test renders a TextView over a known background colour and
/// asserts the rendered image is NOT a flat fill — text glyphs should
/// produce per-pixel variance in the row through the text baseline.
#[test]
fn text_renders_pixels_when_v2_dispatch_is_default() {
    const SIZE: f32 = 96.0;

    let mut h = Harness::builder().size(SIZE, SIZE).build(|| {
        Box::new(
            ZStack::new((
                RectView::filled(Color::WHITE).size(SIZE, SIZE),
                TextView::new("Hi").color(Color::BLACK),
            ))
            .alignment(Alignment::CENTER),
        )
    });
    h.pump_until_idle();

    let img = h.render_to_image();
    assert_eq!(img.width(), 96);
    assert_eq!(img.height(), 96);

    // Scan a horizontal band where the text baseline lives (roughly
    // the vertical centre). If text rendered, the row will contain
    // pixels with notably lower brightness than the white background.
    // If text rendered blank, every pixel in the band is white.
    let band_y = (SIZE / 2.0) as u32;
    let mut min_brightness: i32 = 255 * 3;
    for x in 0..img.width() {
        let p = img.get_pixel(x, band_y);
        let bright = i32::from(p[0]) + i32::from(p[1]) + i32::from(p[2]);
        if bright < min_brightness {
            min_brightness = bright;
        }
    }
    // White background brightness is ~765 (255 * 3). A pixel inside a
    // glyph stroke against white should drop below ~600 even on a
    // software-fallback adapter without exact sRGB conformance. We
    // assert < 700 as a conservative bound: the bug renders a flat
    // white band (min == 765); a correctly-rendered "Hi" produces
    // many pixels below 100.
    assert!(
        min_brightness < 700,
        "text band should contain dark glyph pixels against the white \
         background, but the darkest pixel along y={band_y} had \
         brightness {min_brightness} (out of 765 = full white). A flat \
         white band means the v2 dispatcher dropped text rendering — \
         see Phase C text-classification regression."
    );
}

/// Audit E5: decoded image bytes must round-trip sRGB through the
/// unified atlas.
///
/// The renderer convention is linear-in-shader + hardware sRGB encode
/// on write (the surface and scratch formats are `*Srgb`). Decoded
/// image bytes are sRGB-ENCODED; pre-fix the atlas texture was
/// `Rgba8Unorm`, so sampling returned the encoded values
/// uninterpreted and the sRGB render target re-encoded them — every
/// image washed out (mid-gray 128 read back as ~187 =
/// encode(128/255)). With the atlas at `Rgba8UnormSrgb` the sample is
/// hardware-decoded to linear and the write re-encodes: 128 -> 128.
///
/// Monochrome glyph coverage is unaffected by the format switch:
/// coverage lives in the ALPHA channel (never gamma-decoded) with RGB
/// at 255 (a fixed point of the sRGB transfer function), and the
/// white-pixel region is all-255 likewise.
#[test]
fn image_mid_gray_round_trips_through_the_atlas() {
    use kui::image::ImageDocument;
    use kui::layout::Size;
    use kui::render::{ImagePrimitive, Primitive};
    use kui_test::pixels::PixelRenderer;
    use std::sync::Arc;

    const SIZE: u32 = 16;
    const GRAY: u8 = 128;

    let data = vec![GRAY, GRAY, GRAY, 255]
        .into_iter()
        .cycle()
        .take((SIZE * SIZE * 4) as usize)
        .collect::<Vec<u8>>();
    let document =
        Arc::new(ImageDocument::from_bytes(SIZE, SIZE, 1.0, data).expect("valid RGBA buffer"));

    let mut renderer = PixelRenderer::new();
    let primitives = vec![Primitive::Image(ImagePrimitive::new(
        document,
        kui::layout::Rect::from_xywh(0.0, 0.0, SIZE as f32, SIZE as f32),
    ))];
    let img = renderer.render_to_image(&primitives, &[], Size::new(SIZE as f32, SIZE as f32), 1.0);

    let centre = img.get_pixel(SIZE / 2, SIZE / 2);
    for (channel, value) in [
        ("red", centre[0]),
        ("green", centre[1]),
        ("blue", centre[2]),
    ] {
        let delta = (i32::from(value) - i32::from(GRAY)).abs();
        assert!(
            delta <= 6,
            "{channel} channel of a uniform {GRAY}-gray image should read back \
             ~{GRAY} (+-6), got {value} (full pixel rgba={centre:?}). A value \
             near 187 reproduces audit E5: sRGB-encoded image bytes stored in a \
             non-sRGB atlas get re-encoded by the sRGB render target — \
             double-gamma washes out every image, color emoji, and SVG."
        );
    }
}

/// A transformed, filled `Path` primitive drawn AFTER an opaque rect
/// must paint OVER it — the painter's-algorithm contract every other
/// primitive type honors. This is the client-app embedded-lock shape of
/// emission: a rounded-rect button background, then a tinted SVG glyph
/// emitted as `PathPrimitive`s with a translate+scale transform (live
/// report: hover works, glyph invisible — the icon loses the depth
/// order against its own background).
#[test]
fn transformed_path_paints_over_preceding_opaque_rect() {
    use kui::layout::{Point, Size, Transform2D};
    use kui::render::{PathCommand, PathPrimitive, Primitive, RectPrimitive};
    use kui_test::pixels::PixelRenderer;

    const SIZE: f32 = 32.0;

    // Opaque dark button background covering the viewport.
    let bg = RectPrimitive::new(kui::layout::Rect::from_xywh(0.0, 0.0, SIZE, SIZE))
        .fill(Color::rgb(26, 35, 49));

    // A 16×16 local-space square glyph, scaled to ~13px and centered —
    // the lock icon's exact transform shape
    // (`Transform2D::translate(o).then_scale(s)`).
    let scale = 13.0 / 16.0;
    let inset = (SIZE - 16.0 * scale) / 2.0;
    let glyph = PathPrimitive::new(vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::LineTo(Point::new(16.0, 0.0)),
        PathCommand::LineTo(Point::new(16.0, 16.0)),
        PathCommand::LineTo(Point::new(0.0, 16.0)),
        PathCommand::Close,
    ])
    .transform(Transform2D::translate(inset, inset).then_scale(scale, scale))
    .fill(Color::rgb(91, 173, 255));

    let mut renderer = PixelRenderer::new();
    let primitives = vec![Primitive::Rect(bg), Primitive::Path(glyph)];
    let img = renderer.render_to_image(&primitives, &[], Size::new(SIZE, SIZE), 1.0);

    let centre = img.get_pixel((SIZE / 2.0) as u32, (SIZE / 2.0) as u32);
    let red = i32::from(centre[0]);
    let green = i32::from(centre[1]);
    let blue = i32::from(centre[2]);
    assert!(
        blue > 150 && green > 100 && red < 150,
        "the glyph path (accent 91,173,255) must paint over the opaque \
         button background (26,35,49) it was emitted after; centre pixel \
         rgba={centre:?} — background-colored means the path was depth-\
         rejected or ordered under the rect"
    );
}

/// Audit E5 (SVG flavor): the static-graphic resolve texture must
/// round-trip sRGB.
///
/// resvg/tiny-skia rasterize sRGB-encoded (premultiplied) pixels;
/// pre-fix they were stored in an `Rgba8Unorm` resolve texture, so the
/// composite sampled encoded values and the sRGB target re-encoded
/// them — same double-gamma as the atlas. A mid-gray (#808080) SVG
/// must read back ~128, not ~187.
#[test]
fn static_graphic_mid_gray_round_trips_through_the_resolve_texture() {
    use kui::graphic::{GraphicDocument, GraphicIntent};
    use kui::layout::Size;
    use kui::render::{Primitive, StaticGraphicPrimitive};
    use kui_test::pixels::PixelRenderer;
    use std::sync::Arc;

    const SIZE: f32 = 16.0;
    const GRAY: u8 = 128;

    let document = Arc::new(
        GraphicDocument::from_svg(
            r##"<svg width="16" height="16" viewBox="0 0 16 16">
                <rect width="16" height="16" fill="#808080"/>
            </svg>"##,
            GraphicIntent::Logo,
        )
        .expect("valid SVG"),
    );

    let mut renderer = PixelRenderer::new();
    let primitives = vec![Primitive::StaticGraphic(StaticGraphicPrimitive::new(
        document,
        kui::layout::Rect::from_xywh(0.0, 0.0, SIZE, SIZE),
    ))];
    let img = renderer.render_to_image(&primitives, &[], Size::new(SIZE, SIZE), 1.0);

    let centre = img.get_pixel((SIZE / 2.0) as u32, (SIZE / 2.0) as u32);
    for (channel, value) in [
        ("red", centre[0]),
        ("green", centre[1]),
        ("blue", centre[2]),
    ] {
        let delta = (i32::from(value) - i32::from(GRAY)).abs();
        assert!(
            delta <= 6,
            "{channel} channel of a #808080 SVG fill should read back ~{GRAY} \
             (+-6), got {value} (full pixel rgba={centre:?}). A value near 187 \
             reproduces audit E5: sRGB-encoded resvg output stored in a \
             non-sRGB resolve texture gets re-encoded by the sRGB render \
             target."
        );
    }
}

/// Audit E3: a backdrop-blur panel drawn over opaque content must not
/// be depth-rejected.
///
/// The backdrop-blur composite quad draws with `vs_composite`'s
/// hard-coded `position.z = 0.0`. Pre-fix the composite pipeline used
/// the Translucent depth state (`GreaterEqual`, no write): any opaque
/// primitive with submission index >= 1 wrote depth >= epsilon over
/// its pixels, and the composite was discarded there — frosted panels
/// vanished exactly over opaque content. The fix routes the composite
/// through a DepthNoop variant (`Always`, no write), matching the
/// promoted-boundary composite (audit D5).
///
/// Scene: white background, opaque red rect covering the left half
/// (writes positive depth), backdrop-blur panel straddling the
/// red/white edge. A pixel inside the panel just left of the edge
/// must show white blurred into the red; pre-fix it stays raw red
/// because the composite was rejected wherever red wrote depth.
#[test]
fn backdrop_blur_panel_blurs_over_opaque_content() {
    use kui::layout::{CornerRadii, Size};
    use kui::render::{BackdropBlurPrimitive, Primitive};
    use kui_test::pixels::PixelRenderer;

    const SIZE: f32 = 100.0;
    const EDGE_X: f32 = 50.0;
    const BLUR_RADIUS: f32 = 10.0;

    let mut renderer = PixelRenderer::new();
    let primitives = vec![
        // Primitive 0: white background (depth slot 0).
        Primitive::filled_rect(
            kui::layout::Rect::from_xywh(0.0, 0.0, SIZE, SIZE),
            Color::WHITE,
        ),
        // Primitive 1: opaque red left half — depth slot epsilon > 0,
        // written to the depth buffer by the opaque pipeline variant.
        Primitive::filled_rect(
            kui::layout::Rect::from_xywh(0.0, 0.0, EDGE_X, SIZE),
            Color::RED,
        ),
        // Backdrop-blur panel straddling the red/white edge.
        Primitive::BackdropBlur(BackdropBlurPrimitive::new(
            kui::layout::Rect::from_xywh(20.0, 30.0, 60.0, 40.0),
            CornerRadii::ZERO,
            BLUR_RADIUS,
        )),
    ];
    let img = renderer.render_to_image(&primitives, &[], Size::new(SIZE, SIZE), 1.0);

    // Inside the panel, 2 px left of the red/white edge: the blur
    // kernel reaches across the edge and mixes white into the red.
    let blurred = img.get_pixel((EDGE_X - 2.0) as u32, (SIZE / 2.0) as u32);
    let green = i32::from(blurred[1]);
    assert!(
        green > 60,
        "pixel inside the backdrop-blur panel over the opaque red rect should \
         have white blurred in (green channel raised), got rgba={blurred:?}. \
         A pure-red pixel reproduces audit E3: the composite quad (z = 0) was \
         depth-rejected against the red rect's positive depth under \
         GreaterEqual, so the frosted panel vanished over opaque content."
    );

    // Control: over red but OUTSIDE the panel the red stays raw.
    let raw = img.get_pixel((EDGE_X - 2.0) as u32, 10);
    assert!(
        i32::from(raw[1]) < 20 && i32::from(raw[0]) > 200,
        "pixel over the red rect outside the panel should stay raw red, got \
         rgba={raw:?}"
    );
}

/// Audit E3 (group-blur flavor): a blur group composited over opaque
/// content must not be depth-rejected.
///
/// Same mechanism as the backdrop test above, but through the
/// `GroupEffect::Blur` scratch-pass + `BlurComposite` path: the
/// composite quad draws at `vs_composite`'s z = 0 and pre-fix bound
/// the GreaterEqual composite pipeline, so it was rejected wherever
/// the opaque red rect (submission index 1) wrote positive depth.
#[test]
fn blur_group_composites_over_opaque_content() {
    use kui::layout::Size;
    use kui::render::{GroupEffect, GroupPrimitive, Primitive};
    use kui_test::pixels::PixelRenderer;

    const SIZE: f32 = 100.0;

    let mut renderer = PixelRenderer::new();
    let primitives = vec![
        Primitive::filled_rect(
            kui::layout::Rect::from_xywh(0.0, 0.0, SIZE, SIZE),
            Color::WHITE,
        ),
        // Opaque red square writes positive depth at the centre.
        Primitive::filled_rect(
            kui::layout::Rect::from_xywh(20.0, 20.0, 60.0, 60.0),
            Color::RED,
        ),
        // Blur group wrapping a blue square over the red one. The
        // blurred composite must paint over the red in painter order.
        Primitive::Group(
            GroupPrimitive::with_primitives(vec![Primitive::filled_rect(
                kui::layout::Rect::from_xywh(35.0, 35.0, 30.0, 30.0),
                Color::BLUE,
            )])
            .effect(GroupEffect::Blur(4.0)),
        ),
    ];
    let img = renderer.render_to_image(&primitives, &[], Size::new(SIZE, SIZE), 1.0);

    let centre = img.get_pixel(50, 50);
    let red = i32::from(centre[0]);
    let green = i32::from(centre[1]);
    let blue = i32::from(centre[2]);
    assert!(
        blue > red && blue > green,
        "centre pixel should be blue-dominant (blurred group composited over \
         the opaque red square), got rgba={centre:?}. A red-dominant centre \
         reproduces audit E3: the BlurComposite quad (z = 0) was \
         depth-rejected against the red rect's positive depth."
    );
}

/// Audit E2: opaque content submitted AFTER a repaint boundary must
/// stay on top of the boundary's content.
///
/// `resolve_draw_order` hoists opaque batches to the front of each
/// clip layer (front-to-back for early-Z). Pre-fix the hoist crossed
/// hard barriers: an opaque batch submitted after a `BoundarySlice`
/// marker was emitted BEFORE it. Boundary content replays via the
/// DepthNoop pipeline variant (`Always` compare, no depth test), so
/// the hoisted opaque rect was then painted over by the boundary —
/// z-order corruption whenever opaque content overlapped an earlier
/// boundary in painter order.
///
/// Scene: white background, boundary-wrapped blue square, opaque red
/// square submitted after (on top). The red square must stay visible
/// at the centre; the blue ring around it must remain blue.
#[test]
fn opaque_content_after_a_boundary_stays_on_top() {
    const VIEWPORT_W: f32 = 100.0;
    const VIEWPORT_H: f32 = 100.0;
    const BLUE_W: f32 = 60.0;
    const BLUE_H: f32 = 60.0;
    const RED_W: f32 = 30.0;
    const RED_H: f32 = 30.0;

    let mut h = Harness::builder().size(VIEWPORT_W, VIEWPORT_H).build(|| {
        Box::new(
            ZStack::new((
                RectView::filled(Color::WHITE).size(VIEWPORT_W, VIEWPORT_H),
                // Boundary-wrapped blue square: replays through the
                // DepthNoop variant at its painter-order position.
                RectView::filled(Color::BLUE)
                    .size(BLUE_W, BLUE_H)
                    .repaint_boundary(),
                // Opaque red square submitted AFTER the boundary —
                // must paint over the boundary's blue.
                RectView::filled(Color::RED).size(RED_W, RED_H),
            ))
            .alignment(Alignment::CENTER),
        )
    });
    h.pump_until_idle();

    let cx = (VIEWPORT_W / 2.0) as u32;
    let cy = (VIEWPORT_H / 2.0) as u32;
    // The first frame captures the boundary and quiet frames replay it:
    // render a few so the boundary's cache-hit replay path (not just the
    // snapshot path of its first cache hit) is exercised.
    for frame in 0..4 {
        if frame > 0 {
            quiet_frame_replaying_boundaries(&mut h, frame);
        }
        let img = h.render_to_image();

        let centre = img.get_pixel(cx, cy);
        let red = i32::from(centre[0]);
        let green = i32::from(centre[1]);
        let blue = i32::from(centre[2]);
        assert!(
            red > blue && red > green,
            "frame {frame}: centre pixel should be red-dominant (opaque red \
             square submitted after the boundary stays on top), got \
             rgba={centre:?}. A blue-dominant centre reproduces audit E2: \
             `resolve_layer` hoisted the post-boundary opaque batch before the \
             BoundarySlice barrier, and the boundary's DepthNoop replay painted \
             over it."
        );

        // Inside blue, outside red: blue must still be visible there
        // (the boundary itself still paints at its own position).
        let ring_x = cx;
        let ring_y = (VIEWPORT_H / 2.0 - RED_H / 2.0 - 8.0) as u32;
        let ring = img.get_pixel(ring_x, ring_y);
        let ring_red = i32::from(ring[0]);
        let ring_green = i32::from(ring[1]);
        let ring_blue = i32::from(ring[2]);
        assert!(
            ring_blue > ring_red && ring_blue > ring_green,
            "frame {frame}: pixel inside the boundary but outside the red \
             square should stay blue, got rgba={ring:?}"
        );
    }
}

/// Audit E1: regression for the v2 dispatcher's Circle classification.
///
/// `tessellate_circle` writes feathered fan/ring polygons of
/// `UnifiedVertex` into the **unified** scratch stream, but
/// `batch_sort::pipeline_for` classified `Primitive::Circle` as
/// `PipelineTier::RoundedRect`. Post-C.1.3.5 the classifier drives
/// dispatch, so the draw bound the rounded-rect pipeline + vertex
/// buffer while its indices addressed the unified stream — circles
/// drew blank/garbage (the exact failure mode of the Text-vs-LineAA
/// and Shadow classification bugs). Icons / SVG flattening emit
/// Circle, so this was a live landmine even though the current
/// dashboard happened not to step on it.
///
/// Renders a filled blue circle over a white background through the
/// full device pipeline and asserts the centre pixel is
/// blue-dominant.
#[test]
fn circle_renders_via_the_unified_stream_under_v2_dispatch() {
    use kui::layout::{Point, Size};
    use kui::render::{CirclePrimitive, Primitive};
    use kui_test::pixels::PixelRenderer;

    const SIZE: f32 = 64.0;

    let mut renderer = PixelRenderer::new();
    let primitives = vec![
        Primitive::filled_rect(
            kui::layout::Rect::from_xywh(0.0, 0.0, SIZE, SIZE),
            Color::WHITE,
        ),
        Primitive::Circle(
            CirclePrimitive::circle(Point::new(SIZE / 2.0, SIZE / 2.0), 16.0).fill(Color::BLUE),
        ),
    ];
    let img = renderer.render_to_image(&primitives, &[], Size::new(SIZE, SIZE), 1.0);

    let centre = img.get_pixel((SIZE / 2.0) as u32, (SIZE / 2.0) as u32);
    let red = i32::from(centre[0]);
    let green = i32::from(centre[1]);
    let blue = i32::from(centre[2]);
    assert!(
        blue > red && blue > green,
        "centre pixel should be blue-dominant (circle painted via the unified \
         pipeline), got rgba={centre:?}. A white/garbage centre reproduces audit \
         E1: `pipeline_for` classified Circle as RoundedRect while the \
         tessellator wrote unified-stream vertices, so the dispatcher bound the \
         wrong pipeline + vertex buffer."
    );
}

/// Regression for the v2 dispatcher's Shadow classification.
///
/// `tessellate_shadow` writes to **RoundedRectVertex** when the
/// shadow is inset OR when any corner radius is non-zero, and writes
/// to **UnifiedVertex** otherwise. Phase B classified Shadow as
/// `Unified` unconditionally — same shape of bug as Text-vs-LineAA:
/// rounded shadows would have dispatched on the wrong pipeline +
/// vertex buffer and rendered blank under v2.
///
/// This test renders a rounded shadow over a white background and
/// asserts a band along the shadow's offset direction darkens — i.e.
/// the rounded-rect SDF actually painted.
#[test]
fn shadow_with_corner_radius_renders_under_v2_dispatch() {
    use kui::style::Shadow;

    const SIZE: f32 = 96.0;

    let mut h = Harness::builder().size(SIZE, SIZE).build(|| {
        Box::new(
            ZStack::new((
                RectView::filled(Color::WHITE).size(SIZE, SIZE),
                RectView::filled(Color::WHITE)
                    .size(40.0, 40.0)
                    .corner_radius(8.0)
                    .shadow(Shadow {
                        offset_x: 0.0,
                        offset_y: 4.0,
                        blur_radius: 0.0,
                        spread_radius: 4.0,
                        color: Color::BLACK,
                        inset: false,
                    }),
            ))
            .alignment(Alignment::CENTER),
        )
    });
    h.pump_until_idle();

    let img = h.render_to_image();
    // Sample a horizontal band BELOW the inner square (where the
    // shadow's offset_y + spread should darken pixels). The rounded
    // shadow SDF should paint, lowering brightness from full-white.
    let cy = (SIZE / 2.0 + 22.0) as u32; // ~22px below the centred square
    let mut min_brightness: i32 = 255 * 3;
    for x in 0..img.width() {
        let p = img.get_pixel(x, cy);
        let bright = i32::from(p[0]) + i32::from(p[1]) + i32::from(p[2]);
        if bright < min_brightness {
            min_brightness = bright;
        }
    }
    assert!(
        min_brightness < 700,
        "rounded shadow should darken pixels in its offset band, but \
         the darkest pixel along y={cy} had brightness \
         {min_brightness} (out of 765 = full white). A flat white \
         band means the v2 dispatcher classified the rounded shadow \
         as `Unified` (Phase B default) and bound the wrong vertex \
         buffer — see Phase C.1.3.5 shadow classification follow-up."
    );
}

/// Regression: rendering at `scale_factor > 1.0` must fill the entire
/// physical texture, not just a logical-sized sub-region.
///
/// The off-screen texture is sized `logical × scale_factor` physical
/// pixels. The unified renderer's `viewport` argument is *also* in
/// physical pixels — production builds it from the swap chain's
/// physical config (`surface.rs`: `Size::new(self.config.width,
/// self.config.height)`), and the WGSL shaders compute
/// `ndc = pos_physical / viewport_size * 2 - 1` (the vertex positions
/// are pre-multiplied by `scale_factor`). The full-frame scissor is
/// likewise derived from `viewport`.
///
/// The harness used to pass the *logical* size as `viewport` while the
/// texture was physical. At scale 2.0 that clipped the scissor to the
/// top-left logical-sized quadrant and rendered geometry at 2× zoom
/// inside it, leaving the rest of the physical texture untouched. This
/// test paints a full-bleed rect and asserts the far (bottom-right)
/// corner — outside the old logical-sized scissor — is actually
/// covered.
#[test]
fn render_to_image_honors_scale_factor_across_full_physical_extent() {
    const LOGICAL: f32 = 32.0;
    const SCALE: f32 = 2.0;
    const PHYSICAL: u32 = 64; // LOGICAL * SCALE

    let mut h = Harness::builder()
        .size(LOGICAL, LOGICAL)
        .scale_factor(SCALE)
        .build(|| Box::new(RectView::filled(Color::RED).size(LOGICAL, LOGICAL)));
    h.pump_until_idle();

    let img = h.render_to_image();
    assert_eq!(img.width(), PHYSICAL, "texture width = logical * scale");
    assert_eq!(img.height(), PHYSICAL, "texture height = logical * scale");

    // Far corners and the centre must all be covered by the full-bleed
    // rect once geometry honors the physical viewport. Under the bug
    // the bottom/right physical region fell outside the logical-sized
    // scissor and stayed at the transparent clear color.
    for (x, y, where_) in [
        (PHYSICAL / 2, PHYSICAL / 2, "centre"),
        (PHYSICAL - 2, PHYSICAL - 2, "bottom-right"),
        (PHYSICAL - 2, 2, "top-right"),
        (2, PHYSICAL - 2, "bottom-left"),
    ] {
        let p = img.get_pixel(x, y);
        assert!(
            p[3] > 0,
            "{where_} pixel ({x},{y}) should be opaque after a full-bleed \
             rect at scale {SCALE}, got {p:?} — geometry is not honoring \
             the physical viewport (logical-sized scissor clips it)",
        );
        assert!(
            p[0] >= p[1] && p[0] >= p[2],
            "{where_} pixel ({x},{y}) should be red-dominant, got {p:?}",
        );
    }
}

/// Regression: the pixel renderer must allow textures wider/taller than
/// 2048px so high-DPI captures of real-world surfaces fit.
///
/// The device was requested with `Limits::downlevel_webgl2_defaults()`,
/// whose `max_texture_dimension_2d` is 2048. A 1280-logical bar at a
/// 2.0 scale factor is 2560 physical px and tripped a wgpu validation
/// error ("Dimension X value 2560 exceeds the limit of 2048"). The
/// renderer now raises that single ceiling to the chosen adapter's
/// real maximum, which on every supported backend (Metal / lavapipe /
/// WARP) is far larger.
#[test]
fn render_to_image_supports_textures_larger_than_2048px() {
    const WIDE: f32 = 2400.0; // > 2048

    let mut h = Harness::builder()
        .size(WIDE, 64.0)
        .build(|| Box::new(RectView::filled(Color::RED).size(WIDE, 64.0)));
    h.pump_until_idle();

    let img = h.render_to_image();
    assert_eq!(img.width(), WIDE as u32);
    assert_eq!(img.height(), 64);
    // A pixel past the old 2048 ceiling must be painted, proving the
    // wide texture was created and rendered (not truncated/clamped).
    let p = img.get_pixel(2300, 32);
    assert!(
        p[3] > 0 && p[0] >= p[1] && p[0] >= p[2],
        "pixel at x=2300 (past the old 2048 cap) should be opaque red, got {p:?}",
    );
}
