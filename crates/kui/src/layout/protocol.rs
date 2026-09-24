//! Public layout protocol for user-defined layouts.
//!
//! KUI's built-in layout primitives — `HStack`, `VStack`, `Frame`, `ZStack`,
//! `Flex` — each implement their own algorithm against the [`Element`]
//! contract. This module exposes the same expressive power to user code via a
//! small, stateless [`Layout`] trait modeled after SwiftUI's `Layout`
//! protocol, paired with a [`Subviews`] proxy that lets the algorithm query
//! and place its children without owning them.
//!
//! # Shape
//!
//! Implementors return a size given the parent's [`BoxConstraints`]
//! (`size_that_fits`) and place each child within an assigned bounds
//! (`place_subviews`). A per-instance [`Layout::Cache`] is threaded through
//! both calls so expensive intermediate computations can be reused between the
//! size and place phases.
//!
//! # Example
//!
//! See [`crate::component::layout::CustomLayout`] for the [`View`] adapter
//! that wraps a [`Layout`] together with a tuple of children. A user-space
//! row layout looks like:
//!
//! ```ignore
//! struct MyRow;
//! impl Layout for MyRow {
//!     type Cache = ();
//!     fn size_that_fits(
//!         &self, constraints: BoxConstraints, subviews: &mut Subviews<'_>, _: &mut (),
//!     ) -> Size {
//!         let mut width = 0.0;
//!         let mut height = 0.0_f32;
//!         for i in 0..subviews.len() {
//!             let s = subviews.size_that_fits(i, BoxConstraints::unbounded());
//!             width += s.width;
//!             height = height.max(s.height);
//!         }
//!         constraints.constrain(Size::new(width, height))
//!     }
//!     fn place_subviews(
//!         &self, bounds: Rect, _: BoxConstraints,
//!         subviews: &mut Subviews<'_>, _: &mut (),
//!     ) {
//!         let mut x = bounds.origin.x;
//!         for i in 0..subviews.len() {
//!             let constraints = BoxConstraints::loose(bounds.size);
//!             let s = subviews.size_that_fits(i, constraints);
//!             subviews.place(i, Point::new(x, bounds.origin.y), constraints);
//!             x += s.width;
//!         }
//!     }
//! }
//! ```

use crate::component::{ElementNode, LayoutCtx};

use super::BoxConstraints;
use super::types::{Point, Rect, Size};

/// Declarative sizing semantics for an element or layout.
///
/// Used by the framework's default `Element::layout` impl (and the [`Layout`]
/// protocol) to produce the right size without each primitive open-coding
/// the proposal/response contract.
///
/// - [`SizingMode::Intrinsic`]: The element has a natural size — typically a
///   measured glyph, raster, or vector — and never stretches beyond it.
///   Parent `Exact`/`AtMost` constraints clamp the natural size *down*. This
///   matches Web/SwiftUI/Flutter button-style sizing.
/// - [`SizingMode::Fill`]: The element wants every pixel the parent offers.
///   Unconstrained axes resolve to zero (the parent decides the size).
/// - [`SizingMode::Custom`]: The element implements `layout()` directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SizingMode {
    /// Use the element's natural size, clamped by the parent proposal.
    Intrinsic,
    /// Consume the parent proposal in full.
    Fill,
    /// The element overrides `layout()` and computes its size manually.
    #[default]
    Custom,
}

/// Resolve a sizing-mode declaration into a concrete size.
///
/// Used by the default `Element::layout` impl. Exposed so user code that
/// forwards layout (modifiers, decorators) can apply the same contract.
#[inline]
#[must_use]
pub fn resolve_sizing_mode(mode: SizingMode, constraints: BoxConstraints, intrinsic: Size) -> Size {
    match mode {
        SizingMode::Intrinsic => Size::new(
            intrinsic.width.min(constraints.max.width),
            intrinsic.height.min(constraints.max.height),
        ),
        SizingMode::Fill => Size::new(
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
        ),
        SizingMode::Custom => {
            panic!("SizingMode::Custom requires the layout caller to compute the size manually")
        }
    }
}

/// A user-defined layout algorithm.
///
/// `size_that_fits` returns the size this layout requires for the given
/// [`BoxConstraints`]. `place_subviews` positions each child within the
/// assigned bounds. The framework calls them in that order during a layout
/// pass.
///
/// Implementors are stateless apart from the per-instance [`Cache`](Self::Cache)
/// that the framework threads through both calls. The cache survives across
/// frames as long as the backing element does, so it is a good place to
/// memoize expensive intermediate results (e.g. measured child sizes).
pub trait Layout: Send + 'static {
    /// Per-instance cache shared between `size_that_fits` and
    /// `place_subviews`.
    ///
    /// Use `()` when no caching is required.
    type Cache: Default + Send;

    /// Return the size this layout requires given the parent's
    /// [`BoxConstraints`].
    ///
    /// Implementors typically query each child via
    /// [`Subviews::size_that_fits`], reduce those measurements into a parent
    /// size, and apply [`BoxConstraints::constrain`] to clamp the result into
    /// the allowed range.
    fn size_that_fits(
        &self,
        constraints: BoxConstraints,
        subviews: &mut Subviews<'_, '_>,
        cache: &mut Self::Cache,
    ) -> Size;

    /// Place each child within `bounds`.
    ///
    /// `constraints` matches the constraints that produced `bounds.size` so the
    /// implementor can re-derive child measurements consistently.
    /// Implementors call [`Subviews::place`] for each child to commit the
    /// child's final position and size.
    fn place_subviews(
        &self,
        bounds: Rect,
        constraints: BoxConstraints,
        subviews: &mut Subviews<'_, '_>,
        cache: &mut Self::Cache,
    );
}

/// Per-child placement recorded during [`Layout::place_subviews`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SubviewPlacement {
    pub(crate) bounds: Rect,
}

/// Mutable proxy over a layout's children.
///
/// `Subviews` is what the framework hands a [`Layout`] implementor so it can
/// measure and position its children without owning them. It exposes a
/// SwiftUI-style proposal/response API.
pub struct Subviews<'children, 'ctx> {
    children: &'children mut [ElementNode],
    ctx: &'children mut LayoutCtx<'ctx>,
    placements: Option<&'children mut [SubviewPlacement]>,
}

impl<'children, 'ctx> Subviews<'children, 'ctx> {
    /// Construct a measurement-only proxy (used during `size_that_fits`).
    pub(crate) fn measuring(
        children: &'children mut [ElementNode],
        ctx: &'children mut LayoutCtx<'ctx>,
    ) -> Self {
        Self {
            children,
            ctx,
            placements: None,
        }
    }

    /// Construct a placement proxy (used during `place_subviews`).
    pub(crate) fn placing(
        children: &'children mut [ElementNode],
        ctx: &'children mut LayoutCtx<'ctx>,
        placements: &'children mut [SubviewPlacement],
    ) -> Self {
        debug_assert_eq!(children.len(), placements.len());
        Self {
            children,
            ctx,
            placements: Some(placements),
        }
    }

    /// Number of children.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.children.len()
    }

    /// Whether this layout has no children.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.children.is_empty()
    }

    /// Query the size a child would take given a set of [`BoxConstraints`].
    ///
    /// Calling this drives the child's `Element::layout`, so it has the same
    /// cost as a real layout step. Cache the result via [`Layout::Cache`] if
    /// the layout queries the same child more than once per pass.
    pub fn size_that_fits(&mut self, index: usize, constraints: BoxConstraints) -> Size {
        self.ctx
            .layout_child(&mut self.children[index], constraints, true)
    }

    /// Query a child's intrinsic (natural) size — what it would prefer when
    /// no constraints are imposed.
    ///
    /// Shorthand for `size_that_fits(index, BoxConstraints::unbounded())`.
    /// Custom layouts use this during measurement to learn each child's
    /// preferred extent before deciding allocations. The built-in containers
    /// (Stack, Flex, Grid) follow the same pattern when growing children.
    ///
    /// As with [`Self::size_that_fits`], this drives the child's
    /// `Element::layout`, so it has the same cost as a real layout step —
    /// cache the result via [`Layout::Cache`] if the same child is queried
    /// more than once per pass.
    #[inline]
    pub fn intrinsic_size(&mut self, index: usize) -> Size {
        self.size_that_fits(index, BoxConstraints::unbounded())
    }

    /// Place a child at `position` with the given [`BoxConstraints`].
    ///
    /// The child's final size is `child.layout(constraints)`. The framework
    /// records the resulting bounds for hit-testing and rendering.
    ///
    /// Calling `place` outside of [`Layout::place_subviews`] is a no-op for
    /// the recorded bounds — the child's `layout` is still driven so that
    /// any side effects (cache updates) match a real placement.
    pub fn place(&mut self, index: usize, position: Point, constraints: BoxConstraints) {
        let size = self
            .ctx
            .layout_child(&mut self.children[index], constraints, true);
        if let Some(placements) = self.placements.as_deref_mut() {
            placements[index] = SubviewPlacement {
                bounds: Rect::new(position, size),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::component::primitives::Empty;
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;

    /// A simple horizontal layout used to verify the protocol surface.
    struct TestRow;

    impl Layout for TestRow {
        type Cache = ();

        fn size_that_fits(
            &self,
            constraints: BoxConstraints,
            subviews: &mut Subviews<'_, '_>,
            _cache: &mut (),
        ) -> Size {
            let mut width = 0.0_f32;
            let mut height = 0.0_f32;
            for i in 0..subviews.len() {
                let s = subviews.size_that_fits(i, BoxConstraints::unbounded());
                width += s.width;
                height = height.max(s.height);
            }
            constraints.constrain(Size::new(width, height))
        }

        fn place_subviews(
            &self,
            bounds: Rect,
            _constraints: BoxConstraints,
            subviews: &mut Subviews<'_, '_>,
            _cache: &mut (),
        ) {
            let mut x = bounds.origin.x;
            for i in 0..subviews.len() {
                let constraints = BoxConstraints::loose(bounds.size);
                let s = subviews.size_that_fits(i, constraints);
                subviews.place(i, Point::new(x, bounds.origin.y), constraints);
                x += s.width;
            }
        }
    }

    #[test]
    fn subviews_reports_child_count() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut children: Vec<ElementNode> = vec![
            ElementNode::from_view(&Empty, &mut build_ctx),
            ElementNode::from_view(&Empty, &mut build_ctx),
            ElementNode::from_view(&Empty, &mut build_ctx),
        ];
        let subviews = Subviews::measuring(&mut children, &mut layout_ctx);
        assert_eq!(subviews.len(), 3);
        assert!(!subviews.is_empty());
    }

    #[test]
    fn subviews_empty() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut children: Vec<ElementNode> = Vec::new();
        let subviews = Subviews::measuring(&mut children, &mut layout_ctx);
        assert!(subviews.is_empty());
        assert_eq!(subviews.len(), 0);
    }

    #[test]
    fn placing_records_child_bounds() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut children: Vec<ElementNode> = vec![ElementNode::from_view(&Empty, &mut build_ctx)];
        let mut placements = vec![SubviewPlacement { bounds: Rect::ZERO }];

        let mut subviews = Subviews::placing(&mut children, &mut layout_ctx, &mut placements);
        subviews.place(0, Point::new(10.0, 20.0), BoxConstraints::unbounded());

        assert_eq!(placements[0].bounds.origin, Point::new(10.0, 20.0));
    }

    #[test]
    fn intrinsic_size_matches_unconstrained_query() {
        // `Subviews::intrinsic_size(i)` is shorthand for
        // `size_that_fits(i, BoxConstraints::unbounded())`. Verify the two
        // paths produce identical sizes so existing callers that switch
        // to the helper see no behavior change.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut children: Vec<ElementNode> = vec![ElementNode::from_view(&Empty, &mut build_ctx)];
        let mut subviews = Subviews::measuring(&mut children, &mut layout_ctx);

        let via_helper = subviews.intrinsic_size(0);
        let via_explicit = subviews.size_that_fits(0, BoxConstraints::unbounded());
        assert_eq!(via_helper, via_explicit);
    }

    #[test]
    fn measuring_does_not_record_placements() {
        // Smoke test: calling place on a measuring proxy is a no-op for the
        // recorded bounds (the child's layout still runs).
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut children: Vec<ElementNode> = vec![ElementNode::from_view(&Empty, &mut build_ctx)];

        let mut subviews = Subviews::measuring(&mut children, &mut layout_ctx);
        // Should not panic.
        subviews.place(0, Point::new(1.0, 2.0), BoxConstraints::unbounded());
    }

    #[test]
    fn sizing_mode_resolve_intrinsic_clamps_to_proposal() {
        // Intrinsic mode: parent tight constraint becomes a ceiling.
        let constraints = BoxConstraints::tight(Size::new(50.0, 30.0));
        let intrinsic = Size::new(20.0, 100.0);
        let resolved = resolve_sizing_mode(SizingMode::Intrinsic, constraints, intrinsic);
        // Width: 20 fits within 50, so 20. Height: 100 clamps to 30.
        assert_eq!(resolved, Size::new(20.0, 30.0));
    }

    #[test]
    fn sizing_mode_resolve_fill_consumes_proposal() {
        // Fill mode: width/height come from the constraints' max.
        let constraints = BoxConstraints::tight(Size::new(50.0, 30.0));
        let intrinsic = Size::new(1000.0, 1000.0); // ignored
        let resolved = resolve_sizing_mode(SizingMode::Fill, constraints, intrinsic);
        assert_eq!(resolved, Size::new(50.0, 30.0));
    }

    #[test]
    fn sizing_mode_resolve_fill_unconstrained_falls_back_to_zero() {
        // Fill mode with no parent constraint produces zero (parent decides).
        let resolved = resolve_sizing_mode(
            SizingMode::Fill,
            BoxConstraints::unbounded(),
            Size::new(50.0, 50.0),
        );
        assert_eq!(resolved, Size::ZERO);
    }

    #[test]
    #[should_panic(expected = "SizingMode::Custom")]
    fn sizing_mode_resolve_custom_panics() {
        // Calling resolve_sizing_mode with Custom is a contract violation:
        // Custom callers must compute the size themselves.
        let _ = resolve_sizing_mode(SizingMode::Custom, BoxConstraints::unbounded(), Size::ZERO);
    }

    #[test]
    fn test_row_layout_size_sums_children() {
        // Pin: `Layout::size_that_fits` is reachable via `Subviews` and the
        // total size aggregates child measurements.
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut children: Vec<ElementNode> = vec![
            ElementNode::from_view(&Empty, &mut build_ctx),
            ElementNode::from_view(&Empty, &mut build_ctx),
        ];
        let mut subviews = Subviews::measuring(&mut children, &mut layout_ctx);
        let mut cache = ();
        let size = TestRow.size_that_fits(BoxConstraints::unbounded(), &mut subviews, &mut cache);
        // `Empty` has zero intrinsic size, so the row reports zero too.
        assert_eq!(size, Size::ZERO);
    }
}
