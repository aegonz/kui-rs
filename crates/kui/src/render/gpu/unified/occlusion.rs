//! Conservative occlusion region for CPU-side overdraw culling.
//!
//! Pattern: Chromium viz's `OcclusionCuller`
//! (`components/viz/service/display/occlusion_culler.cc:305`
//! `RemoveOverdrawQuads`).
//!
//! Maintains a small, bounded set of axis-aligned rectangles
//! representing the union of opaque content already seen by a
//! front-to-back walk over a frame's primitives. Capped at
//! `MAX_OCCLUDER_COMPLEXITY = 8` rectangles to keep [`OcclusionRegion::contains`]
//! and [`OcclusionRegion::intersects`] fast — beyond that, the gain in
//! occlusion fidelity is swamped by the cost of the containment check,
//! which is itself O(N²) in the worst case (sub-rect splitting per
//! region rect).
//!
//! Correctness invariant: **`contains` must never return `true` for a
//! rect that is not actually fully covered.** A false positive would
//! cause a culling pass to drop a visible primitive, producing a hole
//! on screen. False negatives are fine — they just miss an occlusion
//! opportunity. [`OcclusionRegion::add`] must therefore receive only
//! fully opaque rectangles; callers guard that with
//! [`crate::render::primitives::Primitive::is_opaque`].
//!
//! Phase B.6 of the GPU rendering efficiency plan. Wired into
//! `UnifiedRenderer` via `render_passes`: `remove_occluded` is called
//! before batching on non-boundary-slice frames (skipped when boundary
//! slices are present to avoid invalidating their index ranges).

#![allow(dead_code)]

use std::borrow::Cow;

use smallvec::{SmallVec, smallvec};

use crate::layout::Rect;
use crate::render::primitives::Primitive;

/// Maximum number of opaque rectangles retained in the region. Matches
/// Chromium's default complexity cap. Beyond this point [`OcclusionRegion::add`]
/// simplifies the region (drops the smallest rect) to keep
/// [`OcclusionRegion::contains`] / [`OcclusionRegion::intersects`] cheap.
const MAX_OCCLUDER_COMPLEXITY: usize = 8;

/// Bounded set of axis-aligned opaque rectangles. See module docs.
#[derive(Debug, Default, Clone)]
pub struct OcclusionRegion {
    rects: SmallVec<[Rect; MAX_OCCLUDER_COMPLEXITY]>,
}

impl OcclusionRegion {
    /// Create an empty region.
    #[inline]
    pub fn new() -> Self {
        Self {
            rects: SmallVec::new(),
        }
    }

    /// Number of rectangles currently retained. Bounded by
    /// [`MAX_OCCLUDER_COMPLEXITY`].
    #[inline]
    pub fn len(&self) -> usize {
        self.rects.len()
    }

    /// True iff the region holds no rectangles.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// True iff every pixel covered by `query` is also covered by the
    /// union of region rectangles.
    ///
    /// **Conservative — never reports `true` for a partially-uncovered
    /// query.** Algorithm: maintain a `SmallVec` of "remaining" sub-
    /// rectangles, starting with `[query]`. For each region rect, walk
    /// the remaining list and replace each entry with the result of
    /// `entry.subtract(region_rect)` (up to four strips per entry).
    /// If the remaining list becomes empty, the query is fully covered.
    ///
    /// An empty query is trivially "covered" (no pixels to cover).
    ///
    /// Worst-case work: for an N-rect region, the remaining list can
    /// quadruple at each step, so up to `4^N` sub-rectangles. With
    /// `N ≤ MAX_OCCLUDER_COMPLEXITY = 8` and most queries terminating
    /// early (one rect already covering them), the steady-state cost is
    /// closer to N ≈ 1–2 evaluations.
    pub fn contains(&self, query: Rect) -> bool {
        if query.is_empty() {
            return true;
        }
        if self.rects.is_empty() {
            return false;
        }
        // Fast path: any single rect already covers the query.
        if self.rects.iter().any(|r| r.contains_rect(&query)) {
            return true;
        }
        // General case: subtract every region rect from the remaining
        // uncovered sub-rectangles. Heap allocations are unlikely
        // because the per-step branching is dominated by the first one
        // or two cuts.
        let mut remaining: SmallVec<[Rect; 16]> = smallvec![query];
        for r in &self.rects {
            let mut next: SmallVec<[Rect; 16]> = SmallVec::new();
            for piece in remaining.drain(..) {
                next.extend(piece.subtract(*r));
            }
            remaining = next;
            if remaining.is_empty() {
                return true;
            }
        }
        remaining.is_empty()
    }

    /// True iff `query` overlaps any rectangle in the region.
    ///
    /// Independent of [`Self::contains`] — a query may intersect the
    /// region without being fully contained (it's only partially
    /// covered).
    #[inline]
    pub fn intersects(&self, query: Rect) -> bool {
        self.rects.iter().any(|r| r.intersects(&query))
    }

    /// Add an opaque rectangle to the region.
    ///
    /// Skips the addition if `rect` is already fully covered by the
    /// region (no information added). Simplifies the region first if
    /// the cap would be exceeded — keeps the `MAX_OCCLUDER_COMPLEXITY -
    /// 1` largest rectangles and drops the rest. The smallest rect is a
    /// proxy for "covers the least pixels" — the dropped rects still
    /// physically exist on the future frame, we just stop *tracking*
    /// them for occlusion purposes.
    pub fn add(&mut self, rect: Rect) {
        // Degenerate rect: nothing to track.
        if rect.is_empty() {
            return;
        }
        // Already covered — adding would be wasted work and could push
        // a more-useful rect off the back during a later simplify.
        if self.contains(rect) {
            return;
        }
        // Make room if at the cap.
        if self.rects.len() >= MAX_OCCLUDER_COMPLEXITY {
            self.simplify();
        }
        self.rects.push(rect);
    }

    /// Drop rectangles to fit under the complexity cap. Heuristic:
    /// sort by area descending, keep the `MAX_OCCLUDER_COMPLEXITY - 1`
    /// largest (leaves room for one fresh entry from [`Self::add`]).
    /// The dropped rectangles' coverage is forgotten; future
    /// containment queries against pixels they covered will return
    /// `false`, which is the safe direction (no false positives).
    fn simplify(&mut self) {
        self.rects.sort_by(|a, b| {
            b.size
                .area()
                .partial_cmp(&a.size.area())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        self.rects.truncate(MAX_OCCLUDER_COMPLEXITY - 1);
    }
}

/// Remove primitives that are fully occluded by an opaque primitive
/// drawn in front of them in the painter's-order stream.
///
/// Walks `prims` in reverse-submission order (front to back).
/// Maintains an [`OcclusionRegion`] of opaque content seen so far. For
/// each primitive, in front-to-back order:
/// - If the primitive sits at or before any `BackdropBlur` in the
///   stream, **keep** it unconditionally. The blur samples the pixels
///   behind it; dropping a primitive that contributes to those pixels
///   would change what the blur reads. Conservative protection: every
///   primitive with index `≤ max_backdrop_blur_index` is exempt from
///   culling and is not added to the occlusion region.
/// - Otherwise, if the primitive's bounds are fully contained in the
///   region, **drop** the primitive entirely.
/// - Otherwise, **keep** the primitive. If the primitive
///   [is opaque](crate::render::primitives::Primitive::is_opaque), add
///   its bounds to the region for the rest of the walk.
///
/// **Group handling — bounds-only, no recursion into children.** A
/// `Primitive::Group` is treated as a leaf for both directions:
/// 1. We never split children out of the group when deciding what to
///    cull. The group's cached AABB (already the union of children,
///    intersected with any clip) is the only thing the algorithm
///    looks at.
/// 2. A group is only treated as an occluder if its top-level
///    [`Primitive::is_opaque`] returns `true` — i.e. it has no clip,
///    no effect, and every child is opaque (see
///    `GroupPrimitive::is_opaque`).
///
/// Trade-off: this is correctness-safe but slightly less aggressive
/// than a recursive walk. A fully-opaque group's interior rects could
/// individually shadow things behind it; we only credit the union.
/// A non-opaque group still has interior opaque rects we could in
/// principle use as occluders, but recursion would have to model the
/// group's clip + effects (opacity, blur, mask, shader) correctly to
/// stay sound — those are the cases that produce visible artifacts
/// when mishandled, so the simpler bounds-only treatment is the
/// conservative default. Revisit if profiling shows the fidelity gap
/// matters on realistic scenes.
///
/// Borrows the input and returns [`Cow::Borrowed`] when nothing is
/// culled — the common case pays zero clones and zero allocations
/// (audit E6; the previous owned-`Vec` signature forced the caller to
/// deep-clone the whole display list every frame just to call this).
/// When at least one primitive IS occluded, returns [`Cow::Owned`]
/// with the kept primitives cloned in original submission order. Does
/// not reorder. Bounds are read via [`Primitive::bounds`] — a
/// primitive whose bounds are `None` (currently only `Text`) is never
/// dropped (we treat unknown bounds as "potentially everywhere") and
/// never adds to the region.
pub fn remove_occluded(prims: &[Primitive]) -> Cow<'_, [Primitive]> {
    if prims.is_empty() {
        return Cow::Borrowed(prims);
    }
    // Highest index at which a BackdropBlur appears. Every primitive
    // at index `≤ max_blur_idx` is protected from culling.
    let max_blur_idx = prims
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, p)| matches!(p, Primitive::BackdropBlur(_)).then_some(i));

    // Indices to drop, collected in DESCENDING order by the reverse
    // walk. Stays unallocated on the (overwhelmingly common) frame
    // where nothing is fully occluded.
    let mut dropped: Vec<usize> = Vec::new();
    let mut region = OcclusionRegion::new();

    for i in (0..prims.len()).rev() {
        let protected = max_blur_idx.is_some_and(|b| i <= b);
        if protected {
            continue;
        }
        let Some(bounds) = prims[i].bounds() else {
            // Bounds unknown (e.g. Text) — keep, and don't add to
            // region (we can't claim it covers anything specific).
            continue;
        };
        if region.contains(bounds) {
            dropped.push(i);
            continue;
        }
        if prims[i].is_opaque() {
            region.add(bounds);
        }
    }

    if dropped.is_empty() {
        return Cow::Borrowed(prims);
    }

    // `dropped` is descending; reverse-iterate for an ascending merge
    // against the enumerate walk.
    let mut drops = dropped.iter().rev().peekable();
    let mut kept: Vec<Primitive> = Vec::with_capacity(prims.len() - dropped.len());
    for (i, p) in prims.iter().enumerate() {
        if drops.peek() == Some(&&i) {
            drops.next();
            continue;
        }
        kept.push(p.clone());
    }
    Cow::Owned(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_rect_region_contains_smaller_rect() {
        let mut r = OcclusionRegion::new();
        r.add(Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
        assert!(r.contains(Rect::from_xywh(10.0, 10.0, 50.0, 50.0)));
    }

    #[test]
    fn single_rect_region_does_not_contain_overlap() {
        // Query partially extends past the region — must NOT report contained.
        let mut r = OcclusionRegion::new();
        r.add(Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
        assert!(!r.contains(Rect::from_xywh(50.0, 50.0, 100.0, 100.0)));
    }

    #[test]
    fn two_adjacent_rects_jointly_cover_their_union() {
        let mut r = OcclusionRegion::new();
        r.add(Rect::from_xywh(0.0, 0.0, 50.0, 100.0));
        r.add(Rect::from_xywh(50.0, 0.0, 50.0, 100.0));
        assert!(r.contains(Rect::from_xywh(0.0, 0.0, 100.0, 100.0)));
    }

    #[test]
    fn contains_returns_false_when_query_extends_outside_region() {
        let mut r = OcclusionRegion::new();
        r.add(Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
        // Extends to the right past the region.
        assert!(!r.contains(Rect::from_xywh(50.0, 50.0, 200.0, 25.0)));
    }

    #[test]
    fn contains_empty_query_is_trivially_true() {
        // Even an empty region "contains" a zero-area rect — there are
        // no pixels to cover. This keeps the algorithm well-defined at
        // boundary conditions.
        let r = OcclusionRegion::new();
        assert!(r.contains(Rect::from_xywh(0.0, 0.0, 0.0, 0.0)));
    }

    #[test]
    fn contains_against_empty_region_is_false_for_nonempty_query() {
        let r = OcclusionRegion::new();
        assert!(!r.contains(Rect::from_xywh(0.0, 0.0, 10.0, 10.0)));
    }

    #[test]
    fn intersects_independently_of_contains() {
        // Partial overlap: not contained, but intersects.
        let mut r = OcclusionRegion::new();
        r.add(Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
        let query = Rect::from_xywh(50.0, 50.0, 100.0, 100.0);
        assert!(r.intersects(query));
        assert!(!r.contains(query));
    }

    #[test]
    fn intersects_disjoint_query_is_false() {
        let mut r = OcclusionRegion::new();
        r.add(Rect::from_xywh(0.0, 0.0, 50.0, 50.0));
        assert!(!r.intersects(Rect::from_xywh(100.0, 100.0, 50.0, 50.0)));
    }

    #[test]
    fn add_skips_rect_already_fully_covered() {
        let mut r = OcclusionRegion::new();
        r.add(Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
        // Adding a fully-contained smaller rect must not grow the region.
        r.add(Rect::from_xywh(10.0, 10.0, 50.0, 50.0));
        assert_eq!(r.len(), 1);
    }

    #[test]
    fn add_skips_empty_rect() {
        let mut r = OcclusionRegion::new();
        r.add(Rect::from_xywh(0.0, 0.0, 0.0, 0.0));
        assert!(r.is_empty());
    }

    #[test]
    fn cap_at_8_simplifies_when_overflow() {
        let mut r = OcclusionRegion::new();
        // Add 15 disjoint rectangles of increasing size — every add is
        // a genuinely new rect (not already covered), so without
        // simplification the region would grow to 15.
        for i in 0..15 {
            let side = (i + 1) as f32 * 10.0;
            r.add(Rect::from_xywh(i as f32 * 200.0, 0.0, side, side));
        }
        assert!(
            r.len() <= MAX_OCCLUDER_COMPLEXITY,
            "expected ≤ {MAX_OCCLUDER_COMPLEXITY} rects after overflow, got {}",
            r.len()
        );
    }

    #[test]
    fn simplify_keeps_largest_rectangles() {
        // After overflow, the largest rectangles must survive — they
        // contribute the most occlusion. The smallest must be dropped.
        let mut r = OcclusionRegion::new();
        // 9 distinct rectangles; areas 100, 400, 900, ..., 8100.
        for i in 1..=9 {
            let side = i as f32 * 10.0;
            r.add(Rect::from_xywh(i as f32 * 1000.0, 0.0, side, side));
        }
        assert!(r.len() <= MAX_OCCLUDER_COMPLEXITY);
        // Largest rectangle (side 90, area 8100) must still be present.
        let largest_present = r
            .rects
            .iter()
            .any(|x| (x.size.area() - 8100.0).abs() < 1e-3);
        assert!(largest_present, "simplify must keep the largest rect");
        // Smallest rectangle (side 10, area 100) must have been dropped.
        let smallest_present = r.rects.iter().any(|x| (x.size.area() - 100.0).abs() < 1e-3);
        assert!(!smallest_present, "simplify must drop the smallest rect");
    }

    // ---------- remove_occluded (Task B.6.2) ----------

    use crate::layout::{CornerRadii, Point};
    use crate::render::primitives::{BackdropBlurPrimitive, RectPrimitive, TextPrimitive};
    use crate::style::Color;

    /// Build an opaque red filled rectangle at the given position / size.
    fn opaque_rect(x: f32, y: f32, w: f32, h: f32) -> Primitive {
        Primitive::Rect(RectPrimitive::new(Rect::from_xywh(x, y, w, h)).fill(Color::RED))
    }

    /// Build a translucent rect at the given position / size.
    fn translucent_rect(x: f32, y: f32, w: f32, h: f32) -> Primitive {
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(x, y, w, h)).fill(Color::rgba(255, 0, 0, 128)),
        )
    }

    #[test]
    fn empty_input_produces_empty_output() {
        let filtered = remove_occluded(&[]);
        assert!(filtered.is_empty());
    }

    /// Audit E6: when nothing is fully occluded — the overwhelmingly
    /// common frame — the result must be `Cow::Borrowed` over the very
    /// same slice, with zero primitive clones. Pointer identity pins
    /// the zero-copy contract.
    #[test]
    fn no_occlusion_returns_borrowed_input_without_cloning() {
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),
            opaque_rect(100.0, 0.0, 50.0, 50.0),
            translucent_rect(0.0, 100.0, 50.0, 50.0),
        ];
        let filtered = remove_occluded(&prims);
        assert!(
            matches!(filtered, Cow::Borrowed(_)),
            "disjoint primitives must come back Cow::Borrowed, got an owned copy"
        );
        assert!(
            std::ptr::eq(filtered.as_ptr(), prims.as_ptr()),
            "borrowed result must alias the input slice"
        );
    }

    /// When something IS dropped, the result is an owned compaction —
    /// and only then.
    #[test]
    fn occlusion_returns_owned_compaction_only_when_dropping() {
        let prims = vec![
            opaque_rect(10.0, 10.0, 50.0, 50.0), // behind, fully covered
            opaque_rect(0.0, 0.0, 100.0, 100.0), // front cover
        ];
        let filtered = remove_occluded(&prims);
        assert!(
            matches!(filtered, Cow::Owned(_)),
            "a culled frame must produce an owned compacted copy"
        );
        assert_eq!(filtered.len(), 1);
    }

    #[test]
    fn fully_occluded_opaque_primitive_is_dropped() {
        // Submission order: [P1 small, P2 big-covering-P1].
        // Painter's order: P1 drawn first, then P2 paints over it.
        // Front-to-back walk: P2 first → add to region. Then P1 →
        // fully inside region → drop.
        let prims = vec![
            opaque_rect(10.0, 10.0, 50.0, 50.0), // P1: smaller, behind
            opaque_rect(0.0, 0.0, 100.0, 100.0), // P2: bigger, in front
        ];
        let filtered = remove_occluded(&prims);
        assert_eq!(filtered.len(), 1);
        // Only P2 remains.
        if let Primitive::Rect(r) = &filtered[0] {
            assert_eq!(r.bounds, Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
        } else {
            panic!("expected Rect primitive, got {:?}", filtered[0]);
        }
    }

    #[test]
    fn partial_occlusion_keeps_both() {
        // v1 doesn't quad-split — partial occlusion keeps both whole.
        let prims = vec![
            opaque_rect(0.0, 0.0, 100.0, 100.0),
            opaque_rect(50.0, 50.0, 100.0, 100.0),
        ];
        let filtered = remove_occluded(&prims);
        assert_eq!(filtered.len(), 2);
    }

    #[test]
    fn translucent_does_not_occlude() {
        // Translucent in front does NOT cover the opaque behind it —
        // a translucent paint shows through to what's behind, so the
        // opaque rect must remain visible.
        let prims = vec![
            opaque_rect(0.0, 0.0, 100.0, 100.0),      // P1: opaque behind
            translucent_rect(0.0, 0.0, 100.0, 100.0), // P2: translucent in front
        ];
        let filtered = remove_occluded(&prims);
        assert_eq!(filtered.len(), 2);
    }

    #[test]
    fn translucent_in_front_does_not_contribute_to_region() {
        // Submission order: [opaque-behind-LARGE, translucent-LARGE,
        // opaque-front-SMALL].
        //
        // Front-to-back walk:
        //   - opaque-front-SMALL: not occluded → add to region.
        //   - translucent-LARGE: not opaque, doesn't add to region;
        //     bounds aren't fully covered by the small front rect.
        //   - opaque-behind-LARGE: must be checked only against the
        //     small front rect (translucent contributed nothing). Not
        //     fully covered → kept.
        //
        // All three survive. The point: even though the translucent
        // covers the opaque-behind geometrically, it doesn't get to
        // occlude it.
        let prims = vec![
            opaque_rect(0.0, 0.0, 200.0, 200.0), // P1: opaque, large, behind
            translucent_rect(0.0, 0.0, 200.0, 200.0), // P2: covers P1, translucent
            opaque_rect(0.0, 0.0, 100.0, 100.0), // P3: opaque, small, in front
        ];
        let filtered = remove_occluded(&prims);
        assert_eq!(filtered.len(), 3);
    }

    #[test]
    fn primitive_behind_backdrop_blur_is_kept_even_if_occluded() {
        // Submission order: [opaque-small, BackdropBlur, opaque-big].
        // BackdropBlur samples the framebuffer behind it; everything
        // at or before its index must be preserved even if technically
        // covered.
        let prims = vec![
            opaque_rect(10.0, 10.0, 50.0, 50.0), // P0: behind blur
            Primitive::BackdropBlur(BackdropBlurPrimitive::new(
                Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
                CornerRadii::ZERO,
                8.0,
            )), // P1: the blur
            opaque_rect(0.0, 0.0, 100.0, 100.0), // P2: in front
        ];
        let filtered = remove_occluded(&prims);
        // All three kept — P0 and P1 are protected, P2 is in front.
        assert_eq!(filtered.len(), 3);
    }

    #[test]
    fn primitive_after_backdrop_blur_is_subject_to_normal_culling() {
        // After the last BackdropBlur, normal culling resumes. P3 (in
        // front of P2, both after the blur) should occlude P2.
        let prims = vec![
            Primitive::BackdropBlur(BackdropBlurPrimitive::new(
                Rect::from_xywh(0.0, 0.0, 200.0, 200.0),
                CornerRadii::ZERO,
                8.0,
            )), // P0: blur
            opaque_rect(10.0, 10.0, 50.0, 50.0), // P1: small, after blur
            opaque_rect(0.0, 0.0, 100.0, 100.0), // P2: big, in front of P1, after blur
        ];
        let filtered = remove_occluded(&prims);
        // P0 protected (at blur index). P2 covers P1 → P1 dropped.
        assert_eq!(filtered.len(), 2);
        assert!(matches!(filtered[0], Primitive::BackdropBlur(_)));
        if let Primitive::Rect(r) = &filtered[1] {
            assert_eq!(r.bounds, Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
        } else {
            panic!("expected Rect primitive in slot 1, got {:?}", filtered[1]);
        }
    }

    #[test]
    fn unknown_bounds_primitive_is_never_dropped_and_does_not_occlude() {
        // Text has `bounds() == None` — we can't know what it covers
        // without measurement. Conservative: never drop, never add to
        // region.
        let prims = vec![
            opaque_rect(0.0, 0.0, 100.0, 100.0), // would normally be dropped
            Primitive::Text(TextPrimitive::new("x", Point::new(50.0, 50.0))), // text, unknown bounds
            opaque_rect(0.0, 0.0, 100.0, 100.0),                              // in-front opaque
        ];
        let filtered = remove_occluded(&prims);
        // Front opaque adds to region. Text is unknown — kept, region
        // unchanged. Front-opaque-behind is *covered* by the topmost
        // rect (same bounds, drawn after) → it should be dropped.
        // Result: text + topmost rect.
        assert_eq!(filtered.len(), 2);
    }

    #[test]
    fn group_handled_by_bounds_only_not_recursed() {
        // Group bounds-only treatment (documented on remove_occluded).
        // We treat the group's cached AABB as its only occluder /
        // occludee surface — we don't recurse into children.
        //
        // Construct: a group with two opaque children whose union is
        // (0,0,100,100). The group itself, by its top-level
        // is_opaque() rule, is opaque iff has-no-clip AND
        // has-no-effect AND every-child-opaque. Test with such a
        // group followed by a child-sized rect that the group's AABB
        // covers — the rect must be dropped (group occludes by
        // bounds).
        use crate::render::primitives::GroupPrimitive;
        let child_a = opaque_rect(0.0, 0.0, 50.0, 100.0);
        let child_b = opaque_rect(50.0, 0.0, 50.0, 100.0);
        let group = Primitive::Group(GroupPrimitive::with_primitives(vec![child_a, child_b]));
        let prims = vec![
            opaque_rect(10.0, 10.0, 30.0, 30.0), // behind, covered by group's AABB
            group,                               // in front; opaque group covers (0,0,100,100)
        ];
        let filtered = remove_occluded(&prims);
        // Behind rect is fully inside group's bounds → drop.
        assert_eq!(filtered.len(), 1);
        assert!(matches!(filtered[0], Primitive::Group(_)));
    }

    #[test]
    fn submission_order_is_preserved_for_kept_primitives() {
        // The output must keep the painter's-order of the survivors.
        let prims = vec![
            opaque_rect(0.0, 0.0, 50.0, 50.0),   // P0: kept
            opaque_rect(100.0, 0.0, 50.0, 50.0), // P1: kept
            opaque_rect(0.0, 100.0, 50.0, 50.0), // P2: kept
        ];
        let filtered = remove_occluded(&prims);
        assert_eq!(filtered.len(), 3);
        // P0 still first, P1 second, P2 third.
        if let Primitive::Rect(r) = &filtered[0] {
            assert_eq!(r.bounds.origin, Point::new(0.0, 0.0));
        }
        if let Primitive::Rect(r) = &filtered[1] {
            assert_eq!(r.bounds.origin, Point::new(100.0, 0.0));
        }
        if let Primitive::Rect(r) = &filtered[2] {
            assert_eq!(r.bounds.origin, Point::new(0.0, 100.0));
        }
    }
}
