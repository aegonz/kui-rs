//! Action bay ([`ActionBay`]), action pads ([`ActionPad`]), press-and-hold
//! state ([`Hold`], [`Holds`], [`HoldRecognizer`]), and refusal/staging helpers.
//!
//! [`ActionBay`] renders a raised bay cushion
//! ([`dashboard::ACTION_BAY`](crate::dashboard::ACTION_BAY)) holding one or
//! more equal-width [`ActionPad`] controls
//! ([`dashboard::ACTION_PAD`](crate::dashboard::ACTION_PAD), positioned with
//! [`Corners::run`](crate::feel::Corners::run) and trailing [`Layer::Seam`](crate::feel::Layer::Seam),
//! and flush [`Part::SEGMENT_RING`] focus rings):
//!
//! - **Live updates in Paint only:** the live value (`line2_of` + `fixed_chars`),
//!   staged (`State::Selected`), blocked (`State::Blocked`), refused
//!   (`State::Refused`), and hold progress (`Hold { since, ms }`) cells are
//!   read exclusively in `Paint`, so live ticks and state flips run `0` Build,
//!   `0` Measure, `0` Place, and `0` allocations.
//! - **Keys off by default:** [`ActionPad`] defaults to `.keys(false)` so a
//!   focused pad ignores `Enter` and `Space` while remaining focusable (drawing
//!   flush [`Part::SEGMENT_RING`]) and responsive to pointer/accessible presses.
//! - **Blocked presses reach handlers:** `.blocked(...)` draws
//!   [`State::Blocked`] while keeping the pad enabled so presses still fire
//!   `on_press` (a click also raises [`Cue::Blocked`](crate::Cue::Blocked); a
//!   completed hold raises no cue).
//! - **Hold progress (not an animation):** drawn from `Hold { since, ms }` and
//!   [`PaintCx::sample_time`] via [`PaintCx::repaint_next_frame`] strictly while
//!   `sample_time < since + ms`, using the recipe's [`State::Pressed`] face and
//!   masked corners inside the seam-shrunk box as one extra reserved quad
//!   (`with_extra_quads(1)`), so Reduce Motion (`MotionMode::Off`) never snaps
//!   it full and full-width fills leave the trailing seam visible.
//! - **Refused look as a Paint fact:** `.refused(cell, flash)` draws
//!   [`State::Refused`] in the pad's own finish while
//!   `sample_time < refused_at + flash` and schedules a wake via
//!   [`PaintCx::repaint_at`] for `refused_at + flash`, working under every feel
//!   and under `MotionMode::Off`.
//! - **Narrow-tier stacking:** when the bay narrows below its horizontal fit
//!   (or [`ActionBay::stack_below`]), pads stack vertically into [`Axis::Column`]
//!   and re-mask their corners and seams via [`PlaceCx::update`] with `0`
//!   deferred writes and `incremental == fresh` parity.

mod hold;
mod sources;

use std::cell::Cell;
use std::marker::PhantomData;
use std::time::Duration;

use kui_core::cells::Local;
use kui_core::input::{CursorIcon, Event, Handled};
use kui_core::layout::{Align2, Axis, Constraints, Size, device_px, snap};
use kui_core::node::{MountSpec, NodeFlags, NodeId};
use kui_core::numeric::MAX_NUM_BYTES;
use kui_core::phase::{
    Body, BuildCx, CursorCx, EventCx, MeasureCx, Memo, PaintCx, PlaceCx, PropsCx, Rd, StateCx,
    StateId, lane,
};
use kui_core::time::FrameInstant;
use kui_text::StyleId;

use crate::button::Interaction;
use crate::chassis::{self, ChassisMotion};
use crate::control::{chrome_px, control_cursor, press_dy};
use crate::dashboard;
use crate::feel::{
    Finish, Layout, Part, PartDraw, Position, Recipe, State, paint_part, paint_part_styled,
};
use crate::fx::{EffectSet, FxOverride};
use crate::kinds;
use crate::label::{LabelCell, LabelLens, LabelSlot, LabelSource, LabelValue};
use crate::look::{Look, Mute, Themed, WidgetInput, WidgetProps};
use crate::segmented::{BoolSource, HINT_GAP, Hint, InlineList, zeros_num};
use crate::text::Text;
use crate::theme::Token;
use crate::ui::{Lay, Ui};
use crate::widget::Widget;

pub use hold::{
    Hold, HoldBind, HoldCell, HoldOrigin, HoldOutcome, HoldRecognizer, HoldSource, HoldSpec,
    HoldStep, Holds,
};
pub(crate) use hold::{drive_hold_event, paint_hold_fill, sample_hold_progress};
pub use sources::{
    ActionBayStore, HintRow, InstantCell, InstantSource, OnPress, PadHints, RefusedSource,
    StagedSource, Timed, refuse,
};

/// Maximum number of pads supported in a single [`ActionBay`].
pub const MAX_ACTION_PADS: usize = 8;

/// Vertical spacing in logical points between line 1 and line 2 inside an
/// [`ActionPad`].
const LINE_GAP: f32 = 2.0;

/// Base child key for [`ActionPad`] children inside [`ActionBayBody`].
const PAD_KEY_BASE: u64 = 1;

/// Base child key for line-2 [`Hint`] children inside [`ActionPadBody`].
const HINT_KEY_BASE: u64 = 100;

/// Per-pad layout facts written by [`ActionBayBody`]'s `Place` and read by that
/// pad's `Paint`.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PadSlot {
    pub(crate) position: Position,
    pub(crate) axis: Axis,
    pub(crate) short: bool,
}

impl Default for PadSlot {
    fn default() -> Self {
        Self {
            position: Position::Only,
            axis: Axis::Row,
            short: false,
        }
    }
}

kui_core::state! {
    /// Window-scoped per-pad layout cells for one [`ActionBay`].
    ///
    /// Written by [`ActionBayBody`]'s `Place` via [`PlaceCx::update`] and read by
    /// each pad's `Paint` in the same frame (`0` deferred writes), so a
    /// narrow-tier `Row <-> Column` flip re-masks both pads' corners and seams
    /// with `incremental == fresh` parity.
    pub struct ActionBayState {
        pub(crate) slots: [Local<PadSlot>; MAX_ACTION_PADS],
    }
}

impl ActionBayState {
    /// Create a fresh [`ActionBayState`] inside any [`StateCx`].
    #[must_use]
    pub fn new<S: Send + 'static>(cx: &mut StateCx<'_, S>) -> Self {
        Self {
            slots: std::array::from_fn(|_| cx.local(PadSlot::default())),
        }
    }
}

/// Visual recipe [`State`] resolved for an [`ActionPad`].
///
/// Precedence: `Disabled > Refused > Blocked > Selected (staged) > interaction`.
/// Because `Refused` outranks `Blocked`, a refused press on a blocked pad
/// draws [`State::Refused`] for `flash` (guaranteed distinct from
/// [`State::Blocked`] in every finish by [`crate::Feel::fits`]) and returns to
/// [`State::Blocked`] once `flash` elapses.
#[must_use]
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "matches the four orthogonal control facts (enabled, refused, blocked, staged) evaluated in priority order"
)]
pub const fn action_pad_state(
    interaction: Interaction,
    enabled: bool,
    refused: bool,
    blocked: bool,
    staged: bool,
) -> State {
    if !enabled {
        State::Disabled
    } else if refused {
        State::Refused
    } else if blocked {
        State::Blocked
    } else if staged {
        State::Selected
    } else {
        interaction.state(true)
    }
}

mod sealed {
    pub trait Sealed {}
}

/// Optional line-2 text source for [`ActionPad`] (`()` for none, or
/// `PadLine2<Src>` carrying a [`LabelSource`] and [`StyleId`]). Sealed.
pub trait Line2Spec: sealed::Sealed + Clone + PartialEq + Send + 'static {
    /// Whether line 2 carries a label source.
    #[doc(hidden)]
    const HAS_LINE2: bool;

    /// Default glyph reserve for this line-2 source.
    #[doc(hidden)]
    fn default_reserve(&self) -> u32;

    /// Measure line 2's natural size (using `zeros_num(fixed_chars)` when
    /// `fixed_chars > 0` so live value cells are never read in `Measure`).
    #[doc(hidden)]
    fn measure_line2(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        fixed_chars: u8,
    ) -> Size;

    /// Paint line 2 centered at `at` with ink `paint`.
    #[doc(hidden)]
    fn paint_line2(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        paint: kui_records::Paint,
    );
}

impl sealed::Sealed for () {}
impl Line2Spec for () {
    const HAS_LINE2: bool = false;

    #[inline]
    fn default_reserve(&self) -> u32 {
        0
    }

    #[inline]
    fn measure_line2(
        &self,
        _rd: &Rd<'_, lane::Measure>,
        _cx: &mut MeasureCx<'_>,
        _fixed_chars: u8,
    ) -> Size {
        Size::ZERO
    }

    #[inline]
    fn paint_line2(
        &self,
        _rd: &Rd<'_, lane::Paint>,
        _cx: &mut PaintCx<'_>,
        _at: [f32; 2],
        _paint: kui_records::Paint,
    ) {
    }
}

/// Line-2 text source and style bound to an [`ActionPad`].
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadLine2<Src> {
    pub(crate) source: Src,
    pub(crate) style: StyleId,
    pub(crate) default_reserve: u32,
}

impl<Src> sealed::Sealed for PadLine2<Src> {}
impl<Src: LabelSource + Clone> Line2Spec for PadLine2<Src> {
    const HAS_LINE2: bool = true;

    #[inline]
    fn default_reserve(&self) -> u32 {
        self.default_reserve
    }

    fn measure_line2(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        fixed_chars: u8,
    ) -> Size {
        if fixed_chars > 0 {
            cx.numeric(zeros_num(fixed_chars), self.style).size
        } else {
            self.source.measure_source(rd, cx, self.style).size
        }
    }

    fn paint_line2(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        paint: kui_records::Paint,
    ) {
        self.source.paint_source(
            rd,
            cx,
            at,
            self.style,
            Align2::CENTER_CENTER,
            paint,
            LabelSlot::NONE,
        );
    }
}

/// Measured natural extents of one [`ActionPad`] inside an [`ActionBay`].
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default)]
pub struct PadExtents {
    pub(crate) full_w: f32,
    pub(crate) short_w: f32,
    pub(crate) height: f32,
}

/// Action pad descriptor added to an [`ActionBay`] via [`ActionBay::pad`].
///
/// Its parts are the dashboard catalog's: register
/// [`dashboard::CATALOG`](crate::dashboard::CATALOG) with the window
/// (`kui::App::catalog`, or [`crate::Theme::install_with`]).
///
/// Defaults to `.keys(false)` (`Enter` and `Space` ignored when focused, while
/// staying focusable so Tab draws flush [`Part::SEGMENT_RING`] and pointer or
/// accessible presses fire `on_press`).
#[derive(Debug, Clone, PartialEq)]
pub struct ActionPad<L2 = (), Stg = (), Blk = (), Hld = (), Ref = (), Act = (), Hnt = ()> {
    /// Pad finish (`Positive`, `Negative`, `Warning`, or `Neutral`).
    pub finish: Finish,
    /// Optional primary label drawn on line 1 (never ellipsized).
    pub line1: Option<(Text, StyleId)>,
    /// Optional abbreviated line-1 label used when narrow widths cannot fit the
    /// full line-1 label without clipping.
    pub short: Option<Text>,
    line2: L2,
    /// Fixed tabular character reservation for line 2 (`0` measures live text).
    pub fixed_chars: u8,
    /// Explicit glyph reserve for line 2 (`0` uses source default / `fixed_chars`).
    pub line2_reserve_glyphs: u32,
    staged: Stg,
    blocked: Blk,
    hold: Hld,
    refused: Ref,
    /// Action fired on press (or hold completion when `.hold_ms` > 0).
    pub on_press: Act,
    hints: Hnt,
    /// Whether the pad takes input (`true` by default).
    pub enabled: bool,
    /// Whether bare Enter/Space activate this pad when focused (`false` by
    /// default). Gates key events only.
    pub keys: bool,
    fx: FxOverride,
}

impl ActionPad {
    /// A neutral, enabled action pad with `.keys(false)`.
    #[must_use]
    pub const fn new(finish: Finish) -> Self {
        Self {
            finish,
            line1: None,
            short: None,
            line2: (),
            fixed_chars: 0,
            line2_reserve_glyphs: 0,
            staged: (),
            blocked: (),
            hold: (),
            refused: (),
            on_press: (),
            hints: (),
            enabled: true,
            keys: false,
            fx: FxOverride::Theme,
        }
    }

    /// An action pad in [`Finish::Positive`] with `.keys(false)`.
    #[must_use]
    pub const fn positive() -> Self {
        Self::new(Finish::Positive)
    }

    /// An action pad in [`Finish::Negative`] with `.keys(false)`.
    #[must_use]
    pub const fn negative() -> Self {
        Self::new(Finish::Negative)
    }

    /// An action pad in [`Finish::Warning`] with `.keys(false)`.
    #[must_use]
    pub const fn warning() -> Self {
        Self::new(Finish::Warning)
    }
}

impl<L2, Stg, Blk, Hld, Ref, Act, Hnt> ActionPad<L2, Stg, Blk, Hld, Ref, Act, Hnt>
where
    L2: Line2Spec,
    Stg: StagedSource,
    Blk: BoolSource,
    Hld: HoldSpec,
    Ref: RefusedSource,
    Act: OnPress,
    Hnt: PadHints,
{
    /// Set the pad's [`Finish`].
    #[must_use]
    pub const fn finish(mut self, finish: Finish) -> Self {
        self.finish = finish;
        self
    }

    /// Set line 1's static label and style (never ellipsized).
    #[must_use]
    pub fn line1(mut self, text: impl Into<Text>, style: StyleId) -> Self {
        self.line1 = Some((text.into(), style));
        self
    }

    /// Set the abbreviated line-1 label used when narrow widths cannot fit the
    /// full line-1 label.
    #[must_use]
    pub fn short(mut self, text: impl Into<Text>) -> Self {
        self.short = Some(text.into());
        self
    }

    /// Set line 2 to a static label in `style`.
    #[must_use]
    pub fn line2(
        self,
        text: impl Into<Text>,
        style: StyleId,
    ) -> ActionPad<PadLine2<Text>, Stg, Blk, Hld, Ref, Act, Hnt> {
        let source = text.into();
        let default_reserve = u32::try_from(source.len()).unwrap_or(u32::MAX);
        ActionPad {
            finish: self.finish,
            line1: self.line1,
            short: self.short,
            line2: PadLine2 {
                source,
                style,
                default_reserve,
            },
            fixed_chars: self.fixed_chars,
            line2_reserve_glyphs: self.line2_reserve_glyphs,
            staged: self.staged,
            blocked: self.blocked,
            hold: self.hold,
            refused: self.refused,
            on_press: self.on_press,
            hints: self.hints,
            enabled: self.enabled,
            keys: self.keys,
            fx: self.fx,
        }
    }

    /// Bind line 2 to a reactive cell (`Lens` or `LensAt` over `Local`,
    /// `Latest`, `Shared`, or `Memo`). Combine with [`Self::fixed_chars`] so
    /// live value updates run `0` Measure and repaint only this pad.
    #[must_use]
    pub fn line2_of<L: LabelLens + Clone>(
        self,
        cell: L,
        style: StyleId,
    ) -> ActionPad<PadLine2<L>, Stg, Blk, Hld, Ref, Act, Hnt> {
        ActionPad {
            finish: self.finish,
            line1: self.line1,
            short: self.short,
            line2: PadLine2 {
                source: cell,
                style,
                default_reserve: L::Cell::DEFAULT_RESERVE,
            },
            fixed_chars: self.fixed_chars,
            line2_reserve_glyphs: self.line2_reserve_glyphs,
            staged: self.staged,
            blocked: self.blocked,
            hold: self.hold,
            refused: self.refused,
            on_press: self.on_press,
            hints: self.hints,
            enabled: self.enabled,
            keys: self.keys,
            fx: self.fx,
        }
    }

    /// Bind line 2 to a [`Memo<T>`].
    #[must_use]
    pub fn line2_memo<T: LabelValue>(
        self,
        memo: Memo<T>,
        style: StyleId,
    ) -> ActionPad<PadLine2<Memo<T>>, Stg, Blk, Hld, Ref, Act, Hnt> {
        ActionPad {
            finish: self.finish,
            line1: self.line1,
            short: self.short,
            line2: PadLine2 {
                source: memo,
                style,
                default_reserve: T::DEFAULT_RESERVE,
            },
            fixed_chars: self.fixed_chars,
            line2_reserve_glyphs: self.line2_reserve_glyphs,
            staged: self.staged,
            blocked: self.blocked,
            hold: self.hold,
            refused: self.refused,
            on_press: self.on_press,
            hints: self.hints,
            enabled: self.enabled,
            keys: self.keys,
            fx: self.fx,
        }
    }

    /// Reserve `chars` tabular characters for line 2 at `Measure` so live
    /// line-2 updates run `0` Build, `0` Measure, `0` Place and repaint only
    /// this pad.
    #[must_use]
    pub const fn fixed_chars(mut self, chars: u8) -> Self {
        #[expect(clippy::cast_possible_truncation, reason = "MAX_NUM_BYTES is 48")]
        let chars = if chars as usize > MAX_NUM_BYTES {
            MAX_NUM_BYTES as u8
        } else {
            chars
        };
        self.fixed_chars = chars;
        self
    }

    /// Override line 2's glyph reserve count.
    #[must_use]
    pub const fn reserve_line2(mut self, glyphs: u32) -> Self {
        self.line2_reserve_glyphs = glyphs;
        self
    }

    /// Attach always-visible line-2 [`Hint`] keycap badges drawn through
    /// [`Part::HINT`].
    #[must_use]
    pub fn hints<Source: LabelSource + Clone, Dis: BoolSource>(
        self,
        hints: &[Hint<Source, Dis>],
    ) -> ActionPad<L2, Stg, Blk, Hld, Ref, Act, HintRow<Source, Dis>> {
        ActionPad {
            finish: self.finish,
            line1: self.line1,
            short: self.short,
            line2: self.line2,
            fixed_chars: self.fixed_chars,
            line2_reserve_glyphs: self.line2_reserve_glyphs,
            staged: self.staged,
            blocked: self.blocked,
            hold: self.hold,
            refused: self.refused,
            on_press: self.on_press,
            hints: HintRow {
                list: InlineList::from_slice(hints, MAX_ACTION_PADS),
                staged_only: false,
            },
            enabled: self.enabled,
            keys: self.keys,
            fx: self.fx,
        }
    }

    /// Attach line-2 [`Hint`] keycap badges shown only while this pad is staged
    /// (replacing line-2 value text in `Paint` with `0` Build/Measure/Place).
    #[must_use]
    pub fn staged_hints<Source: LabelSource + Clone, Dis: BoolSource>(
        self,
        hints: &[Hint<Source, Dis>],
    ) -> ActionPad<L2, Stg, Blk, Hld, Ref, Act, HintRow<Source, Dis>> {
        ActionPad {
            finish: self.finish,
            line1: self.line1,
            short: self.short,
            line2: self.line2,
            fixed_chars: self.fixed_chars,
            line2_reserve_glyphs: self.line2_reserve_glyphs,
            staged: self.staged,
            blocked: self.blocked,
            hold: self.hold,
            refused: self.refused,
            on_press: self.on_press,
            hints: HintRow {
                list: InlineList::from_slice(hints, MAX_ACTION_PADS),
                staged_only: true,
            },
            enabled: self.enabled,
            keys: self.keys,
            fx: self.fx,
        }
    }

    /// Draw the [`State::Selected`] staged look from `staged` (`bool`, a `bool`
    /// cell lens, or a [`Timed`] timestamp lens), read in `Paint` only (`0`
    /// Build/Measure/Place).
    #[must_use]
    pub fn staged<S: StagedSource>(self, staged: S) -> ActionPad<L2, S, Blk, Hld, Ref, Act, Hnt> {
        ActionPad {
            finish: self.finish,
            line1: self.line1,
            short: self.short,
            line2: self.line2,
            fixed_chars: self.fixed_chars,
            line2_reserve_glyphs: self.line2_reserve_glyphs,
            staged,
            blocked: self.blocked,
            hold: self.hold,
            refused: self.refused,
            on_press: self.on_press,
            hints: self.hints,
            enabled: self.enabled,
            keys: self.keys,
            fx: self.fx,
        }
    }

    /// Draw the [`State::Selected`] staged look while `sample_time < staged_at + ttl`
    /// using a Paint wake (`0` Build/Measure/Place, no timer writing state).
    #[must_use]
    pub fn staged_for<Src: InstantSource>(
        self,
        staged_at: Src,
        ttl: Duration,
    ) -> ActionPad<L2, Timed<Src>, Blk, Hld, Ref, Act, Hnt> {
        self.staged(Timed::new(staged_at, ttl))
    }

    /// Draw the [`State::Blocked`] interlock look from `blocked` (`bool` or a
    /// `bool` cell lens), read in `Paint` only (`0` Build/Measure/Place).
    ///
    /// Unlike [`Self::enabled`], a blocked pad still takes presses and fires
    /// `on_press`. A click raises [`crate::Cue::Blocked`]; a hold built with
    /// [`Self::hold_ms`] raises no cue when it completes.
    #[must_use]
    pub fn blocked<B: BoolSource>(self, blocked: B) -> ActionPad<L2, Stg, B, Hld, Ref, Act, Hnt> {
        ActionPad {
            finish: self.finish,
            line1: self.line1,
            short: self.short,
            line2: self.line2,
            fixed_chars: self.fixed_chars,
            line2_reserve_glyphs: self.line2_reserve_glyphs,
            staged: self.staged,
            blocked,
            hold: self.hold,
            refused: self.refused,
            on_press: self.on_press,
            hints: self.hints,
            enabled: self.enabled,
            keys: self.keys,
            fx: self.fx,
        }
    }

    /// Bind an external [`Hold`] cell (`Lens`, `LensAt`, or `LensAtMut` over
    /// `Local<Hold>` / `Shared<Hold>`) to draw hold progress in the seam-shrunk
    /// box via `repaint_next_frame()` (not an animation, so Reduce Motion never
    /// snaps it full). Preserves any duration already set via [`Self::hold_ms`].
    #[must_use]
    pub fn hold<Src: HoldSource>(
        self,
        source: Src,
    ) -> ActionPad<L2, Stg, Blk, HoldBind<Src>, Ref, Act, Hnt> {
        let ms = self.hold.duration_ms();
        ActionPad {
            finish: self.finish,
            line1: self.line1,
            short: self.short,
            line2: self.line2,
            fixed_chars: self.fixed_chars,
            line2_reserve_glyphs: self.line2_reserve_glyphs,
            staged: self.staged,
            blocked: self.blocked,
            hold: HoldBind { source, ms },
            refused: self.refused,
            on_press: self.on_press,
            hints: self.hints,
            enabled: self.enabled,
            keys: self.keys,
            fx: self.fx,
        }
    }

    /// Require holding the pointer (or Space/Enter when `.keys(true)`) for `ms`
    /// milliseconds before firing `on_press` once, using the shared
    /// [`HoldRecognizer`]. Blur cancels a live hold. Preserves any cell already
    /// bound via [`Self::hold`].
    ///
    /// The recognizer has no timer of its own: it fires on the first pointer
    /// move, key repeat or kui-core long press (500 ms after the down) that
    /// arrives at or after `since + ms`, or on a release inside the pad after
    /// that time. A still pointer with `ms` other than 500 therefore fires at
    /// 500 ms or on release, not when the fill completes.
    #[must_use]
    pub fn hold_ms(self, ms: u16) -> ActionPad<L2, Stg, Blk, HoldBind<Hld::Source>, Ref, Act, Hnt> {
        let source = self.hold.source();
        ActionPad {
            finish: self.finish,
            line1: self.line1,
            short: self.short,
            line2: self.line2,
            fixed_chars: self.fixed_chars,
            line2_reserve_glyphs: self.line2_reserve_glyphs,
            staged: self.staged,
            blocked: self.blocked,
            hold: HoldBind { source, ms },
            refused: self.refused,
            on_press: self.on_press,
            hints: self.hints,
            enabled: self.enabled,
            keys: self.keys,
            fx: self.fx,
        }
    }

    /// Draw [`State::Refused`] in this pad's own finish while
    /// `sample_time < refused_at + flash` and wake once at `refused_at + flash`
    /// (`0` Build/Measure/Place, works under every feel and `MotionMode::Off`).
    #[must_use]
    pub fn refused<Src: InstantSource>(
        self,
        refused_at: Src,
        flash: Duration,
    ) -> ActionPad<L2, Stg, Blk, Hld, Timed<Src>, Act, Hnt> {
        ActionPad {
            finish: self.finish,
            line1: self.line1,
            short: self.short,
            line2: self.line2,
            fixed_chars: self.fixed_chars,
            line2_reserve_glyphs: self.line2_reserve_glyphs,
            staged: self.staged,
            blocked: self.blocked,
            hold: self.hold,
            refused: Timed::new(refused_at, flash),
            on_press: self.on_press,
            hints: self.hints,
            enabled: self.enabled,
            keys: self.keys,
            fx: self.fx,
        }
    }

    /// Action fired when this pad is activated (`()`, `Action<S, M, ()>`, or
    /// `Action<S, M, FrameInstant>`).
    #[must_use]
    pub fn on_press<A: OnPress>(self, on_press: A) -> ActionPad<L2, Stg, Blk, Hld, Ref, A, Hnt> {
        ActionPad {
            finish: self.finish,
            line1: self.line1,
            short: self.short,
            line2: self.line2,
            fixed_chars: self.fixed_chars,
            line2_reserve_glyphs: self.line2_reserve_glyphs,
            staged: self.staged,
            blocked: self.blocked,
            hold: self.hold,
            refused: self.refused,
            on_press,
            hints: self.hints,
            enabled: self.enabled,
            keys: self.keys,
            fx: self.fx,
        }
    }

    /// Enabled or not (`true` by default).
    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Whether bare Enter/Space activate this pad when focused (`false` by
    /// default). Gates key events only: the pad remains focusable and pointer /
    /// accessible presses still fire `on_press`.
    #[must_use]
    pub const fn keys(mut self, keys: bool) -> Self {
        self.keys = keys;
        self
    }

    /// Replace the theme feel's [`EffectSet`] for this pad instance.
    ///
    /// # Panics
    ///
    /// When any recipe in `set` violates the `WFX1` budgets for [`dashboard::ACTION_PAD`](crate::dashboard::ACTION_PAD).
    #[must_use]
    pub const fn fx(mut self, set: &'static EffectSet) -> Self {
        assert!(
            set.fits_part(dashboard::ACTION_PAD),
            "a per-instance ActionPad EffectSet violates the WFX1 budgets"
        );
        self.fx = FxOverride::Replace(set);
        self
    }

    /// Overlay non-empty cue entries from `set` on top of the theme feel's
    /// [`EffectSet`] for this pad instance.
    ///
    /// # Panics
    ///
    /// When any recipe in `set` violates the `WFX1` budgets for [`dashboard::ACTION_PAD`](crate::dashboard::ACTION_PAD).
    #[must_use]
    pub const fn fx_also(mut self, set: &'static EffectSet) -> Self {
        assert!(
            set.fits_part(dashboard::ACTION_PAD),
            "a per-instance ActionPad EffectSet violates the WFX1 budgets"
        );
        self.fx = FxOverride::Overlay(set);
        self
    }

    /// Measure this pad's natural full/short width and height for `ActionBay`.
    fn measure_extents(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        look: Look,
        pad_layout: &Layout,
    ) -> PadExtents {
        let scale = cx.scale();
        let (full_l1_w, short_l1_w, l1_h) = match self.line1 {
            Some((ref text, style)) => {
                let full = cx.text_within(text.as_str(), style, f32::INFINITY).size;
                let short_w = match self.short {
                    Some(ref s) => cx.text_within(s.as_str(), style, f32::INFINITY).size.width,
                    None => full.width,
                };
                (full.width, short_w, full.height)
            }
            None => (0.0, 0.0, 0.0),
        };

        let value_size = if L2::HAS_LINE2 {
            self.line2.measure_line2(rd, cx, self.fixed_chars)
        } else {
            Size::ZERO
        };

        let hints_size = measure_hint_row(rd, cx, look, &self.hints);
        let has_line2_row = L2::HAS_LINE2 || self.hints.len() > 0;
        let (l2_w, l2_h) = if self.hints.len() > 0 && L2::HAS_LINE2 {
            if self.hints.staged_only() {
                (
                    value_size.width.max(hints_size.width),
                    value_size.height.max(hints_size.height),
                )
            } else {
                (
                    value_size.width + HINT_GAP + hints_size.width,
                    value_size.height.max(hints_size.height),
                )
            }
        } else if L2::HAS_LINE2 {
            (value_size.width, value_size.height)
        } else {
            (hints_size.width, hints_size.height)
        };

        let insets = pad_layout.insets;
        let full_content_w = full_l1_w.max(l2_w);
        let short_content_w = short_l1_w.max(l2_w);
        let full_w = ((device_px(full_content_w, scale) + chrome_px(insets, 0.0, scale)) as f32
            / scale)
            .max(pad_layout.min.width);
        let short_w = ((device_px(short_content_w, scale) + chrome_px(insets, 0.0, scale)) as f32
            / scale)
            .max(pad_layout.min.width);

        let content_h = match (self.line1.is_some(), has_line2_row) {
            (true, true) => l1_h + LINE_GAP + l2_h,
            (true, false) => l1_h,
            (false, true) => l2_h,
            (false, false) => 0.0,
        };
        let height = (content_h + insets.top + insets.bottom).max(pad_layout.min.height);

        PadExtents {
            full_w,
            short_w,
            height,
        }
    }
}

/// Measure the combined width and max height of a pad's line-2 hint row using
/// `Part::HINT`'s layout (reading `zeros_num(fixed_chars)` when set).
fn measure_hint_row<Hnt: PadHints>(
    rd: &Rd<'_, lane::Measure>,
    cx: &mut MeasureCx<'_>,
    look: Look,
    hints: &Hnt,
) -> Size {
    let count = hints.len();
    if count == 0 {
        return Size::ZERO;
    }
    let hint_layout = look.layout(rd, Part::HINT);
    let insets = hint_layout.insets;
    let scale = cx.scale();
    let mut total_w = 0.0_f32;
    let mut max_h = 0.0_f32;
    for i in 0..count {
        if let Some(hint) = hints.get(i) {
            let measured = if hint.fixed_chars == 0 {
                hint.source.measure_source(rd, cx, hint.style)
            } else {
                cx.numeric(zeros_num(hint.fixed_chars), hint.style)
            };
            let w = ((device_px(measured.size.width, scale) + chrome_px(insets, 0.0, scale))
                as f32
                / scale)
                .max(hint_layout.min.width);
            let h = (measured.size.height + insets.top + insets.bottom).max(hint_layout.min.height);
            if i > 0 {
                total_w += HINT_GAP;
            }
            total_w += w;
            max_h = max_h.max(h);
        }
    }
    Size::new(total_w, max_h)
}

/// Type-level heterogeneous list of [`ActionPad`] items inside an [`ActionBay`]
/// (zero heap allocations on Build). Sealed.
pub trait PadList: sealed::Sealed + Clone + PartialEq + Send + 'static {
    /// Number of pads in this list.
    #[doc(hidden)]
    const COUNT: usize;

    /// Reconcile every pad child into `ui` and store its `NodeId` in `nodes`.
    #[doc(hidden)]
    fn reconcile_pads<St: ActionBayStore>(
        &self,
        ui: &mut Ui<'_>,
        store: St,
        nodes: &mut [Option<NodeId>; MAX_ACTION_PADS],
    );

    /// Measure natural extents of every pad into `out[..Self::COUNT]`.
    #[doc(hidden)]
    fn measure_pads(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        look: Look,
        pad_layout: &Layout,
        out: &mut [PadExtents; MAX_ACTION_PADS],
    );
}

impl PadList for () {
    const COUNT: usize = 0;

    #[inline]
    fn reconcile_pads<St: ActionBayStore>(
        &self,
        _ui: &mut Ui<'_>,
        _store: St,
        _nodes: &mut [Option<NodeId>; MAX_ACTION_PADS],
    ) {
    }

    #[inline]
    fn measure_pads(
        &self,
        _rd: &Rd<'_, lane::Measure>,
        _cx: &mut MeasureCx<'_>,
        _look: Look,
        _pad_layout: &Layout,
        _out: &mut [PadExtents; MAX_ACTION_PADS],
    ) {
    }
}

/// Cons-pair node in a type-level [`PadList`] (`Rest` followed by `Tail`).
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq)]
pub struct PadCons<Rest, Tail> {
    pub(crate) rest: Rest,
    pub(crate) tail: Tail,
}

impl<Rest, Tail> sealed::Sealed for PadCons<Rest, Tail> {}

impl<Rest, L2, Stg, Blk, Hld, Ref, Act, Hnt> PadList
    for PadCons<Rest, ActionPad<L2, Stg, Blk, Hld, Ref, Act, Hnt>>
where
    Rest: PadList,
    L2: Line2Spec,
    Stg: StagedSource,
    Blk: BoolSource,
    Hld: HoldSpec,
    Ref: RefusedSource,
    Act: OnPress,
    Hnt: PadHints,
{
    const COUNT: usize = Rest::COUNT + 1;

    fn reconcile_pads<St: ActionBayStore>(
        &self,
        ui: &mut Ui<'_>,
        store: St,
        nodes: &mut [Option<NodeId>; MAX_ACTION_PADS],
    ) {
        self.rest.reconcile_pads(ui, store, nodes);
        let idx = Rest::COUNT;
        if idx < MAX_ACTION_PADS {
            nodes[idx] = ui.add(
                ActionPadNode {
                    store,
                    index: idx,
                    pad: self.tail.clone(),
                }
                .key(PAD_KEY_BASE + idx as u64),
            );
        }
    }

    fn measure_pads(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        look: Look,
        pad_layout: &Layout,
        out: &mut [PadExtents; MAX_ACTION_PADS],
    ) {
        self.rest.measure_pads(rd, cx, look, pad_layout, out);
        let idx = Rest::COUNT;
        if idx < MAX_ACTION_PADS {
            out[idx] = self.tail.measure_extents(rd, cx, look, pad_layout);
        }
    }
}

/// Action bay container
/// ([`dashboard::ACTION_BAY`](crate::dashboard::ACTION_BAY)) arranging
/// equal-width [`ActionPad`]s.
///
/// Lays out pads in a contiguous horizontal row at normal widths, stacking
/// vertically into [`Axis::Column`] at narrow widths and re-masking every pad's
/// corners and seam via [`ActionBayState`]. Register
/// [`dashboard::CATALOG`](crate::dashboard::CATALOG) with the window first,
/// as for [`ActionPad`].
#[derive(Debug, Clone, PartialEq)]
pub struct ActionBay<St = StateId<ActionBayState>, Pads = ()> {
    store: St,
    pads: Pads,
    /// Optional explicit width threshold below which pads stack vertically
    /// (`0.0` = automatic fit based on short line-1 + line-2 widths).
    pub stack_below: f32,
}

impl<St: ActionBayStore> ActionBay<St, ()> {
    /// An empty action bay backed by `state` (`StateId<ActionBayState>`,
    /// `Lens<S, ActionBayState>`, or `LensAtMut<S, ActionBayState>`).
    #[must_use]
    pub const fn new(state: St) -> Self {
        Self {
            store: state,
            pads: (),
            stack_below: 0.0,
        }
    }
}

impl<St: ActionBayStore, Pads: PadList> ActionBay<St, Pads> {
    /// Append an [`ActionPad`] to this bay (up to [`MAX_ACTION_PADS`]).
    #[must_use]
    #[expect(
        clippy::type_complexity,
        reason = "cons-list return type avoids heap allocation while preserving heterogeneous pad generics"
    )]
    pub fn pad<L2, Stg, Blk, Hld, Ref, Act, Hnt>(
        self,
        pad: ActionPad<L2, Stg, Blk, Hld, Ref, Act, Hnt>,
    ) -> ActionBay<St, PadCons<Pads, ActionPad<L2, Stg, Blk, Hld, Ref, Act, Hnt>>>
    where
        L2: Line2Spec,
        Stg: StagedSource,
        Blk: BoolSource,
        Hld: HoldSpec,
        Ref: RefusedSource,
        Act: OnPress,
        Hnt: PadHints,
    {
        ActionBay {
            store: self.store,
            pads: PadCons {
                rest: self.pads,
                tail: pad,
            },
            stack_below: self.stack_below,
        }
    }

    /// Stack pads vertically into [`Axis::Column`] whenever available width is
    /// strictly below `width` points (in addition to automatic overflow
    /// stacking).
    #[must_use]
    pub const fn stack_below(mut self, width: f32) -> Self {
        self.stack_below = crate::non_negative(width);
        self
    }
}

impl<St: ActionBayStore, Pads: PadList> Widget for ActionBay<St, Pads> {
    type Body = ActionBayBody<St, Pads>;

    fn spec(&self) -> MountSpec {
        let ch = dashboard::ACTION_BAY.chassis();
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: ch.reserve,
            rows: ch.rows,
            ..MountSpec::new(kinds::dashboard::ACTION_BAY).segment(ch.segment)
        }
    }

    fn make() -> ActionBayBody<St, Pads> {
        ActionBayBody {
            pad_nodes: [None; MAX_ACTION_PADS],
            pad_count: 0,
            last_axis: Cell::new(Axis::Row),
            max_full_pad_w: Cell::new(0.0),
            marker: PhantomData,
        }
    }
}

/// [`ActionBay`]'s body: builds pad children, lays out equal-width horizontal
/// rows or narrow-tier vertical columns, and writes `PadSlot` cells in
/// `Place`.
pub struct ActionBayBody<St, Pads> {
    pad_nodes: [Option<NodeId>; MAX_ACTION_PADS],
    pad_count: usize,
    last_axis: Cell<Axis>,
    max_full_pad_w: Cell<f32>,
    marker: PhantomData<fn() -> (St, Pads)>,
}

impl<St, Pads> ActionBayBody<St, Pads> {
    /// Mounted child `NodeId` for pad `index`, if present.
    #[must_use]
    pub const fn pad_node(&self, index: usize) -> Option<NodeId> {
        if index < self.pad_count {
            self.pad_nodes[index]
        } else {
            None
        }
    }
}

impl<St: ActionBayStore, Pads: PadList> Body for ActionBayBody<St, Pads> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let bay = rd.widget::<ActionBay<St, Pads>>();
        let mut ui = Ui::new(cx.kids(), rd, bay.look);
        self.pad_nodes = [None; MAX_ACTION_PADS];
        self.pad_count = Pads::COUNT.min(MAX_ACTION_PADS);
        bay.pads
            .reconcile_pads(&mut ui, bay.store, &mut self.pad_nodes);
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let bay = rd.widget::<ActionBay<St, Pads>>();
        let look = bay.look;
        let bay_layout = look.layout(rd, dashboard::ACTION_BAY);
        let pad_layout = look.layout(rd, dashboard::ACTION_PAD);
        let n = self.pad_count;
        let c = cx.constraints();
        let scale = cx.scale();
        let bay_chrome_w = chrome_px(bay_layout.insets, 0.0, scale) as f32 / scale;
        let bay_chrome_h = bay_layout.insets.top + bay_layout.insets.bottom;

        if n == 0 {
            return c.constrain(Size::new(
                bay_chrome_w.max(bay_layout.min.width),
                bay_chrome_h.max(bay_layout.min.height),
            ));
        }

        let mut extents = [PadExtents::default(); MAX_ACTION_PADS];
        bay.pads
            .measure_pads(rd, cx, look, pad_layout, &mut extents);

        let mut max_full_w = pad_layout.min.width;
        let mut max_short_w = pad_layout.min.width;
        let mut max_pad_h = pad_layout.min.height;
        for ext in &extents[..n] {
            max_full_w = max_full_w.max(ext.full_w);
            max_short_w = max_short_w.max(ext.short_w);
            max_pad_h = max_pad_h.max(ext.height);
        }
        self.max_full_pad_w.set(max_full_w);

        let row_full_w = max_full_w * n as f32;
        let row_short_w = max_short_w * n as f32;
        let avail_inner_w = if c.max.width.is_finite() {
            (c.max.width - bay_chrome_w).max(0.0)
        } else {
            f32::INFINITY
        };

        let stack = n >= 2
            && ((bay.stack_below > 0.0
                && c.max.width.is_finite()
                && c.max.width < bay.stack_below)
                || (avail_inner_w.is_finite() && avail_inner_w + 1e-3 < row_short_w));

        if stack {
            self.last_axis.set(Axis::Column);
            let nat_w = (max_full_w + bay_chrome_w).max(bay_layout.min.width);
            let nat_h = (max_pad_h * n as f32 + bay_chrome_h).max(bay_layout.min.height);
            let total = c.constrain(Size::new(nat_w, nat_h));
            let inner_w = (total.width - bay_chrome_w).max(0.0);
            let inner_h = (total.height - bay_chrome_h).max(0.0);
            let total_h_px = device_px(inner_h, scale);
            let base_h_px = total_h_px / n as u64;
            let rem_h_px = total_h_px % n as u64;
            for i in 0..n {
                if let Some(node) = self.pad_nodes[i] {
                    let h_px = base_h_px + u64::from((i as u64) < rem_h_px);
                    let pad_h = h_px as f32 / scale;
                    let _ = cx.measure(node, Constraints::tight(Size::new(inner_w, pad_h)));
                }
            }
            total
        } else {
            self.last_axis.set(Axis::Row);
            let nat_w = (row_full_w + bay_chrome_w).max(bay_layout.min.width);
            let nat_h = (max_pad_h + bay_chrome_h).max(bay_layout.min.height);
            let total = c.constrain(Size::new(nat_w, nat_h));
            let inner_w = (total.width - bay_chrome_w).max(0.0);
            let inner_h = (total.height - bay_chrome_h).max(0.0);
            let total_w_px = device_px(inner_w, scale);
            let base_w_px = total_w_px / n as u64;
            let rem_w_px = total_w_px % n as u64;
            for i in 0..n {
                if let Some(node) = self.pad_nodes[i] {
                    let w_px = base_w_px + u64::from((i as u64) < rem_w_px);
                    let pad_w = w_px as f32 / scale;
                    let _ = cx.measure(node, Constraints::tight(Size::new(pad_w, inner_h)));
                }
            }
            total
        }
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let bay = rd.widget::<ActionBay<St, Pads>>();
        let n = self.pad_count;
        if n == 0 {
            return;
        }
        let bay_layout = bay.look.layout(rd, dashboard::ACTION_BAY);
        let insets = bay_layout.insets;
        let scale = cx.scale();
        let bay_size = cx.size();
        let bay_chrome_w = chrome_px(insets, 0.0, scale) as f32 / scale;
        let inner_w = (bay_size.width - bay_chrome_w).max(0.0);

        let first_size = self.pad_nodes[0]
            .map(|id| cx.child_size(id))
            .unwrap_or(Size::ZERO);
        let stacked = n >= 2
            && if inner_w > 4.0 / scale {
                first_size.width > inner_w * 0.75
            } else {
                self.last_axis.get() == Axis::Column
            };
        let axis = if stacked { Axis::Column } else { Axis::Row };

        let max_full_w = self.max_full_pad_w.get();
        let mut slots = [PadSlot::default(); MAX_ACTION_PADS];
        let mut cursor_x = snap(insets.left, scale);
        let mut cursor_y = snap(insets.top, scale);

        for (i, slot) in slots.iter_mut().enumerate().take(n) {
            let Some(node) = self.pad_nodes[i] else {
                continue;
            };
            let child_size = cx.child_size(node);
            cx.place(node, cursor_x, cursor_y);
            match axis {
                Axis::Row => cursor_x = snap(cursor_x + child_size.width, scale),
                Axis::Column => cursor_y = snap(cursor_y + child_size.height, scale),
            }
            let position = if n == 1 {
                Position::Only
            } else if i == 0 {
                Position::First
            } else if i + 1 == n {
                Position::Last
            } else {
                Position::Middle
            };
            let short = max_full_w > child_size.width + 1e-3;
            *slot = PadSlot {
                position,
                axis,
                short,
            };
        }

        bay.store.write_slots(cx, slots, n);
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let bay = rd.widget::<ActionBay<St, Pads>>();
        let look = bay.look;
        let recipe = look.recipe(rd, dashboard::ACTION_BAY, Finish::Neutral);
        let _ = paint_part(
            cx,
            look,
            PartDraw::new(recipe, State::Idle, [0.0, 0.0, size.width, size.height]),
        );
    }
}

/// Internal child widget props for one [`ActionPad`] mounted inside [`ActionBay`].
#[derive(Debug, Clone, PartialEq)]
struct ActionPadNode<St, L2, Stg, Blk, Hld, Ref, Act, Hnt> {
    store: St,
    index: usize,
    pad: ActionPad<L2, Stg, Blk, Hld, Ref, Act, Hnt>,
}

impl<St, L2, Stg, Blk, Hld, Ref, Act, Hnt> Widget
    for ActionPadNode<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>
where
    St: ActionBayStore,
    L2: Line2Spec,
    Stg: StagedSource,
    Blk: BoolSource,
    Hld: HoldSpec,
    Ref: RefusedSource,
    Act: OnPress,
    Hnt: PadHints,
{
    type Body = ActionPadBody<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>;

    fn spec(&self) -> MountSpec {
        let ch = dashboard::ACTION_PAD.chassis();
        // Reserve +1 extra quad unconditionally for hold progress fill so a
        // hold on a blocked or refused pad stays strictly inside reserve
        // (`dashboard::ACTION_PAD.cap() + SEGMENT_RING + 1`, MT-D6 §5).
        let mut reserve = ch.with_extra_quads(1);
        if let Some((ref text, _)) = self.pad.line1 {
            let max_len = match self.pad.short {
                Some(ref s) => text.len().max(s.len()),
                None => text.len(),
            };
            let glyphs = u32::try_from(max_len).unwrap_or(u32::MAX);
            reserve = reserve.glyph_run(glyphs).glyph_run(glyphs);
        }
        if L2::HAS_LINE2 {
            let glyphs = self
                .pad
                .line2_reserve_glyphs
                .max(u32::from(self.pad.fixed_chars))
                .max(self.pad.line2.default_reserve());
            if glyphs > 0 {
                reserve = reserve.glyph_run(glyphs).glyph_run(glyphs);
            }
        }
        let mut flags = NodeFlags::POINTER | NodeFlags::CURSOR | NodeFlags::WAKES;
        if self.pad.enabled {
            flags |= NodeFlags::FOCUSABLE;
        }
        if self.pad.hold.duration_ms() > 0 {
            flags |= NodeFlags::GESTURES;
        }
        MountSpec {
            flags,
            reserve,
            rows: ch.rows,
            ..MountSpec::new(kinds::dashboard::ACTION_PAD).segment(ch.segment)
        }
    }

    fn make() -> Self::Body {
        ActionPadBody::new()
    }
}

type ActionPadMarker<St, L2, Stg, Blk, Ref, Act, Hnt> =
    PhantomData<fn() -> (St, L2, Stg, Blk, Ref, Act, Hnt)>;

/// Body of a mounted [`ActionPad`] child inside [`ActionBay`].
pub struct ActionPadBody<St, L2, Stg, Blk, Hld: HoldSpec, Ref, Act, Hnt> {
    interaction: Interaction,
    motion: ChassisMotion,
    hold: Hld::BodyState,
    hint_nodes: [Option<NodeId>; MAX_ACTION_PADS],
    hint_count: usize,
    line1_h: Cell<f32>,
    line2_h: Cell<f32>,
    line2_text_w: Cell<f32>,
    line2_hints_w: Cell<f32>,
    marker: ActionPadMarker<St, L2, Stg, Blk, Ref, Act, Hnt>,
}

impl<St, L2, Stg, Blk, Hld: HoldSpec, Ref, Act, Hnt>
    ActionPadBody<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>
{
    fn new() -> Self {
        Self {
            interaction: Interaction::default(),
            motion: ChassisMotion::new(),
            hold: Hld::BodyState::default(),
            hint_nodes: [None; MAX_ACTION_PADS],
            hint_count: 0,
            line1_h: Cell::new(0.0),
            line2_h: Cell::new(0.0),
            line2_text_w: Cell::new(0.0),
            line2_hints_w: Cell::new(0.0),
            marker: PhantomData,
        }
    }

    /// Transient interaction state of this pad.
    #[must_use]
    pub const fn interaction(&self) -> Interaction {
        self.interaction
    }

    /// Mounted child `NodeId` of embedded line-2 hint `index`, if present.
    #[must_use]
    pub const fn hint_node(&self, index: usize) -> Option<NodeId> {
        if index < self.hint_count {
            self.hint_nodes[index]
        } else {
            None
        }
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "cold paint path outlined from ActionPadBody::paint"
    )]
    fn paint_cold(
        &mut self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        node: &ActionPadNode<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>,
        look: Look,
        recipe: &Recipe,
        state: State,
        size: Size,
        slot: PadSlot,
        ring: Option<&Recipe>,
        staged: bool,
        hold_frac: f32,
    ) where
        L2: Line2Spec,
        Hnt: PadHints,
    {
        let tracks_size = self.motion.tracks_size();
        let chassis_row = tracks_size.then(|| self.motion.chassis_row(cx)).flatten();
        let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height])
            .run(slot.position, slot.axis)
            .ring(ring);
        let draw_labels = |cx: &mut PaintCx<'_>, ink: Token| {
            self.paint_pad_labels(
                rd, cx, &node.pad, look, recipe, state, size, slot, staged, ink,
            );
        };

        if ring.is_none() && !self.motion.has_fade() {
            let draw_plain = |cx: &mut PaintCx<'_>| {
                let ink = paint_part(cx, look, part);
                if hold_frac > 0.0 {
                    paint_hold_fill(
                        cx,
                        look,
                        recipe,
                        state,
                        size,
                        slot.position,
                        slot.axis,
                        hold_frac,
                    );
                }
                if ink != Token::Clear {
                    draw_labels(cx, ink);
                }
            };
            if let Some(row) = chassis_row {
                cx.group(row, draw_plain);
            } else {
                draw_plain(cx);
            }
            return;
        }

        let muted = look.muted().contains(Mute::MOTION);
        let fade_mask = if muted { 0 } else { self.motion.fade_mask() };
        let ring_fade = !muted && self.motion.ring_fade();
        let ink_fade = !muted && self.motion.ink_fade();
        let fade_row = cx.row(1);
        let ink = paint_part_styled(cx, look, part, chassis_row, fade_row, fade_mask, ring_fade);
        if hold_frac > 0.0 {
            if let Some(row) = chassis_row {
                cx.group(row, |cx| {
                    paint_hold_fill(
                        cx,
                        look,
                        recipe,
                        state,
                        size,
                        slot.position,
                        slot.axis,
                        hold_frac,
                    );
                });
            } else {
                paint_hold_fill(
                    cx,
                    look,
                    recipe,
                    state,
                    size,
                    slot.position,
                    slot.axis,
                    hold_frac,
                );
            }
        }

        let pair = if ink_fade {
            self.motion.ink_pair_for(ink)
        } else {
            None
        };
        if let (Some((under, over)), Some(fade)) = (pair, fade_row) {
            if under != Token::Clear && under != over {
                if let Some(row) = chassis_row {
                    cx.group(row, |cx| draw_labels(cx, under));
                } else {
                    draw_labels(cx, under);
                }
            }
            if over != Token::Clear {
                cx.group(fade, |cx| draw_labels(cx, over));
            }
        } else if ink != Token::Clear {
            if let Some(row) = chassis_row {
                cx.group(row, |cx| draw_labels(cx, ink));
            } else {
                draw_labels(cx, ink);
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "label placement reads geometry, theme, and state directly"
    )]
    fn paint_pad_labels(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        pad: &ActionPad<L2, Stg, Blk, Hld, Ref, Act, Hnt>,
        look: Look,
        recipe: &Recipe,
        state: State,
        size: Size,
        slot: PadSlot,
        staged: bool,
        ink: Token,
    ) where
        L2: Line2Spec,
        Hnt: PadHints,
    {
        // The room comes from the look, as Measure reads it: a stand-in
        // recipe (an unregistered catalog's, or a sealed feel's without the
        // catalog's look) carries another part's room.
        let insets = look.layout(rd, dashboard::ACTION_PAD).insets;
        let inner_w = (size.width - insets.left - insets.right).max(0.0);
        let inner_h = (size.height - insets.top - insets.bottom).max(0.0);
        let center_x = insets.left + 0.5 * inner_w;
        let dy = press_dy(recipe, state);
        let paint = look.paint(ink);

        let has_l1 = pad.line1.is_some();
        let has_l2_row = L2::HAS_LINE2 || pad.hints.len() > 0;
        let show_value =
            L2::HAS_LINE2 && !(staged && pad.hints.len() > 0 && pad.hints.staged_only());
        let l1_h = self.line1_h.get();
        let l2_h = self.line2_h.get();

        let (l1_cy, l2_cy) = match (has_l1, has_l2_row) {
            (true, true) => {
                let total_h = l1_h + LINE_GAP + l2_h;
                let top = insets.top + 0.5 * (inner_h - total_h).max(0.0) + dy;
                (top + 0.5 * l1_h, top + l1_h + LINE_GAP + 0.5 * l2_h)
            }
            (true, false) => (insets.top + 0.5 * inner_h + dy, 0.0),
            (false, true) => (0.0, insets.top + 0.5 * inner_h + dy),
            (false, false) => return,
        };

        if let Some((ref full, style)) = pad.line1 {
            let text = if slot.short
                && let Some(ref short) = pad.short
            {
                short.as_str()
            } else {
                full.as_str()
            };
            cx.text_str_unbounded([center_x, l1_cy], text, style, Align2::CENTER_CENTER, paint);
        }

        if show_value {
            let value_cx = if pad.hints.len() > 0 && !pad.hints.staged_only() {
                let value_w = self.line2_text_w.get();
                let hints_w = self.line2_hints_w.get();
                if value_w > 0.0 && hints_w > 0.0 {
                    let row_w = value_w + HINT_GAP + hints_w;
                    let start_x = insets.left + 0.5 * (inner_w - row_w).max(0.0);
                    start_x + 0.5 * value_w
                } else {
                    center_x
                }
            } else {
                center_x
            };
            pad.line2.paint_line2(rd, cx, [value_cx, l2_cy], paint);
        }
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::type_complexity,
        reason = "cold ambient sync path matches ActionPadNode's generic parameters"
    )]
    fn props_ambient_cold(
        &mut self,
        rd: &Rd<'_, lane::Props>,
        cx: &mut PropsCx<'_>,
        node: &Themed<ActionPadNode<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>>,
    ) {
        let look = node.look;
        let pad = &node.pad;
        let feel = look.props_feel(rd, cx);
        if self.motion.note_feel(look, feel) || pad.fx.is_override() {
            let target =
                chassis::ControlTarget::new(look, dashboard::ACTION_PAD, pad.finish, pad.enabled);
            let state = self.interaction.state(pad.enabled);
            let focused = self.interaction.ring(pad.enabled);
            self.motion
                .sync_ambient_cold(cx, target, feel, pad.fx, state, focused);
        }
        self.motion.write_props(cx, look, pad.enabled);
        self.motion.finish_first_run(cx);
    }
}

impl<St, L2, Stg, Blk, Hld, Ref, Act, Hnt> Body
    for ActionPadBody<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>
where
    St: ActionBayStore,
    L2: Line2Spec,
    Stg: StagedSource,
    Blk: BoolSource,
    Hld: HoldSpec,
    Ref: RefusedSource,
    Act: OnPress,
    Hnt: PadHints,
{
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let node = rd.widget::<ActionPadNode<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>>();
        let mut ui = Ui::new(cx.kids(), rd, node.look);
        let staged = node.pad.staged;
        let staged_only = node.pad.hints.staged_only();
        let count = node.pad.hints.len().min(MAX_ACTION_PADS);
        self.hint_nodes = [None; MAX_ACTION_PADS];
        self.hint_count = count;
        for i in 0..count {
            if let Some(hint) = node.pad.hints.get(i) {
                self.hint_nodes[i] = ui.add(
                    PadHintNode {
                        hint: hint.clone(),
                        staged,
                        staged_only,
                    }
                    .key(HINT_KEY_BASE + i as u64),
                );
            }
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let node = rd.widget::<ActionPadNode<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>>();
        let look = node.look;
        self.motion.note_look(look);
        let layout = look.layout(rd, dashboard::ACTION_PAD);
        let size = cx.constraints().constrain(layout.min);

        let l1_h = match node.pad.line1 {
            Some((ref text, style)) => {
                cx.text_within(text.as_str(), style, f32::INFINITY)
                    .size
                    .height
            }
            None => 0.0,
        };
        let value_size = if L2::HAS_LINE2 {
            node.pad.line2.measure_line2(rd, cx, node.pad.fixed_chars)
        } else {
            Size::ZERO
        };

        let insets = layout.insets;
        let inner_w = (size.width - insets.left - insets.right).max(0.0);
        let inner_h = (size.height - insets.top - insets.bottom).max(0.0);
        let hint_c = Constraints::loose(Size::new(inner_w, inner_h));
        let mut hints_max_h = 0.0_f32;
        for i in 0..self.hint_count {
            if let Some(id) = self.hint_nodes[i] {
                let hs = cx.measure(id, hint_c);
                hints_max_h = hints_max_h.max(hs.height);
            }
        }
        self.line1_h.set(l1_h);
        self.line2_h.set(value_size.height.max(hints_max_h));
        self.line2_text_w.set(value_size.width);
        size
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if self.hint_count == 0 {
            return;
        }
        let node = rd.widget::<ActionPadNode<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>>();
        let layout = node.look.layout(rd, dashboard::ACTION_PAD);
        let insets = layout.insets;
        let size = cx.size();
        let scale = cx.scale();
        let inner_w = (size.width - insets.left - insets.right).max(0.0);
        let inner_h = (size.height - insets.top - insets.bottom).max(0.0);

        let l1_h = self.line1_h.get();
        let l2_h = self.line2_h.get();
        let l2_cy = if node.pad.line1.is_some() {
            let total_h = l1_h + LINE_GAP + l2_h;
            let top = insets.top + 0.5 * (inner_h - total_h).max(0.0);
            top + l1_h + LINE_GAP + 0.5 * l2_h
        } else {
            insets.top + 0.5 * inner_h
        };

        let mut hints_w = 0.0_f32;
        for i in 0..self.hint_count {
            if let Some(id) = self.hint_nodes[i] {
                if i > 0 {
                    hints_w += HINT_GAP;
                }
                hints_w += cx.child_size(id).width;
            }
        }
        self.line2_hints_w.set(hints_w);
        let start_x = if L2::HAS_LINE2 && !node.pad.hints.staged_only() {
            let value_w = self.line2_text_w.get();
            if value_w > 0.0 && hints_w > 0.0 {
                let row_w = value_w + HINT_GAP + hints_w;
                insets.left + 0.5 * (inner_w - row_w).max(0.0) + value_w + HINT_GAP
            } else {
                insets.left + 0.5 * (inner_w - hints_w).max(0.0)
            }
        } else {
            insets.left + 0.5 * (inner_w - hints_w).max(0.0)
        };
        let mut x = snap(start_x, scale);
        for i in 0..self.hint_count {
            if let Some(id) = self.hint_nodes[i] {
                let hs = cx.child_size(id);
                let y = snap(l2_cy - 0.5 * hs.height, scale);
                cx.place(id, x, y);
                x = snap(x + hs.width + HINT_GAP, scale);
            }
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let node = rd.widget::<ActionPadNode<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>>();
        let look = node.look;
        let pad = &node.pad;
        let slot = node.store.read_slot(rd, node.index);
        let recipe = look.recipe(rd, dashboard::ACTION_PAD, pad.finish);
        let ring = if self.interaction.ring(pad.enabled) {
            dashboard::ACTION_PAD
                .ring()
                .map(|r| look.recipe(rd, r, pad.finish))
        } else {
            None
        };
        if !pad.enabled && !cx.is_recheck() {
            self.interaction.release();
            if let Some(rec) = Hld::recognizer_mut(&mut self.hold) {
                rec.cancel_in_paint();
            }
        }
        if !cx.is_recheck() {
            self.motion.note_size(cx, size);
        }

        let refused = pad.refused.read_refused(rd, cx);
        let blocked = pad.blocked.read_bool(rd);
        let staged = pad.staged.read_staged(rd, cx);
        let hold_frac = if Hld::IS_HOLD {
            sample_hold_progress(cx, pad.hold.paint_hold(rd, &self.hold))
        } else {
            0.0
        };
        let state = action_pad_state(self.interaction, pad.enabled, refused, blocked, staged);

        if ring.is_none() && !self.motion.is_active() {
            let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height])
                .run(slot.position, slot.axis);
            let ink = paint_part(cx, look, part);
            if hold_frac > 0.0 {
                paint_hold_fill(
                    cx,
                    look,
                    recipe,
                    state,
                    size,
                    slot.position,
                    slot.axis,
                    hold_frac,
                );
            }
            if ink != Token::Clear {
                self.paint_pad_labels(rd, cx, pad, look, recipe, state, size, slot, staged, ink);
            }
            return;
        }

        self.paint_cold(
            rd, cx, node, look, recipe, state, size, slot, ring, staged, hold_frac,
        );
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let node = rd.widget::<ActionPadNode<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>>();
        if cx.whole_pass() || self.motion.needs_ambient_sync() || node.pad.fx.is_override() {
            self.props_ambient_cold(rd, cx, node);
            return;
        }
        self.motion.write_props(cx, node.look, node.pad.enabled);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(node) = cx.widget::<ActionPadNode<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>>() else {
            return Handled::No;
        };
        let (look, finish, enabled, keys, on_press, fx, staged_src, blocked_src, refused_src, hold) = (
            node.look,
            node.pad.finish,
            node.pad.enabled,
            node.pad.keys,
            node.pad.on_press,
            node.pad.fx,
            node.pad.staged,
            node.pad.blocked,
            node.pad.refused,
            node.pad.hold,
        );
        if !keys && matches!(event, Event::Key { .. }) {
            return Handled::No;
        }
        let at = FrameInstant::from_input(cx.stamp().os);
        let now = FrameInstant::from_input(cx.now());
        let refused = refused_src.peek_refused(cx.lease(), now);
        let blocked = blocked_src.peek_bool(cx.lease());
        let staged = staged_src.peek_staged(cx.lease(), now);
        let hold_ms = hold.duration_ms();
        if hold_ms > 0
            && let Some(rec) = Hld::recognizer_mut(&mut self.hold)
        {
            let (handled, fired, ev_at) = drive_hold_event(
                cx,
                &mut self.interaction,
                rec,
                hold.source(),
                event,
                enabled,
                keys,
                hold_ms,
                |i| action_pad_state(i, enabled, refused, blocked, staged),
            );
            if fired {
                on_press.press(cx.lease(), ev_at);
            }
            return handled;
        }
        let out = chassis::react_with(
            cx,
            &mut self.interaction,
            &mut self.motion,
            event,
            chassis::ReactSpec {
                target: chassis::ControlTarget::new(look, dashboard::ACTION_PAD, finish, enabled),
                pinned: None,
                checked: None,
                fx,
            },
            |i| action_pad_state(i, enabled, refused, blocked, staged),
        );
        if out.activate {
            on_press.press(cx.lease(), at);
        }
        out.handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let node = cx.widget::<ActionPadNode<St, L2, Stg, Blk, Hld, Ref, Act, Hnt>>()?;
        Some(control_cursor(node.pad.enabled))
    }
}

/// Embedded line-2 [`Hint`] child inside [`ActionPad`], optionally gated in
/// `Paint` by the pad's staged state (`0` Build/Measure/Place on stage flip).
#[derive(Debug, Clone, PartialEq, Eq)]
struct PadHintNode<Source, Dis, Stg> {
    hint: Hint<Source, Dis>,
    staged: Stg,
    staged_only: bool,
}

impl<Source: LabelSource, Dis: BoolSource, Stg: StagedSource> Widget
    for PadHintNode<Source, Dis, Stg>
{
    type Body = PadHintBody<Source, Dis, Stg>;

    fn spec(&self) -> MountSpec {
        let ch = Part::HINT.chassis();
        let flags = if self.staged_only && Stg::NEEDS_WAKE {
            NodeFlags::WAKES
        } else {
            NodeFlags::NONE
        };
        MountSpec {
            flags,
            reserve: ch.reserve.glyph_run(self.hint.reserve_glyphs),
            rows: ch.rows,
            ..MountSpec::new(kinds::dashboard::ACTION_PAD_HINT).segment(ch.segment)
        }
    }

    fn make() -> Self::Body {
        PadHintBody(PhantomData)
    }
}

type PadHintMarker<Source, Dis, Stg> = PhantomData<fn() -> (Source, Dis, Stg)>;

/// Body for embedded line-2 [`Hint`] children inside [`ActionPad`].
struct PadHintBody<Source, Dis, Stg>(PadHintMarker<Source, Dis, Stg>);

impl<Source: LabelSource, Dis: BoolSource, Stg: StagedSource> Body
    for PadHintBody<Source, Dis, Stg>
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let node = rd.widget::<PadHintNode<Source, Dis, Stg>>();
        let hint = &node.hint;
        let layout = node.look.layout(rd, Part::HINT);
        let measured = if hint.fixed_chars == 0 {
            hint.source.measure_source(rd, cx, hint.style)
        } else {
            cx.numeric(zeros_num(hint.fixed_chars), hint.style)
        };
        let (insets, scale) = (layout.insets, cx.scale());
        let content_w =
            (device_px(measured.size.width, scale) + chrome_px(insets, 0.0, scale)) as f32 / scale;
        let raw = Size::new(
            content_w.max(layout.min.width),
            (measured.size.height + insets.top + insets.bottom).max(layout.min.height),
        );
        cx.constraints().constrain(raw)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let node = rd.widget::<PadHintNode<Source, Dis, Stg>>();
        if node.staged_only && !node.staged.read_staged(rd, cx) {
            return;
        }
        let hint = &node.hint;
        let look = node.look;
        let recipe = look.recipe(rd, Part::HINT, Finish::Neutral);
        let state = if hint.disabled.read_bool(rd) {
            State::Disabled
        } else {
            State::Idle
        };
        let ink = paint_part(
            cx,
            look,
            PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]),
        );
        if ink == Token::Clear {
            return;
        }
        let insets = look.layout(rd, Part::HINT).insets;
        let center_x = insets.left + 0.5 * (size.width - insets.left - insets.right).max(0.0);
        let center_y = insets.top + 0.5 * (size.height - insets.top - insets.bottom).max(0.0);
        hint.source.paint_source(
            rd,
            cx,
            [center_x, center_y],
            hint.style,
            Align2::CENTER_CENTER,
            look.paint(ink),
            LabelSlot::NONE,
        );
    }
}
