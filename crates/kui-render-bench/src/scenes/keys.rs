//! `render/key_{hover,press}_{1k,10k}`'s scene: labelled keys hovered or
//! pressed one at a time (F-580).
//!
//! A window of Soft Rubber keys in a scroll port, driven by pointer input,
//! recorded by the window's own phases and applied and drawn by
//! kui-render. The board is 1,000 or 10,000 keys labelled "Go", in rows of [`ROW`],
//! one in [`POSITIVE_EVERY`] Positive and the rest Neutral, inside a scroll
//! port the size of the bench's target (so at 10,000 keys most rows lie
//! below the port, as on a long page). Each tick is one planned frame a
//! 120 Hz refresh after the last, its input dispatched first:
//!
//! - [`KeyStep::Hover`]: the pointer moves onto the next of [`PATH`]
//!   Positive keys near the top. The key it enters and the one it leaves
//!   change their label's ink (Soft Rubber's Positive hover ink), which
//!   eases as a cross-fade: the new ink's label rides the key's fade row
//!   until the ease settles, then returns to the key's own row.
//! - [`KeyStep::Press`]: the pointer releases the last key, moves onto the
//!   next of [`PATH`] Neutral keys and presses it. A press scales the key:
//!   its records move onto the key's press row, and back once the release
//!   ease settles.
//! - [`KeyStep::HoverPlain`], the control (acceptance only): the pointer
//!   moves over Neutral keys, whose hover changes the face but not the
//!   ink, so the hover repaints and moves no record between rows.
//!
//! The path is long enough that a key's ease (110 ms, about 14 frames)
//! settles before the pointer comes back to it, so every tick moves
//! records between rows on both sizes the same way: one key's runs onto a
//! motion row and another's back. Each tick asserts that (a run of a
//! written segment on another row, or of another kind, than its last
//! write), and the control asserts that no run moves: a tick that did
//! less stops the run instead of reading as faster. The asserts fold each
//! written segment's runs into one word, kept per segment in a table made
//! with the board, so they allocate nothing.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::input::{Button as Pointer, Input, Modifiers, Pending, Point, Stamp};
use kui_core::layout::{Size, SizedBox};
use kui_core::node::NodeId;
use kui_core::phase::{Config, Phases, TextConfig};
use kui_records::{DeltaCapacity, FrameDelta, GlyphKeyBits, KindId, RowWrite, SegmentWrite};
use kui_render::{DeviceShared, GlyphRaster, WindowConfig};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, GlyphRasterizer, RasterImage, StyleId, TextStyle,
};
use kui_widgets::feel::Finish;
use kui_widgets::{Button, ButtonBody, Component, Lay, ScrollState, Ui};

use super::SceneGrid;
use super::quads::{Phase, SCALE, TARGET};

/// Keys in a row of the board.
pub const ROW: usize = 24;
/// Every this many keys, one is Positive.
pub const POSITIVE_EVERY: usize = 4;
/// The keys the pointer visits, in turn.
pub const PATH: usize = 16;
/// Every key's label.
const LABEL: &str = "Go";
/// A frame a 120 Hz refresh after the last.
const TICK: Duration = Duration::from_nanos(8_333_333);

/// What a tick does to the board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStep {
    /// The pointer moves onto the next Positive key: two ink cross-fades.
    Hover,
    /// The last key released, the next Neutral key pressed: a press scale
    /// and a release ease.
    Press,
    /// The control: the pointer moves onto the next Neutral key, whose
    /// hover moves no record between rows.
    HoverPlain,
}

impl KeyStep {
    /// The name in reports.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Hover => "hover",
            Self::Press => "press",
            Self::HoverPlain => "hover_plain",
        }
    }
}

/// The board: `count` labelled keys in rows of [`ROW`] in a scroll port of
/// `width` by `height` points.
#[derive(PartialEq)]
struct Board {
    count: usize,
    style: StyleId,
    scroll: kui_core::phase::StateId<ScrollState>,
    width: f32,
    height: f32,
}

impl Component for Board {
    fn view(&self, ui: &mut Ui<'_>) {
        let rows = self.count.div_ceil(ROW);
        ui.sized(SizedBox::fixed(Size::new(self.width, self.height)))
            .show(|ui| {
                ui.scroll(self.scroll).show(|ui| {
                    ui.column().gap(4.0).show(|ui| {
                        for row in 0..rows {
                            let start = row * ROW;
                            let end = (start + ROW).min(self.count);
                            ui.row().gap(4.0).key(row as u64).show(|ui| {
                                for i in start..end {
                                    let finish = if positive(i) {
                                        Finish::Positive
                                    } else {
                                        Finish::Neutral
                                    };
                                    let key = Button::labeled(LABEL, self.style, ()).finish(finish);
                                    ui.add(key.key(i as u64));
                                }
                            });
                        }
                    });
                });
            });
    }
}

/// A glyph the board's labels draw, rastered once for the device's heap.
struct Raster {
    key: GlyphKeyBits,
    size: [u16; 2],
    bearing: [i16; 2],
    coverage: Vec<u8>,
}

/// The board and its pointer, past the first frame.
pub struct KeyBoard {
    step: KeyStep,
    count: usize,
    phases: Phases,
    pending: Pending,
    /// Node-owned rows the first frame's `Props` wrote (the scroll row and
    /// each key's motion rows), replayed with [`Phases::replay`].
    initial_rows: Vec<RowWrite>,
    /// The labels' glyphs, for [`SceneGrid::prepare`].
    rasters: Vec<Raster>,
    /// The keys' centres the pointer visits, in turn.
    path: Vec<Point>,
    /// The next key of [`Self::path`].
    next: usize,
    /// The key the pointer pressed last ([`KeyStep::Press`]).
    held: Option<Point>,
    now: Instant,
    /// Per segment index, its last write's runs folded ([`fold`]).
    shapes: Vec<u64>,
    /// What the FULL frame holds: quads, glyphs, segments, rows.
    sizes: [usize; 4],
}

impl KeyBoard {
    /// `count` keys stepped by `step`, on the bench's target at its scale,
    /// past the first frame.
    ///
    /// # Panics
    ///
    /// When the first frame does not paint every key, or the path's keys
    /// are not where the pointer lands.
    #[must_use]
    pub fn new(step: KeyStep, count: usize) -> Self {
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(13.0).max_lines(1));
        let config = Config {
            nodes: 3 * count + 128,
            rows: 3 * count + 128,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&fonts), declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(TARGET.0, TARGET.1, SCALE);
        let (themes, scroll) = {
            let mut lease = unrooted.lease();
            let themes = kui_theme_rubber::THEME.install(&mut lease);
            let scroll = lease.insert_state(ScrollState::new);
            (themes, scroll)
        };
        let mut phases = unrooted.root(themes.root(Board {
            count,
            style,
            scroll,
            width: TARGET.0 as f32 / SCALE,
            height: TARGET.1 as f32 / SCALE,
        }));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        let now = Instant::now();
        phases.frame_sampled(false, now, &mut delta);
        let keys = buttons(&phases);
        assert_eq!(keys.len(), count, "the board mounts every key");
        let rasters = raster_slots(&fonts, &delta);
        assert!(!rasters.is_empty(), "the labels draw glyphs");
        let initial_rows = delta.rows().to_vec();
        let mut full = FrameDelta::new();
        phases.replay(&mut full);
        let sizes = [
            runs_of_kind(&full, KindId::Quad),
            runs_of_kind(&full, KindId::Glyph),
            full.segments().len(),
            full.segments().len() + initial_rows.len(),
        ];
        let mut shapes = vec![0; 4 * count + 256];
        for write in full.segments() {
            shapes[write.id.index() as usize] = fold(&full, write);
        }
        let wanted = |i: usize| match step {
            KeyStep::Hover => positive(i),
            KeyStep::Press | KeyStep::HoverPlain => !positive(i),
        };
        let (width, height) = (TARGET.0 as f32 / SCALE, TARGET.1 as f32 / SCALE);
        let path: Vec<Point> = (0..count)
            .filter(|&i| wanted(i))
            .take(PATH)
            .map(|i| center_of(&phases, keys[i]))
            .collect();
        assert_eq!(path.len(), PATH, "the path's keys");
        for at in &path {
            assert!(
                at.x > 0.0 && at.x < width && at.y > 0.0 && at.y < height,
                "the path's keys are in the port: {at:?}"
            );
        }
        let mut board = Self {
            step,
            count,
            phases,
            pending: Pending::new(),
            initial_rows,
            rasters,
            path,
            next: 0,
            held: None,
            now,
            shapes,
            sizes,
        };
        // Past the first visit of every key of the path, so every measured
        // tick is a steady one: the eases of the keys behind the pointer
        // run and settle as they will in the sample.
        let mut warm = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        for _ in 0..2 * PATH {
            board.tick(&mut warm);
        }
        board
    }

    /// The keys on the board.
    pub const fn count(&self) -> usize {
        self.count
    }

    /// The step each tick runs.
    pub const fn step(&self) -> KeyStep {
        self.step
    }

    /// One tick into `delta`, which it resets: the input, the frame at the
    /// next planned time, and the asserts.
    ///
    /// # Panics
    ///
    /// When the tick wrote no segment, or moved no run between rows (the
    /// control: moved one).
    pub fn tick(&mut self, delta: &mut FrameDelta) {
        delta.reset();
        self.now += TICK;
        let stamp = Stamp::at(self.now);
        let at = self.path[self.next];
        self.next = (self.next + 1) % self.path.len();
        let (button, modifiers) = (Pointer::Primary, Modifiers::NONE);
        if self.step == KeyStep::Press
            && let Some(held) = self.held
        {
            self.pending.push(Input::Up {
                button,
                at: held,
                modifiers,
                stamp,
            });
        }
        self.pending.push(Input::Move { at, stamp });
        if self.step == KeyStep::Press {
            self.pending.push(Input::Down {
                button,
                at,
                modifiers,
                stamp,
            });
            self.held = Some(at);
        }
        self.phases.dispatch(&mut self.pending, self.now);
        self.phases.frame_sampled(false, self.now, delta);
        let mut moved = 0;
        for write in delta.segments() {
            let shape = fold(delta, write);
            let last = self
                .shapes
                .get_mut(write.id.index() as usize)
                .expect("a segment index the table was made for");
            moved += usize::from(*last != shape);
            *last = shape;
        }
        assert!(!delta.segments().is_empty(), "the tick repaints its keys");
        if self.step == KeyStep::HoverPlain {
            assert_eq!(moved, 0, "a plain hover moves no run between rows");
        } else {
            assert!(moved > 0, "the tick moves a key's runs between rows");
        }
    }
}

/// Whether key `i` is Positive.
const fn positive(i: usize) -> bool {
    i.is_multiple_of(POSITIVE_EVERY)
}

/// Every key, in tree order.
fn buttons(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut stack = vec![phases.root()];
    let mut found = Vec::new();
    while let Some(id) = stack.pop() {
        if phases.body::<ButtonBody<()>>(id).is_some() {
            found.push(id);
        }
        if let Some(children) = nodes.children(id) {
            let kids: Vec<NodeId> = children.iter().collect();
            stack.extend(kids.into_iter().rev());
        }
    }
    found
}

/// `node`'s centre in window points.
fn center_of(phases: &Phases, node: NodeId) -> Point {
    let nodes = phases.nodes();
    let [_, _, w, h] = phases.rect(node).expect("a laid-out key");
    let (mut x, mut y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(id) = at {
        let rect = phases.rect(id).expect("a laid-out node");
        x += rect[0];
        y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    Point::new(x + 0.5 * w, y + 0.5 * h)
}

/// The glyphs `delta` assigns slots to, rastered from `fonts`.
fn raster_slots(fonts: &FontLibrary, delta: &FrameDelta) -> Vec<Raster> {
    let mut faces = fonts.raster_faces();
    let (mut rasterizer, mut image) = (GlyphRasterizer::new(), RasterImage::new());
    let mut rasters = Vec::new();
    for assign in delta.slot_assignments() {
        let key = GlyphKey::from_bits(assign.key.words()).expect("a kui-text glyph key");
        let drawn = faces
            .rasterize(key, &mut rasterizer, &mut image)
            .expect("the bundled face");
        let ([w, h], [x, y]) = (image.size(), image.offset());
        if drawn && w > 0 && h > 0 {
            rasters.push(Raster {
                key: assign.key,
                size: [
                    u16::try_from(w).expect("a glyph's width"),
                    u16::try_from(h).expect("a glyph's height"),
                ],
                bearing: [
                    i16::try_from(x).expect("a glyph's bearing"),
                    i16::try_from(y).expect("a glyph's bearing"),
                ],
                coverage: image.pixels().to_vec(),
            });
        }
    }
    rasters
}

/// The records of kind `kind` in `delta`'s segments.
fn runs_of_kind(delta: &FrameDelta, kind: KindId) -> usize {
    delta
        .segments()
        .iter()
        .flat_map(|write| delta.runs_of(write))
        .filter(|run| run.kind == kind)
        .map(|run| run.count as usize)
        .sum()
}

/// `write`'s runs, their rows and kinds in order, folded into one word: a
/// run moved to another row, or of another kind, or a run more or less,
/// folds to another word (the store's re-layering triggers).
fn fold(delta: &FrameDelta, write: &SegmentWrite) -> u64 {
    delta
        .runs_of(write)
        .iter()
        .fold(write.run_count.into(), |h, run| {
            h.wrapping_mul(0x0100_0000_01b3)
                ^ ((u64::from(run.row) << 8) | u64::from(run.kind as u8))
        })
}

/// The board as a renderer scene.
pub struct KeyScene {
    board: KeyBoard,
}

impl KeyScene {
    /// `count` keys stepped by `step` (see [`KeyBoard::new`]).
    #[must_use]
    pub fn new(step: KeyStep, count: usize) -> Self {
        Self {
            board: KeyBoard::new(step, count),
        }
    }
}

impl SceneGrid for KeyScene {
    fn family(&self) -> &'static str {
        "keys"
    }

    fn size_name(&self) -> &'static str {
        match (self.board.step, self.board.count) {
            (KeyStep::Hover, 1_000) => "hover_1k",
            (KeyStep::Hover, _) => "hover_10k",
            (KeyStep::Press, 1_000) => "press_1k",
            (KeyStep::Press, _) => "press_10k",
            (KeyStep::HoverPlain, 1_000) => "hover_plain_1k",
            (KeyStep::HoverPlain, _) => "hover_plain_10k",
        }
    }

    fn records(&self) -> usize {
        self.board.sizes[0] + self.board.sizes[1]
    }

    fn config(&self) -> WindowConfig {
        let [quads, glyphs, segments, rows] = self.board.sizes;
        WindowConfig {
            max_quads: (2 * quads as u32).next_power_of_two(),
            max_lines: 1024,
            max_glyphs: (2 * glyphs as u32).next_power_of_two(),
            max_rows: (rows as u32 + 3 * self.board.count as u32 + 256).next_power_of_two(),
            max_segments: (2 * segments as u32 + 256).next_power_of_two(),
            scale: SCALE,
            ..WindowConfig::default()
        }
    }

    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        self.board.phases.replay(&mut delta);
        for write in &self.board.initial_rows {
            delta.write_row(write.id, write.row);
        }
        delta
    }

    /// The tick runs the board's step; every other phase is static.
    fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        if phase == Phase::Tick {
            self.board.tick(delta);
        } else {
            delta.reset();
        }
    }

    fn phases(&self) -> &'static [Phase] {
        &[Phase::Tick]
    }

    fn prepare(&self, shared: &DeviceShared) {
        for raster in &self.board.rasters {
            shared
                .fill_glyph(
                    raster.key,
                    &GlyphRaster {
                        size: raster.size,
                        bearing: raster.bearing,
                        coverage: &raster.coverage,
                    },
                )
                .expect("the glyph heap holds the labels' glyphs");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each step's tick moves runs between rows on both sizes, and the
    /// control moves none (the asserts in [`KeyBoard::tick`]), over two
    /// laps of the path.
    #[test]
    fn every_tick_moves_runs_and_the_control_moves_none() {
        for step in [KeyStep::Hover, KeyStep::Press, KeyStep::HoverPlain] {
            let mut board = KeyBoard::new(step, 1_000);
            let mut delta = FrameDelta::new();
            for _ in 0..2 * PATH {
                board.tick(&mut delta);
            }
        }
    }
}
