//! [`Toggle`]: a latched boolean control sharing the key chassis and
//! [`Interaction`] rules.
//!
//! When checked (latched), the toggle draws in [`State::Selected`] (which
//! outranks hover so hovering a latched toggle keeps its selected recipe and
//! skips Paint) along with an indicator pip resolved solely from theme
//! [`Token`]s (zero literal colours).

use std::marker::PhantomData;

use kui_core::input::{CursorIcon, Event, Handled};
use kui_core::layout::{Align2, Size, device_px};
use kui_core::node::MountSpec;
use kui_core::paint::CornerRadii;
use kui_core::phase::{
    Action, Body, CursorCx, EventCx, Lease, MeasureCx, PaintCx, PropsCx, Rd, lane,
};
use kui_text::StyleId;

use crate::button::Interaction;
use crate::chassis::{self, ChassisMotion};
use crate::control::{content_max_width, control_cursor, control_spec, measure_labeled, press_dy};
use crate::feel::{Finish, Part, PartDraw, Recipe, State, paint_part, paint_part_styled};
use crate::fx::{EffectSet, FxOverride};
use crate::kinds;
use crate::look::{Look, Mute, Themed, WidgetInput, WidgetProps};
use crate::segmented::BoolSource;
use crate::text::Text;
use crate::theme::Token;
use crate::widget::Widget;

/// Diameter of the latched indicator pip in logical points.
const INDICATOR_SIZE: f32 = 6.0;

/// Horizontal gap between the indicator pip and an attached label in logical
/// points.
const INDICATOR_GAP: f32 = 6.0;

/// What a [`Toggle`] runs when activated (click, Enter, Space).
///
/// Implemented for `()` (no-op) and [`Action<S, M, ()>`] (state-reading flip).
/// Because `Phases::dispatch` delivers an entire input batch without running
/// Build between inputs, reducers always read and flip their own state cell
/// directly rather than relying on a stale boolean captured from the last
/// Build's props.
pub trait OnToggle: Copy + PartialEq + Send + 'static {
    /// Fire the toggle handler through the window's lease.
    fn toggle(&self, lease: &mut Lease<'_>);
}

impl OnToggle for () {
    fn toggle(&self, _lease: &mut Lease<'_>) {}
}

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static> OnToggle for Action<S, M, ()> {
    fn toggle(&self, lease: &mut Lease<'_>) {
        lease.fire(self, ());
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

/// Visual recipe state for a toggle with optional blocked cell look.
///
/// Disabled beats all; `blocked` selects [`State::Blocked`] (still taking
/// clicks); `checked` selects [`State::Selected`] (outranking hover);
/// otherwise falls through to transient [`Interaction`].
#[inline]
const fn toggle_visual_state(
    interaction: Interaction,
    enabled: bool,
    checked: bool,
    blocked: bool,
) -> State {
    if !enabled {
        State::Disabled
    } else if blocked {
        State::Blocked
    } else if checked {
        State::Selected
    } else {
        interaction.state(true)
    }
}

/// Indicator pip token: never a literal colour.
///
/// Disabled or blocked toggles preserve a checked signal by token alone:
/// [`Token::Muted`] when `checked && (!enabled || blocked)` versus
/// [`Token::MutedDim`] when unchecked.
const fn indicator_token(finish: Finish, enabled: bool, checked: bool, blocked: bool) -> Token {
    if !checked {
        Token::MutedDim
    } else if !enabled || blocked {
        Token::Muted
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
/// dirty Paint). With [`Self::blocked`], a blocked cell draws [`State::Blocked`]
/// in Paint only (`0` Build/Measure/Place) while still taking presses and
/// firing `on_toggle`.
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
pub struct Toggle<C = (), Blk = ()> {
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
    /// Per-instance overlay-band effect override (`.fx` / `.fx_also`).
    fx: FxOverride,
    /// Optional blocked look source (`()` = never blocked), read in Paint only.
    blocked: Blk,
}

impl<C: OnToggle> Toggle<C, ()> {
    /// A neutral, enabled toggle with latched state `checked` and handler
    /// `on_toggle`.
    pub const fn new(checked: bool, on_toggle: C) -> Self {
        Self {
            checked,
            on_toggle,
            label: None,
            finish: Finish::Neutral,
            enabled: true,
            fx: FxOverride::Theme,
            blocked: (),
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
            fx: FxOverride::Theme,
            blocked: (),
        }
    }
}

impl<C: OnToggle, Blk: BoolSource> Toggle<C, Blk> {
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

    /// Draw the [`State::Blocked`] interlock look from `blocked` (`bool` or a
    /// `bool` cell lens read in Paint only with `0` Build/Measure/Place).
    ///
    /// Unlike [`Self::enabled`], a blocked toggle still takes pointer and key
    /// presses and fires `on_toggle` (raising [`crate::Cue::Blocked`]).
    #[must_use]
    pub fn blocked<B: BoolSource>(self, blocked: B) -> Toggle<C, B> {
        Toggle {
            checked: self.checked,
            on_toggle: self.on_toggle,
            label: self.label,
            finish: self.finish,
            enabled: self.enabled,
            fx: self.fx,
            blocked,
        }
    }

    /// Replace the theme feel's [`EffectSet`] for this toggle instance.
    /// Passing [`EffectSet::NONE`] silences theme effects on this toggle.
    ///
    /// # Panics
    ///
    /// When any recipe in `set` violates the `WFX1` budgets for [`Part::Key`].
    #[must_use]
    pub const fn fx(mut self, set: &'static EffectSet) -> Self {
        assert!(
            set.fits_part(Part::Key),
            "a per-instance toggle EffectSet violates the WFX1 budgets"
        );
        self.fx = FxOverride::Replace(set);
        self
    }

    /// Overlay non-empty cue entries from `set` on top of the theme feel's
    /// [`EffectSet`] for this toggle instance (entries in `set` win per cue;
    /// cues left `None` fall back to the theme feel).
    ///
    /// # Panics
    ///
    /// When any recipe in `set` violates the `WFX1` budgets for [`Part::Key`].
    #[must_use]
    pub const fn fx_also(mut self, set: &'static EffectSet) -> Self {
        assert!(
            set.fits_part(Part::Key),
            "a per-instance toggle EffectSet violates the WFX1 budgets"
        );
        self.fx = FxOverride::Overlay(set);
        self
    }
}

impl<C: OnToggle, Blk: BoolSource> Widget for Toggle<C, Blk> {
    type Body = ToggleBody<C, Blk>;

    fn spec(&self) -> MountSpec {
        control_spec(
            kinds::TOGGLE,
            Part::Key.chassis(),
            1,
            self.enabled,
            self.label.as_ref(),
        )
    }

    fn make() -> ToggleBody<C, Blk> {
        ToggleBody {
            interaction: Interaction::default(),
            motion: ChassisMotion::new(),
            toggle: PhantomData,
        }
    }
}

/// [`Toggle`]'s body: transient [`Interaction`] and chassis motion state.
pub struct ToggleBody<C, Blk = ()> {
    interaction: Interaction,
    motion: ChassisMotion,
    toggle: PhantomData<fn() -> (C, Blk)>,
}

impl<C, Blk> ToggleBody<C, Blk> {
    /// Its transient interaction state.
    #[must_use]
    pub const fn interaction(&self) -> Interaction {
        self.interaction
    }

    /// The resolved visual [`State`] drawn for props `(enabled, checked)`.
    #[must_use]
    pub const fn state(&self, enabled: bool, checked: bool) -> State {
        toggle_state(self.interaction, enabled, checked)
    }

    /// Cold paint path for toggles with active press scale, release ease, or
    /// fade routing (`P1`, `R7`). Resting toggles record ungrouped on `origin_row`.
    #[cold]
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "cold paint path outlined from ToggleBody::paint to keep steady feel switches lean"
    )]
    fn paint_cold(
        &mut self,
        cx: &mut PaintCx<'_>,
        toggle: &Toggle<C, Blk>,
        look: Look,
        recipe: &Recipe,
        state: State,
        size: Size,
        ring: Option<&Recipe>,
        center_y: f32,
        pip_rect: [f32; 4],
        pip_radii: CornerRadii,
        pip_paint: kui_records::Paint,
    ) {
        let tracks_size = self.motion.tracks_size();
        let chassis_row = tracks_size.then(|| self.motion.chassis_row(cx)).flatten();
        let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]).ring(ring);
        if ring.is_none() && !self.motion.has_fade() {
            let draw_plain = |cx: &mut PaintCx<'_>| {
                let ink = paint_part(cx, look, part);
                cx.fill_rrect(pip_rect, pip_radii, pip_paint);
                if let Some(ref label) = toggle.label
                    && ink != Token::Clear
                {
                    paint_toggle_label(cx, look, recipe, center_y, ink, label);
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
        if let Some(row) = chassis_row {
            cx.group(row, |cx| cx.fill_rrect(pip_rect, pip_radii, pip_paint));
        } else {
            cx.fill_rrect(pip_rect, pip_radii, pip_paint);
        }

        if let Some(ref label) = toggle.label {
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
                            paint_toggle_label(cx, look, recipe, center_y, under, label);
                        });
                    } else {
                        paint_toggle_label(cx, look, recipe, center_y, under, label);
                    }
                }
                if over != Token::Clear {
                    cx.group(fade, |cx| {
                        paint_toggle_label(cx, look, recipe, center_y, over, label);
                    });
                }
            } else if ink != Token::Clear {
                // The live ink alone: on the chassis row, with the press scale.
                if let Some(row) = chassis_row {
                    cx.group(row, |cx| {
                        paint_toggle_label(cx, look, recipe, center_y, ink, label);
                    });
                } else {
                    paint_toggle_label(cx, look, recipe, center_y, ink, label);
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
        toggle: &Themed<Toggle<C, Blk>>,
    ) {
        let look = toggle.look;
        let feel = look.props_feel(rd, cx);
        if self.motion.note_feel(look, feel) || toggle.fx.is_override() {
            let target =
                chassis::ControlTarget::new(look, Part::Key, toggle.finish, toggle.enabled);
            let state = toggle_state(self.interaction, toggle.enabled, toggle.checked);
            let focused = self.interaction.ring(toggle.enabled);
            self.motion
                .sync_ambient_cold(cx, target, feel, toggle.fx, state, focused);
        }
        self.motion.write_props(cx, look, toggle.enabled);
        self.motion.finish_first_run(cx);
    }
}

impl<C: OnToggle, Blk: BoolSource> Body for ToggleBody<C, Blk> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let toggle = rd.widget::<Toggle<C, Blk>>();
        self.motion.note_look(toggle.look);
        let layout = toggle.look.layout(rd, Part::Key);
        let extra_w = if toggle.label.is_some() {
            INDICATOR_SIZE + INDICATOR_GAP
        } else {
            INDICATOR_SIZE
        };
        measure_labeled(cx, layout, extra_w, INDICATOR_SIZE, toggle.label.as_ref())
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let toggle = rd.widget::<Toggle<C, Blk>>();
        let look = toggle.look;
        let recipe = look.recipe(rd, Part::Key, toggle.finish);
        let ring = if self.interaction.ring(toggle.enabled) {
            Part::Key.ring().map(|r| look.recipe(rd, r, toggle.finish))
        } else {
            None
        };
        if !toggle.enabled && !cx.is_recheck() {
            self.interaction.release();
        }
        let size = cx.size();
        if !cx.is_recheck() {
            self.motion.note_size(cx, size);
        }
        let blocked = toggle.blocked.read_bool(rd);
        let state = toggle_visual_state(self.interaction, toggle.enabled, toggle.checked, blocked);
        let insets = recipe.layout.insets;
        let inner_w = (size.width - insets.left - insets.right).max(0.0);
        let inner_h = (size.height - insets.top - insets.bottom).max(0.0);
        let center_y = insets.top + 0.5 * inner_h + press_dy(recipe, state);
        let pip_x = if toggle.label.is_some() {
            insets.left
        } else {
            insets.left + 0.5 * (inner_w - INDICATOR_SIZE)
        };
        let pip_y = center_y - 0.5 * INDICATOR_SIZE;
        let pip_tok = indicator_token(toggle.finish, toggle.enabled, toggle.checked, blocked);
        let pip_rect = [pip_x, pip_y, pip_x + INDICATOR_SIZE, pip_y + INDICATOR_SIZE];
        let pip_radii = CornerRadii::all(INDICATOR_SIZE * 0.5);
        let pip_paint = look.paint(pip_tok);

        if ring.is_none() && !self.motion.is_active() {
            let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]);
            let ink = paint_part(cx, look, part);
            cx.fill_rrect(pip_rect, pip_radii, pip_paint);
            if let Some(ref label) = toggle.label
                && ink != Token::Clear
            {
                paint_toggle_label(cx, look, recipe, center_y, ink, label);
            }
            return;
        }

        self.paint_cold(
            cx, toggle, look, recipe, state, size, ring, center_y, pip_rect, pip_radii, pip_paint,
        );
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let toggle = rd.widget::<Toggle<C, Blk>>();
        if cx.whole_pass() || self.motion.needs_ambient_sync() || toggle.fx.is_override() {
            self.props_ambient_cold(rd, cx, toggle);
            return;
        }
        self.motion.write_props(cx, toggle.look, toggle.enabled);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(toggle) = cx.widget::<Toggle<C, Blk>>() else {
            return Handled::No;
        };
        let (look, finish, enabled, checked, on_toggle, fx, blocked_src) = (
            toggle.look,
            toggle.finish,
            toggle.enabled,
            toggle.checked,
            toggle.on_toggle,
            toggle.fx,
            toggle.blocked,
        );
        let blocked = blocked_src.peek_bool(cx.lease());
        let out = chassis::react_with(
            cx,
            &mut self.interaction,
            &mut self.motion,
            event,
            chassis::ReactSpec {
                target: chassis::ControlTarget::new(look, Part::Key, finish, enabled),
                pinned: None,
                checked: Some(checked),
                fx,
            },
            |i| toggle_visual_state(i, enabled, checked, blocked),
        );
        if out.activate {
            on_toggle.toggle(cx.lease());
        }
        out.handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let toggle = cx.widget::<Toggle<C, Blk>>()?;
        Some(control_cursor(toggle.enabled))
    }
}

/// Outlined so unlabeled toggles keep a minimal register frame in
/// [`ToggleBody::paint`] (`R7`).
#[inline(never)]
fn paint_toggle_label(
    cx: &mut PaintCx<'_>,
    look: Look,
    recipe: &Recipe,
    center_y: f32,
    ink: Token,
    (text, style): &(Text, StyleId),
) {
    let (insets, scale) = (recipe.layout.insets, cx.scale());
    let chrome_w = INDICATOR_SIZE + INDICATOR_GAP;
    // In whole device pixels, as Measure counts the chrome: the label starts
    // where its content box does.
    let text_x = (device_px(insets.left, scale) + device_px(chrome_w, scale)) as f32 / scale;
    let max_text_w = content_max_width(cx.committed_max_width(), insets, chrome_w, scale);
    cx.text_str_within(
        [text_x, center_y],
        text.as_str(),
        *style,
        max_text_w,
        Align2::LEFT_CENTER,
        look.paint(ink),
    );
}
