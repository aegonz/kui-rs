//! Text through the glyph path, light on dark: a line at 12, 16, 24 and 48
//! points, and a seconds count that changes once a second (between ticks
//! the window draws nothing).
//!
//! `cargo run -p kui-app --release --example glyphs`
//!
//! A look, not an API: the setup shapes the text with the window's engine,
//! and the root body writes its own glyph records and slot assignments in
//! Props (`PropsCx::delta`): Paint has no glyph verb yet. The records are
//! drawn with the root's origin row, which scales points to device pixels.
//! The raster worker rasters the keys. The text is shaped and rastered at
//! the first viewport's scale: at another, the origin row scales it. Each
//! Props run allocates its records: fine for a look, not a pattern to copy.

use std::sync::Arc;
use std::time::Duration;

use kui_app::{RunError, SetupCx, WindowOptions, run};
use kui_core::cells::Latest;
use kui_core::phase::{Body, Config, PropsCx, Rd, TextConfig, lane};
use kui_records::{
    AA_PAD_PX, FrameDelta, GlyphKeyBits, GlyphRec, Layer, Paint, RowIndex, Run, SegmentHeader,
    SegmentId, SlotRef, flags,
};
use kui_text::{DeclaredStyles, FontLibrary, TextStyle};
use kui_types::{Color, Size};

const SIZES: [f32; 4] = [12.0, 16.0, 24.0, 48.0];
const TEXT: &str =
    "Sphinx of black quartz, judge my vow \u{2014} 0123456789 \u{c6}\u{d8}\u{c5} \u{f1}";
/// The count's size and digits; every line's left edge, in points.
const COUNT: (f32, usize) = (32.0, 6);
const LEFT: f32 = 24.0;
const WIDTH: f32 = 1100.0;

/// Glyphs to draw: each one's slot and origin, in points.
type Line = Vec<(u32, [f32; 2])>;

struct Glyphs {
    lines: Vec<Line>,
    /// Each slot's key: a slot per glyph drawn.
    keys: Vec<GlyphKeyBits>,
    /// Each digit's slot, and the count's cell width and baseline.
    digits: [u32; 10],
    cell: f32,
    baseline: f32,
    seconds: Latest<u64>,
}

impl Glyphs {
    /// Shape every line at the window's first scale, create the tick cell,
    /// and return the root body wired to it.
    fn new(cx: &mut SetupCx<'_>) -> Self {
        let scale = cx.viewport().scale;
        let mut keys = Vec::new();
        let (lines, digits, cell, baseline) = {
            let mut shape = |size: f32, top: f32, text: &str| -> Line {
                let style = TextStyle::default().font_size(size);
                let engine = cx.text_mut().expect("the window has text");
                let shaped = Arc::clone(engine.shape_style(text, &style, None, scale));
                let (x0, y0) = ((LEFT * scale).round(), (top * scale).round());
                let runs = shaped.glyph_runs().iter().flat_map(|run| run.located());
                runs.map(|(key, [x, y])| {
                    keys.push(GlyphKeyBits::from_words(key.to_bits()));
                    let slot = (keys.len() - 1) as u32;
                    (slot, [(x0 + x as f32) / scale, (y0 + y as f32) / scale])
                })
                .collect()
            };
            let mut lines = Vec::with_capacity(SIZES.len());
            let mut top = 16.0;
            for size in SIZES {
                lines.push(shape(size, top, TEXT));
                top += size * 1.5;
            }
            // Each digit twice: its slot, and the widest advance as the cell.
            let mut digits = [0; 10];
            let mut cell = 0.0_f32;
            let mut baseline = 0.0_f32;
            for (digit, slot) in digits.iter_mut().enumerate() {
                let pair = shape(COUNT.0, top, &digit.to_string().repeat(2));
                *slot = pair[0].0;
                cell = cell.max(pair[1].1[0] - pair[0].1[0]);
                baseline = pair[0].1[1];
            }
            (lines, digits, cell, baseline)
        };
        let (seconds, mut tick) = Latest::new(cx.changes(), 0_u64);
        std::thread::spawn(move || {
            for n in 1.. {
                std::thread::sleep(Duration::from_secs(1));
                tick.store(n);
            }
        });
        Self {
            lines,
            keys,
            digits,
            cell,
            baseline,
            seconds,
        }
    }

    /// Segment `index`: `line`'s glyphs, within `size` of its baseline,
    /// drawn with `row`. Segments are numbered from 1: index 0 is the
    /// root's, the window's only node.
    fn segment(delta: &mut FrameDelta, row: RowIndex, index: u32, line: &Line, size: f32) {
        let mut segment = delta.begin_segment(SegmentHeader {
            id: SegmentId::new(index, 0).expect("a small segment"),
            layer: Layer::Base,
            root_row: row,
            order_key: u64::from(index),
            clip_group: 0,
        });
        let ink = Paint::Literal(Color::rgb(232, 232, 236));
        let baseline = line.first().map_or(0.0, |glyph| glyph.1[1]);
        let bounds = [0.0, baseline - size, WIDTH, baseline + size];
        let records: Vec<GlyphRec> = (line.iter())
            .map(|&(slot, [x, y])| {
                let slot = SlotRef::new(slot, 1).expect("a glyph slot");
                GlyphRec::new([x, y], slot, ink, row).with_common_flags(flags::SNAP)
            })
            .collect();
        // Text with no colour face: the plain glyph pipeline.
        segment
            .push_with_bounds_flagged(&records, bounds, AA_PAD_PX, Run::SLIM)
            .expect("one row");
        segment.finish();
    }
}

impl Body for Glyphs {
    /// A full frame writes every slot and every line; every frame Props
    /// runs in (a full one, a tick) writes the count.
    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let seconds = rd.latest(&self.seconds);
        let origin = cx
            .origin_row()
            .expect("the window's root is a segment root");
        let row = RowIndex::new(origin.index()).expect("a row index");
        let full = cx.full();
        let delta = cx.delta();
        if full {
            for (slot, key) in self.keys.iter().enumerate() {
                let slot = SlotRef::new(slot as u32, 1).expect("a glyph slot");
                delta.assign_slot(slot, *key).expect("each slot once");
            }
            for (index, (line, size)) in self.lines.iter().zip(SIZES).enumerate() {
                Self::segment(delta, row, 1 + index as u32, line, size);
            }
        }
        let count: Line = (0..COUNT.1)
            .map(|n| {
                let digit = seconds / 10_u64.pow((COUNT.1 - 1 - n) as u32) % 10;
                let origin = [LEFT + n as f32 * self.cell, self.baseline];
                (self.digits[digit as usize], origin)
            })
            .collect();
        Self::segment(delta, row, 1 + SIZES.len() as u32, &count, COUNT.0);
    }
}

fn main() -> Result<(), RunError> {
    let fonts = Arc::new(FontLibrary::builder().build());
    let mut styles = DeclaredStyles::new();
    for size in SIZES.into_iter().chain([COUNT.0]) {
        styles.declare(&TextStyle::default().font_size(size));
    }
    let options = WindowOptions {
        title: "kui: glyphs".to_owned(),
        size: Size::new(WIDTH, 300.0),
        background: Color::rgb(24, 24, 28),
        config: Config::default().with_text(TextConfig::new(fonts, styles)),
        ..WindowOptions::default()
    };
    run(options, Glyphs::new)
}
