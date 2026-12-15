//! [`NumField`]: exact fixed-point numeric input field with inline `−`/`+`
//! stepper micro keys, data-driven [`Steps`] tick schedules, and entry mode
//! (`MT-23`).
//!
//! # Architecture
//!
//! - **Tick rules are data:** no options tick schedule is hardcoded. Supply a
//!   static [`Steps`] via [`NumField::steps`] or a reactive [`Local<Steps>`] /
//!   [`Local<Option<Steps>>`] lens via [`NumField::steps_of`] so switching
//!   contracts updates validation and stepping in place (`0` Build/Measure).
//! - **Exact integer arithmetic:** every parse, clamp, snap, and tick step runs
//!   on [`Fixed`] and [`Steps`] in `i64`/`i128` — never `f64`.
//! - **Zero allocations per step:** [`NumFieldValue`] stores its editable text
//!   inline in a `Copy` [`NumText`] (`48` bytes), caret stops place directly
//!   from [`kui_text::NumericFace`] on the stack when a `TextShaping::Numeric`
//!   style has landed, and `Paint` draws digits and `−`/`+` through
//!   `PaintCx::text_str_unbounded`'s zero-shape numeric fast path.
//! - **Size boundary:** [`NumFieldBody::measure`] derives width strictly from
//!   [`NumField::width`], [`NumField::fixed_chars`], or the widest endpoint of
//!   [`NumField::clamp`] (never reading [`NumFieldState`]), so app writes via
//!   [`NumFieldState::set`] mark `Paint` only (`0` Build/Measure/Place).
//! - **Entry mode & dirty-field app-write rule:** clean fields apply app writes
//!   immediately; dirty fields preserve user edits while updating
//!   [`NumFieldValue::live`]. Entry mode selects all on focus (an app write
//!   keeps the whole text selected), treats a step as a draft, commits and
//!   clears focus on Enter (`Lease::focus(None)`), and reverts and clears focus
//!   on Escape or uncommitted `FocusLost`: a value nobody confirmed is never
//!   committed. Outside entry mode a step commits at once, and only when it
//!   moves the value or commits a draft (F-645).
//! - **Enter and a default button:** a field keeps Enter, so a number's Enter
//!   never presses a confirm. In an open sheet or alert (the field's own) a
//!   valid commit passes the press on, so the same Enter presses the default
//!   button with the new number in, as does an Enter with nothing typed; an
//!   invalid draft keeps it and shows its error. There an Escape with
//!   nothing to put back asks the sheet. A sheet with no default button
//!   lets the press go on past it, as from a plain text field. "Open" means
//!   the field's own root is a modal pop-up that is not closing: on the page
//!   while a closed sheet fades out, the field keeps Enter.
//! - **Zero literal colours:** every quad and glyph resolves through
//!   [`crate::Look`] palette [`Token`]s, `Part::SUNKEN`, `Part::FIELD_RING`
//!   (`Finish::Neutral` for focus, `Finish::Negative` for error), and
//!   `Part::MICRO_KEY`.

mod parse;

use std::cmp::Ordering;
use std::marker::PhantomData;
#[cfg(debug_assertions)]
use std::sync::Arc;
#[cfg(debug_assertions)]
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{
    Button as PointerButton, Command, CursorIcon, EditDirection, EditUnit, Event, FocusCause,
    Handled, Key, Modifiers, NamedKey, Point, TextCommand, text_command,
};
use kui_core::layout::{Align2, EdgeInsets, Size, snap};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, SegmentSpec};
use kui_core::numeric::{Fixed, MAX_SCALE, Steps};
#[cfg(debug_assertions)]
use kui_core::phase::Untracked;
use kui_core::phase::{
    Action, Body, CursorCx, EventCx, Lease, Lens, LensAt, LensAtMut, Marks, MeasureCx, PAINT,
    PaintCx, PlaceCx, PropsCx, Rd, State as CoreState, StateCx, StateId, lane,
};
use kui_records::{KindId, RowIndex, RowKind, RowLocal};
use kui_text::{GlyphPlace, NumericStatus, StyleId, TextEngine, TextOverflow, TextShaping};

use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::field::{MIN_FIELD_HEIGHT, Typing};
use crate::kinds;
use crate::look::{Look, WidgetInput, WidgetProps};
use crate::segmented::BoolSource;
use crate::theme::Token;
use crate::widget::Widget;

pub use parse::{DEFAULT_NUM_FIELD_CHARS, NUM_TEXT_CAP, NumError, NumSelection, NumText};
use parse::{cmp_fixed, is_numeric_key_text, parse_fixed, step_value, validate_draft};

/// Paint's lane bit, marked on transient hover/focus/stepper-press changes.
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);

/// Non-blinking caret width in logical points, matching [`crate::TextField`].
const CARET_WIDTH_PT: f32 = 1.5;

/// Spacing between text area and stepper keys, and between `−` and `+`, in
/// logical points.
const STEPPER_GAP: f32 = 4.0;

/// Minimum inner logical width kept for editable digits before hiding the
/// inline stepper keys at narrow width. Measure reserves at least this much
/// for a stepper field; the layout hides the keys only once the snapped room
/// falls more than one device pixel below it.
const MIN_TEXT_ROOM: f32 = 28.0;

/// Initial pointer-hold delay before inline stepper auto-repeat fires.
pub const STEPPER_HOLD_DELAY: Duration = Duration::from_millis(400);

// F-645 (b) tracks the deadline wake a still hold needs.
/// Repeat interval while holding an inline stepper micro key past
/// [`STEPPER_HOLD_DELAY`].
///
/// A repeat steps when an input reaches the held key at or after its due
/// time: a pointer move over the key, or the press's one long press
/// (kui-core fires it once, 500 ms in). A hold that does not move steps once
/// at the press and once at that long press, and no more, until kui-core
/// can wake a handler at a deadline.
pub const STEPPER_REPEAT_INTERVAL: Duration = Duration::from_millis(80);

/// Scale threshold below which numeric glyphs snap to whole-pixel pitch
/// (matching `kui-core`'s TL4 numeric placement).
const SNAP_PITCH_BELOW_SCALE: f32 = 1.5;

/// Device-pixel font-size ceiling for 1x whole-pixel digit pitch.
const SNAP_PITCH_MAX_PX: f32 = 24.0;

/// Snapshot of a [`NumField`]'s committed value, live app value, inline draft
/// text, selection, dirty state, error state, and horizontal scroll.
///
/// `Copy` and inline (zero heap allocations).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NumFieldValue {
    value: Fixed,
    live: Fixed,
    draft: NumText,
    selection: NumSelection,
    scroll_x: f32,
    dirty: bool,
    error: Option<NumError>,
}

impl NumFieldValue {
    /// Clean value initialized to `initial`.
    #[must_use]
    pub fn new(initial: Fixed) -> Self {
        let draft = NumText::from_fixed(initial);
        Self {
            value: initial,
            live: initial,
            draft,
            selection: NumSelection::caret(draft.len_u8()),
            scroll_x: 0.0,
            dirty: false,
            error: None,
        }
    }

    /// Last committed [`Fixed`] value.
    #[inline]
    #[must_use]
    pub const fn value(&self) -> Fixed {
        self.value
    }

    /// Latest app-written [`Fixed`] value (matches [`Self::value`] when clean;
    /// updated by [`NumFieldState::set`] without overwriting user edits when
    /// dirty so a readout's "live" row can display it).
    #[inline]
    #[must_use]
    pub const fn live(&self) -> Fixed {
        self.live
    }

    /// Current text displayed in the field.
    #[inline]
    #[must_use]
    pub fn text(&self) -> &str {
        self.draft.as_str()
    }

    /// Current byte selection / caret inside [`Self::text`].
    #[inline]
    #[must_use]
    pub const fn selection(&self) -> NumSelection {
        self.selection
    }

    /// Currently selected text slice (empty when the selection is a caret).
    #[must_use]
    pub fn selected_text(&self) -> &str {
        let range = self.selection.clamp_to(&self.draft).range();
        &self.draft.as_str()[range]
    }

    /// Whether the user has uncommitted text edits.
    #[inline]
    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Validation error recorded on the last edit or failed commit, if any.
    ///
    /// To evaluate against a dynamically switched [`Steps`] schedule without
    /// waiting for another keystroke, call [`Self::validate`].
    #[inline]
    #[must_use]
    pub const fn error(&self) -> Option<NumError> {
        self.error
    }

    /// Validate the current displayed text against `steps` and `clamp`.
    pub fn validate(
        &self,
        steps: Option<Steps>,
        clamp: Option<(Fixed, Fixed)>,
    ) -> Result<Fixed, NumError> {
        validate_draft(self.draft.as_str(), steps, clamp)
    }

    /// Requested horizontal scroll offset in logical points (`>= 0.0`).
    #[inline]
    #[must_use]
    pub const fn scroll_x(&self) -> f32 {
        canonical_scroll(self.scroll_x)
    }

    /// Set the canonicalized horizontal scroll offset.
    fn set_scroll_x(&mut self, scroll_x: f32) {
        self.scroll_x = canonical_scroll(scroll_x);
    }

    /// Apply a clean committed value (`dirty = false`, `error = None`), the
    /// caret at the end.
    fn commit_clean(&mut self, next: Fixed) -> bool {
        self.set_clean(next, false)
    }

    /// Whether the selection covers the whole, non-empty text (so typing
    /// replaces it).
    fn selects_all(&self) -> bool {
        let range = self.selection.clamp_to(&self.draft).range();
        !self.draft.is_empty() && range == (0..self.draft.len())
    }

    /// Show `next` clean (`dirty = false`, `error = None`), the whole text
    /// selected when `select_all`, else the caret at the end.
    fn set_clean(&mut self, next: Fixed, select_all: bool) -> bool {
        let draft = NumText::from_fixed(next);
        let selection = if select_all {
            NumSelection::all(draft.len_u8())
        } else {
            NumSelection::caret(draft.len_u8())
        };
        let changed = self.value != next
            || self.live != next
            || self.draft != draft
            || self.selection != selection
            || self.scroll_x.to_bits() != 0.0_f32.to_bits()
            || self.dirty
            || self.error.is_some();
        self.value = next;
        self.live = next;
        self.draft = draft;
        self.selection = selection;
        self.scroll_x = 0.0;
        self.dirty = false;
        self.error = None;
        changed
    }

    /// Revert any uncommitted edit back to [`Self::live`].
    fn revert_to_live(&mut self) -> bool {
        let target = self.live;
        self.commit_clean(target)
    }

    /// Apply an app write (`NumFieldState::set`) following the dirty-field rule:
    /// applies immediately when clean, updates [`Self::live`] only when dirty.
    /// A clean field whose whole text is selected (entry mode's select on
    /// focus, or Select All) keeps it selected, so the digits typed next
    /// still replace the value instead of appending to the app's. A write of
    /// the value a clean field already shows changes nothing, so a caret or
    /// selection the user placed survives a feed that re-sets the same value,
    /// and so does an [`Self::error`] a refused Enter recorded on that text.
    fn apply_app_write(&mut self, next: Fixed) -> bool {
        if self.dirty {
            if self.live == next {
                return false;
            }
            self.live = next;
            true
        } else {
            // Only `set_clean` clears `dirty`, so a clean field already shows
            // `NumText::from_fixed(self.value)` with `live == value`.
            if self.value == next {
                return false;
            }
            let select_all = self.selects_all();
            self.set_clean(next, select_all)
        }
    }

    /// Entry mode's step: `next` becomes the draft, all of it selected so the
    /// next digit replaces it; Enter commits it and Escape or a blur reverts
    /// it. A step back onto [`Self::live`] leaves the field clean again.
    fn step_draft(
        &mut self,
        next: Fixed,
        steps: Option<Steps>,
        clamp: Option<(Fixed, Fixed)>,
    ) -> bool {
        if next == self.live {
            return self.set_clean(next, true);
        }
        let before = *self;
        self.draft = NumText::from_fixed(next);
        self.selection = NumSelection::all(self.draft.len_u8());
        self.scroll_x = 0.0;
        self.dirty = true;
        self.error = validate_draft(self.draft.as_str(), steps, clamp).err();
        *self != before
    }
}

/// What `Place` last laid out for one [`NumField`]: committed box size and
/// device scale. Read solely by `Props`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct NumPlacement {
    size: Size,
    scale: f32,
}

impl Default for NumPlacement {
    fn default() -> Self {
        Self {
            size: Size::ZERO,
            scale: 1.0,
        }
    }
}

#[cfg(debug_assertions)]
struct MountGuard {
    key: usize,
    live: Arc<AtomicBool>,
}

#[cfg(debug_assertions)]
impl Drop for MountGuard {
    fn drop(&mut self) {
        self.live.store(false, AtomicOrdering::Release);
    }
}

#[cfg(debug_assertions)]
fn record_live_mount(field: &mut NumFieldState, live: Arc<AtomicBool>) {
    let slot = field.live_mount.get_mut();
    if let Some(existing) = slot.as_ref() {
        debug_assert!(
            !existing.load(AtomicOrdering::Acquire),
            "two live NumFields mounted against the same NumFieldState: \
             each mounted NumField must own its own NumFieldState"
        );
    }
    *slot = Some(live);
}

kui_core::state! {
    /// Window-scoped editing state for one [`NumField`].
    ///
    /// Embed directly inside an app's `state!` struct (accessed via [`Lens`] or
    /// [`LensAtMut`] with [`NumField::of`]), or insert standalone with
    /// `lease.insert_state(|cx| NumFieldState::new(cx, initial))`.
    pub struct NumFieldState {
        /// Committed value, live app value, inline draft text, selection, dirty
        /// flag, validation error, and horizontal scroll.
        pub value: Local<NumFieldValue>,
        /// Committed box size and device scale written by `Place`, read only by `Props`.
        placement: Local<NumPlacement>,
        /// Effective clamped horizontal scroll offset written by `Paint`, read only by `Props`.
        shown_scroll_x: Local<f32>,
        /// Debug-only exclusivity guard matching [`crate::FieldState`].
        #[cfg(debug_assertions)]
        live_mount: kui_core::phase::Untracked<
            Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        >,
    }
}

impl NumFieldState {
    /// Create a [`NumFieldState`] initialized cleanly to `initial`.
    #[must_use]
    pub fn new<S: Send + 'static>(cx: &mut StateCx<'_, S>, initial: Fixed) -> Self {
        Self {
            value: cx.local(NumFieldValue::new(initial)),
            placement: cx.local(NumPlacement::default()),
            shown_scroll_x: cx.local(0.0),
            #[cfg(debug_assertions)]
            live_mount: Untracked::new(None),
        }
    }

    /// Tracked read of the field's [`NumFieldValue`] in any phase.
    #[must_use]
    pub fn read<'f, L: lane::Lane>(&'f self, rd: &Rd<'f, L>) -> &'f NumFieldValue {
        rd.local(&self.value)
    }

    /// Tracked Build read of the field's [`NumFieldValue`] through [`crate::Ui`].
    #[must_use]
    pub fn read_ui<'c>(&'c self, ui: &crate::Ui<'_>) -> &'c NumFieldValue {
        ui.read(&self.value)
    }

    /// Untracked read of the field's [`NumFieldValue`] outside the phases.
    #[must_use]
    pub const fn get<'a>(&'a self, lease: &Lease<'_>) -> &'a NumFieldValue {
        self.value.get(lease)
    }

    /// Untracked read of the last committed [`Fixed`] value.
    #[must_use]
    pub const fn committed(&self, lease: &Lease<'_>) -> Fixed {
        self.value.get(lease).value()
    }

    /// Untracked read of the latest app-written [`Fixed`] value.
    #[must_use]
    pub const fn live(&self, lease: &Lease<'_>) -> Fixed {
        self.value.get(lease).live()
    }

    /// Untracked read of the currently displayed text.
    #[must_use]
    pub fn text<'a>(&'a self, lease: &Lease<'_>) -> &'a str {
        self.value.get(lease).text()
    }

    /// Untracked read of whether the user has uncommitted text edits.
    #[must_use]
    pub const fn is_dirty(&self, lease: &Lease<'_>) -> bool {
        self.value.get(lease).is_dirty()
    }

    /// Untracked read of the last recorded validation error, if any.
    #[must_use]
    pub const fn error(&self, lease: &Lease<'_>) -> Option<NumError> {
        self.value.get(lease).error()
    }

    /// Effective clamped horizontal scroll offset last drawn onto the inner
    /// scroll row.
    #[must_use]
    pub const fn shown_scroll(&self, lease: &Lease<'_>) -> f32 {
        *self.shown_scroll_x.get(lease)
    }

    /// App write from a handler or ingest apply.
    ///
    /// - When the field is clean (`!is_dirty()`), updates both `value` and
    ///   `live` and formats the displayed text immediately (marking `Paint`
    ///   only, never `Measure`).
    /// - When the field is dirty (`is_dirty()`), keeps the user's draft text
    ///   intact and updates [`NumFieldValue::live`] only.
    pub fn set(&mut self, marks: &mut Marks, value: Fixed) {
        self.value.edit_if(marks, |v| {
            let changed = v.apply_app_write(value);
            ((), changed)
        });
    }
}

mod sealed {
    #[cfg(debug_assertions)]
    use super::{Arc, AtomicBool, record_live_mount};
    use super::{
        CoreState, Lens, LensAt, LensAtMut, Local, NumFieldState, NumPlacement, PaintCx, PlaceCx,
        Size, StateId, Steps,
    };

    pub trait NumFieldSourceSealed {
        fn set_placement(&self, cx: &mut PlaceCx<'_>, size: Size, scale: f32);
        fn set_shown_scroll(&self, cx: &mut PaintCx<'_>, scroll_x: f32);
        #[cfg(debug_assertions)]
        fn claim_mount(&self, cx: &mut PlaceCx<'_>, live: Arc<AtomicBool>);
    }

    impl NumFieldSourceSealed for StateId<NumFieldState> {
        fn set_placement(&self, cx: &mut PlaceCx<'_>, size: Size, scale: f32) {
            let next = NumPlacement { size, scale };
            cx.update(*self, move |field, marks| {
                field.placement.set(marks, next);
            });
        }

        fn set_shown_scroll(&self, cx: &mut PaintCx<'_>, scroll_x: f32) {
            cx.update(*self, move |field, marks| {
                field.shown_scroll_x.set(marks, scroll_x);
            });
        }

        #[cfg(debug_assertions)]
        fn claim_mount(&self, cx: &mut PlaceCx<'_>, live: Arc<AtomicBool>) {
            cx.update(*self, move |field, _marks| {
                record_live_mount(field, live);
            });
        }
    }

    impl<S: CoreState> NumFieldSourceSealed for Lens<S, NumFieldState> {
        fn set_placement(&self, cx: &mut PlaceCx<'_>, size: Size, scale: f32) {
            let next = NumPlacement { size, scale };
            let lens = *self;
            cx.update(lens.state(), move |state, marks| {
                lens.get_mut(state).placement.set(marks, next);
            });
        }

        fn set_shown_scroll(&self, cx: &mut PaintCx<'_>, scroll_x: f32) {
            let lens = *self;
            cx.update(lens.state(), move |state, marks| {
                lens.get_mut(state).shown_scroll_x.set(marks, scroll_x);
            });
        }

        #[cfg(debug_assertions)]
        fn claim_mount(&self, cx: &mut PlaceCx<'_>, live: Arc<AtomicBool>) {
            let lens = *self;
            cx.update(lens.state(), move |state, _marks| {
                record_live_mount(lens.get_mut(state), live);
            });
        }
    }

    impl<S: CoreState> NumFieldSourceSealed for LensAtMut<S, NumFieldState> {
        fn set_placement(&self, cx: &mut PlaceCx<'_>, size: Size, scale: f32) {
            let next = NumPlacement { size, scale };
            let lens = *self;
            cx.update(lens.state(), move |state, marks| {
                lens.get_mut(state).placement.set(marks, next);
            });
        }

        fn set_shown_scroll(&self, cx: &mut PaintCx<'_>, scroll_x: f32) {
            let lens = *self;
            cx.update(lens.state(), move |state, marks| {
                lens.get_mut(state).shown_scroll_x.set(marks, scroll_x);
            });
        }

        #[cfg(debug_assertions)]
        fn claim_mount(&self, cx: &mut PlaceCx<'_>, live: Arc<AtomicBool>) {
            let lens = *self;
            cx.update(lens.state(), move |state, _marks| {
                record_live_mount(lens.get_mut(state), live);
            });
        }
    }

    pub trait StepsSourceSealed {}
    impl StepsSourceSealed for Option<Steps> {}
    impl StepsSourceSealed for Steps {}
    impl<S: CoreState> StepsSourceSealed for Lens<S, Local<Steps>> {}
    impl<S: CoreState> StepsSourceSealed for LensAt<S, Local<Steps>> {}
    impl<S: CoreState> StepsSourceSealed for LensAtMut<S, Local<Steps>> {}
    impl<S: CoreState> StepsSourceSealed for Lens<S, Local<Option<Steps>>> {}
    impl<S: CoreState> StepsSourceSealed for LensAt<S, Local<Option<Steps>>> {}
    impl<S: CoreState> StepsSourceSealed for LensAtMut<S, Local<Option<Steps>>> {}
}

/// Where a [`NumField`] reads and writes its [`NumFieldState`].
///
/// Implemented for a standalone `StateId<NumFieldState>`, a [`Lens`] into a
/// nested `NumFieldState` inside an enclosing `state!` struct, or a
/// [`LensAtMut`] into an array of them.
pub trait NumFieldSource: sealed::NumFieldSourceSealed + Copy + PartialEq + Send + 'static {
    /// Tracked read of the [`NumFieldState`] in any phase.
    fn read<'f, L: lane::Lane>(&self, rd: &Rd<'f, L>) -> &'f NumFieldState;

    /// Untracked read of the [`NumFieldState`] outside the phases.
    fn get<'a>(&self, lease: &'a Lease<'_>) -> Option<&'a NumFieldState>;

    /// Mutate the [`NumFieldState`] through `lease` during event dispatch.
    fn update<R>(
        &self,
        lease: &mut Lease<'_>,
        write: impl FnOnce(&mut NumFieldState, &mut Marks) -> R,
    ) -> Option<R>;
}

impl NumFieldSource for StateId<NumFieldState> {
    fn read<'f, L: lane::Lane>(&self, rd: &Rd<'f, L>) -> &'f NumFieldState {
        rd.state(*self)
    }

    fn get<'a>(&self, lease: &'a Lease<'_>) -> Option<&'a NumFieldState> {
        lease.state(*self)
    }

    fn update<R>(
        &self,
        lease: &mut Lease<'_>,
        write: impl FnOnce(&mut NumFieldState, &mut Marks) -> R,
    ) -> Option<R> {
        lease.update(*self, write)
    }
}

impl<S: CoreState> NumFieldSource for Lens<S, NumFieldState> {
    fn read<'f, L: lane::Lane>(&self, rd: &Rd<'f, L>) -> &'f NumFieldState {
        rd.field(*self)
    }

    fn get<'a>(&self, lease: &'a Lease<'_>) -> Option<&'a NumFieldState> {
        let lens = *self;
        lease.state(lens.state()).map(|state| lens.get(state))
    }

    fn update<R>(
        &self,
        lease: &mut Lease<'_>,
        write: impl FnOnce(&mut NumFieldState, &mut Marks) -> R,
    ) -> Option<R> {
        let lens = *self;
        lease.update(lens.state(), |state, marks| {
            write(lens.get_mut(state), marks)
        })
    }
}

impl<S: CoreState> NumFieldSource for LensAtMut<S, NumFieldState> {
    fn read<'f, L: lane::Lane>(&self, rd: &Rd<'f, L>) -> &'f NumFieldState {
        rd.field_at(LensAtMut::read(*self))
    }

    fn get<'a>(&self, lease: &'a Lease<'_>) -> Option<&'a NumFieldState> {
        let lens = *self;
        lease.state(lens.state()).map(|state| lens.get(state))
    }

    fn update<R>(
        &self,
        lease: &mut Lease<'_>,
        write: impl FnOnce(&mut NumFieldState, &mut Marks) -> R,
    ) -> Option<R> {
        let lens = *self;
        lease.update(lens.state(), |state, marks| {
            write(lens.get_mut(state), marks)
        })
    }
}

/// Source of a [`NumField`]'s tick schedule.
///
/// Accepts a static [`Steps`] or `Option<Steps>`, or a tracked cell lens
/// (`Lens` / `LensAt` / `LensAtMut` of `Local<Steps>` or
/// `Local<Option<Steps>>`) read in `Paint` and event dispatch.
pub trait StepsSource: sealed::StepsSourceSealed + Copy + PartialEq + Send + 'static {
    /// Tracked read of the active schedule in a lane (used in `Paint`).
    fn read<L: lane::Lane>(&self, rd: &Rd<'_, L>) -> Option<Steps>;

    /// Untracked read of the active schedule during event dispatch.
    fn get(&self, lease: &Lease<'_>) -> Option<Steps>;
}

impl StepsSource for Option<Steps> {
    #[inline]
    fn read<L: lane::Lane>(&self, _rd: &Rd<'_, L>) -> Option<Steps> {
        *self
    }

    #[inline]
    fn get(&self, _lease: &Lease<'_>) -> Option<Steps> {
        *self
    }
}

impl StepsSource for Steps {
    #[inline]
    fn read<L: lane::Lane>(&self, _rd: &Rd<'_, L>) -> Option<Steps> {
        Some(*self)
    }

    #[inline]
    fn get(&self, _lease: &Lease<'_>) -> Option<Steps> {
        Some(*self)
    }
}

impl<S: CoreState> StepsSource for Lens<S, Local<Steps>> {
    #[inline]
    fn read<L: lane::Lane>(&self, rd: &Rd<'_, L>) -> Option<Steps> {
        Some(*rd.local(rd.field(*self)))
    }

    #[inline]
    fn get(&self, lease: &Lease<'_>) -> Option<Steps> {
        let lens = *self;
        lease
            .state(lens.state())
            .map(|state| *lens.get(state).get(lease))
    }
}

impl<S: CoreState> StepsSource for LensAt<S, Local<Steps>> {
    #[inline]
    fn read<L: lane::Lane>(&self, rd: &Rd<'_, L>) -> Option<Steps> {
        Some(*rd.local(rd.field_at(*self)))
    }

    #[inline]
    fn get(&self, lease: &Lease<'_>) -> Option<Steps> {
        let lens = *self;
        lease
            .state(lens.state())
            .map(|state| *lens.get(state).get(lease))
    }
}

impl<S: CoreState> StepsSource for LensAtMut<S, Local<Steps>> {
    #[inline]
    fn read<L: lane::Lane>(&self, rd: &Rd<'_, L>) -> Option<Steps> {
        Some(*rd.local(rd.field_at(LensAtMut::read(*self))))
    }

    #[inline]
    fn get(&self, lease: &Lease<'_>) -> Option<Steps> {
        let lens = *self;
        lease
            .state(lens.state())
            .map(|state| *lens.get(state).get(lease))
    }
}

impl<S: CoreState> StepsSource for Lens<S, Local<Option<Steps>>> {
    #[inline]
    fn read<L: lane::Lane>(&self, rd: &Rd<'_, L>) -> Option<Steps> {
        *rd.local(rd.field(*self))
    }

    #[inline]
    fn get(&self, lease: &Lease<'_>) -> Option<Steps> {
        let lens = *self;
        lease
            .state(lens.state())
            .and_then(|state| *lens.get(state).get(lease))
    }
}

impl<S: CoreState> StepsSource for LensAt<S, Local<Option<Steps>>> {
    #[inline]
    fn read<L: lane::Lane>(&self, rd: &Rd<'_, L>) -> Option<Steps> {
        *rd.local(rd.field_at(*self))
    }

    #[inline]
    fn get(&self, lease: &Lease<'_>) -> Option<Steps> {
        let lens = *self;
        lease
            .state(lens.state())
            .and_then(|state| *lens.get(state).get(lease))
    }
}

impl<S: CoreState> StepsSource for LensAtMut<S, Local<Option<Steps>>> {
    #[inline]
    fn read<L: lane::Lane>(&self, rd: &Rd<'_, L>) -> Option<Steps> {
        *rd.local(rd.field_at(LensAtMut::read(*self)))
    }

    #[inline]
    fn get(&self, lease: &Lease<'_>) -> Option<Steps> {
        let lens = *self;
        lease
            .state(lens.state())
            .and_then(|state| *lens.get(state).get(lease))
    }
}

/// Commit action fired by a [`NumField`] when the user commits a valid value
/// via Enter, `↑`/`↓`, or the inline `−`/`+` stepper keys.
///
/// Implemented for `()` (no-op), [`Action<S, M, Fixed>`], and `Option<A>`.
pub trait NumCommit: Copy + PartialEq + Send + 'static {
    /// Deliver `value` to the configured action, if any.
    fn fire(self, lease: &mut Lease<'_>, value: Fixed);
}

impl NumCommit for () {
    #[inline]
    fn fire(self, _lease: &mut Lease<'_>, _value: Fixed) {}
}

impl<S, M> NumCommit for Action<S, M, Fixed>
where
    S: CoreState,
    M: Copy + PartialEq + Send + 'static,
{
    #[inline]
    fn fire(self, lease: &mut Lease<'_>, value: Fixed) {
        lease.fire(&self, value);
    }
}

impl<A: NumCommit> NumCommit for Option<A> {
    #[inline]
    fn fire(self, lease: &mut Lease<'_>, value: Fixed) {
        if let Some(action) = self {
            action.fire(lease, value);
        }
    }
}

/// A themed exact fixed-point numeric input field with optional inline `−`/`+`
/// stepper micro keys and data-driven [`Steps`] tick schedule (`MT-23`).
///
/// Construct with [`NumField::new`] (standalone `StateId<NumFieldState>`) or
/// [`NumField::of`] (`Lens` / `LensAtMut` into an app `state!` struct).
///
/// ```
/// use kui_core::numeric::{Fixed, Steps};
/// use kui_core::phase::{Config, Phases};
/// use kui_text::{DeclaredStyles, TextOverflow, TextShaping, TextStyle};
/// use kui_widgets::{NumField, NumFieldState};
///
/// let mut declared = DeclaredStyles::new();
/// let style = declared.declare(
///     &TextStyle::default()
///         .font_size(14.0)
///         .max_lines(1)
///         .overflow(TextOverflow::Visible)
///         .shaping(TextShaping::Numeric),
/// );
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let qty = phases
///     .lease()
///     .insert_state(|cx| NumFieldState::new(cx, Fixed::new(10, 0)));
///
/// let field = NumField::new(qty, style)
///     .steps(Steps::uniform(Fixed::new(1, 0)))
///     .clamp(Fixed::new(1, 0), Fixed::new(999, 0))
///     .stepper(true)
///     .entry(true);
/// assert!(field.stepper);
/// assert!(field.select_on_focus);
/// assert!(field.leave_on_commit);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct NumField<
    Src = StateId<NumFieldState>,
    Stp = Option<Steps>,
    OnCom = (),
    Blk = bool,
    Stl = bool,
> {
    /// Window-scoped numeric editing state handle or lens.
    pub source: Src,
    /// Declared single-line text style (`TextOverflow::Visible`, ideally
    /// `TextShaping::Numeric` for zero-shape zero-allocation stepping).
    pub style: StyleId,
    /// Optional tick schedule (static or reactive cell lens). No default tick
    /// schedule is assumed.
    pub steps: Stp,
    /// Optional inclusive `(min, max)` clamp bounds.
    pub clamp: Option<(Fixed, Fixed)>,
    /// Whether to draw inline `−`/`+` [`Part::MICRO_KEY`] stepper buttons when
    /// width permits.
    pub stepper: bool,
    /// Action fired with the committed [`Fixed`] value on valid Enter or step.
    pub on_commit: OnCom,
    /// Select the whole text when the field gains focus so typing replaces it.
    pub select_on_focus: bool,
    /// Entry-mode focus lifecycle: `↑`/`↓` and the stepper edit the draft
    /// (they commit nothing), Enter commits and clears focus, Escape and an
    /// uncommitted `FocusLost` revert. Without it every step commits at once.
    pub leave_on_commit: bool,
    /// Visual-only blocked look (`State::Blocked` + muted ink) while staying
    /// interactive.
    pub blocked: Blk,
    /// Stale-source indicator: draws digits in [`Token::MutedDim`] ink.
    pub stale: Stl,
    /// Whether the field accepts focus and editing input.
    pub enabled: bool,
    /// Optional explicit preferred logical width override.
    pub width: Option<f32>,
    /// Optional explicit fixed character count for sizing (overrides
    /// clamp-derived character width).
    pub fixed_chars: Option<u8>,
}

impl NumField<StateId<NumFieldState>, Option<Steps>, (), bool, bool> {
    /// A numeric field bound to a standalone `StateId<NumFieldState>`.
    #[must_use]
    pub const fn new(state: StateId<NumFieldState>, style: StyleId) -> Self {
        Self {
            source: state,
            style,
            steps: None,
            clamp: None,
            stepper: false,
            on_commit: (),
            select_on_focus: false,
            leave_on_commit: false,
            blocked: false,
            stale: false,
            enabled: true,
            width: None,
            fixed_chars: None,
        }
    }

    /// A numeric field bound to a [`NumFieldState`] through a [`StateId`],
    /// [`Lens`], or [`LensAtMut`].
    #[must_use]
    pub const fn of<Src: NumFieldSource>(
        source: Src,
        style: StyleId,
    ) -> NumField<Src, Option<Steps>, (), bool, bool> {
        NumField {
            source,
            style,
            steps: None,
            clamp: None,
            stepper: false,
            on_commit: (),
            select_on_focus: false,
            leave_on_commit: false,
            blocked: false,
            stale: false,
            enabled: true,
            width: None,
            fixed_chars: None,
        }
    }
}

impl<Src, Stp, OnCom, Blk, Stl> NumField<Src, Stp, OnCom, Blk, Stl> {
    /// Bind a static [`Steps`] tick schedule.
    #[must_use]
    pub fn steps(self, steps: Steps) -> NumField<Src, Steps, OnCom, Blk, Stl> {
        NumField {
            source: self.source,
            style: self.style,
            steps,
            clamp: self.clamp,
            stepper: self.stepper,
            on_commit: self.on_commit,
            select_on_focus: self.select_on_focus,
            leave_on_commit: self.leave_on_commit,
            blocked: self.blocked,
            stale: self.stale,
            enabled: self.enabled,
            width: self.width,
            fixed_chars: self.fixed_chars,
        }
    }

    /// Bind a static or reactive [`StepsSource`] (for example a `Lens` into a
    /// contract's `Local<Steps>` or `Local<Option<Steps>>`).
    #[must_use]
    pub fn steps_of<S: StepsSource>(self, steps: S) -> NumField<Src, S, OnCom, Blk, Stl> {
        NumField {
            source: self.source,
            style: self.style,
            steps,
            clamp: self.clamp,
            stepper: self.stepper,
            on_commit: self.on_commit,
            select_on_focus: self.select_on_focus,
            leave_on_commit: self.leave_on_commit,
            blocked: self.blocked,
            stale: self.stale,
            enabled: self.enabled,
            width: self.width,
            fixed_chars: self.fixed_chars,
        }
    }

    /// Set inclusive `(min, max)` bounds.
    ///
    /// Also derives the field's fixed sizing width from the wider of `min` and
    /// `max` unless [`Self::fixed_chars`] or [`Self::width`] is set.
    ///
    /// Bounds are often run-time data (a risk limit, buying power), so a bad
    /// pair stops nothing: `min > max` keeps `max` alone (`(max, max)`, the
    /// stricter cap). A bound that is no number (`scale > MAX_SCALE`) is a
    /// bug: a debug build stops on it, a release build drops the clamp.
    #[must_use]
    pub const fn clamp(mut self, min: Fixed, max: Fixed) -> Self {
        let numbers = min.scale <= MAX_SCALE && max.scale <= MAX_SCALE;
        debug_assert!(
            numbers,
            "NumField clamp bounds must have scale <= MAX_SCALE"
        );
        if !numbers {
            self.clamp = None;
            return self;
        }
        let ordered = !matches!(cmp_fixed(min, max), Some(Ordering::Greater));
        self.clamp = Some(if ordered { (min, max) } else { (max, max) });
        self
    }

    /// Show inline `−`/`+` [`Part::MICRO_KEY`] stepper buttons inside the field
    /// whenever width permits (automatically hidden at narrow width while
    /// `↑`/`↓` still step).
    #[must_use]
    pub const fn stepper(mut self, stepper: bool) -> Self {
        self.stepper = stepper;
        self
    }

    /// Action fired with the committed [`Fixed`] value on valid Enter or step.
    #[must_use]
    pub fn on_commit<C: NumCommit>(self, on_commit: C) -> NumField<Src, Stp, C, Blk, Stl> {
        NumField {
            source: self.source,
            style: self.style,
            steps: self.steps,
            clamp: self.clamp,
            stepper: self.stepper,
            on_commit,
            select_on_focus: self.select_on_focus,
            leave_on_commit: self.leave_on_commit,
            blocked: self.blocked,
            stale: self.stale,
            enabled: self.enabled,
            width: self.width,
            fixed_chars: self.fixed_chars,
        }
    }

    /// Select the whole text when the field gains focus so typing replaces it.
    #[must_use]
    pub const fn select_on_focus(mut self, select: bool) -> Self {
        self.select_on_focus = select;
        self
    }

    /// Clear focus (`Lease::focus(None)`) on Enter commit, and revert dirty
    /// edits on Escape (clearing focus) or uncommitted `FocusLost`. With it,
    /// `↑`/`↓` and the stepper edit the draft like typing (Enter commits the
    /// stepped value once; Escape or a blur reverts it); without it each
    /// step commits at once through `on_commit`.
    #[must_use]
    pub const fn leave_on_commit(mut self, leave: bool) -> Self {
        self.leave_on_commit = leave;
        self
    }

    /// Shorthand for entry mode: sets both [`Self::select_on_focus`] and
    /// [`Self::leave_on_commit`].
    #[must_use]
    pub const fn entry(mut self, entry: bool) -> Self {
        self.select_on_focus = entry;
        self.leave_on_commit = entry;
        self
    }

    /// Visual-only blocked look (`State::Blocked` + muted ink), from any
    /// [`BoolSource`] (a `bool`, or a lens over a `bool` cell, read in
    /// `Paint`). The field remains interactive.
    #[must_use]
    pub fn blocked<B: BoolSource>(self, blocked: B) -> NumField<Src, Stp, OnCom, B, Stl> {
        NumField {
            source: self.source,
            style: self.style,
            steps: self.steps,
            clamp: self.clamp,
            stepper: self.stepper,
            on_commit: self.on_commit,
            select_on_focus: self.select_on_focus,
            leave_on_commit: self.leave_on_commit,
            blocked,
            stale: self.stale,
            enabled: self.enabled,
            width: self.width,
            fixed_chars: self.fixed_chars,
        }
    }

    /// Stale-source indicator (`Token::MutedDim` text ink), from any
    /// [`BoolSource`] (a `bool`, or a lens over a `bool` cell, read in
    /// `Paint`).
    #[must_use]
    pub fn stale<S: BoolSource>(self, stale: S) -> NumField<Src, Stp, OnCom, Blk, S> {
        NumField {
            source: self.source,
            style: self.style,
            steps: self.steps,
            clamp: self.clamp,
            stepper: self.stepper,
            on_commit: self.on_commit,
            select_on_focus: self.select_on_focus,
            leave_on_commit: self.leave_on_commit,
            blocked: self.blocked,
            stale,
            enabled: self.enabled,
            width: self.width,
            fixed_chars: self.fixed_chars,
        }
    }

    /// Enable or disable the field.
    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Override preferred logical width under loose/unbounded constraints.
    #[must_use]
    pub const fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// Explicit fixed character count used for sizing (`1..=NUM_TEXT_CAP`),
    /// overriding clamp-derived width.
    #[must_use]
    pub const fn fixed_chars(mut self, chars: u8) -> Self {
        self.fixed_chars = Some(chars);
        self
    }
}

impl<Src, Stp, OnCom, Blk, Stl> Widget for NumField<Src, Stp, OnCom, Blk, Stl>
where
    Src: NumFieldSource,
    Stp: StepsSource,
    OnCom: NumCommit,
    Blk: BoolSource,
    Stl: BoolSource,
{
    type Body = NumFieldBody<Src, Stp, OnCom, Blk, Stl>;

    fn spec(&self) -> MountSpec {
        let mut flags = NodeFlags::POINTER | NodeFlags::CURSOR;
        if self.enabled {
            // A click focuses the field (`CLICK_FOCUS`). A field that leaves
            // on commit (entry mode) also leaves on a primary press outside it
            // that focuses nothing (`BLUR_OUTSIDE`), reverting the draft; a press
            // on its own stepper keys lands on this node and keeps the focus.
            flags |= NodeFlags::FOCUSABLE | NodeFlags::CLICK_FOCUS | NodeFlags::TEXT_ENTRY;
            if self.leave_on_commit {
                flags |= NodeFlags::BLUR_OUTSIDE;
            }
            if self.stepper {
                flags |= NodeFlags::GESTURES;
            }
        }
        // The reserve covers what `NumFieldBody::paint` draws, in order (the
        // allocation test holds `over_reserve` at 0):
        // 1. origin_row quads: SUNKEN + FIELD_RING + optional 2 * MICRO_KEY
        // 2. origin_row glyphs (when stepper): "-" run (1) + "+" run (1)
        // 3. inner_row: selection quad (1) + text glyph run (NUM_TEXT_CAP) + caret quad (1)
        let chassis = Part::SUNKEN.chassis();
        let extra_quads = Part::FIELD_RING.cap()
            + if self.stepper {
                2 * Part::MICRO_KEY.cap()
            } else {
                0
            };
        let mut reserve = chassis.with_extra_quads(extra_quads);
        if self.stepper {
            reserve = reserve.glyph_run(1).glyph_run(1);
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "NUM_TEXT_CAP (48) fits u32"
        )]
        {
            reserve = reserve
                .records(KindId::Quad, 1)
                .glyph_run(NUM_TEXT_CAP as u32)
                .records(KindId::Quad, 1);
        }
        MountSpec {
            flags,
            reserve,
            rows: chassis.rows + 1,
            ..MountSpec::new(kinds::NUM_FIELD).segment(SegmentSpec {
                root: true,
                ..chassis.segment
            })
        }
    }

    fn make() -> Self::Body {
        NumFieldBody {
            over: false,
            dragging: false,
            focused: false,
            taken: false,
            focus_press: None,
            first_click_hold: false,
            entry_committed: false,
            typing: Typing::default(),
            hover_stepper: None,
            stepper_hold: None,
            last_shown_scroll: None,
            stops: NumStopCache::new(),
            #[cfg(debug_assertions)]
            mount_guard: None,
            marker: PhantomData,
        }
    }
}

/// Which inline stepper button is targeted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepDir {
    Down,
    Up,
}

/// Active pointer hold on an inline stepper micro key for auto-repeat.
#[derive(Debug, Clone, Copy)]
struct StepperHold {
    dir: StepDir,
    shift: bool,
    next_repeat: Instant,
    over: bool,
}

/// Shared layout geometry for one [`NumField`] box, computed identically in
/// `Paint`, `Props`, `event`, and `cursor`.
#[derive(Clone, Copy)]
struct NumFieldLayout {
    text_clip: [f32; 4],
    minus_rect: Option<[f32; 4]>,
    plus_rect: Option<[f32; 4]>,
}

impl NumFieldLayout {
    fn compute(
        size: Size,
        bay_insets: EdgeInsets,
        micro_min: Size,
        scale: f32,
        stepper_enabled: bool,
    ) -> Self {
        let left = snap(bay_insets.left.max(0.0), scale);
        let top = snap(bay_insets.top.max(0.0), scale);
        let full_right = snap((size.width - bay_insets.right.max(0.0)).max(left), scale);
        let bottom = snap((size.height - bay_insets.bottom.max(0.0)).max(top), scale);

        let avail_h = (size.height - 4.0).max(0.0);
        let key_h = snap(micro_min.height.min(avail_h).max(0.0), scale);
        let key_w = snap(micro_min.width.min(avail_h).max(key_h), scale);
        let key_y0 = snap(((size.height - key_h) * 0.5).max(0.0), scale);
        let key_pad_r = snap(key_y0.max(2.0).min(bay_insets.right.max(2.0)), scale);
        let plus_x0 = snap(size.width - key_pad_r - key_w, scale);
        let minus_x0 = snap(plus_x0 - STEPPER_GAP - key_w, scale);
        let stepper_text_right = snap((minus_x0 - STEPPER_GAP).max(left), scale);

        // One device pixel of slack: each edge above is snapped, so a field
        // Measure sized to exactly `MIN_TEXT_ROOM` can come out a pixel short.
        let show_stepper = stepper_enabled
            && key_w > 0.0
            && key_h > 0.0
            && (stepper_text_right - left) >= MIN_TEXT_ROOM - 1.0 / scale;

        if show_stepper {
            Self {
                text_clip: [left, top, stepper_text_right, bottom],
                minus_rect: Some([minus_x0, key_y0, minus_x0 + key_w, key_y0 + key_h]),
                plus_rect: Some([plus_x0, key_y0, plus_x0 + key_w, key_y0 + key_h]),
            }
        } else {
            Self {
                text_clip: [left, top, full_right, bottom],
                minus_rect: None,
                plus_rect: None,
            }
        }
    }

    fn hit_stepper(&self, at: Point) -> Option<StepDir> {
        if let Some(r) = self.minus_rect
            && inside_rect(at, r)
        {
            return Some(StepDir::Down);
        }
        if let Some(r) = self.plus_rect
            && inside_rect(at, r)
        {
            return Some(StepDir::Up);
        }
        None
    }

    fn inner_width(&self) -> f32 {
        (self.text_clip[2] - self.text_clip[0]).max(0.0)
    }
}

/// Inline stack caret-stop cache for [`NumFieldBody`].
///
/// Uses [`kui_text::NumericFace::place`] directly on the stack (zero shapes,
/// zero heap allocations) whenever the style has a landed numeric table and all
/// bytes are in `NumericFace::ALPHABET`; falls back to [`TextEngine::shape`]
/// only for non-numeric styles or non-numeric pasted text.
struct NumStopCache {
    stops: [f32; NUM_TEXT_CAP + 1],
    bytes: [u8; NUM_TEXT_CAP + 1],
    len: u8,
    text_w: f32,
    line_h: f32,
    fallback_stops: Vec<f32>,
    fallback_bytes: Vec<u32>,
}

impl NumStopCache {
    const fn new() -> Self {
        Self {
            stops: [0.0; NUM_TEXT_CAP + 1],
            bytes: [0; NUM_TEXT_CAP + 1],
            len: 1,
            text_w: 0.0,
            line_h: 0.0,
            fallback_stops: Vec::new(),
            fallback_bytes: Vec::new(),
        }
    }

    fn reset_empty(&mut self, line_h: f32) {
        self.stops[0] = 0.0;
        self.bytes[0] = 0;
        self.len = 1;
        self.text_w = 0.0;
        self.line_h = line_h;
    }

    fn ensure(
        &mut self,
        engine: &mut TextEngine,
        text: &str,
        style: StyleId,
        scale: f32,
    ) -> (f32, f32) {
        if text.is_empty() {
            let line_h = engine
                .line_box(style, scale)
                .map_or(0.0, |line| line.height / scale);
            self.reset_empty(line_h);
            return (0.0, line_h);
        }

        // Fast path: landed TL4 NumericFace table on the stack (0 shapes, 0 allocs).
        if text.len() <= NUM_TEXT_CAP
            && let Some((text_style, NumericStatus::Ready(table))) = engine.numeric_status(style)
            && text_style.shape.shaping == TextShaping::Numeric
            && text_style.shape.max_lines == 1
            && text_style.shape.letter_spacing == 0.0
            && table.accepted != 0
        {
            let device_size = text_style.font_size * scale;
            let mut placed = [GlyphPlace::default(); NUM_TEXT_CAP];
            if let Some(right) = table.place(text.as_bytes(), device_size, &mut placed) {
                let snap_pitch = scale < SNAP_PITCH_BELOW_SCALE && device_size <= SNAP_PITCH_MAX_PX;
                self.stops[0] = 0.0;
                self.bytes[0] = 0;
                let mut pen = 0.0_f32;
                let mut max_right = 0.0_f32;
                for (i, slot) in placed[..text.len()].iter().enumerate() {
                    let w = if snap_pitch {
                        if slot.w > 0.0 {
                            slot.w.round().max(1.0)
                        } else {
                            0.0
                        }
                    } else {
                        slot.w
                    };
                    pen += w;
                    max_right = max_right.max(pen);
                    self.stops[i + 1] = pen;
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "i + 1 <= NUM_TEXT_CAP (48) fits u8"
                    )]
                    {
                        self.bytes[i + 1] = (i + 1) as u8;
                    }
                }
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "text.len() + 1 <= NUM_TEXT_CAP + 1 (49) fits u8"
                )]
                {
                    self.len = (text.len() + 1) as u8;
                }
                let right_px = if snap_pitch { max_right } else { right };
                let line_height_px = device_size * text_style.shape.line_height;
                self.text_w = right_px.ceil() / scale;
                self.line_h = line_height_px.ceil() / scale;
                return (self.text_w, self.line_h);
            }
        }

        // Fallback path for non-numeric styles or non-numeric pasted text.
        let Some(shaped) = engine.shape(text, style, None, scale) else {
            let line_h = engine
                .line_box(style, scale)
                .map_or(0.0, |line| line.height / scale);
            self.reset_empty(line_h);
            return (0.0, line_h);
        };
        shaped.caret_stops(text, &mut self.fallback_stops, &mut self.fallback_bytes);
        let count = self
            .fallback_stops
            .len()
            .min(self.fallback_bytes.len())
            .min(NUM_TEXT_CAP + 1);
        if count == 0 {
            let line_h = engine
                .line_box(style, scale)
                .map_or(0.0, |line| line.height / scale);
            self.reset_empty(line_h);
            return (0.0, line_h);
        }
        for i in 0..count {
            self.stops[i] = self.fallback_stops[i];
            self.bytes[i] = u8::try_from(self.fallback_bytes[i]).unwrap_or(u8::MAX);
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "count <= NUM_TEXT_CAP + 1 (49) fits u8"
        )]
        {
            self.len = count as u8;
        }
        let last_stop = self.stops[count - 1];
        let text_w = shaped.size().width.max(last_stop) / scale;
        let line_h = engine
            .line_box(style, scale)
            .map_or(0.0, |line| line.height / scale);
        self.text_w = text_w;
        self.line_h = line_h;
        (text_w, line_h)
    }

    fn stop_px_for_byte(&self, target_byte: usize) -> f32 {
        let len = self.len as usize;
        if len == 0 {
            return 0.0;
        }
        let target = u8::try_from(target_byte).unwrap_or(u8::MAX);
        let bytes = &self.bytes[..len];
        let idx = match bytes.binary_search(&target) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        self.stops[idx.min(len - 1)]
    }

    fn byte_for_stop_px(&self, target_px: f32) -> u8 {
        let len = self.len as usize;
        if len == 0 {
            return 0;
        }
        let stops = &self.stops[..len];
        let mut best = 0usize;
        let mut best_dist = f32::INFINITY;
        for (idx, &x) in stops.iter().enumerate() {
            let dist = (x - target_px).abs();
            if dist < best_dist {
                best_dist = dist;
                best = idx;
            }
        }
        self.bytes[best]
    }
}

type NumFieldMarker<Src, Stp, OnCom, Blk, Stl> = PhantomData<fn() -> (Src, Stp, OnCom, Blk, Stl)>;

/// [`NumField`]'s body: transient pointer, hover, focus, and stepper-hold state
/// plus stack caret stops (`0` steady allocations).
pub struct NumFieldBody<Src, Stp = Option<Steps>, OnCom = (), Blk = bool, Stl = bool> {
    over: bool,
    dragging: bool,
    focused: bool,
    taken: bool,
    /// The stamp of the pointer press that gave the focus in entry mode: that
    /// press's own primary `Down` (same stamp) keeps the select-all instead of
    /// placing the caret. A right click's focus never matches a later left
    /// click, and the next primary `Down` takes it either way.
    focus_press: Option<Instant>,
    first_click_hold: bool,
    entry_committed: bool,
    /// What the user typed or stepped since the field took the focus, for
    /// Undo: a revert takes it back.
    typing: Typing,
    hover_stepper: Option<StepDir>,
    stepper_hold: Option<StepperHold>,
    /// The scroll offset Paint last wrote, and the source it wrote it to: a
    /// node bound to another state writes again (its state holds another
    /// offset).
    last_shown_scroll: Option<(Src, f32)>,
    stops: NumStopCache,
    #[cfg(debug_assertions)]
    mount_guard: Option<MountGuard>,
    marker: NumFieldMarker<Src, Stp, OnCom, Blk, Stl>,
}

impl<Src, Stp, OnCom, Blk, Stl> NumFieldBody<Src, Stp, OnCom, Blk, Stl> {
    /// Whether Paint last wrote `scroll_x` (bit for bit) to `source`'s state.
    fn shown_scroll_is(&self, source: Src, scroll_x: f32) -> bool
    where
        Src: PartialEq,
    {
        self.last_shown_scroll
            .as_ref()
            .is_some_and(|(at, prev)| *at == source && prev.to_bits() == scroll_x.to_bits())
    }

    /// Whether this numeric field currently has keyboard focus.
    #[must_use]
    pub const fn is_focused(&self) -> bool {
        self.focused
    }

    const fn bay_state(&self, enabled: bool, blocked: bool) -> State {
        if !enabled {
            State::Disabled
        } else if blocked {
            State::Blocked
        } else if self.over && self.hover_stepper.is_none() {
            State::Hover
        } else {
            State::Idle
        }
    }

    fn stepper_state(&self, dir: StepDir, enabled: bool, blocked: bool) -> State {
        if !enabled {
            State::Disabled
        } else if blocked {
            State::Blocked
        } else if self.stepper_hold.is_some_and(|h| h.dir == dir && h.over) {
            State::Pressed
        } else if self.hover_stepper == Some(dir) {
            State::Hover
        } else {
            State::Idle
        }
    }

    /// Snapshot of transient visual inputs used to decide whether an event
    /// needs a repaint.
    fn visual_key(&self, enabled: bool) -> (bool, bool, Option<StepDir>, Option<(StepDir, bool)>) {
        (
            self.over && enabled,
            self.focused && enabled,
            self.hover_stepper.filter(|_| enabled),
            self.stepper_hold
                .filter(|_| enabled)
                .map(|h| (h.dir, h.over)),
        )
    }

    fn ensure_stops_from_lease(
        &mut self,
        lease: &mut Lease<'_>,
        source: Src,
        style: StyleId,
        scale: f32,
    ) -> Option<(f32, NumSelection, f32)>
    where
        Src: NumFieldSource,
    {
        let (draft, sel, old_scroll) = {
            let state = source.get(lease)?;
            let val = state.get(lease);
            (val.draft, val.selection, val.scroll_x())
        };
        let text_w = match lease.text_mut() {
            Some(engine) => self.stops.ensure(engine, draft.as_str(), style, scale).0,
            None => {
                self.stops.reset_empty(0.0);
                0.0
            }
        };
        Some((text_w, sel, old_scroll))
    }

    fn sync_scroll_after_event(
        &mut self,
        lease: &mut Lease<'_>,
        source: Src,
        style: StyleId,
        layout: NumFieldLayout,
        scale: f32,
    ) where
        Src: NumFieldSource,
    {
        let inner_w = layout.inner_width();
        let Some((text_w, sel, old_scroll)) =
            self.ensure_stops_from_lease(lease, source, style, scale)
        else {
            return;
        };
        let caret_x = self.stops.stop_px_for_byte(sel.head as usize) / scale;
        let new_scroll = keep_caret_visible(old_scroll, caret_x, text_w, inner_w);
        if old_scroll.to_bits() != new_scroll.to_bits() {
            let _ = source.update(lease, |field, marks| {
                field.value.edit(marks, |v| v.set_scroll_x(new_scroll));
            });
        }
    }

    fn pointer_select(
        &mut self,
        lease: &mut Lease<'_>,
        source: Src,
        style: StyleId,
        layout: NumFieldLayout,
        at_x: f32,
        extend: bool,
    ) where
        Src: NumFieldSource,
    {
        let scale = lease.scale();
        let inner_w = layout.inner_width();
        let Some((text_w, sel, old_scroll)) =
            self.ensure_stops_from_lease(lease, source, style, scale)
        else {
            return;
        };
        let cur_caret_x = self.stops.stop_px_for_byte(sel.head as usize) / scale;
        let eff_scroll = keep_caret_visible(old_scroll, cur_caret_x, text_w, inner_w);
        let local_x = (at_x - layout.text_clip[0] + eff_scroll).max(0.0);
        let byte = self.stops.byte_for_stop_px(local_x * scale);
        let new_sel = if extend {
            NumSelection {
                anchor: sel.anchor,
                head: byte,
            }
        } else {
            NumSelection::caret(byte)
        };
        let new_caret_x = self.stops.stop_px_for_byte(new_sel.head as usize) / scale;
        let new_scroll = keep_caret_visible(eff_scroll, new_caret_x, text_w, inner_w);
        if new_sel != sel || new_scroll.to_bits() != old_scroll.to_bits() {
            let _ = source.update(lease, |field, marks| {
                field.value.edit(marks, |v| {
                    v.selection = new_sel.clamp_to(&v.draft);
                    v.set_scroll_x(new_scroll);
                });
            });
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "stepping updates state, syncs scroll, and fires on_commit directly"
    )]
    fn apply_step(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        steps_src: Stp,
        clamp: Option<(Fixed, Fixed)>,
        style: StyleId,
        layout: NumFieldLayout,
        on_commit: OnCom,
        dir: StepDir,
        shift: bool,
        entry: bool,
    ) where
        Src: NumFieldSource,
        Stp: StepsSource,
        OnCom: NumCommit,
    {
        let steps = steps_src.get(cx.lease());
        // A step starts from the draft when it parses, else from the app's
        // value, `live` (a dirty field's `value` can be older than an app
        // write). `valid`: the draft is one Enter would commit.
        let start = {
            let lease = cx.lease();
            source.get(lease).map(|state| {
                let v = state.get(lease);
                let parsed = if v.dirty {
                    parse_fixed(v.draft.as_str())
                } else {
                    None
                };
                let valid =
                    parsed.is_some() && validate_draft(v.draft.as_str(), steps, clamp).is_ok();
                (parsed.unwrap_or(v.live), valid)
            })
        };
        let Some((base, valid)) = start else {
            return;
        };
        let delta = match (dir, shift) {
            (StepDir::Up, false) => 1,
            (StepDir::Up, true) => 5,
            (StepDir::Down, false) => -1,
            (StepDir::Down, true) => -5,
        };
        let next = step_value(base, delta, steps, clamp);
        let scale = cx.lease().scale();
        if entry {
            // Entry mode: a step edits the draft as typing does; only Enter
            // commits, and Escape or a blur reverts it.
            let drafts = source
                .update(cx.lease(), |field, marks| {
                    field.value.edit_if(marks, |v| {
                        let changed = v.step_draft(next, steps, clamp);
                        (v.dirty.then_some(changed), changed)
                    })
                })
                .flatten();
            match drafts {
                Some(true) => self.typing.edited(cx),
                Some(false) => {}
                None => self.typing.settled(cx),
            }
            self.sync_scroll_after_event(cx.lease(), source, style, layout, scale);
            return;
        }
        // F-645 (a): a step commits only when it moves the app's value or
        // commits a valid draft. A press at a clamp wall on a clean field
        // leaves `next` equal to `live`, so it fires nothing; a draft the
        // step throws away (no number, off the grid, out of range) fires
        // only if the value moved.
        let (commits, dropped) = source
            .update(cx.lease(), |field, marks| {
                field.value.edit_if(marks, |v| {
                    debug_assert!(
                        v.dirty || v.live == v.value,
                        "a clean field's live value is its committed value"
                    );
                    let commits = valid || v.live != next;
                    let dropped = v.dirty && !commits;
                    let changed = v.commit_clean(next);
                    ((commits, dropped), changed)
                })
            })
            .unwrap_or_default();
        self.sync_scroll_after_event(cx.lease(), source, style, layout, scale);
        if commits {
            self.typing
                .told(cx, true, |lease| on_commit.fire(lease, next));
        } else if dropped {
            self.typing.settled(cx);
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "editing applies command directly onto inline NumText and validates against live Steps"
    )]
    fn apply_text_command(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        steps_src: Stp,
        clamp: Option<(Fixed, Fixed)>,
        style: StyleId,
        layout: NumFieldLayout,
        cmd: TextCommand,
    ) -> bool
    where
        Src: NumFieldSource,
        Stp: StepsSource,
    {
        let steps = steps_src.get(cx.lease());
        let scale = cx.lease().scale();
        let result = source.update(cx.lease(), |field, marks| {
            field.value.edit_if(marks, |v| {
                let before = *v;
                let sel = v.selection.clamp_to(&v.draft);
                let handled = apply_num_command(&mut v.draft, &mut v.selection, sel, cmd);
                if !handled {
                    return (None, false);
                }
                let edited = v.draft != before.draft;
                if edited {
                    v.dirty = true;
                    v.error = validate_draft(v.draft.as_str(), steps, clamp).err();
                    if v.draft.is_empty() {
                        v.scroll_x = 0.0;
                    }
                }
                (Some(edited), *v != before)
            })
        });
        let Some(Some(edited)) = result else {
            return false;
        };
        if edited {
            self.typing.edited(cx);
        }
        self.sync_scroll_after_event(cx.lease(), source, style, layout, scale);
        true
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "insert writes directly into inline NumText and validates against live Steps"
    )]
    fn apply_insert(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        steps_src: Stp,
        clamp: Option<(Fixed, Fixed)>,
        style: StyleId,
        layout: NumFieldLayout,
        insert: &str,
    ) -> bool
    where
        Src: NumFieldSource,
        Stp: StepsSource,
    {
        let steps = steps_src.get(cx.lease());
        let scale = cx.lease().scale();
        let inserted = source
            .update(cx.lease(), |field, marks| {
                field.value.edit_if(marks, |v| {
                    let before = *v;
                    let range = v.selection.clamp_to(&v.draft).range();
                    let Some(new_pos) = v.draft.replace_range(range, insert) else {
                        return (false, false);
                    };
                    v.selection = NumSelection::caret(new_pos);
                    v.dirty = true;
                    v.error = validate_draft(v.draft.as_str(), steps, clamp).err();
                    (true, *v != before)
                })
            })
            .unwrap_or(false);
        if inserted {
            self.typing.edited(cx);
            self.sync_scroll_after_event(cx.lease(), source, style, layout, scale);
        }
        inserted
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "key-down dispatch routes arrows, Enter, Escape, commands, and numeric characters"
    )]
    fn handle_key_down(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        steps_src: Stp,
        clamp: Option<(Fixed, Fixed)>,
        style: StyleId,
        layout: NumFieldLayout,
        leave_on_commit: bool,
        on_commit: OnCom,
        key: Key,
        repeat: bool,
        modifiers: Modifiers,
        text: &str,
        command: Option<TextCommand>,
    ) -> Handled
    where
        Src: NumFieldSource,
        Stp: StepsSource,
        OnCom: NumCommit,
    {
        self.focus_press = None;

        // 1. Up/Down (and Shift+Up/Down) step the value by 1 or 5 ticks.
        if (key == Key::Named(NamedKey::ArrowUp) || key == Key::Named(NamedKey::ArrowDown))
            && (modifiers.is_empty() || modifiers == Modifiers::SHIFT)
        {
            let dir = if key == Key::Named(NamedKey::ArrowUp) {
                StepDir::Up
            } else {
                StepDir::Down
            };
            self.apply_step(
                cx,
                source,
                steps_src,
                clamp,
                style,
                layout,
                on_commit,
                dir,
                modifiers.contains(Modifiers::SHIFT),
                leave_on_commit,
            );
            return Handled::Yes;
        }

        // 2. Bare Enter commits if valid (and clears focus in entry mode).
        //    Outside a sheet or alert it never reaches a default button;
        //    inside one a clean commit passes it on, so the same press
        //    presses the default with the new number in. Held repeats fire
        //    nothing.
        if key == Key::Named(NamedKey::Enter) && modifiers.is_empty() {
            if !repeat {
                let (steps, draft) = {
                    let lease = cx.lease();
                    let steps = steps_src.get(lease);
                    let draft = source.get(lease).map(|state| state.get(lease).draft);
                    (steps, draft)
                };
                if let Some(draft) = draft {
                    match validate_draft(draft.as_str(), steps, clamp) {
                        Ok(committed) => {
                            let scale = cx.lease().scale();
                            let _ = source.update(cx.lease(), |field, marks| {
                                field.value.edit_if(marks, |v| {
                                    let changed = v.commit_clean(committed);
                                    ((), changed)
                                });
                            });
                            self.sync_scroll_after_event(cx.lease(), source, style, layout, scale);
                            self.entry_committed = true;
                            self.typing
                                .told(cx, false, |lease| on_commit.fire(lease, committed));
                            if leave_on_commit {
                                cx.lease().focus(None);
                            }
                            if crate::popup::in_open_modal(cx) {
                                return Handled::No;
                            }
                        }
                        Err(err) => {
                            let _ = source.update(cx.lease(), |field, marks| {
                                field.value.edit_if(marks, |v| {
                                    let changed = v.error != Some(err);
                                    v.error = Some(err);
                                    ((), changed)
                                });
                            });
                        }
                    }
                }
            }
            return Handled::Yes;
        }

        // 3. Bare Escape reverts dirty edits and clears focus in entry mode.
        //    In a sheet or alert, one with nothing to put back is the modal's:
        //    it asks it.
        if key == Key::Named(NamedKey::Escape) && modifiers.is_empty() {
            let dirty_or_err = {
                let lease = cx.lease();
                source.get(lease).is_some_and(|state| {
                    let v = state.get(lease);
                    v.dirty || v.error.is_some()
                })
            };
            if leave_on_commit && (dirty_or_err || !crate::popup::in_open_modal(cx)) {
                if !repeat {
                    self.entry_committed = false;
                    let _ = source.update(cx.lease(), |field, marks| {
                        field.value.edit_if(marks, |v| ((), v.revert_to_live()));
                    });
                    self.typing.settled(cx);
                    cx.lease().focus(None);
                }
                return Handled::Yes;
            }
            if dirty_or_err {
                if !repeat {
                    let _ = source.update(cx.lease(), |field, marks| {
                        field.value.edit_if(marks, |v| ((), v.revert_to_live()));
                    });
                    self.typing.settled(cx);
                }
                return Handled::Yes;
            }
            return Handled::No;
        }

        // 4. Horizontal caret movement, selection, and deletion commands.
        if let Some(cmd) = command.or_else(|| text_command(key, modifiers))
            && self.apply_text_command(cx, source, steps_src, clamp, style, layout, cmd)
        {
            return Handled::Yes;
        }

        // 5. Numeric characters only; letters and other characters return
        //    Handled::No, and key routers read `NodeFlags::TEXT_ENTRY` to
        //    tell that the focused field takes plain keys.
        if !text.is_empty()
            && !modifiers.contains(Modifiers::SUPER)
            && !modifiers.contains(Modifiers::CONTROL)
            && is_numeric_key_text(text)
        {
            let _ = self.apply_insert(cx, source, steps_src, clamp, style, layout, text);
            return Handled::Yes;
        }

        Handled::No
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "command handler routes SelectAll and Cut/Copy/Paste"
    )]
    fn handle_command(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        steps_src: Stp,
        clamp: Option<(Fixed, Fixed)>,
        style: StyleId,
        layout: NumFieldLayout,
        command: Command,
        text: &str,
        repeat: bool,
    ) -> Handled
    where
        Src: NumFieldSource,
        Stp: StepsSource,
    {
        match command {
            Command::SelectAll => {
                let _ = self.apply_text_command(
                    cx,
                    source,
                    steps_src,
                    clamp,
                    style,
                    layout,
                    TextCommand::SelectAll,
                );
                Handled::Yes
            }
            Command::Copy | Command::Cut => {
                let selected = {
                    let lease = cx.lease();
                    source.get(lease).and_then(|state| {
                        let s = state.get(lease).selected_text();
                        (!s.is_empty()).then(|| NumText::from_str_checked(s))?
                    })
                };
                match selected {
                    None => {
                        if !repeat {
                            cx.lease().beep();
                        }
                    }
                    Some(copied) => {
                        cx.lease().write_clipboard(copied.as_str());
                        if command == Command::Cut {
                            let _ = self.apply_text_command(
                                cx,
                                source,
                                steps_src,
                                clamp,
                                style,
                                layout,
                                TextCommand::Delete {
                                    dir: EditDirection::Backward,
                                    unit: EditUnit::Grapheme,
                                },
                            );
                        }
                    }
                }
                Handled::Yes
            }
            Command::Paste => {
                if !repeat
                    && (text.is_empty()
                        || !self.apply_insert(cx, source, steps_src, clamp, style, layout, text))
                {
                    cx.lease().beep();
                } else if repeat && !text.is_empty() {
                    let _ = self.apply_insert(cx, source, steps_src, clamp, style, layout, text);
                }
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
    /// Paint the inline `−` / `+` stepper micro keys on `origin_row` right
    /// after `Part::SUNKEN` + `Part::FIELD_RING` so all `origin_row` quads stay in
    /// one contiguous run matching [`NumField::spec`]'s reserve.
    #[expect(
        clippy::too_many_arguments,
        reason = "helper passes already-resolved paint recipes, rects, and flags from Paint"
    )]
    fn paint_stepper_keys(
        &self,
        cx: &mut PaintCx<'_>,
        look: Look,
        micro_recipe: &crate::feel::Recipe,
        style: StyleId,
        enabled: bool,
        blocked: bool,
        minus_rect: [f32; 4],
        plus_rect: [f32; 4],
    ) {
        let minus_state = self.stepper_state(StepDir::Down, enabled, blocked);
        let plus_state = self.stepper_state(StepDir::Up, enabled, blocked);
        let minus_ink = paint_part(
            cx,
            look,
            PartDraw::new(micro_recipe, minus_state, minus_rect),
        );
        let plus_ink = paint_part(cx, look, PartDraw::new(micro_recipe, plus_state, plus_rect));
        if minus_ink != Token::Clear {
            let center = [
                0.5 * (minus_rect[0] + minus_rect[2]),
                0.5 * (minus_rect[1] + minus_rect[3]),
            ];
            cx.text_str_unbounded(
                center,
                "-",
                style,
                Align2::CENTER_CENTER,
                look.paint(minus_ink),
            );
        }
        if plus_ink != Token::Clear {
            let center = [
                0.5 * (plus_rect[0] + plus_rect[2]),
                0.5 * (plus_rect[1] + plus_rect[3]),
            ];
            cx.text_str_unbounded(
                center,
                "+",
                style,
                Align2::CENTER_CENTER,
                look.paint(plus_ink),
            );
        }
    }
    /// Paint selection highlight, numeric text, and non-blinking caret on the
    /// clipped scroll row `inner_row`.
    #[expect(
        clippy::too_many_arguments,
        reason = "helper passes already-resolved paint inputs, text clip, and ink token from Paint"
    )]
    fn paint_inner_text(
        &mut self,
        cx: &mut PaintCx<'_>,
        look: Look,
        source: Src,
        style: StyleId,
        value: &NumFieldValue,
        text_clip: [f32; 4],
        scale: f32,
        focused: bool,
        text_ink: Token,
    ) where
        Src: NumFieldSource,
    {
        let [left, top, right, bottom] = text_clip;
        let inner_w = (right - left).max(0.0);
        let inner_h = (bottom - top).max(0.0);
        if inner_w <= 0.0 || inner_h <= 0.0 {
            if !cx.is_recheck() && !self.shown_scroll_is(source, 0.0) {
                self.last_shown_scroll = Some((source, 0.0));
                source.set_shown_scroll(cx, 0.0);
            }
            return;
        }

        let text = value.text();
        let selection = value.selection().clamp_to(&value.draft);
        let (text_w, line_h) = match cx.text_mut() {
            Some(engine) => self.stops.ensure(engine, text, style, scale),
            None => {
                self.stops.reset_empty(inner_h);
                (0.0, inner_h)
            }
        };

        let caret_dev = self.stops.stop_px_for_byte(selection.head as usize);
        let caret_pt = caret_dev / scale;
        let eff_scroll_x = keep_caret_visible(value.scroll_x(), caret_pt, text_w, inner_w);
        if !cx.is_recheck() && !self.shown_scroll_is(source, eff_scroll_x) {
            self.last_shown_scroll = Some((source, eff_scroll_x));
            source.set_shown_scroll(cx, eff_scroll_x);
        }

        let center_y = top + 0.5 * inner_h;
        let band_h = if line_h > 0.0 {
            line_h.min(inner_h)
        } else {
            inner_h
        };
        let band_top = snap(center_y - 0.5 * band_h, scale).max(top);
        let band_bottom = snap(band_top + band_h, scale).min(bottom);

        let sel_rect = if focused && !selection.is_caret() && !text.is_empty() {
            let range = selection.range();
            let sx0 = self.stops.stop_px_for_byte(range.start) / scale;
            let sx1 = self.stops.stop_px_for_byte(range.end) / scale;
            let (lo, hi) = if sx0 <= sx1 { (sx0, sx1) } else { (sx1, sx0) };
            (hi > lo).then_some([left + lo, band_top, left + hi, band_bottom])
        } else {
            None
        };

        let caret_w_px = (CARET_WIDTH_PT * scale).round().max(1.0);
        let scroll_px = (eff_scroll_x * scale).round();
        let inner_w_px = (inner_w * scale).round();
        let max_caret_px = (scroll_px + inner_w_px - caret_w_px).max(scroll_px);
        let caret_left_px = caret_dev.round().clamp(scroll_px, max_caret_px);
        let caret_rect = focused.then(|| {
            [
                left + caret_left_px / scale,
                band_top,
                left + (caret_left_px + caret_w_px) / scale,
                band_bottom,
            ]
        });

        let Some(inner_row) = cx.row(0) else {
            return;
        };
        cx.group(inner_row, |cx| {
            if let Some(rect) = sel_rect {
                cx.fill_rect(rect, look.paint(Token::AccentSoft));
            }
            if !text.is_empty() {
                cx.text_str_unbounded(
                    [left, center_y],
                    text,
                    style,
                    Align2::LEFT_CENTER,
                    look.paint(text_ink),
                );
            }
            if let Some(rect) = caret_rect {
                cx.fill_rect(rect, look.paint(Token::Accent));
            }
        });
    }
}

/// Apply one editing [`TextCommand`] in place onto `draft` and `selection`.
fn apply_num_command(
    draft: &mut NumText,
    selection: &mut NumSelection,
    sel: NumSelection,
    cmd: TextCommand,
) -> bool {
    let len = draft.len_u8();
    match cmd {
        TextCommand::SelectAll => {
            *selection = NumSelection::all(len);
            true
        }
        TextCommand::Move { dir, unit, extend } => {
            let backward = matches!(dir, EditDirection::Backward | EditDirection::Left);
            let target = match (backward, unit) {
                (true, EditUnit::Grapheme) => {
                    if !extend && !sel.is_caret() {
                        sel.range().start
                    } else {
                        draft.prev_boundary(sel.head as usize)
                    }
                }
                (false, EditUnit::Grapheme) => {
                    if !extend && !sel.is_caret() {
                        sel.range().end
                    } else {
                        draft.next_boundary(sel.head as usize)
                    }
                }
                (
                    true,
                    EditUnit::Word | EditUnit::Line | EditUnit::Paragraph | EditUnit::Document,
                ) => 0,
                (
                    false,
                    EditUnit::Word | EditUnit::Line | EditUnit::Paragraph | EditUnit::Document,
                ) => draft.len(),
            };
            #[expect(
                clippy::cast_possible_truncation,
                reason = "target <= NUM_TEXT_CAP (48) fits u8"
            )]
            let head = target as u8;
            *selection = if extend {
                NumSelection {
                    anchor: sel.anchor,
                    head,
                }
            } else {
                NumSelection::caret(head)
            };
            true
        }
        TextCommand::Delete { dir, unit } => {
            let backward = matches!(dir, EditDirection::Backward | EditDirection::Left);
            let range = if !sel.is_caret() {
                sel.range()
            } else if backward {
                let start = match unit {
                    EditUnit::Grapheme => draft.prev_boundary(sel.head as usize),
                    EditUnit::Word | EditUnit::Line | EditUnit::Paragraph | EditUnit::Document => 0,
                };
                start..(sel.head as usize)
            } else {
                let end = match unit {
                    EditUnit::Grapheme => draft.next_boundary(sel.head as usize),
                    EditUnit::Word | EditUnit::Line | EditUnit::Paragraph | EditUnit::Document => {
                        draft.len()
                    }
                };
                (sel.head as usize)..end
            };
            if let Some(pos) = draft.replace_range(range, "") {
                *selection = NumSelection::caret(pos);
            }
            true
        }
        _ => false,
    }
}

/// Read the active feel's `(bay_insets, micro_min)` untracked for event hit-testing.
fn field_metrics(lease: &Lease<'_>, look: Look) -> (EdgeInsets, Size) {
    look.feel_untracked(lease)
        .map_or((EdgeInsets::ZERO, Size::ZERO), |feel| {
            (
                feel.layout(Part::SUNKEN).insets,
                feel.layout(Part::MICRO_KEY).min,
            )
        })
}

#[inline]
const fn canonical_scroll(x: f32) -> f32 {
    if !x.is_finite() || x <= 0.0 { 0.0 } else { x }
}

#[must_use]
fn keep_caret_visible(scroll_x: f32, caret_x: f32, text_w: f32, inner_w: f32) -> f32 {
    let max_scroll = (text_w - inner_w).max(0.0);
    let mut s = canonical_scroll(scroll_x).min(max_scroll);
    let cx = if caret_x.is_finite() {
        caret_x.max(0.0)
    } else {
        0.0
    };
    if cx < s {
        s = cx;
    } else if cx > s + inner_w {
        s = cx - inner_w;
    }
    canonical_scroll(s).min(max_scroll)
}

fn inside(at: Point, size: Size) -> bool {
    at.x >= 0.0 && at.y >= 0.0 && at.x < size.width && at.y < size.height
}

fn inside_rect(at: Point, rect: [f32; 4]) -> bool {
    at.x >= rect[0] && at.y >= rect[1] && at.x < rect[2] && at.y < rect[3]
}

impl<Src, Stp, OnCom, Blk, Stl> Body for NumFieldBody<Src, Stp, OnCom, Blk, Stl>
where
    Src: NumFieldSource,
    Stp: StepsSource,
    OnCom: NumCommit,
    Blk: BoolSource,
    Stl: BoolSource,
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let field = rd.widget::<NumField<Src, Stp, OnCom, Blk, Stl>>();
        assert!(
            cx.text_style(field.style).is_none_or(|s| {
                s.shape.max_lines == 1 && s.shape.overflow != TextOverflow::Ellipsis
            }),
            "NumField requires a single-line StyleId that is never cut \
             (`TextStyle::default().max_lines(1).overflow(TextOverflow::Visible)`)"
        );
        let bay = field.look.layout(rd, Part::SUNKEN);
        let micro = field.look.layout(rd, Part::MICRO_KEY);
        let insets = bay.insets;

        // Size boundary: never read `NumFieldState`, `Steps`, `blocked`, or
        // `stale` in Measure so live app writes and schedule changes mark
        // Paint only (`0` Build/Measure/Place).
        let line = cx.text("", field.style);
        let preferred_h = (line.size.height + insets.top + insets.bottom)
            .max(bay.min.height)
            .max(MIN_FIELD_HEIGHT);

        let preferred_w = if let Some(explicit_w) = field.width {
            explicit_w
                .max(bay.min.width)
                .max(insets.left + insets.right)
        } else {
            let text_w = if let Some(chars) = field.fixed_chars {
                cx.text(NumText::zeros(chars).as_str(), field.style)
                    .size
                    .width
            } else if let Some((min, max)) = field.clamp {
                let min_w = cx
                    .text(parse::fixed_sizing_template(min).as_str(), field.style)
                    .size
                    .width;
                let max_w = cx
                    .text(parse::fixed_sizing_template(max).as_str(), field.style)
                    .size
                    .width;
                min_w.max(max_w)
            } else {
                cx.text(
                    NumText::zeros(DEFAULT_NUM_FIELD_CHARS).as_str(),
                    field.style,
                )
                .size
                .width
            };
            let content_w = if field.stepper {
                let avail_h = (preferred_h - 4.0).max(0.0);
                let key_h = micro.min.height.min(avail_h).max(0.0);
                let key_w = micro.min.width.min(avail_h).max(key_h);
                let key_pad_y = ((preferred_h - key_h) * 0.5).max(0.0);
                let key_pad_r = key_pad_y.max(2.0).min(insets.right.max(2.0));
                // `NumFieldLayout::compute` shows the keys only with
                // `MIN_TEXT_ROOM` of text room: keep at least that much, so
                // a short clamp range does not measure its own keys away.
                insets.left
                    + (text_w + CARET_WIDTH_PT).max(MIN_TEXT_ROOM)
                    + STEPPER_GAP
                    + key_w
                    + STEPPER_GAP
                    + key_w
                    + key_pad_r
            } else {
                insets.left + text_w + CARET_WIDTH_PT + insets.right
            };
            content_w.max(bay.min.width).max(insets.left + insets.right)
        };

        let size = cx
            .constraints()
            .constrain(Size::new(preferred_w, preferred_h));
        if let Some(first_baseline) = line.first_baseline {
            let inner_h = (size.height - insets.top - insets.bottom).max(0.0);
            let center_y = insets.top + 0.5 * inner_h;
            cx.set_baseline((center_y - 0.5 * line.size.height + first_baseline).max(0.0));
        }
        size
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let field = rd.widget::<NumField<Src, Stp, OnCom, Blk, Stl>>();
        #[cfg(debug_assertions)]
        {
            let key = std::ptr::from_ref(field.source.read(rd)) as usize;
            if self
                .mount_guard
                .as_ref()
                .is_none_or(|guard| guard.key != key)
            {
                self.mount_guard = None;
                let live = Arc::new(AtomicBool::new(true));
                field.source.claim_mount(cx, Arc::clone(&live));
                self.mount_guard = Some(MountGuard { key, live });
            }
        }
        field.source.set_placement(cx, cx.size(), cx.scale());
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let field = rd.widget::<NumField<Src, Stp, OnCom, Blk, Stl>>();
        let look = field.look;
        let bay_recipe = look.recipe(rd, Part::SUNKEN, Finish::Neutral);
        let micro_recipe = look.recipe(rd, Part::MICRO_KEY, Finish::Neutral);
        let value = field.source.read(rd).read(rd);
        let steps = field.steps.read(rd);
        let blocked = field.blocked.read_bool(rd);
        let is_stale = field.stale.read_bool(rd);

        if !field.enabled && !cx.is_recheck() {
            self.dragging = false;
            self.taken = false;
            self.first_click_hold = false;
            self.stepper_hold = None;
        }

        let size = cx.size();
        let scale = cx.scale();
        let focused = self.focused && field.enabled;
        let live_error = validate_draft(value.text(), steps, field.clamp).err();
        let ring = if live_error.is_some() {
            Some(look.recipe(rd, Part::FIELD_RING, Finish::Negative))
        } else if focused {
            Some(look.recipe(rd, Part::FIELD_RING, Finish::Neutral))
        } else {
            None
        };

        let bay_state = self.bay_state(field.enabled, blocked);
        let bay_part =
            PartDraw::new(bay_recipe, bay_state, [0.0, 0.0, size.width, size.height]).ring(ring);
        let _bay_ink = paint_part(cx, look, bay_part);

        // The rooms come from the look, as Measure, Props and the events
        // read them: a lent MICRO_KEY draws KEY's recipe in its own room.
        let layout = NumFieldLayout::compute(
            size,
            look.layout(rd, Part::SUNKEN).insets,
            look.layout(rd, Part::MICRO_KEY).min,
            scale,
            field.stepper,
        );

        if let (Some(minus_rect), Some(plus_rect)) = (layout.minus_rect, layout.plus_rect) {
            self.paint_stepper_keys(
                cx,
                look,
                micro_recipe,
                field.style,
                field.enabled,
                blocked,
                minus_rect,
                plus_rect,
            );
        }

        let text_ink = if !field.enabled || is_stale || blocked {
            Token::MutedDim
        } else {
            Token::TextStrong
        };
        self.paint_inner_text(
            cx,
            look,
            field.source,
            field.style,
            value,
            layout.text_clip,
            scale,
            focused,
            text_ink,
        );
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let field = rd.widget::<NumField<Src, Stp, OnCom, Blk, Stl>>();
        let state = field.source.read(rd);
        let placement = *rd.local(&state.placement);
        let shown_scroll = *rd.local(&state.shown_scroll_x);
        let bay_insets = field.look.layout(rd, Part::SUNKEN).insets;
        let micro_min = field.look.layout(rd, Part::MICRO_KEY).min;
        let Some(inner_row) = cx.row(0) else {
            return;
        };
        let layout = NumFieldLayout::compute(
            placement.size,
            bay_insets,
            micro_min,
            placement.scale,
            field.stepper,
        );
        let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
        let mut row = RowLocal::new(parent, RowKind::Scroll).with_translation(-shown_scroll, 0.0);
        row.params = layout.text_clip;
        cx.delta().write_row(inner_row, row);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one match arm per event kind, mirroring TextFieldBody::event"
    )]
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(field) = cx.widget::<NumField<Src, Stp, OnCom, Blk, Stl>>() else {
            return Handled::No;
        };
        let (
            source,
            style,
            steps_src,
            clamp,
            stepper,
            on_commit,
            select_on_focus,
            leave_on_commit,
            enabled,
            look,
        ) = (
            field.source,
            field.style,
            field.steps,
            field.clamp,
            field.stepper,
            field.on_commit,
            field.select_on_focus,
            field.leave_on_commit,
            field.enabled,
            field.look,
        );
        let size = cx.size();
        let scale = cx.lease().scale();
        let (bay_insets, micro_min) = field_metrics(cx.lease(), look);
        let layout = NumFieldLayout::compute(size, bay_insets, micro_min, scale, stepper);

        let before_vis = self.visual_key(enabled);
        if !enabled {
            self.dragging = false;
            self.first_click_hold = false;
            self.focus_press = None;
            self.stepper_hold = None;
        }

        let handled = match *event {
            Event::Enter => {
                self.over = true;
                Handled::No
            }
            Event::Leave => {
                self.over = false;
                self.hover_stepper = None;
                self.taken = false;
                Handled::No
            }
            Event::FocusGained { by, .. } => {
                debug_assert!(self.typing.is_empty(), "the blur settled it");
                self.focused = true;
                self.entry_committed = false;
                if enabled && select_on_focus {
                    let _ = source.update(cx.lease(), |field, marks| {
                        field.value.edit_if(marks, |v| {
                            let all = NumSelection::all(v.draft.len_u8());
                            let changed = v.selection != all;
                            v.selection = all;
                            ((), changed)
                        });
                    });
                    self.sync_scroll_after_event(cx.lease(), source, style, layout, scale);
                    self.focus_press = (by == FocusCause::Pointer).then(|| cx.stamp().os);
                } else {
                    self.focus_press = None;
                }
                Handled::No
            }
            Event::FocusLost => {
                self.focused = false;
                self.dragging = false;
                self.first_click_hold = false;
                self.focus_press = None;
                self.stepper_hold = None;
                if leave_on_commit && !self.entry_committed {
                    let _ = source.update(cx.lease(), |field, marks| {
                        field.value.edit_if(marks, |v| {
                            if v.dirty {
                                ((), v.revert_to_live())
                            } else {
                                ((), false)
                            }
                        });
                    });
                }
                self.entry_committed = false;
                self.typing.settled(cx);
                Handled::No
            }
            Event::Cancel => {
                self.dragging = false;
                self.taken = false;
                self.first_click_hold = false;
                self.focus_press = None;
                self.stepper_hold = None;
                Handled::No
            }
            Event::Down {
                button: PointerButton::Primary,
                at,
                modifiers,
            } => {
                self.over = inside(at, size);
                self.hover_stepper = layout.hit_stepper(at);
                if !enabled {
                    self.taken = true;
                    self.dragging = false;
                    self.first_click_hold = false;
                    self.stepper_hold = None;
                } else if let Some(dir) = layout.hit_stepper(at) {
                    self.focus_press = None;
                    self.dragging = false;
                    self.first_click_hold = false;
                    cx.capture();
                    let shift = modifiers.contains(Modifiers::SHIFT);
                    self.apply_step(
                        cx,
                        source,
                        steps_src,
                        clamp,
                        style,
                        layout,
                        on_commit,
                        dir,
                        shift,
                        leave_on_commit,
                    );
                    self.stepper_hold = Some(StepperHold {
                        dir,
                        shift,
                        next_repeat: cx.stamp().os + STEPPER_HOLD_DELAY,
                        over: true,
                    });
                } else if self.focus_press.take() == Some(cx.stamp().os) {
                    cx.capture();
                    self.dragging = false;
                    self.first_click_hold = true;
                } else {
                    cx.capture();
                    self.dragging = true;
                    self.first_click_hold = false;
                    self.pointer_select(
                        cx.lease(),
                        source,
                        style,
                        layout,
                        at.x,
                        modifiers.contains(Modifiers::SHIFT),
                    );
                }
                Handled::Yes
            }
            Event::Down { at, .. } => {
                self.over = inside(at, size);
                self.hover_stepper = layout.hit_stepper(at);
                Handled::No
            }
            Event::Move { at } => {
                self.over = inside(at, size);
                self.hover_stepper = layout.hit_stepper(at);
                if let Some(mut hold) = self.stepper_hold
                    && enabled
                {
                    hold.over = self.hover_stepper == Some(hold.dir);
                    if hold.over && cx.stamp().os >= hold.next_repeat {
                        hold.next_repeat = cx.stamp().os + STEPPER_REPEAT_INTERVAL;
                        self.stepper_hold = Some(hold);
                        self.apply_step(
                            cx,
                            source,
                            steps_src,
                            clamp,
                            style,
                            layout,
                            on_commit,
                            hold.dir,
                            hold.shift,
                            leave_on_commit,
                        );
                    } else {
                        self.stepper_hold = Some(hold);
                    }
                    Handled::Yes
                } else if self.dragging && enabled {
                    self.pointer_select(cx.lease(), source, style, layout, at.x, true);
                    Handled::Yes
                } else {
                    Handled::No
                }
            }
            Event::Up { button, at, .. } => {
                self.over = inside(at, size);
                self.hover_stepper = layout.hit_stepper(at);
                if button == PointerButton::Primary
                    && (self.dragging
                        || self.taken
                        || self.first_click_hold
                        || self.stepper_hold.is_some())
                {
                    self.dragging = false;
                    self.taken = false;
                    self.first_click_hold = false;
                    self.focus_press = None;
                    self.stepper_hold = None;
                    Handled::Yes
                } else {
                    Handled::No
                }
            }
            Event::LongPress {
                button: PointerButton::Primary,
                ..
            } => {
                if let Some(mut hold) = self.stepper_hold
                    && enabled
                    && hold.over
                    && cx.stamp().os >= hold.next_repeat
                {
                    hold.next_repeat = cx.stamp().os + STEPPER_REPEAT_INTERVAL;
                    self.stepper_hold = Some(hold);
                    self.apply_step(
                        cx,
                        source,
                        steps_src,
                        clamp,
                        style,
                        layout,
                        on_commit,
                        hold.dir,
                        hold.shift,
                        leave_on_commit,
                    );
                }
                Handled::Yes
            }
            Event::Click { button, .. } | Event::DragStart { button, .. }
                if button == PointerButton::Primary =>
            {
                Handled::Yes
            }
            Event::Key {
                key,
                pressed: true,
                repeat,
                modifiers,
                text,
                command,
            } if enabled => self.handle_key_down(
                cx,
                source,
                steps_src,
                clamp,
                style,
                layout,
                leave_on_commit,
                on_commit,
                key,
                repeat,
                modifiers,
                text,
                command,
            ),
            // Disabled too: it keeps the focus and the draft, which the Edit
            // menu still names.
            Event::Command {
                command: command @ (Command::Undo | Command::Redo),
                repeat,
                ..
            } => self.typing.command(cx, command, repeat, false),
            Event::Command {
                command,
                text,
                repeat,
            } if enabled => self.handle_command(
                cx, source, steps_src, clamp, style, layout, command, text, repeat,
            ),
            _ => Handled::No,
        };

        if self.visual_key(enabled) != before_vis {
            let node = cx.node();
            cx.lease().dirty(node, PAINT_LANE);
        }
        handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let field = cx.widget::<NumField<Src, Stp, OnCom, Blk, Stl>>()?;
        if !field.enabled {
            return None;
        }
        if self.hover_stepper.is_some() || self.stepper_hold.is_some() {
            Some(CursorIcon::Pointer)
        } else {
            Some(CursorIcon::Text)
        }
    }
}
