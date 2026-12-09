//! The glyph read's scenes (F-351): a scroll and a key echo.
//!
//! A scroll through text the atlas has never seen, and a key echo, on the
//! product's keys. In the window the product's raster worker rasters them
//! (kui-app's `testing` accessor) and the window's renderer waits the
//! product's first-use wait for them.
//!
//! - **Keys** ([`GlyphKeys::shape`]), made on the thread that makes the
//!   window, before the run (no frame shapes): kui-text's prewarm keys of
//!   two declared IBM Plex Sans styles at the window's scale, the scroll's
//!   [`SCROLL_PT`] and the echo's [`ECHO_PT`] (the window prewarms them
//!   and waits for them to land, so they are resident), and the echo's
//!   pool, the Latin-1 and Latin Extended-A letters shaped at [`ECHO_PT`],
//!   which no prewarm reaches. A key past a pool ([`fresh`]) is a pool key
//!   some float steps larger (its size word plus the steps): the product's
//!   own key at a size no style declared, rastered at that size, so a run
//!   never runs out of keys never shown.
//! - **The scroll** ([`Scroll`]): glyph_scroll's shape at the display's
//!   rate. Rows of [`ROW`] new glyphs go into [`SHOWN`] rows of slots, each
//!   replacing in place the row [`SHOWN`] rows before it: a fling of
//!   [`FLING_ROWS`] rows a frame for [`FLING`] frames; a slow scroll of one
//!   row a frame for [`SLOW`] frames, every [`SLOW_EVERY`]th row new and
//!   the others of resident keys (the control: the same records and lock
//!   take, and no wait); a rest of [`REST`] with no frame but landings; and
//!   a flood of every shown row each frame for [`FLOOD`] frames. Then again,
//!   until the run ends.
//! - **The echo** ([`Echo`]): an edit appends one glyph in a slot of its
//!   own, alternately a resident ASCII key and a fresh one, on lines of
//!   [`LINE`] glyphs; past the last line the next edit clears the lines
//!   instead (a frame with no echo).
//!
//! Both write the root row at the window's scale, so their runs take the
//! glyph kind's texel-for-pixel path, and put each glyph's origin on a
//! whole pixel. A FULL frame (the first, a resize) drops the scene's
//! shown glyphs; the scene goes on from there.

use std::time::Duration;

use kui_records::{
    AA_PAD_PX, DeltaCapacity, DeltaFlags, FrameDelta, GLYPH_SLOTS, GlyphKeyBits, GlyphRec, Layer,
    Paint, PropId, RowIndex, RowKind, RowLocal, Run, SegmentHeader, SegmentId, SlotRef, flags,
};
use kui_render::WindowConfig;
use kui_text::testing::PLEX_SANS_FAMILY;
use kui_text::{DeclaredStyles, FontLibrary, TextEngine, TextStyle};
use kui_types::Color;

use super::glyph_read::EchoKind;
use super::scene::DemoScene;

/// The scroll's and the echo's text sizes, points.
pub const SCROLL_PT: f32 = 13.0;
pub const ECHO_PT: f32 = 16.0;
/// New glyphs a row brings, and rows of slots shown.
pub const ROW: u32 = 16;
pub const SHOWN: u32 = 40;
/// The fling: frames, and rows a frame.
pub const FLING: u32 = 60;
pub const FLING_ROWS: u32 = 4;
/// The slow scroll: frames (one row each), and every how many a new row.
pub const SLOW: u32 = 120;
pub const SLOW_EVERY: u32 = 4;
/// The rest.
pub const REST: Duration = Duration::from_millis(500);
/// The flood: frames, each replacing every shown row.
pub const FLOOD: u32 = 30;
/// The echo's glyphs a line, and lines.
pub const LINE: u32 = 48;
pub const LINES: u32 = 10;
/// Points around the text, and a glyph's cell.
const MARGIN_PT: f32 = 24.0;
const CELL_PT: f32 = 12.0;
const INK: Color = Color::rgb(232, 232, 236);

/// The renderer's capacities for a glyph scene, at the window's `scale`
/// and with a first-use wait of `wait`: the demo's, with the glyph kind's
/// scale and wait set (the demo's own are 1 and none).
pub fn config(scale: f32, wait: Duration) -> WindowConfig {
    WindowConfig {
        scale,
        first_use_wait: wait,
        ..DemoScene::config()
    }
}

/// A delta shell for a glyph scene: a flood frame's rows and their slots
/// grow nothing.
pub fn delta() -> FrameDelta {
    FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 256 << 10,
        segments: 256,
        runs: 256,
        edits: 64,
        ids: 256,
    })
}

/// The keys a glyph scene draws.
#[derive(Clone, Debug, Default)]
pub struct GlyphKeys {
    /// The scroll's style's prewarm keys: resident once prewarm lands.
    pub scroll: Vec<GlyphKeyBits>,
    /// The echo's style's prewarm keys (ASCII), and its pool of letters
    /// no prewarm reaches.
    pub echo_ascii: Vec<GlyphKeyBits>,
    pub echo_pool: Vec<GlyphKeyBits>,
}

impl GlyphKeys {
    /// The keys of `fonts` at `scale` ([module doc](self)).
    pub fn shape(fonts: &FontLibrary, scale: f32) -> Self {
        let style = |pt: f32| {
            TextStyle::default()
                .font_family(PLEX_SANS_FAMILY)
                .font_size(pt)
        };
        let prewarm = |pt: f32| {
            let mut declared = DeclaredStyles::new();
            declared.declare(&style(pt));
            let (mut engine, _) = TextEngine::prepared(fonts, &declared);
            let mut keys = Vec::new();
            engine.prewarm_glyphs(scale, &mut keys);
            let mut bits: Vec<GlyphKeyBits> = (keys.into_iter())
                .map(|key| GlyphKeyBits::from_words(key.to_bits()))
                .collect();
            bits.sort_unstable_by_key(|key| key.words());
            bits.dedup();
            bits
        };
        let (scroll, echo_ascii) = (prewarm(SCROLL_PT), prewarm(ECHO_PT));
        let letters: String = ('\u{c0}'..='\u{17f}')
            .filter(|c| c.is_alphabetic() && *c != '\u{d7}' && *c != '\u{f7}')
            .collect();
        let mut engine = TextEngine::new(fonts);
        let shaped = engine.shape_style(&letters, &style(ECHO_PT), None, scale);
        let mut echo_pool: Vec<GlyphKeyBits> = (shaped.glyph_runs().iter())
            .flat_map(|run| run.located())
            .map(|(key, _)| GlyphKeyBits::from_words(key.to_bits()))
            .filter(|key| !echo_ascii.contains(key))
            .collect();
        echo_pool.sort_unstable_by_key(|key| key.words());
        echo_pool.dedup();
        Self {
            scroll,
            echo_ascii,
            echo_pool,
        }
    }

    /// Every key the window prewarms.
    pub fn prewarm(&self) -> impl Iterator<Item = GlyphKeyBits> + '_ {
        self.scroll.iter().chain(&self.echo_ascii).copied()
    }
}

/// The `n`th new key from `pool`: its key `n / len + bump` float steps
/// larger ([module doc](self)).
pub fn fresh(pool: &[GlyphKeyBits], n: u64, bump: u32) -> GlyphKeyBits {
    let len = pool.len() as u64;
    let mut words = pool[(n % len) as usize].words();
    words[2] += bump + (n / len) as u32;
    GlyphKeyBits::from_words(words)
}

/// What a frame of a glyph scene assigned: slots to new keys, and to keys
/// the scene knows are resident.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Assigned {
    pub fresh: u32,
    pub resident: u32,
}

/// The FULL part of a glyph scene's frame: the flag and the root row at
/// `scale`.
pub fn full(scale: f32, delta: &mut FrameDelta) {
    delta.flags.insert(DeltaFlags::FULL);
    let root =
        RowLocal::new(None, RowKind::Affine).with_affine([[scale, 0.0], [0.0, scale], [0.0, 0.0]]);
    delta.write_row(PropId::new(0, 0).expect("row 0"), root);
}

/// Write segment `index`: `glyphs` (slot and origin in points) on a line
/// of `pt` points whose baseline is at `baseline`, through `records`.
fn line(
    delta: &mut FrameDelta,
    records: &mut Vec<GlyphRec>,
    (index, glyphs): (u32, &[(SlotRef, [f32; 2])]),
    pt: f32,
    baseline: f32,
) {
    let mut segment = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(index, 0).expect("a small segment"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: u64::from(index),
        clip_group: 0,
    });
    records.clear();
    records.extend(glyphs.iter().map(|&(slot, origin)| {
        GlyphRec::new(origin, slot, Paint::Literal(INK), RowIndex::ZERO)
            .with_common_flags(flags::SNAP)
    }));
    let right = glyphs.last().map_or(0.0, |glyph| glyph.1[0] + 2.0 * pt);
    let bounds = [0.0, baseline - 2.0 * pt, right, baseline + pt];
    segment
        .push_with_bounds_flagged(records, bounds, AA_PAD_PX, Run::SLIM)
        .expect("one row");
    segment.finish();
}

/// A whole-pixel origin `[x, y]` in points at `scale`.
fn snapped([x, y]: [f32; 2], scale: f32) -> [f32; 2] {
    [(x * scale).round() / scale, (y * scale).round() / scale]
}

/// The scroll's phases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Fling,
    Slow,
    Rest,
    Flood,
}

/// The scroll ([module doc](self)).
#[derive(Clone, Debug)]
pub struct Scroll {
    scale: f32,
    phase: Phase,
    /// Frames the phase has taken.
    taken: u32,
    /// When the rest ends, ns.
    rest_until_ns: u64,
    /// Rows scrolled in, and new keys made.
    rows: u32,
    fresh: u64,
    records: Vec<GlyphRec>,
}

impl Scroll {
    /// A scroll at `scale` that has not started.
    pub fn new(scale: f32) -> Self {
        Self {
            scale,
            phase: Phase::Fling,
            taken: 0,
            rest_until_ns: 0,
            rows: 0,
            fresh: 0,
            records: Vec::with_capacity(ROW as usize),
        }
    }

    /// The phase under way.
    pub const fn phase(&self) -> Phase {
        self.phase
    }

    /// At `now_ns`: `None` when the scroll wants every frame, or the end of
    /// its rest. A rest that has ended starts the flood.
    pub fn wake(&mut self, now_ns: u64) -> Option<u64> {
        if self.phase != Phase::Rest {
            return None;
        }
        if now_ns < self.rest_until_ns {
            return Some(self.rest_until_ns);
        }
        (self.phase, self.taken) = (Phase::Flood, 0);
        None
    }

    /// A frame at `now_ns`: its rows into `delta` (a rest's frame only
    /// lands rasters). What it assigned.
    pub fn frame(&mut self, keys: &GlyphKeys, now_ns: u64, delta: &mut FrameDelta) -> Assigned {
        let mut assigned = Assigned::default();
        let (rows, frames) = match self.phase {
            Phase::Fling => (FLING_ROWS, FLING),
            Phase::Slow => (1, SLOW),
            Phase::Flood => (SHOWN, FLOOD),
            Phase::Rest => return assigned,
        };
        for _ in 0..rows {
            let new = self.phase != Phase::Slow || self.taken.is_multiple_of(SLOW_EVERY);
            self.row(keys, new, delta);
            if new {
                assigned.fresh += ROW;
            } else {
                assigned.resident += ROW;
            }
        }
        self.taken += 1;
        if self.taken == frames {
            self.taken = 0;
            self.phase = match self.phase {
                Phase::Fling => Phase::Slow,
                Phase::Slow => {
                    self.rest_until_ns = now_ns + REST.as_nanos() as u64;
                    Phase::Rest
                }
                _ => Phase::Fling,
            };
        }
        assigned
    }

    /// Scroll in the next row, of new keys or of resident ones.
    fn row(&mut self, keys: &GlyphKeys, new: bool, delta: &mut FrameDelta) {
        let (row, place) = (self.rows, self.rows % SHOWN);
        self.rows += 1;
        let generation = 1 + ((row / SHOWN) % 255) as u8;
        let baseline = MARGIN_PT + (place + 1) as f32 * SCROLL_PT * 1.4;
        let mut glyphs = [(SlotRef::NULL, [0.0; 2]); ROW as usize];
        for (k, glyph) in (0..ROW).zip(&mut glyphs) {
            let slot = SlotRef::new(place * ROW + k, generation).expect("a glyph slot");
            let key = if new {
                self.fresh += 1;
                fresh(&keys.scroll, self.fresh - 1, 1)
            } else {
                keys.scroll[((row * ROW + k) as usize) % keys.scroll.len()]
            };
            delta.assign_slot(slot, key).expect("a glyph slot, once");
            let origin = [MARGIN_PT + k as f32 * CELL_PT, baseline];
            *glyph = (slot, snapped(origin, self.scale));
        }
        line(
            delta,
            &mut self.records,
            (place, &glyphs),
            SCROLL_PT,
            baseline,
        );
    }
}

/// The key echo ([module doc](self)).
#[derive(Clone, Debug)]
pub struct Echo {
    scale: f32,
    /// Edits made (clears too), echoes made, and fresh keys made.
    edits: u64,
    echoes: u64,
    fresh: u64,
    /// The lines' glyphs, in order.
    shown: Vec<(SlotRef, [f32; 2])>,
    records: Vec<GlyphRec>,
}

impl Echo {
    /// An echo at `scale` with no edit yet.
    pub fn new(scale: f32) -> Self {
        Self {
            scale,
            edits: 0,
            echoes: 0,
            fresh: 0,
            shown: Vec::with_capacity((LINE * LINES) as usize),
            records: Vec::with_capacity(LINE as usize),
        }
    }

    /// A FULL frame dropped the lines.
    pub fn dropped(&mut self) {
        self.shown.clear();
    }

    /// One edit into `delta`: the echo's kind, or `None` for a clear.
    pub fn edit(&mut self, keys: &GlyphKeys, delta: &mut FrameDelta) -> Option<EchoKind> {
        self.edits += 1;
        if self.shown.len() == (LINE * LINES) as usize {
            self.shown.clear();
            for index in 0..LINES {
                delta.remove_segment(SegmentId::new(index, 0).expect("a small segment"));
            }
            return None;
        }
        let n = self.echoes;
        self.echoes += 1;
        let (kind, key) = if n.is_multiple_of(2) {
            let ascii = &keys.echo_ascii;
            (EchoKind::Ascii, ascii[(n / 2) as usize % ascii.len()])
        } else {
            self.fresh += 1;
            (EchoKind::Fresh, fresh(&keys.echo_pool, self.fresh - 1, 0))
        };
        let slots = u64::from(GLYPH_SLOTS);
        let generation = 1 + ((n / slots) % 255) as u8;
        let slot = SlotRef::new((n % slots) as u32, generation).expect("a glyph slot");
        delta.assign_slot(slot, key).expect("a glyph slot, once");
        let at = self.shown.len() as u32;
        let (index, column) = (at / LINE, at % LINE);
        let baseline = MARGIN_PT + (index + 1) as f32 * ECHO_PT * 1.4;
        let origin = [MARGIN_PT + column as f32 * CELL_PT, baseline];
        self.shown.push((slot, snapped(origin, self.scale)));
        let first = (index * LINE) as usize;
        let glyphs = (index, &self.shown[first..]);
        line(delta, &mut self.records, glyphs, ECHO_PT, baseline);
        Some(kind)
    }
}
