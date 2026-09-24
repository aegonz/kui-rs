//! Empty view that takes no space and renders nothing.

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Element, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Size};
use crate::render::RenderContext;

/// An empty view that takes no space and renders nothing.
///
/// Useful as a placeholder or for conditional rendering.
///
/// # Example
///
/// ```ignore
/// if show_content {
///     Text::new("Content")
/// } else {
///     Empty
/// }
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct Empty;

impl View for Empty {
    type Element = EmptyElement;

    #[inline]
    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        EmptyElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    #[inline]
    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        false
    }
}

/// Element backing for [`Empty`].
#[derive(Debug)]
pub struct EmptyElement {
    id: ElementId,
    dirty: DirtyFlags,
}

impl Element for EmptyElement {
    #[inline]
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::ZERO)
    }

    #[inline]
    fn render(&self, _ctx: &mut RenderContext, _size: Size) {
        // Nothing to render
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
    fn test_empty_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let _element = Empty.build(&mut ctx);
    }

    #[test]
    fn test_empty_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = Empty.build(&mut ctx);
        let changed = Empty.rebuild(&mut element, &mut ctx);
        assert!(!changed);
    }

    #[test]
    fn test_empty_layout() {
        let env = Environment::new();
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = EmptyElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
        };

        let size = element.layout(BoxConstraints::loose(Size::new(100.0, 100.0)), &mut ctx);
        assert_eq!(size, Size::ZERO);
    }

    #[test]
    fn test_empty_render() {
        let mut render_ctx = RenderContext::new();
        let element = EmptyElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
        };

        element.render(&mut render_ctx, Size::new(100.0, 100.0));
        assert!(render_ctx.is_empty());
    }
}
