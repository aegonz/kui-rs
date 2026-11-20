//! The list scene `ui/list`: a scrolling list under translucent panels.
//!
//! It draws over the retained target at scale 2, at 2,000 rows (the size
//! the encode bars are set for) or 200. Every row is a segment in the
//! scroll row's content with three runs of interleaved kinds: its
//! background quad, four lines (three icon strokes and an underline) and
//! its border quad. Rows are [`PITCH`] points apart with a 2 pt gap, so no
//! two overlap. The gap matters: footprints are padded and touching ones
//! overlap, so rows 2 device pixels apart or less (flush rows, or this
//! scene at scale 1) chain their layers, two a row, and the draws grow
//! with the rows. Twenty translucent panels (a quad,
//! four lines and a border quad each) lie on the rows in five bands of
//! four, each about 36 rows tall; a panel overlaps the panels beside it, so
//! each band's panels chain their layers, and no band touches another. At
//! 2,000 rows the scene draws 12,120 instances; at 200 rows 1,320, in the
//! same layers.
//!
//! - **first**: the whole scene as a FULL delta: a structural frame, every
//!   layer computed.
//! - **full_theme**: the whole palette rewritten; every row and panel takes
//!   its colours from it.
//! - **full_scroll**: the scroll row moved by 37.5 device pixels, turning
//!   at the content's ends.
//! - **resize**: every segment re-recorded at the other of two list widths
//!   (the viewport follows).
//! - **tick**: one row's background a new literal colour.

use kui_records::{
    DeltaFlags, FrameDelta, Layer, LineCap, LineRec, Paint, PaletteEntry, PropId, QuadRec,
    RowIndex, RowKind, RowLocal, SegmentHeader, SegmentId, SegmentRecorder, flags,
};
use kui_render::WindowConfig;
use kui_types::Color;

use super::SceneGrid;
use super::quads::{self, Phase, SCALE, TARGET};

/// A row's height and gap, in points.
pub const PITCH: f32 = 24.0;
/// Panels across a band.
pub const PANEL_COLUMNS: u32 = 4;
/// Bands of panels.
pub const PANEL_BANDS: u32 = 5;
/// A panel's height, in rows.
const PANEL_ROWS: f32 = 36.0;
/// Lines per row and per panel.
const LINES: usize = 4;
/// A full_scroll frame's step: 37.5 device pixels, in points.
pub const SCROLL_STEP: f32 = 37.5 / SCALE;
/// The list widths resize alternates between, in points.
const WIDTHS: [f32; 2] = [TARGET.0 as f32 / SCALE, TARGET.0 as f32 / SCALE - 128.0];
/// Palette slots: rows' backgrounds 0-3, lines 4, borders 5, panels 6-7.
const PALETTE: usize = 8;

/// The scroll row.
const SCROLL_ROW: u32 = 1;

/// How many rows a list scene has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListSize {
    /// 200 rows.
    Rows200,
    /// 2,000 rows: `ui/list_2k`.
    Rows2k,
}

impl ListSize {
    /// Rows.
    pub const fn rows(self) -> u32 {
        match self {
            Self::Rows200 => 200,
            Self::Rows2k => 2000,
        }
    }

    /// The name in reports and bench IDs.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rows200 => "200",
            Self::Rows2k => "2k",
        }
    }
}

/// The app side of a list scene: every row's background, the list's width,
/// its scroll offset and the palette as they stand.
#[derive(Debug, Clone)]
pub struct ListScene {
    size: ListSize,
    /// Each row's background fill: a palette slot until a tick gives it a
    /// literal colour.
    backgrounds: Vec<Paint>,
    /// Which of [`WIDTHS`] the list has.
    wide: bool,
    /// The scroll offset, in points, and whether it grows.
    offset: f32,
    down: bool,
    palette: Vec<PaletteEntry>,
    /// Themes so far: each full_theme frame takes the next.
    theme: u64,
    rng: u64,
}

impl ListScene {
    /// The list of `size` at its wider width, scrolled to the top.
    pub fn new(size: ListSize) -> Self {
        let backgrounds = (0..size.rows())
            .map(|row| Paint::slot((row % 4) as u16))
            .collect();
        Self {
            size,
            backgrounds,
            wide: true,
            offset: 0.0,
            down: true,
            palette: palette(0),
            theme: 0,
            rng: 0x2545_f491_4f6c_dd1d,
        }
    }

    /// The scene's size.
    pub const fn size(&self) -> ListSize {
        self.size
    }

    /// Segments: every row and every panel.
    pub const fn segments(&self) -> u32 {
        self.size.rows() + PANEL_COLUMNS * PANEL_BANDS
    }

    /// Records: six per row and per panel.
    pub const fn records(&self) -> u32 {
        self.segments() * (2 + LINES as u32)
    }

    fn width(&self) -> f32 {
        WIDTHS[usize::from(!self.wide)]
    }

    /// The scroll row: the list's viewport (the window's height, the
    /// list's width) under the root, its content moved up by the offset.
    fn scroll_row(&self) -> RowLocal {
        let mut scroll = RowLocal::new(Some(RowIndex::ZERO), RowKind::Scroll)
            .with_translation(0.0, -self.offset);
        scroll.params = [0.0, 0.0, self.width(), TARGET.1 as f32 / SCALE];
        scroll
    }

    fn write_rows(&self, delta: &mut FrameDelta) {
        delta.write_row(
            PropId::new(SCROLL_ROW, 0).expect("row 1"),
            self.scroll_row(),
        );
    }

    /// Row `index`'s segment: its background, its icon strokes and
    /// underline, and its border.
    fn write_list_row(&self, delta: &mut FrameDelta, index: u32) {
        let width = self.width();
        let y = index as f32 * PITCH;
        let rect = [8.0, y + 1.0, width - 8.0, y + PITCH - 1.0];
        let row = content_row();
        let line = |a: [f32; 2], b: [f32; 2]| {
            LineRec::new(a, b, 1.5, Paint::slot(4), row).with_cap(LineCap::Butt)
        };
        let lines = [
            line([14.0, y + 6.0], [26.0, y + 18.0]),
            line([14.0, y + 18.0], [26.0, y + 6.0]),
            line([width - 30.0, y + 7.0], [width - 22.0, y + 12.0]),
            line([40.0, y + 19.0], [width - 40.0, y + 19.0]),
        ];
        let background = QuadRec::new(rect, self.backgrounds[index as usize], row)
            .with_common_flags(flags::SNAP);
        let border = QuadRec::new(rect, Paint::Literal(Color::rgba(0, 0, 0, 0)), row)
            .with_border(Paint::slot(5), 1.0);
        let mut segment = delta.begin_segment(header(index));
        segment.push(&[background]);
        push_lines(&mut segment, &lines);
        segment.push(&[border]);
        segment.finish();
    }

    /// Panel `index`'s segment: band `index / 4`, column `index % 4`. A
    /// panel overlaps the panels beside it in its band and nothing else.
    fn write_panel(&self, delta: &mut FrameDelta, index: u32) {
        let (band, column) = (index / PANEL_COLUMNS, index % PANEL_COLUMNS);
        let step = (self.width() - 80.0) / 4.6;
        let x0 = 40.0 + column as f32 * step;
        let x1 = x0 + 1.5 * step;
        let spacing = (self.size.rows() / PANEL_BANDS) as f32;
        let y0 = (band as f32 * spacing + 2.0) * PITCH;
        let y1 = y0 + PANEL_ROWS * PITCH;
        let row = content_row();
        let line = |a: [f32; 2], b: [f32; 2]| {
            LineRec::new(a, b, 2.0, Paint::slot(4), row).with_cap(LineCap::Round)
        };
        let lines = [
            line([x0 + 12.0, y0 + 12.0], [x1 - 12.0, y1 - 12.0]),
            line([x0 + 12.0, y1 - 12.0], [x1 - 12.0, y0 + 12.0]),
            line([x0 + 12.0, y0 + 40.0], [x1 - 12.0, y0 + 40.0]),
            line([x0 + 12.0, y1 - 40.0], [x1 - 12.0, y1 - 40.0]),
        ];
        let rect = [x0, y0, x1, y1];
        let fill = Paint::slot(6 + (index % 2) as u16);
        let panel = QuadRec::new(rect, fill, row).with_radii([8.0; 4]);
        let border = QuadRec::new(rect, Paint::Literal(Color::rgba(0, 0, 0, 0)), row)
            .with_radii([8.0; 4])
            .with_border(Paint::slot(5), 2.0);
        let mut segment = delta.begin_segment(header(self.size.rows() + index));
        segment.push(&[panel]);
        push_lines(&mut segment, &lines);
        segment.push(&[border]);
        segment.finish();
    }

    fn write_segments(&self, delta: &mut FrameDelta) {
        for index in 0..self.size.rows() {
            self.write_list_row(delta, index);
        }
        for index in 0..PANEL_COLUMNS * PANEL_BANDS {
            self.write_panel(delta, index);
        }
    }

    /// Everything, as a FULL delta into `delta`: every segment, the root
    /// row at [`SCALE`], the scroll row and the whole palette.
    fn write_full(&self, delta: &mut FrameDelta) {
        delta.flags.insert(DeltaFlags::FULL);
        self.write_segments(delta);
        let root = RowLocal::new(None, RowKind::Affine).with_affine([
            [SCALE, 0.0],
            [0.0, SCALE],
            [0.0, 0.0],
        ]);
        delta.write_row(PropId::new(0, 0).expect("row 0"), root);
        self.write_rows(delta);
        delta
            .write_palette(0, &self.palette)
            .expect("the palette fits");
    }

    /// Everything, as a FULL delta.
    pub fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        self.write_full(&mut delta);
        delta
    }

    /// Reset `delta` and record the next frame of `phase` into it. Phases
    /// of other scenes (static, churn) record nothing.
    pub fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        delta.reset();
        match phase {
            Phase::First => self.write_full(delta),
            Phase::FullTheme => {
                self.theme += 1;
                self.palette = palette(self.theme);
                delta
                    .write_palette(0, &self.palette)
                    .expect("the palette fits");
            }
            Phase::FullScroll => {
                let most = (self.size.rows() as f32 * PITCH - TARGET.1 as f32 / SCALE).max(0.0);
                let next = self.offset + if self.down { SCROLL_STEP } else { -SCROLL_STEP };
                if next < 0.0 || next > most {
                    self.down = !self.down;
                }
                self.offset += if self.down { SCROLL_STEP } else { -SCROLL_STEP };
                self.write_rows(delta);
            }
            Phase::Resize => {
                self.wide = !self.wide;
                self.write_segments(delta);
                self.write_rows(delta);
            }
            Phase::Tick => {
                let index = quads::step(&mut self.rng) % u64::from(self.size.rows());
                let color = quads::color(quads::step(&mut self.rng));
                self.backgrounds[index as usize] = Paint::Literal(color);
                self.write_list_row(delta, index as u32);
            }
            Phase::Static | Phase::Churn | Phase::ChurnMixed => {}
        }
    }

    /// A window's capacities for the scene: room for its records twice
    /// over, its segments and runs.
    pub fn config(&self) -> WindowConfig {
        let segments = self.segments();
        let room = |records: u32| (2 * records).next_power_of_two().max(4096);
        WindowConfig {
            max_quads: room(2 * segments),
            max_lines: room(LINES as u32 * segments),
            max_rows: 16,
            max_segments: segments.next_power_of_two().max(4096),
            max_runs: (3 * segments).next_power_of_two().max(4096),
            ..WindowConfig::default()
        }
    }
}

impl SceneGrid for ListScene {
    fn family(&self) -> &'static str {
        "ui/list"
    }

    fn size_name(&self) -> &'static str {
        self.size.name()
    }

    fn records(&self) -> usize {
        Self::records(self) as usize
    }

    fn config(&self) -> WindowConfig {
        Self::config(self)
    }

    fn full(&self) -> FrameDelta {
        Self::full(self)
    }

    fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        Self::next(self, phase, delta);
    }

    fn phases(&self) -> &'static [Phase] {
        &[
            Phase::First,
            Phase::FullTheme,
            Phase::FullScroll,
            Phase::Resize,
            Phase::Tick,
        ]
    }
}

/// Push `lines` one record at a time: the recorder merges them into one
/// run, as a single push would. Every other line push in this crate is of
/// one record, and the compiler builds the line recorder for that; one
/// longer push here made the line grid's tick record (a measured workload)
/// about 66 instructions a record slower (2026-11-20).
fn push_lines(segment: &mut SegmentRecorder<'_>, lines: &[LineRec]) {
    for line in lines {
        segment.push(std::slice::from_ref(line));
    }
}

/// The row every record of the list is drawn in: the scroll's content.
fn content_row() -> RowIndex {
    RowIndex::new(SCROLL_ROW).expect("row 1")
}

/// Segment `index`'s header: in the scroll's content, keyed in index order
/// (the panels after every row).
fn header(index: u32) -> SegmentHeader {
    SegmentHeader {
        id: SegmentId::new(index, 0).expect("a list index fits"),
        layer: Layer::Base,
        root_row: content_row(),
        order_key: u64::from(index) * 16,
        clip_group: 0,
    }
}

/// Theme `theme`'s palette: four opaque row backgrounds, a line and a
/// border colour, and two translucent panel fills.
fn palette(theme: u64) -> Vec<PaletteEntry> {
    (0..PALETTE as u64)
        .map(|slot| {
            let color = quads::color(theme * 131 + slot * 7919);
            let alpha = if slot >= 6 { 96 } else { 255 };
            PaletteEntry::from_color(color.with_alpha(alpha))
        })
        .collect()
}
