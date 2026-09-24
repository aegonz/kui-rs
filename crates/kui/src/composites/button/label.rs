//! Standard label composition view used by buttons and other controls.

use std::sync::Arc;

use crate::component::primitives::{SymbolView, TextElement, TextView};
use crate::component::retained::RetainedRemovals;
use crate::component::{AnyView, BuildContext, DirtyFlags, Element, Lifecycle, View};
use crate::icon::SymbolDocument;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutCtx, Rect, Size, Transform2D};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

use super::ElementBox;

/// Standard label content for buttons and other controls.
#[derive(Clone)]
pub struct Label {
    text: String,
    leading_icon: Option<Arc<SymbolDocument>>,
    trailing_icon: Option<Arc<SymbolDocument>>,
    spacing: f32,
    icon_size: f32,
}

impl Label {
    /// Create a text label.
    #[inline]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            leading_icon: None,
            trailing_icon: None,
            spacing: 6.0,
            icon_size: 16.0,
        }
    }

    /// Add a leading icon.
    #[must_use]
    pub fn leading_icon(mut self, icon: Arc<SymbolDocument>) -> Self {
        self.leading_icon = Some(icon);
        self
    }

    /// Add a trailing icon.
    #[must_use]
    pub fn trailing_icon(mut self, icon: Arc<SymbolDocument>) -> Self {
        self.trailing_icon = Some(icon);
        self
    }

    /// Set spacing between label parts.
    #[must_use]
    pub const fn spacing(mut self, spacing: f32) -> Self {
        self.spacing = spacing;
        self
    }

    /// Set icon size.
    #[must_use]
    pub const fn icon_size(mut self, icon_size: f32) -> Self {
        self.icon_size = icon_size;
        self
    }

    fn child_specs(&self) -> Vec<LabelChildSpec> {
        let mut specs = Vec::with_capacity(3);
        if let Some(icon) = &self.leading_icon {
            specs.push(LabelChildSpec::Icon {
                document: Arc::clone(icon),
                size: self.icon_size,
            });
        }
        specs.push(LabelChildSpec::Text(self.text.clone()));
        if let Some(icon) = &self.trailing_icon {
            specs.push(LabelChildSpec::Icon {
                document: Arc::clone(icon),
                size: self.icon_size,
            });
        }
        specs
    }
}

enum LabelChildSpec {
    Icon {
        document: Arc<SymbolDocument>,
        size: f32,
    },
    Text(String),
}

impl LabelChildSpec {
    fn build(&self, ctx: &mut BuildContext<'_>) -> ElementBox {
        match self {
            Self::Icon { document, size } => SymbolView::new(Arc::clone(document))
                .size(*size, *size)
                .build_any(ctx),
            Self::Text(text) => TextView::new(text.clone()).build_any(ctx),
        }
    }

    fn reconcile(
        &self,
        element: &mut dyn crate::component::AnyElement,
        ctx: &mut BuildContext<'_>,
    ) -> (crate::component::RebuildOutcome, bool) {
        match self {
            Self::Icon { document, size } => Reconciler::reconcile_any_with_outcome(
                &SymbolView::new(Arc::clone(document)).size(*size, *size),
                element,
                ctx,
            ),
            Self::Text(text) => {
                Reconciler::reconcile_any_with_outcome(&TextView::new(text.clone()), element, ctx)
            }
        }
    }
}

impl View for Label {
    type Element = LabelElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        LabelElement {
            id: ElementId::new(),
            children: self
                .child_specs()
                .iter()
                .map(|spec| spec.build(ctx))
                .collect(),
            child_sizes: Vec::new(),
            child_bounds: Vec::new(),
            spacing: self.spacing,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): spacing is content-level;
    /// per-slot outcomes merge through; slot count changes / type
    /// switches replace elements (structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let specs = self.child_specs();
        let mut outcome = if element.spacing != self.spacing {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };

        if element.children.len() != specs.len() {
            for (index, child) in element.children.drain(..).enumerate() {
                element.retained.retain_or_unmount(
                    child,
                    element
                        .child_bounds
                        .get(index)
                        .copied()
                        .unwrap_or(Rect::ZERO),
                    ctx.transaction(),
                    &ctx.lifecycle_context(),
                );
            }
            element.children = specs.iter().map(|spec| spec.build(ctx)).collect();
            outcome = RebuildOutcome::StructureChanged;
        } else {
            for (index, spec) in specs.iter().enumerate() {
                let (child_outcome, matched) =
                    spec.reconcile(element.children[index].as_mut(), ctx);
                if matched {
                    outcome = outcome.merge(child_outcome);
                } else {
                    let old = std::mem::replace(&mut element.children[index], spec.build(ctx));
                    element.retained.retain_or_unmount(
                        old,
                        element
                            .child_bounds
                            .get(index)
                            .copied()
                            .unwrap_or(Rect::ZERO),
                        ctx.transaction(),
                        &ctx.lifecycle_context(),
                    );
                    outcome = RebuildOutcome::StructureChanged;
                }
            }
        }

        element.spacing = self.spacing;
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing [`Label`].
pub struct LabelElement {
    id: ElementId,
    pub(super) children: Vec<ElementBox>,
    child_sizes: Vec<Size>,
    pub(super) child_bounds: Vec<Rect>,
    spacing: f32,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl LabelElement {
    fn intrinsic_size(&self) -> Size {
        if self.child_sizes.is_empty() {
            return Size::ZERO;
        }
        let width = self.child_sizes.iter().map(|size| size.width).sum::<f32>()
            + self.spacing * (self.child_sizes.len().saturating_sub(1) as f32);
        let height = self
            .child_sizes
            .iter()
            .map(|size| size.height)
            .fold(0.0, f32::max);
        Size::new(width, height)
    }
}

impl Element for LabelElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: measure each child unconstrained (the owner caches the
        // subtree), compute the intrinsic row size, constrain it to get our own
        // size, then position children left-to-right (centering the row inside
        // our own size) and store their LOCAL bounds. The old `layout_children`
        // recursion is gone — `ctx.layout_child` already laid each subtree out.
        self.child_sizes.clear();
        self.child_sizes.reserve(self.children.len());
        for child in &mut self.children {
            self.child_sizes
                .push(ctx.layout_child(child, BoxConstraints::unbounded(), true));
        }

        let own = constraints.constrain(self.intrinsic_size());

        self.child_bounds.clear();
        self.child_bounds.reserve(self.child_sizes.len());
        let intrinsic = self.intrinsic_size();
        let mut x = ((own.width - intrinsic.width) * 0.5).max(0.0);

        for (child, child_size) in self.children.iter().zip(self.child_sizes.iter()) {
            let child_fills_row_height = child.as_any().is::<TextElement>();
            let y = if child_fills_row_height {
                0.0
            } else {
                ((own.height - child_size.height) * 0.5).max(0.0)
            };
            let height = if child_fills_row_height {
                own.height
            } else {
                child_size.height
            };
            let local_bounds = Rect::from_xywh(x, y, child_size.width, height);
            self.child_bounds.push(local_bounds);
            x += child_size.width + self.spacing;
        }

        own
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        self.retained.render(ctx);
        for (child, bounds) in self.children.iter().zip(self.child_bounds.iter()) {
            ctx.push_transform(Transform2D::from_translation(bounds.origin));
            child.render_culled(ctx, bounds.size);
            ctx.pop_transform();
        }
    }

    fn children(&self) -> &[ElementBox] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementBox] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Lifecycle for LabelElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}
