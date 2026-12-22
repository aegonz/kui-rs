//! The key button, and the interaction rules every control shares.

use std::fmt;
use std::marker::PhantomData;
use std::time::Duration;

use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::input::{Button as PointerButton, CursorIcon, Event, Handled, Key, NamedKey, Point};
use kui_core::layout::{Align2, Axis, Size};
use kui_core::node::{MountSpec, NodeFlags, NodeId};
use kui_core::phase::{
    Action, Body, CursorCx, EventCx, Lease, MeasureCx, PaintCx, PropsCx, Rd, State as CoreState,
    StateId, lane,
};
use kui_core::time::FrameInstant;
use kui_records::RowIndex;
use kui_text::StyleId;

use crate::chassis::{self, ChassisMotion, Cue, Cues};
use crate::control::{content_max_width, control_cursor, control_spec, measure_labeled, press_dy};
use crate::feel::{
    Finish, Part, PartDraw, Position, Recipe, State, paint_part, paint_part_styled,
    recipe_motion_fits,
};
use crate::fx::{EffectSet, FxOverride};
use crate::kinds;
use crate::look::{Look, Mute, RecipeRef, Themed, WidgetInput, WidgetProps};
use crate::pad::{
    HoldBind, HoldSource, HoldSpec, InstantSource, StagedSource, Timed, drive_hold_event,
    paint_hold_fill, sample_hold_progress,
};
use crate::segmented::BoolSource;
use crate::text::Text;
use crate::theme::Token;
use crate::widget::Widget;

mod sealed {
    pub trait Sealed {}
}

/// A `Props`-lane counter watcher carried by [`Button::cue_on`].
///
/// Observes a [`Local<V>`] inside `StateId<S>` in `Body::props` and plays an
/// application cue (`Cue::App0..=Cue::App3`) whenever the value changes,
/// without re-running Build or Paint.
pub struct CueWatch<S, V> {
    state: StateId<S>,
    selector: fn(&S) -> &Local<V>,
    cue: Cue,
}

impl<S, V> Clone for CueWatch<S, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, V> Copy for CueWatch<S, V> {}

impl<S, V> PartialEq for CueWatch<S, V> {
    fn eq(&self, other: &Self) -> bool {
        self.state == other.state
            && std::ptr::fn_addr_eq(self.selector, other.selector)
            && self.cue == other.cue
    }
}

impl<S, V> Eq for CueWatch<S, V> {}

impl<S, V> fmt::Debug for CueWatch<S, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CueWatch")
            .field("state", &self.state)
            .field("selector", &(self.selector as *const ()))
            .field("cue", &self.cue)
            .finish()
    }
}

/// Body-side tracking state for [`CueWatch`].
#[doc(hidden)]
pub struct CueWatchState<S, V> {
    /// The watch `last` was read through: a rebuild onto another cell
    /// starts it over (review M4).
    watch: Option<CueWatch<S, V>>,
    last: Option<V>,
    size: Size,
    salt: u64,
}

impl<S, V> Default for CueWatchState<S, V> {
    fn default() -> Self {
        Self {
            watch: None,
            last: None,
            size: Size::ZERO,
            salt: 0,
        }
    }
}

/// Sealed trait describing a [`Button`]'s optional `Props`-lane cue watcher
/// (`()` by default, or [`CueWatch<S, V>`] attached with [`Button::cue_on`]).
pub trait CueTrigger: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Body-side state (`()` for `()`, zero bytes).
    #[doc(hidden)]
    type State: Default + Send + 'static;

    /// Record the painted control bounds for local effect anchoring.
    #[doc(hidden)]
    fn note_size(state: &mut Self::State, size: Size);

    /// Poll the watched cell in `Props` and emit the configured cue on change.
    #[doc(hidden)]
    fn poll(
        &self,
        state: &mut Self::State,
        rd: &Rd<'_, lane::Props>,
        cx: &mut PropsCx<'_>,
        look: Look,
        finish: Finish,
        fx: FxOverride,
    );
}

impl sealed::Sealed for () {}

impl CueTrigger for () {
    type State = ();

    #[inline]
    fn note_size(_state: &mut Self::State, _size: Size) {}

    #[inline]
    fn poll(
        &self,
        _state: &mut Self::State,
        _rd: &Rd<'_, lane::Props>,
        _cx: &mut PropsCx<'_>,
        _look: Look,
        _finish: Finish,
        _fx: FxOverride,
    ) {
    }
}

impl<S, V> sealed::Sealed for CueWatch<S, V> {}

impl<S, V> CueTrigger for CueWatch<S, V>
where
    S: CoreState + 'static,
    V: Copy + PartialEq + Send + 'static,
{
    type State = CueWatchState<S, V>;

    #[inline]
    fn note_size(state: &mut Self::State, size: Size) {
        state.size = size;
    }

    fn poll(
        &self,
        state: &mut Self::State,
        rd: &Rd<'_, lane::Props>,
        cx: &mut PropsCx<'_>,
        look: Look,
        finish: Finish,
        fx: FxOverride,
    ) {
        let cur = *rd.local((self.selector)(rd.state(self.state)));
        if state.watch != Some(*self) {
            state.watch = Some(*self);
            state.last = None;
        }
        let Some(prev) = state.last else {
            state.last = Some(cur);
            return;
        };
        if prev == cur {
            return;
        }
        state.last = Some(cur);
        state.salt = state.salt.wrapping_add(1);
        let feel = look.props_feel(rd, cx);
        if !chassis::effects_play(look, feel) || cx.motion_mode() == MotionMode::Off {
            return;
        }
        let Some(recipe) = fx.resolve(feel, Part::KEY, finish, self.cue) else {
            return;
        };
        // A node with no origin row plays nothing (review M3).
        let Some(row) = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok()) else {
            return;
        };
        let salt = state.salt.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let place = crate::fx::Place {
            look,
            node: cx.node(),
            size: state.size,
            pointer: None,
            row,
        };
        crate::fx::play_recipe(recipe, self.cue, place, salt, |slot, rec| {
            cx.play_band(slot, rec)
        });
    }
}

/// What a control does when it is activated: an [`Action`] (with no
/// argument), or nothing (`()`). Data, so the props still compare.
pub trait Click: Copy + PartialEq + Send + 'static {
    /// Whether a press does anything. `()`, the no-op, says no, so a
    /// control can leave out what only an action needs: a `Request` with
    /// `()` shows no Retry key and owns no state for its press. Every
    /// other type says yes by default, an app's own type whose `click`
    /// does nothing included (a `Request` shows it a Retry key that does
    /// nothing, and owns one state for its press): set it to `false` to be
    /// treated as `()`. A wrapper that runs another action, such as
    /// [`OnEnter`](crate::OnEnter), keeps `true`: it acts by itself. `true`
    /// is the safe side: a wrong `false` hides a key that works.
    // The crate's own wrappers, `Unasked` and `Closing` (dialog), keep it too.
    const HAS_ACTION: bool = true;

    /// Run it, through the window's lease, in the input's frame.
    fn click(&self, lease: &mut Lease<'_>);

    /// Run it from `node`, the control activated (a button, a pop-up's
    /// root): [`Self::click`] unless it acts on where it was activated, as
    /// an alert's button answers its own alert.
    fn click_from(&self, lease: &mut Lease<'_>, node: NodeId) {
        let _ = node;
        self.click(lease);
    }
}

impl Click for () {
    const HAS_ACTION: bool = false;

    fn click(&self, _lease: &mut Lease<'_>) {}
}

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static> Click for Action<S, M> {
    fn click(&self, lease: &mut Lease<'_>) {
        lease.fire(self, ());
    }
}

/// What [`Interaction::event`] made of an event.
///
/// Marked `#[non_exhaustive]` so motion cues can be added without breaking
/// downstream pattern matches or struct literals:
///
/// ```compile_fail
/// use kui_core::input::Handled;
/// use kui_widgets::Response;
/// let _ = Response {
///     changed: false,
///     activate: false,
///     capture: false,
///     handled: Handled::No,
/// };
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[must_use = "a changed look must mark Paint, and an activation must fire"]
#[non_exhaustive]
pub struct Response {
    /// The look changed: the node's Paint must run.
    pub changed: bool,
    /// The control was activated: its action fires.
    pub activate: bool,
    /// The pointer must be captured (a press began).
    pub capture: bool,
    /// The event was the control's.
    pub handled: Handled,
    /// Motion and effect cues raised by this event's state difference.
    pub cues: Cues,
}

/// A control's transient interaction state, and the rules each control
/// would otherwise get wrong:
///
/// - a pointer down clears focus-visible, even on the node already
///   focused (the core does not refocus it);
/// - a primary down captures the pointer and presses; an up inside while
///   pressed activates; a move outside (drag-out) and `Cancel` release
///   the press without activating; another button does nothing. Its
///   primary click, a drag's start and a long press are the control's
///   too, enabled or not, so a clickable ancestor never acts on the
///   control's click (activation is the up's, not the click's);
/// - Enter with no modifier activates on its down (not on a repeat);
///   Space with no modifier presses on its down and activates on its up.
///   A key with a modifier held is left to the app's shortcuts, and a
///   repeat arms nothing;
/// - a disabled control is never pressed, never hovered as it draws, and
///   never activates: the press is let go when it draws disabled
///   ([`Self::release`]) and by every event it takes while disabled, so
///   a press that began enabled cannot fire after a disable. It still
///   takes its primary down and the up that ends it, so a clickable
///   ancestor gets no part of its press, as a browser's disabled button
///   keeps its clicks (the core may still move the focus to a
///   `CLICK_FOCUS` ancestor). An up whose down it did not take goes on up;
/// - the focus ring follows `FocusGained`'s `visible` (the core's
///   `:focus-visible` advice), never the cause.
///
/// It reads no scale and no clock: positions are in the node's points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Interaction {
    over: bool,
    pressed: bool,
    space: bool,
    ring: bool,
    /// Disabled, it took a primary down: it takes the up that ends it.
    taken: bool,
}

impl Interaction {
    /// The state a recipe draws for it, `enabled` from the props.
    #[must_use]
    pub const fn state(&self, enabled: bool) -> State {
        if !enabled {
            State::Disabled
        } else if self.pressed || self.space {
            State::Pressed
        } else if self.over {
            State::Hover
        } else {
            State::Idle
        }
    }

    /// Whether the focus ring shows: focused by the keyboard, and enabled.
    #[must_use]
    pub const fn ring(&self, enabled: bool) -> bool {
        enabled && self.ring
    }

    /// Let go of a press, by the pointer or Space, without activating: a
    /// control that draws disabled calls it, so a disable and an enable
    /// between two inputs cannot leave a press that fires.
    pub const fn release(&mut self) {
        self.pressed = false;
        self.space = false;
    }

    /// Take `event` for a control of `size`, `enabled` from its props.
    pub fn event(&mut self, event: &Event<'_>, enabled: bool, size: Size) -> Response {
        self.event_with(event, enabled, size, |i| i.state(enabled))
    }

    /// Take `event` for a control of `size`, `enabled` from its props,
    /// computing [`Response::changed`] against caller-supplied visual state
    /// mapping `visual` (for example [`crate::toggle_state`] where `Selected`
    /// outranks hover so hovering a latched toggle reports `changed == false`).
    pub fn event_with(
        &mut self,
        event: &Event<'_>,
        enabled: bool,
        size: Size,
        visual: impl Fn(Self) -> State,
    ) -> Response {
        let before = *self;
        let mut out = Response::default();
        if !enabled {
            self.release();
        }
        match *event {
            Event::Enter => self.over = true,
            Event::Leave => {
                // The pointer is gone and nothing captured it: the up of a
                // press it took will not come here.
                self.over = false;
                self.taken = false;
            }
            Event::Move { at } => {
                let inside = inside(at, size);
                self.over = inside;
                if !inside {
                    // Drag-out: the press is let go and will not fire.
                    self.pressed = false;
                }
            }
            Event::Down { button, at, .. } => {
                self.ring = false;
                self.over = inside(at, size);
                if button == PointerButton::Primary {
                    out.handled = Handled::Yes;
                    self.taken = !enabled;
                    if enabled {
                        self.pressed = true;
                        out.capture = true;
                    } else {
                        out.cues.insert(Cue::Blocked);
                    }
                }
            }
            Event::Up { button, at, .. } => {
                if button == PointerButton::Primary && (self.pressed || self.taken) {
                    out.activate = self.pressed && enabled && inside(at, size);
                    self.pressed = false;
                    self.taken = false;
                    out.handled = Handled::Yes;
                }
                self.over = inside(at, size);
            }
            // Its primary press's gestures are its own, enabled or not:
            // a clickable ancestor never acts on the control's click.
            Event::Click { button, .. }
            | Event::DragStart { button, .. }
            | Event::LongPress { button, .. }
                if button == PointerButton::Primary =>
            {
                out.handled = Handled::Yes;
            }
            Event::Cancel => {
                self.release();
                self.taken = false;
            }
            Event::FocusGained { visible, .. } => self.ring = visible,
            Event::FocusLost => {
                self.ring = false;
                self.space = false;
            }
            Event::Key {
                key: Key::Named(key),
                pressed,
                repeat,
                modifiers,
                ..
            } if enabled => {
                let bare = modifiers.is_empty();
                match (key, pressed) {
                    (NamedKey::Enter, true) if bare => {
                        out.activate = !repeat;
                        out.handled = Handled::Yes;
                    }
                    // A repeat while held is still this control's; a
                    // repeat that finds it unarmed (the press went with a
                    // cancel or a focus move) arms nothing.
                    (NamedKey::Space, true) if self.space || (bare && !repeat) => {
                        self.space = true;
                        out.handled = Handled::Yes;
                    }
                    // Its up activates whatever is held by then: its down
                    // was bare.
                    (NamedKey::Space, false) if self.space => {
                        self.space = false;
                        out.activate = true;
                        out.handled = Handled::Yes;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        let before_visual = visual(before);
        let after_visual = visual(*self);
        let was_pressed = before.pressed || before.space;
        let is_pressed = self.pressed || self.space;
        if enabled && !was_pressed && is_pressed {
            out.cues.insert(Cue::PressIn);
        }
        if was_pressed && !is_pressed {
            out.cues.insert(Cue::Release);
        }
        if out.activate {
            out.cues.insert(Cue::Activate);
        }
        if enabled && !before.over && self.over {
            out.cues.insert(Cue::HoverIn);
        }
        if enabled && before.over && !self.over {
            out.cues.insert(Cue::HoverOut);
        }
        if enabled && !before.ring(enabled) && self.ring(enabled) {
            out.cues.insert(Cue::FocusIn);
        }
        if after_visual == State::Blocked && out.activate {
            out.cues.insert(Cue::Blocked);
        }
        out.changed = after_visual != before_visual || self.ring(enabled) != before.ring(enabled);
        out
    }
}

/// Whether `at` is in a box of `size` at the origin.
pub(crate) fn inside(at: Point, size: Size) -> bool {
    at.x >= 0.0 && at.y >= 0.0 && at.x < size.width && at.y < size.height
}

/// Visual recipe state for a [`Button`].
///
/// Disabled beats all; `blocked` selects [`State::Blocked`] (while still taking
/// presses); `staged` selects [`State::Selected`] (outranking hover); otherwise
/// falls through to transient [`Interaction`].
#[must_use]
pub const fn button_state(
    interaction: Interaction,
    enabled: bool,
    staged: bool,
    blocked: bool,
) -> State {
    if !enabled {
        State::Disabled
    } else if blocked {
        State::Blocked
    } else if staged {
        State::Selected
    } else {
        interaction.state(true)
    }
}

/// The key button: a [`Part::KEY`] in its finish with optional text label.
///
/// Runs `on_click` when activated by a click, Enter, Space, or a completed
/// press-and-hold when built with [`Self::hold_ms`].
///
/// Use [`Button::new`] for a chassis-only key or [`Button::labeled`] (or
/// [`Self::label`]) for a text-bearing button. When labeled, Measure sizes the
/// button to `max(text + layout.insets, layout.min)` and declares the label's
/// first baseline; Paint draws the label centered inside the padded content box
/// in the state ink token returned by [`paint_part`], shifted vertically by the
/// recipe's `press.dy` while pressed.
///
/// Reactive looks ([`Self::staged`], [`Self::blocked`], [`Self::hold`]) are
/// read in `Paint` only (`0` Build, `0` Measure, `0` Place on cell updates).
/// Unlike [`Self::enabled`], a blocked button still takes presses and fires
/// `on_click` (a click raises [`Cue::Blocked`]; a completed hold raises no
/// cue). Calling [`Self::keys`] with `false`
/// gates keyboard activation (`Enter`/`Space`) only: the node remains focusable
/// and pointer/accessible presses still work.
///
/// A disabled key leaves the Tab order and shows `not-allowed`; it still takes
/// the pointer, so it can say so. Enabled or not, it takes its primary press,
/// so a clickable ancestor gets no down, up, click, drag start or long press
/// from it (a focusable one may still take the focus).
///
/// **Stale props within one input batch:** `Phases::dispatch` delivers an
/// entire input batch without running Build between inputs, so a second click
/// in the same batch still sees the previous Build's props. One-shot reducers
/// (submit, disable-on-click) therefore check the state they update rather than
/// relying on `enabled` in props alone.
///
/// ```
/// use kui_widgets::{Button, Finish};
///
/// let submit = Button::new(()).primary();
/// assert_eq!(submit.finish, Finish::Primary);
/// assert!(!Button::new(()).enabled(false).enabled);
/// assert!(submit.label.is_none());
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Button<C = (), W = (), Stg = (), Blk = (), Hld = ()> {
    /// What activating it does.
    pub on_click: C,
    /// Optional text label drawn inside the key's padded content box.
    pub label: Option<(Text, StyleId)>,
    /// Its finish.
    pub finish: Finish,
    /// Whether it takes input.
    pub enabled: bool,
    /// Whether bare Enter/Space activate this button when focused (`true` by
    /// default).
    pub keys: bool,
    /// A menu's button ([`Self::opens_menu`]).
    opens: bool,
    /// Optional pinned per-instance recipe overriding subtree and app feels.
    recipe: Option<RecipeRef>,
    /// Per-instance overlay-band effect override (`.fx` / `.fx_also`).
    fx: FxOverride,
    /// Optional `Props`-lane counter watcher installed via [`Self::cue_on`].
    cue_watch: W,
    /// Optional staged look source (`State::Selected`), read in Paint only.
    staged: Stg,
    /// Optional blocked look source (`State::Blocked`), read in Paint only.
    blocked: Blk,
    /// Optional hold cell and/or built-in hold duration.
    hold: Hld,
}

impl<C: Click> Button<C, (), (), (), ()> {
    /// A neutral, enabled key that runs `on_click`.
    pub const fn new(on_click: C) -> Self {
        Self {
            on_click,
            label: None,
            finish: Finish::Neutral,
            enabled: true,
            keys: true,
            opens: false,
            recipe: None,
            fx: FxOverride::Theme,
            cue_watch: (),
            staged: (),
            blocked: (),
            hold: (),
        }
    }

    /// A neutral, enabled button showing `text` in `style` that runs
    /// `on_click`.
    #[must_use]
    pub fn labeled(text: impl Into<Text>, style: StyleId, on_click: C) -> Self {
        Self {
            on_click,
            label: Some((text.into(), style)),
            finish: Finish::Neutral,
            enabled: true,
            keys: true,
            opens: false,
            recipe: None,
            fx: FxOverride::Theme,
            cue_watch: (),
            staged: (),
            blocked: (),
            hold: (),
        }
    }
}

impl<C: Click, W: CueTrigger, Stg: StagedSource, Blk: BoolSource, Hld: HoldSpec>
    Button<C, W, Stg, Blk, Hld>
{
    /// Attach or replace the button's label (`text` in declared `style`).
    #[must_use]
    pub fn label(mut self, text: impl Into<Text>, style: StyleId) -> Self {
        self.label = Some((text.into(), style));
        self
    }

    /// With finish `finish`.
    #[must_use]
    pub const fn finish(mut self, finish: Finish) -> Self {
        self.finish = finish;
        self
    }

    /// With the Primary finish: a form's submit.
    #[must_use]
    pub const fn primary(self) -> Self {
        self.finish(Finish::Primary)
    }

    /// With the Positive finish.
    #[must_use]
    pub const fn positive(self) -> Self {
        self.finish(Finish::Positive)
    }

    /// With the Negative finish.
    #[must_use]
    pub const fn negative(self) -> Self {
        self.finish(Finish::Negative)
    }

    /// Enabled or not.
    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Whether bare Enter/Space activate this button when focused (`true` by
    /// default). Setting `false` gates keyboard events only: the button stays
    /// focusable and pointer/accessible activation still works.
    #[must_use]
    pub const fn keys(mut self, keys: bool) -> Self {
        self.keys = keys;
        self
    }

    /// A menu's button (design 1.4 §4.3): Space, Up and Down activate it
    /// on their bare down, as Enter does, and it takes their repeats and
    /// releases, so the key that opens its menu does nothing more.
    #[must_use]
    pub(crate) const fn opens_menu(mut self) -> Self {
        self.opens = true;
        self
    }

    /// Draw the [`State::Selected`] staged look from `staged` (`bool`, a `bool`
    /// cell lens, or a [`Timed`] timestamp lens), read in Paint only (`0`
    /// Build/Measure/Place).
    #[must_use]
    pub fn staged<S: StagedSource>(self, staged: S) -> Button<C, W, S, Blk, Hld> {
        Button {
            on_click: self.on_click,
            label: self.label,
            finish: self.finish,
            enabled: self.enabled,
            keys: self.keys,
            opens: self.opens,
            recipe: self.recipe,
            fx: self.fx,
            cue_watch: self.cue_watch,
            staged,
            blocked: self.blocked,
            hold: self.hold,
        }
    }

    /// Draw the [`State::Selected`] staged look while `sample_time < staged_at + ttl`
    /// using a Paint wake (`0` Build/Measure/Place, no timer writing state).
    #[must_use]
    pub fn staged_for<Src: InstantSource>(
        self,
        staged_at: Src,
        ttl: Duration,
    ) -> Button<C, W, Timed<Src>, Blk, Hld> {
        self.staged(Timed::new(staged_at, ttl))
    }

    /// Draw the [`State::Blocked`] interlock look from `blocked` (`bool` or a
    /// `bool` cell lens), read in Paint only (`0` Build/Measure/Place).
    ///
    /// Unlike [`Self::enabled`], a blocked button still takes presses and fires
    /// `on_click`. A click raises [`Cue::Blocked`]; a hold built with
    /// [`Self::hold_ms`] raises no cue when it completes.
    #[must_use]
    pub fn blocked<B: BoolSource>(self, blocked: B) -> Button<C, W, Stg, B, Hld> {
        Button {
            on_click: self.on_click,
            label: self.label,
            finish: self.finish,
            enabled: self.enabled,
            keys: self.keys,
            opens: self.opens,
            recipe: self.recipe,
            fx: self.fx,
            cue_watch: self.cue_watch,
            staged: self.staged,
            blocked,
            hold: self.hold,
        }
    }

    /// Bind an external [`Hold`](crate::Hold) cell (`Lens`, `LensAt`, or `LensAtMut` over
    /// `Local<Hold>` / `Shared<Hold>`) to paint hold progress in Paint via
    /// `repaint_next_frame()` (not an animation, so Reduce Motion never snaps
    /// it full). Preserves any duration already configured via [`Self::hold_ms`].
    #[must_use]
    pub fn hold<Src: HoldSource>(self, source: Src) -> Button<C, W, Stg, Blk, HoldBind<Src>> {
        let ms = self.hold.duration_ms();
        Button {
            on_click: self.on_click,
            label: self.label,
            finish: self.finish,
            enabled: self.enabled,
            keys: self.keys,
            opens: self.opens,
            recipe: self.recipe,
            fx: self.fx,
            cue_watch: self.cue_watch,
            staged: self.staged,
            blocked: self.blocked,
            hold: HoldBind { source, ms },
        }
    }

    /// Require holding the pointer (or Space/Enter when `.keys(true)`) for `ms`
    /// milliseconds before firing `on_click` once, using the shared
    /// [`HoldRecognizer`](crate::HoldRecognizer). Blur cancels a live hold. Preserves any cell already
    /// bound via [`Self::hold`].
    ///
    /// The recognizer has no timer of its own: it fires on the first pointer
    /// move, key repeat or kui-core long press (500 ms after the down) that
    /// arrives at or after `since + ms`, or on a release inside the button after
    /// that time. A still pointer with `ms` other than 500 therefore fires at
    /// 500 ms or on release, not when the fill completes.
    #[must_use]
    pub fn hold_ms(self, ms: u16) -> Button<C, W, Stg, Blk, HoldBind<Hld::Source>> {
        let source = self.hold.source();
        Button {
            on_click: self.on_click,
            label: self.label,
            finish: self.finish,
            enabled: self.enabled,
            keys: self.keys,
            opens: self.opens,
            recipe: self.recipe,
            fx: self.fx,
            cue_watch: self.cue_watch,
            staged: self.staged,
            blocked: self.blocked,
            hold: HoldBind { source, ms },
        }
    }

    /// Pin this button's key recipe (for the key body itself; the focus ring
    /// still reads [`Part::FOCUS_RING`] from the look), overriding both its
    /// subtree and window feel (inheritance chain step 1: instance > subtree >
    /// app).
    ///
    /// Pinning replaces every [`Finish`] on this button (combining `.primary()`
    /// with `.recipe(&R)` uses `R` directly). Measure reads `recipe.layout` and
    /// Paint reads `recipe` directly with zero scope cell reads, so feel
    /// switches on the window or subtree mark no lane on this button.
    ///
    /// # Panics
    ///
    /// When `recipe` draws more layers in any state than [`Part::KEY`]'s cap.
    #[must_use]
    pub const fn recipe(mut self, recipe: &'static Recipe) -> Self {
        assert!(
            recipe.most_layers() <= Part::KEY.cap() as usize,
            "a pinned button recipe draws past Part::KEY's layer cap"
        );
        assert!(
            recipe_motion_fits(recipe),
            "a pinned button recipe exceeds MOTION_MS or has non-finite press/curve parameters"
        );
        self.recipe = Some(RecipeRef(recipe));
        self
    }

    /// Replace the theme feel's [`EffectSet`] for this button instance.
    /// Passing [`EffectSet::NONE`] silences theme effects on this button.
    ///
    /// # Panics
    ///
    /// When any recipe in `set` violates the `WFX1` budgets for [`Part::KEY`].
    #[must_use]
    pub const fn fx(mut self, set: &'static EffectSet) -> Self {
        assert!(
            set.fits_part(Part::KEY),
            "a per-instance button EffectSet violates the WFX1 budgets"
        );
        self.fx = FxOverride::Replace(set);
        self
    }

    /// Overlay non-empty cue entries from `set` on top of the theme feel's
    /// [`EffectSet`] for this button instance (entries in `set` win per cue;
    /// cues left `None` fall back to the theme feel).
    ///
    /// # Panics
    ///
    /// When any recipe in `set` violates the `WFX1` budgets for [`Part::KEY`].
    #[must_use]
    pub const fn fx_also(mut self, set: &'static EffectSet) -> Self {
        assert!(
            set.fits_part(Part::KEY),
            "a per-instance button EffectSet violates the WFX1 budgets"
        );
        self.fx = FxOverride::Overlay(set);
        self
    }

    /// Watch `selector(state)` in `Body::props` and play `cue`
    /// (`Cue::App0..=Cue::App3`) whenever its value changes, running only
    /// `Props` on this button (zero Build, zero Paint).
    ///
    /// A new watch starts from the value it first reads: a rebuild that
    /// names another `state`, `selector` or `cue` plays nothing for a change
    /// in that same frame (review M4). The watch is compared by the
    /// selector's address, so two code sites naming the same selector
    /// function may count as different watches and drop that one cue too.
    ///
    /// # Panics
    ///
    /// When `cue` is not an application cue (`Cue::App0..=Cue::App3`).
    #[must_use]
    pub fn cue_on<S, V>(
        self,
        state: StateId<S>,
        selector: fn(&S) -> &Local<V>,
        cue: Cue,
    ) -> Button<C, CueWatch<S, V>, Stg, Blk, Hld>
    where
        S: CoreState + 'static,
        V: Copy + PartialEq + Send + 'static,
    {
        assert!(
            cue.is_app(),
            "Button::cue_on accepts only application cues (Cue::App0..=Cue::App3)"
        );
        Button {
            on_click: self.on_click,
            label: self.label,
            finish: self.finish,
            enabled: self.enabled,
            keys: self.keys,
            opens: self.opens,
            recipe: self.recipe,
            fx: self.fx,
            cue_watch: CueWatch {
                state,
                selector,
                cue,
            },
            staged: self.staged,
            blocked: self.blocked,
            hold: self.hold,
        }
    }
}

impl<C: Click, W: CueTrigger, Stg: StagedSource, Blk: BoolSource, Hld: HoldSpec> Widget
    for Button<C, W, Stg, Blk, Hld>
{
    type Body = ButtonBody<C, W, Stg, Blk, Hld>;

    fn spec(&self) -> MountSpec {
        let mut spec = control_spec(
            kinds::BUTTON,
            Part::KEY.chassis(),
            u32::from(Hld::IS_HOLD),
            self.enabled,
            self.label.as_ref(),
        );
        if Hld::IS_HOLD || Stg::NEEDS_WAKE {
            spec.flags |= NodeFlags::WAKES;
        }
        if self.hold.duration_ms() > 0 {
            spec.flags |= NodeFlags::GESTURES;
        }
        spec
    }

    fn make() -> ButtonBody<C, W, Stg, Blk, Hld> {
        ButtonBody {
            interaction: Interaction::default(),
            motion: ChassisMotion::new(),
            cue_watch: W::State::default(),
            hold: Hld::BodyState::default(),
            click: PhantomData,
        }
    }
}

type ButtonMarker<C, Stg, Blk, Hld> = PhantomData<fn() -> (C, Stg, Blk, Hld)>;

/// A key button's body: its transient interaction, chassis motion, and
/// optional press-and-hold recognizer state.
pub struct ButtonBody<C, W: CueTrigger = (), Stg = (), Blk = (), Hld: HoldSpec = ()> {
    interaction: Interaction,
    motion: ChassisMotion,
    cue_watch: W::State,
    hold: Hld::BodyState,
    click: ButtonMarker<C, Stg, Blk, Hld>,
}

impl<C, W: CueTrigger, Stg, Blk, Hld: HoldSpec> ButtonBody<C, W, Stg, Blk, Hld> {
    /// Its interaction state.
    #[must_use]
    pub const fn interaction(&self) -> Interaction {
        self.interaction
    }

    /// Cold paint path for buttons with active press scale, release ease, or
    /// fade routing (`P1`). Resting buttons record ungrouped on `origin_row`.
    #[cold]
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "cold paint path outlined from ButtonBody::paint to keep steady feel switches lean"
    )]
    fn paint_cold(
        &mut self,
        cx: &mut PaintCx<'_>,
        button: &Button<C, W, Stg, Blk, Hld>,
        look: Look,
        recipe: &Recipe,
        state: State,
        size: Size,
        ring: Option<&Recipe>,
        hold_frac: f32,
    ) {
        let tracks_size = self.motion.tracks_size();
        let chassis_row = tracks_size.then(|| self.motion.chassis_row(cx)).flatten();
        let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]).ring(ring);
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
                        Position::Only,
                        Axis::Row,
                        hold_frac,
                    );
                }
                if let Some(ref label) = button.label
                    && ink != Token::Clear
                {
                    paint_button_label(cx, look, recipe, size, state, ink, label);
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
                        Position::Only,
                        Axis::Row,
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
                    Position::Only,
                    Axis::Row,
                    hold_frac,
                );
            }
        }
        if let Some(ref label) = button.label {
            // F-579: a hover's or a release's ink cross-fade. The label in
            // `under` stays at full opacity under the one in `over`, which
            // rides `row(1)`, so the label never thins or jumps. A live ink
            // the cross-fade does not head for (a rebind or a feel switch
            // mid-ease) draws alone, at once.
            let pair = if ink_fade {
                self.motion.ink_pair_for(ink)
            } else {
                None
            };
            if let (Some((under, over)), Some(fade)) = (pair, fade_row) {
                if under != Token::Clear && under != over {
                    if let Some(row) = chassis_row {
                        cx.group(row, |cx| {
                            paint_button_label(cx, look, recipe, size, state, under, label);
                        });
                    } else {
                        paint_button_label(cx, look, recipe, size, state, under, label);
                    }
                }
                if over != Token::Clear {
                    cx.group(fade, |cx| {
                        paint_button_label(cx, look, recipe, size, state, over, label);
                    });
                }
            } else if ink != Token::Clear {
                // The live ink alone: on the chassis row, with the press scale.
                if let Some(row) = chassis_row {
                    cx.group(row, |cx| {
                        paint_button_label(cx, look, recipe, size, state, ink, label);
                    });
                } else {
                    paint_button_label(cx, look, recipe, size, state, ink, label);
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn props_ambient_cold(
        &mut self,
        rd: &Rd<'_, lane::Props>,
        cx: &mut PropsCx<'_>,
        button: &Themed<Button<C, W, Stg, Blk, Hld>>,
    ) {
        let look = button.look;
        let feel = look.props_feel(rd, cx);
        if self.motion.note_feel(look, feel) || button.fx.is_override() {
            let target =
                chassis::ControlTarget::new(look, Part::KEY, button.finish, button.enabled);
            let state = self.interaction.state(button.enabled);
            let focused = self.interaction.ring(button.enabled);
            self.motion
                .sync_ambient_cold(cx, target, feel, button.fx, state, focused);
        }
        self.motion.write_props(cx, look, button.enabled);
        self.motion.finish_first_run(cx);
        button
            .cue_watch
            .poll(&mut self.cue_watch, rd, cx, look, button.finish, button.fx);
    }
}

impl<C: Click, W: CueTrigger, Stg: StagedSource, Blk: BoolSource, Hld: HoldSpec> Body
    for ButtonBody<C, W, Stg, Blk, Hld>
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let button = rd.widget::<Button<C, W, Stg, Blk, Hld>>();
        self.motion.note_look(button.look);
        let layout = match button.recipe {
            Some(recipe) => recipe.0.layout,
            None => button.look.layout(rd, Part::KEY),
        };
        measure_labeled(cx, layout, 0.0, 0.0, button.label.as_ref())
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let button = rd.widget::<Button<C, W, Stg, Blk, Hld>>();
        let look = button.look;
        let recipe = match button.recipe {
            Some(recipe) => {
                look.assert_themed();
                recipe.0
            }
            None => look.recipe(rd, Part::KEY, button.finish),
        };
        let ring = if self.interaction.ring(button.enabled) {
            Part::KEY.ring().map(|r| look.recipe(rd, r, button.finish))
        } else {
            None
        };
        if !button.enabled && !cx.is_recheck() {
            self.interaction.release();
            if let Some(rec) = Hld::recognizer_mut(&mut self.hold) {
                rec.cancel_in_paint();
            }
        }
        let size = cx.size();
        if !cx.is_recheck() {
            W::note_size(&mut self.cue_watch, size);
            self.motion.note_size(cx, size);
        }
        let staged = button.staged.read_staged(rd, cx);
        let blocked = button.blocked.read_bool(rd);
        let hold_frac = if Hld::IS_HOLD {
            sample_hold_progress(cx, button.hold.paint_hold(rd, &self.hold))
        } else {
            0.0
        };
        let state = button_state(self.interaction, button.enabled, staged, blocked);
        if ring.is_none() && !self.motion.is_active() {
            let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]);
            let ink = paint_part(cx, look, part);
            if hold_frac > 0.0 {
                paint_hold_fill(
                    cx,
                    look,
                    recipe,
                    state,
                    size,
                    Position::Only,
                    Axis::Row,
                    hold_frac,
                );
            }
            if let Some(ref label) = button.label
                && ink != Token::Clear
            {
                paint_button_label(cx, look, recipe, size, state, ink, label);
            }
            return;
        }
        self.paint_cold(cx, button, look, recipe, state, size, ring, hold_frac);
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let button = rd.widget::<Button<C, W, Stg, Blk, Hld>>();
        if cx.whole_pass() || self.motion.needs_ambient_sync() || button.fx.is_override() {
            self.props_ambient_cold(rd, cx, button);
            return;
        }
        self.motion.write_props(cx, button.look, button.enabled);
        button.cue_watch.poll(
            &mut self.cue_watch,
            rd,
            cx,
            button.look,
            button.finish,
            button.fx,
        );
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(button) = cx.widget::<Button<C, W, Stg, Blk, Hld>>() else {
            return Handled::No;
        };
        let opens = button.opens;
        let (look, finish, enabled, keys, on_click, pinned, fx, staged_src, blocked_src, hold) = (
            button.look,
            button.finish,
            button.enabled,
            button.keys,
            button.on_click,
            button.recipe.map(|r| r.0),
            button.fx,
            button.staged,
            button.blocked,
            button.hold,
        );
        if !keys && matches!(event, Event::Key { .. }) {
            return Handled::No;
        }
        if opens
            && enabled
            && let Some(open) = opening_key(event)
        {
            if open {
                let node = cx.node();
                on_click.click_from(cx.lease(), node);
            }
            return Handled::Yes;
        }
        let now = FrameInstant::from_input(cx.now());
        let staged = staged_src.peek_staged(cx.lease(), now);
        let blocked = blocked_src.peek_bool(cx.lease());
        let hold_ms = hold.duration_ms();
        if hold_ms > 0
            && let Some(rec) = Hld::recognizer_mut(&mut self.hold)
        {
            let (handled, fired, _) = drive_hold_event(
                cx,
                &mut self.interaction,
                rec,
                hold.source(),
                event,
                enabled,
                keys,
                hold_ms,
                |i| button_state(i, enabled, staged, blocked),
            );
            if fired {
                let node = cx.node();
                on_click.click_from(cx.lease(), node);
            }
            return handled;
        }
        let out = chassis::react_with(
            cx,
            &mut self.interaction,
            &mut self.motion,
            event,
            chassis::ReactSpec {
                target: chassis::ControlTarget::new(look, Part::KEY, finish, enabled),
                pinned,
                checked: None,
                fx,
            },
            |i| button_state(i, enabled, staged, blocked),
        );
        if out.activate {
            let node = cx.node();
            on_click.click_from(cx.lease(), node);
        }
        out.handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let button = cx.widget::<Button<C, W, Stg, Blk, Hld>>()?;
        Some(control_cursor(button.enabled))
    }
}

/// A menu's button's key ([`Button::opens_menu`]): `Some(true)` for the
/// first down of Space, Up or Down with no modifier, which opens the menu;
/// `Some(false)` for such a key's repeat, or for the release of Space, Up
/// or Down with any modifiers, which the button takes and does nothing
/// with; `None` for any other key, or a down with a modifier. Enter opens
/// the menu as it clicks any button.
fn opening_key(event: &Event<'_>) -> Option<bool> {
    let Event::Key {
        key: Key::Named(NamedKey::Space | NamedKey::ArrowUp | NamedKey::ArrowDown),
        pressed,
        repeat,
        modifiers,
        ..
    } = *event
    else {
        return None;
    };
    (modifiers.is_empty() || !pressed).then_some(pressed && !repeat)
}

/// Outlined so unlabeled buttons (`Button::new`) keep a minimal register frame
/// in [`ButtonBody::paint`].
#[inline(never)]
fn paint_button_label(
    cx: &mut PaintCx<'_>,
    look: Look,
    recipe: &Recipe,
    size: Size,
    state: State,
    ink: Token,
    (text, style): &(Text, StyleId),
) {
    let insets = recipe.layout.insets;
    let center_x = insets.left + 0.5 * (size.width - insets.left - insets.right);
    let center_y =
        insets.top + 0.5 * (size.height - insets.top - insets.bottom) + press_dy(recipe, state);
    let max_text_w = content_max_width(cx.committed_max_width(), insets, 0.0, cx.scale());
    cx.text_str_within(
        [center_x, center_y],
        text.as_str(),
        *style,
        max_text_w,
        Align2::CENTER_CENTER,
        look.paint(ink),
    );
}
