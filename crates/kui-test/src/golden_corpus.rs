//! Asymmetric pixel-golden corpus for kui's offscreen composite paths.
//!
//! Every fixture marks three corners differently (blue top-left, green
//! top-right, red bottom-right; bottom-left empty) or places distinct
//! content at the top-left and bottom-right, so a vertically or
//! horizontally mirrored composite changes the frame far beyond
//! [`crate::goldens::PixelTolerance::GPU`].
//!
//! The corpus covers every offscreen path the GPU-15 orientation probe
//! classified. These were mirrored at `v2-baseline`, and their composites
//! dimmed the pixels along the dest's edges:
//!
//! - compositing, blur and drawing groups;
//! - masks;
//! - small-symbol vector supersampling;
//! - backdrop blur.
//!
//! Both defects are fixed in `blur.wgsl`, and those goldens, re-baselined
//! under the oracle, are a regression pin. These controls were correctly
//! oriented throughout: flat content, raster-cache promotion and static
//! graphics. The corpus also has a GPU-16 fixture
//! (adjacent cached boundary slices; fixed, so its goldens are a regression
//! pin), a GPU-23 fixture (a sharp stroked rect) and a rounded-rect fixture
//! (K4b-k: rounded corners' antialiased edges). The raster-promotion
//! goldens are a regression pin too: GPU-25 (a promoted boundary's
//! raster-cache composite misregistered when `paint_bounds × scale` was not
//! whole device pixels) is fixed, and `pixel_goldens.rs` holds the frame
//! composited from the snapshot to the unsliced one. Text fixtures use the
//! bundled Tuffy face, so glyph raster output does not depend on the host.
//!
//! Goldens are captured after the swash 0.2.10 bump. A fixture's
//! `known_defects` lists the audit ids its `v2-baseline` golden encodes. The
//! PR that fixes one of those defects re-baselines exactly those goldens,
//! with the CPU oracle ([`crate::oracle`]) as arbiter: each fixture names the
//! tolerance class its frame must meet against the oracle's
//! ([`GoldenFixture::oracle`]), and `tests/pixel_oracle.rs` holds every
//! fixture without a known defect to it, and every fixture with one to
//! failing it. A golden is written only through [`assert_corpus_golden`],
//! which refuses a frame the oracle rejects unless the fixture lists a known
//! defect. The oracle does not compare the fringe kui's line pipeline
//! draws beside a line, so a golden of a frame composited from a boundary's
//! raster snapshot is also held to the same primitives drawn with no slice
//! (`pixel_goldens.rs`): a snapshot must show what the frame shows.

use std::path::Path;
use std::sync::{Arc, Mutex};

use kui::interaction::ElementId;
use kui::layout::{CornerRadii, Point, Rect, Size};
use kui::render::{
    BackdropBlurPrimitive, BoundaryCaptureId, BoundarySlice, Primitive, RectPrimitive,
    RenderContext, ShaderRegistry, VectorSupersamplingPolicy,
};
use kui::style::{Color, Stroke, TextStyle};
use kui::{GraphicDocument, GraphicFit, GraphicIntent, GraphicQuality};

use crate::goldens::{PixelTolerance, assert_pixel_golden_gated, assert_pixel_golden_gated_in};
use crate::oracle::{OracleRenderer, OracleTolerance};
use crate::pixels::PixelRenderer;

/// Device scales every fixture is captured at.
pub const GOLDEN_SCALES: [f32; 2] = [1.0, 2.0];

/// One corpus entry: a frame (or frame sequence) rendered off-screen.
pub struct GoldenFixture {
    /// Stable, file-name-safe id. Goldens are stored as `<id>@<scale>x.png`.
    pub id: &'static str,
    /// Logical viewport size.
    pub logical_size: Size,
    /// Frames rendered with one renderer before the last is captured (at least 1).
    pub frames: u32,
    /// Primitive stream submitted every frame.
    pub primitives: Vec<Primitive>,
    /// Repaint-boundary annotations submitted every frame.
    pub boundary_slices: Vec<BoundarySlice>,
    /// How far kui's frame may be from the oracle's (`tests/pixel_oracle.rs`).
    pub oracle: OracleTolerance,
    /// Audit ids of known defects this fixture's `v2-baseline` golden encodes.
    pub known_defects: &'static [&'static str],
}

const VIEW: Size = Size::new(64.0, 64.0);
const SMALL_VIEW: Size = Size::new(32.0, 32.0);
const NO_DEFECTS: &[&str] = &[];

/// Blue top-left, green top-right and red bottom-right marks in a 48x48 area.
fn corner_marks() -> Vec<Primitive> {
    vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 8.0, 8.0), Color::BLUE),
        Primitive::filled_rect(Rect::from_xywh(40.0, 0.0, 8.0, 8.0), Color::GREEN),
        Primitive::filled_rect(Rect::from_xywh(40.0, 40.0, 8.0, 8.0), Color::RED),
    ]
}

/// The same marks in a 14x14 area: 28 physical px at 2x, so the
/// `SMALL_SYMBOLS` supersampling path engages at both golden scales.
fn small_corner_marks() -> Vec<Primitive> {
    vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 4.0, 4.0), Color::BLUE),
        Primitive::filled_rect(Rect::from_xywh(10.0, 0.0, 4.0, 4.0), Color::GREEN),
        Primitive::filled_rect(Rect::from_xywh(10.0, 10.0, 4.0, 4.0), Color::RED),
    ]
}

/// Blue "Fg" at the top-left and red "R" at the bottom-right on white.
fn text_marks() -> Vec<Primitive> {
    let style = |color| TextStyle::new().font_size(20.0).color(color);
    vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 64.0, 64.0), Color::WHITE),
        Primitive::text("Fg", Point::new(2.0, 2.0), style(Color::BLUE)),
        Primitive::text("R", Point::new(44.0, 38.0), style(Color::RED)),
    ]
}

/// A cache-hit slice of its own boundary and its own capture. A fixture
/// submits the same slice every frame, so every frame after the first
/// replays that capture.
fn cached_slice(start: usize, end: usize) -> BoundarySlice {
    BoundarySlice {
        boundary_id: ElementId::new(),
        capture_id: BoundaryCaptureId::next(),
        start,
        end,
        cache_hit: true,
        replay_delta: None,
    }
}

fn fixture(
    id: &'static str,
    logical_size: Size,
    primitives: Vec<Primitive>,
    oracle: OracleTolerance,
    known_defects: &'static [&'static str],
) -> GoldenFixture {
    GoldenFixture {
        id,
        logical_size,
        frames: 1,
        primitives,
        boundary_slices: Vec::new(),
        oracle,
        known_defects,
    }
}

fn group_fixtures() -> Vec<GoldenFixture> {
    let mask = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 48.0, 48.0),
        Color::WHITE,
    )];
    vec![
        fixture(
            "flat",
            VIEW,
            corner_marks(),
            OracleTolerance::EXACT,
            NO_DEFECTS,
        ),
        fixture(
            "compositing_group",
            VIEW,
            vec![Primitive::compositing_group(corner_marks())],
            OracleTolerance::COMPOSITE,
            NO_DEFECTS,
        ),
        fixture(
            "blur_group",
            VIEW,
            vec![Primitive::blur_group(corner_marks(), 1.0)],
            OracleTolerance::BLUR,
            NO_DEFECTS,
        ),
        fixture(
            "drawing_group",
            VIEW,
            vec![Primitive::drawing_group(corner_marks(), 7)],
            OracleTolerance::COMPOSITE,
            NO_DEFECTS,
        ),
        fixture(
            "mask_group",
            VIEW,
            vec![Primitive::mask_group(mask, corner_marks())],
            OracleTolerance::COMPOSITE,
            NO_DEFECTS,
        ),
        fixture(
            "vector_supersample",
            SMALL_VIEW,
            vec![Primitive::vector_supersample_group(
                small_corner_marks(),
                VectorSupersamplingPolicy::SMALL_SYMBOLS,
            )],
            OracleTolerance::COMPOSITE,
            NO_DEFECTS,
        ),
        fixture(
            "text_flat",
            VIEW,
            text_marks(),
            OracleTolerance::TEXT,
            NO_DEFECTS,
        ),
        fixture(
            "text_compositing_group",
            VIEW,
            vec![Primitive::compositing_group(text_marks())],
            OracleTolerance::COMPOSITE,
            NO_DEFECTS,
        ),
    ]
}

fn backdrop_blur_fixture() -> GoldenFixture {
    fixture(
        "backdrop_blur",
        VIEW,
        vec![
            Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 64.0, 32.0), Color::BLUE),
            Primitive::filled_rect(Rect::from_xywh(0.0, 32.0, 64.0, 32.0), Color::RED),
            Primitive::filled_rect(Rect::from_xywh(48.0, 0.0, 16.0, 16.0), Color::GREEN),
            Primitive::BackdropBlur(BackdropBlurPrimitive::new(
                Rect::from_xywh(8.0, 8.0, 48.0, 48.0),
                CornerRadii::ZERO,
                1.0,
            )),
        ],
        OracleTolerance::BLUR,
        NO_DEFECTS,
    )
}

fn raster_promotion_fixture() -> GoldenFixture {
    let mut primitives = corner_marks();
    primitives.push(Primitive::line(
        Point::new(0.0, 60.0),
        Point::new(4.0, 60.0),
        Stroke::new(Color::BLACK, 1.0),
    ));
    let end = primitives.len();
    GoldenFixture {
        id: "raster_promotion",
        logical_size: VIEW,
        frames: 6,
        primitives,
        boundary_slices: vec![cached_slice(0, end)],
        oracle: OracleTolerance::LINE_EDGES,
        // The 48.5x60.5 paint bounds are fractional at 1x, and the line's
        // antialiased edge reaches past them at both scales. GPU-25 is
        // fixed: the frame composited from the snapshot shows what the
        // unsliced frame does (`pixel_goldens.rs`).
        known_defects: NO_DEFECTS,
    }
}

fn static_graphic_fixture() -> GoldenFixture {
    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="8" height="8" fill="blue"/><rect x="8" width="8" height="8" fill="lime"/><rect x="8" y="8" width="8" height="8" fill="red"/></svg>"#;
    let document = Arc::new(
        GraphicDocument::from_svg(SVG, GraphicIntent::Artwork).expect("corpus SVG parses"),
    );
    let mut ctx = RenderContext::new();
    ctx.draw_static_graphic(
        document,
        Rect::from_xywh(0.0, 0.0, 32.0, 32.0),
        GraphicFit::Fill,
        GraphicQuality::Automatic,
    );
    fixture(
        "static_graphic",
        VIEW,
        ctx.into_primitives(),
        OracleTolerance::EXACT,
        NO_DEFECTS,
    )
}

fn adjacent_boundary_slices_fixture() -> GoldenFixture {
    GoldenFixture {
        id: "adjacent_boundary_slices",
        logical_size: VIEW,
        frames: 4,
        primitives: vec![
            Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 16.0, 16.0), Color::RED),
            Primitive::filled_rect(Rect::from_xywh(40.0, 0.0, 16.0, 16.0), Color::GREEN),
        ],
        boundary_slices: vec![cached_slice(0, 1), cached_slice(1, 2)],
        oracle: OracleTolerance::EXACT,
        // GPU-16 is fixed (present-path review PF-9): the goldens show both
        // squares, and `pixel_goldens.rs` holds them to the unsliced frame.
        known_defects: NO_DEFECTS,
    }
}

fn stroked_sharp_rect_fixture() -> GoldenFixture {
    let mut primitives = corner_marks();
    primitives.push(Primitive::stroked_rect(
        Rect::from_xywh(16.0, 16.0, 16.0, 16.0),
        Stroke::new(Color::BLACK, 8.0),
    ));
    fixture(
        "stroked_sharp_rect",
        VIEW,
        primitives,
        OracleTolerance::LINE_EDGES,
        &["GPU-23"],
    )
}

/// A rounded fill between pixels, with four different corners, and a
/// rounded stroke on whole pixels. They go through `rounded_rect.wgsl`,
/// whose antialiased edge is arbitrated by the oracle (`SDF_EDGES`).
fn rounded_rect_fixture() -> GoldenFixture {
    let mut primitives = corner_marks();
    primitives.push(Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(12.5, 14.25, 25.0, 17.5))
            .fill(Color::GREEN)
            .corner_radii(CornerRadii::new(10.0, 2.0, 6.0, 0.0)),
    ));
    primitives.push(Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(14.0, 36.0, 22.0, 10.0))
            .stroke(Stroke::new(Color::RED, 3.0))
            .corner_radii(CornerRadii::all(4.0)),
    ));
    fixture(
        "rounded_rect",
        VIEW,
        primitives,
        OracleTolerance::SDF_EDGES,
        NO_DEFECTS,
    )
}

/// The full asymmetric corpus, in a stable order.
#[must_use]
pub fn asymmetric_corpus() -> Vec<GoldenFixture> {
    let mut corpus = group_fixtures();
    corpus.push(backdrop_blur_fixture());
    corpus.push(raster_promotion_fixture());
    corpus.push(static_graphic_fixture());
    corpus.push(adjacent_boundary_slices_fixture());
    corpus.push(stroked_sharp_rect_fixture());
    corpus.push(rounded_rect_fixture());
    corpus
}

/// Golden id for `fixture` at `scale`, for example `blur_group@2x`.
#[must_use]
pub fn golden_id(fixture: &GoldenFixture, scale: f32) -> String {
    format!("{}@{}x", fixture.id, scale.round() as u32)
}

/// A fresh off-screen renderer that shares the bundled Tuffy text system.
#[must_use]
pub fn golden_renderer() -> PixelRenderer {
    PixelRenderer::with_shader_registry_and_text_system(
        &ShaderRegistry::new(),
        Arc::new(Mutex::new(crate::fonts::text_system())),
    )
}

/// A CPU oracle that shares the bundled Tuffy text system, as
/// [`golden_renderer`] does.
#[must_use]
pub fn oracle_renderer() -> OracleRenderer {
    OracleRenderer::new(Arc::new(Mutex::new(crate::fonts::text_system())))
}

/// Whether `frame`, `fixture`'s frame at `scale`, may be written as its
/// golden.
///
/// A fixture that lists a known defect encodes that defect on purpose, and
/// its frame is written as it is. Any other fixture's frame must match the
/// CPU oracle within the fixture's tolerance class. Clearing an id from
/// `known_defects` therefore takes an oracle pass before the golden can
/// change.
///
/// # Errors
///
/// The oracle's report when the frame differs from the oracle's, both sizes
/// when the frame is not the size of the oracle's, or why the oracle cannot
/// draw the fixture.
pub fn oracle_verdict(
    fixture: &GoldenFixture,
    scale: f32,
    frame: &image::RgbaImage,
) -> Result<(), String> {
    if !fixture.known_defects.is_empty() {
        return Ok(());
    }
    let oracle = oracle_renderer()
        .render(&fixture.primitives, fixture.logical_size, scale)
        .map_err(|error| error.to_string())?;
    // `compare` asserts the two sizes agree. A frame of another size is
    // refused here instead, so the refusal names the golden it keeps.
    let (width, height) = frame.dimensions();
    let (oracle_width, oracle_height) = oracle.image().dimensions();
    if (width, height) != (oracle_width, oracle_height) {
        return Err(format!(
            "it is {width}x{height} pixels, and the CPU oracle's frame is \
             {oracle_width}x{oracle_height}"
        ));
    }
    let report = oracle.compare(frame, fixture.oracle);
    if report.passed {
        Ok(())
    } else {
        Err(format!("it differs from the CPU oracle: {report}"))
    }
}

/// Assert that `frame` matches `fixture`'s golden at `scale` within
/// [`PixelTolerance::GPU`].
///
/// A golden is written, missing or refreshed under `KUI_UPDATE_GOLDEN`,
/// only when [`oracle_verdict`] accepts the frame.
#[track_caller]
pub fn assert_corpus_golden(fixture: &GoldenFixture, scale: f32, frame: &image::RgbaImage) {
    assert_pixel_golden_gated(
        &golden_id(fixture, scale),
        frame,
        PixelTolerance::GPU,
        &|candidate| oracle_verdict(fixture, scale, candidate),
    );
}

/// [`assert_corpus_golden`] with an explicit golden directory and update
/// mode.
#[track_caller]
pub fn assert_corpus_golden_in(
    dir: &Path,
    fixture: &GoldenFixture,
    scale: f32,
    frame: &image::RgbaImage,
    update: bool,
) {
    assert_pixel_golden_gated_in(
        dir,
        &golden_id(fixture, scale),
        frame,
        PixelTolerance::GPU,
        update,
        &|candidate| oracle_verdict(fixture, scale, candidate),
    );
}

/// Render `fixture.frames` frames at `scale` with `renderer`; return the last.
///
/// Pass a fresh [`golden_renderer`] for each fixture: a reused renderer
/// carries raster-cache state from one fixture into the next.
#[must_use]
pub fn render_fixture(
    renderer: &mut PixelRenderer,
    fixture: &GoldenFixture,
    scale: f32,
) -> image::RgbaImage {
    assert!(
        fixture.frames >= 1,
        "fixture `{}` must render at least one frame",
        fixture.id,
    );
    let mut frame = renderer.render_to_image(
        &fixture.primitives,
        &fixture.boundary_slices,
        fixture.logical_size,
        scale,
    );
    for _ in 1..fixture.frames {
        frame = renderer.render_to_image(
            &fixture.primitives,
            &fixture.boundary_slices,
            fixture.logical_size,
            scale,
        );
    }
    frame
}
