//! Fixed-height [`Readout`] well widget backed by [`Part::Readout`] with
//! `State::Refused` as a Paint fact (`RD §1.6–§1.7`, `MT-D6 §2, §4, §7`).
//!
//! - Reserves a head line plus `N` uniform fixed-height rows at mount so a
//!   ticket review or inline confirm panel never jumps height regardless of
//!   row content (`0` Build, `0` Measure, `0` Place on live value, tone,
//!   blocker, finish, or refusal updates).
//! - A blocker (`.blocker_of(...)`) takes row 1 (slot `0`) in `Paint` when
//!   non-empty, suppressing row 1's normal values without resizing the readout.
//! - Rows support single text, caption + figure pairs, dual values (caption +
//!   figure + change), or caption + right-aligned [`Chip`] outcome badges.
//! - `.refused(src, flash)` reuses [`crate::exec::refuse`] and
//!   [`crate::exec::Timed`]: `Paint` draws `Part::Readout` in
//!   [`State::Refused`] (in its own finish) while
//!   `sample_time < refused_at + flash` and schedules
//!   `repaint_at(refused_at + flash)` (`1` Paint on, `1` Paint off; works
//!   under [`crate::MotionMode::Off`] and all shipped/probe feels).

mod sources;

use std::cell::Cell;
use std::marker::PhantomData;
use std::time::Duration;

use kui_core::layout::{Align2, Constraints, Size};
use kui_core::node::{MountSpec, NodeFlags, NodeId, RecordReserve, SegmentSpec};
use kui_core::numeric::{MAX_NUM_BYTES, Num, NumBuf};
use kui_core::phase::{Body, BuildCx, MeasureCx, Memo, PaintCx, PlaceCx, Rd, lane};
use kui_text::StyleId;

use crate::chip::{Chip, ChipSource, ToneSource};
use crate::exec::{InstantSource, RefusedSource, Timed};
use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::label::{
    DEFAULT_DYNAMIC_RESERVE, LabelCell, LabelLens, LabelSlot, LabelSource, LabelValue,
};
use crate::look::WidgetProps;
use crate::non_negative;
use crate::segmented::zeros_num;
use crate::text::Text;
use crate::theme::{Token, Tone};
use crate::ui::{Lay, Ui};
use crate::widget::Widget;

pub use sources::{
    BlockerCell, BlockerSource, BlockerValue, FinishCell, FinishSource, HeadSpec, ReadoutHeadSpec,
    RowCons, RowList, RowText, RowTextSpec,
};

/// Maximum fixed rows reserved by a [`Readout`].
pub const MAX_READOUT_ROWS: usize = 16;

/// Vertical gap between the head line and the first fixed row.
const HEAD_GAP: f32 = 6.0;

/// Vertical gap between adjacent fixed rows.
const ROW_GAP: f32 = 4.0;

/// Horizontal gap between the primary figure and the secondary change value
/// inside a dual-value row.
const VALUE_GAP: f32 = 8.0;

/// Default column width (in tabular digits) reserved between `figure` and
/// `change` when a dual-value row has no explicit `.change_chars(...)`.
const DEFAULT_CHANGE_CHARS: u8 = 8;

/// Overflow mark (`####`, truncated for narrow slots) as a [`Num`], matching
/// [`crate::Label`].
fn mark_num(chars: u8) -> Num {
    let text = match chars {
        1 => "#",
        2 => "##",
        3 => "###",
        _ => "####",
    };
    let buf = NumBuf::from_ascii(text.as_bytes()).expect("ASCII mark fits MAX_NUM_BYTES");
    Num::from_buf(buf)
}

/// Clamp a fixed-slot character count to [`MAX_NUM_BYTES`].
const fn clamp_chars(chars: u8) -> u8 {
    #[expect(clippy::cast_possible_truncation, reason = "MAX_NUM_BYTES is 48")]
    if chars as usize > MAX_NUM_BYTES {
        MAX_NUM_BYTES as u8
    } else {
        chars
    }
}

/// Internal trait implemented by text rows and chip rows so [`RowCons`] can
/// mount heterogeneous rows with zero heap allocations on `Build`.
#[doc(hidden)]
pub trait RowMount: Clone + PartialEq + Send + 'static {
    /// Mount this row at `slot` under `ui`, carrying `blocker` on slot `0`.
    fn mount_row<Blk: BlockerSource, BlkT: ToneSource>(
        &self,
        ui: &mut Ui<'_>,
        slot: usize,
        default_style: StyleId,
        blocker: Blk,
        blocker_tone: BlkT,
        blocker_reserve: u32,
    );
}

/// One row inside a [`Readout`]: empty placeholder, single text, caption +
/// figure pair, dual values (`caption + figure + change`), or caption +
/// right-aligned [`Chip`] outcome badge.
///
/// All text and tone cells are read strictly in `Paint` (`0` Build, `0`
/// Measure, `0` Place on live updates); row height is fixed at mount.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadoutRow<Cap = (), Fig = (), Chg = (), CapT = Tone, FigT = Tone, ChgT = Tone> {
    caption: Cap,
    figure: Fig,
    change: Chg,
    caption_tone: CapT,
    figure_tone: FigT,
    change_tone: ChgT,
    /// Optional per-row style override (`None` uses the readout's `row_style`).
    pub style: Option<StyleId>,
    /// Fixed tabular slot count for `figure` (`0` draws unbounded without `####`).
    pub figure_chars: u8,
    /// Fixed tabular slot count for `change` (`0` draws unbounded without `####`).
    pub change_chars: u8,
    /// Optional explicit glyph reserve override (`0` uses sum of slot defaults).
    pub reserve_glyphs: u32,
}

impl ReadoutRow {
    /// An empty placeholder row that still occupies its reserved fixed height
    /// (ideal as row 1 when reserving a dedicated blocker line).
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            caption: (),
            figure: (),
            change: (),
            caption_tone: Tone::Muted,
            figure_tone: Tone::Plain,
            change_tone: Tone::Muted,
            style: None,
            figure_chars: 0,
            change_chars: 0,
            reserve_glyphs: 0,
        }
    }

    /// A single left-aligned static text row.
    #[must_use]
    pub fn text(text: impl Into<Text>) -> ReadoutRow<RowText<Text>> {
        let source = text.into();
        let default_reserve = u32::try_from(source.len()).unwrap_or(u32::MAX);
        ReadoutRow {
            caption: RowText {
                source,
                default_reserve,
            },
            figure: (),
            change: (),
            caption_tone: Tone::Plain,
            figure_tone: Tone::Plain,
            change_tone: Tone::Muted,
            style: None,
            figure_chars: 0,
            change_chars: 0,
            reserve_glyphs: 0,
        }
    }

    /// A single left-aligned cell-backed text row (`Lens` / `LensAt` over
    /// `Local`, `Latest`, `Shared`, or `Memo`).
    #[must_use]
    pub const fn text_of<L: LabelLens + Clone>(source: L) -> ReadoutRow<RowText<L>> {
        ReadoutRow {
            caption: RowText {
                source,
                default_reserve: L::Cell::DEFAULT_RESERVE,
            },
            figure: (),
            change: (),
            caption_tone: Tone::Plain,
            figure_tone: Tone::Plain,
            change_tone: Tone::Muted,
            style: None,
            figure_chars: 0,
            change_chars: 0,
            reserve_glyphs: 0,
        }
    }

    /// A single left-aligned memo-backed text row.
    #[must_use]
    pub const fn text_memo<T: LabelValue>(memo: Memo<T>) -> ReadoutRow<RowText<Memo<T>>> {
        ReadoutRow {
            caption: RowText {
                source: memo,
                default_reserve: T::DEFAULT_RESERVE,
            },
            figure: (),
            change: (),
            caption_tone: Tone::Plain,
            figure_tone: Tone::Plain,
            change_tone: Tone::Muted,
            style: None,
            figure_chars: 0,
            change_chars: 0,
            reserve_glyphs: 0,
        }
    }

    /// A caption + figure row with a static `caption` and a cell/memo/text
    /// `figure` (`LabelSource`).
    #[must_use]
    pub fn pair<Fig: LabelSource + Clone>(
        caption: impl Into<Text>,
        figure: Fig,
    ) -> ReadoutRow<RowText<Text>, RowText<Fig>> {
        let cap = caption.into();
        let cap_reserve = u32::try_from(cap.len()).unwrap_or(u32::MAX);
        ReadoutRow {
            caption: RowText {
                source: cap,
                default_reserve: cap_reserve,
            },
            figure: RowText {
                source: figure,
                default_reserve: DEFAULT_DYNAMIC_RESERVE,
            },
            change: (),
            caption_tone: Tone::Muted,
            figure_tone: Tone::Plain,
            change_tone: Tone::Muted,
            style: None,
            figure_chars: 0,
            change_chars: 0,
            reserve_glyphs: 0,
        }
    }

    /// A caption + figure row where both `caption` and `figure` are reactive
    /// [`LabelSource`]s.
    #[must_use]
    pub const fn pair_of<Cap: LabelSource + Clone, Fig: LabelSource + Clone>(
        caption: Cap,
        figure: Fig,
    ) -> ReadoutRow<RowText<Cap>, RowText<Fig>> {
        ReadoutRow {
            caption: RowText {
                source: caption,
                default_reserve: DEFAULT_DYNAMIC_RESERVE,
            },
            figure: RowText {
                source: figure,
                default_reserve: DEFAULT_DYNAMIC_RESERVE,
            },
            change: (),
            caption_tone: Tone::Muted,
            figure_tone: Tone::Plain,
            change_tone: Tone::Muted,
            style: None,
            figure_chars: 0,
            change_chars: 0,
            reserve_glyphs: 0,
        }
    }

    /// A dual-value row (`caption` left, `figure` + `change` right) with a
    /// static `caption` and reactive or static `figure` and `change`.
    #[must_use]
    pub fn values<Fig: LabelSource + Clone, Chg: LabelSource + Clone>(
        caption: impl Into<Text>,
        figure: Fig,
        change: Chg,
    ) -> ReadoutRow<RowText<Text>, RowText<Fig>, RowText<Chg>> {
        let cap = caption.into();
        let cap_reserve = u32::try_from(cap.len()).unwrap_or(u32::MAX);
        ReadoutRow {
            caption: RowText {
                source: cap,
                default_reserve: cap_reserve,
            },
            figure: RowText {
                source: figure,
                default_reserve: DEFAULT_DYNAMIC_RESERVE,
            },
            change: RowText {
                source: change,
                default_reserve: DEFAULT_DYNAMIC_RESERVE,
            },
            caption_tone: Tone::Muted,
            figure_tone: Tone::Plain,
            change_tone: Tone::Muted,
            style: None,
            figure_chars: 0,
            change_chars: 0,
            reserve_glyphs: 0,
        }
    }

    /// A dual-value row where `caption`, `figure`, and `change` are all
    /// [`LabelSource`]s.
    #[must_use]
    pub const fn values_of<
        Cap: LabelSource + Clone,
        Fig: LabelSource + Clone,
        Chg: LabelSource + Clone,
    >(
        caption: Cap,
        figure: Fig,
        change: Chg,
    ) -> ReadoutRow<RowText<Cap>, RowText<Fig>, RowText<Chg>> {
        ReadoutRow {
            caption: RowText {
                source: caption,
                default_reserve: DEFAULT_DYNAMIC_RESERVE,
            },
            figure: RowText {
                source: figure,
                default_reserve: DEFAULT_DYNAMIC_RESERVE,
            },
            change: RowText {
                source: change,
                default_reserve: DEFAULT_DYNAMIC_RESERVE,
            },
            caption_tone: Tone::Muted,
            figure_tone: Tone::Plain,
            change_tone: Tone::Muted,
            style: None,
            figure_chars: 0,
            change_chars: 0,
            reserve_glyphs: 0,
        }
    }

    /// A caption + right-aligned [`Chip`] outcome row (e.g. `Sending →
    /// Accepted / Rejected`, `RD:683`).
    #[must_use]
    pub fn chip<Src: ChipSource>(
        caption: impl Into<Text>,
        chip: Chip<Src>,
    ) -> ReadoutChipRow<RowText<Text>, Tone, Src> {
        let cap = caption.into();
        let cap_reserve = u32::try_from(cap.len()).unwrap_or(u32::MAX);
        ReadoutChipRow {
            caption: RowText {
                source: cap,
                default_reserve: cap_reserve,
            },
            caption_tone: Tone::Muted,
            chip,
            style: None,
            reserve_glyphs: 0,
        }
    }

    /// A reactive-caption + right-aligned [`Chip`] outcome row.
    #[must_use]
    pub const fn chip_of<Cap: LabelSource + Clone, Src: ChipSource>(
        caption: Cap,
        chip: Chip<Src>,
    ) -> ReadoutChipRow<RowText<Cap>, Tone, Src> {
        ReadoutChipRow {
            caption: RowText {
                source: caption,
                default_reserve: DEFAULT_DYNAMIC_RESERVE,
            },
            caption_tone: Tone::Muted,
            chip,
            style: None,
            reserve_glyphs: 0,
        }
    }
}

impl<Cap, Fig, Chg, CapT, FigT, ChgT> ReadoutRow<Cap, Fig, Chg, CapT, FigT, ChgT> {
    /// Set the semantic [`ToneSource`] for the row's caption (read in `Paint`).
    #[must_use]
    pub fn caption_tone<T: ToneSource>(self, tone: T) -> ReadoutRow<Cap, Fig, Chg, T, FigT, ChgT> {
        ReadoutRow {
            caption: self.caption,
            figure: self.figure,
            change: self.change,
            caption_tone: tone,
            figure_tone: self.figure_tone,
            change_tone: self.change_tone,
            style: self.style,
            figure_chars: self.figure_chars,
            change_chars: self.change_chars,
            reserve_glyphs: self.reserve_glyphs,
        }
    }

    /// Set the semantic [`ToneSource`] for the row's primary figure (read in
    /// `Paint`).
    #[must_use]
    pub fn figure_tone<T: ToneSource>(self, tone: T) -> ReadoutRow<Cap, Fig, Chg, CapT, T, ChgT> {
        ReadoutRow {
            caption: self.caption,
            figure: self.figure,
            change: self.change,
            caption_tone: self.caption_tone,
            figure_tone: tone,
            change_tone: self.change_tone,
            style: self.style,
            figure_chars: self.figure_chars,
            change_chars: self.change_chars,
            reserve_glyphs: self.reserve_glyphs,
        }
    }

    /// Set the semantic [`ToneSource`] for the row's secondary change value
    /// (read in `Paint`).
    #[must_use]
    pub fn change_tone<T: ToneSource>(self, tone: T) -> ReadoutRow<Cap, Fig, Chg, CapT, FigT, T> {
        ReadoutRow {
            caption: self.caption,
            figure: self.figure,
            change: self.change,
            caption_tone: self.caption_tone,
            figure_tone: self.figure_tone,
            change_tone: tone,
            style: self.style,
            figure_chars: self.figure_chars,
            change_chars: self.change_chars,
            reserve_glyphs: self.reserve_glyphs,
        }
    }

    /// Reserve a fixed tabular slot of `chars` characters for `figure` (draws
    /// `####` on overflow, never ellipsizes).
    #[must_use]
    pub const fn figure_chars(mut self, chars: u8) -> Self {
        self.figure_chars = clamp_chars(chars);
        self
    }

    /// Reserve a fixed tabular slot of `chars` characters for `change` (draws
    /// `####` on overflow, never ellipsizes).
    #[must_use]
    pub const fn change_chars(mut self, chars: u8) -> Self {
        self.change_chars = clamp_chars(chars);
        self
    }

    /// Override the row's text style (defaults to the enclosing [`Readout`]'s
    /// `row_style`).
    #[must_use]
    pub const fn style(mut self, style: StyleId) -> Self {
        self.style = Some(style);
        self
    }

    /// Override the row's segment glyph reserve (`RecordReserve::glyph_run`).
    #[must_use]
    pub const fn reserve(mut self, glyphs: u32) -> Self {
        self.reserve_glyphs = glyphs;
        self
    }
}

impl<
    Cap: RowTextSpec,
    Fig: RowTextSpec,
    Chg: RowTextSpec,
    CapT: ToneSource,
    FigT: ToneSource,
    ChgT: ToneSource,
> RowMount for ReadoutRow<Cap, Fig, Chg, CapT, FigT, ChgT>
{
    fn mount_row<Blk: BlockerSource, BlkT: ToneSource>(
        &self,
        ui: &mut Ui<'_>,
        slot: usize,
        default_style: StyleId,
        blocker: Blk,
        blocker_tone: BlkT,
        blocker_reserve: u32,
    ) {
        ui.add(
            ReadoutRowNode {
                row: self.clone(),
                default_style,
                blocker,
                blocker_tone,
                blocker_reserve,
            }
            .key(0x5244_5257_0000_0000_u64 | (slot as u64)),
        );
    }
}

/// A [`Readout`] row combining a left-aligned caption with a right-aligned
/// [`Chip`] status badge (`ReadoutRow::chip` / `ReadoutRow::chip_of`).
#[derive(Debug, Clone, PartialEq)]
pub struct ReadoutChipRow<Cap, CapT, Src> {
    caption: Cap,
    caption_tone: CapT,
    chip: Chip<Src>,
    /// Optional per-row caption style override (`None` uses the readout's
    /// `row_style`).
    pub style: Option<StyleId>,
    /// Optional caption glyph reserve override (`0` uses the caption default).
    pub reserve_glyphs: u32,
}

impl<Cap, CapT, Src> ReadoutChipRow<Cap, CapT, Src> {
    /// Set the semantic [`ToneSource`] for the row's caption (read in `Paint`).
    #[must_use]
    pub fn caption_tone<T: ToneSource>(self, tone: T) -> ReadoutChipRow<Cap, T, Src> {
        ReadoutChipRow {
            caption: self.caption,
            caption_tone: tone,
            chip: self.chip,
            style: self.style,
            reserve_glyphs: self.reserve_glyphs,
        }
    }

    /// Override the row caption's text style.
    #[must_use]
    pub const fn style(mut self, style: StyleId) -> Self {
        self.style = Some(style);
        self
    }

    /// Override the row caption's glyph reserve.
    #[must_use]
    pub const fn reserve(mut self, glyphs: u32) -> Self {
        self.reserve_glyphs = glyphs;
        self
    }
}

impl<Cap: RowTextSpec, CapT: ToneSource, Src: ChipSource> RowMount
    for ReadoutChipRow<Cap, CapT, Src>
{
    fn mount_row<Blk: BlockerSource, BlkT: ToneSource>(
        &self,
        ui: &mut Ui<'_>,
        slot: usize,
        default_style: StyleId,
        blocker: Blk,
        blocker_tone: BlkT,
        blocker_reserve: u32,
    ) {
        ui.add(
            ReadoutChipRowNode {
                row: self.clone(),
                default_style,
                blocker,
                blocker_tone,
                blocker_reserve,
            }
            .key(0x5244_4352_0000_0000_u64 | (slot as u64)),
        );
    }
}

/// A fixed-height readout well widget drawn through [`Part::Readout`].
///
/// Reserves a head line plus `fixed_rows` uniform rows at mount so a ticket
/// review or inline confirm panel never jumps height across content updates,
/// blocker activation on row 1, finish changes, or refusal flashes.
///
/// ```
/// use kui_text::{DeclaredStyles, TextStyle};
/// use kui_widgets::{Finish, Readout, ReadoutRow};
///
/// let mut styles = DeclaredStyles::new();
/// let head = styles.declare(&TextStyle::default().font_size(14.0));
/// let body = styles.declare(&TextStyle::default().font_size(12.0));
/// let r = Readout::new(3, body)
///     .head("ORDER REVIEW", head)
///     .positive()
///     .row(ReadoutRow::empty());
/// assert_eq!(r.fixed_rows, 3);
/// assert_eq!(r.finish, Finish::Positive);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Readout<Fin = Finish, Ref = (), Head = (), Blk = (), BlkT = Tone, Rows = ()> {
    /// Side finish (`Finish::Neutral`, `Finish::Positive`, `Finish::Negative`,
    /// or a reactive [`FinishSource`] read in `Paint` only).
    pub finish: Fin,
    /// Refusal timestamp + flash duration (`()` or [`Timed<Src>`]), read in
    /// `Paint` only (`State::Refused` + `repaint_at(refused_at + flash)`).
    refused: Ref,
    head: Head,
    blocker: Blk,
    blocker_tone: BlkT,
    blocker_reserve: u32,
    rows: Rows,
    /// Number of fixed rows reserved at mount (clamped to [`MAX_READOUT_ROWS`]).
    pub fixed_rows: u8,
    /// Default text style for all readout rows.
    pub row_style: StyleId,
    /// Optional explicit outer width in logical points (`0.0` fills finite
    /// parent width).
    pub width: f32,
    /// Optional minimum uniform row height in logical points (`0.0` uses the
    /// measured line / chip height).
    pub row_height: f32,
}

impl Readout {
    /// A readout well reserving `rows` fixed rows at mount using `row_style`.
    ///
    /// Fills any finite parent width by default; inside an unconstrained
    /// (`max.width == f32::INFINITY`) parent, call [`Self::width`] or use
    /// fixed-slot / chip rows because `Readout` never reads live text cells
    /// during `Measure`.
    #[must_use]
    pub const fn new(rows: u8, row_style: StyleId) -> Self {
        #[expect(clippy::cast_possible_truncation, reason = "MAX_READOUT_ROWS is 16")]
        let clamped = if rows as usize > MAX_READOUT_ROWS {
            MAX_READOUT_ROWS as u8
        } else {
            rows
        };
        Self {
            finish: Finish::Neutral,
            refused: (),
            head: (),
            blocker: (),
            blocker_tone: Tone::Negative,
            blocker_reserve: 0,
            rows: (),
            fixed_rows: clamped,
            row_style,
            width: 0.0,
            row_height: 0.0,
        }
    }
}

impl<Fin, Ref, Head, Blk, BlkT, Rows> Readout<Fin, Ref, Head, Blk, BlkT, Rows> {
    /// Set a static or reactive [`FinishSource`] (`Finish`, `Tone`, or a cell
    /// lens read in `Paint` only).
    #[must_use]
    pub fn finish_of<F: FinishSource>(self, finish: F) -> Readout<F, Ref, Head, Blk, BlkT, Rows> {
        Readout {
            finish,
            refused: self.refused,
            head: self.head,
            blocker: self.blocker,
            blocker_tone: self.blocker_tone,
            blocker_reserve: self.blocker_reserve,
            rows: self.rows,
            fixed_rows: self.fixed_rows,
            row_style: self.row_style,
            width: self.width,
            row_height: self.row_height,
        }
    }

    /// Set a static [`Finish`] for the readout well's side edge.
    #[must_use]
    pub fn finish(self, finish: Finish) -> Readout<Finish, Ref, Head, Blk, BlkT, Rows> {
        self.finish_of(finish)
    }

    /// Use the neutral readout well (`Finish::Neutral`).
    #[must_use]
    pub fn neutral(self) -> Readout<Finish, Ref, Head, Blk, BlkT, Rows> {
        self.finish(Finish::Neutral)
    }

    /// Use the positive / buy side edge (`Finish::Positive`).
    #[must_use]
    pub fn positive(self) -> Readout<Finish, Ref, Head, Blk, BlkT, Rows> {
        self.finish(Finish::Positive)
    }

    /// Use the negative / sell side edge (`Finish::Negative`).
    #[must_use]
    pub fn negative(self) -> Readout<Finish, Ref, Head, Blk, BlkT, Rows> {
        self.finish(Finish::Negative)
    }

    /// Bind a refusal timestamp source (shared with [`crate::ExecPad::refused`]
    /// and [`crate::exec::refuse`]) and app-configured `flash` duration.
    ///
    /// While `sample_time < refused_at + flash`, `Paint` draws `Part::Readout`
    /// in [`State::Refused`] (in its own finish) and schedules
    /// `repaint_at(refused_at + flash)` (`1` Paint on, `1` Paint off, `0`
    /// Build/Measure/Place, works under [`crate::MotionMode::Off`]).
    #[must_use]
    pub fn refused<Src: InstantSource>(
        self,
        source: Src,
        flash: Duration,
    ) -> Readout<Fin, Timed<Src>, Head, Blk, BlkT, Rows> {
        Readout {
            finish: self.finish,
            refused: Timed::new(source, flash),
            head: self.head,
            blocker: self.blocker,
            blocker_tone: self.blocker_tone,
            blocker_reserve: self.blocker_reserve,
            rows: self.rows,
            fixed_rows: self.fixed_rows,
            row_style: self.row_style,
            width: self.width,
            row_height: self.row_height,
        }
    }

    /// Set a static head line rendered above the fixed rows in `style`.
    #[must_use]
    pub fn head(
        self,
        text: impl Into<Text>,
        style: StyleId,
    ) -> Readout<Fin, Ref, HeadSpec<Text, Tone>, Blk, BlkT, Rows> {
        let source = text.into();
        let reserve_glyphs = u32::try_from(source.len()).unwrap_or(u32::MAX);
        Readout {
            finish: self.finish,
            refused: self.refused,
            head: HeadSpec {
                source,
                style,
                tone: Tone::Plain,
                reserve_glyphs,
            },
            blocker: self.blocker,
            blocker_tone: self.blocker_tone,
            blocker_reserve: self.blocker_reserve,
            rows: self.rows,
            fixed_rows: self.fixed_rows,
            row_style: self.row_style,
            width: self.width,
            row_height: self.row_height,
        }
    }

    /// Set a reactive cell-backed head line (`Lens`/`LensAt` over `Local`,
    /// `Latest`, `Shared`, or `Memo`), read strictly in `Paint`.
    #[must_use]
    pub fn head_of<L: LabelLens + Clone>(
        self,
        source: L,
        style: StyleId,
    ) -> Readout<Fin, Ref, HeadSpec<L, Tone>, Blk, BlkT, Rows> {
        Readout {
            finish: self.finish,
            refused: self.refused,
            head: HeadSpec {
                source,
                style,
                tone: Tone::Plain,
                reserve_glyphs: L::Cell::DEFAULT_RESERVE,
            },
            blocker: self.blocker,
            blocker_tone: self.blocker_tone,
            blocker_reserve: self.blocker_reserve,
            rows: self.rows,
            fixed_rows: self.fixed_rows,
            row_style: self.row_style,
            width: self.width,
            row_height: self.row_height,
        }
    }

    /// Set a memo-backed head line, read strictly in `Paint`.
    #[must_use]
    pub fn head_memo<T: LabelValue>(
        self,
        memo: Memo<T>,
        style: StyleId,
    ) -> Readout<Fin, Ref, HeadSpec<Memo<T>, Tone>, Blk, BlkT, Rows> {
        Readout {
            finish: self.finish,
            refused: self.refused,
            head: HeadSpec {
                source: memo,
                style,
                tone: Tone::Plain,
                reserve_glyphs: T::DEFAULT_RESERVE,
            },
            blocker: self.blocker,
            blocker_tone: self.blocker_tone,
            blocker_reserve: self.blocker_reserve,
            rows: self.rows,
            fixed_rows: self.fixed_rows,
            row_style: self.row_style,
            width: self.width,
            row_height: self.row_height,
        }
    }

    /// Bind a static blocker message to row 1 (empty string = inactive).
    #[must_use]
    pub fn blocker(self, text: impl Into<Text>) -> Readout<Fin, Ref, Head, Text, BlkT, Rows> {
        Readout {
            finish: self.finish,
            refused: self.refused,
            head: self.head,
            blocker: text.into(),
            blocker_tone: self.blocker_tone,
            blocker_reserve: self.blocker_reserve,
            rows: self.rows,
            fixed_rows: self.fixed_rows,
            row_style: self.row_style,
            width: self.width,
            row_height: self.row_height,
        }
    }

    /// Bind a reactive blocker source to row 1 (`Lens`/`LensAt` over `Local`
    /// or `Shared` of `InlineText<N>`, `String`, `Text`, or `Option<...>`).
    ///
    /// Read strictly in `Paint` (`0` Build/Measure/Place): when non-empty,
    /// replaces row 1's normal content without changing height.
    #[must_use]
    pub fn blocker_of<B: BlockerSource>(
        self,
        blocker: B,
    ) -> Readout<Fin, Ref, Head, B, BlkT, Rows> {
        Readout {
            finish: self.finish,
            refused: self.refused,
            head: self.head,
            blocker,
            blocker_tone: self.blocker_tone,
            blocker_reserve: self.blocker_reserve,
            rows: self.rows,
            fixed_rows: self.fixed_rows,
            row_style: self.row_style,
            width: self.width,
            row_height: self.row_height,
        }
    }

    /// Set the semantic [`ToneSource`] for the row-1 blocker ink (default
    /// [`Tone::Negative`]).
    #[must_use]
    pub fn blocker_tone<T: ToneSource>(self, tone: T) -> Readout<Fin, Ref, Head, Blk, T, Rows> {
        Readout {
            finish: self.finish,
            refused: self.refused,
            head: self.head,
            blocker: self.blocker,
            blocker_tone: tone,
            blocker_reserve: self.blocker_reserve,
            rows: self.rows,
            fixed_rows: self.fixed_rows,
            row_style: self.row_style,
            width: self.width,
            row_height: self.row_height,
        }
    }

    /// Override the glyph reserve for the row-1 blocker text.
    #[must_use]
    pub const fn blocker_reserve(mut self, glyphs: u32) -> Self {
        self.blocker_reserve = glyphs;
        self
    }

    /// Append a row (`ReadoutRow` or `ReadoutChipRow`) to the readout.
    #[must_use]
    pub fn row<R: RowMount>(self, row: R) -> Readout<Fin, Ref, Head, Blk, BlkT, RowCons<Rows, R>>
    where
        Rows: RowList,
    {
        Readout {
            finish: self.finish,
            refused: self.refused,
            head: self.head,
            blocker: self.blocker,
            blocker_tone: self.blocker_tone,
            blocker_reserve: self.blocker_reserve,
            rows: RowCons {
                prev: self.rows,
                row,
            },
            fixed_rows: self.fixed_rows,
            row_style: self.row_style,
            width: self.width,
            row_height: self.row_height,
        }
    }

    /// Pin an explicit outer width in logical points (`0.0` fills finite
    /// parent width; set a positive width when placing a text-only readout
    /// inside an unconstrained parent).
    #[must_use]
    pub const fn width(mut self, width: f32) -> Self {
        self.width = non_negative(width);
        self
    }

    /// Set a minimum uniform row height in logical points (`0.0` uses the
    /// style's line height / chip height).
    #[must_use]
    pub const fn row_height(mut self, height: f32) -> Self {
        self.row_height = non_negative(height);
        self
    }
}

impl<Fin, Ref, Src, T, Blk, BlkT, Rows> Readout<Fin, Ref, HeadSpec<Src, T>, Blk, BlkT, Rows> {
    /// Set the semantic [`ToneSource`] for the head line (default
    /// [`Tone::Plain`], read in `Paint`).
    #[must_use]
    pub fn head_tone<NT: ToneSource>(
        self,
        tone: NT,
    ) -> Readout<Fin, Ref, HeadSpec<Src, NT>, Blk, BlkT, Rows> {
        Readout {
            finish: self.finish,
            refused: self.refused,
            head: HeadSpec {
                source: self.head.source,
                style: self.head.style,
                tone,
                reserve_glyphs: self.head.reserve_glyphs,
            },
            blocker: self.blocker,
            blocker_tone: self.blocker_tone,
            blocker_reserve: self.blocker_reserve,
            rows: self.rows,
            fixed_rows: self.fixed_rows,
            row_style: self.row_style,
            width: self.width,
            row_height: self.row_height,
        }
    }

    /// Override the head line's segment glyph reserve.
    #[must_use]
    pub const fn head_reserve(mut self, glyphs: u32) -> Self {
        self.head.reserve_glyphs = glyphs;
        self
    }
}

impl<
    Fin: FinishSource,
    Ref: RefusedSource,
    Head: ReadoutHeadSpec,
    Blk: BlockerSource,
    BlkT: ToneSource,
    Rows: RowList,
> Widget for Readout<Fin, Ref, Head, Blk, BlkT, Rows>
{
    type Body = ReadoutBody<Fin, Ref, Head, Blk, BlkT, Rows>;

    fn spec(&self) -> MountSpec {
        let chassis = Part::Readout.chassis();
        MountSpec {
            flags: NodeFlags::WAKES,
            reserve: chassis.reserve,
            rows: chassis.rows,
            ..MountSpec::new(kinds::READOUT).segment(chassis.segment)
        }
    }

    fn make() -> ReadoutBody<Fin, Ref, Head, Blk, BlkT, Rows> {
        ReadoutBody(PhantomData)
    }
}

type ReadoutMarker<Fin, Ref, Head, Blk, BlkT, Rows> =
    PhantomData<fn() -> (Fin, Ref, Head, Blk, BlkT, Rows)>;

/// [`Readout`]'s zero-sized body.
///
/// Reconciles the head and fixed row children in Build, reserves exact fixed
/// height in Measure/Place without interior mutation, and paints
/// [`Part::Readout`] (including [`State::Refused`]) in Paint.
pub struct ReadoutBody<Fin = Finish, Ref = (), Head = (), Blk = (), BlkT = Tone, Rows = ()>(
    ReadoutMarker<Fin, Ref, Head, Blk, BlkT, Rows>,
);

impl<
    Fin: FinishSource,
    Ref: RefusedSource,
    Head: ReadoutHeadSpec,
    Blk: BlockerSource,
    BlkT: ToneSource,
    Rows: RowList,
> Body for ReadoutBody<Fin, Ref, Head, Blk, BlkT, Rows>
{
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let readout = rd.widget::<Readout<Fin, Ref, Head, Blk, BlkT, Rows>>();
        let look = readout.look;
        let mut ui = Ui::new(cx.kids(), rd, look);
        readout.head.build_head(&mut ui);
        if Rows::LEN > 0 {
            readout.rows.build_rows(
                &mut ui,
                readout.row_style,
                &readout.blocker,
                readout.blocker_tone,
                readout.blocker_reserve,
                0,
            );
        } else if Blk::HAS_BLOCKER && readout.fixed_rows > 0 {
            ReadoutRow::empty().mount_row(
                &mut ui,
                0,
                readout.row_style,
                readout.blocker.clone(),
                readout.blocker_tone,
                readout.blocker_reserve,
            );
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let readout = rd.widget::<Readout<Fin, Ref, Head, Blk, BlkT, Rows>>();
        let layout = readout.look.layout(rd, Part::Readout);
        let insets = layout.insets;
        let c = cx.constraints();

        let mut children: [Option<NodeId>; MAX_READOUT_ROWS + 1] = [None; MAX_READOUT_ROWS + 1];
        let mut child_count = 0usize;
        let mut cur = cx.first_child();
        while let Some(child) = cur {
            if child_count < children.len() {
                children[child_count] = Some(child);
                child_count += 1;
            }
            cur = cx.next_sibling(child);
        }

        let head_child = if Head::HAS_HEAD { children[0] } else { None };
        let row_children = if head_child.is_some() {
            &children[1..child_count]
        } else {
            &children[..child_count]
        };

        let base_row_h = cx.numeric(zeros_num(1), readout.row_style).size.height;

        let outer_w_budget = if readout.width > 0.0 {
            c.constrain(Size::new(readout.width, 0.0)).width
        } else if c.max.width.is_finite() {
            c.max.width.max(c.min.width)
        } else {
            f32::INFINITY
        };
        let inner_w_budget = if outer_w_budget.is_finite() {
            (outer_w_budget - insets.left - insets.right).max(0.0)
        } else {
            f32::INFINITY
        };

        let probe_constraints = Constraints::loose(Size::new(inner_w_budget, f32::INFINITY));
        let mut head_h = 0.0_f32;
        let mut max_child_w = 0.0_f32;
        if let Some(hc) = head_child {
            let sz = cx.size_of(hc, probe_constraints);
            head_h = sz.height;
            max_child_w = max_child_w.max(sz.width);
        }

        let mut max_row_h = base_row_h.max(readout.row_height);
        for &rc in row_children.iter().flatten() {
            let sz = cx.size_of(rc, probe_constraints);
            max_row_h = max_row_h.max(sz.height);
            max_child_w = max_child_w.max(sz.width);
        }

        let outer_w = if outer_w_budget.is_finite() {
            outer_w_budget.max(layout.min.width)
        } else {
            (max_child_w + insets.left + insets.right).max(layout.min.width)
        };
        let committed_outer_w = c.constrain(Size::new(outer_w, 0.0)).width;
        let inner_w = (committed_outer_w - insets.left - insets.right).max(0.0);

        // Commit every child at exact tight dimensions so `Place` reads
        // committed child sizes directly with zero interior mutation.
        if let Some(hc) = head_child {
            let _ = cx.measure(hc, Constraints::tight(Size::new(inner_w, head_h)));
        }
        for &rc in row_children.iter().flatten() {
            let _ = cx.measure(rc, Constraints::tight(Size::new(inner_w, max_row_h)));
        }

        let total_rows = usize::from(readout.fixed_rows)
            .max(row_children.len())
            .min(MAX_READOUT_ROWS);
        let head_part = if head_child.is_some() {
            head_h + if total_rows > 0 { HEAD_GAP } else { 0.0 }
        } else {
            0.0
        };
        let rows_part = if total_rows > 0 {
            #[expect(clippy::cast_precision_loss, reason = "total_rows <= 16")]
            let n = total_rows as f32;
            max_row_h * n + ROW_GAP * (n - 1.0)
        } else {
            0.0
        };
        let raw_h = (insets.top + head_part + rows_part + insets.bottom).max(layout.min.height);
        c.constrain(Size::new(committed_outer_w, raw_h))
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let readout = rd.widget::<Readout<Fin, Ref, Head, Blk, BlkT, Rows>>();
        let insets = readout.look.layout(rd, Part::Readout).insets;
        let mut y = insets.top;
        let mut idx = 0usize;
        let mut cur = cx.first_child();
        while let Some(child) = cur {
            let h = cx.child_size(child).height;
            cx.place(child, insets.left, y);
            if idx == 0 && Head::HAS_HEAD {
                y += h + HEAD_GAP;
            } else {
                y += h + ROW_GAP;
            }
            idx += 1;
            cur = cx.next_sibling(child);
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let readout = rd.widget::<Readout<Fin, Ref, Head, Blk, BlkT, Rows>>();
        let look = readout.look;
        let finish = readout.finish.read_finish(rd);
        let refused = readout.refused.read_refused(rd, cx);
        let state = if refused { State::Refused } else { State::Idle };
        let recipe = look.recipe(rd, Part::Readout, finish);
        let _ink = paint_part(
            cx,
            look,
            PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]),
        );
    }
}

/// Internal head-line widget mounted as child 0 of [`Readout`] when configured.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ReadoutHeadNode<Src, T> {
    pub(crate) head: HeadSpec<Src, T>,
}

impl<Src: LabelSource + Clone, T: ToneSource> Widget for ReadoutHeadNode<Src, T> {
    type Body = ReadoutHeadBody<Src, T>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE.glyph_run(self.head.reserve_glyphs),
            ..MountSpec::new(kinds::READOUT_HEAD).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> ReadoutHeadBody<Src, T> {
        ReadoutHeadBody(PhantomData)
    }
}

/// Body for [`Readout`]'s fixed-height head line: reserves one line height at
/// mount (never reading live head cells in `Measure`) and paints in `Paint`.
pub struct ReadoutHeadBody<Src, T>(PhantomData<fn() -> (Src, T)>);

impl<Src: LabelSource + Clone, T: ToneSource> Body for ReadoutHeadBody<Src, T> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let node = rd.widget::<ReadoutHeadNode<Src, T>>();
        // Fixed 1-line height from the style alone: never reads live head cell.
        let line = cx.numeric(zeros_num(1), node.head.style);
        let size = cx.constraints().constrain(Size::new(0.0, line.size.height));
        if let Some(b) = line.first_baseline {
            let cy = 0.5 * (size.height - line.size.height);
            cx.set_baseline((cy + b).max(0.0));
        }
        size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let node = rd.widget::<ReadoutHeadNode<Src, T>>();
        let look = node.look;
        look.assert_themed();
        let ink = node.head.tone.read_tone(rd).ink();
        if ink == Token::Clear {
            return;
        }
        node.head.source.paint_source(
            rd,
            cx,
            [0.0, 0.5 * size.height],
            node.head.style,
            Align2::LEFT_CENTER,
            look.paint(ink),
            LabelSlot::NONE,
        );
    }
}

/// Internal fixed-height text row node mounted by [`Readout`].
#[derive(Clone, PartialEq)]
struct ReadoutRowNode<Cap, Fig, Chg, CapT, FigT, ChgT, Blk, BlkT> {
    row: ReadoutRow<Cap, Fig, Chg, CapT, FigT, ChgT>,
    default_style: StyleId,
    blocker: Blk,
    blocker_tone: BlkT,
    blocker_reserve: u32,
}

impl<
    Cap: RowTextSpec,
    Fig: RowTextSpec,
    Chg: RowTextSpec,
    CapT: ToneSource,
    FigT: ToneSource,
    ChgT: ToneSource,
    Blk: BlockerSource,
    BlkT: ToneSource,
> Widget for ReadoutRowNode<Cap, Fig, Chg, CapT, FigT, ChgT, Blk, BlkT>
{
    type Body = ReadoutRowBody<Cap, Fig, Chg, CapT, FigT, ChgT, Blk, BlkT>;

    fn spec(&self) -> MountSpec {
        let content_glyphs = if self.row.reserve_glyphs > 0 {
            self.row.reserve_glyphs
        } else {
            let cap_g = self.row.caption.default_reserve();
            let fig_g = if self.row.figure_chars > 0 {
                u32::from(self.row.figure_chars)
            } else {
                self.row.figure.default_reserve()
            };
            let chg_g = if self.row.change_chars > 0 {
                u32::from(self.row.change_chars)
            } else {
                self.row.change.default_reserve()
            };
            cap_g.saturating_add(fig_g).saturating_add(chg_g)
        };
        let blk_g = if self.blocker_reserve > 0 {
            self.blocker_reserve
        } else {
            self.blocker.reserve_glyphs()
        };
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE.glyph_run(content_glyphs.max(blk_g)),
            ..MountSpec::new(kinds::READOUT_ROW).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> ReadoutRowBody<Cap, Fig, Chg, CapT, FigT, ChgT, Blk, BlkT> {
        ReadoutRowBody {
            marker: PhantomData,
            figure_slot_w: Cell::new(0.0),
            change_slot_w: Cell::new(0.0),
        }
    }
}

type ReadoutRowMarker<Cap, Fig, Chg, CapT, FigT, ChgT, Blk, BlkT> =
    PhantomData<fn() -> (Cap, Fig, Chg, CapT, FigT, ChgT, Blk, BlkT)>;

/// Body for a fixed-height text [`ReadoutRow`].
///
/// Measures only style line height and fixed tabular column widths in `Measure`
/// (never reading live row cells) and paints caption, figure, change, or row-1
/// blocker in `Paint`.
pub struct ReadoutRowBody<Cap, Fig, Chg, CapT, FigT, ChgT, Blk, BlkT> {
    marker: ReadoutRowMarker<Cap, Fig, Chg, CapT, FigT, ChgT, Blk, BlkT>,
    /// Unbounded reserved width for `figure_chars` (independent of constraints).
    figure_slot_w: Cell<f32>,
    /// Unbounded reserved width for the right-hand `change` column.
    change_slot_w: Cell<f32>,
}

impl<
    Cap: RowTextSpec,
    Fig: RowTextSpec,
    Chg: RowTextSpec,
    CapT: ToneSource,
    FigT: ToneSource,
    ChgT: ToneSource,
    Blk: BlockerSource,
    BlkT: ToneSource,
> Body for ReadoutRowBody<Cap, Fig, Chg, CapT, FigT, ChgT, Blk, BlkT>
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let node = rd.widget::<ReadoutRowNode<Cap, Fig, Chg, CapT, FigT, ChgT, Blk, BlkT>>();
        let style = node.row.style.unwrap_or(node.default_style);
        // Measure strictly from fixed style/slot metrics — NEVER reading live
        // caption, figure, change, or blocker cells.
        let line = cx.numeric(zeros_num(1), style);
        let mut natural_w = 0.0_f32;
        if Fig::PRESENT && node.row.figure_chars > 0 {
            let tpl = cx.numeric(zeros_num(node.row.figure_chars), style);
            let mark = cx.numeric(mark_num(node.row.figure_chars), style);
            let w = tpl.size.width.max(mark.size.width);
            self.figure_slot_w.set(w);
            natural_w += w;
        } else {
            self.figure_slot_w.set(0.0);
        }
        if Chg::PRESENT {
            let w = if node.row.change_chars > 0 {
                let tpl = cx.numeric(zeros_num(node.row.change_chars), style);
                let mark = cx.numeric(mark_num(node.row.change_chars), style);
                tpl.size.width.max(mark.size.width)
            } else {
                cx.numeric(zeros_num(DEFAULT_CHANGE_CHARS), style)
                    .size
                    .width
            };
            self.change_slot_w.set(w);
            if Fig::PRESENT {
                natural_w += VALUE_GAP;
            }
            natural_w += w;
        } else {
            self.change_slot_w.set(0.0);
        }
        let size = cx
            .constraints()
            .constrain(Size::new(natural_w, line.size.height));
        if let Some(b) = line.first_baseline {
            let cy = 0.5 * (size.height - line.size.height);
            cx.set_baseline((cy + b).max(0.0));
        }
        size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let node = rd.widget::<ReadoutRowNode<Cap, Fig, Chg, CapT, FigT, ChgT, Blk, BlkT>>();
        let look = node.look;
        look.assert_themed();
        let style = node.row.style.unwrap_or(node.default_style);
        let center_y = 0.5 * size.height;

        if Blk::HAS_BLOCKER {
            let b_ink = node.blocker_tone.read_tone(rd).ink();
            if node.blocker.paint_blocker(
                rd,
                cx,
                [0.0, center_y],
                style,
                size.width,
                look.paint(b_ink),
            ) {
                return;
            }
        }

        if Cap::PRESENT {
            let cap_ink = node.row.caption_tone.read_tone(rd).ink();
            if cap_ink != Token::Clear {
                node.row.caption.paint_row_text(
                    rd,
                    cx,
                    [0.0, center_y],
                    style,
                    Align2::LEFT_CENTER,
                    look.paint(cap_ink),
                    LabelSlot::NONE,
                );
            }
        }

        let mark_paint = look.paint(Tone::Warning.ink());
        if Chg::PRESENT {
            let chg_ink = node.row.change_tone.read_tone(rd).ink();
            if chg_ink != Token::Clear {
                let slot = if node.row.change_chars > 0 {
                    LabelSlot {
                        chars: node.row.change_chars,
                        mark: mark_paint,
                        room: self.change_slot_w.get(),
                    }
                } else {
                    LabelSlot::NONE
                };
                node.row.change.paint_row_text(
                    rd,
                    cx,
                    [size.width, center_y],
                    style,
                    Align2::RIGHT_CENTER,
                    look.paint(chg_ink),
                    slot,
                );
            }
        }

        if Fig::PRESENT {
            let fig_ink = node.row.figure_tone.read_tone(rd).ink();
            if fig_ink != Token::Clear {
                let fig_right = if Chg::PRESENT {
                    (size.width - self.change_slot_w.get() - VALUE_GAP).max(0.0)
                } else {
                    size.width
                };
                let slot = if node.row.figure_chars > 0 {
                    LabelSlot {
                        chars: node.row.figure_chars,
                        mark: mark_paint,
                        room: self.figure_slot_w.get(),
                    }
                } else {
                    LabelSlot::NONE
                };
                node.row.figure.paint_row_text(
                    rd,
                    cx,
                    [fig_right, center_y],
                    style,
                    Align2::RIGHT_CENTER,
                    look.paint(fig_ink),
                    slot,
                );
            }
        }
    }
}

/// Internal fixed-height chip row node mounted by [`Readout`].
#[derive(Clone, PartialEq)]
struct ReadoutChipRowNode<Cap, CapT, Src, Blk, BlkT> {
    row: ReadoutChipRow<Cap, CapT, Src>,
    default_style: StyleId,
    blocker: Blk,
    blocker_tone: BlkT,
    blocker_reserve: u32,
}

impl<Cap: RowTextSpec, CapT: ToneSource, Src: ChipSource, Blk: BlockerSource, BlkT: ToneSource>
    Widget for ReadoutChipRowNode<Cap, CapT, Src, Blk, BlkT>
{
    type Body = ReadoutChipRowBody<Cap, CapT, Src, Blk, BlkT>;

    fn spec(&self) -> MountSpec {
        let cap_g = if self.row.reserve_glyphs > 0 {
            self.row.reserve_glyphs
        } else {
            self.row.caption.default_reserve()
        };
        let blk_g = if self.blocker_reserve > 0 {
            self.blocker_reserve
        } else {
            self.blocker.reserve_glyphs()
        };
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE.glyph_run(cap_g.max(blk_g)),
            ..MountSpec::new(kinds::READOUT_CHIP_ROW).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> ReadoutChipRowBody<Cap, CapT, Src, Blk, BlkT> {
        ReadoutChipRowBody(PhantomData)
    }
}

type ReadoutChipRowMarker<Cap, CapT, Src, Blk, BlkT> =
    PhantomData<fn() -> (Cap, CapT, Src, Blk, BlkT)>;

/// Body for a fixed-height [`ReadoutChipRow`].
///
/// Mounts a right-aligned [`Chip`] child (suppressed on row 1 while a blocker
/// is active) beside a left-aligned caption.
pub struct ReadoutChipRowBody<Cap, CapT, Src, Blk, BlkT>(
    ReadoutChipRowMarker<Cap, CapT, Src, Blk, BlkT>,
);

impl<Cap: RowTextSpec, CapT: ToneSource, Src: ChipSource, Blk: BlockerSource, BlkT: ToneSource> Body
    for ReadoutChipRowBody<Cap, CapT, Src, Blk, BlkT>
{
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let node = rd.widget::<ReadoutChipRowNode<Cap, CapT, Src, Blk, BlkT>>();
        let mut ui = Ui::new(cx.kids(), rd, node.look);
        if Blk::HAS_BLOCKER {
            ui.add(
                GatedChipNode {
                    chip: node.row.chip,
                    blocker: node.blocker.clone(),
                }
                .key(0x52_44_47_43_u64),
            );
        } else {
            ui.add(node.row.chip.key(0x52_44_43_48_u64));
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let node = rd.widget::<ReadoutChipRowNode<Cap, CapT, Src, Blk, BlkT>>();
        let style = node.row.style.unwrap_or(node.default_style);
        let line_h = cx.numeric(zeros_num(1), style).size.height;
        let c = cx.constraints();
        let chip_sz = if let Some(child) = cx.first_child() {
            cx.measure(
                child,
                Constraints::loose(Size::new(c.max.width, f32::INFINITY)),
            )
        } else {
            Size::ZERO
        };
        c.constrain(Size::new(chip_sz.width, line_h.max(chip_sz.height)))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let size = cx.size();
        if let Some(child) = cx.first_child() {
            let chip_sz = cx.child_size(child);
            let x = (size.width - chip_sz.width).max(0.0);
            let y = (0.5 * (size.height - chip_sz.height)).max(0.0);
            cx.place(child, x, y);
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let node = rd.widget::<ReadoutChipRowNode<Cap, CapT, Src, Blk, BlkT>>();
        let look = node.look;
        look.assert_themed();
        let style = node.row.style.unwrap_or(node.default_style);
        let center_y = 0.5 * size.height;

        if Blk::HAS_BLOCKER {
            let b_ink = node.blocker_tone.read_tone(rd).ink();
            if node.blocker.paint_blocker(
                rd,
                cx,
                [0.0, center_y],
                style,
                size.width,
                look.paint(b_ink),
            ) {
                return;
            }
        }

        if Cap::PRESENT {
            let cap_ink = node.row.caption_tone.read_tone(rd).ink();
            if cap_ink != Token::Clear {
                node.row.caption.paint_row_text(
                    rd,
                    cx,
                    [0.0, center_y],
                    style,
                    Align2::LEFT_CENTER,
                    look.paint(cap_ink),
                    LabelSlot::NONE,
                );
            }
        }
    }
}

/// Blocker-gated wrapper around [`Chip`] mounted only on row 1 when a
/// [`ReadoutChipRow`] shares slot 0 with a [`BlockerSource`]: hides the chip
/// in `Paint` while the blocker is active (`0` Build/Measure/Place).
#[derive(Clone, PartialEq)]
struct GatedChipNode<Src, Blk> {
    chip: Chip<Src>,
    blocker: Blk,
}

impl<Src: ChipSource, Blk: BlockerSource> Widget for GatedChipNode<Src, Blk> {
    type Body = GatedChipBody<Src, Blk>;

    fn spec(&self) -> MountSpec {
        self.chip.spec()
    }

    fn make() -> GatedChipBody<Src, Blk> {
        GatedChipBody {
            inner: Chip::<Src>::make(),
            blocker: PhantomData,
        }
    }
}

struct GatedChipBody<Src, Blk> {
    inner: crate::chip::ChipBody<Src>,
    blocker: PhantomData<fn() -> Blk>,
}

impl<Src: ChipSource, Blk: BlockerSource> Body for GatedChipBody<Src, Blk> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let node = rd.widget::<GatedChipNode<Src, Blk>>();
        // Measure identically to `Chip` without reading `blocker`.
        self.inner.measure_chip(&node.chip, node.look, rd, cx)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let node = rd.widget::<GatedChipNode<Src, Blk>>();
        if node.blocker.is_active(rd) {
            return;
        }
        self.inner.paint_chip(&node.chip, node.look, rd, cx);
    }
}
