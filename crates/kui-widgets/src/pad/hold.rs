//! Press-and-hold cell state ([`Hold`], [`Holds`]), sealed [`HoldSource`] /
//! [`HoldSpec`] bindings, the shared pointer-hold + key-hold [`HoldRecognizer`],
//! and seam-aware progress fill painting ([`paint_hold_fill`]).
//!
//! Hold progress is painted directly from `Hold { since, ms }` and
//! [`PaintCx::sample_time`] using [`PaintCx::repaint_next_frame`] **only while**
//! `sample_time < since + ms` — never as an animation track, so Reduce Motion
//! (`MotionMode::Off`) cannot snap progress full and a stale `since` never keeps
//! frames running.

use std::time::Duration;

use kui_core::cells::{Local, Shared};
use kui_core::input::{Button as PointerButton, Event, Handled, Key, NamedKey, Point};
use kui_core::layout::{Axis, Size};
use kui_core::node::LaneBits;
use kui_core::paint::{CornerRadii, QuadRadii};
use kui_core::phase::{
    EventCx, Lease, Lens, LensAt, LensAtMut, Marks, PAINT, PaintCx, Rd, State as CoreState,
    StateCx, StateId, lane,
};
use kui_core::time::FrameInstant;

use crate::button::Interaction;
use crate::feel::{Fill, Layer, Position, Recipe, State};
use crate::look::Look;
use crate::theme::Token;

mod sealed {
    pub trait Sealed {}
}

/// State of an in-progress (or idle) press-and-hold gesture.
///
/// Stored in a reactive [`Local<Hold>`] (one slot per control inside [`Holds`],
/// or a field on app state) so starting, cancelling, or completing a hold
/// repaints only its control (`0` Build, `0` Measure, `0` Place).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Hold {
    /// Frame instant when the active hold began, or `None` when idle.
    pub since: Option<FrameInstant>,
    /// Required hold duration in milliseconds (`0` when idle or instant).
    pub ms: u16,
}

impl Hold {
    /// Idle (no hold in progress).
    pub const IDLE: Self = Self { since: None, ms: 0 };

    /// An active hold started at `since` lasting `ms` milliseconds.
    #[must_use]
    pub const fn active(since: FrameInstant, ms: u16) -> Self {
        Self {
            since: Some(since),
            ms,
        }
    }

    /// Whether a hold with positive duration is currently active.
    #[must_use]
    pub const fn is_active(self) -> bool {
        self.since.is_some() && self.ms > 0
    }

    /// Completion deadline (`since + ms`), or `None` when idle.
    #[must_use]
    pub fn deadline(self) -> Option<FrameInstant> {
        let since = self.since?;
        (self.ms > 0).then(|| since + Duration::from_millis(u64::from(self.ms)))
    }

    /// Elapsed duration since `since` at `at` (`Duration::ZERO` when idle or
    /// when `at < since`).
    #[must_use]
    pub fn elapsed(self, at: FrameInstant) -> Duration {
        self.since.map_or(Duration::ZERO, |since| at - since)
    }

    /// Linear progress in `0.0..=1.0` at frame instant `at`.
    #[must_use]
    pub fn progress(self, at: FrameInstant) -> f32 {
        let Some(since) = self.since else {
            return 0.0;
        };
        if self.ms == 0 {
            return 1.0;
        }
        let elapsed_ns = (at - since).as_nanos();
        let total_ns = u128::from(self.ms) * 1_000_000;
        if elapsed_ns >= total_ns {
            1.0
        } else {
            #[expect(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                reason = "hold duration <= 65_535 ms fits f64 exactly and normalizes into 0.0..=1.0"
            )]
            {
                (elapsed_ns as f64 / total_ns as f64) as f32
            }
        }
    }

    /// Whether the active hold has reached or passed `since + ms` at `at`.
    #[must_use]
    pub fn is_complete(self, at: FrameInstant) -> bool {
        let Some(since) = self.since else {
            return false;
        };
        self.ms == 0 || (at - since) >= Duration::from_millis(u64::from(self.ms))
    }
}

kui_core::state! {
    /// Window-scoped bank of [`Hold`] cells, one [`Local<Hold>`] per slot.
    ///
    /// Allocated once at state creation via [`Holds::new`]. Each slot updates
    /// independently through [`Holds::set`], repainting only the control bound
    /// to that slot (`0` Build, `0` Measure, `0` Place, `0` allocations).
    pub struct Holds {
        slots: Box<[Local<Hold>]>,
    }
}

impl Holds {
    /// Create a bank of `count` idle [`Hold`] slots inside any [`StateCx`].
    #[must_use]
    pub fn new<S: CoreState>(cx: &mut StateCx<'_, S>, count: usize) -> Self {
        let slots = (0..count)
            .map(|_| cx.local(Hold::IDLE))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self { slots }
    }

    /// Number of slots in this bank.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether this bank has zero slots.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Write `hold` into slot `slot`, marking only that slot's readers.
    /// Returns `false` if `slot` is out of range.
    pub fn set(&mut self, marks: &mut Marks, slot: usize, hold: Hold) -> bool {
        let Some(cell) = self.slots.get_mut(slot) else {
            return false;
        };
        cell.set(marks, hold);
        true
    }

    /// Clear slot `slot` to [`Hold::IDLE`]. Returns `false` if out of range.
    pub fn clear(&mut self, marks: &mut Marks, slot: usize) -> bool {
        self.set(marks, slot, Hold::IDLE)
    }

    /// Read-only element accessor for [`LensAt::new`] (`#[inline(never)]` so
    /// every call site shares one function address).
    ///
    /// # Panics
    ///
    /// Panics if `slot as usize >= self.len()`.
    #[inline(never)]
    #[must_use]
    pub fn at(&self, slot: u32) -> &Local<Hold> {
        &self.slots[slot as usize]
    }

    /// Mutable element accessor for [`LensAtMut::new`] (`#[inline(never)]` so
    /// every call site shares one function address).
    ///
    /// # Panics
    ///
    /// Panics if `slot as usize >= self.len()`.
    #[inline(never)]
    #[must_use]
    pub fn at_mut(&mut self, slot: u32) -> &mut Local<Hold> {
        &mut self.slots[slot as usize]
    }

    /// Read-only [`LensAt`] targeting slot `slot` of `state`.
    #[must_use]
    pub const fn slot(state: StateId<Self>, slot: u32) -> LensAt<Self, Local<Hold>> {
        LensAt::new(state, Self::at, slot)
    }

    /// Read-write [`LensAtMut`] targeting slot `slot` of `state`.
    #[must_use]
    pub const fn slot_mut(state: StateId<Self>, slot: u32) -> LensAtMut<Self, Local<Hold>> {
        LensAtMut::new(state, Self::at, Self::at_mut, slot)
    }
}

/// Cell holding a [`Hold`] (`Local<Hold>` or `Shared<Hold>`). Sealed.
pub trait HoldCell: sealed::Sealed + 'static {
    /// Tracked read in `Paint`.
    #[doc(hidden)]
    fn read_cell(&self, rd: &Rd<'_, lane::Paint>) -> Hold;

    /// Untracked read in input handling.
    #[doc(hidden)]
    fn peek_cell(&self, lease: &Lease<'_>) -> Hold;
}

impl sealed::Sealed for Local<Hold> {}
impl HoldCell for Local<Hold> {
    #[inline]
    fn read_cell(&self, rd: &Rd<'_, lane::Paint>) -> Hold {
        *rd.local(self)
    }

    #[inline]
    fn peek_cell(&self, lease: &Lease<'_>) -> Hold {
        *self.get(lease)
    }
}

impl sealed::Sealed for Shared<Hold> {}
impl HoldCell for Shared<Hold> {
    #[inline]
    fn read_cell(&self, rd: &Rd<'_, lane::Paint>) -> Hold {
        *rd.shared(self)
    }

    #[inline]
    fn peek_cell(&self, lease: &Lease<'_>) -> Hold {
        *self.get(lease)
    }
}

/// A source for a control's [`Hold`] cell: `()` (none), [`Lens`], [`LensAt`],
/// or [`LensAtMut`] over [`Local<Hold>`] or [`Shared<Hold>`]. Sealed.
pub trait HoldSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Tracked read in `Paint`.
    #[doc(hidden)]
    fn read_hold(self, rd: &Rd<'_, lane::Paint>) -> Hold;

    /// Untracked read in input handling.
    #[doc(hidden)]
    fn peek_hold(self, lease: &Lease<'_>) -> Hold;

    /// Write `hold` when this source is a writable [`Local<Hold>`] lens
    /// (`Lens` or `LensAtMut`); no-op for read-only sources.
    #[doc(hidden)]
    fn write_hold(self, _lease: &mut Lease<'_>, _hold: Hold) {}
}

impl sealed::Sealed for () {}
impl HoldSource for () {
    #[inline]
    fn read_hold(self, _rd: &Rd<'_, lane::Paint>) -> Hold {
        Hold::IDLE
    }

    #[inline]
    fn peek_hold(self, _lease: &Lease<'_>) -> Hold {
        Hold::IDLE
    }
}

impl<S, C> sealed::Sealed for Lens<S, C> {}
impl<S: CoreState> HoldSource for Lens<S, Local<Hold>> {
    #[inline]
    fn read_hold(self, rd: &Rd<'_, lane::Paint>) -> Hold {
        *rd.local(rd.field(self))
    }

    #[inline]
    fn peek_hold(self, lease: &Lease<'_>) -> Hold {
        lease
            .state(self.state())
            .map_or(Hold::IDLE, |s| *self.get(s).get(lease))
    }

    #[inline]
    fn write_hold(self, lease: &mut Lease<'_>, hold: Hold) {
        let _ = lease.update(self.state(), |s, marks| {
            self.get_mut(s).set(marks, hold);
        });
    }
}

impl<S: CoreState> HoldSource for Lens<S, Shared<Hold>> {
    #[inline]
    fn read_hold(self, rd: &Rd<'_, lane::Paint>) -> Hold {
        *rd.shared(rd.field(self))
    }

    #[inline]
    fn peek_hold(self, lease: &Lease<'_>) -> Hold {
        lease
            .state(self.state())
            .map_or(Hold::IDLE, |s| *self.get(s).get(lease))
    }
}

impl<S, C> sealed::Sealed for LensAt<S, C> {}
impl<S: CoreState, C: HoldCell> HoldSource for LensAt<S, C> {
    #[inline]
    fn read_hold(self, rd: &Rd<'_, lane::Paint>) -> Hold {
        rd.field_at(self).read_cell(rd)
    }

    #[inline]
    fn peek_hold(self, lease: &Lease<'_>) -> Hold {
        lease
            .state(self.state())
            .map_or(Hold::IDLE, |s| self.get(s).peek_cell(lease))
    }
}

impl<S, C> sealed::Sealed for LensAtMut<S, C> {}
impl<S: CoreState> HoldSource for LensAtMut<S, Local<Hold>> {
    #[inline]
    fn read_hold(self, rd: &Rd<'_, lane::Paint>) -> Hold {
        *rd.local(rd.field_at(self.read()))
    }

    #[inline]
    fn peek_hold(self, lease: &Lease<'_>) -> Hold {
        lease
            .state(self.state())
            .map_or(Hold::IDLE, |s| *self.get(s).get(lease))
    }

    #[inline]
    fn write_hold(self, lease: &mut Lease<'_>, hold: Hold) {
        let _ = lease.update(self.state(), |s, marks| {
            self.get_mut(s).set(marks, hold);
        });
    }
}

/// Bound hold configuration carried by [`crate::Button`] and [`super::ActionPad`].
///
/// An optional external [`HoldSource`] cell plus an optional built-in hold
/// duration in milliseconds (`0` = cell-driven only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldBind<Src = ()> {
    /// External hold cell (`()` when only internal recognizer state is used).
    pub source: Src,
    /// Built-in pointer/key hold duration in milliseconds (`0` = external only).
    pub ms: u16,
}

impl<Src> sealed::Sealed for HoldBind<Src> {}

/// Sealed trait abstracting no hold (`()`, zero-sized body state) versus an
/// active [`HoldBind<Src>`] (carries a [`HoldRecognizer`] in the widget body).
pub trait HoldSpec: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Whether this control participates in press-and-hold (reserves `+1` extra
    /// quad and sets `NodeFlags::WAKES`).
    #[doc(hidden)]
    const IS_HOLD: bool;

    /// Body-side recognizer storage (`()` for plain controls, [`HoldRecognizer`]
    /// for hold-enabled controls).
    #[doc(hidden)]
    type BodyState: Default + Send + 'static;

    /// The bound [`HoldSource`] type (`()` when unbound).
    #[doc(hidden)]
    type Source: HoldSource;

    /// Built-in hold duration in milliseconds (`0` = external cell or disabled).
    #[doc(hidden)]
    fn duration_ms(self) -> u16;

    /// Access the bound [`HoldSource`].
    #[doc(hidden)]
    fn source(self) -> Self::Source;

    /// Resolve the live [`Hold`] in `Paint` (preferring an active cell value,
    /// falling back to the body's [`HoldRecognizer`] when unbound or read-only).
    #[doc(hidden)]
    fn paint_hold(self, rd: &Rd<'_, lane::Paint>, body: &Self::BodyState) -> Hold;

    /// Mutable access to the body's [`HoldRecognizer`], if `IS_HOLD`.
    #[doc(hidden)]
    fn recognizer_mut(body: &mut Self::BodyState) -> Option<&mut HoldRecognizer>;
}

impl HoldSpec for () {
    const IS_HOLD: bool = false;
    type BodyState = ();
    type Source = ();

    #[inline]
    fn duration_ms(self) -> u16 {
        0
    }

    #[inline]
    fn source(self) -> Self::Source {}

    #[inline]
    fn paint_hold(self, _rd: &Rd<'_, lane::Paint>, _body: &()) -> Hold {
        Hold::IDLE
    }

    #[inline]
    fn recognizer_mut(_body: &mut ()) -> Option<&mut HoldRecognizer> {
        None
    }
}

impl<Src: HoldSource> HoldSpec for HoldBind<Src> {
    const IS_HOLD: bool = true;
    type BodyState = HoldRecognizer;
    type Source = Src;

    #[inline]
    fn duration_ms(self) -> u16 {
        self.ms
    }

    #[inline]
    fn source(self) -> Src {
        self.source
    }

    #[inline]
    fn paint_hold(self, rd: &Rd<'_, lane::Paint>, body: &HoldRecognizer) -> Hold {
        let cell = self.source.read_hold(rd);
        if cell.is_active() && !body.is_dropped(cell) {
            cell
        } else {
            body.active_hold()
        }
    }

    #[inline]
    fn recognizer_mut(body: &mut HoldRecognizer) -> Option<&mut HoldRecognizer> {
        Some(body)
    }
}

/// Origin of an active press-and-hold gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HoldOrigin {
    /// Primary pointer button held inside the control's bounds.
    Pointer,
    /// Keyboard Space or Enter held while the control has focus.
    Key(NamedKey),
}

/// Transition emitted by [`HoldRecognizer::on_event`], [`HoldRecognizer::poll`],
/// or [`HoldRecognizer::cancel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldStep {
    /// No hold transition occurred.
    None,
    /// A new hold began with `Hold { since: Some(at), ms }`.
    Started(Hold),
    /// The active hold completed (emitted at most once per press).
    Fired,
    /// The active hold ended without firing (early release, drag out, blur,
    /// cancel, or disable).
    Cancelled,
}

/// Result of feeding one [`Event`] into [`HoldRecognizer::on_event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct HoldOutcome {
    /// State transition emitted by this event.
    pub step: HoldStep,
    /// Whether the event was consumed by the hold recognizer.
    pub handled: Handled,
    /// Whether the pointer should be captured (`EventCx::capture`).
    pub capture: bool,
}

impl HoldOutcome {
    /// No-op outcome leaving the event unhandled.
    pub const IGNORED: Self = Self {
        step: HoldStep::None,
        handled: Handled::No,
        capture: false,
    };
}

/// Shared pointer-hold and key-hold recognizer used by [`crate::Button`] and
/// [`super::ActionPad`].
///
/// Pure and clock-free: callers pass the event stamp converted via
/// [`FrameInstant::from_input`] (or the current frame time in [`Self::poll`]).
/// Guarantees:
/// - one press fires at most once (subsequent repeats or release never re-fire);
/// - blur (`Event::FocusLost`) and `Event::Cancel` cancel any active hold;
/// - dragging out of bounds or releasing before `since + ms` cancels;
/// - `keys == false` ignores keyboard events entirely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HoldRecognizer {
    hold: Hold,
    origin: Option<HoldOrigin>,
    /// Set after [`HoldStep::Fired`] while the physical button/key is still
    /// held down so its repeats and eventual release are swallowed cleanly.
    awaiting_release: Option<HoldOrigin>,
    /// The hold this recognizer had started (and written to the bound cell)
    /// when Paint cancelled it because the control was disabled. Paint cannot
    /// write cells, so the cell still holds it: Paint ignores it, and the next
    /// event clears the cell (in `drive_hold_event`).
    dropped: Option<Hold>,
}

impl HoldRecognizer {
    /// A fresh idle hold recognizer.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            hold: Hold::IDLE,
            origin: None,
            awaiting_release: None,
            dropped: None,
        }
    }

    /// Current active [`Hold`] (`Hold::IDLE` when idle).
    #[must_use]
    pub const fn active_hold(&self) -> Hold {
        self.hold
    }

    /// Whether a hold is currently in progress.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.origin.is_some() && self.hold.is_active()
    }

    /// Origin of the currently active hold, if any.
    #[must_use]
    pub const fn origin(&self) -> Option<HoldOrigin> {
        self.origin
    }

    /// Completion deadline of the currently active hold, if any.
    #[must_use]
    pub fn deadline(&self) -> Option<FrameInstant> {
        self.origin.and_then(|_| self.hold.deadline())
    }

    /// Check whether an active hold has reached its deadline by `at`.
    ///
    /// Emits [`HoldStep::Fired`] at most once per press and parks in
    /// awaiting-release state so the later `Up`/`Key` release does not re-fire.
    pub fn poll(&mut self, at: FrameInstant) -> HoldStep {
        let Some(origin) = self.origin else {
            return HoldStep::None;
        };
        if self.hold.is_complete(at) {
            self.origin = None;
            self.hold = Hold::IDLE;
            self.awaiting_release = Some(origin);
            HoldStep::Fired
        } else {
            HoldStep::None
        }
    }

    /// Cancel any active hold immediately (returning [`HoldStep::Cancelled`] if
    /// one was live, else [`HoldStep::None`]).
    pub fn cancel(&mut self) -> HoldStep {
        let was_active = self.origin.take().is_some();
        self.hold = Hold::IDLE;
        self.awaiting_release = None;
        if was_active {
            HoldStep::Cancelled
        } else {
            HoldStep::None
        }
    }

    /// Cancel from `Paint` (the control was disabled mid-hold). Like
    /// [`Self::cancel`], but it remembers the live hold, because Paint cannot
    /// clear the cell it was written to.
    pub(crate) fn cancel_in_paint(&mut self) {
        if self.is_active() {
            self.dropped = Some(self.hold);
        }
        let _ = self.cancel();
    }

    /// Whether `cell` still holds the hold [`Self::cancel_in_paint`] dropped.
    pub(crate) fn is_dropped(&self, cell: Hold) -> bool {
        self.dropped == Some(cell)
    }

    /// Process one [`Event`] at frame instant `at` for a control of logical
    /// `size`, `enabled` state, keyboard activation flag `keys`, and required
    /// hold duration `ms` milliseconds.
    pub fn on_event(
        &mut self,
        event: &Event<'_>,
        size: Size,
        enabled: bool,
        keys: bool,
        at: FrameInstant,
        ms: u16,
    ) -> HoldOutcome {
        // Blur and Cancel always cancel an active hold, even if disabled in the
        // same frame (prevents stuck holds after focus loss or disable).
        if matches!(event, Event::Cancel | Event::FocusLost) {
            let step = self.cancel();
            return HoldOutcome {
                step,
                handled: Handled::No,
                capture: false,
            };
        }

        if !enabled {
            let step = self.cancel();
            let handled = match *event {
                Event::Down { button, .. }
                | Event::Up { button, .. }
                | Event::Click { button, .. }
                | Event::DragStart { button, .. }
                | Event::LongPress { button, .. }
                    if button == PointerButton::Primary =>
                {
                    Handled::Yes
                }
                _ => Handled::No,
            };
            return HoldOutcome {
                step,
                handled,
                capture: false,
            };
        }

        if ms == 0 {
            return HoldOutcome::IGNORED;
        }

        match *event {
            Event::Down { .. }
            | Event::Move { .. }
            | Event::LongPress { .. }
            | Event::Up { .. }
            | Event::Click { .. }
            | Event::DragStart { .. } => self.on_pointer_event(event, size, at, ms),
            Event::Key {
                key: Key::Named(k @ (NamedKey::Space | NamedKey::Enter)),
                pressed,
                repeat,
                modifiers,
                ..
            } if keys => self.on_key_event(k, pressed, repeat, modifiers, at, ms),
            _ => HoldOutcome::IGNORED,
        }
    }

    fn on_pointer_event(
        &mut self,
        event: &Event<'_>,
        size: Size,
        at: FrameInstant,
        ms: u16,
    ) -> HoldOutcome {
        match *event {
            Event::Down {
                button: PointerButton::Primary,
                at: pt,
                ..
            } => {
                if !inside(pt, size) {
                    return HoldOutcome::IGNORED;
                }
                if self.origin.is_none() {
                    let hold = Hold::active(at, ms);
                    self.hold = hold;
                    self.origin = Some(HoldOrigin::Pointer);
                    self.awaiting_release = None;
                    HoldOutcome {
                        step: HoldStep::Started(hold),
                        handled: Handled::Yes,
                        capture: true,
                    }
                } else {
                    HoldOutcome {
                        step: HoldStep::None,
                        handled: Handled::Yes,
                        capture: false,
                    }
                }
            }
            Event::Move { at: pt } if self.origin == Some(HoldOrigin::Pointer) => {
                if !inside(pt, size) {
                    HoldOutcome {
                        step: self.cancel(),
                        handled: Handled::Yes,
                        capture: false,
                    }
                } else {
                    HoldOutcome {
                        step: self.poll(at),
                        handled: Handled::No,
                        capture: false,
                    }
                }
            }
            Event::LongPress {
                button: PointerButton::Primary,
                ..
            } => {
                if self.origin == Some(HoldOrigin::Pointer) {
                    HoldOutcome {
                        step: self.poll(at),
                        handled: Handled::Yes,
                        capture: false,
                    }
                } else if self.awaiting_release == Some(HoldOrigin::Pointer) {
                    HoldOutcome {
                        step: HoldStep::None,
                        handled: Handled::Yes,
                        capture: false,
                    }
                } else {
                    HoldOutcome::IGNORED
                }
            }
            Event::Up {
                button: PointerButton::Primary,
                at: pt,
                ..
            } => {
                if self.origin == Some(HoldOrigin::Pointer) {
                    let step = if inside(pt, size) && self.hold.is_complete(at) {
                        self.origin = None;
                        self.hold = Hold::IDLE;
                        self.awaiting_release = None;
                        HoldStep::Fired
                    } else {
                        self.cancel()
                    };
                    HoldOutcome {
                        step,
                        handled: Handled::Yes,
                        capture: false,
                    }
                } else if self.awaiting_release == Some(HoldOrigin::Pointer) {
                    self.awaiting_release = None;
                    HoldOutcome {
                        step: HoldStep::None,
                        handled: Handled::Yes,
                        capture: false,
                    }
                } else {
                    HoldOutcome::IGNORED
                }
            }
            Event::Click {
                button: PointerButton::Primary,
                ..
            }
            | Event::DragStart {
                button: PointerButton::Primary,
                ..
            } => HoldOutcome {
                step: HoldStep::None,
                handled: Handled::Yes,
                capture: false,
            },
            _ => HoldOutcome::IGNORED,
        }
    }

    fn on_key_event(
        &mut self,
        key: NamedKey,
        pressed: bool,
        repeat: bool,
        modifiers: kui_core::input::Modifiers,
        at: FrameInstant,
        ms: u16,
    ) -> HoldOutcome {
        let target = HoldOrigin::Key(key);
        if pressed {
            if self.origin == Some(target) {
                HoldOutcome {
                    step: self.poll(at),
                    handled: Handled::Yes,
                    capture: false,
                }
            } else if self.awaiting_release == Some(target) {
                HoldOutcome {
                    step: HoldStep::None,
                    handled: Handled::Yes,
                    capture: false,
                }
            } else if self.origin.is_none() && !repeat && modifiers.is_empty() {
                let hold = Hold::active(at, ms);
                self.hold = hold;
                self.origin = Some(target);
                self.awaiting_release = None;
                HoldOutcome {
                    step: HoldStep::Started(hold),
                    handled: Handled::Yes,
                    capture: false,
                }
            } else {
                HoldOutcome::IGNORED
            }
        } else if self.origin == Some(target) {
            let step = if self.hold.is_complete(at) {
                self.origin = None;
                self.hold = Hold::IDLE;
                self.awaiting_release = None;
                HoldStep::Fired
            } else {
                self.cancel()
            };
            HoldOutcome {
                step,
                handled: Handled::Yes,
                capture: false,
            }
        } else if self.awaiting_release == Some(target) {
            self.awaiting_release = None;
            HoldOutcome {
                step: HoldStep::None,
                handled: Handled::Yes,
                capture: false,
            }
        } else {
            HoldOutcome::IGNORED
        }
    }
}

/// Whether `at` lies inside `[0, size.width) x [0, size.height)`.
#[inline]
fn inside(at: Point, size: Size) -> bool {
    at.x >= 0.0 && at.y >= 0.0 && at.x < size.width && at.y < size.height
}

/// Extract the [`Fill`] of `recipe`'s [`State::Pressed`] face layer.
#[inline]
fn pressed_face_fill(recipe: &Recipe) -> Option<Fill> {
    recipe
        .look(State::Pressed)
        .layers
        .iter()
        .find_map(|layer| match *layer {
            Layer::Face(fill) => Some(fill),
            _ => None,
        })
}

/// Draw the hold progress fill as one quad inside the seam-shrunk (and, when
/// bordered, border-shrunk) box of `size`, using `recipe`'s [`State::Pressed`]
/// face fill and corners masked by [`crate::feel::Corners::run`].
///
/// At `Position::First` / `Position::Middle` with `recipe.seam_w > 0`, the box
/// shrinks on the trailing edge (`Row`: right, `Column`: bottom) so full-width
/// fill (`frac == 1.0`) keeps square trailing corners and leaves the trailing
/// seam visible (`MT-D6 §5`).
#[expect(
    clippy::too_many_arguments,
    reason = "geometry and theme arguments matching paint_part"
)]
pub(crate) fn paint_hold_fill(
    cx: &mut PaintCx<'_>,
    look: Look,
    recipe: &Recipe,
    state: State,
    size: Size,
    at: Position,
    axis: Axis,
    frac: f32,
) {
    let frac = frac.clamp(0.0, 1.0);
    if frac <= 0.0 || size.width <= 0.0 || size.height <= 0.0 {
        return;
    }
    let Some(fill) = pressed_face_fill(recipe) else {
        return;
    };

    let (mut x0, mut y0, mut x1, mut y1) = (0.0_f32, 0.0_f32, size.width, size.height);
    if matches!(at, Position::First | Position::Middle) && recipe.seam_w > 0.0 {
        match axis {
            Axis::Row => x1 = (x1 - recipe.seam_w).max(x0),
            Axis::Column => y1 = (y1 - recipe.seam_w).max(y0),
        }
    }

    let run_corners = recipe.radius.run(at, axis);
    let bordered = recipe.border_w > 0.0 && recipe.look(state).border != Token::Clear;
    let radii = if bordered {
        let inset = recipe.border_w;
        x0 += inset;
        y0 += inset;
        x1 -= inset;
        y1 -= inset;
        let r = run_corners.radii();
        let shrink = |v: f32| if v > 0.0 { (v - inset).max(0.0) } else { 0.0 };
        QuadRadii::from_corners(CornerRadii {
            top_left: shrink(r.top_left),
            top_right: shrink(r.top_right),
            bottom_right: shrink(r.bottom_right),
            bottom_left: shrink(r.bottom_left),
        })
    } else {
        run_corners.packed()
    };

    if !(x0 < x1 && y0 < y1) {
        return;
    }

    let fill_w = ((x1 - x0) * frac).min(x1 - x0);
    if fill_w <= 0.0 {
        return;
    }
    let rect = [x0, y0, x0 + fill_w, y1];

    match fill {
        Fill::Flat(token) if token != Token::Clear => {
            cx.fill_rrect(rect, radii, look.paint(token));
        }
        Fill::Flat(_) => {}
        Fill::Gradient { angle, from, to } => {
            if from != Token::Clear || to != Token::Clear {
                cx.fill_rrect_gradient(rect, radii, look.paint(from), look.paint(to), angle);
            }
        }
    }
}

/// Evaluate a live [`Hold`] in `Paint`, requesting [`PaintCx::repaint_next_frame`]
/// strictly while `sample_time < since + ms` (`MT-D2 [M11]`), and return its
/// progress fraction (`0.0` when idle).
#[inline]
pub(crate) fn sample_hold_progress(cx: &mut PaintCx<'_>, hold: Hold) -> f32 {
    if !hold.is_active() {
        return 0.0;
    }
    let sample = cx.sample_time();
    if let Some(deadline) = hold.deadline()
        && sample < deadline
    {
        cx.repaint_next_frame();
    }
    hold.progress(sample)
}

/// Shared `Event`-lane hold driver used by [`crate::Button`] and
/// [`super::ActionPad`] when built with a positive hold duration (`ms > 0`).
///
/// Updates transient hover/focus-ring state, drives `recognizer` for both
/// pointer-hold and key-hold (respecting `keys` and cancelling on blur), writes
/// [`Hold`] transitions into `source` when writable, dirties `Paint` on visual
/// or hold state changes, and returns `(handled, fired, event_at)`.
#[expect(
    clippy::too_many_arguments,
    reason = "shared event helper bridging interaction, recognizer, and hold cell"
)]
pub(crate) fn drive_hold_event<Src: HoldSource>(
    cx: &mut EventCx<'_>,
    interaction: &mut Interaction,
    recognizer: &mut HoldRecognizer,
    source: Src,
    event: &Event<'_>,
    enabled: bool,
    keys: bool,
    ms: u16,
    visual: impl Fn(Interaction) -> State,
) -> (Handled, bool, FrameInstant) {
    let at = FrameInstant::from_input(cx.stamp().os);
    let size = cx.size();
    let before_vis = visual(*interaction);
    let before_ring = interaction.ring(enabled);

    // Keep hover and focus-ring state in sync for Enter/Leave/Focus/Cancel.
    match *event {
        Event::Enter
        | Event::Leave
        | Event::FocusGained { .. }
        | Event::FocusLost
        | Event::Cancel => {
            let _ = interaction.event_with(event, enabled, size, &visual);
        }
        _ => {}
    }

    // A hold Paint dropped when the control was disabled: clear the cell it was
    // written to, unless the app has written the cell since.
    let mut cleared_dropped = false;
    if let Some(dropped) = recognizer.dropped.take()
        && source.peek_hold(cx.lease()) == dropped
    {
        source.write_hold(cx.lease(), Hold::IDLE);
        cleared_dropped = true;
    }

    let outcome = recognizer.on_event(event, size, enabled, keys, at, ms);
    if outcome.capture {
        cx.capture();
    }

    let mut dirty_paint = cleared_dropped
        || visual(*interaction) != before_vis
        || interaction.ring(enabled) != before_ring;
    let mut fired = false;

    match outcome.step {
        HoldStep::None => {}
        HoldStep::Started(hold) => {
            source.write_hold(cx.lease(), hold);
            dirty_paint = true;
        }
        HoldStep::Cancelled => {
            source.write_hold(cx.lease(), Hold::IDLE);
            dirty_paint = true;
        }
        HoldStep::Fired => {
            source.write_hold(cx.lease(), Hold::IDLE);
            dirty_paint = true;
            fired = true;
        }
    }

    if dirty_paint {
        let node = cx.node();
        cx.lease().dirty(node, LaneBits::from_bits(1 << PAINT));
    }

    (outcome.handled, fired, at)
}
