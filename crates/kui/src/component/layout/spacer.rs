//! Flexible spacer that expands to fill available space.

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Element, View};
use crate::interaction::ElementId;
use crate::layout::{Axis, BoxConstraints, Flexibility, Size};
use crate::render::RenderContext;

/// A flexible spacer that expands to fill available space.
///
/// In a stack, spacers push other content to the edges:
///
/// ```ignore
/// HStack::new((
///     Text::new("Left"),
///     Spacer::default(),  // Pushes "Right" to the end
///     Text::new("Right"),
/// ))
/// ```
///
/// Multiple spacers share available space equally:
///
/// ```ignore
/// HStack::new((
///     Text::new("A"),
///     Spacer::default(),  // 1/2 of remaining space
///     Text::new("B"),
///     Spacer::default(),  // 1/2 of remaining space
///     Text::new("C"),
/// ))
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct Spacer {
    /// Minimum size in both dimensions.
    pub min_size: f32,
}

impl Spacer {
    /// Create a new spacer with no minimum size.
    #[inline]
    pub const fn new() -> Self {
        Self { min_size: 0.0 }
    }

    /// Create a spacer with a minimum size.
    #[inline]
    pub const fn min(min_size: f32) -> Self {
        Self { min_size }
    }

    /// Set the minimum size.
    #[inline]
    pub const fn min_size(mut self, min_size: f32) -> Self {
        self.min_size = min_size;
        self
    }
}

impl View for Spacer {
    type Element = SpacerElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        SpacerElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            min_size: self.min_size,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.min_size != self.min_size;
        element.min_size = self.min_size;
        element.dirty.clear_rebuild();
        changed
    }
}

/// Element backing for [`Spacer`].
#[derive(Debug)]
pub struct SpacerElement {
    id: ElementId,
    dirty: DirtyFlags,
    min_size: f32,
}

impl Element for SpacerElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // Spacer fills all available space, respecting its minimum where the
        // box allows. A bounded axis fills to its max; an unbounded axis
        // collapses to `min_size`. The floor is BEST-EFFORT WITHIN THE BOX
        // (audit H3): it keeps an unconstrained axis from collapsing to zero,
        // but a box whose max is below `min_size` still caps the result.
        // `Element::layout` must return a size satisfying its constraints —
        // the owner debug-asserts `constrain(returned) == returned`, and its
        // release path clamped any over-floor size right back, so the old
        // "hard floor overflows the box" promise was unreachable through the
        // real layout path either way. Genuine container overflow is the
        // container's to report (placement-time `LayoutOverflowEvent`s);
        // a leaf cannot meaningfully emit one from a size clamp.
        let width = if constraints.has_bounded_width() {
            constraints.max.width
        } else {
            self.min_size
        };
        let height = if constraints.has_bounded_height() {
            constraints.max.height
        } else {
            self.min_size
        };
        constraints.constrain(Size::new(width, height))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {
        // Spacer renders nothing
    }

    fn flexibility(&self) -> Flexibility {
        Flexibility::Expandable
    }

    fn wants_fill(&self, _axis: Axis) -> bool {
        true
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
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

    #[test]
    fn test_spacer_new() {
        let spacer = Spacer::new();
        assert_eq!(spacer.min_size, 0.0);
    }

    #[test]
    fn test_spacer_default() {
        let spacer = Spacer::default();
        assert_eq!(spacer.min_size, 0.0);
    }

    #[test]
    fn test_spacer_min() {
        let spacer = Spacer::min(10.0);
        assert_eq!(spacer.min_size, 10.0);
    }

    #[test]
    fn test_spacer_min_size_builder() {
        let spacer = Spacer::new().min_size(20.0);
        assert_eq!(spacer.min_size, 20.0);
    }

    #[test]
    fn test_spacer_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let spacer = Spacer::min(10.0);
        let element = spacer.build(&mut ctx);

        assert_eq!(element.min_size, 10.0);
    }

    #[test]
    fn test_spacer_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let spacer1 = Spacer::min(10.0);
        let mut element = spacer1.build(&mut ctx);

        let spacer2 = Spacer::min(20.0);
        let changed = spacer2.rebuild(&mut element, &mut ctx);

        assert!(changed);
        assert_eq!(element.min_size, 20.0);
    }

    #[test]
    fn test_spacer_layout_fills_space() {
        let env = Environment::new();
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = SpacerElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            min_size: 0.0,
        };

        let size = element.layout(BoxConstraints::loose(Size::new(100.0, 50.0)), &mut ctx);
        assert_eq!(size.width, 100.0);
        assert_eq!(size.height, 50.0);
    }

    #[test]
    fn test_spacer_layout_respects_min() {
        let env = Environment::new();
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = SpacerElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            min_size: 20.0,
        };

        // Audit H3: the floor is best-effort within the box — a 10px max
        // caps the 20px floor (the old out-of-box 20 tripped the owner's
        // `constrain(returned) == returned` assert and was silently
        // clamped to 10 in release builds anyway). The floor's win over
        // an unconstrained axis is pinned by
        // `test_spacer_layout_unconstrained` and
        // `spacer_floor_is_best_effort_within_the_box`.
        let size = element.layout(BoxConstraints::loose(Size::new(10.0, 10.0)), &mut ctx);
        assert_eq!(size.width, 10.0);
        assert_eq!(size.height, 10.0);
    }

    #[test]
    fn test_spacer_layout_unconstrained() {
        let env = Environment::new();
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = SpacerElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            min_size: 15.0,
        };

        let size = element.layout(BoxConstraints::unbounded(), &mut ctx);
        assert_eq!(size.width, 15.0);
        assert_eq!(size.height, 15.0);
    }

    /// Audit H3: a `Spacer::min` larger than the box must NOT return a
    /// size outside its constraints. Driven through the real owner path
    /// (`LayoutCtx::layout_child`), whose `layout_child_core` debug-asserts
    /// `constrain(returned) == returned` — the old floor-after-constrain
    /// re-apply tripped it (dev crash; release silently clamped, so the
    /// out-of-box size was unreachable either way).
    #[test]
    fn spacer_min_larger_than_box_stays_within_constraints() {
        let env = Environment::new();
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut node = crate::component::ElementNode::new(SpacerElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            min_size: 12.0,
        });

        // AtMost(8) on both axes — below the 12px floor.
        let size = ctx.layout_child(&mut node, BoxConstraints::loose(Size::new(8.0, 8.0)), true);
        assert!(
            size.width <= 8.0 && size.height <= 8.0,
            "spacer must honor its constraints; got {size:?}",
        );
        assert_eq!(size, Size::new(8.0, 8.0), "bounded axes still fill to max");
    }

    /// Audit H3: the floor still wins where the box allows it — an
    /// unconstrained axis returns `min_size` while a smaller bounded axis
    /// caps at its max.
    #[test]
    fn spacer_floor_is_best_effort_within_the_box() {
        let env = Environment::new();
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut node = crate::component::ElementNode::new(SpacerElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            min_size: 12.0,
        });

        // Width bounded below the floor; height unconstrained.
        let constraints = BoxConstraints::new(Size::ZERO, Size::new(8.0, f32::INFINITY));
        let size = ctx.layout_child(&mut node, constraints, true);
        assert_eq!(size.width, 8.0, "bounded axis caps at the box max");
        assert_eq!(size.height, 12.0, "unconstrained axis keeps the floor");
    }

    #[test]
    fn test_spacer_render_empty() {
        let mut render_ctx = RenderContext::new();
        let element = SpacerElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            min_size: 0.0,
        };

        element.render(&mut render_ctx, Size::new(100.0, 100.0));
        assert!(render_ctx.is_empty());
    }

    #[test]
    fn test_spacer_flexibility_is_expandable() {
        let element = SpacerElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            min_size: 0.0,
        };

        assert_eq!(element.flexibility(), Flexibility::Expandable);
        assert!(element.flexibility().is_expandable());
        assert!(!element.flexibility().is_fixed());
    }

    #[test]
    fn test_spacer_flexibility_priority() {
        let element = SpacerElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            min_size: 0.0,
        };

        // Expandable has highest priority (255)
        assert_eq!(element.flexibility().priority(), 255);
    }
}
