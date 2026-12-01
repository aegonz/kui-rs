//! The key button, and the interaction rules every control shares.

use std::fmt;
use std::marker::PhantomData;

use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::input::{Button as PointerButton, CursorIcon, Event, Handled, Key, NamedKey, Point};
use kui_core::layout::{Align2, Size};
use kui_core::node::MountSpec;
use kui_core::phase::{
    Action, Body, CursorCx, EventCx, Lease, MeasureCx, PaintCx, PropsCx, Rd, State as CoreState,
    StateId, lane,
};
use kui_records::RowIndex;
use kui_text::StyleId;

use crate::chassis::{self, ChassisMotion, Cue, Cues};
use crate::control::{content_max_width, control_cursor, control_spec, measure_labeled, press_dy};
use crate::feel::{
    Finish, Part, PartDraw, Recipe, State, paint_part, paint_part_styled, recipe_motion_fits,
};
use crate::fx::{EffectSet, FxOverride};
use crate::kinds;
use crate::look::{Look, Mute, RecipeRef, Themed, WidgetInput, WidgetProps};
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
        let Some(recipe) = fx.resolve(feel, Part::Key, finish, self.cue) else {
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
    /// Run it, through the window's lease, in the input's frame.
    fn click(&self, lease: &mut Lease<'_>);
}

impl Click for () {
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
///   keeps its clicks (the core may still move the focus to a focusable
///   ancestor). An up whose down it did not take goes on up;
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
fn inside(at: Point, size: Size) -> bool {
    at.x >= 0.0 && at.y >= 0.0 && at.x < size.width && at.y < size.height
}

/// The key button: a [`Part::Key`] in its finish, optionally drawing its own
/// text label, which runs `on_click` when activated (a click, Enter, Space).
///
/// Use [`Button::new`] for a chassis-only key or [`Button::labeled`] (or
/// [`Self::label`]) for a text-bearing button. When labeled, Measure sizes the
/// button to `max(text + layout.insets, layout.min)` and declares the label's
/// first baseline; Paint draws the label centered inside the padded content box
/// in the state ink token returned by [`paint_part`], shifted vertically by the
/// recipe's `press.dy` while pressed.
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
pub struct Button<C = (), W = ()> {
    /// What activating it does.
    pub on_click: C,
    /// Optional text label drawn inside the key's padded content box.
    pub label: Option<(Text, StyleId)>,
    /// Its finish.
    pub finish: Finish,
    /// Whether it takes input.
    pub enabled: bool,
    /// Optional pinned per-instance recipe overriding subtree and app feels.
    recipe: Option<RecipeRef>,
    /// Per-instance overlay-band effect override (`.fx` / `.fx_also`).
    fx: FxOverride,
    /// Optional `Props`-lane counter watcher installed via [`Self::cue_on`].
    cue_watch: W,
}

impl<C: Click> Button<C, ()> {
    /// A neutral, enabled key that runs `on_click`.
    pub const fn new(on_click: C) -> Self {
        Self {
            on_click,
            label: None,
            finish: Finish::Neutral,
            enabled: true,
            recipe: None,
            fx: FxOverride::Theme,
            cue_watch: (),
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
            recipe: None,
            fx: FxOverride::Theme,
            cue_watch: (),
        }
    }
}

impl<C: Click, W: CueTrigger> Button<C, W> {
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

    /// Enabled or not.
    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Pin this button's key recipe (for the key body itself; the focus ring
    /// still reads [`Part::FocusRing`] from the look), overriding both its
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
    /// When `recipe` draws more layers in any state than [`Part::Key`]'s cap.
    #[must_use]
    pub const fn recipe(mut self, recipe: &'static Recipe) -> Self {
        assert!(
            recipe.most_layers() <= Part::Key.cap() as usize,
            "a pinned button recipe draws past Part::Key's layer cap"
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
    /// When any recipe in `set` violates the `WFX1` budgets for [`Part::Key`].
    #[must_use]
    pub const fn fx(mut self, set: &'static EffectSet) -> Self {
        assert!(
            set.fits_part(Part::Key),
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
    /// When any recipe in `set` violates the `WFX1` budgets for [`Part::Key`].
    #[must_use]
    pub const fn fx_also(mut self, set: &'static EffectSet) -> Self {
        assert!(
            set.fits_part(Part::Key),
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
    ) -> Button<C, CueWatch<S, V>>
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
            recipe: self.recipe,
            fx: self.fx,
            cue_watch: CueWatch {
                state,
                selector,
                cue,
            },
        }
    }
}

impl<C: Click, W: CueTrigger> Widget for Button<C, W> {
    type Body = ButtonBody<C, W>;

    fn spec(&self) -> MountSpec {
        control_spec(
            kinds::BUTTON,
            Part::Key.chassis(),
            0,
            self.enabled,
            self.label.as_ref(),
        )
    }

    fn make() -> ButtonBody<C, W> {
        ButtonBody {
            interaction: Interaction::default(),
            motion: ChassisMotion::new(),
            cue_watch: W::State::default(),
            click: PhantomData,
        }
    }
}

/// A key button's body: its transient interaction and chassis motion state.
pub struct ButtonBody<C, W: CueTrigger = ()> {
    interaction: Interaction,
    motion: ChassisMotion,
    cue_watch: W::State,
    click: PhantomData<fn() -> C>,
}

impl<C, W: CueTrigger> ButtonBody<C, W> {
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
        button: &Button<C, W>,
        look: Look,
        recipe: &Recipe,
        state: State,
        size: Size,
        ring: Option<&Recipe>,
    ) {
        let tracks_size = self.motion.tracks_size();
        let chassis_row = tracks_size.then(|| self.motion.chassis_row(cx)).flatten();
        let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]).ring(ring);
        if ring.is_none() && !self.motion.has_fade() {
            let draw_plain = |cx: &mut PaintCx<'_>| {
                let ink = paint_part(cx, look, part);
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
                let label_row = if pair.is_some() {
                    fade_row
                } else {
                    chassis_row
                };
                if let Some(row) = label_row {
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
        button: &Themed<Button<C, W>>,
    ) {
        let look = button.look;
        let feel = look.props_feel(rd, cx);
        if self.motion.note_feel(look, feel) || button.fx.is_override() {
            let target =
                chassis::ControlTarget::new(look, Part::Key, button.finish, button.enabled);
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

impl<C: Click, W: CueTrigger> Body for ButtonBody<C, W> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let button = rd.widget::<Button<C, W>>();
        self.motion.note_look(button.look);
        let layout = match button.recipe {
            Some(recipe) => recipe.0.layout,
            None => button.look.layout(rd, Part::Key),
        };
        measure_labeled(cx, layout, 0.0, 0.0, button.label.as_ref())
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let button = rd.widget::<Button<C, W>>();
        let look = button.look;
        let recipe = match button.recipe {
            Some(recipe) => {
                look.assert_themed();
                recipe.0
            }
            None => look.recipe(rd, Part::Key, button.finish),
        };
        let ring = self
            .interaction
            .ring(button.enabled)
            .then(|| look.recipe(rd, Part::FocusRing, button.finish));
        if !button.enabled && !cx.is_recheck() {
            self.interaction.release();
        }
        let size = cx.size();
        if !cx.is_recheck() {
            W::note_size(&mut self.cue_watch, size);
            self.motion.note_size(cx, size);
        }
        let state = self.interaction.state(button.enabled);
        if ring.is_none() && !self.motion.is_active() {
            let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]);
            let ink = paint_part(cx, look, part);
            if let Some(ref label) = button.label
                && ink != Token::Clear
            {
                paint_button_label(cx, look, recipe, size, state, ink, label);
            }
            return;
        }
        self.paint_cold(cx, button, look, recipe, state, size, ring);
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let button = rd.widget::<Button<C, W>>();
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
        let Some(button) = cx.widget::<Button<C, W>>() else {
            return Handled::No;
        };
        let (look, finish, enabled, on_click, pinned, fx) = (
            button.look,
            button.finish,
            button.enabled,
            button.on_click,
            button.recipe.map(|r| r.0),
            button.fx,
        );
        let out = chassis::react_with(
            cx,
            &mut self.interaction,
            &mut self.motion,
            event,
            chassis::ReactSpec {
                target: chassis::ControlTarget::new(look, Part::Key, finish, enabled),
                pinned,
                checked: None,
                fx,
            },
            |i| i.state(enabled),
        );
        if out.activate {
            on_click.click(cx.lease());
        }
        out.handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let button = cx.widget::<Button<C, W>>()?;
        Some(control_cursor(button.enabled))
    }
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
