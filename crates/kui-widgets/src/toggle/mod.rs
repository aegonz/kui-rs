//! [`Toggle`]: a latched boolean control sharing the key chassis and
//! [`Interaction`] rules.
//!
//! When checked (latched), the toggle draws in [`State::Selected`] (which
//! outranks hover under Soft Rubber, keeping the sunken face and
//! [`Token::Accent`] ink) along with an indicator pip resolved solely from
//! theme [`Token`]s (zero literal colours).

use std::marker::PhantomData;

use kui_core::input::{CursorIcon, Event, Handled};
use kui_core::layout::{Align2, Size};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeKind, RecordReserve, SegmentSpec};
use kui_core::paint::CornerRadii;
use kui_core::phase::{
    Action, Body, CursorCx, EventCx, Lease, MeasureCx, PAINT, PaintCx, Rd, lane,
};
use kui_records::KindId;
use kui_text::StyleId;

use crate::button::Interaction;
use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::look::{WidgetInput, WidgetProps};
use crate::text::Text;
use crate::theme::Token;
use crate::widget::Widget;

/// Paint's lane bit, to mark on state or ring transitions.
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);

/// The toggle's node kind.
const KIND: NodeKind = NodeKind::new(5);

/// Diameter of the latched indicator pip in logical points.
pub const INDICATOR_SIZE: f32 = 6.0;

/// Horizontal gap between the indicator pip and an attached label in logical
/// points.
pub const INDICATOR_GAP: f32 = 6.0;

/// Chassis quads (`Part::Key` + `Part::FocusRing`) plus 1 indicator pip quad.
const RESERVE: RecordReserve =
    RecordReserve::NONE.records(KindId::Quad, Part::Key.cap() + Part::FocusRing.cap() + 1);

/// What a [`Toggle`] runs when activated (click, Enter, Space).
///
/// Implemented for `()` (no-op), [`Action<S, M, ()>`] (state-driven flip), and
/// [`Action<S, M, bool>`] (receives `!checked` from the last Build's props).
///
/// **Stale props within one input batch:** `Phases::dispatch` delivers an
/// entire input batch without running Build between inputs. A reducer that must
/// flip cleanly across two clicks in one batch (or latch once) reads and edits
/// its state cell directly rather than trusting `next` from stale props alone.
pub trait OnToggle: Copy + PartialEq + Send + 'static {
    /// Fire the toggle handler with proposed next state `next` (`!checked`).
    fn toggle(&self, lease: &mut Lease<'_>, next: bool);
}

impl OnToggle for () {
    fn toggle(&self, _lease: &mut Lease<'_>, _next: bool) {}
}

impl<S: 'static, M: Copy + PartialEq + Send + 'static> OnToggle for Action<S, M, ()> {
    fn toggle(&self, lease: &mut Lease<'_>, _next: bool) {
        lease.fire(self, ());
    }
}

impl<S: 'static, M: Copy + PartialEq + Send + 'static> OnToggle for Action<S, M, bool> {
    fn toggle(&self, lease: &mut Lease<'_>, next: bool) {
        lease.fire(self, next);
    }
}

/// Visual recipe state for a toggle.
///
/// Disabled beats all; `checked` selects [`State::Selected`] (outranking
/// hover); otherwise falls through to transient [`Interaction`].
#[must_use]
pub const fn toggle_state(interaction: Interaction, enabled: bool, checked: bool) -> State {
    if !enabled {
        State::Disabled
    } else if checked {
        State::Selected
    } else {
        interaction.state(true)
    }
}

/// Indicator pip token: never a literal colour.
const fn indicator_token(finish: Finish, enabled: bool, checked: bool) -> Token {
    if !enabled || !checked {
        Token::MutedDim
    } else if matches!(finish, Finish::Primary) {
        Token::AccentInk
    } else {
        Token::Accent
    }
}

/// A latched boolean control: draws a [`Part::Key`] chassis, a theme-token
/// indicator pip, and an optional text label in the active feel's state ink.
///
/// When `checked` is `true` and `enabled` is `true`, the toggle draws in
/// [`State::Selected`] (sunken face and [`Token::Accent`] ink on Neutral feels,
/// outranking hover so hovering a latched toggle does not pop it back up or
/// dirty Paint).
///
/// ```
/// use kui_widgets::{Finish, Toggle};
///
/// let t = Toggle::new(true, ()).finish(Finish::Neutral);
/// assert!(t.checked);
/// assert!(t.enabled);
/// assert!(t.label.is_none());
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Toggle<C = ()> {
    /// Whether the control is currently latched on.
    pub checked: bool,
    /// Action fired when activated (click, Enter, Space).
    pub on_toggle: C,
    /// Optional text label drawn beside the indicator pip.
    pub label: Option<(Text, StyleId)>,
    /// Chassis finish family.
    pub finish: Finish,
    /// Whether the toggle takes input.
    pub enabled: bool,
}

impl<C: OnToggle> Toggle<C> {
    /// A neutral, enabled toggle with latched state `checked` and handler
    /// `on_toggle`.
    pub const fn new(checked: bool, on_toggle: C) -> Self {
        Self {
            checked,
            on_toggle,
            label: None,
            finish: Finish::Neutral,
            enabled: true,
        }
    }

    /// A neutral, enabled toggle showing `text` in `style` beside its
    /// indicator pip.
    #[must_use]
    pub fn labeled(checked: bool, text: impl Into<Text>, style: StyleId, on_toggle: C) -> Self {
        Self {
            checked,
            on_toggle,
            label: Some((text.into(), style)),
            finish: Finish::Neutral,
            enabled: true,
        }
    }

    /// Attach or replace the toggle's label (`text` in declared `style`).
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

    /// With the Primary finish.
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
}

impl<C: OnToggle> Widget for Toggle<C> {
    type Body = ToggleBody<C>;

    fn spec(&self) -> MountSpec {
        let flags = if self.enabled {
            NodeFlags::POINTER | NodeFlags::CURSOR | NodeFlags::FOCUSABLE
        } else {
            NodeFlags::POINTER | NodeFlags::CURSOR
        };
        let reserve = match &self.label {
            None => RESERVE,
            Some((text, _)) => RESERVE.glyph_run(u32::try_from(text.len()).unwrap_or(u32::MAX)),
        };
        MountSpec {
            flags,
            reserve,
            ..MountSpec::new(KIND).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> ToggleBody<C> {
        ToggleBody {
            interaction: Interaction::default(),
            toggle: PhantomData,
        }
    }
}

/// [`Toggle`]'s body: transient [`Interaction`] state only.
pub struct ToggleBody<C> {
    interaction: Interaction,
    toggle: PhantomData<fn() -> C>,
}

impl<C> ToggleBody<C> {
    /// Its transient interaction state.
    pub const fn interaction(&self) -> Interaction {
        self.interaction
    }

    /// The resolved visual [`State`] drawn for props `(enabled, checked)`.
    pub const fn state(&self, enabled: bool, checked: bool) -> State {
        toggle_state(self.interaction, enabled, checked)
    }
}

impl<C: OnToggle> Body for ToggleBody<C> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let toggle = rd.widget::<Toggle<C>>();
        let layout = toggle.look.read(rd).layout(rd, Part::Key);
        let insets = layout.insets;
        if let Some((ref text, style)) = toggle.label {
            let measured = cx.text(text.as_str(), style);
            let content_w = INDICATOR_SIZE + INDICATOR_GAP + measured.size.width;
            let content_h = measured.size.height.max(INDICATOR_SIZE);
            let raw = Size::new(
                (content_w + insets.left + insets.right).max(layout.min.width),
                (content_h + insets.top + insets.bottom).max(layout.min.height),
            );
            let size = cx.constraints().constrain(raw);
            if let Some(first_baseline) = measured.first_baseline {
                let center_y = insets.top + 0.5 * (size.height - insets.top - insets.bottom);
                cx.set_baseline((center_y - 0.5 * measured.size.height + first_baseline).max(0.0));
            }
            size
        } else {
            let raw = Size::new(
                (INDICATOR_SIZE + insets.left + insets.right).max(layout.min.width),
                (INDICATOR_SIZE + insets.top + insets.bottom).max(layout.min.height),
            );
            cx.constraints().constrain(raw)
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let toggle = rd.widget::<Toggle<C>>();
        let look = toggle.look;
        let scope = look.read(rd);
        let recipe = scope.recipe(rd, Part::Key, toggle.finish);
        let ring = self
            .interaction
            .ring(toggle.enabled)
            .then(|| scope.recipe(rd, Part::FocusRing, toggle.finish));
        if !toggle.enabled && !cx.is_recheck() {
            self.interaction.release();
        }
        let size = cx.size();
        let state = toggle_state(self.interaction, toggle.enabled, toggle.checked);
        let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]).ring(ring);
        let ink = paint_part(cx, look, part);

        let insets = recipe.layout.insets;
        let press_dy = if matches!(state, State::Pressed | State::Selected) {
            recipe.press.dy
        } else {
            0.0
        };
        let inner_w = (size.width - insets.left - insets.right).max(0.0);
        let inner_h = (size.height - insets.top - insets.bottom).max(0.0);
        let center_y = insets.top + 0.5 * inner_h + press_dy;

        let pip_x = if toggle.label.is_some() {
            insets.left
        } else {
            insets.left + 0.5 * (inner_w - INDICATOR_SIZE)
        };
        let pip_y = center_y - 0.5 * INDICATOR_SIZE;
        let pip_tok = indicator_token(toggle.finish, toggle.enabled, toggle.checked);
        cx.fill_rrect(
            [pip_x, pip_y, pip_x + INDICATOR_SIZE, pip_y + INDICATOR_SIZE],
            CornerRadii::all(INDICATOR_SIZE * 0.5),
            look.paint(pip_tok),
        );

        if let Some((ref text, style)) = toggle.label
            && ink != Token::Clear
        {
            let text_x = insets.left + INDICATOR_SIZE + INDICATOR_GAP;
            cx.text_str(
                [text_x, center_y],
                text.as_str(),
                style,
                Align2::LEFT_CENTER,
                look.paint(ink),
            );
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(toggle) = cx.widget::<Toggle<C>>() else {
            return Handled::No;
        };
        let (enabled, checked, on_toggle) = (toggle.enabled, toggle.checked, toggle.on_toggle);
        let before_state = toggle_state(self.interaction, enabled, checked);
        let before_ring = self.interaction.ring(enabled);
        let out = self.interaction.event(event, enabled, cx.size());
        let after_state = toggle_state(self.interaction, enabled, checked);
        let after_ring = self.interaction.ring(enabled);
        if out.capture {
            cx.capture();
        }
        if after_state != before_state || after_ring != before_ring {
            let node = cx.node();
            cx.lease().dirty(node, PAINT_LANE);
        }
        if out.activate {
            on_toggle.toggle(cx.lease(), !checked);
        }
        out.handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let toggle = cx.widget::<Toggle<C>>()?;
        Some(if toggle.enabled {
            CursorIcon::Pointer
        } else {
            CursorIcon::NotAllowed
        })
    }
}
