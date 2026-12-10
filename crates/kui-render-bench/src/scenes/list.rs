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
//! - **move**: a crosshair's two hairs, each a line on its own transform
//!   row under the root, moved 3 device pixels a frame (a structural first
//!   frame adds them). Its cost must not grow with the list.
//! - **move_flat**: the same hairs on rows inside the scroll's content, so
//!   they are entries of the list's own group.
//! - **reshape**: one row on screen re-recorded 20 pt wider, or back: its
//!   three runs take new footprints.
//! - **tick_row** and **tick_rows**: one row on screen, or [`TICK_ROWS`],
//!   a new background colour: the damage family's ticks (`acceptance
//!   --family=damage`), not in [`SceneGrid::phases`].
//!
//! At 20,000 rows (`ui/list_20k`) the move and reshape phases are compared
//! with 2,000 rows: what they cost follows what changed, not the list.
//!
//! **Flush rows** (`ui/list_flush`): the same scene with rows that
//! touch (no gap) and snapped borders, at scale 2 or 1, beside its
//! reference, the same rows 2 pt apart with snapped borders. Each row's
//! background and border are exact runs, so touching rows layer as rows
//! with gaps do, and the flush list draws as many draws as its reference.

use kui_records::{
    DeltaFlags, FrameDelta, Layer, LineCap, LineRec, Paint, PaletteEntry, PropId, QuadRec,
    RowIndex, RowKind, RowLocal, SegmentHeader, SegmentId, flags,
};
use kui_render::WindowConfig;
use kui_types::Color;

use super::SceneGrid;
use super::quads::{self, Phase, SCALE, TARGET};

/// A row's height with its gap, in points.
pub const PITCH: f32 = 24.0;
/// Rows on screen the `tick_rows` phase recolours a frame.
pub const TICK_ROWS: u32 = 16;
/// Panels across a band.
pub const PANEL_COLUMNS: u32 = 4;
/// Bands of panels.
pub const PANEL_BANDS: u32 = 5;
/// A panel's height, in rows.
const PANEL_ROWS: f32 = 36.0;
/// Lines per row and per panel.
const LINES: usize = 4;
/// A full_scroll frame's step, in device pixels.
const SCROLL_PX: f32 = 37.5;
/// How much narrower the second of the two list widths resize alternates
/// between is, in points (the first is the target's width).
const NARROWER: f32 = 128.0;
/// Palette slots: rows' backgrounds 0-3, lines 4, borders 5, panels 6-7.
const PALETTE: usize = 8;

/// The scroll row.
const SCROLL_ROW: u32 = 1;
/// The hairs' rows: the horizontal hair's, then the vertical one's.
const HAIR_ROWS: [u32; 2] = [2, 3];
/// A move frame's step, in device pixels.
const HAIR_PX: f32 = 3.0;
/// How much wider a reshaped row is, in points.
const RESHAPE_WIDER: f32 = 20.0;

/// How many rows a list scene has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListSize {
    /// 200 rows.
    Rows200,
    /// 2,000 rows: `ui/list_2k`.
    Rows2k,
    /// 20,000 rows: `ui/list_20k`, to show which phases' cost does not
    /// grow with the list.
    Rows20k,
}

impl ListSize {
    /// Rows.
    pub const fn rows(self) -> u32 {
        match self {
            Self::Rows200 => 200,
            Self::Rows2k => 2000,
            Self::Rows20k => 20_000,
        }
    }

    /// The name in reports and bench IDs.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rows200 => "200",
            Self::Rows2k => "2k",
            Self::Rows20k => "20k",
        }
    }
}

/// How a list's rows meet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListRows {
    /// `ui/list`'s: a 2 pt gap between rows, the borders unsnapped.
    Spaced,
    /// A 2 pt gap, the borders snapped: the flush rows' reference.
    Snapped,
    /// No gap, the borders snapped: each row's top edge is the bottom edge
    /// of the row above.
    Flush,
}

/// The device pixels a list's point covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListScale {
    /// One device pixel a point.
    X1,
    /// [`SCALE`], `ui/list`'s.
    X2,
}

impl ListScale {
    /// Device pixels a point.
    pub const fn factor(self) -> f32 {
        match self {
            Self::X1 => 1.0,
            Self::X2 => SCALE,
        }
    }
}

/// A list scene's rows and scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListStyle {
    /// How its rows meet.
    pub rows: ListRows,
    /// Its scale.
    pub scale: ListScale,
}

impl ListStyle {
    /// `ui/list`: spaced rows at scale 2.
    pub const LIST: Self = Self {
        rows: ListRows::Spaced,
        scale: ListScale::X2,
    };
    /// The flush rows and their spaced reference, at each scale: the
    /// `ui/list_flush` family.
    pub const FLUSH: [Self; 4] = [
        Self {
            rows: ListRows::Flush,
            scale: ListScale::X2,
        },
        Self {
            rows: ListRows::Snapped,
            scale: ListScale::X2,
        },
        Self {
            rows: ListRows::Flush,
            scale: ListScale::X1,
        },
        Self {
            rows: ListRows::Snapped,
            scale: ListScale::X1,
        },
    ];
}

/// The app side of a list scene: every row's background, the list's width,
/// its scroll offset and the palette as they stand.
#[derive(Debug, Clone)]
pub struct ListScene {
    size: ListSize,
    style: ListStyle,
    /// The style's two list widths, in points: the target's, then
    /// [`NARROWER`] less.
    widths: [f32; 2],
    /// The style's gap above and below each row's rect, in points.
    gap: f32,
    /// The flags the style gives each row's border.
    border_flags: u32,
    /// Each row's background fill: a palette slot until a tick gives it a
    /// literal colour.
    backgrounds: Vec<Paint>,
    /// Whether the list is the target's width, or [`NARROWER`] less.
    wide: bool,
    /// The scroll offset, in points, and whether it grows.
    offset: f32,
    down: bool,
    palette: Vec<PaletteEntry>,
    /// Themes so far: each full_theme frame takes the next.
    theme: u64,
    rng: u64,
    /// The crosshair, once a move phase added it.
    hairs: Option<Hairs>,
    /// Which rows a reshape left wider.
    wider: Vec<bool>,
}

/// The crosshair: where its hairs are, in points, and whether their rows
/// are inside the scroll's content (`flat`) or under the root.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Hairs {
    flat: bool,
    x: f32,
    y: f32,
}

impl ListScene {
    /// `ui/list` of `size` at its wider width, scrolled to the top.
    pub fn new(size: ListSize) -> Self {
        Self::with_style(size, ListStyle::LIST)
    }

    /// The list of `size` in `style`, at its wider width, scrolled to the
    /// top.
    pub fn with_style(size: ListSize, style: ListStyle) -> Self {
        let backgrounds = (0..size.rows())
            .map(|row| Paint::slot((row % 4) as u16))
            .collect();
        let widest = TARGET.0 as f32 / style.scale.factor();
        Self {
            size,
            style,
            widths: [widest, widest - NARROWER],
            gap: if style.rows == ListRows::Flush {
                0.0
            } else {
                1.0
            },
            border_flags: if style.rows == ListRows::Spaced {
                0
            } else {
                flags::SNAP
            },
            backgrounds,
            wide: true,
            offset: 0.0,
            down: true,
            palette: palette(0),
            theme: 0,
            rng: 0x2545_f491_4f6c_dd1d,
            hairs: None,
            wider: vec![false; size.rows() as usize],
        }
    }

    /// The scene's size.
    pub const fn size(&self) -> ListSize {
        self.size
    }

    /// The scene's style.
    pub const fn style(&self) -> ListStyle {
        self.style
    }

    /// Device pixels a point.
    const fn scale(&self) -> f32 {
        self.style.scale.factor()
    }

    /// The window's height, in points.
    fn height(&self) -> f32 {
        TARGET.1 as f32 / self.scale()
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
        self.widths[usize::from(!self.wide)]
    }

    /// The scroll row: the list's viewport (the window's height, the
    /// list's width) under the root, its content moved up by the offset.
    fn scroll_row(&self) -> RowLocal {
        let mut scroll = RowLocal::new(Some(RowIndex::ZERO), RowKind::Scroll)
            .with_translation(0.0, -self.offset);
        scroll.params = [0.0, 0.0, self.width(), self.height()];
        scroll
    }

    fn write_rows(&self, delta: &mut FrameDelta) {
        delta.write_row(
            PropId::new(SCROLL_ROW, 0).expect("row 1"),
            self.scroll_row(),
        );
        if let Some(hairs) = self.hairs {
            self.write_hair_rows(delta, hairs);
        }
    }

    /// The hairs' rows: each a transform under the root, or inside the
    /// scroll's content (where the content's offset is added back, so the
    /// hairs stay where they are on screen).
    fn write_hair_rows(&self, delta: &mut FrameDelta, hairs: Hairs) {
        let (parent, dy) = if hairs.flat {
            (SCROLL_ROW, self.offset)
        } else {
            (0, 0.0)
        };
        let parent = RowIndex::new(parent).expect("small");
        let rows = [
            RowLocal::new(Some(parent), RowKind::Affine).with_translation(0.0, hairs.y + dy),
            RowLocal::new(Some(parent), RowKind::Affine).with_translation(hairs.x, dy),
        ];
        for (row, local) in HAIR_ROWS.into_iter().zip(rows) {
            delta.write_row(PropId::new(row, 0).expect("small"), local);
        }
    }

    /// The hairs' segments, after the panels: a line across the list and
    /// one down the window, each on its own row.
    fn write_hairs(&self, delta: &mut FrameDelta) {
        let ends = [
            [[0.0, 0.0], [self.width(), 0.0]],
            [[0.0, 0.0], [0.0, self.height()]],
        ];
        for (at, ([a, b], row)) in ends.into_iter().zip(HAIR_ROWS).enumerate() {
            let row = RowIndex::new(row).expect("small");
            let hair = LineRec::new(
                a,
                b,
                1.0,
                Paint::Literal(Color::rgba(250, 210, 40, 230)),
                row,
            )
            .with_cap(LineCap::Butt);
            let mut segment = delta.begin_segment(header(self.segments() + at as u32));
            segment.push(&[hair]);
            segment.finish();
        }
    }

    /// A move phase's frame: the hairs added (or moved into or out of the
    /// scroll's content) on the phase's first frame, else moved a step,
    /// turning at the window's edges.
    fn move_hairs(&mut self, flat: bool, delta: &mut FrameDelta) {
        let (width, height) = (self.width(), self.height());
        let step = HAIR_PX / self.scale();
        match self.hairs {
            Some(hairs) if hairs.flat == flat => {
                let wrap = |at: f32, most: f32| {
                    if at + step > most { 40.0 } else { at + step }
                };
                let moved = Hairs {
                    flat,
                    x: wrap(hairs.x, width - 40.0),
                    y: wrap(hairs.y, height - 40.0),
                };
                self.hairs = Some(moved);
                self.write_hair_rows(delta, moved);
            }
            Some(hairs) => {
                let moved = Hairs { flat, ..hairs };
                self.hairs = Some(moved);
                self.write_hair_rows(delta, moved);
            }
            None => {
                let hairs = Hairs {
                    flat,
                    x: 40.0,
                    y: 40.0,
                };
                self.hairs = Some(hairs);
                self.write_hair_rows(delta, hairs);
                self.write_hairs(delta);
            }
        }
    }

    /// Row `index`'s segment: its background, its icon strokes and
    /// underline, and its border. Flush rows span the whole pitch, so a
    /// row's top is the same f32 value as the bottom of the row above.
    fn write_list_row(&self, delta: &mut FrameDelta, index: u32) {
        let wider = if self.wider[index as usize] {
            RESHAPE_WIDER
        } else {
            0.0
        };
        let width = self.width() + wider;
        let y = index as f32 * PITCH;
        let rect = [8.0, y + self.gap, width - 8.0, y + PITCH - self.gap];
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
            .with_border(Paint::slot(5), 1.0)
            .with_common_flags(self.border_flags);
        let mut segment = delta.begin_segment(header(index));
        segment.push(&[background]);
        // Four lines at once, while the line grid's tick pushes one at a
        // time: should the recorder's one-record path ever share code with
        // longer pushes again, `render/lines_tick` gets about 3 % dearer.
        // Always four: the recorder's array path copies and splits them
        // here, for that length, as an app's fixed-count push does (the
        // painter's replay of stored runs of any length takes the
        // out-of-line one).
        segment.push_array(&lines);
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
        segment.push_array(&lines);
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
        if self.hairs.is_some() {
            self.write_hairs(delta);
        }
    }

    /// Everything, as a FULL delta into `delta`: every segment, the root
    /// row at the style's scale, the scroll row and the whole palette.
    fn write_full(&self, delta: &mut FrameDelta) {
        delta.flags.insert(DeltaFlags::FULL);
        self.write_segments(delta);
        let scale = self.scale();
        let root = RowLocal::new(None, RowKind::Affine).with_affine([
            [scale, 0.0],
            [0.0, scale],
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
                let most = (self.size.rows() as f32 * PITCH - self.height()).max(0.0);
                let step = SCROLL_PX / self.scale();
                let next = self.offset + if self.down { step } else { -step };
                if next < 0.0 || next > most {
                    self.down = !self.down;
                }
                self.offset += if self.down { step } else { -step };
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
            Phase::Move => self.move_hairs(false, delta),
            Phase::MoveFlat => self.move_hairs(true, delta),
            Phase::Reshape => {
                // A row on screen (its right border shows the change), so
                // the work is the same at any list length.
                let index = self.row_on_screen() as usize;
                self.wider[index] = !self.wider[index];
                self.write_list_row(delta, index as u32);
            }
            Phase::TickRow | Phase::TickRows => {
                // Rows on screen, so each recolour damages its row's box.
                let rows = if phase == Phase::TickRow {
                    1
                } else {
                    TICK_ROWS
                };
                for _ in 0..rows {
                    let index = self.row_on_screen();
                    let color = quads::color(quads::step(&mut self.rng));
                    self.backgrounds[index as usize] = Paint::Literal(color);
                    self.write_list_row(delta, index);
                }
            }
            Phase::Static
            | Phase::Churn
            | Phase::ChurnMixed
            | Phase::RowScroll1
            | Phase::RowScrollSubpx
            | Phase::RowPanPane
            | Phase::RowWhole
            | Phase::ClassFlip
            | Phase::ChurnHeld => {}
        }
    }

    /// A random row on screen.
    fn row_on_screen(&mut self) -> u32 {
        let first = (self.offset / PITCH) as u32;
        let visible = (self.height() / PITCH) as u64;
        (first + (quads::step(&mut self.rng) % visible) as u32).min(self.size.rows() - 1)
    }

    /// A window's capacities for the scene: room for its records twice
    /// over, its segments and runs.
    pub fn config(&self) -> WindowConfig {
        let segments = self.segments() + HAIR_ROWS.len() as u32;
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
        if self.style == ListStyle::LIST {
            FAMILY
        } else {
            FLUSH_FAMILY
        }
    }

    /// `2k` and the like for `ui/list`; `ui/list_flush`'s name its rows and
    /// scale too, as `2k_flush_2x`.
    fn size_name(&self) -> &'static str {
        if self.style == ListStyle::LIST {
            return self.size.name();
        }
        let style = ListStyle::FLUSH
            .iter()
            .position(|style| *style == self.style)
            .unwrap_or(0);
        let names: [[&str; 4]; 3] = [
            [
                "200_flush_2x",
                "200_snapped_2x",
                "200_flush_1x",
                "200_snapped_1x",
            ],
            [
                "2k_flush_2x",
                "2k_snapped_2x",
                "2k_flush_1x",
                "2k_snapped_1x",
            ],
            [
                "20k_flush_2x",
                "20k_snapped_2x",
                "20k_flush_1x",
                "20k_snapped_1x",
            ],
        ];
        let size = match self.size {
            ListSize::Rows200 => 0,
            ListSize::Rows2k => 1,
            ListSize::Rows20k => 2,
        };
        names[size][style]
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
            Phase::Move,
            Phase::MoveFlat,
            Phase::Reshape,
        ]
    }
}

/// The family of the list rows ([`ListStyle::LIST`]).
pub const FAMILY: &str = "ui/list";

/// The family of the flush rows and their reference ([`ListStyle::FLUSH`]).
pub const FLUSH_FAMILY: &str = "ui/list_flush";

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
