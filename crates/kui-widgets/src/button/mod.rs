//! The key button, and the interaction rules every control shares.

use std::marker::PhantomData;

use kui_core::input::{Button as PointerButton, CursorIcon, Event, Handled, Key, NamedKey, Point};
use kui_core::layout::{Align2, Size};
use kui_core::node::MountSpec;
use kui_core::phase::{Action, Body, CursorCx, EventCx, Lease, MeasureCx, PaintCx, Rd, lane};
use kui_text::StyleId;

use crate::control::{
    PAINT_LANE, content_max_width, control_cursor, control_spec, measure_labeled, press_dy,
};
use crate::feel::{Finish, Part, PartDraw, Recipe, State, paint_part};
use crate::kinds;
use crate::look::{Look, RecipeRef, WidgetInput, WidgetProps};
use crate::text::Text;
use crate::theme::Token;
use crate::widget::Widget;

/// What a control does when it is activated: an [`Action`] (with no
/// argument), or nothing (`()`). Data, so the props still compare.
pub trait Click: Copy + PartialEq + Send + 'static {
    /// Run it, through the window's lease, in the input's frame.
    fn click(&self, lease: &mut Lease<'_>);
}

impl Click for () {
    fn click(&self, _lease: &mut Lease<'_>) {}
}

impl<S: 'static, M: Copy + PartialEq + Send + 'static> Click for Action<S, M> {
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
        out.changed = visual(*self) != visual(before) || self.ring(enabled) != before.ring(enabled);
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
pub struct Button<C = ()> {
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
}

impl<C: Click> Button<C> {
    /// A neutral, enabled key that runs `on_click`.
    pub const fn new(on_click: C) -> Self {
        Self {
            on_click,
            label: None,
            finish: Finish::Neutral,
            enabled: true,
            recipe: None,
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
        }
    }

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
        self.recipe = Some(RecipeRef(recipe));
        self
    }

    /// The per-instance recipe pinned via [`Self::recipe`], if any.
    #[doc(hidden)]
    #[must_use]
    pub const fn pinned_recipe(&self) -> Option<&'static Recipe> {
        match self.recipe {
            Some(recipe) => Some(recipe.0),
            None => None,
        }
    }
}

impl<C: Click> Widget for Button<C> {
    type Body = ButtonBody<C>;

    fn spec(&self) -> MountSpec {
        control_spec(
            kinds::BUTTON,
            Part::Key.chassis(),
            0,
            self.enabled,
            self.label.as_ref(),
        )
    }

    fn make() -> ButtonBody<C> {
        ButtonBody {
            interaction: Interaction::default(),
            click: PhantomData,
        }
    }
}

/// A key button's body: its interaction state, nothing else.
pub struct ButtonBody<C> {
    interaction: Interaction,
    click: PhantomData<fn() -> C>,
}

impl<C> ButtonBody<C> {
    /// Its interaction state.
    pub const fn interaction(&self) -> Interaction {
        self.interaction
    }
}

impl<C: Click> Body for ButtonBody<C> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let button = rd.widget::<Button<C>>();
        let layout = match button.recipe {
            Some(recipe) => recipe.0.layout,
            None => button.look.layout(rd, Part::Key),
        };
        measure_labeled(cx, layout, 0.0, 0.0, button.label.as_ref())
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let button = rd.widget::<Button<C>>();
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
        let state = self.interaction.state(button.enabled);
        let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]).ring(ring);
        let ink = paint_part(cx, look, part);
        if let Some(ref label) = button.label
            && ink != Token::Clear
        {
            paint_button_label(cx, look, recipe, size, state, ink, label);
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(button) = cx.widget::<Button<C>>() else {
            return Handled::No;
        };
        let (enabled, on_click) = (button.enabled, button.on_click);
        let out = self.interaction.event(event, enabled, cx.size());
        if out.capture {
            cx.capture();
        }
        if out.changed {
            let node = cx.node();
            cx.lease().dirty(node, PAINT_LANE);
        }
        if out.activate {
            on_click.click(cx.lease());
        }
        out.handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let button = cx.widget::<Button<C>>()?;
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
    let max_text_w = content_max_width(cx.committed_max_width(), insets, 0.0);
    cx.text_str_within(
        [center_x, center_y],
        text.as_str(),
        *style,
        max_text_w,
        Align2::CENTER_CENTER,
        look.paint(ink),
    );
}
