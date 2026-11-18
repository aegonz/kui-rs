//! Damage tracking for partial repaint decisions.
//!
//! Damage stays correctness-first. Full-window damage is the fallback whenever
//! the framework cannot prove a smaller region is valid, and primitive-level
//! partial damage must use effect-expanded bounds.

mod primitives;

pub use primitives::PrimitiveDamageTracker;
#[cfg(feature = "incremental-oracle")]
pub(crate) use primitives::oracle_primitive_damage;
pub(crate) use primitives::text_damage_bounds;

use crate::layout::{Rect, Size};
use crate::metrics::metrics;

/// Reasons a frame required full-viewport damage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullDamageReason {
    /// Caller did not specify a more precise reason.
    Unspecified,
    /// The retained frame has no previous contents.
    InitialFrame,
    /// Window or surface size changed.
    Resize,
    /// Reconciliation rebuilt or replaced tree structure.
    Rebuild,
    /// Layout geometry changed.
    Layout,
    /// Input requested conservative full repaint.
    Input,
    /// Paint changed without rebuild or layout.
    Paint,
    /// Accessibility metadata changed without a narrower paint region.
    Accessibility,
    /// Pointer capture changed.
    Capture,
    /// The scale factor changed.
    ScaleFactor,
    /// Primitive diff hit a changed primitive without safe bounds.
    UnknownPrimitiveBounds,
    /// Text changed without a text measurer or atlas-safe sparse damage proof.
    TextChanged,
    /// Surface contents were invalidated.
    Surface,
    /// A frame callback or animation tick requested a repaint.
    FrameCallback,
    /// Sparse damage had too many independent rectangles.
    DamageRegionTooComplex,
    /// Sparse damage covered enough of the viewport that full damage is simpler.
    DamageRegionTooLarge,
    /// The window's background changed (`WindowHandle::set_background`).
    Background,
}

impl FullDamageReason {
    const fn bit(self) -> u64 {
        match self {
            Self::Unspecified => 1 << 0,
            Self::InitialFrame => 1 << 1,
            Self::Resize => 1 << 2,
            Self::Rebuild => 1 << 3,
            Self::Layout => 1 << 4,
            Self::Input => 1 << 5,
            Self::Paint => 1 << 6,
            Self::Accessibility => 1 << 7,
            Self::Capture => 1 << 8,
            Self::ScaleFactor => 1 << 9,
            Self::UnknownPrimitiveBounds => 1 << 10,
            Self::TextChanged => 1 << 11,
            Self::Surface => 1 << 12,
            Self::FrameCallback => 1 << 13,
            Self::DamageRegionTooComplex => 1 << 14,
            Self::DamageRegionTooLarge => 1 << 15,
            Self::Background => 1 << 16,
        }
    }
}

/// Compact set of full-damage reasons for diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FullDamageReasons {
    bits: u64,
}

impl FullDamageReasons {
    /// Empty reason set.
    pub const EMPTY: Self = Self { bits: 0 };

    /// Build a set containing one reason.
    #[inline]
    pub const fn one(reason: FullDamageReason) -> Self {
        Self { bits: reason.bit() }
    }

    /// Raw bits for metrics and tracing.
    #[inline]
    pub const fn bits(self) -> u64 {
        self.bits
    }

    /// Returns true when no full-damage reason was recorded.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.bits == 0
    }

    /// Returns true when `reason` is present.
    #[inline]
    pub const fn contains(self, reason: FullDamageReason) -> bool {
        self.bits & reason.bit() != 0
    }

    /// Add one full-damage reason.
    #[inline]
    pub fn insert(&mut self, reason: FullDamageReason) {
        self.bits |= reason.bit();
    }

    /// Merge another set into this one.
    #[inline]
    pub fn union_assign(&mut self, other: Self) {
        self.bits |= other.bits;
    }
}

/// Maximum sparse rects retained before promoting to full damage.
pub const MAX_SPARSE_RECTS: usize = 32;

/// Sparse-area threshold for promoting damage to full viewport.
pub const FULL_DAMAGE_AREA_RATIO: f32 = 0.70;

/// Maximum area inflation tolerated when coalescing two overlapping or
/// touching damage rects.
///
/// Two rects merge only when their union bounding box is at most this
/// multiple of the sum of their individual areas. A genuine blob of
/// overlapping/adjacent rects has `union ≈ sum`, so it still merges.
/// Perpendicular strips (e.g. a chart crosshair: a full-width horizontal
/// bar crossing a full-height vertical bar) have `union ≫ sum`, so they
/// stay separate — preventing their bounding box from spanning the whole
/// viewport and falsely tripping full-damage promotion in
/// [`DamageRegion::normalize_for_viewport`].
const COALESCE_MAX_WASTE: f32 = 2.0;

/// Multi-rectangle damage accumulator.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DamageRegion {
    rects: Vec<Rect>,
    full_reasons: FullDamageReasons,
    coalesced_rects: u64,
}

impl DamageRegion {
    /// Create an empty damage region.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return true when no repaint damage is pending.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// Return sparse damage rectangles.
    #[inline]
    pub fn rects(&self) -> &[Rect] {
        &self.rects
    }

    /// Return the current accumulated damage bounding rectangle.
    #[inline]
    pub fn rect(&self) -> Option<Rect> {
        self.bounding_rect()
    }

    /// Return the current accumulated damage bounding rectangle.
    pub fn bounding_rect(&self) -> Option<Rect> {
        let mut rects = self.rects.iter().copied();
        let first = rects.next()?;
        Some(rects.fold(first, |combined, rect| combined.union(&rect)))
    }

    /// Mark a rectangle as damaged.
    ///
    /// Coalesces inline only while the rect count stays within
    /// [`MAX_SPARSE_RECTS`]. Beyond that, the next
    /// [`Self::normalize_for_viewport`] is guaranteed to short-circuit
    /// to a full-damage mark anyway, so skipping the per-call O(n²)
    /// coalesce keeps the amortized cost of marking `N` rects at O(N)
    /// instead of O(N³). Stress workloads that mark 10 k+ small rects
    /// per frame (e.g. animated chart grids) used to spend seconds in
    /// this loop.
    pub fn mark_rect(&mut self, rect: Rect) {
        if !is_valid_damage_rect(rect) {
            return;
        }

        self.rects.push(rect);
        if self.rects.len() <= MAX_SPARSE_RECTS {
            self.coalesce_overlaps();
        }
    }

    /// Mark the whole viewport as damaged.
    #[inline]
    pub fn mark_full(&mut self, size: Size) {
        self.mark_full_with_reason(size, FullDamageReason::Unspecified);
    }

    /// Mark the whole viewport as damaged with a diagnostic reason.
    #[inline]
    pub fn mark_full_with_reason(&mut self, size: Size, reason: FullDamageReason) {
        metrics().inc_full_damage(reason);
        self.full_reasons.insert(reason);
        self.rects.clear();
        self.rects
            .push(Rect::from_xywh(0.0, 0.0, size.width, size.height));
    }

    /// Merge another damage region into this one.
    pub fn merge(&mut self, other: Self) {
        for rect in other.rects {
            self.mark_rect(rect);
        }
        self.full_reasons.union_assign(other.full_reasons);
        self.coalesced_rects = self.coalesced_rects.saturating_add(other.coalesced_rects);
    }

    /// Mark a rectangle plus an effect outset as damaged.
    ///
    /// Partial repaint callers must expand damage for pixels that can be
    /// affected outside the primitive's local bounds, such as shadows,
    /// Gaussian blur, and antialiasing fringes. Full-window callers can keep
    /// using [`Self::mark_full`].
    pub fn mark_rect_with_outset(&mut self, rect: Rect, outset: f32) {
        if !outset.is_finite() || outset <= 0.0 {
            self.mark_rect(rect);
            return;
        }

        self.mark_rect(Rect::from_xywh(
            rect.origin.x - outset,
            rect.origin.y - outset,
            rect.size.width + outset * 2.0,
            rect.size.height + outset * 2.0,
        ));
    }

    /// Intersect pending damage with a clipping rectangle.
    #[inline]
    pub fn intersect(&self, clip: Rect) -> Option<Rect> {
        self.bounding_rect()
            .and_then(|rect| rect.intersection(&clip))
    }

    /// Return damage rects intersected with a clipping rectangle.
    pub fn intersections(&self, clip: Rect) -> Vec<Rect> {
        self.rects
            .iter()
            .filter_map(|rect| rect.intersection(&clip))
            .collect()
    }

    /// Return full-damage reasons recorded for this region.
    #[inline]
    pub const fn full_reasons(&self) -> FullDamageReasons {
        self.full_reasons
    }

    /// Return true if this region was produced by a full-damage mark.
    #[inline]
    pub const fn is_full_damage(&self) -> bool {
        !self.full_reasons.is_empty()
    }

    /// Number of rect merges performed while normalizing this region.
    #[inline]
    pub const fn coalesced_rect_count(&self) -> u64 {
        self.coalesced_rects
    }

    /// Sum of sparse damage rect areas.
    pub fn sparse_area(&self) -> f32 {
        self.rects
            .iter()
            .map(|rect| rect.width() * rect.height())
            .sum()
    }

    /// Normalize sparse damage against a viewport.
    pub fn normalize_for_viewport(&mut self, viewport: Size) {
        if self.is_empty() {
            return;
        }

        let viewport_rect = Rect::from_xywh(0.0, 0.0, viewport.width, viewport.height);
        if !is_valid_damage_rect(viewport_rect) {
            self.clear();
            return;
        }

        if self.is_full_damage() {
            self.rects.clear();
            self.rects.push(viewport_rect);
            return;
        }

        // Fast-path: if `mark_rect` was called past the [`MAX_SPARSE_RECTS`]
        // threshold without coalescing, we already know we're going to
        // collapse to full damage. Skip the O(n²) `coalesce_overlaps`
        // pass on what may be tens of thousands of rects and mark the
        // whole viewport directly — `mark_full_with_reason` resets the
        // rect list to exactly the viewport rect. Without this, a
        // 30 k-primitive animated chart frame stalls for ~1.5 s here.
        if self.rects.len() > MAX_SPARSE_RECTS {
            self.mark_full_with_reason(viewport, FullDamageReason::DamageRegionTooComplex);
            return;
        }

        let mut clipped = Vec::with_capacity(self.rects.len());
        for rect in &self.rects {
            if let Some(rect) = rect.intersection(&viewport_rect) {
                clipped.push(rect);
            }
        }
        self.rects = clipped;
        self.coalesce_overlaps();

        if self.rects.is_empty() {
            return;
        }

        if self.rects.len() > MAX_SPARSE_RECTS {
            self.mark_full_with_reason(viewport, FullDamageReason::DamageRegionTooComplex);
            return;
        }

        let viewport_area = viewport.width * viewport.height;
        if viewport_area > 0.0 && self.sparse_area() / viewport_area >= FULL_DAMAGE_AREA_RATIO {
            self.mark_full_with_reason(viewport, FullDamageReason::DamageRegionTooLarge);
        }
    }

    /// Take and clear the current damage bounding rectangle.
    #[inline]
    pub fn take(&mut self) -> Option<Rect> {
        let rect = self.bounding_rect();
        if rect.is_some() {
            self.full_reasons = FullDamageReasons::EMPTY;
            self.rects.clear();
            self.coalesced_rects = 0;
        }
        rect
    }

    /// Clear all pending damage.
    #[inline]
    pub fn clear(&mut self) {
        self.rects.clear();
        self.full_reasons = FullDamageReasons::EMPTY;
        self.coalesced_rects = 0;
    }

    fn coalesce_overlaps(&mut self) {
        let mut changed = true;
        while changed {
            changed = false;
            'scan: for index in 0..self.rects.len() {
                for next in index + 1..self.rects.len() {
                    let a = self.rects[index];
                    let b = self.rects[next];
                    if !rects_overlap_or_touch(a, b) {
                        continue;
                    }
                    // Only merge when the union bounding box does not
                    // wastefully inflate the covered area. A blob of
                    // overlapping rects has `union ≈ sum` and still
                    // merges; perpendicular strips have `union ≫ sum`
                    // and stay separate so they don't false-trip
                    // full-damage promotion. See `COALESCE_MAX_WASTE`.
                    let union = a.union(&b);
                    let union_area = union.width() * union.height();
                    let sum_area = a.width() * a.height() + b.width() * b.height();
                    if union_area <= sum_area * COALESCE_MAX_WASTE {
                        self.rects[index] = union;
                        self.rects.swap_remove(next);
                        self.coalesced_rects = self.coalesced_rects.saturating_add(1);
                        changed = true;
                        break 'scan;
                    }
                }
            }
        }
    }
}

fn is_valid_damage_rect(rect: Rect) -> bool {
    rect.left().is_finite()
        && rect.top().is_finite()
        && rect.width().is_finite()
        && rect.height().is_finite()
        && rect.width() > 0.0
        && rect.height() > 0.0
}

fn rects_overlap_or_touch(a: Rect, b: Rect) -> bool {
    a.left() <= b.right() && a.right() >= b.left() && a.top() <= b.bottom() && a.bottom() >= b.top()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_region_is_empty() {
        assert!(DamageRegion::new().is_empty());
    }

    #[test]
    fn mark_rect_unions_damage() {
        let mut damage = DamageRegion::new();
        damage.mark_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0));
        damage.mark_rect(Rect::from_xywh(25.0, 5.0, 10.0, 15.0));

        assert_eq!(damage.rect(), Some(Rect::from_xywh(10.0, 5.0, 25.0, 25.0)));
        assert_eq!(damage.rects().len(), 1);
        assert_eq!(damage.coalesced_rect_count(), 1);
    }

    #[test]
    fn disjoint_rects_stay_sparse() {
        let mut damage = DamageRegion::new();
        let first = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let second = Rect::from_xywh(40.0, 40.0, 5.0, 5.0);

        damage.mark_rect(first);
        damage.mark_rect(second);

        assert_eq!(damage.rects(), &[first, second]);
        assert_eq!(damage.rect(), Some(first.union(&second)));
    }

    #[test]
    fn empty_rects_are_ignored() {
        let mut damage = DamageRegion::new();
        damage.mark_rect(Rect::from_xywh(0.0, 0.0, 0.0, 10.0));

        assert!(damage.is_empty());
    }

    #[test]
    fn mark_full_uses_viewport_size() {
        let mut damage = DamageRegion::new();
        damage.mark_full(Size::new(320.0, 200.0));

        assert_eq!(damage.rect(), Some(Rect::from_xywh(0.0, 0.0, 320.0, 200.0)));
        assert!(
            damage
                .full_reasons()
                .contains(FullDamageReason::Unspecified)
        );
    }

    #[test]
    fn mark_full_records_reason() {
        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(Size::new(10.0, 20.0), FullDamageReason::Layout);

        assert!(damage.is_full_damage());
        assert!(damage.full_reasons().contains(FullDamageReason::Layout));
    }

    #[test]
    fn mark_rect_with_outset_expands_effect_damage() {
        let mut damage = DamageRegion::new();
        damage.mark_rect_with_outset(Rect::from_xywh(20.0, 30.0, 40.0, 50.0), 6.0);

        assert_eq!(damage.rect(), Some(Rect::from_xywh(14.0, 24.0, 52.0, 62.0)));
    }

    #[test]
    fn mark_rect_with_invalid_outset_marks_original_rect() {
        let mut damage = DamageRegion::new();
        damage.mark_rect_with_outset(Rect::from_xywh(1.0, 2.0, 3.0, 4.0), f32::NAN);

        assert_eq!(damage.rect(), Some(Rect::from_xywh(1.0, 2.0, 3.0, 4.0)));
    }

    #[test]
    fn intersect_returns_overlap() {
        let mut damage = DamageRegion::new();
        damage.mark_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0));

        assert_eq!(
            damage.intersect(Rect::from_xywh(20.0, 0.0, 20.0, 20.0)),
            Some(Rect::from_xywh(20.0, 10.0, 10.0, 10.0))
        );
    }

    #[test]
    fn take_clears_damage() {
        let mut damage = DamageRegion::new();
        damage.mark_full(Size::new(10.0, 10.0));

        assert_eq!(damage.take(), Some(Rect::from_xywh(0.0, 0.0, 10.0, 10.0)));
        assert!(damage.is_empty());
        assert!(!damage.is_full_damage());
    }

    #[test]
    fn clear_removes_damage_and_reasons() {
        let mut damage = DamageRegion::new();
        damage.mark_full_with_reason(Size::new(10.0, 10.0), FullDamageReason::Resize);

        damage.clear();

        assert!(damage.is_empty());
        assert!(!damage.is_full_damage());
    }

    #[test]
    fn normalize_clips_sparse_rects_to_viewport() {
        let mut damage = DamageRegion::new();
        damage.mark_rect(Rect::from_xywh(-10.0, -10.0, 20.0, 20.0));
        damage.mark_rect(Rect::from_xywh(90.0, 90.0, 20.0, 20.0));

        damage.normalize_for_viewport(Size::new(100.0, 100.0));

        assert_eq!(
            damage.rects(),
            &[
                Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
                Rect::from_xywh(90.0, 90.0, 10.0, 10.0)
            ]
        );
    }

    #[test]
    fn too_many_sparse_rects_promote_to_full_damage() {
        let mut damage = DamageRegion::new();
        for index in 0..=MAX_SPARSE_RECTS {
            damage.mark_rect(Rect::from_xywh(index as f32 * 3.0, 0.0, 1.0, 1.0));
        }

        damage.normalize_for_viewport(Size::new(200.0, 100.0));

        assert!(damage.is_full_damage());
        assert!(
            damage
                .full_reasons()
                .contains(FullDamageReason::DamageRegionTooComplex)
        );
        assert_eq!(damage.rects(), &[Rect::from_xywh(0.0, 0.0, 200.0, 100.0)]);
    }

    #[test]
    fn large_sparse_area_promotes_to_full_damage() {
        let mut damage = DamageRegion::new();
        damage.mark_rect(Rect::from_xywh(0.0, 0.0, 80.0, 90.0));

        damage.normalize_for_viewport(Size::new(100.0, 100.0));

        assert!(damage.is_full_damage());
        assert!(
            damage
                .full_reasons()
                .contains(FullDamageReason::DamageRegionTooLarge)
        );
    }

    #[test]
    fn perpendicular_strips_stay_sparse_and_avoid_full_damage() {
        // A chart crosshair: a full-width horizontal bar crossing a
        // full-height vertical bar, overlapping only at the cross. Their
        // union bounding box spans ~100% of the viewport, but the covered
        // area is tiny (~1%). They must NOT coalesce into the bbox (which
        // would false-trip full-damage promotion) and must NOT promote to
        // full damage.
        let mut damage = DamageRegion::new();
        let viewport = Size::new(1000.0, 600.0);
        let horizontal = Rect::from_xywh(0.0, 298.0, 1000.0, 4.0);
        let vertical = Rect::from_xywh(498.0, 0.0, 4.0, 600.0);
        damage.mark_rect(horizontal);
        damage.mark_rect(vertical);

        damage.normalize_for_viewport(viewport);

        assert!(
            !damage.is_full_damage(),
            "perpendicular strips must not promote to full damage"
        );
        assert_eq!(
            damage.rects().len(),
            2,
            "perpendicular strips must stay as 2 separate rects, not coalesce to their bbox"
        );
        // The two strips survive intact (order-independent).
        assert!(damage.rects().contains(&horizontal));
        assert!(damage.rects().contains(&vertical));
    }

    #[test]
    fn overlapping_blob_still_coalesces() {
        // Two rects with ~80% overlap form a genuine blob: union ≈ sum, so
        // they must still merge into a single rect.
        let mut damage = DamageRegion::new();
        let first = Rect::from_xywh(100.0, 100.0, 100.0, 100.0);
        let second = Rect::from_xywh(110.0, 110.0, 100.0, 100.0);
        damage.mark_rect(first);
        damage.mark_rect(second);

        // `mark_rect` coalesces inline (≤ MAX_SPARSE_RECTS); normalize again
        // to confirm the merge survives the viewport pass too.
        damage.normalize_for_viewport(Size::new(1000.0, 600.0));

        assert_eq!(
            damage.rects().len(),
            1,
            "an overlapping blob (union ≈ sum) must coalesce to 1 rect"
        );
        assert_eq!(damage.rects()[0], first.union(&second));
        assert!(!damage.is_full_damage());
    }
}
