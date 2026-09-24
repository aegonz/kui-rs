//! Horizontal segmented control container — a row of buttons sharing
//! a single rounded outer frame, with hairline dividers between each
//! segment.
//!
//! [`segmented_group`] is purely presentational: it does not own
//! selection state or render the inner buttons itself. Callers compose
//! their own children (typically `Button`s with `corner_radius(0.0)`
//! so they sit flush inside the group) and pass them in. The helper's
//! job is the shared chrome — outer fill, optional border, rounded
//! corners, per-segment dividers — so a Bloomberg-style timeframe
//! picker (`[1m | 5m | 15m | 1H | 1D]`) renders as one cohesive
//! control instead of N independent buttons.
//!
//! Why a primitive instead of composing in the consumer:
//!
//! - Several apps already build the same chrome inline; centralizing
//!   it here removes duplicated `RectView::new().corner_radius(...)`
//!   boilerplate.
//! - The divider geometry is finicky (must match the outer hairline,
//!   must not bleed onto adjacent buttons' hover background); isolating
//!   it once means consumers don't reinvent it.
//!
//! Selection / on_click semantics live on the children themselves
//! (callers usually toggle a `ButtonStyle` between idle / active per
//! item). The helper does not impose a selection model.

use crate::AnyView;
use crate::component::layout::HStack;
use crate::component::primitives::{LineView, RectView};
use crate::component::{LayoutModifiers, View, VisualModifiers};
use crate::layout::CornerRadii;
use crate::style::{Color, Stroke};

/// Default outer border width — matches the existing 1-pixel hairline
/// used elsewhere in kui-themed apps.
const DEFAULT_BORDER_WIDTH: f32 = 1.0;

/// Default divider width — same hairline as the outer border so the
/// inner separators visually align with the frame.
const DEFAULT_DIVIDER_WIDTH: f32 = 1.0;

/// Default corner radius — a touch tighter than `Button`'s 6px so the
/// group reads as a tighter, self-contained cluster.
const DEFAULT_CORNER_RADIUS: f32 = 6.0;

/// Builder for a horizontal segmented-control container.
///
/// # Example
///
/// ```ignore
/// SegmentedGroup::new()
///     .background(theme.colors.surface_raised)
///     .border(theme.colors.border)
///     .divider(theme.colors.border)
///     .corner_radius(6.0)
///     .height(24.0)
///     .build(vec![
///         Box::new(timeframe_button("1m", false)),
///         Box::new(timeframe_button("5m", true)),  // active
///         Box::new(timeframe_button("15m", false)),
///     ])
/// ```
///
/// ## A note on height
///
/// Dividers use [`LineView::vertical`], which fills the proposed
/// height. If you don't constrain the group, it will grow to whatever
/// vertical space the parent offers (e.g. 44 px in a chart toolbar)
/// and the inner buttons will sit centered in a too-tall surface.
/// Always pair the group with [`Self::height`] (or wrap externally)
/// so the outer frame matches the buttons' intrinsic size.
#[derive(Clone, Copy, Debug)]
pub struct SegmentedGroup {
    background: Color,
    border: Option<Stroke>,
    divider_color: Color,
    divider_width: f32,
    corner_radius: f32,
    height: Option<f32>,
}

impl Default for SegmentedGroup {
    fn default() -> Self {
        Self::new()
    }
}

impl SegmentedGroup {
    /// Create a builder with no background, no border, no dividers,
    /// and the default corner radius. Configure with the chained
    /// setters before calling [`Self::build`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            background: Color::TRANSPARENT,
            border: None,
            divider_color: Color::TRANSPARENT,
            divider_width: DEFAULT_DIVIDER_WIDTH,
            corner_radius: DEFAULT_CORNER_RADIUS,
            height: None,
        }
    }

    /// Set the outer surface fill color drawn behind every segment.
    #[must_use]
    pub const fn background(mut self, color: Color) -> Self {
        self.background = color;
        self
    }

    /// Set the outer border color. Width defaults to a 1px hairline;
    /// use [`Self::border_stroke`] for full control.
    #[must_use]
    pub fn border(mut self, color: Color) -> Self {
        self.border = Some(Stroke::new(color, DEFAULT_BORDER_WIDTH));
        self
    }

    /// Set the outer border to an explicit `Stroke` (color + width).
    #[must_use]
    pub const fn border_stroke(mut self, stroke: Stroke) -> Self {
        self.border = Some(stroke);
        self
    }

    /// Set the divider color drawn between adjacent segments. Pass
    /// `Color::TRANSPARENT` (the default) to suppress dividers
    /// entirely — useful when individual segments paint their own
    /// background and dividers would cause visual noise.
    #[must_use]
    pub const fn divider(mut self, color: Color) -> Self {
        self.divider_color = color;
        self
    }

    /// Set the divider thickness in pixels.
    #[must_use]
    pub const fn divider_width(mut self, width: f32) -> Self {
        self.divider_width = width;
        self
    }

    /// Set the outer corner radius. Same value applied to all four
    /// corners — partial radii (e.g. only top corners) require
    /// composing the underlying `RectView` directly.
    #[must_use]
    pub const fn corner_radius(mut self, radius: f32) -> Self {
        self.corner_radius = radius;
        self
    }

    /// Constrain the group's outer height in pixels. Strongly
    /// recommended whenever the group is placed inside a parent that
    /// proposes a height (e.g. a fixed-height toolbar): without this,
    /// the divider [`LineView::vertical`] will fill the proposed
    /// height and the buttons will appear centered in a surface much
    /// taller than they should be.
    ///
    /// Pick a value matching the buttons' intrinsic height — typically
    /// the [`crate::ControlSize`] rung in use (e.g. 28 px for `Small`,
    /// 24 px for chart-density chrome).
    #[must_use]
    pub const fn height(mut self, height: f32) -> Self {
        self.height = Some(height);
        self
    }

    /// Assemble the group around the given children. Returns a fully-
    /// built View ready to drop into a parent layout. Children are
    /// rendered in order, separated by hairline dividers (when
    /// configured); the entire row sits inside the outer rounded
    /// frame.
    #[must_use]
    pub fn build(self, children: Vec<Box<dyn AnyView>>) -> impl View + use<> {
        let last = children.len().saturating_sub(1);
        let divider_visible = self.divider_color.a > 0;
        let mut row: Vec<Box<dyn AnyView>> = Vec::with_capacity(children.len() * 2);
        for (idx, child) in children.into_iter().enumerate() {
            row.push(child);
            if divider_visible && idx < last {
                row.push(Box::new(LineView::vertical(
                    self.divider_color,
                    self.divider_width,
                )));
            }
        }

        let mut frame = RectView::new()
            .fill(self.background)
            .corner_radii(CornerRadii::all(self.corner_radius));
        if let Some(stroke) = self.border {
            frame = frame.stroke(stroke);
        }

        // Spacing 0 so dividers butt directly against adjacent
        // children — extra padding inside each child controls the
        // visual gap. Align center keeps single-line button text
        // vertically centered against any taller siblings.
        let row = HStack::new(row)
            .spacing(0.0)
            .align_center()
            .background(frame);

        // Height constraint: without this, the vertical dividers fill
        // the parent's proposed height (since LineView::vertical takes
        // proposal.height directly), inflating the whole group to
        // whatever the parent offered. Constraining to the buttons'
        // intrinsic rung keeps the outer surface flush against the
        // segments.
        match self.height {
            Some(h) => crate::DynView::new(Box::new(row.frame_height(h))),
            None => crate::DynView::new(Box::new(row)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::TextView;
    use crate::style::Color;

    #[test]
    fn builder_defaults_are_transparent() {
        let group = SegmentedGroup::new();
        assert_eq!(group.background, Color::TRANSPARENT);
        assert!(group.border.is_none());
        assert_eq!(group.divider_color, Color::TRANSPARENT);
        assert_eq!(group.corner_radius, DEFAULT_CORNER_RADIUS);
    }

    #[test]
    fn builder_records_styling_for_assembly() {
        let group = SegmentedGroup::new()
            .background(Color::rgb(0x10, 0x10, 0x10))
            .border(Color::rgb(0x30, 0x30, 0x30))
            .divider(Color::rgb(0x30, 0x30, 0x30))
            .divider_width(0.5)
            .corner_radius(4.0);
        assert_eq!(group.background, Color::rgb(0x10, 0x10, 0x10));
        assert_eq!(
            group.border.map(|stroke| stroke.color),
            Some(Color::rgb(0x30, 0x30, 0x30))
        );
        assert_eq!(group.divider_color, Color::rgb(0x30, 0x30, 0x30));
        assert!((group.divider_width - 0.5).abs() < f32::EPSILON);
        assert!((group.corner_radius - 4.0).abs() < f32::EPSILON);
    }

    #[test]
    fn build_handles_single_child_without_divider() {
        // With only one child the dividers must collapse — no trailing
        // separator, no leading separator. The child remains the sole
        // member of the row.
        let group = SegmentedGroup::new().divider(Color::WHITE);
        let _view = group.build(vec![Box::new(TextView::new("only".to_string()))]);
        // Construction not panicking is the assertion; the render-
        // pipeline tests cover the visible-divider count path.
    }

    #[test]
    fn build_handles_empty_children() {
        let _view = SegmentedGroup::new().build(Vec::new());
    }

    #[test]
    fn height_builder_records_explicit_value() {
        let group = SegmentedGroup::new().height(28.0);
        assert_eq!(group.height, Some(28.0));
        let unconstrained = SegmentedGroup::new();
        assert_eq!(unconstrained.height, None);
    }
}
