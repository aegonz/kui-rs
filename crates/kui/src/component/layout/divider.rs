//! Thin separator line that fills its container's cross axis.
//!
//! A horizontal divider fills the width of a [`VStack`](super::VStack); a
//! vertical divider fills the height of an [`HStack`](super::HStack). It holds a
//! fixed thickness on its short axis and fills its long axis via
//! [`Element::wants_fill`] — the same Pass-3 cross-axis fill that
//! [`Spacer`](super::Spacer) and `fill_width` use. To avoid inflating a stack's
//! cross axis during natural measurement, the long axis only resolves to the
//! proposal max when the proposal is *tight* (the stack's `Exact(cross)`
//! re-proposal); under a loose proposal it reports `0`.

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Element, RebuildOutcome, View};
use crate::interaction::ElementId;
use crate::layout::{Axis, BoxConstraints, Flexibility, Rect, Size};
use crate::render::{BoxStyle, RenderContext};
use crate::style::Color;

/// Default line thickness in logical pixels.
const DEFAULT_THICKNESS: f32 = 1.0;

/// Default line color when the caller does not set one (neutral gray).
const DEFAULT_COLOR: Color = Color::rgba(128, 128, 128, 64);

/// A thin separator line.
///
/// ```ignore
/// VStack::new((
///     header,
///     Divider::horizontal().color(theme.border),
///     body,
/// ))
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Divider {
    axis: Axis,
    thickness: f32,
    color: Color,
    inset: f32,
}

impl Divider {
    /// A horizontal line: fills width, `thickness` tall. Place in a `VStack`.
    #[inline]
    pub fn horizontal() -> Self {
        Self {
            axis: Axis::Horizontal,
            thickness: DEFAULT_THICKNESS,
            color: DEFAULT_COLOR,
            inset: 0.0,
        }
    }

    /// A vertical line: fills height, `thickness` wide. Place in an `HStack`.
    #[inline]
    pub fn vertical() -> Self {
        Self {
            axis: Axis::Vertical,
            thickness: DEFAULT_THICKNESS,
            color: DEFAULT_COLOR,
            inset: 0.0,
        }
    }

    /// Set the line thickness (extent on the short axis).
    #[inline]
    #[must_use]
    pub fn thickness(mut self, thickness: f32) -> Self {
        self.thickness = thickness;
        self
    }

    /// Set the line color.
    #[inline]
    #[must_use]
    pub fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    /// Inset the drawn line from both ends of its long axis.
    #[inline]
    #[must_use]
    pub fn inset(mut self, inset: f32) -> Self {
        self.inset = inset;
        self
    }
}

impl View for Divider {
    type Element = DividerElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        DividerElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            axis: self.axis,
            thickness: self.thickness,
            color: self.color,
            inset: self.inset,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.axis != self.axis
            || element.thickness != self.thickness
            || element.color != self.color
            || element.inset != self.inset;
        element.axis = self.axis;
        element.thickness = self.thickness;
        element.color = self.color;
        element.inset = self.inset;
        element.dirty.clear_rebuild();
        changed
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        // The parent stack reads `wants_fill(axis)`, and reads it again
        // after any change here: every ancestor on the reconciled path
        // merges this outcome and is itself recorded as layout-changed, so
        // the stack is laid out again even when its tight final proposal
        // left this leaf a relayout boundary. An axis change is reported as
        // structural, which also lays the whole tree out from an empty owner.
        let axis_changed = element.axis != self.axis;
        if !self.rebuild(element, ctx) {
            RebuildOutcome::NoChange
        } else if axis_changed {
            RebuildOutcome::StructureChanged
        } else {
            RebuildOutcome::ContentChanged
        }
    }
}

/// Element backing for [`Divider`].
#[derive(Debug)]
pub struct DividerElement {
    id: ElementId,
    dirty: DirtyFlags,
    axis: Axis,
    thickness: f32,
    color: Color,
    inset: f32,
}

impl Element for DividerElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // Long axis fills only under a TIGHT proposal (the stack's Pass-3
        // `Exact(cross)` re-proposal for `wants_fill` children); a loose proposal
        // reports 0 so the divider never drives the stack's cross size. Short
        // axis is always `thickness`.
        let size = match self.axis {
            Axis::Horizontal => {
                let width = if constraints.has_tight_width() {
                    constraints.max.width
                } else {
                    0.0
                };
                Size::new(width, self.thickness)
            }
            Axis::Vertical => {
                let height = if constraints.has_tight_height() {
                    constraints.max.height
                } else {
                    0.0
                };
                Size::new(self.thickness, height)
            }
        };
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        // Draw the line, inset from both ends of the long axis (default 0).
        let bounds = match self.axis {
            Axis::Horizontal => Rect::from_xywh(
                self.inset,
                0.0,
                (size.width - 2.0 * self.inset).max(0.0),
                size.height,
            ),
            Axis::Vertical => Rect::from_xywh(
                0.0,
                self.inset,
                size.width,
                (size.height - 2.0 * self.inset).max(0.0),
            ),
        };
        ctx.draw_rect(bounds, &BoxStyle::new().fill(self.color));
    }

    fn flexibility(&self) -> Flexibility {
        // Fixed: never grow/shrink the thickness (main) axis. Cross-axis fill is
        // handled by `wants_fill`, not flexibility.
        Flexibility::Fixed
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        // Fill only the long axis (the container's cross axis).
        axis == self.axis
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::Environment;

    fn h_divider() -> DividerElement {
        DividerElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            axis: Axis::Horizontal,
            thickness: 1.0,
            color: Color::rgba(10, 20, 30, 255),
            inset: 0.0,
        }
    }

    fn v_divider() -> DividerElement {
        DividerElement {
            axis: Axis::Vertical,
            ..h_divider()
        }
    }

    fn layout_ctx_parts() -> (
        crate::layout::LayoutOwner,
        Environment,
        crate::animation::Transaction,
    ) {
        (
            crate::layout::LayoutOwner::new(),
            Environment::new(),
            crate::animation::Transaction::default(),
        )
    }

    #[test]
    fn horizontal_divider_fills_width_under_tight_width() {
        let (mut owner, env, tx) = layout_ctx_parts();
        let mut ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &tx);
        let mut el = h_divider();
        // Tight width (Exact 200), loose/unbounded height — what a VStack's
        // Pass-3 cross fill hands a horizontal divider.
        let cons = BoxConstraints::new(Size::new(200.0, 0.0), Size::new(200.0, f32::INFINITY));
        let size = el.layout(cons, &mut ctx);
        assert_eq!(size.width, 200.0, "fills the tight width");
        assert_eq!(size.height, 1.0, "holds its thickness on the short axis");
    }

    #[test]
    fn horizontal_divider_reports_zero_width_under_loose_proposal() {
        let (mut owner, env, tx) = layout_ctx_parts();
        let mut ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &tx);
        let mut el = h_divider();
        // Loose proposal (natural-measure pass) → 0 on the fill axis so the
        // divider never inflates the stack's cross size.
        let size = el.layout(BoxConstraints::loose(Size::new(200.0, 50.0)), &mut ctx);
        assert_eq!(size.width, 0.0);
        assert_eq!(size.height, 1.0);
    }

    #[test]
    fn vertical_divider_fills_height_under_tight_height() {
        let (mut owner, env, tx) = layout_ctx_parts();
        let mut ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &tx);
        let mut el = v_divider();
        let cons = BoxConstraints::new(Size::new(0.0, 120.0), Size::new(f32::INFINITY, 120.0));
        let size = el.layout(cons, &mut ctx);
        assert_eq!(size.height, 120.0, "fills the tight height");
        assert_eq!(size.width, 1.0, "holds its thickness on the short axis");
    }

    #[test]
    fn divider_thickness_is_respected() {
        let (mut owner, env, tx) = layout_ctx_parts();
        let mut ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &tx);
        let mut el = h_divider();
        el.thickness = 3.0;
        let cons = BoxConstraints::new(Size::new(100.0, 0.0), Size::new(100.0, f32::INFINITY));
        let size = el.layout(cons, &mut ctx);
        assert_eq!(size.height, 3.0);
    }

    #[test]
    fn divider_wants_fill_only_on_long_axis() {
        assert!(h_divider().wants_fill(Axis::Horizontal));
        assert!(!h_divider().wants_fill(Axis::Vertical));
        assert!(v_divider().wants_fill(Axis::Vertical));
        assert!(!v_divider().wants_fill(Axis::Horizontal));
    }

    #[test]
    fn divider_flexibility_is_fixed() {
        assert_eq!(h_divider().flexibility(), Flexibility::Fixed);
    }

    #[test]
    fn divider_renders_a_rect() {
        let mut rc = RenderContext::new();
        h_divider().render(&mut rc, Size::new(200.0, 1.0));
        assert!(!rc.is_empty(), "a divider draws a filled rect");
    }

    #[test]
    fn divider_view_build_and_rebuild() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);

        let mut element = Divider::horizontal().thickness(2.0).build(&mut ctx);
        assert_eq!(element.thickness, 2.0);

        let changed = Divider::horizontal()
            .thickness(4.0)
            .rebuild(&mut element, &mut ctx);
        assert!(changed);
        assert_eq!(element.thickness, 4.0);
    }

    #[test]
    fn divider_rebuild_detects_color_and_noop() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);

        // Build with a specific color.
        let mut el = Divider::horizontal()
            .color(Color::rgba(1, 2, 3, 255))
            .build(&mut ctx);

        // Rebuilding with a different color must return true (changed).
        assert!(
            Divider::horizontal()
                .color(Color::rgba(9, 9, 9, 255))
                .rebuild(&mut el, &mut ctx),
            "different color should be detected as changed"
        );

        // Rebuilding with the same color (and everything else identical) must
        // return false (no-op).
        assert!(
            !Divider::horizontal()
                .color(Color::rgba(9, 9, 9, 255))
                .rebuild(&mut el, &mut ctx),
            "identical rebuild should report no change"
        );
    }
}
