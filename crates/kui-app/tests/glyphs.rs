//! Glyph rasters that land after their frame: the harness's window draws
//! a word through the glyph path before the device has a raster worker
//! (its slots wait, and the frame shows nothing for them), then the
//! worker starts, its landing wakes the window with a `WakeReason::PAINT`
//! signal, and one more frame (neither Paint nor Props runs) draws the
//! word, as a fresh window draws it; then the window is idle. Needs a Metal adapter: no
//! adapter is a failure. One test: the device is the process's, and the
//! word's keys are resident on it from the landing on.

use std::sync::Arc;
use std::time::Duration;

use kui_app::Viewport;
use kui_app::testing::{Env, Harness, Step, device};
use kui_core::phase::{Body, Config, PaintCx, PropsCx, Rd, TextConfig, lane};
use kui_records::{
    AA_PAD_PX, GlyphKeyBits, GlyphRec, Layer, Paint, RowIndex, Run, SegmentHeader, SegmentId,
    SlotRef, flags,
};
use kui_text::testing::{PLEX_SANS_FAMILY, plex_sans};
use kui_text::{DeclaredStyles, FontLibrary, TextEngine, TextStyle};
use kui_types::Color;

/// The word, its size and its top-left, in points.
const WORD: &str = "Glyphs";
const SIZE: f32 = 24.0;
const AT: [f32; 2] = [16.0, 12.0];

/// The window: small, at the panel's scale.
const VIEWPORT: Viewport = Viewport {
    width: 400,
    height: 120,
    scale: 2.0,
};

fn style() -> TextStyle {
    TextStyle::default()
        .font_family(PLEX_SANS_FAMILY)
        .font_size(SIZE)
}

/// The word's glyphs: each one's key and origin, in points; and its
/// Paint and Props runs.
#[derive(Default)]
struct Word {
    glyphs: Vec<(GlyphKeyBits, [f32; 2])>,
    paints: u32,
    props: u32,
}

impl Word {
    /// `WORD` shaped at the window's scale, each glyph on whole pixels.
    fn shaped(engine: &mut TextEngine) -> Self {
        let scale = VIEWPORT.scale;
        let shaped = engine.shape_style(WORD, &style(), None, scale);
        let [x0, y0] = AT.map(|at| (at * scale).round());
        let glyphs = (shaped.glyph_runs().iter())
            .flat_map(|run| run.located())
            .map(|(key, [x, y])| {
                let origin = [(x0 + x as f32) / scale, (y0 + y as f32) / scale];
                (GlyphKeyBits::from_words(key.to_bits()), origin)
            })
            .collect();
        Self {
            glyphs,
            ..Self::default()
        }
    }
}

impl Body for Word {
    /// Counted. It records nothing, so the painter publishes no segment
    /// for the root, only its origin row: the window's scale.
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.paints += 1;
    }

    /// A full frame writes a slot per glyph and the word, drawn with the
    /// root's origin row; any other writes nothing. The word is segment
    /// 1: index 0 is the root's, the window's only node.
    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        self.props += 1;
        if !cx.full() {
            return;
        }
        let origin = cx
            .origin_row()
            .expect("the window's root is a segment root");
        let row = RowIndex::new(origin.index()).expect("a row index");
        let delta = cx.delta();
        let ink = Paint::Literal(Color::rgb(255, 255, 255));
        let mut records = Vec::new();
        for (index, &(key, origin)) in self.glyphs.iter().enumerate() {
            let slot = SlotRef::new(index as u32, 1).expect("a glyph slot");
            delta.assign_slot(slot, key).expect("each slot once");
            records.push(GlyphRec::new(origin, slot, ink, row).with_common_flags(flags::SNAP));
        }
        let mut segment = delta.begin_segment(SegmentHeader {
            id: SegmentId::new(1, 0).expect("segment 1"),
            layer: Layer::Base,
            root_row: row,
            order_key: 0,
            clip_group: 0,
        });
        let bounds = [0.0, 0.0, VIEWPORT.width as f32, VIEWPORT.height as f32];
        // Text with no colour face: the plain glyph pipeline.
        segment
            .push_with_bounds_flagged(&records, bounds, AA_PAD_PX, Run::SLIM)
            .expect("one row");
        segment.finish();
    }
}

/// Pixels brighter than the window's clear in any channel (B, G, R, A
/// rows): the word's ink.
fn inked(pixels: &[u8]) -> usize {
    (pixels.chunks_exact(4))
        .filter(|pixel| pixel[..3].iter().any(|&c| c > 128))
        .count()
}

/// A window of the word, with text in `fonts`, settled.
fn window(fonts: &Arc<FontLibrary>) -> Harness {
    let word = Word::shaped(&mut TextEngine::new(fonts));
    assert_eq!(word.glyphs.len(), WORD.len(), "a glyph per letter");
    let mut styles = DeclaredStyles::new();
    styles.declare(&style());
    let config = Config::default().with_text(TextConfig::new(Arc::clone(fonts), styles));
    let env = Env::PANEL.with_pixels().with_viewport(VIEWPORT);
    Harness::with_config(env, config, word)
}

#[test]
fn glyphs_that_land_after_their_frame_draw_in_one_more_then_the_window_idles() {
    let fonts = Arc::new(plex_sans());
    let mut harness = window(&fonts);
    assert_eq!(inked(&harness.pixels()), 0, "no worker: the slots wait");
    let word = harness.body::<Word>(harness.root()).expect("the word");
    let runs = (word.paints, word.props);
    assert!(
        runs.0 > 0 && runs.1 > 0,
        "the first frame ran Paint and Props"
    );

    let prewarmed = device().glyph_atlas_stats().prewarmed;
    assert!(harness.start_glyphs(&fonts), "the device's first worker");
    assert!(
        device().glyph_atlas_stats().prewarmed > prewarmed,
        "the engine's prewarm keys are queued"
    );
    let mut before = Step::default();
    let mut landing = None;
    for _ in 0..500 {
        let step = harness.step();
        if step.frames > 0 {
            landing = Some(step);
            break;
        }
        before.add(step);
        std::thread::sleep(Duration::from_millis(2));
    }
    let landing = landing.expect("the landing wakes the window within a second");
    assert_eq!(before.builds, 0, "nothing built before the landing");
    assert_eq!((landing.frames, landing.builds, landing.clean), (1, 1, 0));
    let word = harness.body::<Word>(harness.root()).expect("the word");
    assert_eq!(
        (word.paints, word.props),
        runs,
        "neither Paint nor Props ran for it: the frame drew the FULL frame's records"
    );
    let landed = harness.pixels();
    assert!(inked(&landed) > 100, "the word is drawn");
    let drawing = harness.core().drawing().expect("the window draws");
    let glyphs = drawing.renderer().counters().glyphs;
    assert_eq!(
        (glyphs.transformed_runs, glyphs.stale, glyphs.landed),
        (0, 0, WORD.len() as u64),
        "texel for pixel at the window's scale: {glyphs:?}"
    );
    // A fresh window finds the word's rasters resident: its first frame
    // draws them, and it must draw what the landing drew.
    let fresh = window(&fonts);
    assert!(
        landed == fresh.pixels(),
        "the landing draws as a fresh window"
    );
    drop(fresh);

    harness.assert_idle(16);
}
