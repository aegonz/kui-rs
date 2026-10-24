//! Retained primitive cache via [`RepaintBoundary`].
//!
//! Wrapping a view in `.repaint_boundary()` opts its subtree into a cached
//! primitive buffer that survives across frames. As long as the wrapped
//! subtree's `DirtyFlags::needs_paint` and `descendant_needs_paint` stay
//! clean, [`RepaintBoundaryElement::render`] writes the cached primitives
//! into the output stream without recursing into the child's `render()`.
//!
//! Mirrors Flutter's [`RepaintBoundary`][flutter-rb] widget. The chart
//! split (Phase 5) puts the static base (candles, axes, indicators) inside
//! a `RepaintBoundary` so pointer-move-driven crosshair updates only
//! re-emit the four crosshair primitives — the ~90-primitive base subtree
//! is replayed from cache.
//!
//! # Cache invariants
//!
//! - The cache stores the primitives emitted by the child on the previous
//!   render at the previous size. Re-emitted via [`RenderContext::add`] in
//!   the same scope so [`PrimitiveDamageTracker`][damage] sees the same
//!   `PrimitiveId`s and damage stays empty when the cache is reused.
//! - Size mismatch (window resize, layout-driven geometry change) drops the
//!   cache.
//! - Child rebuild (any descendant marks rebuild-dirty) drops the cache via
//!   the boundary's own `dirty_flags.any_rebuild_dirty()` check.
//! - `mark_paint()` on the boundary or any descendant drops the cache via
//!   `dirty_flags.any_paint_dirty()`.
//! - A capture made under an effective clip is reusable only while the
//!   current clip is contained by that capture-time clip. Growing or removing
//!   the clip re-captures primitives that may have been culled originally.
//! - A capture is made with no viewport: it holds the children that lie
//!   outside the window too. The window is no part of what keeps a capture
//!   valid, so a capture cut to it would lack them when a translation or a
//!   larger window brings them into view.
//! - A capture is reusable only while the ancestor transform is the one it
//!   was made under, or a pure translation away from it (and then only at
//!   the root level, where the slice can carry the translation). A changed
//!   scale or rotation captures again.
//! - Every capture takes a new [`BoundaryCaptureId`], and every slice
//!   emitted from it carries that id. The renderer does not render every
//!   recorded frame, so the id, not `cache_hit`, is what tells it whether
//!   the geometry it retained for the boundary is still the boundary's.
//!
//! [flutter-rb]: https://api.flutter.dev/flutter/widgets/RepaintBoundary-class.html
//! [damage]: crate::damage::PrimitiveDamageTracker

use std::cell::RefCell;
use std::sync::Arc;

use crate::component::{
    AnyView, BuildContext, DirtyFlags, Element, ElementNode, EventContext, EventHandler,
    EventOutcome, InputEvent, LayoutCtx, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, EdgeInsets, Point, Rect, Size, Transform2D, Viewport};
use crate::reconciler::Reconciler;
use crate::render::layer::Layer;
use crate::render::{BoundaryCaptureId, Primitive, PrimitiveId, PropertyNodeRefs, RenderContext};

/// View wrapper that caches the wrapped subtree's primitive output.
///
/// Created via [`.repaint_boundary()`][crate::component::ViewModifiers::repaint_boundary].
/// Identity-only; no per-instance state beyond the child view.
#[derive(Debug, Clone)]
pub struct RepaintBoundary<Content> {
    content: Content,
}

impl<Content: View> RepaintBoundary<Content> {
    /// Wrap `content` in a repaint boundary.
    #[inline]
    pub const fn new(content: Content) -> Self {
        Self { content }
    }
}

impl<Content: View> View for RepaintBoundary<Content> {
    type Element = RepaintBoundaryElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        RepaintBoundaryElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::needs_rebuild(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): the boundary adds no
    /// topology of its own — the child's outcome passes through (any
    /// change still busts the primitive cache below).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        element.dirty.clear_rebuild();
        // The boundary's `DirtyFlags::needs_rebuild()` initial state
        // (set in `build`) also flips `needs_paint = true`. The cache
        // invariant in `cache_is_valid` checks `any_paint_dirty()`, so
        // without clearing it here the cache could never go "clean"
        // and every render would take the cache-miss path. Paint
        // semantics for the boundary are owned by the cache itself:
        // `invalidate_cache` is the authoritative invalidation signal
        // (called from `on_event` and from the size/rebuild paths
        // below), so the framework's `needs_paint` bit is redundant for
        // this element.
        element.dirty.clear_paint();
        // Theme, environment, scale and size-class changes can affect render
        // output even when all authored view values compare equal.
        if ctx.full_tree_description_forced() {
            element.invalidate_cache();
        }
        let bounds = element.child_bounds[0];
        let (child_outcome, matched) =
            Reconciler::reconcile_any_with_outcome(&self.content, element.child.as_mut(), ctx);
        if matched {
            // Any rebuild churn under us is conservatively a cache-busting
            // event — geometry / primitives may have moved even if the
            // primitives that *do* render look identical. Force a refill.
            if child_outcome.any_change() {
                element.invalidate_cache();
            }
            return child_outcome;
        }

        // Reached when a type-erased parent (a boxed view, a Vec of boxed
        // views) hands this element a boundary around another `Content`
        // type: every boundary shares one element type. The wholesale drop
        // below skips deep teardown (audit A5 semantics); proper routing
        // through `unmount_tree_with_cleanup` is deferred to H9.
        let old = std::mem::replace(
            &mut element.child,
            Reconciler::build_settled(&self.content, ctx),
        );
        let _ = old;
        let _ = bounds;
        element.invalidate_cache();
        crate::component::RebuildOutcome::StructureChanged
    }
}

/// Element produced by [`RepaintBoundary`].
///
/// Holds the cached primitive buffer in a `RefCell` so `render(&self, ...)`
/// can mutate it without forcing a trait-wide `&mut self` change.
pub struct RepaintBoundaryElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Vec<Rect>,
    dirty: DirtyFlags,
    cache: RefCell<RepaintCache>,
    /// Most-recently-used first. A Frame measures loose then tight; a flexible
    /// stack can use four proposals in one pass. Layout results must never be
    /// compared with the render size (an ancestor may stretch the latter).
    layout_memo: [Option<LayoutMemoEntry>; LAYOUT_MEMO_CAPACITY],
}

/// Proposals a boundary remembers, and so the most distinct proposals one
/// layout pass may hand it while it still keeps its capture across a full
/// relayout. Each level of flexible stack around a stretching frame
/// multiplies the proposals that reach a boundary inside: one level hands it
/// four per pass, two levels six, three levels nine. Ten keeps the capture
/// of a boundary nested three deep, which covers a dashboard of nested
/// splits. A boundary that sees more than this captures again on every full
/// relayout, which is safe. A scan is at most this many compares of a few
/// floats, and nothing is allocated.
const LAYOUT_MEMO_CAPACITY: usize = 10;

// `RepaintCache::captured_layout_slot` names a memo slot in one byte.
const _: () = assert!(LAYOUT_MEMO_CAPACITY <= u8::MAX as usize);

#[derive(Clone, Copy)]
struct LayoutMemoEntry {
    constraints: BoxConstraints,
    safe_area_insets: EdgeInsets,
    size: Size,
}

#[derive(Default)]
struct RepaintCache {
    primitives: Vec<Primitive>,
    /// The identity of the capture `primitives` holds: taken when they were
    /// captured, and put on every slice emitted from them, so that a
    /// consumer can tell this capture from the one before it (see
    /// [`BoundaryCaptureId`]). `None` while no capture may be replayed, even
    /// if an event-invalidated payload still awaits retirement.
    capture_id: Option<BoundaryCaptureId>,
    /// Size the cache was produced at. A re-render at a different size
    /// invalidates the cache because primitives positioned against the
    /// boundary's bounds would no longer fit.
    cached_size: Option<Size>,
    /// Memo slot whose descendant geometry this capture contains. The slot
    /// follows its entry on MRU moves; eviction always invalidates the capture.
    /// A known entry alone is insufficient: returning from B to A must not
    /// replay B's geometry. Sharing the memo key avoids another float compare.
    captured_layout_slot: Option<u8>,
    layout_changed_since_capture: bool,
    /// Outer (parent) transform that was active at capture time.
    /// On replay, we compute `delta = current.then(&captured.inverse()?)`
    /// and apply it to each cached primitive so the boundary renders at
    /// the *current* world position even when its parent's transform has
    /// changed since capture. See ADR-003 Phase 3.
    captured_transform: Transform2D,
    /// Phase 3 layer-tree leaf for this boundary, retained across
    /// frames so cache-hit replays return `Arc::clone(&layer)` and the
    /// `LayerTreeDiffer` can short-circuit via `Arc::ptr_eq`. Replaced together
    /// with the primitive payload and metadata. The capture id gates replay
    /// of this whole snapshot, including when an event revokes it lazily.
    layer: Option<Arc<Layer>>,
    /// Effective world-space clip active when `primitives` were captured.
    /// Captures made under a clip may have culled primitives outside it,
    /// so they are reusable only under an equal or narrower clip. A
    /// clip-free capture is complete and is therefore valid under any
    /// later clip.
    captured_clip: Option<Rect>,
}

impl RepaintBoundaryElement {
    /// A boundary around `child` with an empty cache, for tests outside
    /// this module that drive `render` by hand (the renderer's end-to-end
    /// boundary tests).
    #[cfg(test)]
    pub(crate) fn for_test(child: ElementNode) -> Self {
        Self {
            id: ElementId::new(),
            child,
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        }
    }

    /// Revoke replay permission and nothing else. Event dispatch and a forced
    /// full-tree pass call this on every boundary they reach, so neither walks
    /// and drops the retained primitives: the old payload is retired on the
    /// next capture (or unmount). Repeated revocations retain at most one old
    /// capture, and layout never restores a revoked id.
    fn invalidate_capture(&self) {
        self.cache.borrow_mut().capture_id = None;
    }

    /// [`Self::invalidate_capture`] for a type-erased element: revokes the
    /// capture when `element` is a repaint boundary and does nothing for any
    /// other element. A walk that must revoke nested captures calls this on
    /// every element it passes, because revoking only the nearest boundary
    /// would leave the replay of the one around it stale.
    #[inline]
    pub(crate) fn revoke_capture_of(element: &dyn crate::component::AnyElement) {
        if let Some(boundary) = element.as_any().downcast_ref::<Self>() {
            boundary.invalidate_capture();
        }
    }

    fn invalidate_cache(&self) {
        let mut cache = self.cache.borrow_mut();
        cache.primitives.clear();
        cache.capture_id = None;
        cache.cached_size = None;
        cache.captured_layout_slot = None;
        cache.layout_changed_since_capture = false;
        cache.captured_transform = Transform2D::IDENTITY;
        cache.layer = None;
        cache.captured_clip = None;
    }

    /// Whether the cache currently holds a valid replay for `size` and
    /// `current_clip`, and the boundary subtree has nothing paint-dirty.
    fn cache_is_valid(&self, size: Size, current_clip: Option<Rect>) -> bool {
        let cache = self.cache.borrow();
        // An event can revoke the id while retaining the old payload until
        // recapture. Only a present id permits replay of those primitives.
        let size_matches = cache.cached_size == Some(size) && cache.capture_id.is_some();
        let paint_clean = !self.dirty.any_paint_dirty();
        let rebuild_clean = !self.dirty.any_rebuild_dirty();
        let clip_covered = match (cache.captured_clip, current_clip) {
            // A clip-free capture contains the complete primitive stream.
            (None, _) => true,
            // A clipped capture cannot safely replay with clipping removed.
            (Some(_), None) => false,
            // Shrinking the effective clip is safe; growing it may reveal
            // primitives that capture-time culling omitted.
            (Some(captured), Some(current)) => captured.contains_rect(&current),
        };
        size_matches
            && !cache.layout_changed_since_capture
            && paint_clean
            && rebuild_clean
            && clip_covered
    }
}

#[cfg(feature = "incremental-oracle")]
impl RepaintBoundaryElement {
    /// Debug recompute of a replay (A5): record the child again, with every
    /// cache bypassed, the way the capture was recorded (no viewport, under
    /// the clip the capture was taken under), and panic unless it matches
    /// the capture moved by the replay's delta, primitive for primitive,
    /// coordinates within `COORDINATE_TOLERANCE`.
    ///
    /// A replay under a narrower clip than the capture's is allowed: the
    /// enclosing clip group cuts it when it draws. Recording the fresh
    /// capture under the captured clip checks those replays too; the frame
    /// comparison checks what such a replay shows
    /// (`incremental_oracle::visible_primitive`).
    #[cold]
    fn recompute_replay(
        &self,
        ctx: &mut RenderContext,
        size: Size,
        cache: &RepaintCache,
        delta: Option<Transform2D>,
    ) {
        use crate::incremental_oracle::{
            COORDINATE_TOLERANCE, canonical_debug, debug_text_matches,
        };

        let current_clip = ctx.current_clip();
        let clipped = cache.captured_clip != current_clip;
        // The fresh capture is recorded as the cached one was: under the
        // clip it was captured under (a replay may run under a narrower
        // one, which the enclosing clip group applies when it draws), with
        // an infinite viewport so nothing is culled by the window.
        let window = ctx.viewport();
        ctx.set_viewport(Viewport::INFINITE);
        let fresh = {
            let _bypass = crate::incremental_oracle::BypassScope::enter();
            ctx.with_oracle_clip(cache.captured_clip, |ctx| {
                ctx.record_to_buffer(|inner| self.child.render(inner, size))
            })
        };
        ctx.set_viewport(window);
        crate::incremental_oracle::count_checked_boundary_replay(delta.is_some(), clipped);
        let replayed = cache
            .primitives
            .iter()
            .map(|primitive| match &delta {
                Some(delta) => primitive.pre_transformed(delta),
                None => primitive.clone(),
            })
            .collect::<Vec<_>>();
        let replayed_text: Vec<String> = replayed.iter().map(canonical_debug).collect();
        let fresh_text: Vec<String> = fresh.iter().map(canonical_debug).collect();
        let same = |a: &str, b: &str| a == b || debug_text_matches(a, b, COORDINATE_TOLERANCE);
        let problem: Option<usize> =
            (0..replayed_text.len().max(fresh_text.len())).find(|&index| {
                match (replayed_text.get(index), fresh_text.get(index)) {
                    (Some(a), Some(b)) => !same(a, b),
                    _ => true,
                }
            });
        if let Some(index) = problem {
            panic!(
                "incremental-oracle: stale repaint-boundary replay on {:?} at {size:?} \
                 (clip {current_clip:?}, captured under {:?}, delta {delta:?}): the capture \
                 holds {} primitives, a fresh record {}; first difference at index \
                 {index}:\n  replayed: {:?}\n  fresh:    {:?}",
                self.id,
                cache.captured_clip,
                replayed.len(),
                fresh.len(),
                replayed_text.get(index),
                fresh_text.get(index),
            );
        }
    }
}

impl Element for RepaintBoundaryElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let new_size = constraints.constrain(ctx.layout_child(&mut self.child, constraints, true));
        self.child_bounds[0] = Rect::new(Point::ZERO, new_size);

        let safe_area_insets = ctx.safe_area_insets();
        let found = self.layout_memo.iter().position(|entry| {
            entry.is_some_and(|entry| {
                entry.constraints == constraints && entry.safe_area_insets == safe_area_insets
            })
        });
        // Unknown proposals also invalidate: descendants can reflow while the
        // boundary's own size stays fixed. Insets are part of that proposal.
        let unchanged = found.is_some_and(|index| {
            self.layout_memo[index].is_some_and(|entry| entry.size == new_size)
        });
        if !unchanged {
            self.invalidate_cache();
        }
        // Do not invalidate merely for a known intermediate measure proposal:
        // Frame/stack can return to the capture's final proposal later in this
        // pass. The final call determines whether that capture can be replayed.
        let cache = self.cache.get_mut();
        cache.layout_changed_since_capture =
            cache.captured_layout_slot != found.map(|index| index as u8);
        let index = found.unwrap_or(self.layout_memo.len() - 1);
        if let Some(slot) = &mut cache.captured_layout_slot {
            if usize::from(*slot) == index {
                *slot = 0;
            } else if usize::from(*slot) < index {
                *slot += 1;
            }
        }
        self.layout_memo.copy_within(..index, 1);
        self.layout_memo[0] = Some(LayoutMemoEntry {
            constraints,
            safe_area_insets,
            size: new_size,
        });
        new_size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        // The oracle's fresh frame never replays a capture (A5).
        #[cfg(feature = "incremental-oracle")]
        let replay = !crate::incremental_oracle::bypass_caches()
            && self.cache_is_valid(size, ctx.current_clip());
        #[cfg(not(feature = "incremental-oracle"))]
        let replay = self.cache_is_valid(size, ctx.current_clip());
        if replay {
            // Replay path: emit cached primitives into the active context.
            // Because the boundary's element scope is identical to the
            // capture scope, the damage tracker assigns identical
            // PrimitiveIds and produces zero damage. The
            // `with_repaint_boundary(cache_hit = true)` annotation lets
            // the damage tracker skip the per-primitive diff for this
            // slice entirely.
            //
            // The cached primitives carry the *captured-frame* outer
            // transform baked into their per-primitive transform field
            // (Rect) or bounds (other types), and a replay emits them
            // unchanged: that is what `cache_hit = true` promises. If
            // the outer transform has drifted from the captured one by a
            // pure translation, the slice carries the drift as
            // `replay_delta = current * inverse(captured)` and the
            // renderer draws the same bytes that far away. Any other
            // drift (an animated scale or rotation) cannot be expressed
            // that way and is captured again (PF-1 route (d)).
            //
            // The cached `Arc<Layer>` is resubmitted verbatim ONLY when
            // the resolved ancestor properties still match its snapshot
            // (the differ's `Arc::ptr_eq` fast path — promotion depends
            // on it). When they drifted, layer-tree damage is the ONLY
            // damage source on boundary-bearing frames (audit D1), so a
            // verbatim resubmission would zero out drift damage and
            // freeze the boundary at its captured position. Audit D2:
            // refresh the layer with the current frame's resolved
            // properties (sharing the content Arcs) so the differ takes
            // its property-only path and damages prev ∪ curr bounds.
            //
            // Singular transforms (det ≈ 0) are rare and get a
            // defensive cache miss — falling back to a fresh capture
            // is always correct. A singular CAPTURED transform fails
            // the delta inversion below. A singular cached-LAYER
            // snapshot would fail the property refresh remap; that arm
            // is kept for `Layer::with_properties`' contract, although
            // no drift reaches it any more (see there). Both re-enter
            // `render` before any primitive is emitted.
            let current = ctx.current_transform();
            let cache = self.cache.borrow();
            let captured = cache.captured_transform;
            // audit C-020: under an open clip (ScrollView / VirtualGrid
            // content), a drifted outer transform degrades to a cache
            // miss instead of a delta replay. The capture was
            // clip-culled at record time (`RenderContext::add` drops
            // primitives fully outside the effective clip), so a delta
            // replay could never resurrect content that scrolled INTO
            // view since capture — and the GPU's translate-delta
            // uniform path is only wired for root-level slices.
            // audit C-066: the same degrade applies wherever the slice
            // CANNOT be recorded at all — inside a group-record scope
            // (blur / compositing-effect scratch) or nested in another
            // boundary's slice closure. The translate-only hit arm
            // below encodes the drift exclusively in the slice's
            // `replay_delta`; with the slice suppressed the annotation
            // is dropped and the unchanged clones replay frozen at the
            // captured position.
            // Re-capturing under the current transform is always
            // correct; steady frames between scrolls (the common case)
            // still take the full hit path below, which is where the
            // damage-skip / geometry-replay / raster-promotion wins
            // live.
            if current != captured
                && (ctx.current_clip().is_some() || !ctx.boundary_slice_would_record())
            {
                drop(cache);
                self.invalidate_cache();
                return self.render(ctx, size);
            }
            // PF-1 route (d): only a pure translation is replayed. A
            // drift with a scale or a rotation in it used to re-emit
            // every primitive composed with the delta under
            // `cache_hit = true`: bytes that differ from the capture,
            // under the flag that promises they do not. The renderer
            // replayed the geometry it had retained at the captured
            // transform, so the boundary stayed frozen at its captured
            // scale while its frame was rendered and damaged. Capture
            // again instead: the renderer gets a `cache_hit = false`
            // slice of a new capture, and the child's primitives are
            // recorded under the current transform, with nothing to
            // compose. A captured transform that cannot be inverted has
            // no delta at all and takes the same way out.
            let delta = if current == captured {
                None
            } else {
                match captured.inverse().map(|inverse| current.then(&inverse)) {
                    Some(delta) if delta.is_translate_only() => Some(delta),
                    _ => {
                        drop(cache);
                        self.invalidate_cache();
                        // Re-enter render() to take the cache-miss path
                        // with a fresh capture under the current transform.
                        return self.render(ctx, size);
                    }
                }
            };

            // Audit D2: refresh the cached layer's property snapshot
            // BEFORE emitting the slice, so a failed refresh can still
            // take the clean cache-miss path above. The bool marks a
            // rebuilt layer that must be stored back after emission.
            let refreshed_layer: Option<(Arc<Layer>, bool)> = match cache.layer.clone() {
                None => None,
                Some(layer) => {
                    let property_refs = ctx.current_property_refs();
                    let properties = crate::render::LayerProperties::resolve(
                        property_refs,
                        ctx.property_trees(),
                    );
                    if properties == layer.properties {
                        // Truly stable: same Arc as last frame, so the
                        // differ's `Arc::ptr_eq` fast path fires and the
                        // stable-frames promotion counter keeps climbing.
                        Some((layer, false))
                    } else if let Some(rebuilt) = layer.with_properties(property_refs, properties) {
                        // Rebuilt with the current frame's resolved
                        // properties (sharing the content Arcs) so the
                        // differ takes its property-only path and damages
                        // prev ∪ curr bounds. Stored back after emission
                        // so a boundary parked at a drifted-but-now-steady
                        // position resubmits the SAME Arc next frame
                        // instead of reallocating every frame.
                        // `cache.captured_transform` / `cache.primitives`
                        // intentionally stay at their capture-frame
                        // values — they describe the primitive bytes,
                        // while the layer tracks the current resolved
                        // properties; the paint_bounds remap in
                        // `with_properties` chains correctly from
                        // whichever snapshot the layer holds.
                        Some((rebuilt, true))
                    } else {
                        // Singular OLD snapshot on the cached layer:
                        // the paint_bounds remap is impossible, so honor
                        // `Layer::with_properties`' contract: treat the
                        // frame as a cache miss and re-capture under the
                        // current state.
                        //
                        // The remap needs the old snapshot's inverse only
                        // when the world transform changed. Before PF-1
                        // route (d) an ancestor scale animating THROUGH
                        // det == 0 got here: its hit at zero stored a
                        // singular snapshot back. A hit now moves by a
                        // pure translation from an invertible capture at
                        // most, so every snapshot a hit stores back is
                        // invertible, and a capture under a singular
                        // transform is only hit at that same transform.
                        // Nothing in this function reaches the arm; it
                        // stays as the safe answer to `None`.
                        drop(cache);
                        self.invalidate_cache();
                        return self.render(ctx, size);
                    }
                }
            };

            // Wave 1 Phase 6: push the cached primitives unchanged into
            // the slice. A translate-only drift rides on the slice as
            // `replay_delta`, which the renderer applies on every path
            // that draws the slice.
            //
            // The slice replays the capture in the cache, so it carries
            // that capture's id: the renderer keeps its retained geometry
            // only while the ids agree (PF-1).
            let Some(capture_id) = cache.capture_id else {
                // `cache_is_valid` requires an id, so this is unreachable;
                // a fresh capture is the safe answer all the same.
                drop(cache);
                self.invalidate_cache();
                return self.render(ctx, size);
            };
            // A5: the oracle moves a whole moved slice by its delta, clip
            // groups included, as the renderer does (PF-8). That is right
            // only for a root-level slice; under an open clip the slice
            // would be wrapped in a clip group of the replay's clip, which
            // must not move. The audit C-020 branch above captures again
            // instead, so this holds. Pin it whenever the feature is
            // compiled in (every kui-test run, and every workspace test
            // build through feature unification), so lifting C-020 fails at
            // the replay with this message instead of as an oracle mismatch.
            #[cfg(feature = "incremental-oracle")]
            assert!(
                delta.is_none() || ctx.current_clip().is_none(),
                "incremental-oracle: {:?} replays with the delta {delta:?} under the clip {:?}; \
                 the A5 oracle (and the renderer's PF-8 slice handling) assume a moved slice is \
                 root-level (audit C-020)",
                self.id,
                ctx.current_clip(),
            );
            #[cfg(feature = "incremental-oracle")]
            if crate::incremental_oracle::recompute_on_hit() {
                self.recompute_replay(ctx, size, &cache, delta);
            }
            let ((), token) =
                ctx.with_repaint_boundary_slice(self.id, capture_id, true, delta, |inner| {
                    for p in &cache.primitives {
                        inner.add(p.clone());
                    }
                });
            drop(cache);
            if let Some((layer, store_back)) = refreshed_layer {
                if store_back {
                    self.cache.borrow_mut().layer = Some(Arc::clone(&layer));
                }
                // Audit D4: submit the layer ONLY when this boundary's
                // recording produced a slice token. Inside a
                // group-recording helper / outer boundary the slice is
                // suppressed — the replayed primitives render inline and
                // the non-boundary tail diff owns their damage (D1), so
                // a layer submission would have nothing to pair with.
                // Inside a bare clip the slice IS recorded (audit
                // C-020) and the layer must be submitted with it: the
                // tail diff excludes every slice range, so the layer
                // differ is the only damage source for this content.
                if let Some(token) = token {
                    ctx.submit_boundary_layer(token, layer);
                }
            }
            return;
        }

        // Cache-miss path: capture the child's primitives via
        // `record_to_buffer`, replay into the active context, and store
        // the captured Vec for the next frame. `record_to_buffer`
        // emits nothing into the active context, so the slice
        // annotation wraps the re-emit step only.
        let captured_transform = ctx.current_transform();
        let captured_clip = ctx.current_clip();
        // PF-17, the viewport sibling: the capture is made with no
        // viewport. The recorder's viewport is the window, and a
        // container skips a child that lies outside it
        // (`Element::render_culled` -> `RenderContext::should_render`).
        // Nothing about the window is part of `cache_is_valid`, and it
        // need not be as long as the capture is whole: a hit replays the
        // capture wherever a translation has taken the boundary and
        // whatever size the window has by then. Cut to the window, the
        // capture lacked the children that were outside it, and a clean
        // boundary that slid into view (a drawer, a toast), or that the
        // window grew over, was drawn without them until it happened to
        // repaint.
        //
        // The open clip still culls inside the capture, which is what
        // `captured_clip` is kept for. The cost is that a boundary with no
        // ancestor clip records what the window does not show of it, once
        // per capture. Capturing again whenever the visible part changes
        // would cost the child's render on every frame of such a move,
        // which is the work a boundary exists to avoid.
        let window = ctx.viewport();
        ctx.set_viewport(Viewport::INFINITE);
        let captured = ctx.record_to_buffer(|inner| {
            self.child.render(inner, size);
        });
        ctx.set_viewport(window);
        let capture_id = BoundaryCaptureId::next();
        let ((), token) =
            ctx.with_repaint_boundary_slice(self.id, capture_id, false, None, |inner| {
                for p in &captured {
                    inner.add(p.clone());
                }
            });
        let property_refs = ctx.current_property_refs();
        let properties =
            crate::render::LayerProperties::resolve(property_refs, ctx.property_trees());
        let layer = build_picture_layer(
            self.id,
            &captured,
            property_refs,
            properties,
            ctx.environment().get::<crate::text::TextMeasurer>(),
            // audit C-020: a boundary captured under an open clip only
            // ever paints inside it — clamping paint_bounds keeps the
            // layer differ's damage inside the scroll viewport.
            captured_clip,
        );
        // D4: no token → no slice → plain inline rendering (the layer is
        // still cached: a later root-level frame can submit it, with the
        // D2 property refresh keeping its snapshot current).
        if let Some(token) = token {
            ctx.submit_boundary_layer(token, Arc::clone(&layer));
        }
        let mut cache = self.cache.borrow_mut();
        cache.primitives = captured;
        cache.capture_id = Some(capture_id);
        cache.cached_size = Some(size);
        cache.captured_layout_slot = self.layout_memo[0].map(|_| 0);
        cache.layout_changed_since_capture = false;
        cache.captured_transform = captured_transform;
        cache.layer = Some(layer);
        cache.captured_clip = captured_clip;
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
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

    fn element_id(&self) -> ElementId {
        self.id
    }
}

/// Half-extent of the conservative paint_bounds fallback for VISIBLE
/// text that cannot be measured at capture time (no [`TextMeasurer`] in
/// the render environment, or a degenerate measure). The flat damage
/// path escalates the same situation to
/// [`FullDamageReason::TextChanged`][fdr] full-viewport damage;
/// `paint_bounds` has no viewport to reference, so an
/// effectively-unbounded rect stands in — the differ damages
/// `paint_bounds` on change and `DamageRegion::normalize_for_viewport`
/// clamps it to the viewport, degrading to full damage rather than
/// risking a stale label. Finite (not `f32::MAX`) so downstream rect
/// arithmetic (`union`, `width`) stays overflow- and NaN-free.
///
/// [fdr]: crate::damage::FullDamageReason::TextChanged
const UNMEASURED_TEXT_FALLBACK_HALF_EXTENT: f32 = 1.0e9;

/// World-space damage-relevant bounds for one captured primitive, for
/// the boundary layer's `paint_bounds` fold (audit D3).
///
/// [`Primitive::bounds`] returns `None` for `Text` (measuring needs a
/// runtime [`TextMeasurer`]) and `Group` AABBs skip text children the
/// same way — so a text-only boundary (price readout) folded to
/// `Rect::ZERO`, the differ's `push_damage` dropped the zero rect, and
/// label changes produced zero damage. This helper reuses the damage
/// tracker's text geometry ([`crate::damage::text_damage_bounds`]:
/// shape-cache measure → world visual bounds → scaled line-box outset)
/// so layer damage and flat damage agree on text extents, recurses
/// into groups text-aware (clip intersection + effect outset mirroring
/// `GroupPrimitive::compute_aabb`), and falls back to an
/// effectively-unbounded rect for visible-but-unmeasurable text.
///
/// Returns `None` only for primitives that cannot paint (empty or
/// transparent text, invisible shapes, fully clipped groups).
fn picture_primitive_bounds(
    primitive: &Primitive,
    text_measurer: Option<&crate::text::TextMeasurer>,
) -> Option<Rect> {
    match primitive {
        Primitive::Text(text) => {
            if text.is_empty() || text.style.color.is_transparent() {
                return None;
            }
            crate::damage::text_damage_bounds(text, text_measurer).or_else(|| {
                let center = text.world_position();
                Some(Rect::from_xywh(
                    center.x - UNMEASURED_TEXT_FALLBACK_HALF_EXTENT,
                    center.y - UNMEASURED_TEXT_FALLBACK_HALF_EXTENT,
                    2.0 * UNMEASURED_TEXT_FALLBACK_HALF_EXTENT,
                    2.0 * UNMEASURED_TEXT_FALLBACK_HALF_EXTENT,
                ))
            })
        }
        Primitive::Group(group) => {
            let mut union: Option<Rect> = None;
            for child in &group.primitives {
                if let Some(bounds) = picture_primitive_bounds(child, text_measurer) {
                    union = Some(match union {
                        Some(existing) => existing.union(&bounds),
                        None => bounds,
                    });
                }
            }
            let mut bounds = union?;
            if let Some(clip) = group.clip {
                bounds = bounds.intersection(&clip)?;
            }
            Some(match &group.effect {
                Some(effect) => bounds.outset(crate::layout::EdgeInsets::all(effect.padding())),
                None => bounds,
            })
        }
        other => other.bounds(),
    }
}

/// Whether `primitive` carries visible text (non-empty content with a
/// non-transparent color), recursing into groups. Used only by the
/// `build_picture_layer` debug tripwire: visible text must never fold
/// into degenerate paint_bounds (audit D3), so its presence makes a
/// ZERO fold assert-worthy even when the reported bounds are
/// degenerate.
fn contains_visible_text(primitive: &Primitive) -> bool {
    match primitive {
        Primitive::Text(text) => !text.is_empty() && !text.style.color.is_transparent(),
        Primitive::Group(group) => group.primitives.iter().any(contains_visible_text),
        _ => false,
    }
}

/// Build a `Layer::Picture` leaf from the just-captured primitives of
/// a `RepaintBoundary` cache-miss render.
///
/// The synthesized `PrimitiveId`s are scoped to the boundary's element
/// id with a per-primitive ordinal. They are NOT compared by
/// `LayerTreeDiffer` (the differ uses `Arc::ptr_eq` on the Picture's
/// `primitives` and `ids` Arcs), but they make the Picture's metadata
/// usable for any downstream consumer that wants stable identities.
///
/// `paint_bounds` folds [`picture_primitive_bounds`] (text-aware, audit
/// D3) — a boundary with any paintable content must never produce
/// `Rect::ZERO` bounds, because the differ drops zero-sized damage
/// rects and the boundary's changes would become invisible to the
/// layer-tree damage path.
fn build_picture_layer(
    boundary_id: ElementId,
    primitives: &[Primitive],
    property_refs: PropertyNodeRefs,
    properties: crate::render::LayerProperties,
    text_measurer: Option<&crate::text::TextMeasurer>,
    world_clip: Option<Rect>,
) -> Arc<Layer> {
    let primitives_arc: Arc<[Primitive]> = Arc::from(primitives.to_vec().into_boxed_slice());
    let ids_arc: Arc<[PrimitiveId]> = Arc::from(
        (0..primitives.len())
            .map(|i| PrimitiveId::element(boundary_id, i as u64))
            .collect::<Box<[_]>>(),
    );
    let folded_bounds = primitives
        .iter()
        .filter_map(|primitive| picture_primitive_bounds(primitive, text_measurer))
        .reduce(|acc, b| acc.union(&b))
        .unwrap_or(Rect::ZERO);
    // audit C-020: a capture made under an effective clip (boundary
    // inside a ScrollView / VirtualGrid) can only paint inside that
    // clip — the renderer scissors it. Clamp so the layer differ's
    // damage never exceeds the clip. A fully-clipped-out boundary is
    // honestly ZERO (nothing paints); the D3 tripwire below therefore
    // checks the UNCLAMPED fold, which is what the missing-bounds
    // fallback invariant is actually about.
    let paint_bounds = match world_clip {
        Some(clip) => folded_bounds.intersection(&clip).unwrap_or(Rect::ZERO),
        None => folded_bounds,
    };
    // Tripwire for a missing-bounds-fallback regression (audit D3): a
    // ZERO fold is only a bug when some primitive presented evidence of
    // paintability — non-degenerate reported bounds, or visible text
    // that still reports bounds (text bounds are measured-with-outset
    // or the conservative fallback, so a degenerate text report IS the
    // D3 regression). A boundary whose primitives are all zero-sized
    // (degenerate rect at the origin → bounds `Some(Rect::ZERO)`)
    // honestly paints nothing and must not trip this.
    debug_assert!(
        folded_bounds != Rect::ZERO
            || !primitives.iter().any(|primitive| {
                picture_primitive_bounds(primitive, text_measurer).is_some_and(|bounds| {
                    (bounds.width() > 0.0 && bounds.height() > 0.0)
                        || contains_visible_text(primitive)
                })
            }),
        "boundary {boundary_id:?} captured paintable primitives (non-degenerate bounds \
         or visible text) but produced ZERO paint_bounds — a primitive variant is \
         missing a bounds fallback (its changes would be invisible to layer-tree \
         damage; audit D3)"
    );
    Layer::picture_with_properties(
        boundary_id,
        paint_bounds,
        primitives_arc,
        ids_arc,
        property_refs,
        properties,
    )
}

impl EventHandler for RepaintBoundaryElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let outcome = self.child.on_event(event, ctx, bounds);
        // `needs_paint` includes layout and rebuild invalidation. All three
        // revoke replay, including an unattributed layout request.
        if outcome.invalidation.needs_paint() {
            self.invalidate_capture();
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Point;
    use crate::render::RectPrimitive;

    /// Build a boundary with no real child — we directly seed the cache to
    /// test invalidation logic without depending on full BuildContext /
    /// RenderContext bootstrapping. Render-pipeline integration is covered
    /// by the chart split (Phase 5) via the kui-test harness.
    fn make_boundary() -> RepaintBoundaryElement {
        struct NoOpElement(ElementId, DirtyFlags);
        impl Element for NoOpElement {
            fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
                Size::ZERO
            }
            fn render(&self, _: &mut RenderContext, _: Size) {}
            fn element_id(&self) -> ElementId {
                self.0
            }
            fn dirty_flags(&self) -> DirtyFlags {
                self.1
            }
            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.1)
            }
        }
        RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(NoOpElement(ElementId::new(), DirtyFlags::default())),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        }
    }

    fn seed_cache(boundary: &RepaintBoundaryElement, size: Size) {
        let mut cache = boundary.cache.borrow_mut();
        cache.cached_size = Some(size);
        cache.capture_id = Some(BoundaryCaptureId::next());
        cache
            .primitives
            .push(Primitive::Rect(RectPrimitive::new(Rect::new(
                Point::ZERO,
                size,
            ))));
    }

    #[test]
    fn fresh_boundary_cache_is_invalid() {
        let boundary = make_boundary();
        assert!(!boundary.cache_is_valid(Size::new(100.0, 50.0), None));
    }

    #[test]
    fn seeded_cache_is_valid_at_matching_size_with_clean_dirty() {
        let boundary = make_boundary();
        let size = Size::new(100.0, 50.0);
        seed_cache(&boundary, size);
        assert!(boundary.cache_is_valid(size, None));
    }

    #[test]
    fn cache_invalid_at_different_size() {
        let boundary = make_boundary();
        seed_cache(&boundary, Size::new(100.0, 50.0));
        assert!(!boundary.cache_is_valid(Size::new(200.0, 50.0), None));
    }

    #[test]
    fn cache_invalid_when_paint_dirty() {
        let mut boundary = make_boundary();
        let size = Size::new(100.0, 50.0);
        seed_cache(&boundary, size);
        boundary.dirty.mark_paint();
        assert!(!boundary.cache_is_valid(size, None));
    }

    #[test]
    fn cache_invalid_when_descendant_paint_dirty() {
        let mut boundary = make_boundary();
        let size = Size::new(100.0, 50.0);
        seed_cache(&boundary, size);
        boundary.dirty.mark_descendant_needs_paint();
        assert!(!boundary.cache_is_valid(size, None));
    }

    #[test]
    fn cache_invalid_when_rebuild_dirty() {
        let mut boundary = make_boundary();
        let size = Size::new(100.0, 50.0);
        seed_cache(&boundary, size);
        boundary.dirty.mark_rebuild();
        assert!(!boundary.cache_is_valid(size, None));
    }

    #[test]
    fn cache_invalid_when_descendant_rebuild_dirty() {
        let mut boundary = make_boundary();
        let size = Size::new(100.0, 50.0);
        seed_cache(&boundary, size);
        boundary.dirty.mark_descendant_dirty();
        assert!(!boundary.cache_is_valid(size, None));
    }

    #[test]
    fn invalidate_cache_clears_size_and_primitives() {
        let boundary = make_boundary();
        let size = Size::new(100.0, 50.0);
        seed_cache(&boundary, size);
        assert!(boundary.cache_is_valid(size, None));
        boundary.invalidate_cache();
        assert!(!boundary.cache_is_valid(size, None));
        let cache = boundary.cache.borrow();
        assert!(cache.primitives.is_empty());
        assert_eq!(cache.cached_size, None);
    }

    /// Wave 1 Phase 6 contract: when the outer transform changes between
    /// capture and replay by a translate-only delta, the cache-hit path
    /// pushes cached primitives unchanged (encoding the captured-frame
    /// world position) and annotates the slice with the delta. The
    /// renderer's `handle_cache_hit_bookkeeping` shifts the observed
    /// `bounds_of_primitives` by `replay_delta` so the composite quad's
    /// `dest_rect` lands at the current world position.
    ///
    /// This replaces Phase 3's per-primitive `transformed(&delta)` work
    /// (clone plus transform composition). The visible result is the same
    /// after promotion (composite quad at current position); pre-promotion
    /// frames may show the boundary at the captured position for the
    /// first `PROMOTION_THRESHOLD` frames of each cache lifetime, a
    /// one-time small-pixel artifact on a continuously animated boundary.
    #[test]
    fn cache_hit_under_translate_only_delta_pushes_unchanged_and_annotates_slice() {
        use crate::layout::{Point, Transform2D};
        use crate::style::Color;

        struct EmitRect(ElementId, DirtyFlags);
        impl Element for EmitRect {
            fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
                Size::new(10.0, 10.0)
            }
            fn render(&self, ctx: &mut RenderContext, _: Size) {
                ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
            }
            fn element_id(&self) -> ElementId {
                self.0
            }
            fn dirty_flags(&self) -> DirtyFlags {
                self.1
            }
            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.1)
            }
        }

        let boundary = RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(EmitRect(ElementId::new(), DirtyFlags::default())),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        };

        // Frame 1: cache miss under translate(100, 0).
        let mut ctx1 = RenderContext::new();
        ctx1.push_transform(Transform2D::translate(100.0, 0.0));
        boundary.render(&mut ctx1, Size::new(10.0, 10.0));
        {
            let cache = boundary.cache.borrow();
            assert_eq!(cache.captured_transform, Transform2D::translate(100.0, 0.0));
            assert_eq!(cache.primitives.len(), 1);
            let Primitive::Rect(r) = &cache.primitives[0] else {
                panic!("expected rect")
            };
            assert_eq!(r.world_bounds().origin, Point::new(100.0, 0.0));
        }
        // Cache must be valid for the second render to take the hit path.
        assert!(boundary.cache_is_valid(Size::new(10.0, 10.0), None));

        // Frame 2: cache hit under translate(50, 25). Delta = translate(-50, 25).
        let mut ctx2 = RenderContext::new();
        ctx2.push_transform(Transform2D::translate(50.0, 25.0));
        boundary.render(&mut ctx2, Size::new(10.0, 10.0));

        // Phase 6 contract: the emitted primitive bytes are byte-identical
        // to the captured-frame ones (encoding the captured world position).
        assert_eq!(ctx2.len(), 1);
        let Primitive::Rect(r) = &ctx2.primitives()[0] else {
            panic!("expected rect")
        };
        assert_eq!(
            r.world_bounds().origin,
            Point::new(100.0, 0.0),
            "emitted primitive must encode the *captured-frame* world position; \
             the renderer shifts via slice.replay_delta at composite time"
        );

        // Phase 6 contract: the slice carries the translate-only delta.
        // Delta = current.then(inverse(captured))
        //       = translate(50,25).then(translate(-100,0))
        //       = translate(-50, 25)
        let slices = ctx2.boundary_slices();
        assert_eq!(slices.len(), 1);
        let slice = slices[0];
        assert_eq!(slice.boundary_id, boundary.id);
        assert!(slice.cache_hit);
        let delta = slice
            .replay_delta
            .expect("translate-only path must annotate the slice with the delta");
        assert!(delta.is_translate_only());
        assert!(
            (delta.tx() - -50.0).abs() < 1e-5,
            "delta.tx() = {}",
            delta.tx()
        );
        assert!(
            (delta.ty() - 25.0).abs() < 1e-5,
            "delta.ty() = {}",
            delta.ty()
        );

        // The cache state stays stable across the hit (no per-primitive
        // rewrite — the producer's clone+compose work was elided).
        let cache = boundary.cache.borrow();
        assert_eq!(cache.captured_transform, Transform2D::translate(100.0, 0.0));
        let Primitive::Rect(cached) = &cache.primitives[0] else {
            panic!("expected rect")
        };
        assert_eq!(cached.world_bounds().origin, Point::new(100.0, 0.0));
    }

    /// Phase 3 fast path: when the outer transform matches the captured
    /// one exactly, replay should skip the delta application and emit
    /// cached primitives verbatim — preserving today's allocation pattern.
    #[test]
    fn cache_hit_under_identical_outer_transform_uses_fast_path() {
        use crate::layout::Transform2D;
        use crate::style::Color;

        struct EmitRect(ElementId, DirtyFlags);
        impl Element for EmitRect {
            fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
                Size::new(10.0, 10.0)
            }
            fn render(&self, ctx: &mut RenderContext, _: Size) {
                ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
            }
            fn element_id(&self) -> ElementId {
                self.0
            }
            fn dirty_flags(&self) -> DirtyFlags {
                self.1
            }
            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.1)
            }
        }

        let boundary = RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(EmitRect(ElementId::new(), DirtyFlags::default())),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        };

        let outer = Transform2D::translate(40.0, 70.0);
        let mut ctx1 = RenderContext::new();
        ctx1.push_transform(outer);
        boundary.render(&mut ctx1, Size::new(10.0, 10.0));

        let cached_before = {
            let cache = boundary.cache.borrow();
            cache.primitives[0].clone()
        };

        let mut ctx2 = RenderContext::new();
        ctx2.push_transform(outer);
        boundary.render(&mut ctx2, Size::new(10.0, 10.0));

        // Emitted primitive should be bytewise-equal to the cached one
        // (no delta composed onto its transform).
        let Primitive::Rect(emitted) = &ctx2.primitives()[0] else {
            panic!("expected rect")
        };
        let Primitive::Rect(cached_rect) = &cached_before else {
            panic!()
        };
        assert_eq!(emitted, cached_rect);
    }

    /// Audit D2: a cache-hit boundary under a DRIFTED ancestor transform
    /// must not resubmit the captured-frame `Arc<Layer>` verbatim — the
    /// differ's `Arc::ptr_eq` fast path would yield zero damage and the
    /// boundary would freeze/ghost at its captured position. The hit path
    /// must refresh the layer's per-frame properties (sharing content
    /// Arcs) so the differ takes its property-only path and damages
    /// prev ∪ curr paint_bounds.
    #[test]
    fn cache_hit_under_drifted_ancestor_produces_damage_covering_old_and_new_bounds() {
        use crate::layout::Transform2D;
        use crate::render::LayerTreeDiffer;
        use crate::style::Color;

        struct EmitRect(ElementId, DirtyFlags);
        impl Element for EmitRect {
            fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
                Size::new(10.0, 10.0)
            }
            fn render(&self, ctx: &mut RenderContext, _: Size) {
                ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
            }
            fn element_id(&self) -> ElementId {
                self.0
            }
            fn dirty_flags(&self) -> DirtyFlags {
                self.1
            }
            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.1)
            }
        }

        let boundary = RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(EmitRect(ElementId::new(), DirtyFlags::default())),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        };
        let size = Size::new(10.0, 10.0);

        // Frame 1: cache miss at the identity outer transform. The leaf
        // captures paint_bounds (0,0,10,10).
        let mut ctx1 = RenderContext::new();
        boundary.render(&mut ctx1, size);
        let root1 = Arc::clone(
            ctx1.recorded_primitives()
                .layer_tree()
                .expect("frame 1 must submit a boundary layer"),
        );

        // Frame 2: cache hit, ancestor drifted by translate(10, 0).
        assert!(boundary.cache_is_valid(size, None));
        let mut ctx2 = RenderContext::new();
        ctx2.push_transform(Transform2D::translate(10.0, 0.0));
        boundary.render(&mut ctx2, size);
        let root2 = Arc::clone(
            ctx2.recorded_primitives()
                .layer_tree()
                .expect("frame 2 must submit a boundary layer"),
        );

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&root1);
        let damage = differ.diff(&root2);

        let old_bounds = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let new_bounds = Rect::from_xywh(10.0, 0.0, 10.0, 10.0);
        assert!(
            !damage.is_empty(),
            "ancestor drift over a cache-hit boundary must produce damage",
        );
        let covers = |target: Rect| {
            damage
                .iter()
                .copied()
                .reduce(|acc, r| acc.union(&r))
                .is_some_and(|union| union.contains_rect(&target))
        };
        assert!(
            covers(old_bounds),
            "damage must cover the boundary's captured (old) bounds {old_bounds:?}; got {damage:?}",
        );
        assert!(
            covers(new_bounds),
            "damage must cover the boundary's drifted (new) bounds {new_bounds:?}; got {damage:?}",
        );
    }

    /// An ancestor scale that animates THROUGH zero never panics and never
    /// replays: every step of it is captured afresh under the current
    /// transform.
    ///
    /// Before PF-1 route (d) the frame at scale zero was a cache HIT (the
    /// captured transform, identity, was still invertible), and its D2
    /// property refresh stored back a layer whose snapshot world transform
    /// was singular. The frame after it could not remap that layer's paint
    /// bounds: `Layer::with_properties` returned `None`, which once hit a
    /// `debug_assert!(false)` and resubmitted the stale Arc in release
    /// (differ `ptr_eq` -> zero damage -> boundary frozen with degenerate
    /// paint_bounds). A scale drift is now a re-capture before any
    /// refresh, and the frame after the singular one re-captures because
    /// its captured transform has no inverse.
    #[test]
    fn an_ancestor_scale_animating_through_zero_recaptures_every_step() {
        use crate::layout::Transform2D;
        use crate::style::Color;

        struct EmitRect(ElementId, DirtyFlags);
        impl Element for EmitRect {
            fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
                Size::new(10.0, 10.0)
            }
            fn render(&self, ctx: &mut RenderContext, _: Size) {
                ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
            }
            fn element_id(&self) -> ElementId {
                self.0
            }
            fn dirty_flags(&self) -> DirtyFlags {
                self.1
            }
            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.1)
            }
        }

        let boundary = RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(EmitRect(ElementId::new(), DirtyFlags::default())),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        };
        let size = Size::new(10.0, 10.0);

        // Frame 1: capture at the identity ancestor transform.
        let mut ctx1 = RenderContext::new();
        boundary.render(&mut ctx1, size);
        let first_capture = boundary.cache.borrow().capture_id;

        // Frame 2: the ancestor scale stands at zero. A scale drift is
        // captured again, here under a singular transform.
        assert!(boundary.cache_is_valid(size, None));
        let mut ctx2 = RenderContext::new();
        ctx2.push_transform(Transform2D::scale(0.0, 0.0));
        boundary.render(&mut ctx2, size);
        let second_capture = boundary.cache.borrow().capture_id;
        assert_ne!(second_capture, first_capture);
        {
            let cache = boundary.cache.borrow();
            assert_eq!(cache.captured_transform, Transform2D::scale(0.0, 0.0));
            let layer = cache.layer.as_ref().expect("layer cached after frame 2");
            assert_eq!(
                layer.properties.world_transform,
                Transform2D::scale(0.0, 0.0),
                "the layer was built under the singular transform",
            );
        }

        // Frame 3: the scale keeps animating (invertible again). The
        // captured transform cannot be inverted, so there is no delta to
        // replay under: a fresh capture, observable on the recorded slice.
        assert!(boundary.cache_is_valid(size, None));
        let mut ctx3 = RenderContext::new();
        ctx3.push_transform(Transform2D::scale(0.5, 0.5));
        boundary.render(&mut ctx3, size);

        let slices = ctx3.boundary_slices();
        assert_eq!(slices.len(), 1, "exactly one slice for the boundary");
        assert!(
            !slices[0].cache_hit,
            "a singular captured transform must degrade to a cache miss",
        );
        assert_ne!(Some(slices[0].capture_id), second_capture);
        {
            let cache = boundary.cache.borrow();
            assert_eq!(
                cache.captured_transform,
                Transform2D::scale(0.5, 0.5),
                "the re-capture must happen under the CURRENT ancestor transform",
            );
        }
        let layer = ctx3
            .boundary_layers()
            .first()
            .expect("the fresh capture must submit a layer");
        assert_eq!(
            layer.properties.world_transform,
            Transform2D::scale(0.5, 0.5),
        );
        assert_eq!(
            layer.paint_bounds,
            Rect::from_xywh(0.0, 0.0, 5.0, 5.0),
            "fresh capture folds paint_bounds under the current transform",
        );
    }

    /// Test child that renders a shared, externally mutable rect
    /// (scroll-content shape for audit D4).
    struct EmitDynRect(ElementId, DirtyFlags, Arc<std::sync::Mutex<Rect>>);
    impl Element for EmitDynRect {
        fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
            Size::new(10.0, 10.0)
        }
        fn render(&self, ctx: &mut RenderContext, _: Size) {
            let rect = *self.2.lock().expect("test rect lock");
            ctx.fill_rect(rect, crate::style::Color::GREEN);
        }
        fn element_id(&self) -> ElementId {
            self.0
        }
        fn dirty_flags(&self) -> DirtyFlags {
            self.1
        }
        fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
            Some(&mut self.1)
        }
    }

    fn dyn_rect_boundary(rect: &Arc<std::sync::Mutex<Rect>>) -> RepaintBoundaryElement {
        RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(EmitDynRect(
                ElementId::new(),
                DirtyFlags::default(),
                Arc::clone(rect),
            )),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        }
    }

    /// F7: capture-time clipping participates in cache validity. Equal and
    /// narrower clips may replay the captured stream; a wider or removed
    /// clip may reveal primitives that were culled during capture and must
    /// therefore force a fresh capture. A clip-free capture is complete and
    /// remains valid when a clip is added later.
    #[test]
    fn cache_clip_growth_or_removal_recaptures_while_equal_or_smaller_clips_hit() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::style::Color;

        struct EmitSeparatedRects {
            id: ElementId,
            dirty: DirtyFlags,
            render_count: Arc<AtomicUsize>,
        }

        impl Element for EmitSeparatedRects {
            fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
                Size::new(200.0, 40.0)
            }

            fn render(&self, ctx: &mut RenderContext, _: Size) {
                self.render_count.fetch_add(1, Ordering::Relaxed);
                ctx.fill_rect(Rect::from_xywh(10.0, 10.0, 10.0, 10.0), Color::RED);
                ctx.fill_rect(Rect::from_xywh(150.0, 10.0, 10.0, 10.0), Color::GREEN);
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

        let render_count = Arc::new(AtomicUsize::new(0));
        let boundary = RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(EmitSeparatedRects {
                id: ElementId::new(),
                dirty: DirtyFlags::default(),
                render_count: Arc::clone(&render_count),
            }),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        };
        let size = Size::new(200.0, 40.0);
        let captured_clip = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);

        // Frame 1: the right-hand rect is culled by the capture clip.
        let mut capture = RenderContext::new();
        capture.with_clip(captured_clip, |ctx| boundary.render(ctx, size));
        assert!(!capture.boundary_slices()[0].cache_hit);
        assert_eq!(render_count.load(Ordering::Relaxed), 1);
        {
            let cache = boundary.cache.borrow();
            assert_eq!(cache.captured_clip, Some(captured_clip));
            assert_eq!(cache.primitives.len(), 1);
        }

        // Equal and contained clips are safe hits and do not re-enter the
        // child's render path.
        let mut equal = RenderContext::new();
        equal.with_clip(captured_clip, |ctx| boundary.render(ctx, size));
        assert!(equal.boundary_slices()[0].cache_hit);

        let smaller_clip = Rect::from_xywh(0.0, 0.0, 50.0, 40.0);
        let mut smaller = RenderContext::new();
        smaller.with_clip(smaller_clip, |ctx| boundary.render(ctx, size));
        assert!(smaller.boundary_slices()[0].cache_hit);
        assert_eq!(render_count.load(Ordering::Relaxed), 1);

        // Growing the clip would expose the previously culled right-hand
        // rect, so this frame must miss and capture both primitives.
        let larger_clip = Rect::from_xywh(0.0, 0.0, 200.0, 40.0);
        let mut larger = RenderContext::new();
        larger.with_clip(larger_clip, |ctx| boundary.render(ctx, size));
        assert!(!larger.boundary_slices()[0].cache_hit);
        assert_eq!(render_count.load(Ordering::Relaxed), 2);
        {
            let cache = boundary.cache.borrow();
            assert_eq!(cache.captured_clip, Some(larger_clip));
            assert_eq!(cache.primitives.len(), 2);
        }

        // Removing a capture-time clip is also an expansion. The recapture
        // records a complete stream (`captured_clip = None`).
        let mut removed = RenderContext::new();
        boundary.render(&mut removed, size);
        assert!(!removed.boundary_slices()[0].cache_hit);
        assert_eq!(render_count.load(Ordering::Relaxed), 3);
        assert_eq!(boundary.cache.borrow().captured_clip, None);

        // A complete clip-free capture remains safe under any later clip.
        let mut clipped_after_complete_capture = RenderContext::new();
        clipped_after_complete_capture.with_clip(smaller_clip, |ctx| boundary.render(ctx, size));
        assert!(clipped_after_complete_capture.boundary_slices()[0].cache_hit);
        assert_eq!(render_count.load(Ordering::Relaxed), 3);
    }

    /// audit C-020: a cache-valid boundary whose outer transform
    /// drifted while INSIDE a clip must degrade to a cache miss and
    /// re-capture under the current transform — never take the delta
    /// replay arm. The capture was clip-culled at record time, so a
    /// delta replay could not resurrect content that scrolled into
    /// view; and pre-C-020 the tokenless emission dropped the delta
    /// annotation entirely, freezing the content on screen (observed:
    /// a `.repaint_boundary()` row inside a ScrollView did not move
    /// when scrolled).
    #[test]
    fn drifted_cache_hit_inside_clip_degrades_to_miss_and_recaptures() {
        use crate::layout::Transform2D;
        use crate::style::Color;

        struct EmitRect(ElementId, DirtyFlags);
        impl Element for EmitRect {
            fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
                Size::new(10.0, 10.0)
            }
            fn render(&self, ctx: &mut RenderContext, _: Size) {
                ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
            }
            fn element_id(&self) -> ElementId {
                self.0
            }
            fn dirty_flags(&self) -> DirtyFlags {
                self.1
            }
            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.1)
            }
        }

        let boundary = RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(EmitRect(ElementId::new(), DirtyFlags::default())),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        };
        let size = Size::new(10.0, 10.0);
        let clip = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

        // Frame 1: capture inside the clip at scroll offset 0.
        let mut ctx1 = RenderContext::new();
        ctx1.with_clip(clip, |inner| {
            boundary.render(inner, size);
        });
        assert!(boundary.cache_is_valid(size, Some(clip)));

        // Frame 2: the scroll transform drifted (translate-only,
        // leaving the row partially visible). The
        // hit path must degrade to a miss: fresh capture under the
        // CURRENT transform, slice cache_hit = false, no replay_delta.
        let mut ctx2 = RenderContext::new();
        ctx2.with_clip(clip, |clipped| {
            clipped.with_transform(Transform2D::translate(0.0, -5.0), |inner| {
                boundary.render(inner, size);
            });
        });
        let slices = ctx2.boundary_slices();
        assert_eq!(slices.len(), 1);
        assert!(
            !slices[0].cache_hit,
            "drift under a clip must be a cache miss, not a delta replay",
        );
        assert!(slices[0].replay_delta.is_none());
        {
            let cache = boundary.cache.borrow();
            assert_eq!(
                cache.captured_transform,
                Transform2D::translate(0.0, -5.0),
                "re-capture must happen under the current (scrolled) transform",
            );
        }
        // The emitted content sits at the scrolled position, inside the
        // slice's wrapper group.
        let slice = slices[0];
        let Primitive::Group(wrapper) = &ctx2.primitives()[slice.start] else {
            panic!("clipped slice must cover its wrapper group");
        };
        let Primitive::Rect(rect) = &wrapper.primitives[0] else {
            panic!("wrapper must hold the boundary's rect");
        };
        assert_eq!(rect.world_bounds().origin, Point::new(0.0, -5.0));

        // Frame 3: same transform again (scroll settled) — full hit.
        let mut ctx3 = RenderContext::new();
        ctx3.with_clip(clip, |clipped| {
            clipped.with_transform(Transform2D::translate(0.0, -5.0), |inner| {
                boundary.render(inner, size);
            });
        });
        let slices = ctx3.boundary_slices();
        assert_eq!(slices.len(), 1);
        assert!(
            slices[0].cache_hit,
            "a settled frame after the re-capture must hit the cache",
        );
    }

    /// Audit C-066 residual: v0.23.5 degraded a drifted cache hit to a
    /// miss only under an open CLIP. A group-record scope (blur /
    /// compositing-effect scratch) also suppresses the slice, and the
    /// translate-only hit arm encodes the drift exclusively in the
    /// slice's `replay_delta` — so a drifted, cache-valid boundary
    /// inside `.blur()` replayed captured-position clones with the
    /// delta annotation dropped on the floor: frozen content.
    #[test]
    fn drifted_cache_hit_inside_group_record_scope_degrades_to_miss_and_recaptures() {
        use crate::layout::Transform2D;
        use crate::style::Color;

        struct EmitRect(ElementId, DirtyFlags);
        impl Element for EmitRect {
            fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
                Size::new(10.0, 10.0)
            }
            fn render(&self, ctx: &mut RenderContext, _: Size) {
                ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
            }
            fn element_id(&self) -> ElementId {
                self.0
            }
            fn dirty_flags(&self) -> DirtyFlags {
                self.1
            }
            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.1)
            }
        }

        let boundary = RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(EmitRect(ElementId::new(), DirtyFlags::default())),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        };
        let size = Size::new(10.0, 10.0);

        // Frame 1: capture inside the blur scope at the initial position.
        let mut ctx1 = RenderContext::new();
        ctx1.with_blur(4.0, |inner| {
            boundary.render(inner, size);
        });
        assert!(boundary.cache_is_valid(size, None));

        // Frame 2: the outer transform drifted (translate-only) while
        // the boundary still renders inside the blur scratch. No slice
        // can be recorded here, so the hit must degrade to a miss:
        // fresh capture under the CURRENT transform.
        let mut ctx2 = RenderContext::new();
        ctx2.with_blur(4.0, |scope| {
            scope.with_transform(Transform2D::translate(0.0, -5.0), |inner| {
                boundary.render(inner, size);
            });
        });
        assert!(
            ctx2.boundary_slices().is_empty(),
            "a group-record scope must keep suppressing slice emission",
        );
        {
            let cache = boundary.cache.borrow();
            assert_eq!(
                cache.captured_transform,
                Transform2D::translate(0.0, -5.0),
                "re-capture must happen under the current (drifted) transform",
            );
        }
        // The emitted content sits at the drifted position inside the
        // blur group's wrapper.
        let Primitive::Group(wrapper) = &ctx2.primitives()[0] else {
            panic!("the blur scope must wrap the boundary's output in a group");
        };
        let Primitive::Rect(rect) = &wrapper.primitives[0] else {
            panic!("the blur group must hold the boundary's rect");
        };
        assert_eq!(
            rect.world_bounds().origin,
            Point::new(0.0, -5.0),
            "content must track the drifted transform — the captured \
             position means the tokenless replay dropped the translate \
             delta (audit C-066)",
        );

        // Frame 3: same transform again (drift settled) — clean hit.
        let mut ctx3 = RenderContext::new();
        ctx3.with_blur(4.0, |scope| {
            scope.with_transform(Transform2D::translate(0.0, -5.0), |inner| {
                boundary.render(inner, size);
            });
        });
        assert!(
            boundary.cache_is_valid(size, None),
            "a settled frame after the re-capture must hit the cache",
        );
        let Primitive::Group(wrapper) = &ctx3.primitives()[0] else {
            panic!("the blur scope must wrap the boundary's output in a group");
        };
        let Primitive::Rect(rect) = &wrapper.primitives[0] else {
            panic!("the blur group must hold the boundary's rect");
        };
        assert_eq!(rect.world_bounds().origin, Point::new(0.0, -5.0));
    }

    /// Audit C-066 residual, second suppression context: a boundary
    /// rendered live inside ANOTHER boundary's slice closure (public
    /// `with_repaint_boundary` API) gets its own slice suppressed via
    /// `inside_repaint_boundary`, so a drifted translate-only hit
    /// replayed frozen captured-position clones there too.
    #[test]
    fn drifted_cache_hit_nested_inside_another_boundary_degrades_to_miss_and_recaptures() {
        use crate::layout::Transform2D;
        use crate::style::Color;

        struct EmitRect(ElementId, DirtyFlags);
        impl Element for EmitRect {
            fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
                Size::new(10.0, 10.0)
            }
            fn render(&self, ctx: &mut RenderContext, _: Size) {
                ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
            }
            fn element_id(&self) -> ElementId {
                self.0
            }
            fn dirty_flags(&self) -> DirtyFlags {
                self.1
            }
            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.1)
            }
        }

        let boundary = RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(EmitRect(ElementId::new(), DirtyFlags::default())),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        };
        let size = Size::new(10.0, 10.0);

        // Frame 1: seed the cache at root level (records a slice).
        let mut ctx1 = RenderContext::new();
        boundary.render(&mut ctx1, size);
        assert!(boundary.cache_is_valid(size, None));

        // Frame 2: rendered inside an outer boundary's slice closure
        // under a drifted transform. The inner slice is suppressed
        // (`inside_repaint_boundary`), so the hit must degrade to a
        // miss re-captured under the CURRENT transform.
        let outer_id = ElementId::new();
        let mut ctx2 = RenderContext::new();
        ctx2.with_repaint_boundary(outer_id, BoundaryCaptureId::next(), false, |outer| {
            outer.with_transform(Transform2D::translate(7.0, 3.0), |inner| {
                boundary.render(inner, size);
            });
        });
        let slices = ctx2.boundary_slices();
        assert_eq!(
            slices.len(),
            1,
            "only the OUTER boundary records a slice; the nested one \
             stays suppressed",
        );
        assert_eq!(slices[0].boundary_id, outer_id);
        {
            let cache = boundary.cache.borrow();
            assert_eq!(
                cache.captured_transform,
                Transform2D::translate(7.0, 3.0),
                "re-capture must happen under the current (drifted) transform",
            );
        }
        let Primitive::Rect(rect) = &ctx2.primitives()[0] else {
            panic!("the outer slice must hold the nested boundary's rect");
        };
        assert_eq!(
            rect.world_bounds().origin,
            Point::new(7.0, 3.0),
            "content must track the drifted transform — the captured \
             position means the tokenless replay dropped the translate \
             delta (audit C-066)",
        );
    }

    /// Audit C-020 (supersedes the audit-D4 shape of this fixture): a
    /// boundary rendered inside a clip scope now RECORDS a slice —
    /// `pop_clip` preserves the slice's range as its own clipped group
    /// and remaps the indices — and therefore holds a token and submits
    /// its own layer, correctly paired via that token (the D4 pairing
    /// invariant is unchanged: token ⇒ own slice ⇒ own layer). Damage
    /// for a changed clipped boundary flows through the LAYER differ
    /// (its slice range is excluded from the tail diff), clamped to the
    /// clip by the capture-time paint_bounds intersection.
    #[test]
    fn clipped_boundary_after_root_boundary_records_slice_and_damages_via_layer() {
        use crate::damage::PrimitiveDamageTracker;
        use crate::render::LayerTreeDiffer;
        use crate::style::Color;

        struct EmitRect(ElementId, DirtyFlags);
        impl Element for EmitRect {
            fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
                Size::new(10.0, 10.0)
            }
            fn render(&self, ctx: &mut RenderContext, _: Size) {
                ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
            }
            fn element_id(&self) -> ElementId {
                self.0
            }
            fn dirty_flags(&self) -> DirtyFlags {
                self.1
            }
            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.1)
            }
        }

        let viewport = Size::new(200.0, 200.0);
        let size = Size::new(10.0, 10.0);
        let clip = Rect::from_xywh(50.0, 50.0, 100.0, 100.0);
        let b_rect = Arc::new(std::sync::Mutex::new(Rect::from_xywh(
            60.0, 60.0, 10.0, 10.0,
        )));

        // Root-level boundary A, then boundary B inside a clip scope.
        let boundary_a = RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(EmitRect(ElementId::new(), DirtyFlags::default())),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        };
        let mut boundary_b = dyn_rect_boundary(&b_rect);

        let render_frame = |a: &RepaintBoundaryElement, b: &RepaintBoundaryElement| {
            let mut ctx = RenderContext::new();
            a.render(&mut ctx, size);
            ctx.with_clip(clip, |inner| {
                b.render(inner, size);
            });
            ctx
        };

        // Frame 1 seeds; frame 2 moves B's rect (B re-captures, A stays
        // a cache hit).
        let ctx1 = render_frame(&boundary_a, &boundary_b);
        assert_eq!(
            ctx1.boundary_slices().len(),
            2,
            "both the root-level AND the clipped boundary record slices \
             (audit C-020)",
        );
        let b_slice = ctx1.boundary_slices()[1];
        assert_eq!(b_slice.boundary_id, boundary_b.element_id());
        assert_eq!(
            b_slice.end - b_slice.start,
            1,
            "pop_clip must remap the clipped slice to cover exactly its \
             wrapper group",
        );
        let Primitive::Group(wrapper) = &ctx1.primitives()[b_slice.start] else {
            panic!("clipped slice must cover a clipped_group wrapper");
        };
        assert_eq!(wrapper.clip, Some(clip));
        assert_eq!(
            ctx1.boundary_layers().len(),
            2,
            "the clipped boundary holds a token and submits its own layer",
        );
        assert_eq!(ctx1.boundary_layers()[0].id, boundary_a.id);
        assert_eq!(ctx1.boundary_layers()[1].id, boundary_b.element_id());

        let mut layer_damage = LayerTreeDiffer::new();
        let mut tail_damage = PrimitiveDamageTracker::new();
        {
            let recorded = ctx1.recorded_primitives();
            let _ = layer_damage.diff(recorded.layer_tree().expect("frame 1 layer tree"));
            let _ = tail_damage.diff_tail_and_replace(recorded, viewport);
        }

        let old_rect = *b_rect.lock().expect("test rect lock");
        let new_rect = Rect::from_xywh(80.0, 80.0, 10.0, 10.0);
        *b_rect.lock().expect("test rect lock") = new_rect;
        boundary_b.dirty.mark_paint();

        let ctx2 = render_frame(&boundary_a, &boundary_b);
        let recorded = ctx2.recorded_primitives();
        let layer_rects = layer_damage.diff(recorded.layer_tree().expect("frame 2 layer tree"));
        let tail_region = tail_damage.diff_tail_and_replace(recorded, viewport);

        assert!(
            tail_region.is_empty(),
            "the clipped boundary's range is slice-owned — the tail diff \
             must contribute nothing; got {tail_region:?}",
        );
        let layer_union = layer_rects
            .iter()
            .copied()
            .reduce(|acc, r| acc.union(&r))
            .expect("moved clipped boundary must produce layer damage");
        assert!(
            layer_union.contains_rect(&old_rect),
            "layer damage must cover the vacated rect {old_rect:?}; got {layer_union:?}",
        );
        assert!(
            layer_union.contains_rect(&new_rect),
            "layer damage must cover the moved rect {new_rect:?}; got {layer_union:?}",
        );
        assert!(
            clip.contains_rect(&layer_union),
            "clipped-boundary layer damage must stay inside the clip \
             {clip:?}; got {layer_union:?} (audit C-020 paint_bounds clamp)",
        );
    }

    /// Test child that renders a shared, externally mutable string as a
    /// single text primitive (price-readout shape for audit D3).
    struct EmitText(
        ElementId,
        DirtyFlags,
        Arc<std::sync::Mutex<String>>,
        /* clip: */ Option<Rect>,
    );
    impl Element for EmitText {
        fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
            Size::new(100.0, 20.0)
        }
        fn render(&self, ctx: &mut RenderContext, _: Size) {
            use crate::style::TextStyle;
            let style = TextStyle {
                color: crate::style::Color::WHITE,
                font_size: 14.0,
                ..TextStyle::default()
            };
            let content = self.2.lock().expect("test string lock");
            match self.3 {
                Some(clip) => ctx.with_clip(clip, |inner| {
                    inner.draw_text(&content, Point::new(20.0, 30.0), &style);
                }),
                None => ctx.draw_text(&content, Point::new(20.0, 30.0), &style),
            }
        }
        fn element_id(&self) -> ElementId {
            self.0
        }
        fn dirty_flags(&self) -> DirtyFlags {
            self.1
        }
        fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
            Some(&mut self.1)
        }
    }

    fn text_boundary(
        content: &Arc<std::sync::Mutex<String>>,
        clip: Option<Rect>,
    ) -> RepaintBoundaryElement {
        RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(EmitText(
                ElementId::new(),
                DirtyFlags::default(),
                Arc::clone(content),
                clip,
            )),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        }
    }

    fn measured_render_context() -> RenderContext {
        use crate::environment::Environment;
        use crate::text::TextMeasurer;
        let mut env = Environment::new();
        env.insert(TextMeasurer::new());
        let mut ctx = RenderContext::new();
        ctx.set_environment(&env);
        ctx
    }

    /// Audit D3: a text-ONLY boundary (price readout) must contribute its
    /// measured world bounds to the layer's paint_bounds. Pre-fix,
    /// `Primitive::bounds()` returns `None` for Text, the fold yielded
    /// `Rect::ZERO`, the differ's `push_damage` dropped the zero rect —
    /// and a changed label produced ZERO damage (stale text on screen).
    #[test]
    fn text_only_boundary_damages_on_content_change() {
        use crate::render::LayerTreeDiffer;

        let content = Arc::new(std::sync::Mutex::new(String::from("1.2345")));
        let mut boundary = text_boundary(&content, None);
        let size = Size::new(100.0, 20.0);

        // Frame 1: capture "1.2345".
        let mut ctx1 = measured_render_context();
        boundary.render(&mut ctx1, size);
        let root1 = Arc::clone(
            ctx1.recorded_primitives()
                .layer_tree()
                .expect("frame 1 must submit a boundary layer"),
        );

        // Content changes; the event path would invalidate the cache —
        // simulate via a paint-dirty child (cache_is_valid goes false).
        *content.lock().expect("test string lock") = String::from("1.2399");
        boundary.dirty.mark_paint();

        // Frame 2: fresh capture of "1.2399".
        let mut ctx2 = measured_render_context();
        boundary.render(&mut ctx2, size);
        let root2 = Arc::clone(
            ctx2.recorded_primitives()
                .layer_tree()
                .expect("frame 2 must submit a boundary layer"),
        );

        let mut differ = LayerTreeDiffer::new();
        let _ = differ.diff(&root1);
        let damage = differ.diff(&root2);

        assert!(
            !damage.is_empty(),
            "a changed text-only boundary must produce non-empty damage",
        );
        let union = damage
            .iter()
            .copied()
            .reduce(|acc, r| acc.union(&r))
            .expect("non-empty damage");
        assert!(
            union.intersects(&Rect::from_xywh(20.0, 30.0, 1.0, 1.0)),
            "damage must cover the text's world position; got {union:?}",
        );
    }

    /// D3: text wrapped in a clip group (`draw_text_in_rect` with a
    /// clipping overflow, or any `with_clip` ancestor inside the
    /// boundary) arrives in the capture as `Group {{ clip, [Text] }}` —
    /// the group fold must see through to the text child.
    #[test]
    fn clipped_text_inside_boundary_contributes_paint_bounds() {
        let content = Arc::new(std::sync::Mutex::new(String::from("readout")));
        let clip = Rect::from_xywh(0.0, 0.0, 100.0, 60.0);
        let boundary = text_boundary(&content, Some(clip));

        let mut ctx = measured_render_context();
        boundary.render(&mut ctx, Size::new(100.0, 20.0));
        let layer = Arc::clone(&ctx.boundary_layers()[0]);

        assert_ne!(
            layer.paint_bounds,
            Rect::ZERO,
            "clip-grouped text must contribute non-zero boundary paint_bounds",
        );
    }

    /// D3: without a `TextMeasurer` in the render environment the text
    /// cannot be measured — paint_bounds must still be non-zero
    /// (conservative fallback), never silently ZERO. The differ then
    /// damages a region the viewport normalization clamps, mirroring
    /// the flat path's `FullDamageReason::TextChanged` escalation.
    #[test]
    fn text_only_boundary_without_measurer_has_nonzero_paint_bounds() {
        let content = Arc::new(std::sync::Mutex::new(String::from("no measurer")));
        let boundary = text_boundary(&content, None);

        let mut ctx = RenderContext::new();
        boundary.render(&mut ctx, Size::new(100.0, 20.0));
        let layer = Arc::clone(&ctx.boundary_layers()[0]);

        assert_ne!(
            layer.paint_bounds,
            Rect::ZERO,
            "unmeasurable text must fall back to conservative non-zero paint_bounds",
        );
    }

    /// D2 companion: a truly-stable cache hit (identical outer transform)
    /// must still resubmit the SAME `Arc<Layer>` so the differ's
    /// `Arc::ptr_eq` fast path keeps firing (promotion depends on it).
    #[test]
    fn cache_hit_under_stable_ancestor_resubmits_the_same_arc() {
        use crate::style::Color;

        struct EmitRect(ElementId, DirtyFlags);
        impl Element for EmitRect {
            fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
                Size::new(10.0, 10.0)
            }
            fn render(&self, ctx: &mut RenderContext, _: Size) {
                ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
            }
            fn element_id(&self) -> ElementId {
                self.0
            }
            fn dirty_flags(&self) -> DirtyFlags {
                self.1
            }
            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.1)
            }
        }

        let boundary = RepaintBoundaryElement {
            id: ElementId::new(),
            child: ElementNode::new(EmitRect(ElementId::new(), DirtyFlags::default())),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::default(),
            cache: RefCell::new(RepaintCache::default()),
            layout_memo: [None; LAYOUT_MEMO_CAPACITY],
        };
        let size = Size::new(10.0, 10.0);

        let mut ctx1 = RenderContext::new();
        boundary.render(&mut ctx1, size);
        let leaf1 = Arc::clone(&ctx1.boundary_layers()[0]);

        let mut ctx2 = RenderContext::new();
        boundary.render(&mut ctx2, size);
        let leaf2 = Arc::clone(&ctx2.boundary_layers()[0]);

        assert!(
            Arc::ptr_eq(&leaf1, &leaf2),
            "stable cache hit must resubmit the same Arc<Layer>",
        );
    }

    /// D3 guard refinement: a boundary whose only captured primitive
    /// reports zero-sized bounds at the origin (`Some(Rect::ZERO)`) is
    /// degenerate-but-honest — nothing can paint, so a ZERO
    /// paint_bounds fold is truthful and the missing-bounds-fallback
    /// debug_assert in `build_picture_layer` must NOT fire.
    #[test]
    fn zero_sized_rect_only_boundary_folds_zero_paint_bounds_without_panicking() {
        let primitive =
            Primitive::Rect(RectPrimitive::new(Rect::ZERO).fill(crate::style::Color::RED));
        let layer = build_picture_layer(
            ElementId::from_raw(11),
            &[primitive],
            crate::render::PropertyNodeRefs::ROOT,
            crate::render::LayerProperties::ROOT,
            None,
            None,
        );
        assert_eq!(layer.paint_bounds, Rect::ZERO);
    }

    #[test]
    fn picture_layer_records_active_property_refs() {
        let primitive = Primitive::Rect(RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 10.0, 10.0)));
        let mut trees = crate::render::PropertyTreeSet::new();
        let transform = trees.append_transform(
            crate::render::TransformNodeId::ROOT,
            crate::layout::Transform2D::translate(12.0, 0.0),
            None,
        );
        let refs = crate::render::PropertyNodeRefs {
            transform,
            ..crate::render::PropertyNodeRefs::ROOT
        };
        let properties = crate::render::LayerProperties::resolve(refs, &trees);

        let layer = build_picture_layer(
            ElementId::from_raw(5),
            &[primitive],
            refs,
            properties,
            None,
            None,
        );

        assert_eq!(layer.property_refs, refs);
        assert_eq!(
            layer.properties.world_transform,
            crate::layout::Transform2D::translate(12.0, 0.0)
        );
    }

    // ---------- PF-1: every capture has an identity ----------

    /// A boundary around one 10x10 rect.
    fn ten_px_rect_boundary() -> RepaintBoundaryElement {
        dyn_rect_boundary(&Arc::new(std::sync::Mutex::new(Rect::from_xywh(
            0.0, 0.0, 10.0, 10.0,
        ))))
    }

    /// Render `boundary` at the root of a new recording under `outer`.
    fn record_at_root_under(
        boundary: &RepaintBoundaryElement,
        outer: crate::layout::Transform2D,
    ) -> RenderContext {
        let mut ctx = RenderContext::new();
        ctx.push_transform(outer);
        boundary.render(&mut ctx, Size::new(10.0, 10.0));
        ctx
    }

    /// Render `boundary` at the root of a new recording under `outer`, and
    /// return the one slice it recorded.
    fn root_slice_under(
        boundary: &RepaintBoundaryElement,
        outer: crate::layout::Transform2D,
    ) -> crate::render::BoundarySlice {
        let ctx = record_at_root_under(boundary, outer);
        let slices = ctx.boundary_slices();
        assert_eq!(slices.len(), 1, "a root-level boundary records one slice");
        slices[0]
    }

    /// PF-1: a cache-hit slice names the capture it replays. A consumer
    /// that kept state from the capture's own slice finds the same id on
    /// every later slice of that capture, with or without a drift delta.
    #[test]
    fn a_cache_hit_slice_carries_the_id_of_the_capture_it_replays() {
        use crate::layout::Transform2D;

        let boundary = ten_px_rect_boundary();
        let captured = root_slice_under(&boundary, Transform2D::IDENTITY);
        assert!(!captured.cache_hit);

        let replayed = root_slice_under(&boundary, Transform2D::IDENTITY);
        assert!(replayed.cache_hit);
        assert_eq!(replayed.replay_delta, None);
        assert_eq!(
            replayed.capture_id, captured.capture_id,
            "a replay at rest is the same capture"
        );

        let drifted = root_slice_under(&boundary, Transform2D::translate(30.0, 0.0));
        assert!(drifted.cache_hit);
        assert!(drifted.replay_delta.is_some());
        assert_eq!(
            drifted.capture_id, captured.capture_id,
            "a translated replay is the same capture"
        );
    }

    /// PF-1: every re-capture is a new capture, whatever caused it.
    #[test]
    fn every_recapture_takes_a_new_capture_id() {
        use crate::layout::Transform2D;

        let boundary = ten_px_rect_boundary();
        let first = root_slice_under(&boundary, Transform2D::IDENTITY);
        boundary.invalidate_cache();
        let second = root_slice_under(&boundary, Transform2D::IDENTITY);
        assert!(!second.cache_hit);
        assert_ne!(second.capture_id, first.capture_id);
        assert!(
            second.capture_id.get() > first.capture_id.get(),
            "capture ids only grow"
        );
    }

    /// PF-1 route (b): a boundary re-captures without recording a slice
    /// when it is rendered inside a blur (audit C-066). The next frame
    /// that does record its slice is a cache hit with no delta, and
    /// nothing else in the stream says that the boundary's primitives
    /// changed in between. The slice's capture id says it.
    #[test]
    fn a_capture_made_without_a_slice_names_the_hit_that_replays_it() {
        use crate::layout::Transform2D;

        let boundary = ten_px_rect_boundary();
        let size = Size::new(10.0, 10.0);
        let at_rest = root_slice_under(&boundary, Transform2D::IDENTITY);
        assert_eq!(
            root_slice_under(&boundary, Transform2D::IDENTITY).capture_id,
            at_rest.capture_id
        );

        // Moved by 100 px and blurred: a re-capture, and no slice.
        let moved = Transform2D::translate(100.0, 0.0);
        let mut blurred = RenderContext::new();
        blurred.with_blur(4.0, |scope| {
            scope.with_transform(moved, |inner| boundary.render(inner, size));
        });
        assert!(blurred.boundary_slices().is_empty());

        // Still moved, no longer blurred: a cache hit of the blurred
        // frame's capture.
        let after = root_slice_under(&boundary, moved);
        assert!(after.cache_hit);
        assert_eq!(after.replay_delta, None);
        assert_ne!(
            after.capture_id, at_rest.capture_id,
            "the hit replays the capture made inside the blur, not the one at rest"
        );
        assert_eq!(
            root_slice_under(&boundary, moved).capture_id,
            after.capture_id,
            "and keeps naming it"
        );
    }

    /// PF-1 route (d): a cache-valid boundary whose ancestor transform
    /// changed by more than a translation (an animated scale or rotation)
    /// cannot be replayed. Its captured primitives sit under the old
    /// transform, and a `cache_hit = true` slice promises the renderer
    /// the bytes it already retained, so the renderer would keep drawing
    /// the boundary at its captured scale. It is captured again under the
    /// current transform, as a `cache_hit = false` slice of a new capture.
    #[test]
    fn a_boundary_under_a_changed_scale_or_rotation_recaptures() {
        use crate::layout::Transform2D;

        let boundary = ten_px_rect_boundary();
        let at_rest = Transform2D::translate(100.0, 0.0);
        let captured = root_slice_under(&boundary, at_rest);
        assert!(root_slice_under(&boundary, at_rest).cache_hit);

        let mut previous = captured;
        for (what, outer) in [
            ("scaled", at_rest.then(&Transform2D::scale(2.0, 2.0))),
            (
                "scaled further",
                at_rest.then(&Transform2D::scale(3.0, 3.0)),
            ),
            ("rotated", at_rest.then(&Transform2D::rotate(0.5))),
        ] {
            let ctx = record_at_root_under(&boundary, outer);
            let slice = ctx.boundary_slices()[0];
            assert!(!slice.cache_hit, "{what}: a re-capture, not a replay");
            assert_eq!(slice.replay_delta, None, "{what}");
            assert_ne!(slice.capture_id, previous.capture_id, "{what}");
            assert_eq!(
                boundary.cache.borrow().captured_transform,
                outer,
                "{what}: captured under the current transform"
            );
            let Primitive::Rect(rect) = &ctx.primitives()[slice.start] else {
                panic!("{what}: expected the boundary's rect");
            };
            assert_eq!(
                rect.world_bounds(),
                outer.transform_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0)),
                "{what}: the emitted rect sits under the current transform"
            );

            // The transform holds still: an ordinary hit of that capture.
            let settled = root_slice_under(&boundary, outer);
            assert!(settled.cache_hit, "{what}: settled");
            assert_eq!(settled.capture_id, slice.capture_id, "{what}: settled");
            previous = slice;
        }
    }

    /// A container for the viewport tests: a 10x10 rect of its own at the
    /// origin, and a child 100 px to its right that it draws through
    /// `Element::render_culled`, as every container draws its children.
    struct RectWithCulledChild {
        id: ElementId,
        dirty: DirtyFlags,
        child: EmitDynRect,
    }

    impl RectWithCulledChild {
        const SIZE: Size = Size::new(110.0, 10.0);

        fn new() -> Self {
            Self {
                id: ElementId::new(),
                dirty: DirtyFlags::default(),
                child: ten_px_rect_child(),
            }
        }
    }

    impl Element for RectWithCulledChild {
        fn layout(&mut self, _: BoxConstraints, _: &mut LayoutCtx) -> Size {
            Self::SIZE
        }
        fn render(&self, ctx: &mut RenderContext, _: Size) {
            ctx.fill_rect(
                Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
                crate::style::Color::RED,
            );
            ctx.with_transform(Transform2D::translate(100.0, 0.0), |inner| {
                self.child.render_culled(inner, Size::new(10.0, 10.0));
            });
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

    /// A 10x10 rect at its own origin.
    fn ten_px_rect_child() -> EmitDynRect {
        EmitDynRect(
            ElementId::new(),
            DirtyFlags::default(),
            Arc::new(std::sync::Mutex::new(Rect::from_xywh(0.0, 0.0, 10.0, 10.0))),
        )
    }

    /// The viewport the live `ViewContainer` gives the recorder for a
    /// 200x100 window.
    fn window_viewport() -> crate::layout::Viewport {
        crate::layout::Viewport::new(Rect::from_xywh(0.0, 0.0, 200.0, 100.0))
    }

    /// PF-17, the viewport sibling: the recorder's viewport is the window,
    /// and a container skips a child outside it. A capture is valid
    /// wherever the boundary is translated to and whatever the window's
    /// size becomes, so it must hold that child: it is made with no
    /// viewport at all.
    #[test]
    fn a_capture_holds_the_child_the_recorders_viewport_would_cull() {
        let size = RectWithCulledChild::SIZE;
        // The container's own rect at x 190..200, in the window; its child
        // at 290..300, past the window and the margin around it.
        let out = Transform2D::translate(190.0, 0.0);

        // With no boundary around it the child is culled.
        let mut bare = RenderContext::with_viewport(window_viewport());
        bare.with_transform(out, |inner| {
            RectWithCulledChild::new().render(inner, size);
        });
        assert_eq!(bare.len(), 1);
        assert_eq!(bare.cull_stats().culled_elements, 1);

        let boundary =
            RepaintBoundaryElement::for_test(ElementNode::new(RectWithCulledChild::new()));
        let mut captured = RenderContext::with_viewport(window_viewport());
        captured.with_transform(out, |inner| boundary.render(inner, size));
        let capture = captured.boundary_slices()[0];
        assert!(!capture.cache_hit);
        assert_eq!(
            boundary.cache.borrow().primitives.len(),
            2,
            "the capture holds the child that lies outside the window"
        );
        assert_eq!(capture.end - capture.start, 2);

        // Slid into view: the same capture, replayed under the move.
        let mut moved = RenderContext::with_viewport(window_viewport());
        boundary.render(&mut moved, size);
        let hit = moved.boundary_slices()[0];
        assert!(hit.cache_hit);
        assert_eq!(hit.capture_id, capture.capture_id);
        let delta = hit
            .replay_delta
            .expect("a moved boundary's hit has a delta");
        assert!(delta.is_translate_only());
        assert!((delta.tx() + 190.0).abs() < 1e-4 && delta.ty().abs() < 1e-4);
        assert_eq!(hit.end - hit.start, 2, "both rects are replayed");
    }

    /// Only the capture is made with no viewport. The recorder has its own
    /// back afterwards: what is drawn after the boundary, outside the
    /// window, is culled as before.
    #[test]
    fn the_recorders_viewport_is_back_after_a_capture() {
        let window = window_viewport();
        let boundary =
            RepaintBoundaryElement::for_test(ElementNode::new(RectWithCulledChild::new()));
        let mut ctx = RenderContext::with_viewport(window);
        boundary.render(&mut ctx, RectWithCulledChild::SIZE);
        assert!(!ctx.boundary_slices()[0].cache_hit, "a capture");
        assert_eq!(ctx.len(), 2);
        assert_eq!(ctx.viewport().bounds, window.bounds);
        assert_eq!(ctx.viewport().margin, window.margin);

        let sibling = ten_px_rect_child();
        ctx.with_transform(Transform2D::translate(500.0, 0.0), |inner| {
            sibling.render_culled(inner, Size::new(10.0, 10.0));
        });
        assert_eq!(ctx.len(), 2, "the sibling outside the window drew nothing");
        assert_eq!(ctx.cull_stats().culled_elements, 1);
    }
}

#[cfg(test)]
#[path = "repaint_boundary/tests/layout_memo.rs"]
mod layout_memo_tests;
