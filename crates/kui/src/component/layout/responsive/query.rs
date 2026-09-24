//! [`ContainerQuery`] single-tree responsive layout.

use std::sync::Arc;

use crate::component::context::BuildContext;
use crate::component::dirty::DirtyFlags;
use crate::component::lifecycle::ElementNode;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::responsive::{ContainerMetrics, environment_for_container};

type ContainerDiscriminator<K> = Arc<dyn Fn(&ContainerMetrics) -> K + Send + Sync>;
type ContainerFactory<K> = Arc<dyn Fn(&K) -> Box<dyn AnyView> + Send + Sync>;

/// Single-tree responsive layout: a factory closure rebuilt only when a
/// discriminator key derived from the container metrics flips.
///
/// Inspired by Compose's `BoxWithConstraints` and Flutter's `LayoutBuilder`.
/// Like SwiftUI's `GeometryReader`, the body builds against the resolved
/// container — but unlike `ResponsiveSwitch` (which mounted both branches
/// eagerly), `ContainerQuery` keeps **one** subtree mounted at any time.
/// On a key flip, the element marks itself rebuild-dirty and the next
/// reconcile pass replaces the child via the standard reconciler path.
///
/// Reach for this when **structural** branches differ (different children,
/// different containers). For property-only differences (sizes, padding,
/// flex ratios, ...) use [`Responsive<T>`] with the matching modifier
/// (`responsive_frame`, `responsive_padding`, `flex_responsive`, ...) instead
/// — those resolve at layout time without any rebuild at all.
///
/// # Discriminator
///
/// The discriminator narrows the rebuild signal so continuous resize that
/// doesn't flip the key produces zero rebuilds. The same trick React's
/// `useMemo` and SwiftUI's `Equatable` views use to gate work.
///
/// ```ignore
/// ContainerQuery::with_discriminator(
///     |m| m.inline_size >= 840.0,            // breakpoint
///     |is_wide: &bool| -> Box<dyn AnyView> {
///         if *is_wide { Box::new(wide_layout()) } else { Box::new(compact_layout()) }
///     },
/// )
/// ```
pub struct ContainerQuery<K> {
    discriminator: ContainerDiscriminator<K>,
    factory: ContainerFactory<K>,
}

impl<K: PartialEq + Default + Send + Sync + 'static> ContainerQuery<K> {
    /// Build a `ContainerQuery` from a discriminator and a factory.
    ///
    /// The discriminator runs at layout time against the proposed container
    /// metrics; when the resulting key changes, the element triggers a
    /// rebuild and the factory produces the new child view.
    pub fn with_discriminator<D, F, V>(discriminator: D, factory: F) -> Self
    where
        D: Fn(&ContainerMetrics) -> K + Send + Sync + 'static,
        F: Fn(&K) -> V + Send + Sync + 'static,
        V: View,
    {
        Self {
            discriminator: Arc::new(discriminator),
            factory: Arc::new(move |key| Box::new(factory(key)) as Box<dyn AnyView>),
        }
    }
}

impl ContainerQuery<ContainerMetrics> {
    /// Build a `ContainerQuery` whose factory receives the full container
    /// metrics. Every metrics change triggers a rebuild — prefer
    /// [`ContainerQuery::with_discriminator`] when the layout only depends
    /// on a derived key (e.g. a breakpoint bool).
    pub fn new<F, V>(factory: F) -> Self
    where
        F: Fn(&ContainerMetrics) -> V + Send + Sync + 'static,
        V: View,
    {
        Self::with_discriminator(|metrics| *metrics, move |metrics| factory(metrics))
    }
}

impl ContainerQuery<crate::layout::Breakpoint> {
    /// Build a `ContainerQuery` whose discriminator is the
    /// [`Breakpoint`](crate::layout::Breakpoint) matched by the container's
    /// inline size. The factory receives the matched breakpoint and
    /// returns a single concrete view type; the element rebuilds only
    /// when the matched breakpoint *changes*, not on every layout pass.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use kui::component::layout::ContainerQuery;
    /// use kui::layout::Breakpoint;
    ///
    /// ContainerQuery::breakpoint(|bp| match bp {
    ///     Breakpoint::XS | Breakpoint::SM => sidebar.frame_width(56.0),
    ///     _ => sidebar.frame_width(240.0),
    /// })
    /// ```
    pub fn breakpoint<F, V>(factory: F) -> Self
    where
        F: Fn(crate::layout::Breakpoint) -> V + Send + Sync + 'static,
        V: View,
    {
        Self::with_discriminator(
            |metrics| crate::layout::Breakpoint::matching(metrics.inline_size),
            move |bp| factory(*bp),
        )
    }
}

impl<K: Clone + PartialEq + Default + Send + Sync + 'static> View for ContainerQuery<K> {
    type Element = ContainerQueryElement<K>;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let style_ctx = ctx.style_context();
        let key = (self.discriminator)(&style_ctx.container);
        let view = (self.factory)(&key);
        ContainerQueryElement {
            id: ElementId::new(),
            discriminator: self.discriminator.clone(),
            factory: self.factory.clone(),
            last_key: key,
            child: view.build_any(ctx),
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
            last_scoped_size: None,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): the child's outcome passes
    /// through; a factory-driven type switch is structural.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        // Refresh closures — the parent rebuild may have re-captured fresh
        // state into them; even when contents are identical Arc::clone is
        // cheap.
        element.discriminator = self.discriminator.clone();
        element.factory = self.factory.clone();
        let view = (element.factory)(&element.last_key);
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(view.as_ref(), element.child.as_mut(), ctx);
        let outcome = if type_matched {
            child_outcome
        } else {
            let old = std::mem::replace(&mut element.child, view.build_any(ctx));
            element.retained.retain_or_unmount(
                old,
                element.child_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            crate::component::RebuildOutcome::StructureChanged
        };
        if outcome.any_change() {
            element.dirty.mark_layout();
        }
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing [`ContainerQuery`].
pub struct ContainerQueryElement<K> {
    id: ElementId,
    discriminator: ContainerDiscriminator<K>,
    factory: ContainerFactory<K>,
    last_key: K,
    child: ElementNode,
    child_bounds: Rect,
    retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
    /// The container size injected into the scoped `Environment` on the
    /// last layout pass. The owner cache keys on id + constraints only,
    /// so when this changes the child subtree must be layout-invalidated —
    /// descendants behind a constraints firewall would otherwise serve
    /// sizes measured under the old `ContainerMetrics` (audit H7).
    last_scoped_size: Option<Size>,
}

impl<K: Clone + PartialEq + Default + Send + Sync + 'static> Element for ContainerQueryElement<K> {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let proposed_size = Size::new(
            if constraints.has_bounded_width() {
                constraints.max.width
            } else {
                0.0
            },
            if constraints.has_bounded_height() {
                constraints.max.height
            } else {
                0.0
            },
        );
        let metrics = ContainerMetrics::new(proposed_size);
        let new_key = (self.discriminator)(&metrics);
        if new_key != self.last_key {
            self.last_key = new_key;
            self.dirty.mark_rebuild();
        }
        // Scope the child Environment to the resolved container metrics so
        // descendant container queries resolve against THIS container's size
        // (restored via LayoutCtx::layout_child_in_env).
        //
        // Audit H7: the owner's layout cache keys on id + constraints only —
        // it cannot see the scoped environment. When the injected metrics
        // CHANGE, descendants whose constraints happen to stay identical
        // (behind a fixed-size frame or any tight box) would cache-hit on
        // sizes measured under the OLD metrics, so the subtree must be
        // layout-invalidated first. The first pass (`None`) skips the walk:
        // nothing has been measured yet.
        if self
            .last_scoped_size
            .is_some_and(|previous| previous != proposed_size)
        {
            ctx.invalidate_layout_subtree(self.child.as_element());
        }
        self.last_scoped_size = Some(proposed_size);
        let scoped = environment_for_container(ctx.environment(), proposed_size);
        // layout-v2: `ContainerQuery` is a transparent wrapper — the mounted
        // branch decides its own size (a `frame_width(300)` branch must stay
        // 300 even inside a 600px container). Propose LOOSE constraints
        // (min 0, same max) so the child resolves to its natural/declared
        // size; passing the incoming (tight) constraint straight through would
        // force the child to the container width. The query then hugs the
        // child via `constrain`.
        let child_constraints = BoxConstraints::loose(constraints.max);
        let child_size = ctx.layout_child_in_env(&mut self.child, child_constraints, true, &scoped);
        self.child_bounds = Rect::new(Point::ZERO, child_size);
        constraints.constrain(child_size)
    }

    fn observes_descendant_layout(&self) -> bool {
        true
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.child.render(ctx, size);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl<K: Clone + PartialEq + Default + Send + Sync + 'static> Lifecycle
    for ContainerQueryElement<K>
{
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }
}

impl<K: Clone + PartialEq + Default + Send + Sync + 'static> EventHandler
    for ContainerQueryElement<K>
{
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
