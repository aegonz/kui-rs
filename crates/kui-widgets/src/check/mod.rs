//! [`Checkbox`]: a box that is on, off or mixed, with an optional label.

use std::marker::PhantomData;

use kui_core::input::{CursorIcon, Event, Handled, Key, NamedKey};
use kui_core::layout::{Align2, EdgeInsets, Size, device_px};
use kui_core::node::{LaneBits, MountSpec};
use kui_core::phase::{Body, CursorCx, EventCx, MeasureCx, PAINT, PaintCx, Rd, lane};
use kui_records::Paint;
use kui_text::StyleId;

use crate::button::Interaction;
use crate::change::{Bind, Change, OnChange, Put, ValueSource};
use crate::control::{content_max_width, control_cursor, control_spec, measure_labeled};
use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::icon::{Glyph, IconSize, paint_icon};
use crate::kinds;
use crate::look::{WidgetInput, WidgetProps};
use crate::text::Text;
use crate::theme::Token;
use crate::widget::Widget;

/// The Paint lane, marked when the box's look changes.
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);
/// The smallest side of the node, in points: a control's hit target is never
/// under 20 by 20, though its box is drawn at its part's room (18).
const MIN_HIT: f32 = 20.0;
/// The space between the box's hit square and the label, in points.
const LABEL_GAP: f32 = 6.0;

/// A checkbox: a box that is on, off or mixed, and a label beside it that
/// is part of its target.
///
/// It never keeps its own value. [`Checkbox::bind`] reads and writes a
/// `Local<bool>` through a lens: no reducer to write.
/// [`Checkbox::of`] reads any `bool` source and hands each
/// [`Change`] to the app, which decides. A click anywhere on the box or
/// its label, or Space on its release while it has the focus, asks for
/// the other value; on a mixed box it asks for on. Enter passes on to an
/// ancestor that takes keys (a form's submit). A click does not move the
/// focus to it, as on macOS.
///
/// It reads its cells in Paint, so a flip costs one Paint and lays
/// nothing out. Its face does not move: off, hover and press change its
/// look in the input's own frame. On or mixed, the box is drawn
/// [`State::Selected`] in [`Finish::Primary`] with the feel's
/// [`Glyph::Check`] or [`Glyph::Mixed`], and shows neither hover nor
/// press; disabled and on, it keeps its glyph, muted.
/// [`Checkbox::blocked`] draws it [`State::Blocked`], the disabled look,
/// while a source says so, and it still works, as a blocked
/// [`Toggle`](crate::Toggle) does.
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Action, ActionCx, Marks, StateId};
/// use kui_text::StyleId;
/// use kui_widgets::{Change, Checkbox, Ui};
///
/// kui_core::state! {
///     struct Prefs {
///         sounds: Local<bool>,
///         all_shown: Local<bool>,
///         some_shown: Local<bool>,
///     }
/// }
///
/// fn save(_prefs: &mut Prefs, _marks: &mut Marks) {}
///
/// fn show_all(prefs: &mut Prefs, marks: &mut Marks, change: Change<bool>) {
///     let _ = prefs.all_shown.set(marks, change.to);
///     let _ = prefs.some_shown.set(marks, false);
/// }
///
/// fn view(ui: &mut Ui<'_>, prefs: StateId<Prefs>, body: StyleId) {
///     // Bound: the box writes the cell, then tells the app.
///     ui.add(
///         Checkbox::bind(Prefs::sounds(prefs))
///             .label("Play sounds", body)
///             .then(Action::on(prefs, save)),
///     );
///     // Controlled: the app's reducer decides.
///     ui.add(
///         Checkbox::of(Prefs::all_shown(prefs), Action::new(prefs, (), all))
///             .mixed(Prefs::some_shown(prefs))
///             .label("Show all", body),
///     );
/// }
///
/// fn all(cx: &mut ActionCx<'_>, prefs: StateId<Prefs>, (): (), change: Change<bool>) {
///     let _ = cx.update(prefs, |p, marks| show_all(p, marks, change));
/// }
/// # let _ = view;
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Checkbox<V = bool, C = (), X = (), Blk = ()> {
    value: V,
    on_change: C,
    mixed: X,
    blocked: Blk,
    label: Option<(Text, StyleId)>,
    enabled: bool,
}

impl Checkbox {
    /// A checkbox showing `value` (a `bool`, or a lens on a `bool` cell)
    /// that hands each change to `on_change`; until the app writes the
    /// cell, nothing changes.
    #[must_use]
    pub const fn of<V: ValueSource<bool>, C: OnChange<bool>>(
        value: V,
        on_change: C,
    ) -> Checkbox<V, C> {
        Checkbox {
            value,
            on_change,
            mixed: (),
            blocked: (),
            label: None,
            enabled: true,
        }
    }

    /// A checkbox bound to a `Local<bool>`: it reads the cell through
    /// `lens` and writes the value the user chose into it, in the input's
    /// own frame. The same as `of(source, Put(lens))`, reading through the
    /// lens itself or, for an element, its read-only `LensAt`.
    #[must_use]
    pub fn bind<B: Bind<bool>>(lens: B) -> Checkbox<B::Read, Put<B>> {
        Self::of(lens.source(), Put(lens))
    }
}

impl<V: ValueSource<bool>, C: OnChange<bool>, X: ValueSource<bool>, Blk: ValueSource<bool>>
    Checkbox<V, C, X, Blk>
{
    /// Also runs `also` with each change, after what the box does already
    /// (for a bound box, after the cell is written).
    #[must_use]
    pub fn then<A: OnChange<bool>>(self, also: A) -> Checkbox<V, (C, A), X, Blk> {
        Checkbox {
            value: self.value,
            on_change: (self.on_change, also),
            mixed: self.mixed,
            blocked: self.blocked,
            label: self.label,
            enabled: self.enabled,
        }
    }

    /// Mixed while `mixed` is true: the dash shows, whatever the value is,
    /// and a click asks for on. The app clears it, or derives it.
    #[must_use]
    pub fn mixed<Y: ValueSource<bool>>(self, mixed: Y) -> Checkbox<V, C, Y, Blk> {
        Checkbox {
            value: self.value,
            on_change: self.on_change,
            mixed,
            blocked: self.blocked,
            label: self.label,
            enabled: self.enabled,
        }
    }

    /// Drawn [`State::Blocked`], the disabled look with a muted mark and
    /// label, while `blocked` is true (a `bool`, or a lens on a `bool`
    /// cell), read in Paint only: a flip of it costs one Paint and lays
    /// nothing out. Unlike [`Self::enabled`], a blocked box still takes the
    /// focus, a click and Space, and asks for the other value: the look
    /// alone, for a box the app holds back but does not stop. While it is
    /// blocked, hover and press do not show; its focus ring does.
    #[must_use]
    pub fn blocked<Y: ValueSource<bool>>(self, blocked: Y) -> Checkbox<V, C, X, Y> {
        Checkbox {
            value: self.value,
            on_change: self.on_change,
            mixed: self.mixed,
            blocked,
            label: self.label,
            enabled: self.enabled,
        }
    }

    /// With `text` beside the box in `style`; a click on it flips the box.
    #[must_use]
    pub fn label(mut self, text: impl Into<Text>, style: StyleId) -> Self {
        self.label = Some((text.into(), style));
        self
    }

    /// Enabled or not: a disabled box draws disabled and asks for nothing.
    #[must_use]
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

impl<V: ValueSource<bool>, C: OnChange<bool>, X: ValueSource<bool>, Blk: ValueSource<bool>> Widget
    for Checkbox<V, C, X, Blk>
{
    type Body = CheckboxBody<V, C, X, Blk>;

    fn spec(&self) -> MountSpec {
        // The chassis' property rows are reserved though a still face
        // writes none, so a press motion added later needs no remount.
        let mut spec = control_spec(
            kinds::CHECKBOX,
            Part::CHECK.chassis(),
            0,
            self.enabled,
            self.label.as_ref(),
        );
        spec.reserve = spec.reserve.glyph_run(1);
        spec
    }

    fn make() -> CheckboxBody<V, C, X, Blk> {
        CheckboxBody {
            interaction: Interaction::default(),
            on: false,
            blocked: false,
            widget: PhantomData,
        }
    }
}

/// [`Checkbox`]'s body: its interaction state, and whether its last Paint
/// drew it on (or mixed) and blocked.
pub struct CheckboxBody<V, C, X, Blk> {
    interaction: Interaction,
    /// On or mixed as last drawn: an on box shows no hover or press, so
    /// those mark nothing (`check_state`).
    on: bool,
    /// Blocked as last drawn: a blocked box is drawn disabled, so hover
    /// and press mark nothing either.
    blocked: bool,
    widget: PhantomData<Holds<V, C, X, Blk>>,
}

/// What a [`CheckboxBody`] stands for: its widget's type parameters, held
/// as a function's output so the body is `Send` and covariant whatever
/// they are.
type Holds<V, C, X, Blk> = fn() -> (V, C, X, Blk);

/// The chrome left of a label: the box's hit square and the gap.
const LABEL_CHROME: f32 = MIN_HIT + LABEL_GAP;

impl<V: ValueSource<bool>, C: OnChange<bool>, X: ValueSource<bool>, Blk: ValueSource<bool>> Body
    for CheckboxBody<V, C, X, Blk>
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let check = rd.widget::<Checkbox<V, C, X, Blk>>();
        let layout = check.look.layout(rd, Part::CHECK);
        // The hit square is at least 20 by 20 whatever the recipe's room.
        let extra_w = if check.label.is_some() {
            LABEL_CHROME
        } else {
            MIN_HIT
        };
        measure_labeled(cx, layout, extra_w, MIN_HIT, check.label.as_ref())
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let check = rd.widget::<Checkbox<V, C, X, Blk>>();
        let look = check.look;
        let enabled = check.enabled;
        if !enabled && !cx.is_recheck() {
            self.interaction.release();
        }
        let mixed = check.mixed.read_value(rd);
        let on = mixed || check.value.read_value(rd);
        let blocked = check.blocked.read_value(rd);
        // A recheck draws as Paint would and changes nothing.
        if !cx.is_recheck() {
            self.on = on;
            self.blocked = blocked;
        }
        // Blocked is the disabled look alone: the box still takes input.
        let drawn_enabled = enabled && !blocked;
        let finish = if on { Finish::Primary } else { Finish::Neutral };
        let recipe = look.recipe(rd, Part::CHECK, finish);
        let ring = if self.interaction.ring(enabled) {
            Part::CHECK.ring().map(|ring| look.recipe(rd, ring, finish))
        } else {
            None
        };
        let state = check_state(self.interaction, enabled, blocked, on);
        let Size { height, .. } = cx.size();
        let scale = cx.scale();
        // The part's layout, as Measure reads it: one box size and one
        // inset whatever the finish, so the box never moves when it flips.
        let layout = look.layout(rd, Part::CHECK);
        let insets = layout.insets;
        let side = layout.min.width.max(layout.min.height).min(MIN_HIT);
        let center_y = insets.top + 0.5 * (height - insets.top - insets.bottom);
        let snap = |v: f32| (v * scale).round() / scale;
        let lead = snap(insets.left + 0.5 * (MIN_HIT - side));
        let top = snap(center_y - 0.5 * side);
        let rect = [lead, top, lead + side, top + side];
        let ink = paint_part(cx, look, PartDraw::new(recipe, state, rect).ring(ring));
        // Disabled and on keeps its mark, in `Muted` (as Toggle's pip does);
        // otherwise a `Clear` ink draws no mark, as on every control.
        let ink = if drawn_enabled { ink } else { Token::Muted };
        if on
            && ink != Token::Clear
            && let Some(roles) = look.glyphs(rd)
        {
            let glyph = if mixed { Glyph::Mixed } else { Glyph::Check };
            let _drawn = paint_icon(
                cx,
                rect,
                roles.icon(glyph),
                roles.weights(),
                IconSize::S12,
                look.paint(ink),
            );
        }
        if let Some(label) = &check.label {
            let ink = if drawn_enabled {
                Token::Text
            } else {
                Token::Muted
            };
            paint_check_label(cx, insets, center_y, look.paint(ink), label);
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        // Enter passes on, to an ancestor that takes keys (a form's
        // submit): the box never sees it.
        if matches!(
            event,
            Event::Key {
                key: Key::Named(NamedKey::Enter),
                ..
            }
        ) {
            return Handled::No;
        }
        let Some(check) = cx.widget::<Checkbox<V, C, X, Blk>>() else {
            return Handled::No;
        };
        let (enabled, value, mixed, on_change) =
            (check.enabled, check.value, check.mixed, check.on_change);
        // Against the look as drawn: on or blocked, hover and press do not
        // show. A blocked box still takes the input.
        let (on, blocked) = (self.on, self.blocked);
        let out = self
            .interaction
            .event_with(event, enabled, cx.size(), |interaction| {
                check_state(interaction, enabled, blocked, on)
            });
        if out.capture {
            cx.capture();
        }
        if out.changed {
            let node = cx.node();
            cx.lease().dirty(node, PAINT_LANE);
        }
        // A box whose value's state is gone asks for nothing; a mixed
        // cell whose state is gone is not mixed.
        if out.activate
            && let Some(from) = value.peek_value(cx.lease())
        {
            let to = mixed.peek_value(cx.lease()).unwrap_or(false) || !from;
            on_change.change(cx.lease(), Change { from, to });
        }
        out.handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let check = cx.widget::<Checkbox<V, C, X, Blk>>()?;
        Some(control_cursor(check.enabled))
    }
}

/// The box's look: disabled beats all, then blocked, then on (or mixed)
/// is [`State::Selected`], above hover and press.
const fn check_state(interaction: Interaction, enabled: bool, blocked: bool, on: bool) -> State {
    if !enabled {
        State::Disabled
    } else if blocked {
        State::Blocked
    } else if on {
        State::Selected
    } else {
        interaction.state(true)
    }
}

/// The label right of the box's hit square, centred on `center_y`, the
/// middle of the node's height inside its insets. Outlined, so a box
/// without a label keeps a small Paint.
#[inline(never)]
fn paint_check_label(
    cx: &mut PaintCx<'_>,
    insets: EdgeInsets,
    center_y: f32,
    ink: Paint,
    (text, style): &(Text, StyleId),
) {
    let scale = cx.scale();
    // In whole device pixels, as Measure counts the chrome.
    let text_x = (device_px(insets.left, scale) + device_px(LABEL_CHROME, scale)) as f32 / scale;
    let max_text_w = content_max_width(cx.committed_max_width(), insets, LABEL_CHROME, scale);
    cx.text_str_within(
        [text_x, center_y],
        text.as_str(),
        *style,
        max_text_w,
        Align2::LEFT_CENTER,
        ink,
    );
}
