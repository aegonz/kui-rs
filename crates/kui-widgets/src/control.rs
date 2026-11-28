//! Shared `pub(crate)` helpers for labeled interactive controls ([`crate::Button`],
//! [`crate::Toggle`]): mount spec, content-width calculation, label measurement
//! with centered baseline, press vertical shift, and pointer cursor.

use kui_core::input::CursorIcon;
use kui_core::layout::{EdgeInsets, Size, snap};
use kui_core::node::{MountSpec, NodeFlags, NodeKind};
use kui_core::phase::MeasureCx;
use kui_text::StyleId;

use crate::feel::{ChassisSpec, Layout, Recipe, State};
use crate::text::Text;

/// Mount specification for an interactive control with optional label text:
/// reads base reserve, owned rows, and segment settings from `chassis`, adds
/// any widget-owned `extra_quads` and optional label glyph run reserve, and
/// sets pointer/cursor/focusable flags.
pub(crate) fn control_spec(
    kind: NodeKind,
    chassis: ChassisSpec,
    extra_quads: u32,
    enabled: bool,
    label: Option<&(Text, StyleId)>,
) -> MountSpec {
    let flags = if enabled {
        NodeFlags::POINTER | NodeFlags::CURSOR | NodeFlags::FOCUSABLE
    } else {
        NodeFlags::POINTER | NodeFlags::CURSOR
    };
    let base_reserve = chassis.with_extra_quads(extra_quads);
    let reserve = match label {
        None => base_reserve,
        Some((text, _)) => base_reserve.glyph_run(u32::try_from(text.len()).unwrap_or(u32::MAX)),
    };
    MountSpec {
        flags,
        reserve,
        rows: chassis.rows,
        ..MountSpec::new(kind).segment(chassis.segment)
    }
}

/// Maximum logical width available for a control's text label inside `insets`
/// and any extra horizontal chrome (`extra_w`, e.g. indicator pip + gap), on
/// the device grid of `scale`.
///
/// A control's box is rounded to the nearest device pixel, so its content box
/// is rounded the same way: a control held at the width it committed gives its
/// label the room the label measured, even when its insets are off the grid
/// (12.6 points of insets at scale 2 would otherwise leave a 90-point label
/// 89.9 and cut it). Measure and Paint round alike, so both ask one shape.
pub(crate) fn content_max_width(
    max_width: f32,
    insets: EdgeInsets,
    extra_w: f32,
    scale: f32,
) -> f32 {
    if max_width.is_finite() {
        snap(
            (max_width - insets.left - insets.right - extra_w).max(0.0),
            scale,
        )
    } else {
        f32::INFINITY
    }
}

/// Measure a control with optional text label, shaping within the content box
/// (`constraints.max.width - insets - extra_w`) so narrow labels wrap or
/// ellipsize cleanly without overflowing the insets or control edge, and
/// declaring the centered first baseline.
#[inline]
pub(crate) fn measure_labeled(
    cx: &mut MeasureCx<'_>,
    layout: &Layout,
    extra_w: f32,
    extra_h: f32,
    label: Option<&(Text, StyleId)>,
) -> Size {
    if let Some((text, style)) = label {
        return measure_labeled_text(cx, layout, extra_w, extra_h, text.as_str(), *style);
    }
    let insets = layout.insets;
    let raw = Size::new(
        (extra_w + insets.left + insets.right).max(layout.min.width),
        (extra_h + insets.top + insets.bottom).max(layout.min.height),
    );
    cx.constraints().constrain(raw)
}

#[inline(never)]
fn measure_labeled_text(
    cx: &mut MeasureCx<'_>,
    layout: &Layout,
    extra_w: f32,
    extra_h: f32,
    text: &str,
    style: StyleId,
) -> Size {
    let insets = layout.insets;
    let max_text_w = content_max_width(cx.constraints().max.width, insets, extra_w, cx.scale());
    let measured = cx.text_within(text, style, max_text_w);
    let content_w = extra_w + measured.size.width;
    let content_h = measured.size.height.max(extra_h);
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
}

/// Vertical content shift applied while a control is pressed or latched.
pub(crate) const fn press_dy(recipe: &Recipe, state: State) -> f32 {
    if matches!(state, State::Pressed | State::Selected) {
        recipe.press.dy
    } else {
        0.0
    }
}

/// Pointer cursor for an enabled or disabled control.
pub(crate) const fn control_cursor(enabled: bool) -> CursorIcon {
    if enabled {
        CursorIcon::Pointer
    } else {
        CursorIcon::NotAllowed
    }
}
