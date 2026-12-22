//! [`Switch`]: a setting that is on or off, with an optional label.

use std::marker::PhantomData;
use std::time::Duration;

use kui_core::anim::{Activity, MotionMode};
use kui_core::input::{CursorIcon, Event, Handled, Key, NamedKey};
use kui_core::layout::{Align2, Size, device_px};
use kui_core::node::{LaneBits, MountSpec};
use kui_core::phase::{
    Body, CursorCx, EventCx, Lease, MeasureCx, PAINT, PROPS, PaintCx, PropsCx, Rd, lane,
};
use kui_records::{RowIndex, RowKind, RowLocal};
use kui_text::StyleId;

use crate::button::Interaction;
use crate::change::{Bind, Change, OnChange, Put, ValueSource};
use crate::control::{content_max_width, control_cursor, control_spec, measure_labeled};
use crate::feel::{Finish, Motion, Part, PartDraw, State, fidelity, paint_part};
use crate::kinds;
use crate::look::{Look, Mute, WidgetInput, WidgetProps};
use crate::text::Text;
use crate::theme::Token;
use crate::widget::Widget;

/// The Paint lane, marked when the switch's look changes.
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);
/// The Props lane, marked as a slide starts.
const PROPS_LANE: LaneBits = LaneBits::from_bits(1 << PROPS);
/// The groove's size, in points: as tall as the smallest hit target.
const GROOVE: Size = Size::new(36.0, 20.0);
/// The knob's side, in points.
const KNOB: f32 = 18.0;
/// The groove left around the knob at rest, in points.
const KNOB_INSET: f32 = 0.5 * (GROOVE.height - KNOB);
/// How far the knob travels between off and on, in points.
const TRAVEL: f32 = GROOVE.width - KNOB - 2.0 * KNOB_INSET;
/// The space between the groove and the label, in points.
const LABEL_GAP: f32 = 8.0;
/// What stands left of a label.
const LABEL_CHROME: f32 = GROOVE.width + LABEL_GAP;
/// The channel of the knob's slide: where the knob is, 0 off and 1 on.
const CH_KNOB: u16 = 0;

/// A switch: a knob in a groove, on the right and filled when it is on, and
/// a label beside it that is part of its target.
///
/// It is for a setting that takes effect at once; a
/// [`Checkbox`](crate::Checkbox) picks among things.
///
/// It never keeps its own value. [`Switch::bind`] reads and writes a
/// `Local<bool>` through a lens; [`Switch::of`] reads any `bool` source, and
/// [`Switch::then`] hands each [`Change`] to the app, which decides.
///
/// A click anywhere on the switch or its label, on its release, or Space on
/// its release while it has the focus, asks for the other value; a press that
/// is cancelled, or let go outside, asks for nothing. Enter passes on to an
/// ancestor that takes keys (a form's submit). A click does not move the
/// focus to it, as on macOS.
///
/// It reads its cells in Paint, so a flip costs one Paint and lays nothing
/// out. The fill changes in the input's own frame, as it is the value; the
/// knob then slides over the theme's [`Motion::Select`] time. It slides only
/// when the user's change was taken: one the app refuses moves nothing, and a
/// value the app writes shows at once. With reduced motion it jumps.
///
/// Its label is the app's own text in the app's own style.
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Action, Marks, StateId};
/// use kui_text::StyleId;
/// use kui_widgets::{Switch, Ui};
///
/// kui_core::state! {
///     struct Prefs {
///         sounds: Local<bool>,
///     }
/// }
///
/// fn save(_prefs: &mut Prefs, _marks: &mut Marks) {}
///
/// fn view(ui: &mut Ui<'_>, prefs: StateId<Prefs>, body: StyleId) {
///     ui.add(
///         Switch::bind(Prefs::sounds(prefs))
///             .label("Play sounds", body)
///             .then(Action::on(prefs, save)),
///     );
/// }
/// # let _ = view;
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Switch<V = bool, C = (), Blk = ()> {
    value: V,
    on_change: C,
    blocked: Blk,
    label: Option<(Text, StyleId)>,
    enabled: bool,
}

impl Switch {
    /// A switch showing `value` (a `bool`, or a lens on a `bool` cell). It
    /// changes nothing itself: [`Self::then`] hands each change to the app.
    #[must_use]
    pub const fn of<V: ValueSource<bool>>(value: V) -> Switch<V> {
        Self::made(value, ())
    }

    const fn made<V, C>(value: V, on_change: C) -> Switch<V, C> {
        Switch {
            value,
            on_change,
            blocked: (),
            label: None,
            enabled: true,
        }
    }

    /// A switch bound to a `Local<bool>`: it reads the cell through `lens`
    /// and writes the value the user chose into it, in the input's own
    /// frame.
    #[must_use]
    pub fn bind<B: Bind<bool>>(lens: B) -> Switch<B::Read, Put<B>> {
        Self::made(lens.source(), Put(lens))
    }
}

impl<V: ValueSource<bool>, C: OnChange<bool>, Blk: ValueSource<bool>> Switch<V, C, Blk> {
    /// Also runs `also` with each change, after what the switch does
    /// already (for a bound switch, after the cell is written).
    #[must_use]
    pub fn then<A: OnChange<bool>>(self, also: A) -> Switch<V, (C, A), Blk> {
        Switch {
            value: self.value,
            on_change: (self.on_change, also),
            blocked: self.blocked,
            label: self.label,
            enabled: self.enabled,
        }
    }

    /// Drawn [`State::Blocked`], the disabled look, while `blocked` is true
    /// (a `bool`, or a lens on a `bool` cell). The look alone, as a
    /// checkbox's ([`Checkbox::blocked`](crate::Checkbox::blocked)): the
    /// switch still takes the focus, a click and Space.
    #[must_use]
    pub fn blocked<Y: ValueSource<bool>>(self, blocked: Y) -> Switch<V, C, Y> {
        Switch {
            value: self.value,
            on_change: self.on_change,
            blocked,
            label: self.label,
            enabled: self.enabled,
        }
    }

    /// With `text` beside the switch in `style`; a click on it flips the
    /// switch.
    #[must_use]
    pub fn label(mut self, text: impl Into<Text>, style: StyleId) -> Self {
        self.label = Some((text.into(), style));
        self
    }

    /// Enabled or not: a disabled switch draws disabled and asks for
    /// nothing.
    #[must_use]
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// What the switch says of itself: the one place its value and states
    /// are read for its look.
    fn facts(&self, rd: &Rd<'_, lane::Paint>) -> Facts {
        Facts {
            on: self.value.read_value(rd),
            blocked: self.blocked.read_value(rd),
            enabled: self.enabled,
        }
    }
}

/// A switch's value and states. Its name is its label's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Facts {
    on: bool,
    blocked: bool,
    enabled: bool,
}

impl Facts {
    /// The knob's look: disabled beats all, then blocked, then what the
    /// pointer does. The side and the fill say on, not a look of its own.
    fn knob(self, interaction: Interaction) -> State {
        if !self.enabled {
            State::Disabled
        } else if self.blocked {
            State::Blocked
        } else {
            interaction.state(true)
        }
    }

    /// The groove's and the fill's look: still under the pointer.
    fn groove(self) -> State {
        match self.knob(Interaction::default()) {
            still @ (State::Disabled | State::Blocked) => still,
            _ => State::Idle,
        }
    }

    /// Where the knob rests, on [`CH_KNOB`]'s scale.
    const fn rest(self) -> f32 {
        if self.on { 1.0 } else { 0.0 }
    }
}

impl<V: ValueSource<bool>, C: OnChange<bool>, Blk: ValueSource<bool>> Widget for Switch<V, C, Blk> {
    type Body = SwitchBody<V, C, Blk>;

    fn spec(&self) -> MountSpec {
        control_spec(
            kinds::SWITCH,
            Part::THUMB.chassis(),
            Part::TRACK.cap() + Part::FILL.cap(),
            self.enabled,
            self.label.as_ref(),
        )
    }

    fn make() -> SwitchBody<V, C, Blk> {
        SwitchBody {
            interaction: Interaction::default(),
            drawn: Facts {
                on: false,
                blocked: false,
                enabled: true,
            },
            sliding: None,
            shift: None,
            widget: PhantomData,
        }
    }
}

/// [`Switch`]'s body: its interaction state, what its last Paint drew, and
/// the knob's slide.
pub struct SwitchBody<V, C, Blk> {
    interaction: Interaction,
    drawn: Facts,
    /// The value the running slide goes to. A Paint that drew another (the
    /// app wrote the cell meanwhile) ends it: the knob then stands at its
    /// own place.
    sliding: Option<bool>,
    /// The knob's shift from its resting place its row holds, in points.
    shift: Option<f32>,
    widget: PhantomData<Holds<V, C, Blk>>,
}

/// What a [`SwitchBody`] stands for: its widget's type parameters, held as
/// a function's output so the body is `Send` and covariant whatever they
/// are.
type Holds<V, C, Blk> = fn() -> (V, C, Blk);

impl<V: ValueSource<bool>, C: OnChange<bool>, Blk: ValueSource<bool>> Body
    for SwitchBody<V, C, Blk>
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let switch = rd.widget::<Switch<V, C, Blk>>();
        let layout = switch.look.layout(rd, Part::TRACK);
        let width = if switch.label.is_some() {
            LABEL_CHROME
        } else {
            GROOVE.width
        };
        measure_labeled(cx, layout, width, GROOVE.height, switch.label.as_ref())
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let switch = rd.widget::<Switch<V, C, Blk>>();
        let look = switch.look;
        let facts = switch.facts(rd);
        // A recheck draws as Paint would and changes nothing.
        if !cx.is_recheck() {
            if !facts.enabled {
                self.interaction.release();
            }
            self.drawn = facts;
        }
        let ring = if self.interaction.ring(facts.enabled) {
            let ring = Part::THUMB.ring();
            ring.map(|ring| look.recipe(rd, ring, Finish::Neutral))
        } else {
            None
        };
        let scale = cx.scale();
        let insets = look.layout(rd, Part::TRACK).insets;
        let center_y = insets.top + 0.5 * (cx.size().height - insets.top - insets.bottom);
        let snap = |v: f32| (v * scale).round() / scale;
        let (left, top) = (snap(insets.left), snap(center_y - 0.5 * GROOVE.height));
        let groove = [left, top, left + GROOVE.width, top + GROOVE.height];
        let track = look.recipe(rd, Part::TRACK, Finish::Neutral);
        let _ = paint_part(
            cx,
            look,
            PartDraw::new(track, facts.groove(), groove).ring(ring),
        );
        if facts.on {
            let fill = look.recipe(rd, Part::FILL, Finish::Primary);
            let _ = paint_part(cx, look, PartDraw::new(fill, facts.groove(), groove));
        }
        // The knob at its resting place, on a row of its own that the slide
        // moves.
        let x = left + KNOB_INSET + TRAVEL * facts.rest();
        let y = top + KNOB_INSET;
        let thumb = look.recipe(rd, Part::THUMB, Finish::Neutral);
        let knob = PartDraw::new(
            thumb,
            facts.knob(self.interaction),
            [x, y, x + KNOB, y + KNOB],
        );
        if let Some(row) = cx.row(0) {
            cx.group(row, |cx| {
                let _ = paint_part(cx, look, knob);
            });
        }
        if let Some((text, style)) = &switch.label {
            let ink = if facts.groove() == State::Idle {
                Token::Text
            } else {
                Token::Muted
            };
            // In whole device pixels, as Measure counts the chrome.
            let at = (device_px(insets.left, scale) + device_px(LABEL_CHROME, scale)) as f32;
            let room = content_max_width(cx.committed_max_width(), insets, LABEL_CHROME, scale);
            cx.text_str_within(
                [at / scale, center_y],
                text.as_str(),
                *style,
                room,
                Align2::LEFT_CENTER,
                look.paint(ink),
            );
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let Some(row) = cx.row(0) else {
            return;
        };
        let runs = self.sliding == Some(self.drawn.on)
            && cx.motion_mode() != MotionMode::Off
            && !cx.anim_settled(CH_KNOB);
        let at = cx.anim_value(CH_KNOB).filter(|_| runs);
        if at.is_none() {
            self.sliding = None;
        }
        let rest = self.drawn.rest();
        let shift = TRAVEL * (at.unwrap_or(rest) - rest);
        if cx.full() || self.shift != Some(shift) {
            let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
            let place = RowLocal::new(parent, RowKind::Affine).with_translation(shift, 0.0);
            cx.delta().write_row(row, place);
            self.shift = Some(shift);
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        // Enter passes on, to an ancestor that takes keys (a form's
        // submit): the switch never sees it.
        if matches!(
            event,
            Event::Key {
                key: Key::Named(NamedKey::Enter),
                ..
            }
        ) {
            return Handled::No;
        }
        let Some(switch) = cx.widget::<Switch<V, C, Blk>>() else {
            return Handled::No;
        };
        let (look, enabled) = (switch.look, switch.enabled);
        let (value, on_change) = (switch.value, switch.on_change);
        // Against the look as drawn: a blocked switch shows neither hover
        // nor press, and still takes the input.
        let drawn = Facts {
            enabled,
            ..self.drawn
        };
        let size = cx.size();
        let out = (self.interaction).event_with(event, enabled, size, |now| drawn.knob(now));
        if out.capture {
            cx.capture();
        }
        let node = cx.node();
        if out.changed {
            cx.lease().dirty(node, PAINT_LANE);
        }
        // A switch whose value's state is gone asks for nothing.
        if out.activate
            && let Some(from) = value.peek_value(cx.lease())
        {
            let to = !from;
            on_change.change(cx.lease(), Change { from, to });
            // Read again: the app may have refused the change, and then
            // nothing moves.
            if value.peek_value(cx.lease()) == Some(to)
                && let Some((time, curve)) = slide_time(cx.lease(), look)
            {
                let lease = cx.lease();
                if self.sliding.is_none() {
                    // The app may have ended a slide by its own write, and
                    // its track still runs: this one starts from rest.
                    let _ = lease.cancel_animation(node, CH_KNOB);
                }
                self.sliding = Some(to);
                let (off, on) = (0.0, 1.0);
                let (start, end) = if to { (off, on) } else { (on, off) };
                lease.retarget_track(node, CH_KNOB, Activity::Decorative, start, end, time, curve);
                lease.dirty(node, PROPS_LANE);
            }
        }
        out.handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let switch = cx.widget::<Switch<V, C, Blk>>()?;
        Some(control_cursor(switch.enabled))
    }
}

/// How long the knob slides under `look`, and its curve: the thumb's
/// [`Motion::Select`]. `None` when nothing moves: reduced motion, a part of
/// the window kept still, a still feel, or a theme that gives it no time.
fn slide_time(lease: &Lease<'_>, look: Look) -> Option<(Duration, kui_core::anim::Curve)> {
    let feel = look.try_feel_untracked(lease)?;
    let select = feel.recipe(Part::THUMB, Finish::Neutral).motion[Motion::Select as usize];
    (fidelity::MOTION
        && lease.motion_mode() != MotionMode::Off
        && !look.muted().contains(Mute::MOTION)
        && !feel.is_still()
        && select.ms > 0)
        .then(|| {
            (
                Duration::from_millis(u64::from(select.ms)),
                select.curve.to_core(),
            )
        })
}
