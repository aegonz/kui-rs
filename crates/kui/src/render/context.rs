//! Render context for building primitive draw lists.
//!
//! The [`RenderContext`] provides a convenient API for building lists of
//! render primitives. Components use this to emit their visual representation.
//!
//! # Layout
//!
//! The implementation is split across three sibling modules so each file
//! stays focused:
//!
//! - This file owns the [`RenderContext`] struct definition, constructors,
//!   simple accessors, layer-tree assembly, and the [`ShapeBuilder`] helper.
//! - [`state_management`] owns the scope / clip / transform / group-recording
//!   stacks, primitive-id allocation, and per-frame teardown.
//! - [`primitive_emitters`] owns the drawing methods (rects, circles, lines,
//!   text, paths, shadows, etc.).

use std::cell::OnceCell;
use std::sync::Arc;
use std::time::Instant;

use crate::animation::AnimationPolicy;
use crate::environment::{Environment, KuiControlTheme};
use crate::interaction::ElementId;
use crate::layout::{CornerRadii, CullStats, Point, Rect, Transform2D, Viewport};
use crate::style::{Color, Paint, Shadow, Stroke, TextStyle};

#[cfg(test)]
use super::display_list::DisplayList;
use super::layer::Layer;
use super::primitives::Primitive;
use super::property_tree::{PropertyNodeRefs, PropertyTreeSet};
use super::{BoundarySlice, PrimitiveId, PrimitiveScope, RecordedPrimitives};

mod primitive_emitters;
mod state_management;

#[cfg(test)]
mod tests;

/// Stable element id used by the root of the layer tree synthesized by
/// `RenderContext::build_layer_tree`. Picked to sit far above the
/// sequential `ElementId` allocator's range so a frame's root layer id
/// never collides with a real element.
const LAYER_ROOT_ID: ElementId = ElementId::from_raw(u64::MAX);

pub(super) const PRIMITIVE_KEY_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
pub(super) const PRIMITIVE_KEY_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Box styling options for rectangles.
///
/// Shadows are emitted in CSS box-shadow order: outset shadows render *before*
/// the box (so they appear behind it) and inset shadows render *after*. The
/// vec stack lets you compose multiple layers — e.g. an inner highlight plus a
/// drop shadow plus an accent ring on the same surface.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BoxStyle {
    /// Fill paint (solid color or gradient).
    pub fill: Option<Paint>,
    /// Stroke style.
    pub stroke: Option<Stroke>,
    /// Corner radii.
    pub corner_radii: CornerRadii,
    /// Stacked shadows applied to this box.
    pub shadows: Vec<Shadow>,
}

impl BoxStyle {
    /// Create a new box style with default values.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the fill paint (`Color`, `Paint`, or anything `Into<Paint>`).
    #[inline]
    pub fn fill(mut self, paint: impl Into<Paint>) -> Self {
        self.fill = Some(paint.into());
        self
    }

    /// Set the stroke.
    #[inline]
    pub fn stroke(mut self, stroke: Stroke) -> Self {
        self.stroke = Some(stroke);
        self
    }

    /// Set uniform corner radius.
    #[inline]
    pub fn corner_radius(mut self, radius: f32) -> Self {
        self.corner_radii = CornerRadii::all(radius);
        self
    }

    /// Set per-corner radii.
    #[inline]
    pub fn corner_radii(mut self, radii: CornerRadii) -> Self {
        self.corner_radii = radii;
        self
    }

    /// Append a single shadow to the stack.
    #[inline]
    pub fn shadow(mut self, shadow: Shadow) -> Self {
        self.shadows.push(shadow);
        self
    }

    /// Replace the shadow stack.
    #[inline]
    pub fn shadows(mut self, shadows: Vec<Shadow>) -> Self {
        self.shadows = shadows;
        self
    }
}

/// A clip region on the stack.
#[derive(Debug, Clone)]
pub(super) struct ClipRegion {
    pub(super) rect: Rect,
    /// Index into the primitives vec marking where this clip region's children start.
    pub(super) start_index: usize,
}

/// Proof that a
/// [`with_repaint_boundary_slice`](RenderContext::with_repaint_boundary_slice)
/// call recorded a [`BoundarySlice`] this frame (audit D4).
///
/// Minted only by `with_repaint_boundary_slice` when the slice was
/// actually pushed (root recording level, non-empty body, not nested in
/// another boundary), and consumed by
/// [`submit_boundary_layer`](RenderContext::submit_boundary_layer) to
/// pair the boundary's `Arc<Layer>` with ITS OWN slice instead of
/// whatever slice happens to be last. A boundary whose recording
/// returned `None` must render inline without submitting a layer — its
/// damage is owned by the non-boundary tail diff.
///
/// The wrapped index is intentionally private: tokens are only valid
/// for the frame and `RenderContext` that minted them.
#[derive(Debug, Clone, Copy)]
pub struct BoundarySliceToken {
    pub(super) index: usize,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PrimitiveScopeState {
    pub(super) scope: PrimitiveScope,
    pub(super) next_ordinal: u64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PrimitiveKeyState {
    pub(super) key: u64,
    pub(super) next_ordinal: u64,
}

/// Context for building render primitives.
///
/// Components use RenderContext to emit their visual representation.
/// The context maintains a stack of clip regions and transforms.
///
/// # Example
///
/// ```ignore
/// fn render(&self, ctx: &mut RenderContext, size: Size) {
///     // Draw a background
///     ctx.fill_rect(bounds, Color::BLUE);
///
///     // Draw with clipping
///     ctx.with_clip(bounds.inset(EdgeInsets::all(10.0)), |ctx| {
///         ctx.draw_text("Hello", bounds.center(), &TextStyle::default());
///     });
/// }
/// ```
pub struct RenderContext {
    /// Accumulated primitives.
    pub(super) primitives: Vec<Primitive>,
    /// Stable ids matching `primitives` by index.
    pub(super) primitive_ids: Vec<PrimitiveId>,
    /// Sparse non-root property refs matching `primitives` by index.
    ///
    /// Most paint ops use root refs because transforms / clips are still baked
    /// into the primitive bridge. Keeping only non-root overrides avoids a full
    /// parallel allocation in hot primitive-recording paths.
    pub(super) primitive_property_ref_overrides: Vec<(usize, PropertyNodeRefs)>,
    /// Clip stack.
    pub(super) clip_stack: Vec<ClipRegion>,
    /// Current effective clip (intersection of all clips on stack).
    pub(super) current_clip: Option<Rect>,
    /// Viewport for visibility culling.
    pub(super) viewport: Viewport,
    /// Statistics for culled elements.
    pub(super) cull_stats: CullStats,
    /// Transform stack.
    pub(super) transform_stack: Vec<Transform2D>,
    /// Current cumulative transform.
    pub(super) current_transform: Transform2D,
    /// Retained property trees recorded for this frame.
    pub(super) property_trees: PropertyTreeSet,
    /// Stack of previously active property refs for scoped property pushes.
    pub(super) property_ref_stack: Vec<PropertyNodeRefs>,
    /// Currently active property refs for newly emitted layers / display ops.
    pub(super) current_property_refs: PropertyNodeRefs,
    /// Current environment for render-time theme lookups.
    pub(super) environment: Environment,
    /// Environment stack for scoped theme providers.
    pub(super) environment_stack: Vec<Environment>,
    /// Frame timestamp used for deterministic animation sampling.
    pub(super) animation_time: Instant,
    /// Highest primitive count observed in the current shrink window.
    pub(super) primitive_highwater: usize,
    /// Frames remaining before the next shrink evaluation.
    pub(super) shrink_window_frames: u32,
    /// Floor capacity below which the primitive buffer is never shrunk.
    pub(super) primitive_floor_capacity: usize,
    /// Stack of active element scopes for primitive identity.
    pub(super) primitive_scope_stack: Vec<PrimitiveScopeState>,
    /// Explicit local-key stack for conditionally ordered custom drawing.
    pub(super) primitive_key_stack: Vec<PrimitiveKeyState>,
    /// Root-scope primitive ordinal for primitives outside an element id.
    pub(super) root_primitive_ordinal: u64,
    /// Slices recorded by [`RepaintBoundary`][rb]
    /// renders. Each entry is a non-overlapping span of the primitive
    /// stream owned by one boundary id with a cache-hit flag the damage
    /// tracker uses to skip per-primitive diffing of clean slices.
    /// Only outermost boundaries (those not nested inside another
    /// boundary's slice) record an annotation, so the slice list stays
    /// non-overlapping and the tail can be derived as the complement
    /// of the slice ranges.
    ///
    /// **Invariant — indices stay valid.** Entries here MUST have a
    /// `start..end` range that stays valid against `primitives` until
    /// the damage diff runs. A boundary emitted inside a
    /// group-recording helper (`with_blur`, `with_compositing_group`,
    /// `record_to_buffer`, ...) would produce a stale slice whose
    /// indices reference primitives that were drained into a wrapping
    /// primitive — the next frame's damage diff then panics on
    /// `&current[slice.start..slice.end]` — so the guard in
    /// [`with_repaint_boundary`][wrb] gates emission on
    /// [`can_record_boundary_slice`][ar]; that predicate is the single
    /// source of truth for the precondition. An open CLIP is the
    /// deliberate exception (audit C-020): `pop_clip`'s slice-aware
    /// drain preserves each recorded slice as its own clipped group and
    /// remaps its range, keeping the invariant. New drain helpers must
    /// either extend the predicate or preserve slices like `pop_clip`,
    /// AND add themselves to
    /// `tests::group_effects::HELPERS_THAT_DRAIN_PRIMITIVES`.
    ///
    /// [rb]: crate::composites::RepaintBoundary
    /// [wrb]: RenderContext::with_repaint_boundary
    /// [ar]: RenderContext::can_record_boundary_slice
    pub(super) boundary_slices: Vec<BoundarySlice>,
    /// Whether the current emission is happening inside another
    /// `with_repaint_boundary` call. Inner boundaries do not push their
    /// own slice annotation — the outer slice covers them.
    pub(super) inside_repaint_boundary: bool,
    /// Depth of nested group-recording scopes (`with_blur`,
    /// `with_compositing_group`, `with_vector_supersampling`,
    /// `with_shader_effect`, `with_drawing_group`, `with_mask`, plus the
    /// raw `record_to_buffer`). When `> 0`, any boundary slice recorded
    /// here would be invalidated by the enclosing scope's post-`f` drain,
    /// so `with_repaint_boundary` skips slice emission to keep slice
    /// indices guaranteed-stable for the renderer's boundary cache.
    pub(super) group_record_depth: u32,
    /// Per-`RepaintBoundary` layer tree leaves in submission order.
    /// Populated by [`submit_boundary_layer`] when a `RepaintBoundary`
    /// finishes emitting (cached or fresh) — only boundaries holding a
    /// [`BoundarySliceToken`] submit, so every entry corresponds to a
    /// recorded slice (boundaries suppressed by group-recording /
    /// nesting render inline with no layer; clipped boundaries record
    /// preserved slices and submit like root-level ones, audit C-020).
    /// Phase 3's `LayerTreeDiffer` consumes the assembled root via
    /// [`recorded_primitives`].
    pub(super) boundary_layers: Vec<Arc<Layer>>,
    /// Lazily-built `Option<Arc<Layer>>` returned by
    /// [`recorded_primitives`]. `None` once cleared; on the first
    /// `recorded_primitives` call after recording, this is initialized
    /// from `boundary_layers`. Held in a `OnceCell` because the
    /// public accessor is `&self`.
    pub(super) layer_tree_cache: OnceCell<Option<Arc<Layer>>>,
    /// Lazily-built retained display list for the current primitive stream.
    ///
    /// This is intentionally separate from [`recorded_primitives`]: existing
    /// render/damage callers keep using the primitive bridge with no display
    /// list allocation, while new retained paths can ask for the cached list
    /// explicitly. Test-only: `display_list` is its only reader.
    #[cfg(test)]
    pub(super) display_list_cache: OnceCell<DisplayList>,
    /// Pool of empty `Vec<Primitive>` buffers reusable as scratch storage
    /// for `pop_clip` and for the blur group a blurred outset shadow
    /// wraps its inner rect in (and any future emitter that builds a
    /// `GroupPrimitive` every frame).
    ///
    /// `pop_clip` pops a Vec off the pool (or allocates one when empty)
    /// to receive the drained range, then hands it to `GroupPrimitive`.
    /// When [`Self::clear`] runs at frame teardown it walks the emitted
    /// `Primitive::Group` subtree, takes each group's children Vec back
    /// with [`std::mem::take`], clears it, and pushes it onto this pool.
    /// After the first warm-up frame, steady-state `pop_clip` is
    /// zero-alloc — the dhat-heap regression target on the
    /// `chart_replay_spy_baseline` workload.
    pub(super) clip_scratch_pool: Vec<Vec<Primitive>>,
    /// Persistent work stack for `reclaim_group_scratch_buffers`'s
    /// iterative group traversal. Owned by the context so the per-frame
    /// `clear()` doesn't allocate a fresh stack every frame — the live
    /// alloc guard (audit E7) caught exactly that: one guaranteed
    /// allocation per `clear()` call defeated the scratch pool's
    /// zero-alloc steady state.
    pub(super) reclaim_work_stack: Vec<Vec<Primitive>>,
    /// Scratch id buffer for `pop_clip`'s slice-preserving drain (audit
    /// C-020, `drain_clip_preserving_slices`). Persistent for the same
    /// zero-alloc-steady-state reason as `clip_scratch_pool`; empty
    /// between calls, only its capacity survives.
    pub(super) slice_preserve_ids_scratch: Vec<PrimitiveId>,
    /// Scratch override buffer for `pop_clip`'s slice-preserving drain
    /// (audit C-020). Holds the drained range's sparse property-ref
    /// overrides (re-based to the range start) while the range is
    /// rebuilt; empty between calls.
    pub(super) slice_preserve_overrides_scratch: Vec<(usize, PropertyNodeRefs)>,
    /// Single-entry memo for the borrowed-`TextStyle` → `Arc<TextStyle>`
    /// conversion in the text emitters (`draw_text`,
    /// `draw_text_in_rect`). Repeat callers overwhelmingly pass the same
    /// style frame after frame (axis ticks, scrub labels, status text);
    /// the memo turns the per-call deep `TextStyle::clone` +
    /// `Arc::new` (two allocations, one of them a `font_family` String)
    /// into an equality check + refcount bump. Content-addressed, so it
    /// can never serve a stale style. Survives `clear()` deliberately —
    /// the steady state being optimized spans frames.
    pub(super) last_text_style: Option<Arc<TextStyle>>,
}

impl RenderContext {
    /// Number of frames between primitive-buffer shrink evaluations.
    /// Mirrors the renderer's scratch-shrink cadence so transient spikes don't
    /// cause immediate capacity reclaim.
    pub const SHRINK_WINDOW_FRAMES: u32 = 60;

    /// Maximum number of recycled `Vec<Primitive>` buffers kept in
    /// [`clip_scratch_pool`](Self::clip_scratch_pool) across a frame
    /// boundary. The pool is intended to amortize the steady-state cost
    /// of `pop_clip`; capping it stops a frame that opens an unusually
    /// deep clip stack from inflating the pool indefinitely. Buffers
    /// beyond the cap are dropped at reclaim time.
    pub const CLIP_SCRATCH_POOL_CAP: usize = 32;

    /// Create a new render context.
    #[inline]
    pub fn new() -> Self {
        Self::with_config(0, Viewport::INFINITE, 0)
    }

    /// Create a render context with pre-allocated capacity.
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_config(capacity, Viewport::INFINITE, capacity)
    }

    /// Create a render context with a specific viewport for culling.
    #[inline]
    pub fn with_viewport(viewport: Viewport) -> Self {
        Self::with_config(0, viewport, 0)
    }

    /// Shared constructor for the three public new-context entry points.
    ///
    /// Keeps the ~30-field init body in one place; the public constructors
    /// only encode their differing defaults (`capacity`, `viewport`,
    /// `floor_capacity`). Adding or renaming a field is a one-touch change.
    fn with_config(capacity: usize, viewport: Viewport, floor_capacity: usize) -> Self {
        Self {
            primitives: Vec::with_capacity(capacity),
            primitive_ids: Vec::with_capacity(capacity),
            primitive_property_ref_overrides: Vec::new(),
            clip_stack: Vec::new(),
            current_clip: None,
            viewport,
            cull_stats: CullStats::new(),
            transform_stack: Vec::with_capacity(16),
            current_transform: Transform2D::IDENTITY,
            property_trees: PropertyTreeSet::new(),
            property_ref_stack: Vec::new(),
            current_property_refs: PropertyNodeRefs::ROOT,
            environment: Environment::new(),
            environment_stack: Vec::with_capacity(8),
            animation_time: Instant::now(),
            primitive_highwater: 0,
            shrink_window_frames: Self::SHRINK_WINDOW_FRAMES,
            primitive_floor_capacity: floor_capacity,
            primitive_scope_stack: Vec::with_capacity(16),
            primitive_key_stack: Vec::with_capacity(4),
            root_primitive_ordinal: 0,
            boundary_slices: Vec::new(),
            inside_repaint_boundary: false,
            group_record_depth: 0,
            boundary_layers: Vec::new(),
            layer_tree_cache: OnceCell::new(),
            #[cfg(test)]
            display_list_cache: OnceCell::new(),
            clip_scratch_pool: Vec::new(),
            reclaim_work_stack: Vec::new(),
            slice_preserve_ids_scratch: Vec::new(),
            slice_preserve_overrides_scratch: Vec::new(),
            last_text_style: None,
        }
    }

    /// Frame timestamp used for animation sampling.
    #[inline]
    pub const fn animation_time(&self) -> Instant {
        self.animation_time
    }

    /// Set the frame timestamp used for animation sampling.
    #[inline]
    pub fn set_animation_time(&mut self, animation_time: Instant) {
        self.animation_time = animation_time;
    }

    /// Get the current clip region, if any.
    #[inline]
    pub fn current_clip(&self) -> Option<Rect> {
        self.current_clip
    }

    /// Get the current viewport.
    #[inline]
    pub fn viewport(&self) -> Viewport {
        self.viewport
    }

    /// Set the viewport for visibility culling.
    #[inline]
    pub fn set_viewport(&mut self, viewport: Viewport) {
        self.viewport = viewport;
    }

    /// Replace the render environment by cloning from `environment`.
    ///
    /// Uses [`Clone::clone_from`] so the existing `FxHashMap` backing
    /// buffer is reused; in steady state this is allocation-free, which is
    /// the Phase 3 Step 4 verification target (see
    /// `plans/i-need-you-to-functional-moon.md`).
    #[inline]
    pub fn set_environment(&mut self, environment: &Environment) {
        self.environment.clone_from(environment);
        self.environment_stack.clear();
    }

    /// Get the current render environment.
    #[inline]
    pub fn environment(&self) -> &Environment {
        &self.environment
    }

    /// Resolve the inherited [`AnimationPolicy`] for this subtree.
    ///
    /// Element-internal animations consult this to honor reduced-motion /
    /// disabled-animation settings. Defaults to [`AnimationPolicy::Normal`].
    #[inline]
    pub fn animation_policy(&self) -> AnimationPolicy {
        self.environment
            .get::<AnimationPolicy>()
            .copied()
            .unwrap_or_default()
    }

    /// Get a concrete app-owned theme from the render environment.
    #[inline]
    pub fn theme<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.environment.app_theme::<T>()
    }

    /// Get KUI built-in control theme defaults, if installed by the app.
    #[inline]
    pub fn control_theme(&self) -> Option<&Arc<dyn KuiControlTheme>> {
        self.environment.control_theme()
    }

    /// Run rendering with a scoped environment.
    pub fn with_environment<R>(
        &mut self,
        environment: Environment,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let previous = std::mem::replace(&mut self.environment, environment);
        self.environment_stack.push(previous);
        let result = f(self);
        if let Some(previous) = self.environment_stack.pop() {
            self.environment = previous;
        }
        result
    }

    /// Current number of collected primitives.
    #[inline]
    pub fn primitive_count(&self) -> usize {
        self.primitives.len()
    }

    /// Consume the context and return the primitives.
    #[inline]
    pub fn into_primitives(self) -> Vec<Primitive> {
        self.primitives
    }

    /// Get a reference to the primitives.
    #[inline]
    pub fn primitives(&self) -> &[Primitive] {
        &self.primitives
    }

    /// Get the stable primitive ids matching [`Self::primitives`].
    #[inline]
    pub fn primitive_ids(&self) -> &[PrimitiveId] {
        &self.primitive_ids
    }

    /// Get property refs matching [`Self::primitives`].
    #[inline]
    pub fn primitive_property_refs(&self) -> impl ExactSizeIterator<Item = PropertyNodeRefs> + '_ {
        (0..self.primitives.len()).map(|index| self.primitive_property_refs_at(index))
    }

    /// Property trees recorded so far this frame.
    #[inline]
    pub fn property_trees(&self) -> &PropertyTreeSet {
        &self.property_trees
    }

    /// Active property refs for newly emitted retained layers / display ops.
    #[inline]
    pub const fn current_property_refs(&self) -> PropertyNodeRefs {
        self.current_property_refs
    }

    /// Return the retained display list for the current primitive bridge stream.
    ///
    /// The existing renderer path remains the source of truth until the
    /// retained replay path is wired through the GPU backend; this accessor is
    /// lazy so current render/damage callers do not pay to build a display
    /// list unless they explicitly request one.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn display_list(&self) -> &DisplayList {
        self.display_list_cache
            .get_or_init(|| self.build_display_list())
    }

    /// Build an owned retained display list from the current primitive bridge
    /// stream.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn build_display_list(&self) -> DisplayList {
        let mut builder = super::display_list::DisplayListBuilder::with_capacity(self.len());
        let mut overrides = self.primitive_property_ref_overrides.iter().peekable();
        for (index, (primitive, id)) in self.primitives.iter().zip(&self.primitive_ids).enumerate()
        {
            let properties = if overrides.peek().is_some_and(|(i, _)| *i == index) {
                overrides.next().expect("peeked override must exist").1
            } else {
                PropertyNodeRefs::ROOT
            };
            builder.push(primitive.clone(), *id, properties);
        }

        builder.build()
    }

    #[inline]
    pub(super) fn record_primitive_property_refs(&mut self, index: usize) {
        if self.current_property_refs != PropertyNodeRefs::ROOT {
            self.primitive_property_ref_overrides
                .push((index, self.current_property_refs));
        }
    }

    #[inline]
    pub(super) fn drain_primitive_metadata_from(&mut self, start: usize) {
        // The windowed shrink policy sizes the primitive buffers off
        // `primitive_highwater`, but wrap-drain helpers (`pop_clip`,
        // `with_blur`, compositing groups) cut `primitives` back
        // mid-frame — the end-of-frame length recorded by `clear()` can
        // wildly under-report real usage (50 clipped rects collapse to 1
        // group). Record the pre-drain peak here, or the shrink window
        // shrinks a buffer that refills every frame and the next frame
        // pays the regrowth reallocs (caught by the live alloc guard,
        // audit E7). `primitive_ids` parallels `primitives` and has not
        // been drained yet at this point, so its length is the peak.
        self.primitive_highwater = self.primitive_highwater.max(self.primitive_ids.len());
        self.primitive_ids.drain(start..);
        self.primitive_property_ref_overrides
            .retain(|(index, _)| *index < start);
        #[cfg(test)]
        {
            self.display_list_cache = OnceCell::new();
        }
    }

    #[inline]
    fn primitive_property_refs_at(&self, index: usize) -> PropertyNodeRefs {
        self.primitive_property_ref_overrides
            .binary_search_by_key(&index, |(stored, _)| *stored)
            .map_or(PropertyNodeRefs::ROOT, |override_index| {
                self.primitive_property_ref_overrides[override_index].1
            })
    }

    /// Get the recorded primitive stream used by retained damage diffing.
    ///
    /// Lazily materializes the Phase 3 layer tree on the first call after
    /// each `clear`. The tree is `Some` when at least one
    /// `RepaintBoundary` submitted a layer this frame
    /// (via [`submit_boundary_layer`](Self::submit_boundary_layer));
    /// otherwise the renderer's damage path falls back to
    /// `PrimitiveDamageTracker`.
    pub fn recorded_primitives(&self) -> RecordedPrimitives<'_> {
        let layer_tree = self
            .layer_tree_cache
            .get_or_init(|| self.build_layer_tree())
            .as_ref();
        RecordedPrimitives::with_layer_tree(
            &self.primitives,
            &self.primitive_ids,
            &self.boundary_slices,
            layer_tree,
        )
    }

    /// Move the recorded stream into `snapshot`, taking the snapshot's
    /// spent buffers in exchange (audit C-017).
    ///
    /// The swap replaces the per-frame stream → snapshot deep clone: the
    /// snapshot leaves with the exact buffers the frame was recorded
    /// into (pointer-identical, zero allocation — `Group` children Vecs
    /// travel with it instead of being re-allocated per frame), and the
    /// context inherits the shell's spent buffers for the next
    /// recording. The next [`clear`](Self::clear) drops the shell's old
    /// elements on this thread and reclaims their `Group` children into
    /// [`clip_scratch_pool`](Self::clip_scratch_pool), so the C7
    /// zero-alloc steady state is preserved — the buffers now circulate
    /// through the mailbox shell pool instead of staying resident here.
    ///
    /// After the call the context's recorded state (stream, ids, slices,
    /// caches, property-ref overrides) is spent: it is safe to hold but
    /// unspecified until the next `clear()` + re-record. The stale
    /// metadata is dropped here so no reader can pair the swapped-in
    /// stream with the moved-out frame's annotations.
    pub fn take_recording_into(&mut self, snapshot: &mut super::FrameSnapshot) {
        let layer_root = self
            .layer_tree_cache
            .get_or_init(|| self.build_layer_tree())
            .clone();
        snapshot.reuse_taking_recording(
            &mut self.primitives,
            &mut self.primitive_ids,
            &mut self.boundary_slices,
            layer_root,
        );
        self.primitive_property_ref_overrides.clear();
        self.layer_tree_cache = OnceCell::new();
        #[cfg(test)]
        {
            self.display_list_cache = OnceCell::new();
        }
    }

    /// Boundary slices recorded so far in the current frame. Primarily
    /// useful for tests asserting the slice stream produced by a
    /// particular view.
    #[inline]
    pub fn boundary_slices(&self) -> &[BoundarySlice] {
        &self.boundary_slices
    }

    /// Layer leaves submitted by [`RepaintBoundary`][rb] renders so far,
    /// in submission order. Every entry was paired with its own recorded
    /// slice via a [`BoundarySliceToken`]; boundaries that recorded no
    /// slice (clipped / nested / empty) submit nothing here. Exposed for
    /// tests; production code consumes the assembled root via
    /// [`recorded_primitives`](Self::recorded_primitives).
    ///
    /// [rb]: crate::composites::RepaintBoundary
    #[inline]
    pub fn boundary_layers(&self) -> &[Arc<Layer>] {
        &self.boundary_layers
    }

    /// Submit a [`Layer`] for the slice identified by `token` — the
    /// token minted by the
    /// [`with_repaint_boundary_slice`](Self::with_repaint_boundary_slice)
    /// call that recorded the boundary's primitives (audit D4). Called
    /// from a `RepaintBoundary`'s render impl with either the cached
    /// layer (cache hit, `Arc::clone`d from frame N - 1) or a freshly
    /// built one (cache miss). Becomes a child of the root [`Layer`]
    /// returned by [`recorded_primitives`](Self::recorded_primitives).
    ///
    /// Boundaries whose recording produced NO token (clipped / nested /
    /// group-recorded / empty bodies) must not submit at all — their
    /// primitives render inline and the non-boundary tail diff owns
    /// their damage. Pairing through the token (instead of the previous
    /// `boundary_slices.last()` heuristic) makes a clipped boundary
    /// rendered after a root-level boundary a clean no-submission
    /// instead of a mismatched-id debug panic.
    pub fn submit_boundary_layer(&mut self, token: BoundarySliceToken, layer: Arc<Layer>) {
        debug_assert!(
            self.boundary_slices
                .get(token.index)
                .is_some_and(|slice| slice.boundary_id == layer.id),
            "submit_boundary_layer token must identify a slice owned by the \
             submitted layer's boundary (token from a different frame or a \
             different boundary's recording?)"
        );
        self.boundary_layers.push(layer);
    }

    /// Build the root `Arc<Layer>` from `boundary_layers`. Returns
    /// `None` when no boundaries submitted a layer this frame — in
    /// which case the layer-tree damage path is skipped and the legacy
    /// `PrimitiveDamageTracker` runs against the flat primitive stream.
    fn build_layer_tree(&self) -> Option<Arc<Layer>> {
        if self.boundary_layers.is_empty() {
            return None;
        }
        let root = Layer::container(LAYER_ROOT_ID, self.boundary_layers.clone());
        Some(root)
    }

    /// Get the number of primitives.
    #[inline]
    pub fn len(&self) -> usize {
        self.primitives.len()
    }

    /// Check if no primitives have been added.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.primitives.is_empty()
    }

    /// Most recent windowed high-water mark for primitive count.
    ///
    /// Useful for diagnostics and tests; production callers usually rely on
    /// `clear()`'s automatic capacity management instead.
    #[inline]
    pub fn primitive_highwater(&self) -> usize {
        self.primitive_highwater
    }

    /// Merge another context's primitives into this one.
    ///
    /// LIMITATION (audit J10c): the sub-context's property TREES are
    /// discarded — only its primitives and ids come across. Property-ref
    /// overrides recorded by the sub-context reference nodes in those
    /// dropped trees (a `sub_context` starts from a clone, and any node
    /// it appends never exists in `self`), so carrying the refs over
    /// would leave them dangling. They are reset to
    /// [`PropertyNodeRefs::ROOT`] (world space, unclipped) instead.
    /// `merge` has only test callers today; a production merge would
    /// need to graft the sub-context's property trees and remap the
    /// node ids in each override.
    pub fn merge(&mut self, other: RenderContext) {
        let primitive_offset = self.primitives.len();
        self.primitives.extend(other.primitives);
        self.primitive_ids.extend(other.primitive_ids);
        self.primitive_property_ref_overrides.extend(
            other
                .primitive_property_ref_overrides
                .into_iter()
                .map(|(index, _refs)| (index + primitive_offset, PropertyNodeRefs::ROOT)),
        );
        #[cfg(test)]
        {
            self.display_list_cache = OnceCell::new();
        }
    }

    /// Create a sub-context that will be merged back.
    #[inline]
    pub fn sub_context(&self) -> RenderContext {
        // Reset start indices for inherited clips since the sub-context
        // starts with an empty primitives vec.
        let clip_stack = self
            .clip_stack
            .iter()
            .map(|c| ClipRegion {
                rect: c.rect,
                start_index: 0,
            })
            .collect();
        RenderContext {
            primitives: Vec::new(),
            primitive_ids: Vec::new(),
            primitive_property_ref_overrides: Vec::new(),
            clip_stack,
            current_clip: self.current_clip,
            viewport: self.viewport,
            cull_stats: CullStats::new(),
            transform_stack: self.transform_stack.clone(),
            current_transform: self.current_transform,
            property_trees: self.property_trees.clone(),
            property_ref_stack: self.property_ref_stack.clone(),
            current_property_refs: self.current_property_refs,
            primitive_highwater: 0,
            shrink_window_frames: Self::SHRINK_WINDOW_FRAMES,
            primitive_floor_capacity: 0,
            environment: self.environment.clone(),
            environment_stack: self.environment_stack.clone(),
            animation_time: self.animation_time,
            primitive_scope_stack: self.primitive_scope_stack.clone(),
            primitive_key_stack: self.primitive_key_stack.clone(),
            root_primitive_ordinal: self.root_primitive_ordinal,
            boundary_slices: Vec::new(),
            inside_repaint_boundary: false,
            group_record_depth: 0,
            boundary_layers: Vec::new(),
            layer_tree_cache: OnceCell::new(),
            #[cfg(test)]
            display_list_cache: OnceCell::new(),
            clip_scratch_pool: Vec::new(),
            reclaim_work_stack: Vec::new(),
            slice_preserve_ids_scratch: Vec::new(),
            slice_preserve_overrides_scratch: Vec::new(),
            last_text_style: None,
        }
    }
}

impl Default for RenderContext {
    fn default() -> Self {
        Self::new()
    }
}

/// Helper struct for building complex shapes.
pub struct ShapeBuilder {
    primitives: Vec<Primitive>,
}

impl ShapeBuilder {
    /// Create a new shape builder.
    #[inline]
    pub fn new() -> Self {
        Self {
            primitives: Vec::new(),
        }
    }

    /// Push a primitive to the builder.
    #[inline]
    pub fn push(mut self, primitive: Primitive) -> Self {
        self.primitives.push(primitive);
        self
    }

    /// Add a filled rectangle (solid color or gradient via `Paint`).
    #[inline]
    pub fn fill_rect(self, rect: Rect, paint: impl Into<Paint>) -> Self {
        self.push(Primitive::filled_rect(rect, paint))
    }

    /// Add a filled circle.
    #[inline]
    pub fn fill_circle(self, center: Point, radius: f32, color: Color) -> Self {
        self.push(Primitive::filled_circle(center, radius, color))
    }

    /// Add a line.
    #[inline]
    pub fn line(self, start: Point, end: Point, stroke: Stroke) -> Self {
        self.push(Primitive::line(start, end, stroke))
    }

    /// Build as a group primitive.
    #[inline]
    pub fn build(self) -> Primitive {
        Primitive::group(self.primitives)
    }

    /// Build as a clipped group.
    #[inline]
    pub fn build_clipped(self, clip: Rect) -> Primitive {
        Primitive::clipped_group(self.primitives, clip)
    }

    /// Add all primitives to a render context.
    #[inline]
    pub fn emit(self, ctx: &mut RenderContext) {
        for prim in self.primitives {
            ctx.add(prim);
        }
    }
}

impl Default for ShapeBuilder {
    fn default() -> Self {
        Self::new()
    }
}
