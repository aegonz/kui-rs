//! Colour emoji through the harness: "a😀b"
//! in IBM Plex Sans at 13 pt, the grin from Apple Color Emoji by fallback,
//! drawn at 1x and 2x on the CoreText reference's dark background and
//! checked against its readings (`tests/data/coretext/reference.json`,
//! `readings.emoji`, row `plex-13-emoji`).
//!
//! KUI draws the grin 1 em square with a 1 em advance for now; CoreText
//! draws it 1.25 em square with a 1.3075 em advance. Both centre
//! it half the glyph's advance after its pen and 0.375 em above the
//! baseline, so the test checks:
//! - its pixels are coloured, so the run drew on the colour pipeline;
//! - its box is 1 em square (k × size, k = 1), and its pixels fill it;
//! - its centre sits half its own advance after its pen, as CoreText's
//!   sits half CoreText's advance after CoreText's pen (each within 1
//!   device px), and 0.375 em above the baseline, within 1 device px of
//!   CoreText's centre;
//! - its advance is 1 em (CoreText's is printed beside it);
//! - its pen is CoreText's (the same `a` before it), and the pen after it
//!   is printed against CoreText's;
//! - the mean colour of its ink is within [`MEAN_TOLERANCE`] of CoreText's.
//!
//! macOS only (Apple Color Emoji). Needs a Metal adapter: no adapter is a
//! failure. One test, so the device's raster worker starts once.

#![cfg(target_os = "macos")]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kui_app::Viewport;
use kui_app::testing::{Env, Harness};
use kui_core::layout::Align2;
use kui_core::phase::{Body, Config, MeasureCx, PaintCx, Rd, TextConfig, lane};
use kui_records::Paint;
use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, SystemFonts, TextEngine, TextStyle};
use kui_types::{Color, Size};
use serde_json::Value as Json;

const TEXT: &str = "a\u{1F600}b";
const GRIN: &str = "\u{1F600}";
const SIZE_PT: f32 = 13.0;
/// The text's top-left, in points: the reference's pen x.
const AT: [f32; 2] = [12.0, 8.0];
const CANVAS: [u32; 2] = [80, 32];
/// The reference's dark picture: its background and ink.
const BG: [u8; 3] = [0x0D, 0x11, 0x17];
const FG: [u8; 3] = [0xE6, 0xE8, 0xEC];
/// How far the mean sRGB of the grin's ink may sit from CoreText's, per
/// channel. Measured 2026-12-09 (macOS 27.2): KUI reads up to 14 levels
/// brighter (1x 191/151/62 against 179/145/57; 2x 212/168/61 against
/// 198/159/60). The images differ in size (1 em against 1.25 em), strike
/// and filter, so the edge pixels blended with the background weigh
/// differently; 24 leaves room for that and fails a faded or undecoded
/// grin. A tint by this near-white paint stays within it: kui-render's
/// RGBA oracle tests are the tint guard.
const MEAN_TOLERANCE: f64 = 24.0;
/// A pixel whose channels spread by more than this is the grin's: the
/// background's spread is 10 and the ink's 6, and any blend of the two
/// stays within 10.
const COLOURED: u8 = 24;

/// IBM Plex Sans, the default family, and Apple Color Emoji from the host
/// for the grin.
fn fonts() -> Arc<FontLibrary> {
    Arc::new(
        FontLibrary::builder()
            .system_fonts(SystemFonts::Curated)
            .app_family("Apple Color Emoji")
            .font_data(PLEX_SANS)
            .default_family(PLEX_SANS_FAMILY)
            .build(),
    )
}

fn style() -> TextStyle {
    TextStyle::default()
        .font_family(PLEX_SANS_FAMILY)
        .font_size(SIZE_PT)
}

/// The text, once, at `AT`.
struct Line {
    style: StyleId,
}

impl Body for Line {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints()
            .constrain(Size::new(CANVAS[0] as f32, CANVAS[1] as f32))
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.text_str_unbounded(
            AT,
            TEXT,
            self.style,
            Align2::LEFT_TOP,
            Paint::Literal(Color::rgb(FG[0], FG[1], FG[2])),
        );
    }
}

/// CoreText's reading of the grin at `scale` on the dark picture.
fn coretext(scale: u32) -> Json {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/coretext/reference.json");
    let doc: Json = serde_json::from_str(&std::fs::read_to_string(path).expect("reference.json"))
        .expect("JSON");
    let emoji = doc["readings"]["emoji"].as_array().expect("emoji readings");
    emoji
        .iter()
        .find(|e| {
            e["text"] == GRIN
                && e["row"] == "plex-13-emoji"
                && e["polarity"] == "dark"
                && e["scale"].as_u64() == Some(u64::from(scale))
        })
        .unwrap_or_else(|| panic!("the grin at {scale}x"))
        .clone()
}

fn nums<const N: usize>(value: &Json) -> [f64; N] {
    let array = value.as_array().expect("an array");
    std::array::from_fn(|i| array[i].as_f64().expect("a number"))
}

/// What the harness drew at `scale`, and what the shape says of it.
struct Drawn {
    /// The window's pixels, BGRA rows.
    pixels: Vec<u8>,
    width: u32,
    /// The grin's pen and baseline, device px from the window's top-left
    /// (the pen whole: a bitmap glyph sits on a whole pixel).
    pen: [i32; 2],
    /// The grin's box from its pen on the baseline, from the shape's ink.
    side: [i32; 2],
    /// The grin's advance and the pens before and after it, unrounded,
    /// device px from the text's left.
    advance: f32,
    pen_before: f32,
    pen_after: f32,
}

fn draw(fonts: &Arc<FontLibrary>, scale: u32) -> Drawn {
    let s = scale as f32;
    let mut engine = TextEngine::new(fonts);
    let shaped = engine.shape_style(TEXT, &style(), None, s).clone();
    assert!(
        shaped.has_color_faces(),
        "the grin comes from a colour face"
    );
    let run = &shaped.glyph_runs()[0];
    let located: Vec<_> = run.located().collect();
    assert_eq!(located.len(), 3, "a, the grin, b");
    let faces: Vec<u16> = located.iter().map(|(key, _)| key.face_index()).collect();
    assert!(
        faces[1] != faces[0] && faces[0] == faces[2],
        "the grin by fallback"
    );
    let (mut stops, mut bytes) = (Vec::new(), Vec::new());
    shaped.caret_stops(TEXT, &mut stops, &mut bytes);
    assert_eq!(stops.len(), 4, "{stops:?}");
    let grin = engine.shape_style(GRIN, &style(), None, s).clone();
    let ink = grin.ink().expect("the grin has ink");
    let baseline_from_top = grin.glyph_runs()[0].located().next().expect("a glyph").1[1];
    let [x0, y0] = AT.map(|at| (at * s).round() as i32);
    let (_, [x, y]) = located[1];
    let mut styles = DeclaredStyles::new();
    let body = Line {
        style: styles.declare(&style()),
    };
    let config = Config::default().with_text(TextConfig::new(Arc::clone(fonts), styles));
    let viewport = Viewport {
        width: CANVAS[0] * scale,
        height: CANVAS[1] * scale,
        scale: s,
    };
    let env = Env::PANEL
        .with_pixels()
        .with_viewport(viewport)
        .with_background(Color::rgb(BG[0], BG[1], BG[2]));
    let mut harness = Harness::with_config(env, config, body);
    assert!(harness.start_glyphs(fonts), "the device's raster worker");
    assert!(
        harness.wait_for_glyphs(Duration::from_secs(10)),
        "every glyph landed"
    );
    assert_eq!(
        baseline_from_top, y,
        "the grin alone sits on the line's baseline"
    );
    Drawn {
        pixels: harness.pixels(),
        width: viewport.width,
        pen: [x0 + x, y0 + y],
        side: [ink[2] - ink[0], ink[3] - ink[1]],
        advance: stops[2] - stops[1],
        pen_before: stops[1],
        pen_after: stops[2],
    }
}

impl Drawn {
    fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let at = ((y * self.width + x) * 4) as usize;
        let [blue, green, red] = [self.pixels[at], self.pixels[at + 1], self.pixels[at + 2]];
        [red, green, blue]
    }

    /// The box of the coloured pixels, `[left, top, right, bottom]`
    /// (max exclusive), and how many there are.
    fn coloured(&self) -> ([i32; 4], usize) {
        let height = self.pixels.len() as u32 / 4 / self.width;
        let mut bounds = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
        let mut count = 0;
        for y in 0..height {
            for x in 0..self.width {
                let p = self.rgb(x, y);
                let spread = p.iter().max().unwrap() - p.iter().min().unwrap();
                if spread > COLOURED {
                    count += 1;
                    let (x, y) = (x as i32, y as i32);
                    bounds = [
                        bounds[0].min(x),
                        bounds[1].min(y),
                        bounds[2].max(x + 1),
                        bounds[3].max(y + 1),
                    ];
                }
            }
        }
        (bounds, count)
    }

    /// The mean sRGB of the pixels in `bounds` that are not the
    /// background: the grin's ink, as CoreText's reading counts it.
    fn mean_of_ink(&self, bounds: [i32; 4]) -> [f64; 3] {
        let (mut sum, mut n) = ([0.0; 3], 0.0);
        for y in bounds[1]..bounds[3] {
            for x in bounds[0]..bounds[2] {
                let p = self.rgb(x as u32, y as u32);
                if p != BG {
                    for c in 0..3 {
                        sum[c] += f64::from(p[c]);
                    }
                    n += 1.0;
                }
            }
        }
        sum.map(|v| v / n)
    }
}

#[test]
fn a_grin_draws_in_colour_centred_as_coretext_centres_it() {
    let fonts = fonts();
    for scale in [1, 2] {
        let drawn = draw(&fonts, scale);
        let reading = coretext(scale);
        let size = SIZE_PT * scale as f32;
        let [pen_x, baseline] = drawn.pen;

        // Coloured, so the run drew on the colour pipeline.
        let (bounds, count) = drawn.coloured();
        assert!(
            count as f32 > size * size / 2.0,
            "{scale}x: {count} coloured pixels"
        );

        // k × size square (k = 1), its pixels filling it to within a
        // pixel of each edge (the image's rim is faint).
        assert_eq!(
            drawn.side,
            [size.round() as i32; 2],
            "{scale}x: 1 em square"
        );
        let [w, h] = [bounds[2] - bounds[0], bounds[3] - bounds[1]];
        assert!(
            (drawn.side[0] - 2..=drawn.side[0]).contains(&w)
                && (drawn.side[1] - 2..=drawn.side[1]).contains(&h),
            "{scale}x: coloured box {bounds:?} in a {:?} square",
            drawn.side
        );

        // The centre, from the pen on the baseline.
        let centre = [
            f64::from(bounds[0] + bounds[2]) / 2.0 - f64::from(pen_x),
            f64::from(bounds[1] + bounds[3]) / 2.0 - f64::from(baseline),
        ];
        let ct: [f64; 4] = nums(&reading["coretext_bounds_px"]);
        let ct_centre = [(ct[0] + ct[2]) / 2.0, (ct[1] + ct[3]) / 2.0];
        let ct_advance = reading["advance_px"].as_f64().expect("advance");
        let size = f64::from(size);
        assert!(
            (ct_centre[0] - ct_advance / 2.0).abs() <= 1.0,
            "{scale}x: CoreText centres its image half its advance after its pen"
        );
        assert!(
            (centre[0] - f64::from(drawn.advance) / 2.0).abs() <= 1.0,
            "{scale}x: centre x {:.2} px after the pen, half the advance is {:.2}",
            centre[0],
            drawn.advance / 2.0
        );
        assert!(
            (centre[1] - ct_centre[1]).abs() <= 1.0 && (centre[1] + 0.375 * size).abs() <= 1.0,
            "{scale}x: centre y {:.2} px from the baseline, CoreText's {:.2}",
            centre[1],
            ct_centre[1]
        );

        // The advance, 1 em; the pens.
        assert!(
            (f64::from(drawn.advance) - size).abs() < 0.01,
            "{scale}x: advance {} px, 1 em",
            drawn.advance
        );
        let pen_x_px = 12.0 * f64::from(scale);
        let ct_pen = reading["pen_px"].as_f64().expect("pen") - pen_x_px;
        let ct_pen_after = reading["pen_after_px"].as_f64().expect("pen after") - pen_x_px;
        assert!(
            (f64::from(drawn.pen_before) - ct_pen).abs() < 0.01,
            "{scale}x: the grin's pen {} px, CoreText's {ct_pen}",
            drawn.pen_before
        );

        // The colour.
        let mean = drawn.mean_of_ink(bounds);
        let ct_mean: [f64; 3] = nums(&reading["mean_srgb_of_ink"]);
        assert!(
            (0..3).all(|c| (mean[c] - ct_mean[c]).abs() <= MEAN_TOLERANCE),
            "{scale}x: mean sRGB of ink {mean:.1?}, CoreText's {ct_mean:.1?}"
        );
        eprintln!(
            "{scale}x: box {:?} px (CoreText {:.2} x {:.2}); centre from the pen {centre:.2?} \
             (CoreText {ct_centre:.2?}); advance {} px (CoreText {ct_advance}); pen after {} px \
             (CoreText {ct_pen_after:.3}); mean of ink {mean:.1?} (CoreText {ct_mean:.1?})",
            drawn.side,
            ct[2] - ct[0],
            ct[3] - ct[1],
            drawn.advance,
            drawn.pen_after,
        );
    }
}
