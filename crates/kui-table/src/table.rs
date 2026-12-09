//! [`Table`] and its four-node painted tree: `Table` -> `Head` + `Scroll` ->
//! `Rows` -> `SlotRow × n`.

use std::cell::Cell as StdCell;
use std::fmt;
use std::marker::PhantomData;

use kui_core::layout::{Align, Align2, Constraints, Size};
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, BuildCx, MeasureCx, PaintCx, PlaceCx, Rd, State, lane};
use kui_records::KindId;
use kui_text::StyleId;
use kui_widgets::{
    Finish, Lay, Part, PartDraw, State as WidgetState, Ui, Widget, WidgetProps, paint_part,
};

use crate::kinds;
use crate::state::{
    Cell, CellFn, Col, InkFn, Level, NO_KEY, Source, TableScroll, TableState, slot_span,
};
use crate::tokens::{Role, role_token};
use crate::tracks::{
    DASH, LineFit, MAX_CHARS, MAX_COLS, TrackCache, compute_tracks, mark_text, preshape_words,
};

/// A reactive painted table with fixed columns, a sticky header, a nested
/// scroll state, and pooled per-slot nodes.
pub struct Table<S, R> {
    cols: &'static [Col],
    source: Source<S, R>,
    cell: CellFn<R>,
    ink: InkFn<S, R>,
    words: &'static [&'static str],
    figures: StyleId,
    text: StyleId,
    scrollbar: bool,
    alerts: bool,
    head_height: Option<f32>,
}

impl<S, R> Clone for Table<S, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R> Copy for Table<S, R> {}

impl<S, R> PartialEq for Table<S, R> {
    fn eq(&self, other: &Self) -> bool {
        (std::ptr::eq(self.cols, other.cols) || self.cols == other.cols)
            && self.source == other.source
            && std::ptr::fn_addr_eq(self.cell, other.cell)
            && std::ptr::fn_addr_eq(self.ink, other.ink)
            && (std::ptr::eq(self.words, other.words) || self.words == other.words)
            && self.figures == other.figures
            && self.text == other.text
            && self.scrollbar == other.scrollbar
            && self.alerts == other.alerts
            && self.head_height.map(f32::to_bits) == other.head_height.map(f32::to_bits)
    }
}

impl<S, R> fmt::Debug for Table<S, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Table")
            .field("cols", &self.cols.len())
            .field("source", &self.source)
            .field("words", &self.words.len())
            .field("figures", &self.figures)
            .field("text", &self.text)
            .field("scrollbar", &self.scrollbar)
            .field("alerts", &self.alerts)
            .field("head_height", &self.head_height)
            .finish()
    }
}

impl<S, R> Table<S, R> {
    /// Construct a table over fixed `cols`, reading rows from `source`,
    /// formatting cells with `cell`, and classifying row ink with `ink`.
    ///
    /// Both text styles default to `StyleId::at(0)`, the window's first
    /// declared style: name the table's own with [`Self::styles`].
    ///
    /// # Panics
    ///
    /// If `cols` holds more than 32 columns, or a column's
    /// [`Col::chars`] is over 48 (at compile time when the table is built in
    /// a constant).
    #[must_use]
    pub const fn new(
        cols: &'static [Col],
        source: Source<S, R>,
        cell: CellFn<R>,
        ink: InkFn<S, R>,
    ) -> Self {
        assert!(
            cols.len() <= MAX_COLS,
            "kui-table supports at most 32 columns"
        );
        let mut idx = 0;
        while idx < cols.len() {
            assert!(
                cols[idx].chars <= MAX_CHARS,
                "kui-table supports at most 48 characters a column (Col::chars)"
            );
            idx += 1;
        }
        Self {
            cols,
            source,
            cell,
            ink,
            words: &[],
            figures: StyleId::at(0),
            text: StyleId::at(0),
            scrollbar: true,
            alerts: false,
            head_height: None,
        }
    }

    /// Static word table indexed by [`Cell::Word`], pre-shaped at mount.
    #[must_use]
    pub const fn words(mut self, words: &'static [&'static str]) -> Self {
        self.words = words;
        self
    }

    /// Declared text styles for numeric figures (`figures`) and labels/words/text
    /// (`text`).
    ///
    /// `text` must be single-line (`max_lines(1)`): a row draws one line, so
    /// a wrapping style would draw over the next row. `figures` must be
    /// numeric ([`kui_text::TextShaping::Numeric`]), single-line and
    /// undecorated, so a tick draws its figures from the numeric table
    /// without shaping or allocating in Paint. A debug build stops at the
    /// first Measure when either does not hold.
    #[must_use]
    pub const fn styles(mut self, figures: StyleId, text: StyleId) -> Self {
        self.figures = figures;
        self.text = text;
        self
    }

    /// Show or hide the foreground scrollbar overlay (default `true`).
    #[must_use]
    pub const fn scrollbar(mut self, show: bool) -> Self {
        self.scrollbar = show;
        self
    }

    /// Opt in to row alert wakes (`NodeFlags::WAKES` on slot nodes, default `false`).
    ///
    /// The flag is fixed when a slot mounts, so changing it on a mounted
    /// table remounts every slot (one Build, Measure and Paint each).
    #[must_use]
    pub const fn alerts(mut self, enabled: bool) -> Self {
        self.alerts = enabled;
        self
    }

    /// Override the sticky header's logical height (defaults to `row_h`).
    #[must_use]
    pub const fn head_height(mut self, height: f32) -> Self {
        self.head_height = Some(height);
        self
    }

    #[must_use]
    const fn effective_head_h(self, row_h: f32) -> f32 {
        match self.head_height {
            Some(h) if h.is_finite() && h >= 0.0 => h,
            _ => row_h,
        }
    }
}

impl<S: State, R: Send + 'static> Widget for Table<S, R> {
    type Body = TableBody<S, R>;

    fn spec(&self) -> MountSpec {
        MountSpec::new(kinds::TABLE)
    }

    fn make() -> TableBody<S, R> {
        TableBody(PhantomData)
    }
}

/// Body of [`Table`]: mounts `Head` and `Scroll(TableState.scroll)` -> `Rows`.
///
/// `Measure` never reads `TableState.count` or any row: under bounded
/// constraints it fills the box, and under unbounded height it takes the
/// constant `head_h + slots * row_h`, measuring its `Scroll` frame tight so
/// count changes never climb to `Table` or `ScrollFrame`.
pub struct TableBody<S, R>(PhantomData<fn(&S, &R)>);

impl<S: State, R: Send + 'static> Body for TableBody<S, R> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let table = rd.widget::<Table<S, R>>();
        let st = rd.field(table.source.table);
        let slots = st.slots_len();
        let row_h = *rd.local(st.row_h_local());
        let head_h = table.effective_head_h(row_h);

        let mut ui = Ui::new(cx.kids(), rd, table.look);
        ui.add(TableHeadNode {
            cols: table.cols,
            table: table.source.table,
            figures: table.figures,
            text: table.text,
            head_h,
        });
        ui.scroll(TableScroll(table.source.table))
            .vertical()
            .scrollbar(table.scrollbar)
            .show(|ui| {
                ui.add(RowsNode {
                    cols: table.cols,
                    source: table.source,
                    cell: table.cell,
                    ink: table.ink,
                    words: table.words,
                    figures: table.figures,
                    text: table.text,
                    slots,
                    row_h,
                    alerts: table.alerts,
                });
            });
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let table = rd.widget::<Table<S, R>>();
        let st = rd.field(table.source.table);
        let slots = st.slots_len();
        let row_h = *rd.local(st.row_h_local());
        let head_h = table.effective_head_h(row_h);
        let c = cx.constraints();

        let Some(head) = cx.first_child() else {
            return c.min;
        };

        let head_max_h = head_h.min(c.max.height);
        let head_c = if c.max.width.is_finite() {
            Constraints::tight(Size::new(c.max.width, head_max_h))
        } else {
            Constraints {
                min: Size::new(c.min.width, head_max_h),
                max: Size::new(f32::INFINITY, head_max_h),
            }
        };
        let head_size = cx.measure(head, head_c);

        let width = if c.max.width.is_finite() {
            c.max.width
        } else {
            head_size.width.max(c.min.width)
        };
        let height = if c.max.height.is_finite() {
            c.max.height
        } else {
            (head_size.height + f32::from(slots) * row_h).max(c.min.height)
        };
        let size = c.constrain(Size::new(width, height));

        if let Some(scroll) = cx.next_sibling(head) {
            let scroll_h = (size.height - head_size.height).max(0.0);
            let _ = cx.measure(scroll, Constraints::tight(Size::new(size.width, scroll_h)));
        }
        size
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(head) = cx.first_child() {
            cx.place(head, 0.0, 0.0);
            let head_h = cx.child_size(head).height;
            if let Some(scroll) = cx.next_sibling(head) {
                cx.place(scroll, 0.0, head_h);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Sticky header node (`Head`)
// ---------------------------------------------------------------------------

struct TableHeadNode<S> {
    cols: &'static [Col],
    table: kui_core::phase::Lens<S, TableState>,
    figures: StyleId,
    text: StyleId,
    head_h: f32,
}

impl<S> Clone for TableHeadNode<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for TableHeadNode<S> {}

impl<S> PartialEq for TableHeadNode<S> {
    fn eq(&self, other: &Self) -> bool {
        (std::ptr::eq(self.cols, other.cols) || self.cols == other.cols)
            && self.table == other.table
            && self.figures == other.figures
            && self.text == other.text
            && self.head_h.to_bits() == other.head_h.to_bits()
    }
}

impl<S: State> Widget for TableHeadNode<S> {
    type Body = TableHeadBody<S>;

    fn spec(&self) -> MountSpec {
        let title_bytes: u32 = self
            .cols
            .iter()
            .map(|c| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "column titles are short static strings"
                )]
                {
                    c.title.len() as u32
                }
            })
            .sum();
        // A title cut with an ellipsis draws up to 2 glyphs more than its
        // bytes (the three dots replace at least one character).
        #[expect(
            clippy::cast_possible_truncation,
            reason = "cols.len() <= MAX_COLS (32)"
        )]
        let ellipsis_glyphs = 2 * self.cols.len() as u32;
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE
                .records(KindId::Quad, 1 + Part::TableHead.cap())
                .glyph_run(title_bytes + ellipsis_glyphs),
            ..MountSpec::new(kinds::HEAD).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> TableHeadBody<S> {
        TableHeadBody {
            tracks: StdCell::new(TrackCache::EMPTY),
            _marker: PhantomData,
        }
    }
}

/// Sticky table header body.
///
/// Paints a flat header background fill (`Token::StickyBg` via the role map)
/// and column titles, and draws [`Part::TableHead`]'s shadow recipe only while
/// (`!ScrollState::at_start()[1]`). Never reads any row or `count`, so data
/// ticks and reorders skip it completely. A hidden (zero-height) header
/// draws nothing and reads no scroll state.
pub struct TableHeadBody<S> {
    tracks: StdCell<TrackCache>,
    _marker: PhantomData<fn(&S)>,
}

impl<S: State> Body for TableHeadBody<S> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let head = rd.widget::<TableHeadNode<S>>();
        // The header draws its titles in its own height, not a row's (F-644).
        let tracks = compute_tracks(
            cx,
            head.cols,
            head.figures,
            head.text,
            LineFit::head(head.head_h),
        );
        // A hidden (zero-height) header paints nothing, so shapes no title.
        if head.head_h != 0.0 {
            for (col, track) in head.cols.iter().zip(tracks.as_slice()) {
                if !col.title.is_empty() {
                    let _ = cx.text_within(col.title, head.text, track.inner_w);
                }
            }
        }
        self.tracks.set(tracks);
        cx.constraints()
            .constrain(Size::new(tracks.total_width, head.head_h))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let head = rd.widget::<TableHeadNode<S>>();
        let look = head.look;

        // Flat head background token (no recipe read at offset 0).
        cx.fill_rect(
            [0.0, 0.0, size.width, size.height],
            look.paint(role_token(Role::HeadBg)),
        );

        // TableHead part's scrolled shadow strip, read & drawn only while
        // vertically scrolled (`at_start[1] == false`).
        let at_start = *rd.local(&rd.field(head.table).scroll_ref().at_start()[1]);
        if !at_start {
            let recipe = look.recipe(rd, Part::TableHead, Finish::Neutral);
            let _ = paint_part(
                cx,
                look,
                PartDraw::new(
                    recipe,
                    WidgetState::Idle,
                    [0.0, 0.0, size.width, size.height],
                ),
            );
        }

        let ink = look.paint(role_token(Role::HeadInk));
        let anchor_y = 0.5 * size.height;
        let tracks = self.tracks.get_mut();
        for (col, track) in head.cols.iter().zip(tracks.as_slice()) {
            if !col.title.is_empty() {
                cx.text_str_within(
                    [track.anchor_x, anchor_y],
                    col.title,
                    head.text,
                    track.inner_w,
                    Align2::new(track.align, Align::Center),
                    ink,
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Rows container (`Rows`)
// ---------------------------------------------------------------------------

struct RowsNode<S, R> {
    cols: &'static [Col],
    source: Source<S, R>,
    cell: CellFn<R>,
    ink: InkFn<S, R>,
    words: &'static [&'static str],
    figures: StyleId,
    text: StyleId,
    slots: u16,
    row_h: f32,
    alerts: bool,
}

impl<S, R> Clone for RowsNode<S, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R> Copy for RowsNode<S, R> {}

impl<S, R> PartialEq for RowsNode<S, R> {
    fn eq(&self, other: &Self) -> bool {
        (std::ptr::eq(self.cols, other.cols) || self.cols == other.cols)
            && self.source == other.source
            && std::ptr::fn_addr_eq(self.cell, other.cell)
            && std::ptr::fn_addr_eq(self.ink, other.ink)
            && (std::ptr::eq(self.words, other.words) || self.words == other.words)
            && self.figures == other.figures
            && self.text == other.text
            && self.slots == other.slots
            && self.row_h.to_bits() == other.row_h.to_bits()
            && self.alerts == other.alerts
    }
}

impl<S: State, R: Send + 'static> Widget for RowsNode<S, R> {
    type Body = RowsBody<S, R>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE
                .records(KindId::Quad, u32::from(self.slots))
                .glyph_run(64),
            ..MountSpec::new(kinds::ROWS).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> RowsBody<S, R> {
        RowsBody(PhantomData)
    }
}

/// Container holding the mounted [`SlotRowBody`] pool and painting flat row
/// background fills beneath every slot.
///
/// Only `RowsBody` reads `TableState.count` in `Measure`, `Place`, and `Paint`.
/// Slots past `count` are left unmeasured so they paint nothing and take no
/// hits.
pub struct RowsBody<S, R>(PhantomData<fn(&S, &R)>);

impl<S: State, R: Send + 'static> Body for RowsBody<S, R> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let rows = rd.widget::<RowsNode<S, R>>();
        let mut ui = Ui::new(cx.kids(), rd, rows.look);
        for slot in 0..rows.slots {
            ui.add(
                SlotRow {
                    slot,
                    cols: rows.cols,
                    source: rows.source,
                    cell: rows.cell,
                    ink: rows.ink,
                    words: rows.words,
                    figures: rows.figures,
                    text: rows.text,
                    row_h: rows.row_h,
                    alerts: rows.alerts,
                }
                // The alerts flag decides the mount-fixed WAKES bit, so it
                // is part of the key: flipping it remounts the slot.
                .key(u64::from(slot) | (u64::from(rows.alerts) << 16)),
            );
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let rows = rd.widget::<RowsNode<S, R>>();
        let st = rd.field(rows.source.table);
        let count = *rd.local(st.count_local());
        let tracks = compute_tracks(
            cx,
            rows.cols,
            rows.figures,
            rows.text,
            LineFit::row(rows.row_h),
        );
        preshape_words(cx, &tracks, rows.words, rows.text);

        let c = cx.constraints();
        let width = if c.max.width.is_finite() {
            c.max.width
        } else {
            tracks.total_width
        };
        let height = f32::from(count) * rows.row_h;
        let size = c.constrain(Size::new(width, height));

        // Measure strictly live slots `0..count`; slots `>= count` stay
        // unmeasured so they paint nothing and take zero pointer hits. Each
        // slot takes its snapped span, so the boxes tile on the device grid.
        let scale = cx.scale();
        let mut child = cx.first_child();
        let mut idx = 0_u16;
        while let Some(node) = child {
            if idx >= count {
                break;
            }
            let [y0, y1] = slot_span(idx, rows.row_h, scale);
            let _ = cx.measure(node, Constraints::tight(Size::new(size.width, y1 - y0)));
            idx += 1;
            child = cx.next_sibling(node);
        }
        size
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let rows = rd.widget::<RowsNode<S, R>>();
        let st = rd.field(rows.source.table);
        let count = *rd.local(st.count_local());
        let scale = cx.scale();
        let mut child = cx.first_child();
        let mut idx = 0_u16;
        while let Some(node) = child {
            if idx >= count {
                break;
            }
            cx.place(node, 0.0, slot_span(idx, rows.row_h, scale)[0]);
            idx += 1;
            child = cx.next_sibling(node);
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let rows = rd.widget::<RowsNode<S, R>>();
        let look = rows.look;
        let st = rd.field(rows.source.table);
        let count = *rd.local(st.count_local());
        let width = cx.size().width;
        let base_fill = look.paint(role_token(Role::RowBase));
        let alt_fill = look.paint(role_token(Role::RowAlt));

        let scale = cx.scale();
        for idx in 0..count {
            let [y0, y1] = slot_span(idx, rows.row_h, scale);
            let fill = if idx % 2 == 0 { base_fill } else { alt_fill };
            cx.fill_rect([0.0, y0, width, y1], fill);
        }
    }
}

// ---------------------------------------------------------------------------
// Per-slot row node (`SlotRow`)
// ---------------------------------------------------------------------------

struct SlotRow<S, R> {
    slot: u16,
    cols: &'static [Col],
    source: Source<S, R>,
    cell: CellFn<R>,
    ink: InkFn<S, R>,
    words: &'static [&'static str],
    figures: StyleId,
    text: StyleId,
    row_h: f32,
    alerts: bool,
}

impl<S, R> Clone for SlotRow<S, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R> Copy for SlotRow<S, R> {}

impl<S, R> PartialEq for SlotRow<S, R> {
    fn eq(&self, other: &Self) -> bool {
        self.slot == other.slot
            && (std::ptr::eq(self.cols, other.cols) || self.cols == other.cols)
            && self.source == other.source
            && std::ptr::fn_addr_eq(self.cell, other.cell)
            && std::ptr::fn_addr_eq(self.ink, other.ink)
            && (std::ptr::eq(self.words, other.words) || self.words == other.words)
            && self.figures == other.figures
            && self.text == other.text
            && self.row_h.to_bits() == other.row_h.to_bits()
            && self.alerts == other.alerts
    }
}

impl<S: State, R: Send + 'static> Widget for SlotRow<S, R> {
    type Body = SlotRowBody<S, R>;

    fn spec(&self) -> MountSpec {
        // Reserve for 3 marks (tint, stale edge, pivot edge) plus optional
        // alert fill and every column's figures/text, constant across states
        // (MT-D3 §3.11).
        let quads = 3 * Part::RowMark.cap() + u32::from(self.alerts);
        let max_word: u32 = self
            .words
            .iter()
            .map(|w| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "static words are short labels"
                )]
                {
                    w.len() as u32
                }
            })
            .max()
            .unwrap_or(0);
        let glyphs: u32 = self
            .cols
            .iter()
            .map(|c| u32::from(c.chars).max(24).max(max_word))
            .sum();
        let mut flags = NodeFlags::POINTER;
        if self.alerts {
            flags |= NodeFlags::WAKES;
        }
        MountSpec {
            flags,
            reserve: RecordReserve::NONE
                .records(KindId::Quad, quads)
                .glyph_run(glyphs),
            ..MountSpec::new(kinds::SLOT_ROW).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> SlotRowBody<S, R> {
        SlotRowBody {
            tracks: StdCell::new(TrackCache::EMPTY),
            last_level: Level::Live,
            _marker: PhantomData,
        }
    }
}

/// Painted body of a single mounted table slot.
///
/// `Measure` computes fixed column tracks once per width/style without ever
/// reading any row cell, `slots[i]`, or `count`. `Paint` reads `slots[i]`,
/// `row(key)`, and `ink`, calling `cell` unless [`Level::Blank`], with zero
/// heap allocations on ticks. It does not read the slot's
/// [`crate::SlotLook`]: no look bit is drawn on a row yet, so a selection
/// repaints no slot.
pub struct SlotRowBody<S, R> {
    tracks: StdCell<TrackCache>,
    last_level: Level,
    _marker: PhantomData<fn(&S, &R)>,
}

impl<S, R> SlotRowBody<S, R> {
    /// The [`Level`] painted on this slot's most recent `Paint` (for tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub const fn last_level(&self) -> Level {
        self.last_level
    }
}

impl<S: State, R: Send + 'static> Body for SlotRowBody<S, R> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let props = rd.widget::<SlotRow<S, R>>();
        let tracks = compute_tracks(
            cx,
            props.cols,
            props.figures,
            props.text,
            LineFit::row(props.row_h),
        );
        self.tracks.set(tracks);
        cx.constraints()
            .constrain(Size::new(tracks.total_width, props.row_h))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let props = rd.widget::<SlotRow<S, R>>();
        let look = props.look;
        let state = rd.state(props.source.table.state());
        let table = props.source.table.get(state);
        let slot_idx = usize::from(props.slot);
        let slot = *rd.local(&table.slots_slice()[slot_idx]);

        let size = cx.size();
        let anchor_y = 0.5 * size.height;
        let tracks = self.tracks.get_mut();
        let stale_paint = look.paint(role_token(Role::StaleInk));
        let muted_paint = look.paint(role_token(Role::MutedInk));
        let overflow_paint = look.paint(role_token(Role::OverflowInk));

        let key = slot.keys[0];
        if key == NO_KEY {
            self.last_level = Level::Live;
            if slot.head != Cell::Empty
                && let Some(track) = tracks.as_slice().first()
            {
                paint_cell(
                    cx,
                    look,
                    slot.head,
                    Level::Live,
                    track,
                    anchor_y,
                    props.words,
                    props.figures,
                    props.text,
                    muted_paint,
                    stale_paint,
                    overflow_paint,
                );
            }
            return;
        }

        let row = rd.local((props.source.row)(state, key));
        let row_ink = (props.ink)(rd, state, row);
        self.last_level = row_ink.level;
        debug_assert!(
            props.alerts || row_ink.alert_until.is_none(),
            "ink returned alert_until on a table built without .alerts(true)"
        );

        // Stale row leading edge mark: read RowMark(Warning) only while Stale
        // so live/plain rows read zero recipes (MT-D3 §3.8, §3.11).
        if row_ink.level == Level::Stale {
            let recipe = look.recipe(rd, Part::RowMark, Finish::Warning);
            let mark_w = recipe.layout.min.width;
            if mark_w > 0.0 {
                let _ = paint_part(
                    cx,
                    look,
                    PartDraw::new(recipe, WidgetState::Idle, [0.0, 0.0, mark_w, size.height]),
                );
            }
        }

        let has_head = slot.head != Cell::Empty;
        for (idx, track) in tracks.as_slice().iter().enumerate() {
            let (cell, cell_level) = if idx == 0 && has_head {
                // Head cell comes from structure, never from the row; kept on Blank.
                let head_level = if row_ink.level == Level::Blank {
                    Level::Live
                } else {
                    row_ink.level
                };
                (slot.head, head_level)
            } else if row_ink.level == Level::Blank {
                // Blank: draw "—" in every row-sourced column without calling `cell`.
                (Cell::Dash, Level::Blank)
            } else {
                ((props.cell)(row, track.id), row_ink.level)
            };

            paint_cell(
                cx,
                look,
                cell,
                cell_level,
                track,
                anchor_y,
                props.words,
                props.figures,
                props.text,
                muted_paint,
                stale_paint,
                overflow_paint,
            );
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "hot paint leaf; keeps all pre-resolved paints in registers"
)]
#[inline]
fn paint_cell(
    cx: &mut PaintCx<'_>,
    look: kui_widgets::Look,
    cell: Cell,
    level: Level,
    track: &crate::tracks::ColTrack,
    anchor_y: f32,
    words: &[&str],
    figures: StyleId,
    text: StyleId,
    muted_paint: kui_records::Paint,
    stale_paint: kui_records::Paint,
    overflow_paint: kui_records::Paint,
) {
    let align = Align2::new(track.align, Align::Center);
    let at = [track.anchor_x, anchor_y];

    let ink_for = |tone: kui_widgets::Tone| match level {
        Level::Live => look.paint(tone.ink()),
        Level::Muted => muted_paint,
        Level::Stale | Level::Blank => stale_paint,
    };

    match cell {
        Cell::Num(num, tone) => {
            let buf = num.format();
            if buf.is_empty() {
                return;
            }
            let paint = ink_for(tone);
            let fits = buf.len() <= usize::from(track.chars)
                && cx.text_str_in_slot(at, buf.as_str(), figures, track.inner_w, align, paint);
            if !fits {
                let mark = mark_text(track.chars);
                if !mark.is_empty() {
                    cx.text_str_unbounded(at, mark, figures, align, overflow_paint);
                }
            }
        }
        Cell::Word(word_idx, tone) => {
            if let Some(&word) = words.get(usize::from(word_idx))
                && !word.is_empty()
            {
                cx.text_str_within(at, word, text, track.inner_w, align, ink_for(tone));
            }
        }
        Cell::Text(inline, tone) => {
            let s = inline.as_str();
            if !s.is_empty() {
                cx.text_str_within(at, s, text, track.inner_w, align, ink_for(tone));
            }
        }
        Cell::Dash => {
            cx.text_str_within(at, DASH, text, track.inner_w, align, stale_paint);
        }
        Cell::Empty => {}
    }
}
