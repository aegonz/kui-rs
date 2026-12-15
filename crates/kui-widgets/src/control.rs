//! Shared `pub(crate)` helpers for labeled interactive controls ([`crate::Button`],
//! [`crate::Toggle`]): mount spec, content-width calculation, label measurement
//! with centered baseline, press vertical shift, and pointer cursor.

use kui_core::input::CursorIcon;
use kui_core::layout::{EdgeInsets, Size, device_px};
use kui_core::node::{MountSpec, NodeFlags, NodeKind};
use kui_core::phase::MeasureCx;
use kui_text::StyleId;

use crate::feel::{ChassisSpec, Layout, Recipe, State};
use crate::text::Text;

/// Mount specification for an interactive control with optional label text:
/// reads base reserve, owned rows, and segment settings from `chassis`, adds
/// any widget-owned `extra_quads` and optional label glyph run reserve, and
/// sets pointer/cursor/focusable flags: a Tab stop only with Full Keyboard
/// Access, as a control is ([`NodeFlags::TAB_CONTROL`]).
pub(crate) fn control_spec(
    kind: NodeKind,
    chassis: ChassisSpec,
    extra_quads: u32,
    enabled: bool,
    label: Option<&(Text, StyleId)>,
) -> MountSpec {
    let flags = if enabled {
        NodeFlags::POINTER | NodeFlags::CURSOR | NodeFlags::FOCUSABLE | NodeFlags::TAB_CONTROL
    } else {
        NodeFlags::POINTER | NodeFlags::CURSOR
    };
    let base_reserve = chassis.with_extra_quads(extra_quads);
    // A label reserves two glyph runs: an ink cross-fade (F-579) draws it
    // twice, under on the chassis row and over on `row(1)`, so a hover or a
    // release never draws past the reserve or moves the control's chunk.
    // Unconditional: a feel or theme switch can ease the ink with no remount.
    let reserve = match label {
        None => base_reserve,
        Some((text, _)) => {
            let glyphs = u32::try_from(text.len()).unwrap_or(u32::MAX);
            base_reserve.glyph_run(glyphs).glyph_run(glyphs)
        }
    };
    MountSpec {
        flags,
        reserve,
        rows: chassis.rows,
        ..MountSpec::new(kind).segment(chassis.segment)
    }
}

/// A control's horizontal chrome in whole device pixels at `scale`: its
/// left and right insets and `extra_w` (e.g. indicator pip + gap), each
/// rounded first with kui-core's [`device_px`], as `Padding` rounds an
/// inset.
pub(crate) fn chrome_px(insets: EdgeInsets, extra_w: f32, scale: f32) -> u64 {
    device_px(insets.left, scale) + device_px(insets.right, scale) + device_px(extra_w, scale)
}

/// Maximum logical width available for a control's text label inside `insets`
/// and any extra horizontal chrome (`extra_w`), in whole device pixels at
/// `scale`.
///
/// As kui-core's `Padding` does, each inset is rounded to whole device pixels
/// first ([`chrome_px`]), and the content box is the width's pixels less the
/// chrome's. A control's width is its label's pixels plus the same chrome
/// ([`measure_labeled`]), so a control held at the width it committed gives
/// its label exactly the room it measured, at every scale and inset, and a
/// device pixel less cuts it. Measure and Paint take the box alike, so both
/// ask one shape.
pub(crate) fn content_max_width(
    max_width: f32,
    insets: EdgeInsets,
    extra_w: f32,
    scale: f32,
) -> f32 {
    if max_width.is_finite() {
        // On the grid, so `text_px` gives back these pixels exactly.
        device_px(max_width, scale).saturating_sub(chrome_px(insets, extra_w, scale)) as f32 / scale
    } else {
        f32::INFINITY
    }
}

/// Measure a control with optional text label, shaping within the content box
/// ([`content_max_width`]: the width less the insets and `extra_w`, in whole
/// device pixels) so narrow labels wrap or ellipsize cleanly without
/// overflowing the insets or control edge, and declaring the centered first
/// baseline.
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
    let (insets, scale) = (layout.insets, cx.scale());
    let max_text_w = content_max_width(cx.constraints().max.width, insets, extra_w, scale);
    let measured = cx.text_within(text, style, max_text_w);
    // The label's pixels plus the chrome's, as `content_max_width` takes
    // them away.
    let content_w =
        (device_px(measured.size.width, scale) + chrome_px(insets, extra_w, scale)) as f32 / scale;
    // Vertical insets are added as given: a height never cuts a one-line
    // label.
    let content_h = measured.size.height.max(extra_h);
    let raw = Size::new(
        content_w.max(layout.min.width),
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
