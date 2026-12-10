//! `Variant::Strip` windowing solver and `Part::STRIP_KEY` (`‹` / `›`) page keys
//! (`MT-20`).
//!
//! Overflow is handled strictly by windowing around the active selection with
//! non-focusable `‹` / `›` page keys (no scroll container, zero wheel capture).

use std::cell::Cell;
use std::marker::PhantomData;

use kui_core::input::{CursorIcon, Event, Handled};
use kui_core::layout::{Align2, Constraints, EdgeInsets, Size, device_px, snap};
use kui_core::node::{MountSpec, NodeFlags};
use kui_core::phase::{Body, CursorCx, EventCx, MeasureCx, PaintCx, PropsCx, Rd, lane};
use kui_text::StyleId;

use crate::button::Interaction;
use crate::chassis::{self, ChassisMotion};
use crate::control::{chrome_px, control_cursor, press_dy};
use crate::feel::{Finish, Layout, Part, PartDraw, State, paint_part, paint_part_styled};
use crate::fx::FxOverride;
use crate::kinds;
use crate::look::{Mute, WidgetInput, WidgetProps};
use crate::theme::Token;
use crate::widget::Widget;

use super::group::{GroupMeasureIn, HINT_GAP, Tier, ceil_px, floor_px};
use super::sources::{IndexSource, SegmentedStore};
use super::{StripAnchor, StripWindow};

/// Page-key direction for [`StripPageKey`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StripDir {
    Prev,
    Next,
}

impl StripDir {
    #[inline]
    const fn glyph(self) -> &'static str {
        match self {
            Self::Prev => "‹",
            Self::Next => "›",
        }
    }

    #[inline]
    const fn is_disabled(self, win: StripWindow, group_enabled: bool) -> bool {
        if !group_enabled || !win.overflow || win.len == 0 {
            return true;
        }
        match self {
            Self::Prev => win.start == 0,
            Self::Next => win.start.saturating_add(win.len) >= win.total,
        }
    }

    #[inline]
    const fn step_start(self, win: StripWindow) -> u8 {
        let step = if win.len / 2 > 0 { win.len / 2 } else { 1 };
        match self {
            Self::Prev => win.start.saturating_sub(step),
            Self::Next => {
                let max_start = win.total.saturating_sub(win.len);
                let next = win.start.saturating_add(step);
                if next > max_start { max_start } else { next }
            }
        }
    }
}

/// Output of [`resolve_strip_layout`] consumed by `SegmentedBody::measure`.
pub(crate) struct StripLayout {
    pub(crate) tier: Tier,
    pub(crate) overflow: bool,
    pub(crate) win_len: usize,
    pub(crate) total_size: Size,
    pub(crate) seg_w: f32,
    pub(crate) prev_w: f32,
    pub(crate) next_w: f32,
    pub(crate) inner_h: f32,
}

/// Resolve equal-width segment layout and windowing capacity for
/// [`Variant::Strip`](super::Variant::Strip).
///
/// Mirrors `resolve_group_layout` when all segments fit (hiding `‹`/`›` keys),
/// and switches to a windowed run flanked by `‹`/`›` [`Part::STRIP_KEY`]s when
/// even the narrowest label tier exceeds `constraints.max.width`.
#[expect(
    clippy::too_many_arguments,
    reason = "layout solver helper outlined from SegmentedBody::measure"
)]
pub(crate) fn resolve_strip_layout(
    constraints: Constraints,
    strip_layout: &Layout,
    seg_layout: &Layout,
    total_visible: usize,
    scale: f32,
    input: GroupMeasureIn,
    prev_size: Size,
    next_size: Size,
    no_hints_cell: &Cell<f32>,
    any_short_cell: &Cell<bool>,
) -> StripLayout {
    let seg_insets = seg_layout.insets;
    let strip_insets = strip_layout.insets;
    let seg_chrome_no_hint = chrome_px(seg_insets, 0.0, scale) as f32 / scale;
    let seg_chrome_with_hint =
        chrome_px(seg_insets, HINT_GAP + input.max_hint_w, scale) as f32 / scale;

    let full_seg_w = ceil_px(
        (input.max_full_w
            + if input.any_hint {
                seg_chrome_with_hint
            } else {
                seg_chrome_no_hint
            })
        .max(seg_layout.min.width),
        scale,
    );
    let no_hints_seg_w = ceil_px(
        (input.max_full_w + seg_chrome_no_hint).max(seg_layout.min.width),
        scale,
    );
    let short_seg_w = ceil_px(
        (input.max_short_w + seg_chrome_no_hint).max(seg_layout.min.width),
        scale,
    );

    let strip_insets_h = snap(strip_insets.left + strip_insets.right, scale);
    let visible_f = total_visible as f32;
    let full_total_w = strip_insets_h + visible_f * full_seg_w;
    let no_hints_total_w = strip_insets_h + visible_f * no_hints_seg_w;
    let short_total_w = strip_insets_h + visible_f * short_seg_w;

    no_hints_cell.set(no_hints_total_w);
    any_short_cell.set(input.any_short);

    let max_w = constraints.max.width;
    let fits = |w: f32| !max_w.is_finite() || device_px(w, scale) <= device_px(max_w, scale);

    let (tier, overflow) = if input.any_hint && fits(full_total_w) {
        (Tier::Full, false)
    } else if fits(no_hints_total_w) {
        (Tier::NoHints, false)
    } else if input.any_short && fits(short_total_w) {
        (Tier::Short, false)
    } else if input.any_short {
        (Tier::Short, true)
    } else {
        (Tier::NoHints, true)
    };

    let content_h = if tier == Tier::Full {
        input.max_label_h.max(input.max_hint_h)
    } else {
        input.max_label_h
    };
    let seg_h = ceil_px(
        (content_h + seg_insets.top + seg_insets.bottom).max(seg_layout.min.height),
        scale,
    );

    if !overflow {
        let chosen_total_w = match tier {
            Tier::Full => full_total_w,
            Tier::NoHints => no_hints_total_w,
            Tier::Short => short_total_w,
        };
        let raw_total = Size::new(
            chosen_total_w.max(strip_layout.min.width),
            (seg_h + strip_insets.top + strip_insets.bottom).max(strip_layout.min.height),
        );
        let total_size = constraints.constrain(raw_total);
        let inner_w = (total_size.width - strip_insets.left - strip_insets.right).max(0.0);
        let inner_h = (total_size.height - strip_insets.top - strip_insets.bottom).max(0.0);
        let seg_w = floor_px(inner_w / visible_f, scale);
        return StripLayout {
            tier,
            overflow: false,
            win_len: total_visible,
            total_size,
            seg_w,
            prev_w: 0.0,
            next_w: 0.0,
            inner_h,
        };
    }

    let chosen_seg_w = match tier {
        Tier::Full => full_seg_w,
        Tier::NoHints => no_hints_seg_w,
        Tier::Short => short_seg_w,
    };
    let key_h = prev_size.height.max(next_size.height);
    let inner_min_h = seg_h.max(key_h);
    let raw_h = (inner_min_h + strip_insets.top + strip_insets.bottom).max(strip_layout.min.height);

    let keys_w = snap(prev_size.width + next_size.width, scale);
    let avail_for_segs = (max_w - strip_insets_h - keys_w).max(0.0);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "avail_for_segs >= 0 and chosen_seg_w > 0; clamped to 1..=total_visible (<= 33)"
    )]
    let win_len = if chosen_seg_w > 0.0 {
        ((avail_for_segs / chosen_seg_w).floor() as usize).clamp(1, total_visible)
    } else {
        total_visible
    };

    let raw_w =
        (strip_insets_h + keys_w + (win_len as f32) * chosen_seg_w).max(strip_layout.min.width);
    let total_size = constraints.constrain(Size::new(raw_w, raw_h));
    let inner_total_w = (total_size.width - strip_insets.left - strip_insets.right).max(0.0);
    let inner_h = (total_size.height - strip_insets.top - strip_insets.bottom).max(0.0);

    // Clamp key widths if tight constraints are narrower than both keys combined.
    let (prev_w, next_w) = if prev_size.width + next_size.width <= inner_total_w {
        (prev_size.width, next_size.width)
    } else {
        let half = floor_px(0.5 * inner_total_w, scale);
        (half, half)
    };
    let segs_avail_w = (inner_total_w - prev_w - next_w).max(0.0);
    let seg_w = floor_px(segs_avail_w / (win_len as f32), scale);

    StripLayout {
        tier,
        overflow: true,
        win_len,
        total_size,
        seg_w,
        prev_w,
        next_w,
        inner_h,
    }
}

/// Pure deterministic window-start solver for [`Variant::Strip`](super::Variant::Strip).
///
/// Clamps `anchor.start` into `0..=(total - win_len)` and keeps `sel_pos`
/// inside `[start, start + win_len)` unless the user explicitly paged via
/// `‹`/`›` while selection remained unchanged (`anchor.paged && anchor.pinned_sel == sel`).
#[inline]
pub(crate) fn resolve_strip_window(
    anchor: StripAnchor,
    base_start: u8,
    win_len: usize,
    total: usize,
    sel: Option<u8>,
    sel_pos: Option<usize>,
) -> usize {
    let max_start = total.saturating_sub(win_len);
    let mut start = usize::from(base_start).min(max_start);
    let follow_sel = !anchor.paged || anchor.pinned_sel != sel;
    if follow_sel && let Some(pos) = sel_pos {
        if pos < start {
            start = pos;
        } else if pos >= start + win_len {
            start = pos + 1 - win_len;
        }
    }
    start.min(max_start)
}

/// Ensure `target_pos` (ordinal in `0..total`) lies inside the strip window,
/// updating `st.strip_anchor` in `Event` only when it currently lies outside.
pub(crate) fn ensure_pos_visible_in_event<St: SegmentedStore>(
    cx: &mut EventCx<'_>,
    store: St,
    target_pos: usize,
    sel_for_pin: Option<u8>,
) {
    let win = store.peek_strip_window(cx.lease());
    if !win.overflow || win.len == 0 {
        return;
    }
    let start = usize::from(win.start);
    let len = usize::from(win.len);
    let total = usize::from(win.total);
    if target_pos >= start && target_pos < start + len {
        return;
    }
    let max_start = total.saturating_sub(len);
    let next_start = if target_pos < start {
        target_pos
    } else {
        target_pos + 1 - len
    }
    .min(max_start);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "next_start < total <= MAX_SEGMENTS + 1 (33)"
    )]
    let next_start_u8 = next_start as u8;
    store.write_in_event(cx, |st, marks| {
        let rev = st.strip_anchor.current().rev.wrapping_add(1);
        st.strip_anchor.set(
            marks,
            StripAnchor {
                start: next_start_u8,
                paged: false,
                pinned_sel: sel_for_pin,
                rev,
            },
        );
    });
}

// ---------------------------------------------------------------------------
// StripPageKey: non-focusable `‹` / `›` page button drawn via Part::STRIP_KEY
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct StripPageKey<St, Sel> {
    pub(crate) store: St,
    pub(crate) selection: Sel,
    pub(crate) style: StyleId,
    pub(crate) dir: StripDir,
    pub(crate) momentary: bool,
    pub(crate) group_enabled: bool,
}

impl<St, Sel> Widget for StripPageKey<St, Sel>
where
    St: SegmentedStore,
    Sel: IndexSource,
{
    type Body = StripPageKeyBody<St, Sel>;

    fn spec(&self) -> MountSpec {
        let chassis = Part::STRIP_KEY.chassis();
        MountSpec {
            // POINTER + CURSOR only (NO FOCUSABLE: clicking ‹/› pages the
            // window without stealing keyboard focus; wheel returns Handled::No).
            flags: NodeFlags::POINTER | NodeFlags::CURSOR,
            reserve: chassis.reserve.glyph_run(2),
            rows: chassis.rows,
            ..MountSpec::new(kinds::STRIP_KEY).segment(chassis.segment)
        }
    }

    fn make() -> Self::Body {
        StripPageKeyBody {
            interaction: Interaction::default(),
            motion: ChassisMotion::new(),
            last_disabled: true,
            marker: PhantomData,
        }
    }
}

/// Body of a `‹` or `›` strip page key themed through [`Part::STRIP_KEY`].
///
/// Pages the enclosing [`Segmented`](super::Segmented) (`Variant::Strip`)
/// window without stealing keyboard focus and never captures scroll-wheel
/// events.
pub struct StripPageKeyBody<St, Sel> {
    interaction: Interaction,
    motion: ChassisMotion,
    last_disabled: bool,
    marker: PhantomData<fn() -> StripPageKey<St, Sel>>,
}

impl<St, Sel> StripPageKeyBody<St, Sel> {
    /// The glyph inside `insets`, the part's room's (from the look, as
    /// Measure reads it: a lent `STRIP_KEY` draws `KEY`'s recipe in its own
    /// room).
    #[expect(clippy::too_many_arguments, reason = "one Paint helper's inputs")]
    fn paint_glyph(
        cx: &mut PaintCx<'_>,
        key: &StripPageKey<St, Sel>,
        look: crate::Look,
        recipe: &crate::feel::Recipe,
        insets: EdgeInsets,
        state: State,
        size: Size,
        ink: Token,
    ) {
        if ink == Token::Clear {
            return;
        }
        let inner_w = (size.width - insets.left - insets.right).max(0.0);
        let inner_h = (size.height - insets.top - insets.bottom).max(0.0);
        let center_x = insets.left + 0.5 * inner_w;
        let center_y = insets.top + 0.5 * inner_h + press_dy(recipe, state);
        cx.text_str_within(
            [center_x, center_y],
            key.dir.glyph(),
            key.style,
            inner_w,
            Align2::CENTER_CENTER,
            look.paint(ink),
        );
    }

    #[cold]
    #[inline(never)]
    #[expect(clippy::too_many_arguments, reason = "one Paint helper's inputs")]
    fn paint_cold(
        &mut self,
        cx: &mut PaintCx<'_>,
        key: &StripPageKey<St, Sel>,
        look: crate::Look,
        recipe: &crate::feel::Recipe,
        insets: EdgeInsets,
        state: State,
        size: Size,
    ) {
        let tracks_size = self.motion.tracks_size();
        let chassis_row = tracks_size.then(|| self.motion.chassis_row(cx)).flatten();
        let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]);
        let muted = look.muted().contains(Mute::MOTION);
        let fade_mask = if muted { 0 } else { self.motion.fade_mask() };
        let ring_fade = !muted && self.motion.ring_fade();
        let fade_row = cx.row(1);
        let ink = paint_part_styled(cx, look, part, chassis_row, fade_row, fade_mask, ring_fade);
        if let Some(row) = chassis_row {
            cx.group(row, |cx| {
                Self::paint_glyph(cx, key, look, recipe, insets, state, size, ink);
            });
        } else {
            Self::paint_glyph(cx, key, look, recipe, insets, state, size, ink);
        }
    }
}

impl<St, Sel> Body for StripPageKeyBody<St, Sel>
where
    St: SegmentedStore,
    Sel: IndexSource,
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let themed = rd.widget::<StripPageKey<St, Sel>>();
        let key = &themed.widget;
        let layout = themed.look.layout(rd, Part::STRIP_KEY);
        let measured = cx.text(key.dir.glyph(), key.style);
        let scale = cx.scale();
        let w = ceil_px(
            (measured.size.width + layout.insets.left + layout.insets.right).max(layout.min.width),
            scale,
        );
        let h = ceil_px(
            (measured.size.height + layout.insets.top + layout.insets.bottom)
                .max(layout.min.height),
            scale,
        );
        cx.constraints().constrain(Size::new(w, h))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            if !cx.is_recheck() {
                self.interaction.release();
                self.last_disabled = true;
            }
            return;
        }
        let themed = rd.widget::<StripPageKey<St, Sel>>();
        let key = &themed.widget;
        let look = themed.look;
        let recipe = look.recipe(rd, Part::STRIP_KEY, Finish::Neutral);
        let insets = look.layout(rd, Part::STRIP_KEY).insets;
        let win = key.store.read_strip_window(rd);
        let disabled = key.dir.is_disabled(win, key.group_enabled);
        if !cx.is_recheck() {
            self.last_disabled = disabled;
            if disabled {
                self.interaction.release();
            }
            self.motion.note_size(cx, size);
        }
        let state = self.interaction.state(!disabled);
        if !self.motion.is_active() {
            let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]);
            let ink = paint_part(cx, look, part);
            Self::paint_glyph(cx, key, look, recipe, insets, state, size, ink);
            return;
        }
        self.paint_cold(cx, key, look, recipe, insets, state, size);
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let themed = rd.widget::<StripPageKey<St, Sel>>();
        self.motion
            .write_props(cx, themed.look, themed.widget.group_enabled);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(themed) = cx.widget::<StripPageKey<St, Sel>>() else {
            return Handled::No;
        };
        let key = themed.widget;
        let look = themed.look;
        let lease = cx.lease();
        let win = key.store.peek_strip_window(lease);
        let disabled = key.dir.is_disabled(win, key.group_enabled);
        self.last_disabled = disabled;

        let out = chassis::react_with(
            cx,
            &mut self.interaction,
            &mut self.motion,
            event,
            chassis::ReactSpec {
                target: chassis::ControlTarget::new(
                    look,
                    Part::STRIP_KEY,
                    Finish::Neutral,
                    !disabled,
                ),
                pinned: None,
                checked: None,
                fx: FxOverride::Theme,
            },
            |i| i.state(!disabled),
        );
        if out.activate && !disabled {
            let next_start = key.dir.step_start(win);
            let pinned_sel = if key.momentary {
                None
            } else {
                key.selection.peek_index(cx.lease())
            };
            key.store.write_in_event(cx, |st, marks| {
                let rev = st.strip_anchor.current().rev.wrapping_add(1);
                st.strip_anchor.set(
                    marks,
                    StripAnchor {
                        start: next_start,
                        paged: true,
                        pinned_sel,
                        rev,
                    },
                );
            });
        }
        out.handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let themed = cx.widget::<StripPageKey<St, Sel>>()?;
        let enabled = themed.widget.group_enabled && !self.last_disabled;
        Some(control_cursor(enabled))
    }
}
