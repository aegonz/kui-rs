//! KUI's text against CoreText's, by optical weight (design note 1.13b §4.4).
//!
//! `tests/data/coretext/` holds pictures CoreText drew through an opaque,
//! layer-backed AppKit view into sRGB bitmaps (`tools/coretext-ref/render.swift`
//! made them; its header says how), and `reference.json`: the rows, the
//! pictures and the conditions they were drawn under. This test draws the
//! same text rows through the harness on the Metal device and compares
//! each row's **optical weight**: the sum over the row's box of
//! `(E_bg - E) / (E_bg - E_fg)`, with `E` the encoded luma
//! (`0.2126 R' + 0.7152 G' + 0.0722 B'`) of a stored sRGB pixel, so ink
//! counts as the display shows it, in either polarity, and a pixel of
//! offset between swash and CoreText does not change the sum.
//!
//! It prints today's ratios (KUI / CoreText) per polarity, face, size,
//! scale and smoothing arm (`--nocapture`), and asserts bands on the gated
//! faces (the bundled IBM Plex Sans and Tuffy), not today's exact ratios,
//! so a re-drawn picture does not break it on its own. The advisory faces
//! (the system UI font; JetBrains Mono when installed) are reported, never
//! gated. A reference that does not record the conditions it was drawn
//! under is refused.
//!
//! The reference also carries the readings the decoration and colour-emoji
//! PRs fit to: the native decoration geometry of every decorated row (read
//! from a PDF of the view, which puts strokes on the point grid as a window
//! does), a second drawing at more sizes and faces, and `fit.json`, the
//! sweep behind `FIT.md`'s decoration rule, which records the same
//! conditions and is refused without them or from another macOS build. The
//! tests below check that they are there and agree, and recompute the rule
//! on the sweep.
//!
//! Needs a Metal adapter: no adapter is a failure.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use kui_app::Viewport;
use kui_app::testing::{Env, Harness};
use kui_core::layout::Align2;
use kui_core::phase::{Body, Config, MeasureCx, PaintCx, Rd, TextConfig, lane};
use kui_records::Paint;
use kui_text::{
    DeclaredStyles, DecorationGeometry, DecorationMetrics, FamilyStatus, FontLibrary, Stroke,
    StyleId, SystemFonts, TextEngine, TextStyle, underline_pieces,
};
use kui_types::{Color, Size};
use serde_json::Value as Json;

/// Every gated row's KUI / CoreText weight lies in this band: wide on
/// purpose, so a broken harness (nothing drawn, the wrong ink) fails and
/// today's gap (0.46 to 1.50, 2026-12-07) does not.
const ROW_BAND: (f64, f64) = (1.0 / 3.0, 3.0);

/// Each picture's mean ratio over the gated rows, as measured when the
/// reference was drawn (macOS 27.2, build 26B123, `AppleFontSmoothing`
/// absent, 2026-12-07): polarity, scale, smoothing arm, mean. A mean may
/// move by [`MEAN_SLACK`] (a re-drawn reference, a raster change) before
/// this fails; the contrast curve's fit (design note 1.13b §4.2) moves them
/// on purpose and rewrites them.
const TODAY: [(&str, u32, &str, f64); 8] = [
    ("dark", 1, "on", 0.951),
    ("dark", 1, "off", 1.335),
    ("dark", 2, "on", 0.862),
    ("dark", 2, "off", 1.212),
    ("light", 1, "on", 0.556),
    ("light", 1, "off", 0.655),
    ("light", 2, "on", 0.675),
    ("light", 2, "off", 0.808),
];

/// How far a picture's mean ratio may move from [`TODAY`]'s, relative:
/// both sides are deterministic (three runs agreed to three decimals, and
/// the tool re-draws byte-identical pictures), so 5 % catches a real weight
/// change.
const MEAN_SLACK: f64 = 0.05;

/// How far, in device px, a gated row's ink-weighted centre row may sit
/// from CoreText's: KUI's baseline lands on CoreText's (measured within
/// 0.40 px on every gated row).
const CENTRE_SLACK_PX: f64 = 1.0;

/// How far, in device px, a gated row's ink may start or end from where
/// CoreText's does: the same face, size and line (hinting and x bins move
/// an edge by a pixel; measured 0 or 1 on every gated row).
const END_SLACK_PX: i64 = 2;

/// What a picture's background may differ from the reference's in any
/// stored channel at a row box's border: the box must hold its row's ink.
const BORDER_SLACK: u8 = 0;

fn data_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/coretext")
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

// ---------------------------------------------------------------------------
// The reference.

#[derive(Debug, Clone)]
struct Row {
    id: String,
    face: String,
    gated: bool,
    kind: String,
    size_pt: f32,
    text: String,
    baseline_pt: u32,
    box_pt: [u32; 4],
}

#[derive(Debug, Clone)]
struct Picture {
    file: String,
    polarity: String,
    fg: [u8; 3],
    bg: [u8; 3],
    scale: u32,
    smoothing: String,
}

/// A face: its id, the file KUI loads it from, whether it is gated, and its
/// weight class (OS/2 `usWeightClass`, as recorded). KUI's style asks each
/// face's family at the default weight, as CoreText drew it: a family asked
/// at a weight it lacks draws its nearest face (Tuffy's one face is 500;
/// F-688). `Reference::load` checks that a drawn face is static or of
/// weight 400.
#[derive(Debug)]
struct FaceRef {
    id: String,
    file: String,
    gated: bool,
    weight: u16,
}

#[derive(Debug)]
struct Reference {
    /// Whether the offscreen pictures were checked against a real window,
    /// as the tool recorded it ("not run" until the window run).
    window_validation: String,
    canvas_pt: [u32; 2],
    pen_x_pt: u32,
    faces: Vec<FaceRef>,
    rows: Vec<Row>,
    pictures: Vec<Picture>,
}

fn field<'a>(value: &'a Json, key: &str, what: &str) -> Result<&'a Json, String> {
    value
        .get(key)
        .ok_or_else(|| format!("{what} records no `{key}`: refused"))
}

fn text_of(value: &Json, key: &str, what: &str) -> Result<String, String> {
    (field(value, key, what)?.as_str().map(str::to_owned))
        .ok_or_else(|| format!("{what}'s `{key}` is not a string"))
}

fn num_of(value: &Json, key: &str, what: &str) -> Result<f64, String> {
    (field(value, key, what)?.as_f64()).ok_or_else(|| format!("{what}'s `{key}` is not a number"))
}

fn hex(value: &str) -> Result<[u8; 3], String> {
    let v = u32::from_str_radix(value.trim_start_matches('#'), 16).map_err(|e| e.to_string())?;
    Ok([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

impl Reference {
    /// The reference in `text`, refused when it does not record the
    /// conditions its pictures were drawn under (design note 1.13b §4.4):
    /// the macOS build, the `AppleFontSmoothing` value (a number, or
    /// `null` for absent), and per picture its backing scale, the view's
    /// opacity and the bitmap's colour space.
    fn parse(text: &str) -> Result<Self, String> {
        let doc: Json = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let conditions = field(&doc, "conditions", "the reference")?;
        if text_of(conditions, "macos_build", "the conditions")?.is_empty() {
            return Err("`macos_build` is empty".into());
        }
        let window_validation = text_of(conditions, "window_validation", "the conditions")?;
        match field(conditions, "apple_font_smoothing", "the conditions")? {
            Json::Null | Json::Number(_) => {}
            other => {
                return Err(format!(
                    "`apple_font_smoothing` is {other:?}, not a number or null"
                ));
            }
        }
        let canvas = (field(&doc, "canvas_pt", "the reference")?.as_array())
            .filter(|a| a.len() == 2)
            .ok_or("`canvas_pt` is not [width, height]")?;
        let canvas_pt = [0, 1].map(|i| canvas[i].as_f64().unwrap_or(0.0) as u32);
        let mut pictures = Vec::new();
        for p in field(&doc, "pictures", "the reference")?
            .as_array()
            .ok_or("`pictures` is no list")?
        {
            let file = text_of(p, "file", "a picture")?;
            let what = format!("picture {file}");
            let scale = num_of(p, "scale", &what)? as u32;
            if field(p, "view_opaque", &what)? != &Json::Bool(true) {
                return Err(format!("{what} was not drawn through an opaque view"));
            }
            if text_of(p, "colorspace", &what)? != "kCGColorSpaceSRGB" {
                return Err(format!("{what} is not an sRGB bitmap"));
            }
            let size = [
                num_of(p, "width_px", &what)?,
                num_of(p, "height_px", &what)?,
            ];
            if size != canvas_pt.map(|c| f64::from(c * scale)) {
                return Err(format!("{what} is {size:?} px, not the canvas at {scale}x"));
            }
            pictures.push(Picture {
                polarity: text_of(p, "polarity", &what)?,
                fg: hex(&text_of(p, "fg", &what)?)?,
                bg: hex(&text_of(p, "bg", &what)?)?,
                smoothing: text_of(p, "smoothing", &what)?,
                scale,
                file,
            });
        }
        let mut faces = Vec::new();
        for f in field(&doc, "faces", "the reference")?
            .as_array()
            .ok_or("`faces` is no list")?
        {
            let id = text_of(f, "id", "a face")?;
            let file = text_of(f, "kui_file", &id)?;
            let gated = field(f, "gated", &id)? == &Json::Bool(true);
            // A gated face is drawn from the file KUI loads, never by name.
            if gated && !text_of(f, "loaded_from", &id)?.ends_with(&file) {
                return Err(format!("gated face {id} was not drawn from {file}"));
            }
            let weight = num_of(f, "os2_weight_class", &id)? as u16;
            faces.push(FaceRef {
                id,
                file,
                gated,
                weight,
            });
        }
        let mut rows = Vec::new();
        for r in field(&doc, "rows", "the reference")?
            .as_array()
            .ok_or("`rows` is no list")?
        {
            let id = text_of(r, "id", "a row")?;
            let b = (field(r, "box_pt", &id)?.as_array())
                .filter(|b| b.len() == 4)
                .ok_or_else(|| format!("{id}'s box is not four numbers"))?;
            rows.push(Row {
                face: text_of(r, "face", &id)?,
                gated: field(r, "gated", &id)? == &Json::Bool(true),
                kind: text_of(r, "kind", &id)?,
                size_pt: num_of(r, "size_pt", &id)? as f32,
                text: text_of(r, "text", &id)?,
                baseline_pt: num_of(r, "baseline_pt", &id)? as u32,
                box_pt: [0, 1, 2, 3].map(|i| b[i].as_f64().unwrap_or(0.0) as u32),
                id,
            });
        }
        Ok(Self {
            window_validation,
            canvas_pt,
            pen_x_pt: num_of(&doc, "pen_x_pt", "the reference")? as u32,
            faces,
            rows,
            pictures,
        })
    }

    fn load() -> Self {
        let text =
            std::fs::read_to_string(data_dir().join("reference.json")).expect("reference.json");
        let reference = Self::parse(&text).unwrap_or_else(|e| panic!("reference.json: {e}"));
        reference.assert_drawn_faces_static_or_400();
        reference
    }

    /// Panics unless each face KUI draws text in (a `text` row's) is static
    /// or of weight 400. KUI asks every family at the default weight, 400
    /// (`style`): a static face ignores it, but a variable face is instanced
    /// at 400 while CoreText draws its default instance. A face whose file
    /// is missing is not drawn (`fonts`), so it is skipped.
    fn assert_drawn_faces_static_or_400(&self) {
        for face in &self.faces {
            let drawn = (self.rows.iter()).any(|row| row.face == face.id && row.kind == "text");
            if !drawn || face.weight == 400 {
                continue;
            }
            let path = match face.file.strip_prefix("~/") {
                Some(rest) => std::env::var_os("HOME").map(|home| PathBuf::from(home).join(rest)),
                None if face.file.starts_with('/') => Some(PathBuf::from(&face.file)),
                None => Some(workspace_root().join(&face.file)),
            };
            let Some(bytes) = path.and_then(|path| std::fs::read(path).ok()) else {
                continue;
            };
            assert!(
                !has_fvar(&bytes),
                "face {} ({}) is variable and of weight {}: KUI draws it at 400, CoreText at its \
                 default instance",
                face.id,
                face.file,
                face.weight
            );
        }
    }
}

/// Whether the font file `bytes` holds a variable face: an `fvar` table in
/// its table directory, or in any of a collection's.
fn has_fvar(bytes: &[u8]) -> bool {
    // The big-endian number of `len` bytes at `at`; 0 past the end.
    let be = |at: usize, len: usize| {
        (bytes.get(at..at + len)).map_or(0, |b| (b.iter()).fold(0, |v, &x| v << 8 | usize::from(x)))
    };
    let directories: Vec<usize> = if bytes.starts_with(b"ttcf") {
        (0..be(8, 4)).map(|i| be(12 + 4 * i, 4)).collect()
    } else {
        vec![0]
    };
    directories.into_iter().any(|at| {
        (0..be(at + 4, 2))
            .any(|i| bytes.get(at + 12 + 16 * i..at + 16 + 16 * i) == Some(b"fvar".as_slice()))
    })
}

// ---------------------------------------------------------------------------
// Optical weight.

/// An sRGB-encoded picture: `width` × `height` RGB pixels, rows packed.
struct Image {
    width: u32,
    rgb: Vec<u8>,
}

impl Image {
    fn png(path: &Path) -> Self {
        let image = image::open(path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            .to_rgb8();
        Self {
            width: image.width(),
            rgb: image.into_raw(),
        }
    }

    /// The harness's read-back: B, G, R, A rows packed.
    fn bgra(width: u32, bgra: &[u8]) -> Self {
        let rgb = bgra
            .chunks_exact(4)
            .flat_map(|p| [p[2], p[1], p[0]])
            .collect();
        Self { width, rgb }
    }

    fn at(&self, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * self.width + x) * 3) as usize;
        [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]]
    }
}

/// Encoded luma: the stored bytes' Rec. 709 weights, without decoding.
fn luma(p: [u8; 3]) -> f64 {
    (0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])) / 255.0
}

/// The summed ink over `bx` (device px, right and bottom exclusive): each
/// pixel's share of the way from the background `bg` to the ink `fg`, in
/// encoded luma.
fn optical_weight(image: &Image, bx: [u32; 4], fg: [u8; 3], bg: [u8; 3]) -> f64 {
    let (background, ink) = (luma(bg), luma(fg));
    let mut sum = 0.0;
    for y in bx[1]..bx[3] {
        for x in bx[0]..bx[2] {
            sum += (background - luma(image.at(x, y))) / (background - ink);
        }
    }
    sum
}

/// The box's border pixels that differ from `bg`: ink the box cuts.
fn border_ink(image: &Image, bx: [u32; 4], bg: [u8; 3]) -> usize {
    let off = |p: [u8; 3]| p.iter().zip(bg).any(|(a, b)| a.abs_diff(b) > BORDER_SLACK);
    let rows = (bx[0]..bx[2]).flat_map(|x| [(x, bx[1]), (x, bx[3] - 1)]);
    let cols = (bx[1]..bx[3]).flat_map(|y| [(bx[0], y), (bx[2] - 1, y)]);
    rows.chain(cols)
        .filter(|&(x, y)| off(image.at(x, y)))
        .count()
}

/// The columns holding ink past a quarter in `bx` (left inclusive, right
/// exclusive), and the most ink any pixel there holds.
fn ink_extent(image: &Image, bx: [u32; 4], fg: [u8; 3], bg: [u8; 3]) -> (u32, u32, f64) {
    let (background, full) = (luma(bg), luma(fg));
    let (mut left, mut right, mut most) = (u32::MAX, 0, 0.0_f64);
    for y in bx[1]..bx[3] {
        for x in bx[0]..bx[2] {
            let ink = (background - luma(image.at(x, y))) / (background - full);
            most = most.max(ink);
            if ink > 0.25 {
                left = left.min(x);
                right = right.max(x + 1);
            }
        }
    }
    (left, right, most)
}

/// The ink-weighted mean row of `bx`, in device px from the picture's top
/// (a pixel's row counts at its centre; lighter-than-background pixels
/// count as no ink).
fn ink_centre_row(image: &Image, bx: [u32; 4], fg: [u8; 3], bg: [u8; 3]) -> f64 {
    let (background, full) = (luma(bg), luma(fg));
    let (mut total, mut moment) = (0.0, 0.0);
    for y in bx[1]..bx[3] {
        for x in bx[0]..bx[2] {
            let ink = ((background - luma(image.at(x, y))) / (background - full)).max(0.0);
            total += ink;
            moment += ink * (f64::from(y) + 0.5);
        }
    }
    moment / total
}

// ---------------------------------------------------------------------------
// KUI's side.

/// The family name KUI resolves each face id by.
fn family(face: &str) -> &'static str {
    match face {
        "plex" => "IBM Plex Sans",
        "tuffy" => "Tuffy",
        "sfns" => ".SF NS",
        "jbmono" => "JetBrains Mono",
        other => panic!("a face id the test does not know: {other}"),
    }
}

/// Where a face's recorded file is: repository-relative, absolute, or
/// `~/` under `HOME` (the tool records a file under the home directory in
/// that form, so no recorded path names the user); `None` without `HOME`.
fn face_path(file: &str) -> Option<PathBuf> {
    if let Some(rest) = file.strip_prefix("~/") {
        return std::env::var_os("HOME").map(|home| PathBuf::from(home).join(rest));
    }
    Some(if file.starts_with('/') {
        PathBuf::from(file)
    } else {
        workspace_root().join(file)
    })
}

/// The reference's text faces from the files they name, no host font, and
/// the face ids in the library's face order. A face whose file is missing
/// (an advisory face on another machine) is left out, and so is a face that
/// only decorated rows use (the decoration fit's system faces: KUI draws no
/// text in them here).
fn fonts(reference: &Reference) -> &'static (Arc<FontLibrary>, Vec<String>) {
    static LIBRARY: OnceLock<(Arc<FontLibrary>, Vec<String>)> = OnceLock::new();
    LIBRARY.get_or_init(|| {
        let mut builder = FontLibrary::builder().system_fonts(SystemFonts::None);
        let mut order = Vec::new();
        let drawn = |id: &str| (reference.rows.iter()).any(|r| r.face == id && r.kind == "text");
        for face in reference.faces.iter().filter(|f| drawn(&f.id)) {
            let read = (face_path(&face.file).ok_or_else(|| "HOME is not set".to_owned()))
                .and_then(|path| {
                    std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
                });
            match read {
                Ok(bytes) => {
                    builder = builder.font_data(bytes);
                    order.push(face.id.clone());
                }
                Err(error) => assert!(!face.gated, "gated face {}: {error}", face.id),
            }
        }
        let library = builder.default_family(family("plex")).build();
        assert_eq!(library.face_count(), order.len(), "one face per file");
        (Arc::new(library), order)
    })
}

/// Whether KUI draws `row` in the row's own face: every shaped glyph's
/// face is the one loaded from the row's file, not a fallback.
fn in_own_face(reference: &Reference, row: &Row) -> bool {
    let (library, order) = fonts(reference);
    let Some(index) = order.iter().position(|id| *id == row.face) else {
        return false;
    };
    let mut engine = TextEngine::new(library);
    let shaped = engine.shape_style(&row.text, &style(row), None, 1.0);
    (shaped.glyph_runs().iter())
        .flat_map(|run| run.located())
        .all(|(key, _)| usize::from(key.face_index()) == index)
}

/// The reference's text rows in one window: each at the row's pen and
/// baseline, in the picture's ink.
struct Lines {
    canvas: Size,
    lines: Vec<(String, StyleId, [f32; 2])>,
    ink: Paint,
}

impl Body for Lines {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(self.canvas)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        for (text, style, at) in &self.lines {
            cx.text_str_unbounded(*at, text, *style, Align2::LEFT_TOP, self.ink);
        }
    }
}

fn style(row: &Row) -> TextStyle {
    TextStyle::default()
        .font_family(family(&row.face))
        .font_size(row.size_pt)
}

/// The face `face` at `size` points, asked at the default weight as every
/// reference row's face is (F-688: a static face of another weight draws
/// as the family's nearest).
fn face_style(face: &str, size: f32) -> TextStyle {
    TextStyle::default()
        .font_family(family(face))
        .font_size(size)
}

/// KUI's picture of `rows` at `scale` on `bg` in `fg`, glyphs landed.
fn kui_picture(
    reference: &Reference,
    rows: &[&Row],
    scale: u32,
    fg: [u8; 3],
    bg: [u8; 3],
) -> Image {
    let fonts = &fonts(reference).0;
    let mut engine = TextEngine::new(fonts);
    let mut styles = DeclaredStyles::new();
    let s = scale as f32;
    let lines = rows
        .iter()
        .map(|row| {
            // The text's top, so its whole-pixel baseline lands on the row's.
            let shaped = engine.shape_style(&row.text, &style(row), None, s);
            let run = shaped.glyph_runs().first().expect("one line");
            let (_, [_, baseline_px]) = run.located().next().expect("a glyph");
            let top = row.baseline_pt as f32 - baseline_px as f32 / s;
            (
                row.text.clone(),
                styles.declare(&style(row)),
                [reference.pen_x_pt as f32, top],
            )
        })
        .collect();
    let [w, h] = reference.canvas_pt;
    let body = Lines {
        canvas: Size::new(w as f32, h as f32),
        lines,
        ink: Paint::Literal(Color::rgb(fg[0], fg[1], fg[2])),
    };
    let config = Config::default().with_text(TextConfig::new(Arc::clone(fonts), styles));
    let viewport = Viewport {
        width: w * scale,
        height: h * scale,
        scale: s,
    };
    let env = Env::PANEL
        .with_pixels()
        .with_viewport(viewport)
        .with_background(Color::rgb(bg[0], bg[1], bg[2]));
    let mut harness = Harness::with_config(env, config, body);
    assert!(harness.start_glyphs(fonts), "the device's raster worker");
    assert!(
        harness.wait_for_glyphs(Duration::from_secs(10)),
        "every glyph landed"
    );
    Image::bgra(viewport.width, &harness.pixels())
}

fn px(bx: [u32; 4], scale: u32) -> [u32; 4] {
    bx.map(|v| v * scale)
}

// ---------------------------------------------------------------------------
// Tests.

#[test]
fn a_reference_without_its_conditions_is_refused() {
    let good = std::fs::read_to_string(data_dir().join("reference.json")).expect("reference.json");
    assert!(
        Reference::parse(&good).is_ok(),
        "the committed reference is accepted"
    );
    for (key, broken) in [
        ("macos_build", "\"macos_build\" :"),
        ("apple_font_smoothing", "\"apple_font_smoothing\" :"),
        ("window_validation", "\"window_validation\" :"),
        ("view_opaque", "\"view_opaque\" :"),
        ("colorspace", "\"colorspace\" :"),
        ("scale", "\"scale\" :"),
    ] {
        let renamed = good.replace(&format!("\"{key}\" :"), &format!("\"{key}_gone\" :"));
        assert_ne!(renamed, good, "the reference names `{key}` as `{broken}`");
        let error = Reference::parse(&renamed).expect_err(key);
        assert!(
            error.contains(key) && error.contains("refused"),
            "{key}: {error}"
        );
    }
    let unsmoothed = good.replace(
        "\"apple_font_smoothing\" : null",
        "\"apple_font_smoothing\" : 0",
    );
    assert!(
        Reference::parse(&unsmoothed).is_ok(),
        "a recorded 0 (smoothing off) is a condition"
    );
    let named = good.replace(
        "\"apple_font_smoothing\" : null",
        "\"apple_font_smoothing\" : \"on\"",
    );
    assert!(
        Reference::parse(&named).is_err(),
        "a value that is not a number or null"
    );
    // A condition present with a value the comparison cannot stand on.
    for (from, to) in [
        ("\"view_opaque\" : true", "\"view_opaque\" : false"),
        (
            "\"colorspace\" : \"kCGColorSpaceSRGB\"",
            "\"colorspace\" : \"kCGColorSpaceLinearSRGB\"",
        ),
        ("\"width_px\" : 460\n", "\"width_px\" : 461\n"),
        (
            "\"loaded_from\" : \"crates/kui-text/fonts/Tuffy.ttf\"",
            "\"loaded_from\" : \"/Library/Fonts/Tuffy.ttf\"",
        ),
        (
            "\"macos_build\" : \"",
            "\"macos_build\" : \"\", \"was\" : \"",
        ),
    ] {
        let changed = good.replacen(from, to, 1);
        assert_ne!(changed, good, "the reference holds `{from}`");
        assert!(Reference::parse(&changed).is_err(), "{to} is accepted");
    }
}

/// A face under the home directory is recorded as `~/...` and read from
/// `HOME`. No recorded path names a user: every face file is
/// repository-relative, `~/`, or the system's, and neither data file holds
/// a home directory, this machine's or another's.
#[test]
fn recorded_paths_name_no_user() {
    let home = std::env::var("HOME").expect("HOME");
    let font = "Library/Fonts/JetBrainsMono-Regular.ttf";
    assert_eq!(
        face_path(&format!("~/{font}")),
        Some(Path::new(&home).join(font))
    );
    assert_eq!(
        face_path("/Library/x.ttf"),
        Some(PathBuf::from("/Library/x.ttf"))
    );
    assert_eq!(
        face_path("crates/x.ttf"),
        Some(workspace_root().join("crates/x.ttf"))
    );
    for face in reference_doc()["faces"].as_array().expect("faces") {
        for key in ["kui_file", "loaded_from"] {
            let file = face[key].as_str().unwrap_or_default();
            let relative = !file.is_empty() && !file.starts_with(['/', '~']);
            let shaped = ["~/", "/System/Library/", "/Library/"]
                .iter()
                .any(|root| file.starts_with(root));
            assert!(relative || shaped, "{key} {file:?} in {face:?}");
        }
    }
    for name in ["reference.json", "fit.json"] {
        let text = std::fs::read_to_string(data_dir().join(name)).expect(name);
        let homes = ["/Users/", "/home/"]
            .into_iter()
            .chain(Some(home.as_str()).filter(|h| h.len() > 1));
        for home in homes {
            assert!(!text.contains(home), "{name} holds {home}");
        }
    }
}

#[test]
fn optical_weight_counts_ink_in_encoded_luma_in_either_polarity() {
    let (dark, light) = ([0x0d, 0x11, 0x17], [0xff; 3]);
    let ink_on = |bg: [u8; 3], fg: [u8; 3], share: f64| {
        // One full-ink pixel and one pixel `share` of the way in stored
        // bytes, then background.
        let mid = [0, 1, 2].map(|i| {
            (f64::from(bg[i]) + share * (f64::from(fg[i]) - f64::from(bg[i]))).round() as u8
        });
        let mut rgb = [bg; 8].concat();
        rgb[..3].copy_from_slice(&fg);
        rgb[3..6].copy_from_slice(&mid);
        optical_weight(&Image { width: 8, rgb }, [0, 0, 8, 1], fg, bg)
    };
    let dark_on_light = ink_on(light, dark, 0.5);
    let light_on_dark = ink_on(dark, light, 0.5);
    // A pixel half way in stored (encoded) bytes is half an ink pixel: in
    // linear light it would count about 0.21 or 0.79.
    assert!((dark_on_light - 1.5).abs() < 0.01, "{dark_on_light}");
    assert!((light_on_dark - 1.5).abs() < 0.01, "{light_on_dark}");
    // Moving the ink by a pixel inside the box changes nothing.
    let mut rgb = [light; 8].concat();
    rgb[9..12].copy_from_slice(&dark);
    let moved = optical_weight(&Image { width: 8, rgb }, [0, 0, 8, 1], dark, light);
    assert!((moved - 1.0).abs() < 1e-9, "{moved}");
}

/// The readings the decoration and colour-emoji tests check against are in
/// the reference: each decorated row's strokes in every picture, and the
/// emoji line's ink boxes and CoreText bounds at both scales in both
/// polarities.
#[test]
fn the_reference_carries_the_decoration_and_emoji_readings() {
    let text = std::fs::read_to_string(data_dir().join("reference.json")).expect("reference.json");
    let doc: Json = serde_json::from_str(&text).expect("JSON");
    let readings = doc.get("readings").expect("readings");
    let decorations = readings
        .get("decorations")
        .and_then(Json::as_array)
        .expect("decorations");
    let reference = Reference::load();
    let decorated = reference
        .rows
        .iter()
        .filter(|r| r.kind != "text" && r.kind != "emoji")
        .count();
    assert_eq!(decorations.len(), decorated * reference.pictures.len());
    for reading in decorations {
        // A 2x bitmap snaps strokes to its own pixels; a window does not.
        let at_1x = reading
            .get("picture")
            .and_then(Json::as_str)
            .is_some_and(|p| p.contains("-1x"));
        assert_eq!(
            reading.get("native"),
            Some(&Json::Bool(at_1x)),
            "{reading:?}"
        );
        assert_eq!(reading.get("native_note").is_some(), !at_1x, "{reading:?}");
        for stroke in ["underline", "strikethrough"] {
            let thickness = reading
                .get(stroke)
                .and_then(|s| s.get("thickness_px"))
                .and_then(Json::as_f64);
            assert!(
                thickness.is_some_and(|t| t > 0.2),
                "{stroke} in {reading:?}"
            );
        }
    }
    let emoji = readings
        .get("emoji")
        .and_then(Json::as_array)
        .expect("emoji");
    for scale in [1.0, 2.0] {
        for polarity in ["dark", "light"] {
            let grin = emoji.iter().find(|e| {
                e.get("text").and_then(Json::as_str) == Some("\u{1F600}")
                    && e.get("scale").and_then(Json::as_f64) == Some(scale)
                    && e.get("polarity").and_then(Json::as_str) == Some(polarity)
            });
            let grin = grin.unwrap_or_else(|| panic!("the grin at {scale}x on {polarity}"));
            for key in ["ink_box_px", "coretext_bounds_px"] {
                assert!(
                    grin.get(key)
                        .and_then(Json::as_array)
                        .is_some_and(|b| b.len() == 4),
                    "{key} in {grin:?}"
                );
            }
            assert_eq!(
                grin.get("font").and_then(Json::as_str),
                Some("AppleColorEmoji")
            );
        }
    }
}

fn reference_doc() -> Json {
    let text = std::fs::read_to_string(data_dir().join("reference.json")).expect("reference.json");
    serde_json::from_str(&text).expect("reference.json is JSON")
}

/// The number at `path` in `value`, NaN when it is missing.
fn num(value: &Json, path: &[&str]) -> f64 {
    let leaf = path.iter().fold(value, |v, key| &v[*key]);
    leaf.as_f64().unwrap_or(f64::NAN)
}

/// The second drawing's colour emoji: the grin at every size at both
/// scales, its advance scaling with the picture and holding the glyph's
/// CoreText bounds, every reading drawn by the bitmap; and both pictures at
/// their recorded sizes, the 2x one (the PDF's raster) marked native for
/// decorations only.
#[test]
fn the_second_drawing_carries_every_emoji_size_and_its_pictures() {
    let doc = reference_doc();
    let second = &doc["second_drawing"];
    let sizes: Vec<f64> = (second["rows"].as_array().expect("second rows").iter())
        .filter(|r| r["kind"] == "emoji")
        .map(|r| num(r, &["size_pt"]))
        .collect();
    assert_eq!(sizes, [9.0, 11.0, 16.0, 20.0, 24.0, 32.0, 48.0]);
    let emoji = doc["readings"]["emoji"].as_array().expect("emoji");
    for reading in emoji {
        assert_eq!(reading["drawn_by"], "bitmap", "{reading:?}");
    }
    for size in sizes.iter().chain(&[13.0]) {
        let at = |scale: f64| {
            let grin = emoji.iter().find(|e| {
                e["text"] == "\u{1F600}"
                    && num(e, &["font_size_pt"]) == *size
                    && num(e, &["scale"]) == scale
            });
            grin.unwrap_or_else(|| panic!("the grin at {size} pt, {scale}x"))
        };
        let (one, two) = (at(1.0), at(2.0));
        assert!(
            (num(two, &["advance_px"]) - 2.0 * num(one, &["advance_px"])).abs() < 0.01,
            "{size} pt: {one:?} {two:?}"
        );
        for grin in [one, two] {
            let bounds = grin["coretext_bounds_px"].as_array().expect("bounds");
            let width = bounds[2].as_f64().unwrap_or(f64::NAN) - bounds[0].as_f64().unwrap_or(0.0);
            assert!(num(grin, &["advance_px"]) >= width - 0.01, "{grin:?}");
        }
    }
    let canvas = (second["canvas_pt"].as_array())
        .filter(|c| c.len() == 2)
        .map(|c| [0, 1].map(|i| c[i].as_f64().unwrap_or(f64::NAN)))
        .expect("the second canvas is [width, height]");
    let pictures = second["pictures"].as_array().expect("pictures");
    assert_eq!(pictures.len(), 2);
    for picture in pictures {
        let file = picture["file"].as_str().expect("file");
        let image = image::open(data_dir().join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
        let scale = num(picture, &["scale"]);
        assert_eq!(
            [f64::from(image.width()), f64::from(image.height())],
            canvas.map(|c| c * scale),
            "{file}"
        );
        assert_eq!(
            f64::from(image.width()),
            num(picture, &["width_px"]),
            "{file}"
        );
        let note = picture["native_note"].as_str();
        assert_eq!(
            note.is_some_and(|n| n.contains("decorations only")),
            scale == 2.0,
            "{file}: {note:?}"
        );
    }
}

/// Every decorated row of both drawings carries its native geometry: each
/// stroke's pieces as [start, end, centre, width] in points from the pen,
/// and the tool's check of the 1x bitmap against them, in the stroke's
/// rows and at its pieces' ends. The tool exits above 0.03, so the bound
/// here only guards a hand-edited file. The marked row, an emulation of an
/// input method's clauses, says so on the row and on its geometry.
#[test]
fn the_native_decoration_geometry_is_recorded_and_checked() {
    let doc = reference_doc();
    let geometry = doc["readings"]["decoration_geometry"]
        .as_array()
        .expect("decoration_geometry");
    let decorated = |rows: &Json| {
        (rows.as_array().expect("rows").iter())
            .filter(|r| r["kind"] != "text" && r["kind"] != "emoji")
            .count()
    };
    assert_eq!(
        geometry.len(),
        decorated(&doc["rows"]) + decorated(&doc["second_drawing"]["rows"])
    );
    let second = doc["second_drawing"]["rows"].as_array().expect("rows");
    let marked: Vec<&Json> = (second.iter().chain(geometry))
        .filter(|r| r["kind"] == "marked")
        .collect();
    assert_eq!(marked.len(), 2, "the marked row and its geometry");
    for m in marked {
        let note = m["native_note"].as_str();
        assert!(note.is_some_and(|n| n.contains("emulation")), "{m:?}");
    }
    for g in geometry {
        // The underlined colour glyph and the marked row are underlined only.
        let strokes: &[&str] = if g["kind"] == "underline_emoji" || g["kind"] == "marked" {
            &["underline"]
        } else {
            &["underline", "strikethrough"]
        };
        for stroke in strokes {
            let s = &g[*stroke];
            let pieces = (s["pieces_pt_from_pen"].as_array())
                .unwrap_or_else(|| panic!("{stroke} pieces in {g:?}"));
            assert!(!pieces.is_empty(), "{stroke} in {g:?}");
            for piece in pieces {
                let p = piece.as_array().expect("[x0, x1, centre, width]");
                let x = |i: usize| p[i].as_f64().unwrap_or(f64::NAN);
                assert!(
                    p.len() == 4 && x(0) < x(1) && x(3) > 0.2,
                    "{piece:?} in {g:?}"
                );
            }
            let check = &g["raster_1x_max_delta"];
            let ends = num(check, &[&format!("{stroke}_ends")]);
            assert!(ends <= 0.03, "{stroke} ends in {g:?}");
            if s["uniform"] == true {
                assert!(num(check, &[stroke]) <= 0.03, "{stroke} rows in {g:?}");
            }
        }
    }
}

/// `fit.json`'s rows, refused when the file does not record the conditions
/// it was drawn under, or records another macOS build or tool source than
/// `reference` (`reference.json`): the two are drawn together, by one tool
/// on one system. The tool's source is its git blob id (`tool_blob`, 40 hex
/// digits).
fn parse_fit(text: &str, reference: &Json) -> Result<Vec<Json>, String> {
    let mut doc: Json = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let conditions = field(&doc, "conditions", "fit.json")?;
    let drawn = field(reference, "conditions", "the reference")?;
    for key in ["macos_build", "tool_blob"] {
        let ours = text_of(conditions, key, "fit.json's conditions")?;
        let theirs = text_of(drawn, key, "the reference's conditions")?;
        if ours.is_empty() || ours != theirs {
            return Err(format!(
                "fit.json's `{key}` is {ours:?}, the reference's {theirs:?}: refused"
            ));
        }
    }
    let blob = text_of(conditions, "tool_blob", "fit.json's conditions")?;
    if blob.len() != 40 || !blob.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!(
            "`tool_blob` {blob:?} is not a git blob id: refused"
        ));
    }
    match doc.get_mut("rows").map(Json::take) {
        Some(Json::Array(rows)) => Ok(rows),
        _ => Err("fit.json's `rows` is no list: refused".into()),
    }
}

/// `fit.json`'s rows: one decorated line per face, size and baseline phase.
fn fit_rows() -> Vec<Json> {
    let text = std::fs::read_to_string(data_dir().join("fit.json")).expect("fit.json");
    parse_fit(&text, &reference_doc()).unwrap_or_else(|e| panic!("fit.json: {e}"))
}

/// `fit.json` is refused without its conditions (the old bare list too),
/// and when it records another macOS build or tool source than
/// `reference.json`, or none; a tool source in both that is not a blob id
/// is refused too.
#[test]
fn a_fit_without_its_conditions_is_refused() {
    let reference = reference_doc();
    let text = std::fs::read_to_string(data_dir().join("fit.json")).expect("fit.json");
    assert_eq!(parse_fit(&text, &reference).map(|rows| rows.len()), Ok(457));
    let good: Json = serde_json::from_str(&text).expect("fit.json is JSON");
    let refused = |doc: &Json, why: &str| {
        let error = parse_fit(&doc.to_string(), &reference).expect_err(why);
        assert!(error.contains("refused"), "{why}: {error}");
    };
    refused(&good["rows"], "the rows alone");
    let mut bare = good.clone();
    bare.as_object_mut()
        .expect("an object")
        .remove("conditions");
    refused(&bare, "no conditions");
    for key in ["macos_build", "tool_blob"] {
        for value in ["", "26A1"] {
            let mut other = good.clone();
            other["conditions"][key] = Json::from(value);
            refused(&other, &format!("{key} {value:?}"));
        }
        let mut gone = good.clone();
        let conditions = gone["conditions"].as_object_mut().expect("an object");
        conditions.remove(key);
        refused(&gone, &format!("no {key}"));
    }
    let malformed = Json::from("not a blob");
    let (mut fit, mut reference) = (good, reference.clone());
    fit["conditions"]["tool_blob"] = malformed.clone();
    reference["conditions"]["tool_blob"] = malformed;
    let error = parse_fit(&fit.to_string(), &reference).expect_err("a malformed id");
    assert!(error.contains("not a git blob id"), "{error}");
}

/// The second drawing's decorated rows equal `fit.json`'s rows at the same
/// face and size with the baseline on the grid (both strokes' centre,
/// thickness, snapping and piece count), so the two files cannot drift
/// apart unnoticed.
#[test]
fn the_second_drawing_agrees_with_fit_json() {
    let doc = reference_doc();
    let fit = fit_rows();
    let geometry = doc["readings"]["decoration_geometry"]
        .as_array()
        .expect("decoration_geometry");
    let mut matched = 0;
    for g in geometry
        .iter()
        .filter(|g| g["drawing"] == 2 && g["kind"] == "decorated")
    {
        let row = fit.iter().find(|r| {
            r["face"] == g["face"]
                && num(r, &["size_pt"]) == num(g, &["size_pt"])
                && num(r, &["baseline_phase_pt"]) == 0.0
        });
        let row = row.unwrap_or_else(|| panic!("no fit.json row for {}", g["row"]));
        for stroke in ["underline", "strikethrough"] {
            let (drawn, fitted) = (&g[stroke], &row[stroke]);
            let pieces = drawn["pieces_pt_from_pen"].as_array().map(Vec::len);
            let same = ["centre_pt_below_baseline", "thickness_pt"]
                .iter()
                .all(|key| num(drawn, &[key]) == num(fitted, &[key]))
                && drawn["on_point_grid"] == fitted["on_point_grid"]
                && pieces == fitted["pieces"].as_u64().map(|n| n as usize);
            assert!(same, "{} {stroke}: {drawn:?} against {fitted:?}", g["row"]);
        }
        matched += 1;
    }
    assert_eq!(matched, 12, "the second drawing's decorated rows");
}

/// CoreText's metrics for one `fit.json` row, as kui-text's rule takes
/// them.
fn coretext_metrics(row: &Json) -> DecorationMetrics {
    let metric = |key: &str| num(row, &["metrics_pt", key]);
    DecorationMetrics {
        ascent: metric("ascent"),
        descent: metric("descent"),
        line_gap: metric("leading"),
        underline_thickness: metric("underline_thickness"),
        x_height: metric("x_height"),
    }
}

/// TextKit's line height for one `fit.json` row from CoreText's metrics:
/// `round(A) + round(D) + L`.
fn line_height(row: &Json) -> f64 {
    let metric = |key: &str| num(row, &["metrics_pt", key]);
    let round = |x: f64| (x + 0.5).floor();
    round(metric("ascent")) + round(metric("descent")) + metric("leading")
}

/// One stroke of kui-text's rule placed as FIT.md reads a `fit.json` row:
/// whether it snaps, its centre below the baseline and its thickness, in
/// points. The rule's offsets are from the baseline; a snapped stroke's
/// top goes on the point grid below a baseline at `phase` (`ceil(phase)`
/// plus the offset), a hairline hangs from the baseline itself.
fn placed(stroke: Stroke, phase: f64) -> (bool, f64, f64) {
    let (offset, t) = (f64::from(stroke.offset), f64::from(stroke.thickness));
    if stroke.hairline {
        (false, offset, t)
    } else {
        (true, phase.ceil() + offset + t / 2.0 - phase, t)
    }
}

/// FIT.md's rule, kui-text's `DecorationGeometry::from_metrics` on
/// CoreText's metrics, recomputed on `fit.json`: it holds on every row but
/// the ones FIT.md lists. A re-drawn `fit.json` that moves any row fails
/// here, so FIT.md cannot go stale on its own; a change to the shared rule
/// that moves a row fails here too.
#[test]
fn fit_md_rule_holds_on_fit_json() {
    let rows = fit_rows();
    assert_eq!(rows.len(), 457);
    let close = |a: f64, b: f64| (a - b).abs() < 1e-3;
    let (mut underline_misses, mut strike_misses) = (Vec::new(), Vec::new());
    for row in &rows {
        let id = format!(
            "{} {} {}",
            row["face"].as_str().unwrap_or("?"),
            num(row, &["size_pt"]),
            num(row, &["baseline_phase_pt"])
        );
        let (u, s) = (&row["underline"], &row["strikethrough"]);
        let phase = num(row, &["baseline_phase_pt"]);
        let geometry = DecorationGeometry::from_metrics(&coretext_metrics(row));
        let (snaps, centre, t) = placed(geometry.underline, phase);
        // The hairline decision and the thickness hold on every row.
        assert_eq!(snapped(u), snaps, "{id}: hairline decision");
        assert!(
            close(num(u, &["thickness_pt"]), t),
            "{id}: underline thickness"
        );
        if !close(num(u, &["centre_pt_below_baseline"]), centre) {
            underline_misses.push(id.clone());
        }
        // The strike follows TextKit's line height, which is
        // round(A) + round(D) + L on every row.
        assert!(
            close(line_height(row), num(row, &["textkit_line_pt", "height"])),
            "{id}: line height"
        );
        let (snaps, centre, t) = placed(geometry.strike, phase);
        let right = snapped(s) == snaps
            && close(num(s, &["thickness_pt"]), t)
            && close(num(s, &["centre_pt_below_baseline"]), centre);
        if !right {
            strike_misses.push(id);
        }
    }
    let expected = [
        "tuffy 19 0",
        "tuffy 20 0",
        "futura 13 0.125",
        "futura 13 0.25",
        "futura 13 0.375",
        "futura 13 0.5",
    ];
    assert_eq!(underline_misses, expected, "FIT.md's underline misses");
    // The strike misses nothing: kind, thickness and centre, hairlines too.
    assert_eq!(
        strike_misses,
        Vec::<String>::new(),
        "FIT.md's strike misses"
    );
}

/// kui-text reads the bundled faces as CoreText does: every metric the
/// rule takes within 1e-3 pt of `fit.json`'s at every size and phase. And
/// the geometry from them equals the native geometry on every on-grid Plex
/// and Tuffy row (both strokes' snapping, thickness and centre), but
/// FIT.md's two pinned rows: at Tuffy 19 and 20 pt the rule's underline
/// top is 1 pt below the baseline and the native one exactly 1 pt lower.
#[test]
fn the_bundled_faces_give_the_native_geometry() {
    let reference = Reference::load();
    let mut engine = TextEngine::new(&fonts(&reference).0);
    let close = |a: f64, b: f64| (a - b).abs() < 1e-3;
    let (mut on_grid, mut pinned) = (0, Vec::new());
    let rows = fit_rows();
    for row in rows
        .iter()
        .filter(|r| r["face"] == "plex" || r["face"] == "tuffy")
    {
        let face = row["face"].as_str().expect("a face id");
        let (size, phase) = (num(row, &["size_pt"]), num(row, &["baseline_phase_pt"]));
        let what = format!("{face} {size} {phase}");
        let id = engine.style(&face_style(face, size as f32));
        let read = engine.decoration_metrics(id).expect("a registered style");
        let coretext = coretext_metrics(row);
        let pairs = [
            ("ascent", read.ascent, coretext.ascent),
            ("descent", read.descent, coretext.descent),
            ("line gap", read.line_gap, coretext.line_gap),
            (
                "thickness",
                read.underline_thickness,
                coretext.underline_thickness,
            ),
            ("x-height", read.x_height, coretext.x_height),
        ];
        for (name, ours, theirs) in pairs {
            assert!(
                close(ours, theirs),
                "{what}: {name} {ours} against {theirs}"
            );
        }
        if phase != 0.0 {
            continue;
        }
        on_grid += 1;
        let geometry = engine.decoration_geometry(id).expect("a registered style");
        for (name, stroke) in [
            ("underline", geometry.underline),
            ("strikethrough", geometry.strike),
        ] {
            let native = &row[name];
            let (snaps, centre, t) = placed(stroke, 0.0);
            let native_centre = num(native, &["centre_pt_below_baseline"]);
            assert_eq!(snapped(native), snaps, "{what} {name}: hairline decision");
            assert!(
                close(num(native, &["thickness_pt"]), t),
                "{what} {name}: thickness {t} against {native:?}"
            );
            if name == "underline" && face == "tuffy" && (size == 19.0 || size == 20.0) {
                assert_eq!(
                    (centre - t / 2.0, native_centre - t / 2.0),
                    (1.0, 2.0),
                    "{what}: the pinned underline tops"
                );
                pinned.push(size);
            } else {
                assert!(
                    close(centre, native_centre),
                    "{what} {name}: centre {centre} against {native_centre}"
                );
            }
        }
    }
    assert_eq!(on_grid, 115, "the on-grid Plex and Tuffy rows");
    assert_eq!(pinned, [19.0, 20.0], "FIT.md's pinned rows");
}

/// KUI's underline pieces and strikethrough end where the native ones do,
/// within a device pixel, on the first drawing's decorated Plex and Tuffy
/// rows at 13 and 16 pt, at 1x and 2x: as many pieces, each one's ends in
/// points from the pen. All but the last: KUI's strokes end at the last
/// glyph's advance (design note 1.13b §3.2), native ones 1 pt before it
/// on every recorded row, face and size, so the test pins that point.
#[test]
fn the_pieces_end_where_the_native_ones_do() {
    let reference = Reference::load();
    let doc = reference_doc();
    let geometry = doc["readings"]["decoration_geometry"]
        .as_array()
        .expect("decoration_geometry");
    let mut engine = TextEngine::new(&fonts(&reference).0);
    let mut checked = 0;
    for g in geometry.iter().filter(|g| {
        g["drawing"] == 1
            && g["kind"] == "decorated"
            && (g["face"] == "plex" || g["face"] == "tuffy")
            && [13.0, 16.0].contains(&num(g, &["size_pt"]))
    }) {
        let row = (reference.rows.iter())
            .find(|r| g["row"] == r.id.as_str())
            .unwrap_or_else(|| panic!("the row of {}", g["row"]));
        let id = engine.style(&style(row).underline().strikethrough());
        for scale in [1.0_f32, 2.0] {
            let lines =
                (engine.decorated(&row.text, id, None, scale, None)).expect("a decorated style");
            let [run] = lines.shaped.displayed_runs() else {
                panic!("{}: one line", row.id);
            };
            let extent = run.extent().expect("a run with glyphs");
            let cuts = (lines.cuts.and_then(|c| c.runs().next())).expect("the run's cuts");
            let pt = |[a, b]: [f32; 2]| [f64::from(a / scale), f64::from(b / scale)];
            let ours = [
                (
                    "underline",
                    underline_pieces(extent, cuts).map(pt).collect(),
                ),
                ("strikethrough", vec![pt(extent)]),
            ];
            for (stroke, kui) in ours {
                let native: Vec<[f64; 2]> = (g[stroke]["pieces_pt_from_pen"].as_array())
                    .expect("pieces")
                    .iter()
                    .map(|p| [0, 1].map(|i| p[i].as_f64().unwrap_or(f64::NAN)))
                    .collect();
                let what = format!(
                    "{} {stroke} at {scale}x: {kui:?} against {native:?}",
                    row.id
                );
                assert_eq!(kui.len(), native.len(), "{what}");
                let ends = |pieces: &[[f64; 2]]| pieces.concat();
                let (ours, theirs) = (ends(&kui), ends(&native));
                let (last, before) = ours.split_last().expect("a piece");
                for (k, n) in before.iter().zip(&theirs) {
                    assert!((k - n).abs() * f64::from(scale) <= 1.0, "{what}");
                }
                let past = last - theirs[theirs.len() - 1];
                assert!(
                    (past - 1.0).abs() < 0.02,
                    "{what}: the last end {past} pt past"
                );
            }
            checked += 1;
        }
    }
    assert_eq!(checked, 8, "two faces, two sizes, two scales");
}

/// Whether a `fit.json` stroke is on the point grid (snapped).
fn snapped(stroke: &Json) -> bool {
    stroke["on_point_grid"] == true
}

/// The big-endian i16 at `at` in `font`'s table `tag` (an sfnt file).
fn sfnt_i16(font: &[u8], tag: &[u8; 4], at: usize) -> f64 {
    let be = |i: usize| (u32::from(font[i]) << 8) | u32::from(font[i + 1]);
    let tables = be(4) as usize;
    let record = (0..tables)
        .map(|i| 12 + 16 * i)
        .find(|r| &font[*r..*r + 4] == tag)
        .unwrap_or_else(|| panic!("no {tag:?} table"));
    let offset = ((be(record + 8) << 16) | be(record + 10)) as usize;
    f64::from(be(offset + at) as u16 as i16)
}

/// FIT.md's knife edge: CoreText's Plex metrics sit a hair under the exact
/// table values, and the rule needs that side. From the font's own tables
/// it draws the 40 pt underline a point low and puts the 20 pt baseline a
/// point low, unless each input is first lowered by a relative 1e-5.
#[test]
fn fit_md_knife_edge_holds() {
    let font =
        std::fs::read(workspace_root().join("crates/kui-text/fonts/IBMPlexSans-Regular.ttf"))
            .expect("the bundled Plex");
    let em = sfnt_i16(&font, b"head", 18);
    // Font units to points at `size`, exactly (Plex's em is 1000 units).
    let exact = |units: f64, size: f64| units * size / em;
    let (ascent, descent) = (sfnt_i16(&font, b"hhea", 4), -sfnt_i16(&font, b"hhea", 6));
    let thickness = sfnt_i16(&font, b"post", 10);
    assert_eq!(sfnt_i16(&font, b"hhea", 8), 0.0, "Plex has no line gap");
    let lowered = |x: f64| x * (1.0 - 1e-5);
    let round = |x: f64| (x + 0.5).floor();
    let top = |d: f64, t: f64| (d / 2.0 - t.ceil() / 2.0).floor().max(1.0);
    let rows = fit_rows();
    let plex = |size: f64| {
        let on_grid = |r: &&Json| num(r, &["baseline_phase_pt"]) == 0.0;
        (rows.iter())
            .find(|r| r["face"] == "plex" && num(r, &["size_pt"]) == size && on_grid(r))
            .unwrap_or_else(|| panic!("plex {size} pt"))
    };
    let at_40 = plex(40.0);
    let native = num(at_40, &["underline", "centre_pt_below_baseline"])
        - num(at_40, &["underline", "thickness_pt"]) / 2.0;
    let (d, t) = (exact(descent, 40.0), exact(thickness, 40.0));
    let (coretext, coretext_t) = (
        num(at_40, &["metrics_pt", "descent"]),
        num(at_40, &["metrics_pt", "underline_thickness"]),
    );
    assert!(
        coretext < d && coretext > d - 1e-3,
        "{coretext} against {d}"
    );
    assert_eq!(native, 3.0);
    assert_eq!(top(coretext, coretext_t), native, "CoreText's descent");
    assert_eq!(top(d, t), native + 1.0, "the exact descent: a point low");
    assert_eq!(top(lowered(d), lowered(t)), native, "lowered by 1e-5");
    let at_20 = plex(20.0);
    let offset = num(at_20, &["textkit_line_pt", "baseline_offset"]);
    let (a, coretext) = (exact(ascent, 20.0), num(at_20, &["metrics_pt", "ascent"]));
    assert!(
        coretext < a && coretext > a - 1e-3,
        "{coretext} against {a}"
    );
    assert_eq!(round(coretext), offset, "CoreText's ascent");
    assert_eq!(round(a), offset + 1.0, "the exact ascent: a point low");
    assert_eq!(round(lowered(a)), offset, "lowered by 1e-5");
}

/// One CoreText picture against KUI's picture of the same polarity and
/// scale: prints each row, pushes each gated row's failure, and returns
/// the gated rows' mean ratio.
fn compare(drawn: &[&Row], picture: &Picture, kui: &Image, failures: &mut Vec<String>) -> f64 {
    let (fg, scale) = (picture.fg, picture.scale);
    let ct = Image::png(&data_dir().join(&picture.file));
    let (ct_bg, kui_bg) = (ct.at(0, 0), kui.at(0, 0));
    assert_eq!(
        ct_bg, picture.bg,
        "{}: the reference's background",
        picture.file
    );
    assert_eq!(kui_bg, picture.bg, "{}: KUI's background", picture.file);
    let (mut sum, mut gated, mut peak) = (0.0, 0, 0.0_f64);
    let mut weights: Vec<(&str, f64, f64)> = Vec::new();
    for row in drawn {
        let bx = px(row.box_pt, scale);
        let what = format!("{} in {}", row.id, picture.file);
        assert_eq!(
            border_ink(&ct, bx, ct_bg),
            0,
            "{what}: the box cuts CoreText's ink"
        );
        assert_eq!(
            border_ink(kui, bx, kui_bg),
            0,
            "{what}: the box cuts KUI's ink"
        );
        let c = optical_weight(&ct, bx, fg, ct_bg);
        let k = optical_weight(kui, bx, fg, kui_bg);
        let ratio = k / c;
        let (cl, cr, _) = ink_extent(&ct, bx, fg, ct_bg);
        let (kl, kr, most) = ink_extent(kui, bx, fg, kui_bg);
        let ends = [i64::from(kl) - i64::from(cl), i64::from(kr) - i64::from(cr)];
        let centre = ink_centre_row(kui, bx, fg, kui_bg) - ink_centre_row(&ct, bx, fg, ct_bg);
        println!(
            "{:<20}{:<9}{scale:>4}x {:<9}{c:>10.1}{k:>10.1}{ratio:>8.3}  {ends:?} {centre:+.2}{}",
            row.id,
            picture.polarity,
            picture.smoothing,
            if row.gated { "" } else { "  (advisory)" }
        );
        peak = peak.max(most);
        weights.push((&row.face, c, k));
        if !row.gated {
            continue;
        }
        (sum, gated) = (sum + ratio, gated + 1);
        if !(ROW_BAND.0..=ROW_BAND.1).contains(&ratio) {
            failures.push(format!("{what}: ratio {ratio:.3} outside {ROW_BAND:?}"));
        }
        // The same line in the same face at the same size: its ink starts
        // and ends where CoreText's does, and sits on the same baseline
        // (the weight alone does not see a shift).
        if ends.iter().any(|e| e.abs() > END_SLACK_PX) {
            failures.push(format!("{what}: ink ends {ends:?} px from CoreText's"));
        }
        if centre.abs() > CENTRE_SLACK_PX {
            failures.push(format!(
                "{what}: ink centre {centre:+.2} px from CoreText's"
            ));
        }
    }
    // KUI's ink reaches full somewhere: drawn in the ink, not a tint.
    assert!(
        peak > 0.97,
        "{}: KUI's ink peaks at {peak:.3}",
        picture.file
    );
    // A positive control: ink grows with the size on both sides.
    for face in drawn.iter().map(|r| r.face.as_str()) {
        let sizes: Vec<_> = weights.iter().filter(|w| w.0 == face).collect();
        let (small, large) = (sizes[0], sizes[sizes.len() - 1]);
        assert!(
            large.1 > 1.5 * small.1 && large.2 > 1.5 * small.2,
            "{face}: {sizes:?}"
        );
    }
    sum / f64::from(gated)
}

#[test]
fn kui_text_weighs_within_the_band_of_coretexts() {
    let reference = Reference::load();
    let library = &fonts(&reference).0;
    let mut drawn = Vec::new();
    for row in reference.rows.iter().filter(|r| r.kind == "text") {
        let installed = library.status(family(&row.face).into()) == FamilyStatus::Installed;
        if installed && in_own_face(&reference, row) {
            drawn.push(row);
        } else {
            assert!(
                !row.gated,
                "gated row {} does not draw in its own face",
                row.id
            );
            println!(
                "{} (advisory): KUI draws it in a fallback face; not compared",
                row.id
            );
        }
    }
    println!("window validation: {}", reference.window_validation);
    let gated_rows = drawn.iter().filter(|r| r.gated).count();
    assert_eq!(
        gated_rows,
        2 * 5,
        "two gated faces at five sizes, in their own faces"
    );
    println!(
        "row                 polarity scale smoothing  coretext       kui   ratio  ink ends, centre (px)"
    );
    let mut failures = Vec::new();
    for (polarity, scale) in [("dark", 1), ("dark", 2), ("light", 1), ("light", 2)] {
        let pictures: Vec<&Picture> = (reference.pictures.iter())
            .filter(|p| p.polarity == polarity && p.scale == scale)
            .collect();
        assert_eq!(
            pictures.len(),
            2,
            "{polarity} at {scale}x: smoothing on and off"
        );
        let (fg, bg) = (pictures[0].fg, pictures[0].bg);
        let kui = kui_picture(&reference, &drawn, scale, fg, bg);
        println!(
            "KUI's background at {scale}x on {polarity}: {:02X?}",
            kui.at(0, 0)
        );
        for picture in pictures {
            let mean = compare(&drawn, picture, &kui, &mut failures);
            let today = (TODAY.iter())
                .find(|t| (t.0, t.1, t.2) == (polarity, scale, picture.smoothing.as_str()))
                .unwrap_or_else(|| panic!("no recorded mean for {}", picture.file))
                .3;
            println!(
                "mean ratio, gated faces: {mean:.3} ({}; recorded {today})",
                picture.file
            );
            if (mean / today - 1.0).abs() > MEAN_SLACK {
                failures.push(format!(
                    "{}: mean ratio {mean:.3}, recorded {today}",
                    picture.file
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
