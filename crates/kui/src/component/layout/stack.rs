//! Shared stack layout implementation for VStack and HStack.

use crate::component::ElementNode;
use crate::component::context::LayoutCtx;
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyElement, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle,
};
use crate::interaction::ElementId;
use crate::layout::{
    Axis, BoxConstraints, FlexDirection, FlexItemStyle, HorizontalAlignment, Point, Rect, Size,
    SizeConstraint, Transform2D, VerticalAlignment, ViewDimensions,
};
use crate::lifecycle::LifecycleContext;
#[cfg(test)]
use crate::metrics::{LayoutCacheMissReason, LayoutCacheMissReasons};
use crate::render::RenderContext;
use crate::responsive::StyleContext;

/// Cross-axis alignment for stacks, preserving the original alignment type.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CrossAlignment {
    /// Horizontal alignment (for VStack cross-axis).
    Horizontal(HorizontalAlignment),
    /// Vertical alignment (for HStack cross-axis).
    Vertical(VerticalAlignment),
}

/// How a stack handles children whose natural sizes sum to more than the
/// container's main-axis bounds.
///
/// Modeled on CSS `overflow` and SwiftUI's clip-by-default policy, with an
/// added Flutter-style `Shrink` that opportunistically squeezes
/// non-flexible children to make them fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StackOverflowBehavior {
    /// Children keep their natural size and paint outside the parent's
    /// bounds. Sibling overlap can result.
    ///
    /// This is the historical kui behavior and remains the default.
    /// Overflow is reported via the
    /// [`crate::layout::overflow_sink`] sink and surfaces in
    /// `tracing::warn!` logs.
    #[default]
    Visible,
    /// Proportionally shrink non-flexible children when their natural sum
    /// exceeds the available main-axis space. Each child can shrink down
    /// to its [`crate::component::traits::Element::min_main_size`] floor
    /// (default 0). Flexible children (Spacer, those explicitly opting in
    /// via `.layout_priority`) are unaffected by this pass — they were
    /// already handled by the regular grow distribution.
    ///
    /// Equivalent to CSS `flex-shrink: 1` on every non-flex item, or to
    /// Flutter `Row`'s default behavior with `MainAxisSize.max` plus
    /// `Flexible(fit: FlexFit.loose)` on every child.
    Shrink,
    /// Children render natural-sized but the parent clips its painted
    /// output to its own (clamped) bounds. Overflow is invisible. The
    /// clip is applied at render time via the shared `RenderContext`
    /// clip primitive (the same path used by `ScrollView` /
    /// `VirtualGrid`); layout still records a `LayoutOverflowEvent` for
    /// any child whose extent exceeds the container.
    Clip,
}

/// Layout configuration for stacks.
#[derive(Debug, Clone, Copy)]
pub struct StackLayout {
    /// Primary axis (Horizontal for HStack, Vertical for VStack).
    pub axis: Axis,
    /// Spacing between children.
    pub spacing: f32,
    /// Cross-axis alignment (preserves original alignment type).
    pub cross_alignment: CrossAlignment,
    /// How overflow is handled along the main axis. See
    /// [`StackOverflowBehavior`].
    pub overflow: StackOverflowBehavior,
}

impl StackLayout {
    /// Create a vertical stack layout with horizontal cross-axis alignment.
    pub const fn vertical(spacing: f32, alignment: HorizontalAlignment) -> Self {
        Self {
            axis: Axis::Vertical,
            spacing,
            cross_alignment: CrossAlignment::Horizontal(alignment),
            overflow: StackOverflowBehavior::Visible,
        }
    }

    /// Create a horizontal stack layout with vertical cross-axis alignment.
    pub const fn horizontal(spacing: f32, alignment: VerticalAlignment) -> Self {
        Self {
            axis: Axis::Horizontal,
            spacing,
            cross_alignment: CrossAlignment::Vertical(alignment),
            overflow: StackOverflowBehavior::Visible,
        }
    }

    /// Set the overflow behavior on the main axis.
    #[must_use]
    pub const fn with_overflow(mut self, overflow: StackOverflowBehavior) -> Self {
        self.overflow = overflow;
        self
    }
}

/// Calculate the cross-axis offset for a child based on alignment and custom guides.
///
/// The alignment works by positioning each child's alignment guide at the alignment line:
/// - For Leading: alignment line is at 0, default guide is at 0 (left edge)
/// - For Center: alignment line is at bounds_cross/2, default guide is at child_cross/2
/// - For Trailing: alignment line is at bounds_cross, default guide is at child_cross
///
/// Formula: cross_offset = alignment_line_position - child_guide_value
fn calculate_cross_offset(
    cross_alignment: CrossAlignment,
    bounds_cross: f32,
    child_dims: &ViewDimensions,
    child: &dyn AnyElement,
    baseline_line: Option<f32>,
) -> f32 {
    match cross_alignment {
        CrossAlignment::Horizontal(h_align) => {
            // Query for custom guide override
            let custom_guide = child.horizontal_guide_override(h_align);

            // Calculate default guide value
            let default_guide = h_align.guide_value(child_dims);

            // Calculate actual guide value (custom or default)
            let guide_value = match custom_guide {
                Some(guide) => guide.resolve(default_guide, child_dims.width),
                None => default_guide,
            };

            // Calculate alignment line position using parent dimensions
            let parent_dims = ViewDimensions::new(bounds_cross, bounds_cross);
            let alignment_line = h_align.guide_value(&parent_dims);

            // Position child so its guide aligns with the alignment line
            alignment_line - guide_value
        }
        CrossAlignment::Vertical(v_align) => {
            // Query for custom guide override
            let custom_guide = child.vertical_guide_override(v_align);

            // Pull baseline metrics from the child for baseline-aware paths.
            // Non-text children return None, in which case we degrade to the
            // edge-fallback path on the receiving side (matches the
            // `guide_value_with_baseline` fallback semantics).
            let first_bl = child.first_baseline();
            let last_bl = child.last_baseline();
            let default_guide = v_align.guide_value_with_baseline(child_dims, first_bl, last_bl);

            // Calculate actual guide value (custom or default)
            let guide_value = match custom_guide {
                Some(guide) => guide.resolve(default_guide, child_dims.height),
                None => default_guide,
            };

            // For baseline alignments, the parent's alignment line is the
            // max baseline across the row (computed once by the caller). When
            // no child reports a baseline, fall back to the geometric edge
            // (Top for First, Bottom for Last) so the row still lays out.
            let alignment_line = match (v_align.is_text_baseline(), baseline_line) {
                (true, Some(line)) => line,
                _ => {
                    let parent_dims = ViewDimensions::new(bounds_cross, bounds_cross);
                    v_align.guide_value(&parent_dims)
                }
            };

            // Position child so its guide aligns with the alignment line
            alignment_line - guide_value
        }
    }
}

/// Pre-compute the parent's baseline alignment line for a row of children:
/// the max baseline-offset across all children that report one. Returns
/// `None` when alignment isn't a baseline variant or no child has a baseline
/// (the caller then degrades to the geometric Top/Bottom edge).
fn compute_baseline_line(cross_alignment: CrossAlignment, children: &[ElementNode]) -> Option<f32> {
    let v_align = match cross_alignment {
        CrossAlignment::Vertical(v) if v.is_text_baseline() => v,
        _ => return None,
    };
    children
        .iter()
        .filter_map(|child| match v_align {
            VerticalAlignment::FirstTextBaseline => child.as_ref().first_baseline(),
            VerticalAlignment::LastTextBaseline => child.as_ref().last_baseline(),
            _ => None,
        })
        .reduce(f32::max)
}

fn with_main_size(axis: Axis, size: Size, main: f32) -> Size {
    match axis {
        Axis::Horizontal => Size::new(main, size.height),
        Axis::Vertical => Size::new(size.width, main),
    }
}

/// Loosen a constraint for proposing to a non-fill child: a tight
/// `Exact(v)` becomes a loose `AtMost(v)` so the child may return any
/// size up to `v` (its natural cross size), to be aligned within the
/// container box afterward. `AtMost` / `Unconstrained` pass through.
#[inline]
fn loosen(c: SizeConstraint) -> SizeConstraint {
    match c {
        SizeConstraint::Exact(v) => SizeConstraint::AtMost(v),
        other => other,
    }
}

fn sum_main_axis(sizes: &[Size], axis: Axis) -> f32 {
    sizes.iter().map(|size| axis.extract(*size)).sum()
}

#[derive(Debug, Clone, Copy)]
struct GrowCandidate {
    index: usize,
    base_main: f32,
    priority: u8,
    /// `true` for `Flexibility::Expandable` (Spacer / `.fill()` frame), whose
    /// fill is axis-specific: such a child only consumes its main-axis
    /// allocation when its fill actually lands on the stack's main axis (and it
    /// isn't `max`-capped). When it reports back a smaller main size, the grow
    /// pass honors that real size instead of forcing the allocation. Explicit
    /// `Flexibility::Flexible` children intentionally under-report and rely on
    /// the allocation being applied, so they carry `false` here.
    is_expandable: bool,
}

/// Per-pass configuration threaded through the helpers under
/// `StackElement::compute_layout`. Bundles the main/cross proposal
/// axes, the resolved axis enum, and the cumulative inter-child
/// spacing so each helper takes one config arg instead of four.
#[derive(Debug, Clone, Copy)]
struct StackPassCfg {
    axis: Axis,
    main_proposal: SizeConstraint,
    cross_proposal: SizeConstraint,
    total_spacing: f32,
}

/// Shared element implementation for VStack and HStack.
pub struct StackElement {
    /// Stable element id.
    id: ElementId,
    /// Layout configuration.
    pub layout: StackLayout,
    /// Child elements.
    pub children: Vec<ElementNode>,
    /// Children retained after tuple/list replacement for exit transitions.
    retained_removals: RetainedRemovals,
    /// Cached child sizes from last layout.
    child_sizes: Vec<Size>,
    /// Cached child positions from last layout.
    child_positions: Vec<Rect>,
    /// Last constraints used for layout (for cache key).
    last_proposal: Option<BoxConstraints>,
    /// Version of children-dependent content. Bumps when children are
    /// added/removed/rebuilt or when self layout properties that can
    /// change measured child sizes (cross-alignment Fill, overflow
    /// Shrink) change.
    ///
    /// Governs the reusability of `child_sizes` (which is the parent's
    /// cache of per-child measured sizes from the last `compute_layout`).
    child_sizes_version: u64,
    /// Version of self layout properties that affect the parent's total
    /// but **not** child measurements. Bumps when `spacing` changes — the
    /// per-child sizes survive a spacing tweak, only the summed total
    /// needs recomputing. Spacing is the canonical opt-in to the fast
    /// path under ADR-012.
    spacing_version: u64,
    /// Version associated with the cached `child_sizes` Vec.
    cached_child_sizes_version: Option<u64>,
    /// Version associated with the cached parent total (`cached_size`).
    /// When only [`Self::spacing_version`] differs from this slot and
    /// [`Self::cached_child_sizes_version`] still matches, the layout
    /// pass re-derives the total without re-measuring children.
    cached_spacing_version: Option<u64>,
    /// Cached size result from last layout.
    cached_size: Option<Size>,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl StackElement {
    /// Create a new stack element.
    pub fn new(layout: StackLayout, children: Vec<ElementNode>) -> Self {
        let count = children.len();
        Self {
            id: ElementId::new(),
            layout,
            children,
            retained_removals: RetainedRemovals::default(),
            child_sizes: Vec::with_capacity(count),
            child_positions: Vec::with_capacity(count),
            last_proposal: None,
            child_sizes_version: 0,
            spacing_version: 0,
            cached_child_sizes_version: None,
            cached_spacing_version: None,
            cached_size: None,
            dirty: DirtyFlags::needs_rebuild(), // New elements need initial layout
        }
    }

    /// Update the layout configuration.
    ///
    /// Returns true if the layout changed. If it changed, the layout cache
    /// is invalidated — but not always *fully*. A spacing-only change
    /// preserves the cached per-child `child_sizes` Vec and the next
    /// layout pass re-derives the total via the spacing-only fast path
    /// (see ADR-012). Alignment or overflow changes trigger a full
    /// invalidation because they can affect measured child sizes (Fill,
    /// Shrink).
    pub fn update_layout(&mut self, layout: StackLayout) -> bool {
        let spacing_changed = self.layout.spacing != layout.spacing;
        let alignment_changed = self.layout.cross_alignment != layout.cross_alignment;
        let overflow_changed = self.layout.overflow != layout.overflow;

        if alignment_changed || overflow_changed {
            // Fill alignment / Shrink overflow can change child sizes —
            // child_sizes must be rebuilt from scratch.
            self.invalidate_layout();
        } else if spacing_changed {
            // Spacing only affects the parent's total, not children's
            // measured sizes. Preserve child_sizes; only the total needs
            // recomputation under the fast path.
            self.invalidate_self_layout_only();
        }
        self.layout = layout;
        spacing_changed || alignment_changed || overflow_changed
    }

    /// Rebuild stack children while retaining transition-capable removals.
    pub fn rebuild_children<C: crate::component::view_tuple::ViewTuple>(
        &mut self,
        children: &C,
        ctx: &mut crate::component::context::BuildContext,
    ) -> crate::component::view_tuple::RebuildResult {
        children.rebuild_all_retaining(
            &mut self.children,
            &self.child_positions,
            &mut self.retained_removals,
            ctx,
        )
    }

    /// Invalidate the layout cache, forcing a full recomputation on next
    /// layout pass — including re-measuring every child.
    ///
    /// Call this when children change, when alignment/overflow change, or
    /// from any external path that wants the kitchen-sink invalidation.
    /// Bumps both [`Self::child_sizes_version`] and
    /// [`Self::spacing_version`] so the parent's cached size, cached
    /// child sizes, and proposal all rebuild from scratch.
    ///
    /// Use [`Self::invalidate_self_layout_only`] (private) for the
    /// narrower invalidation path triggered by spacing changes — it
    /// preserves the per-child measurements and is what enables the
    /// spacing-only fast path under ADR-012.
    #[inline]
    pub fn invalidate_layout(&mut self) {
        self.child_sizes_version = self.child_sizes_version.wrapping_add(1);
        self.spacing_version = self.spacing_version.wrapping_add(1);
        self.dirty.mark_layout();
        self.last_proposal = None;
        self.cached_child_sizes_version = None;
        self.cached_spacing_version = None;
        self.cached_size = None;
    }

    /// Narrower invalidation used by `update_layout` when only `spacing`
    /// has changed. Bumps [`Self::spacing_version`] and clears
    /// `cached_size` (the total changes) but **preserves** the cached
    /// `child_sizes` Vec and [`Self::cached_child_sizes_version`] — the
    /// children are still measured against the same proposal under the
    /// same alignment / overflow, so the next layout call can re-derive
    /// the total without re-measuring.
    #[inline]
    fn invalidate_self_layout_only(&mut self) {
        self.spacing_version = self.spacing_version.wrapping_add(1);
        self.dirty.mark_layout();
        // cached_size invalidates because the total changes with spacing.
        self.cached_size = None;
        self.cached_spacing_version = None;
        // child_sizes + cached_child_sizes_version + last_proposal preserved.
    }

    /// Compute layout, measuring every child via [`LayoutCtx::layout_child`]
    /// (the owner provides the per-node cache; this always recomputes the
    /// stack's own aggregate).
    fn compute_layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let child_count = self.children.len();
        if child_count == 0 {
            return Size::ZERO;
        }

        self.child_sizes.clear();
        self.child_sizes.resize(child_count, Size::ZERO);

        let axis = self.layout.axis;
        let total_spacing = self.layout.spacing * (child_count - 1) as f32;
        let width_proposal = axis_constraint(constraints.min.width, constraints.max.width);
        let height_proposal = axis_constraint(constraints.min.height, constraints.max.height);
        let (main_proposal, cross_proposal) = match axis {
            Axis::Horizontal => (width_proposal, height_proposal),
            Axis::Vertical => (height_proposal, width_proposal),
        };
        // layout-v2: NON-fill children get a LOOSE cross proposal so they
        // return their natural cross size and are then aligned within the
        // container box. A tight (`Exact`) cross would force the child to
        // adopt the container's cross size, tripping the owner's
        // `constrain(returned) == returned` invariant for any child whose
        // natural cross is smaller. (Old two-phase `measure` had no such
        // assert; the single-pass model requires the proposed constraint to
        // be satisfiable.) Fill children are handled separately in
        // `propose_cross_axis_fills`, which proposes a tight `Exact(max_cross)`.
        let cross_proposal = loosen(cross_proposal);
        let cfg = StackPassCfg {
            axis,
            main_proposal,
            cross_proposal,
            total_spacing,
        };

        let (measured_total, mut max_cross, grow_candidates) =
            self.measure_natural_sizes(ctx, &cfg);

        let available_main = match main_proposal {
            SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
            // Unconstrained: growable children keep their natural size.
            SizeConstraint::Unconstrained => measured_total + total_spacing,
        };
        let remaining = (available_main - measured_total - total_spacing).max(0.0);
        max_cross = self.grow_priority_children(ctx, &cfg, &grow_candidates, remaining, max_cross);
        let mut total_main = sum_main_axis(&self.child_sizes, axis) + total_spacing;

        (total_main, max_cross) = self.apply_flex_item_styles(ctx, &cfg, total_main, max_cross);
        (total_main, max_cross) =
            self.shrink_under_shrink_behavior(ctx, &cfg, &grow_candidates, total_main, max_cross);
        total_main = self.propose_cross_axis_fills(ctx, &cfg, max_cross, total_main);

        // === Pass 4: Compression — if a constrained main axis still
        // overflows, compress shrinkable children proportionally.
        if let SizeConstraint::Exact(available) | SizeConstraint::AtMost(available) = main_proposal
            && total_main - available > 0.5
        {
            total_main = self.compress_overflow(total_main, available, &cfg, ctx);
        }

        let final_max_cross = self
            .child_sizes
            .iter()
            .map(|size| match axis {
                Axis::Horizontal => size.height,
                Axis::Vertical => size.width,
            })
            .fold(0.0, f32::max);

        // Invariant 1: a finite proposal max is a hard ceiling on the reported
        // main-axis size. Holds for ALL overflow behaviors — it is protocol
        // soundness, not a style choice. Overflowing children are handled by
        // the overflow behavior (clip/shrink/visible) during placement; the
        // *reported* size must never exceed the finite proposal.
        let clamped_main = match main_proposal.max_value() {
            Some(max) => total_main.min(max),
            None => total_main,
        };
        let size = axis.pack(clamped_main, final_max_cross);
        // Growable children: resolve against the incoming constraints (fill
        // available space). Otherwise, return natural size (content-hugging
        // behavior). `constraints.constrain` clamps each axis into `[min, max]`
        // — equivalent to the legacy per-axis `resolve` for non-negative sizes
        // (`Exact`→exact, `AtMost`→min) so it preserves the clamp above and can
        // only shrink the main axis further, never re-inflate it.
        if grow_candidates.is_empty() {
            size
        } else {
            constraints.constrain(size)
        }
    }

    /// Pass 1: measure every child against the unconstrained main axis and
    /// the parent's cross proposal. Fixed children keep this size; flexible
    /// children record a [`GrowCandidate`] entry for the priority-grow
    /// pass. Returns `(measured_total, max_cross, grow_candidates)`.
    fn measure_natural_sizes(
        &mut self,
        ctx: &mut LayoutCtx,
        cfg: &StackPassCfg,
    ) -> (f32, f32, Vec<GrowCandidate>) {
        let mut measured_total: f32 = 0.0;
        let mut max_cross: f32 = 0.0;
        let mut grow_candidates: Vec<GrowCandidate> = Vec::new();

        for (i, child) in self.children.iter_mut().enumerate() {
            let flexibility = child.flexibility();
            let child_constraints = match cfg.axis {
                Axis::Horizontal => {
                    bc_from_constraints(SizeConstraint::Unconstrained, cfg.cross_proposal)
                }
                Axis::Vertical => {
                    bc_from_constraints(cfg.cross_proposal, SizeConstraint::Unconstrained)
                }
            };
            let child_size = ctx.layout_child(child, child_constraints, true);
            let (child_main, child_cross) = cfg.axis.unpack(child_size);

            measured_total += child_main;
            max_cross = max_cross.max(child_cross);
            self.child_sizes[i] = child_size;

            // Main-axis grow candidacy. An *expandable* child (Spacer /
            // `.fill()`) is grown on the MAIN axis only if it actually fills
            // the main axis. A cross-only fill — e.g. `.fill_width()` inside a
            // VStack — must NOT be a main-axis candidate: the grow pass would
            // hand it a large `AtMost` main allocation that an inner
            // main-filling descendant (a `Spacer` inside a `.fill_width()`
            // row) then expands into, ballooning the whole stack to the
            // available main extent. Explicit `.flexible()` children
            // under-report their natural size and rely on the grow pass's
            // `Exact` allocation to claim space, so they stay candidates
            // regardless of `wants_fill`.
            let grows_main = if flexibility.is_expandable() {
                child.wants_fill(cfg.axis)
            } else {
                flexibility.is_flexible()
            };
            if grows_main {
                grow_candidates.push(GrowCandidate {
                    index: i,
                    base_main: child_main,
                    priority: flexibility.grow_priority().max(1),
                    is_expandable: flexibility.is_expandable(),
                });
            }
        }
        (measured_total, max_cross, grow_candidates)
    }

    /// Pass 2: distribute `remaining` main-axis space across flexible
    /// children proportional to each candidate's priority. Returns the
    /// updated `max_cross` after laying the new sizes back through each
    /// child.
    fn grow_priority_children(
        &mut self,
        ctx: &mut LayoutCtx,
        cfg: &StackPassCfg,
        candidates: &[GrowCandidate],
        remaining: f32,
        mut max_cross: f32,
    ) -> f32 {
        let priority_total: u32 = candidates
            .iter()
            .map(|candidate| u32::from(candidate.priority))
            .sum();
        if candidates.is_empty() || priority_total == 0 {
            return max_cross;
        }
        let priority_total_f = priority_total as f32;
        for candidate in candidates {
            let share = remaining * f32::from(candidate.priority) / priority_total_f;
            let mut allocated_main = candidate.base_main + share;
            // An expandable (fill) child claims the REMAINING space: under a
            // bounded main proposal its allocation is capped to what the
            // siblings leave over. Without the cap, fill content measured
            // wider than the container (e.g. a long unwrapped text inside a
            // `.fill_width()` column) kept its oversized natural width —
            // `remaining` clamps at 0 and `base_main` IS the natural width —
            // and dragged the whole stack into overflow. When everything
            // fits (single fill, remaining > 0), `base + share` equals the
            // leftover exactly, so the cap changes nothing.
            if candidate.is_expandable
                && let Some(bound) = cfg.main_proposal.max_value()
            {
                let current_main = cfg.axis.extract(self.child_sizes[candidate.index]);
                let others = sum_main_axis(&self.child_sizes, cfg.axis) - current_main;
                allocated_main = allocated_main.min((bound - cfg.total_spacing - others).max(0.0));
            }
            // Main-axis proposal for the grown child. An `Expandable` child
            // (Spacer / `.fill()` frame) gets a LOOSE `AtMost`: it fills the
            // allocation when its fill actually lands on the main axis, but a
            // cross-axis-only fill (`.fill_width()` inside a VStack) or a
            // `max`-capped fill settles at its real, smaller size instead of
            // being forced to balloon the stack to its proposal. An explicit
            // `Flexible` child (`.flexible()`) intentionally under-reports its
            // natural size and relies on a TIGHT `Exact` to actually claim the
            // space, so it keeps the exact allocation.
            let main_constraint = if candidate.is_expandable {
                SizeConstraint::AtMost(allocated_main)
            } else {
                SizeConstraint::Exact(allocated_main)
            };
            let child_constraints = match cfg.axis {
                Axis::Horizontal => bc_from_constraints(main_constraint, cfg.cross_proposal),
                Axis::Vertical => bc_from_constraints(cfg.cross_proposal, main_constraint),
            };
            // Record the child's ACTUAL resolved size. Under `Exact` a flexible
            // child is pinned to the allocation; under `AtMost` an expandable
            // child reports whatever it could use (≤ allocation).
            let child_size =
                ctx.layout_child(&mut self.children[candidate.index], child_constraints, true);
            let (_, child_cross) = cfg.axis.unpack(child_size);
            max_cross = max_cross.max(child_cross);
            self.child_sizes[candidate.index] = child_size;
        }
        max_cross
    }

    /// Pass 2a: CSS-Flexbox-style grow/shrink driven by per-child
    /// `FlexItemStyle` (`.flex(...)` / `.expanded()` / `.flexible()`).
    /// Children with `grow > 0` absorb surplus, children with `shrink > 0`
    /// absorb deficit, both clamped by min/max main bounds. Re-proposes
    /// `Exact(allocated)` to changed children so text ellipsizers fire
    /// for the "row of text columns that shrinks one column" case.
    ///
    /// Only runs when the main proposal is bounded; otherwise growth and
    /// shrink have no surplus/deficit to distribute.
    fn apply_flex_item_styles(
        &mut self,
        ctx: &mut LayoutCtx,
        cfg: &StackPassCfg,
        mut total_main: f32,
        mut max_cross: f32,
    ) -> (f32, f32) {
        let main_size_for_style_ctx = match cfg.main_proposal {
            SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
            SizeConstraint::Unconstrained => total_main,
        };
        let cross_size_for_style_ctx = match cfg.cross_proposal {
            SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
            SizeConstraint::Unconstrained => max_cross,
        };
        let style_ctx = {
            let mut s = StyleContext::from_environment(ctx.environment());
            s.container = crate::responsive::ContainerMetrics::new(
                cfg.axis
                    .pack(main_size_for_style_ctx, cross_size_for_style_ctx),
            );
            s
        };
        // Grow/shrink only has surplus/deficit to distribute under a bounded
        // main axis; bail before allocating anything otherwise.
        let Some(bound) = (match cfg.main_proposal {
            SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => Some(v),
            SizeConstraint::Unconstrained => None,
        }) else {
            return (total_main, max_cross);
        };
        // Stream the activeness check so the common (no flex grow/shrink) path
        // allocates NOTHING — the old unconditional `flex_styles` collect ran
        // on every `compute_layout`, even for fixed-content stacks, purely to
        // answer this `any`. The `flex_styles` Vec is now built only once flex
        // is confirmed active (genuine work on a rarer path).
        let any_flex_active = self.children.iter().any(|c| {
            matches!(c.flex_item_style(&style_ctx), Some(st) if st.grow > 0.0 || st.shrink > 0.0)
        });
        if !any_flex_active {
            return (total_main, max_cross);
        }

        let flex_styles: Vec<Option<FlexItemStyle>> = self
            .children
            .iter()
            .map(|c| c.flex_item_style(&style_ctx))
            .collect();
        let direction = match cfg.axis {
            Axis::Horizontal => FlexDirection::Row,
            Axis::Vertical => FlexDirection::Column,
        };
        let flex_indices: Vec<usize> = flex_styles
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                s.as_ref()
                    .and_then(|st| (st.grow > 0.0 || st.shrink > 0.0).then_some(i))
            })
            .collect();
        if flex_indices.is_empty() {
            return (total_main, max_cross);
        }

        let mut mains: Vec<f32> = flex_indices
            .iter()
            .map(|&i| cfg.axis.extract(self.child_sizes[i]))
            .collect();
        let styles: Vec<FlexItemStyle> = flex_indices
            .iter()
            .map(|&i| flex_styles[i].unwrap_or_default())
            .collect();

        let flex_total: f32 = mains.iter().sum();
        let non_flex_main = (total_main - flex_total).max(0.0);
        let available_for_flex = (bound - non_flex_main).max(0.0);
        let free_space = available_for_flex - flex_total;

        if free_space > 0.001 && styles.iter().any(|s| s.grow > 0.0) {
            super::flex::distribute_growth(&mut mains, &styles, direction, free_space);
        } else if free_space < -0.001 && styles.iter().any(|s| s.shrink > 0.0) {
            super::flex::distribute_shrink(&mut mains, &styles, direction, -free_space);
        }

        for (pi, &idx) in flex_indices.iter().enumerate() {
            let new_main = mains[pi];
            let old_main = cfg.axis.extract(self.child_sizes[idx]);
            if (new_main - old_main).abs() > 0.5 {
                let child_constraints = match cfg.axis {
                    Axis::Horizontal => {
                        bc_from_constraints(SizeConstraint::Exact(new_main), cfg.cross_proposal)
                    }
                    Axis::Vertical => {
                        bc_from_constraints(cfg.cross_proposal, SizeConstraint::Exact(new_main))
                    }
                };
                let measured = ctx.layout_child(&mut self.children[idx], child_constraints, true);
                let child_size = with_main_size(cfg.axis, measured, new_main);
                let (_, child_cross) = cfg.axis.unpack(child_size);
                max_cross = max_cross.max(child_cross);
                self.child_sizes[idx] = child_size;
            }
        }
        total_main = sum_main_axis(&self.child_sizes, cfg.axis) + cfg.total_spacing;
        (total_main, max_cross)
    }

    /// Pass 2b: when `StackOverflowBehavior::Shrink` is active and the
    /// stack overflows its bounded main axis, apportion the deficit across
    /// non-flexible children proportional to each one's
    /// `child_main - min_main_size()` headroom. Flexible children were
    /// already handled by Pass 2 and are excluded. If every remaining
    /// child is pinned at its floor, the stack still overflows but
    /// renders at its smallest legal size.
    fn shrink_under_shrink_behavior(
        &mut self,
        ctx: &mut LayoutCtx,
        cfg: &StackPassCfg,
        grow_candidates: &[GrowCandidate],
        mut total_main: f32,
        mut max_cross: f32,
    ) -> (f32, f32) {
        if self.layout.overflow != StackOverflowBehavior::Shrink {
            return (total_main, max_cross);
        }
        let Some(bound) = (match cfg.main_proposal {
            SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => Some(v),
            SizeConstraint::Unconstrained => None,
        }) else {
            return (total_main, max_cross);
        };
        if total_main <= bound {
            return (total_main, max_cross);
        }

        let deficit = total_main - bound;
        let flexible_indices: Vec<usize> = grow_candidates
            .iter()
            .map(|candidate| candidate.index)
            .collect();
        let child_count = self.children.len();
        let mut shrink_room: Vec<(usize, f32, f32)> = Vec::new();
        for i in 0..child_count {
            if flexible_indices.contains(&i) {
                continue;
            }
            let child_main = cfg.axis.extract(self.child_sizes[i]);
            let min_main = self.children[i].min_main_size(cfg.axis).unwrap_or(0.0);
            let room = (child_main - min_main).max(0.0);
            if room > 0.0 {
                shrink_room.push((i, child_main, min_main));
            }
        }
        let total_room: f32 = shrink_room
            .iter()
            .map(|(_, child_main, min_main)| *child_main - *min_main)
            .sum();
        if total_room <= 0.0 {
            return (total_main, max_cross);
        }
        let take = deficit.min(total_room);
        for (i, child_main, min_main) in &shrink_room {
            let room = *child_main - *min_main;
            let shrink_share = take * (room / total_room);
            let new_main = (*child_main - shrink_share).max(*min_main);
            let child_constraints = match cfg.axis {
                Axis::Horizontal => {
                    bc_from_constraints(SizeConstraint::Exact(new_main), cfg.cross_proposal)
                }
                Axis::Vertical => {
                    bc_from_constraints(cfg.cross_proposal, SizeConstraint::Exact(new_main))
                }
            };
            let measured = ctx.layout_child(&mut self.children[*i], child_constraints, true);
            let child_size = with_main_size(cfg.axis, measured, new_main);
            let (_, child_cross) = cfg.axis.unpack(child_size);
            max_cross = max_cross.max(child_cross);
            self.child_sizes[*i] = child_size;
        }
        total_main = sum_main_axis(&self.child_sizes, cfg.axis) + cfg.total_spacing;
        (total_main, max_cross)
    }

    /// Pass 3: re-propose `Exact(max_cross)` to `wants_fill` children (either
    /// axis) so `.fill_width()` / `.fill_height()` actually fill inside an
    /// `Unconstrained` parent. Main-axis preservation: re-propose
    /// `Exact(current_main)` so children that grew in Pass 2/2a don't lose that
    /// allocation when the cross axis tightens.
    ///
    /// The old text-rewrap opt-in (`needs_width_relayout` /
    /// `relayout_with_width`, VStack only) is GONE: under layout-engine-v2 the
    /// real max-width is carried down via `BoxConstraints`, so a text child
    /// wraps correctly in the single measurement pass — the width-rewrap
    /// back-channel was removed from the `Element`/`ElementNode` surface.
    fn propose_cross_axis_fills(
        &mut self,
        ctx: &mut LayoutCtx,
        cfg: &StackPassCfg,
        cross_size: f32,
        mut total_main: f32,
    ) -> f32 {
        if cross_size <= 0.0 {
            return total_main;
        }
        let cross_axis = cfg.axis.perpendicular();
        let mut size_changed = false;

        for (i, child) in self.children.iter_mut().enumerate() {
            if !child.wants_fill(cross_axis) {
                continue;
            }
            let current_main = cfg.axis.extract(self.child_sizes[i]);
            // Audit H4 (same cheap skip as Flex's final pass): a fill child
            // that already measured exactly (current_main, cross_size) — a
            // Spacer or Fill frame under a bounded cross fills to the max in
            // Pass 1 — gains nothing from the tight re-propose; re-laying it
            // would only force a guaranteed cache-miss subtree walk.
            if self.child_sizes[i] == cfg.axis.pack(current_main, cross_size) {
                continue;
            }
            let new_constraints = match cross_axis {
                Axis::Horizontal => bc_from_constraints(
                    SizeConstraint::Exact(cross_size),
                    SizeConstraint::Exact(current_main),
                ),
                Axis::Vertical => bc_from_constraints(
                    SizeConstraint::Exact(current_main),
                    SizeConstraint::Exact(cross_size),
                ),
            };
            let new_size = ctx.layout_child(child, new_constraints, true);
            if (new_size.width - self.child_sizes[i].width).abs() > 0.5
                || (new_size.height - self.child_sizes[i].height).abs() > 0.5
            {
                self.child_sizes[i] = new_size;
                size_changed = true;
            }
        }

        if size_changed {
            total_main = sum_main_axis(&self.child_sizes, cfg.axis) + cfg.total_spacing;
        }
        total_main
    }

    /// Compress children when they overflow the available space.
    ///
    /// Uses proportional compression starting with the largest shrinkable children.
    /// Returns the new total main dimension after compression.
    fn compress_overflow(
        &mut self,
        total_main: f32,
        available: f32,
        cfg: &StackPassCfg,
        ctx: &mut LayoutCtx,
    ) -> f32 {
        let axis = cfg.axis;
        let mut overflow = total_main - available;
        if overflow <= 0.5 {
            return total_main;
        }

        // Collect shrinkable children with their current sizes.
        // (index, current_size, min_size, shrink_priority)
        let mut shrinkables: Vec<(usize, f32, f32, u8)> = self
            .children
            .iter()
            .enumerate()
            .filter_map(|(i, child)| {
                let flexibility = child.flexibility();
                if flexibility.is_shrinkable() {
                    let size = axis.extract(self.child_sizes[i]);
                    let min_size = flexibility.min_size();
                    let shrink_room = size - min_size;
                    if shrink_room > 0.5 {
                        Some((i, size, min_size, flexibility.shrink_priority()))
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect();

        if shrinkables.is_empty() {
            return total_main;
        }

        // Sort by shrink priority first (higher yields first), then size
        // descending within a priority class.
        let full_key = |a: &(usize, f32, f32, u8), b: &(usize, f32, f32, u8)| {
            b.3.cmp(&a.3)
                .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
        };
        shrinkables.sort_by(full_key);

        // Every index whose `child_sizes` entry the loop patches. The final
        // re-layout below must cover ALL of them — including children removed
        // from `shrinkables` mid-loop on reaching their floor (audit H2): a
        // floored child whose element never sees its squeezed size keeps its
        // old internal layout while the parent records the smaller one.
        let mut mutated: rustc_hash::FxHashSet<usize> = rustc_hash::FxHashSet::default();

        // Iterative compression
        let mut iterations = 0;
        while overflow > 0.5 && !shrinkables.is_empty() && iterations < 100 {
            iterations += 1;

            // Find largest and second-largest WITHIN the head's priority
            // class. Higher-priority children must be exhausted (down to
            // their floors) before a lower class shrinks at all, so a
            // lower-class entry never acts as the equalization target.
            let (idx, largest_size, min_size, priority) = shrinkables[0];
            let second_largest = shrinkables
                .get(1)
                .filter(|(_, _, _, p)| *p == priority)
                .map(|(_, s, _, _)| *s)
                .unwrap_or(min_size);

            // Shrink the largest to match second-largest, or by overflow amount
            let max_shrink = (largest_size - second_largest.max(min_size)).max(0.0);
            let shrink_amount = max_shrink.min(overflow);

            if shrink_amount <= 0.5 {
                // Can't shrink this one anymore, remove it
                shrinkables.remove(0);
                continue;
            }

            // Apply shrink to cached size
            let new_size = largest_size - shrink_amount;
            let child_size = &mut self.child_sizes[idx];
            match axis {
                Axis::Horizontal => child_size.width = new_size,
                Axis::Vertical => child_size.height = new_size,
            }
            mutated.insert(idx);

            overflow -= shrink_amount;

            // Update the shrinkable entry
            shrinkables[0].1 = new_size;

            // Re-sort if needed (the shrunk item may no longer be largest).
            // The resort keeps the FULL key — priority first, size second —
            // so a shrunk high-priority entry stays ahead of larger
            // lower-priority ones (audit H2: the old size-only resort
            // discarded the priority ordering the initial sort established).
            if shrinkables.len() > 1 && new_size < shrinkables[1].1 {
                shrinkables.sort_by(full_key);
            }
        }

        // Re-layout EVERY compressed child (not just the loop's survivors)
        // with its new size constraints so it adapts its content to the
        // reduced space. The cross axis keeps the pass's LOOSE proposal
        // (same one Pass 1 used) rather than pinning to the child's
        // pre-compression cross size: a compressed text child must be able
        // to wrap TALLER (the parent's `final_max_cross` is recomputed from
        // `child_sizes` after this pass and picks it up). Iterating by
        // child index keeps the re-layout order deterministic.
        for idx in 0..self.children.len() {
            if !mutated.contains(&idx) {
                continue;
            }
            let new_main_size = axis.extract(self.child_sizes[idx]);
            let child_constraints = match axis {
                Axis::Horizontal => {
                    bc_from_constraints(SizeConstraint::Exact(new_main_size), cfg.cross_proposal)
                }
                Axis::Vertical => {
                    bc_from_constraints(cfg.cross_proposal, SizeConstraint::Exact(new_main_size))
                }
            };

            self.child_sizes[idx] =
                ctx.layout_child(&mut self.children[idx], child_constraints, true);
        }

        // Recalculate total from child sizes
        self.child_sizes
            .iter()
            .map(|s| axis.extract(*s))
            .sum::<f32>()
            + cfg.total_spacing
    }

    /// Position children into LOCAL `child_positions` against the resolved
    /// container box (origin-relative). Folded out of the old two-phase
    /// `layout_children`: children were already laid out by `ctx.layout_child`
    /// during `compute_layout`, so this only records the local rects read by
    /// `render` + hit-test. No child recursion, no `ctx.set_child_bounds`.
    fn arrange_children(&mut self, bounds: Rect) {
        self.child_positions.clear();
        self.child_positions.reserve(self.children.len());

        if self.children.is_empty() {
            return;
        }

        let axis = self.layout.axis;
        let spacing = self.layout.spacing;
        let cross_alignment = self.layout.cross_alignment;

        let (_bounds_main, bounds_cross) = axis.unpack(bounds.size);
        let mut main_offset: f32 = 0.0;

        // Two-pass cross-axis baseline alignment: pre-compute the row's
        // baseline-line (max of children's first/last baselines) once before
        // positioning, so every child's offset references the same anchor.
        let baseline_line = compute_baseline_line(cross_alignment, &self.children);

        for (child, child_size) in self.children.iter().zip(self.child_sizes.iter()) {
            let (child_main, _child_cross) = axis.unpack(*child_size);
            let child_dims = ViewDimensions::new(child_size.width, child_size.height);

            // Calculate cross-axis position based on alignment and custom guides
            let cross_offset = calculate_cross_offset(
                cross_alignment,
                bounds_cross,
                &child_dims,
                child.as_ref(),
                baseline_line,
            );

            // Calculate LOCAL position based on axis (relative to this container)
            let (x, y) = match axis {
                Axis::Horizontal => (main_offset, cross_offset),
                Axis::Vertical => (cross_offset, main_offset),
            };

            // Store LOCAL bounds for transform-based rendering
            let local_bounds = Rect::from_xywh(x, y, child_size.width, child_size.height);

            // Report-only check: records a LayoutOverflowEvent if the local
            // origin sits outside the viewport-sensitive heuristic. No panic.
            local_bounds.check_local_bounds(bounds.size, "Stack");

            // Geometric overflow (the picker class): a child whose laid-out
            // extent exceeds the (clamped) container bounds. Records an
            // enriched event carrying the container's window origin so the
            // debug overlay can place the red box. Only meaningful once
            // Invariant 1 has clamped the container below the natural sum.
            // Deliberately not `debug_assertions`-gated (unlike
            // `check_local_bounds`): Grid's `report_grid_overflow` records
            // unconditionally, and release test runs + `KUI_DEBUG_LAYOUT=1`
            // need the events; without a sink installed this costs four
            // comparisons per child.
            let exceeds_right =
                local_bounds.origin.x + local_bounds.size.width > bounds.size.width + 0.5;
            let exceeds_bottom =
                local_bounds.origin.y + local_bounds.size.height > bounds.size.height + 0.5;
            let exceeds_left = local_bounds.origin.x < -0.5;
            let exceeds_top = local_bounds.origin.y < -0.5;
            if exceeds_right || exceeds_bottom || exceeds_left || exceeds_top {
                crate::layout::record_overflow(crate::layout::LayoutOverflowEvent {
                    container_type: "Stack",
                    container_origin: bounds.origin,
                    container_size: bounds.size,
                    local_origin: local_bounds.origin,
                    child_size: local_bounds.size,
                });
            }

            self.child_positions.push(local_bounds);

            // Advance main offset
            main_offset += child_main + spacing;
        }
    }
}

/// Recover the legacy per-axis [`SizeConstraint`] from a `[min, max]` box axis,
/// so the multi-pass stack algorithm keeps its `SizeConstraint`-based
/// reasoning: tight → `Exact(max)`, bounded-but-loose → `AtMost(max)`,
/// unbounded → `Unconstrained`.
fn axis_constraint(min: f32, max: f32) -> SizeConstraint {
    if !max.is_finite() {
        SizeConstraint::Unconstrained
    } else if (max - min).abs() < 0.001 {
        SizeConstraint::Exact(max)
    } else {
        SizeConstraint::AtMost(max)
    }
}

/// Build child [`BoxConstraints`] from a per-axis width/height
/// [`SizeConstraint`]: `Exact(v)` pins both bounds, `AtMost(v)` is loose
/// `[0, v]`, and `Unconstrained` is unbounded `[0, ∞]`. Inverse of the
/// [`BoxConstraints::from_proposed`] mapping the child measurement used before.
fn bc_from_constraints(wc: SizeConstraint, hc: SizeConstraint) -> BoxConstraints {
    let lo = |c: SizeConstraint| match c {
        SizeConstraint::Exact(v) => v,
        _ => 0.0,
    };
    let hi = |c: SizeConstraint| match c {
        SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
        SizeConstraint::Unconstrained => f32::INFINITY,
    };
    BoxConstraints::new(Size::new(lo(wc), lo(hc)), Size::new(hi(wc), hi(hc)))
}

#[cfg(test)]
fn stack_layout_cache_miss_reasons(
    stack: &StackElement,
    proposal: BoxConstraints,
) -> LayoutCacheMissReasons {
    let mut reasons = LayoutCacheMissReasons::EMPTY;
    if stack.dirty.needs_layout {
        reasons.insert(LayoutCacheMissReason::Dirty);
    }
    match stack.last_proposal {
        Some(last) if last != proposal => reasons.insert(LayoutCacheMissReason::ProposalChanged),
        None => reasons.insert(LayoutCacheMissReason::MissingProposal),
        Some(_) => {}
    }
    let child_sizes_version_match = matches!(
        stack.cached_child_sizes_version,
        Some(version) if version == stack.child_sizes_version
    );
    let spacing_version_match = matches!(
        stack.cached_spacing_version,
        Some(version) if version == stack.spacing_version
    );
    if !child_sizes_version_match || !spacing_version_match {
        if stack.cached_child_sizes_version.is_none() || stack.cached_spacing_version.is_none() {
            reasons.insert(LayoutCacheMissReason::MissingVersion);
        } else {
            reasons.insert(LayoutCacheMissReason::VersionChanged);
        }
    }
    if stack.cached_size.is_none() {
        reasons.insert(LayoutCacheMissReason::MissingSize);
    }
    if reasons.is_empty() {
        reasons.insert(LayoutCacheMissReason::Unspecified);
    }
    reasons
}

impl Element for StackElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Only build a `LifecycleContext` (which clones/constructs a
        // `RuntimeContext`) when there is actually something to prune. The
        // common path — no children mid exit-transition — skips it entirely,
        // keeping steady-state layout allocation-free.
        if !self.retained_removals.is_empty() {
            self.retained_removals
                .prune_completed(&ctx.lifecycle_context());
        }

        // Pass the incoming box constraints straight into the multi-pass stack
        // algorithm (it recovers the per-axis `SizeConstraint` reasoning it
        // needs internally via `axis_constraint`); the owner now provides the
        // per-node layout cache, so this recomputes the stack's own aggregate
        // every call.
        let size = self.compute_layout(constraints, ctx);

        // Keep the (now owner-superseded) self-cache fields consistent; green-up
        // removes them along with `stack_layout_cache_miss_reasons`.
        self.last_proposal = Some(constraints);
        self.cached_child_sizes_version = Some(self.child_sizes_version);
        self.cached_spacing_version = Some(self.spacing_version);
        self.cached_size = Some(size);
        self.dirty.needs_layout = false;

        // Single pass: arrange children into LOCAL rects against the resolved
        // size. `ctx.layout_child` already laid each child's subtree out during
        // `compute_layout`, so arrangement only records the local positions
        // (read by render + hit-test) — folded out of the old `layout_children`.
        let own = constraints.constrain(size);
        self.arrange_children(Rect::new(Point::ZERO, own));
        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained_removals.render(ctx);
        // Render children using transforms for positioning.
        let render_children = |ctx: &mut RenderContext| {
            for (child, child_bounds) in self.children.iter().zip(self.child_positions.iter()) {
                // Push child's position as a transform
                ctx.push_transform(Transform2D::from_translation(child_bounds.origin));
                // Render child at local origin with its size
                child.render_culled(ctx, child_bounds.size);
                ctx.pop_transform();
            }
        };
        // Under `Clip`, wrap the children in a clip group bounded by the
        // stack's own (already-clamped) size so any child that overflowed
        // its container paints nothing outside it. `Visible`/`Shrink`
        // render inline, unchanged.
        if self.layout.overflow == StackOverflowBehavior::Clip {
            ctx.with_clip(Rect::new(Point::ZERO, size), render_children);
        } else {
            render_children(ctx);
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    // on_mount and on_unmount are handled by Reconciler::mount_tree/unmount_tree
    // which traverse children via children() - no custom implementation needed.

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_positions
    }

    fn set_child_bound(&mut self, index: usize, bounds: Rect) {
        if index >= self.children.len() {
            return;
        }

        if self.child_positions.len() < self.children.len() {
            self.child_positions.resize(self.children.len(), Rect::ZERO);
        }

        self.child_positions[index] = bounds;
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn ceilings_axis(&self, _axis: Axis) -> bool {
        // A stack always honors (fills) a tight `Exact` on either axis: its
        // `layout` ends with `constraints.constrain(size)`, so it returns the
        // tight extent and re-arranges its children within it. It is never a
        // ceiling — override the single-child default (which, for a one-child
        // stack, would otherwise mis-forward that child's ceiling property and
        // stop a `Frame` from re-centering the stack's content).
        false
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Lifecycle for StackElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained_removals.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        let pruned = self.retained_removals.prune_completed(ctx);
        if pruned {
            self.invalidate_layout();
        }
        pruned
    }
}

impl EventHandler for StackElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        // Route event to children (reverse order for proper z-ordering)
        //
        // For MouseMoved: route to ALL children so they can track hover state
        // (each child does its own bounds check and clears hover when outside)
        //
        // For click: only route to children under the cursor
        let is_mouse_moved = matches!(event, InputEvent::MouseMoved { .. });

        // Convert screen coords to local for hit testing against local child_bounds
        let local_pos = match event {
            InputEvent::MouseButton { x, y, .. } => {
                Some((*x - bounds.origin.x, *y - bounds.origin.y))
            }
            _ => None,
        };

        let mut result = EventOutcome::ignored();

        for (child, local_child_bounds) in self
            .children
            .iter_mut()
            .zip(self.child_positions.iter())
            .rev()
        {
            // Check if event is within child bounds for positional events
            let in_bounds = match event {
                // MouseMoved goes to ALL children - they track their own hover
                InputEvent::MouseMoved { .. } => true,
                // Click only to children under cursor (use local coords)
                InputEvent::MouseButton { .. } => {
                    if let Some((lx, ly)) = local_pos {
                        local_child_bounds.contains((lx, ly).into())
                    } else {
                        false
                    }
                }
                // Synthesized hover transitions are NOT broadcast to children.
                // `PointerEntered` / `MouseLeft` are produced by the centralized
                // `HoverTracker` and dispatched DIRECTLY to the single element it
                // resolved (three-phase target, or the passive-hover target).
                // Re-broadcasting them to every child made each child believe
                // the pointer had entered it: in the date-picker grid the pointer
                // landing on this container (the gaps between cells) fanned one
                // `PointerEntered` out to all ~40 cells, opening every weekend
                // tooltip at once, and the matching broadcast `MouseLeft` then hid
                // the genuinely-hovered one each frame. The genuine target still
                // receives its enter/leave directly (it is the dispatch leaf, not
                // reached via this propagation), and elements that self-track hover
                // still do so from the `MouseMoved` broadcast above. This removes
                // the "legacy non-positional broadcast" noted in
                // `view_host/container/tests/hover_contract.rs`.
                InputEvent::PointerEntered { .. } | InputEvent::MouseLeft { .. } => false,
                // Other non-positional events go to all children
                _ => true,
            };

            if in_bounds {
                // Pass ABSOLUTE bounds to child
                let absolute_child_bounds = Rect::from_xywh(
                    bounds.origin.x + local_child_bounds.origin.x,
                    bounds.origin.y + local_child_bounds.origin.y,
                    local_child_bounds.size.width,
                    local_child_bounds.size.height,
                );
                let child_result = child.on_event(event, ctx, absolute_child_bounds);

                // For MouseMoved, collect results but don't stop propagation early
                // (so all children can update their hover state)
                if is_mouse_moved {
                    result = result.or(child_result);
                } else if child_result.is_handled() {
                    // For other events, stop on first handled
                    return child_result;
                }
            }
        }

        result
    }
}
#[cfg(test)]
mod tests;
