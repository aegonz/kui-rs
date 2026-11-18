//! Dirty flag tracking for element subtree invalidation.
//!
//! This module provides [`DirtyFlags`] which tracks whether an element needs
//! rebuild, layout, or paint. The reconciler uses these flags to skip clean
//! subtrees; Phase 4's retained primitive cache uses `needs_paint` to skip
//! re-emitting primitives for elements whose visual state hasn't changed.
//!
//! # Three independent axes
//!
//! Mirroring Flutter's `RenderObject` invariant (`rendering/object.dart`):
//!
//! - `needs_rebuild` — the view data backing this element changed; the
//!   reconciler must re-run `build()` for it.
//! - `needs_layout` — geometry may have changed; the layout pass must visit
//!   this element (and its layout ancestors).
//! - `needs_paint` — primitives produced by `render()` may have changed; the
//!   retained primitive cache must invalidate this element. Crucially, a
//!   pointer-move that only repositions a crosshair sets `needs_paint = true`
//!   while leaving `needs_layout = false` — the layout pass is skipped.
//!
//! Implications follow Flutter's conservative rule of thumb: **rebuild
//! implies layout implies paint**. The reverse is not true: a pure paint
//! invalidation (hover, focus ring, crosshair) leaves rebuild and layout
//! clean.
//!
//! # Architecture
//!
//! ```text
//! State change → mark_rebuild() / mark_layout() / mark_paint()
//!                            │
//!                            ▼
//!                Reconciler / layout walker traverses tree
//!                            │
//!                            ├─ Clean subtree?  → skip entirely
//!                            │
//!                            └─ Dirty subtree? → re-run dirty pass, clear flags
//! ```
//!
//! # Usage
//!
//! Elements that support dirty tracking embed `DirtyFlags` and implement
//! the `dirty_flags()` and `dirty_flags_mut()` methods from the `Element`
//! trait.
//!
//! ```ignore
//! struct MyElement {
//!     dirty: DirtyFlags,
//!     // ... other fields
//! }
//!
//! impl Element for MyElement {
//!     fn dirty_flags(&self) -> DirtyFlags {
//!         self.dirty
//!     }
//!
//!     fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
//!         Some(&mut self.dirty)
//!     }
//!     // ... other methods
//! }
//! ```

use std::cell::Cell;

thread_local! {
    /// Paint marks made on this thread through the public `mark_*` methods.
    /// Such a mark sets `needs_paint` without the `descendant_needs_paint`
    /// aggregate on the element's ancestors, so the aggregate-gated paint
    /// clear cannot reach it.
    static UNCOVERED_PAINT_MARKS: Cell<u64> = const { Cell::new(0) };
}

/// Paint marks made on the calling thread that no ancestor aggregate covers.
///
/// The view container reads it at every paint-flag clear: when it moved
/// since the last clear, some handler set a paint flag the aggregate-gated
/// clear cannot reach, and this clear must walk the whole tree. Elements
/// live on their window's UI thread, the only thread that marks them, so a
/// thread-local count sees every mark made between two clears. Another
/// window on the same thread can only make a clear walk the whole tree
/// when it did not need to.
#[inline]
pub(crate) fn uncovered_paint_marks() -> u64 {
    UNCOVERED_PAINT_MARKS.get()
}

#[inline]
fn count_uncovered_paint_mark() {
    UNCOVERED_PAINT_MARKS.set(UNCOVERED_PAINT_MARKS.get().wrapping_add(1));
}

/// The kind of dirty mark a state-change wants to apply to its subscribers.
///
/// Subscribers default to `Rebuild` so the framework stays conservatively
/// correct out of the box: most state changes are read inside `View::build`,
/// where producing the new primitives requires re-running the view's
/// `build()` and the subsequent layout / paint passes.
///
/// The fast paths target the cases where the value is read further down
/// the pipeline:
///
/// - `Paint` — value is read in `Element::render` only; primitives change
///   but layout doesn't (crosshair position, hover ring offset, animated
///   stroke colour). Skipping rebuild + layout drops the per-tick cost to
///   the paint cache invalidation alone.
///
/// An element that accumulates both a `Rebuild` mark and a `Paint` mark in
/// the same frame is served by both. A rebuild paints the element itself but
/// sets no paint aggregate on its ancestors, so after a rebuild that reports
/// no change the `Paint` mark is what a repaint boundary above the element
/// reads (see `DirtyRegistry::mark_rebuild_and_paint`).
///
/// (`Layout` is reserved as a future variant in [[adr-008-unify-request-a-frame]]'s
/// companion plan; for now the implemented fast path is `Paint` only.)
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DirtyKind {
    /// Conservative default: rebuild → layout → paint.
    ///
    /// Use when the source value changes a declarative description or measured
    /// geometry. This is the default for reactive scopes and conservative
    /// exact routes.
    #[default]
    Rebuild = 0,
    /// Visual state only: paint (skip rebuild + layout).
    ///
    /// Choose this on the subscriber's exact route when the value is read
    /// inside `Element::render` and changes do not affect measured geometry —
    /// typical for chart overlays, hover rings, crosshair positions, and other
    /// paint-only live state on dashboards.
    Paint = 1,
}

impl DirtyKind {
    /// The kind's raw `u8` discriminant.
    #[inline]
    pub const fn raw(self) -> u8 {
        self as u8
    }

    /// Reconstruct from a raw discriminant. Unknown values fall back to
    /// the conservative default (`Rebuild`) so callers reading from an
    /// `AtomicU8` cannot trip on garbage.
    #[inline]
    pub const fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::Paint,
            _ => Self::Rebuild,
        }
    }
}

/// Dirty tracking flags for elements.
///
/// Tracks whether an element needs rebuild (view data changed), layout
/// (size/position may have changed), or paint (primitives may have changed).
/// Used by the reconciler to skip clean subtrees during traversal, and by
/// the retained primitive cache (Phase 4) to skip emitting primitives for
/// elements whose visual state hasn't changed.
///
/// The flags are private: they are read through the getters below and set
/// only through the `mark_*` / `set_*` / `clear_*` methods, so the framework
/// sees every write.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirtyFlags {
    /// Element's view data changed, needs rebuild.
    needs_rebuild: bool,
    /// At least one descendant needs rebuild.
    descendant_dirty: bool,
    /// Element's size/position may have changed, needs layout.
    needs_layout: bool,
    /// Element's primitives may have changed, needs paint.
    ///
    /// Independent of `needs_layout`: a pointer-move that only repositions
    /// a crosshair sets this without touching `needs_layout`. The retained
    /// primitive cache (Phase 4) drains this flag during the paint pass and
    /// reuses cached primitives for any element where `needs_paint` was
    /// false.
    needs_paint: bool,
    /// At least one descendant needs paint. Lets the paint walk skip
    /// subtrees whose own flag is clean but where a descendant needs to
    /// re-emit primitives.
    descendant_needs_paint: bool,
    /// At least one descendant needs layout. The layout-axis twin of
    /// [`descendant_needs_paint`](Self::descendant_needs_paint): lets the
    /// layout walk (and container child-size caches) descend into a subtree
    /// whose own flag is clean but where a descendant's geometry must be
    /// re-measured.
    ///
    /// Without it, an element left `needs_layout = true` but rebuild-clean
    /// (the residue `clear_rebuild` leaves) under a clean, layout-cached
    /// ancestor is never re-measured: `any_dirty()` / `refresh_descendant_dirty`
    /// track only the *rebuild* axis (`descendant_dirty`), so the ancestor's
    /// caches all hit and the layout pass never descends. Crucially this is
    /// DISTINCT from the ancestor's own `needs_layout` (e.g. a stack spacing
    /// change), which must NOT force children to re-measure — so the two are
    /// separate flags. Maintained by `refresh_descendant_dirty` and cleared as
    /// the layout walk unwinds.
    descendant_needs_layout: bool,
}

impl DirtyFlags {
    /// Whether this element's view data changed and it needs a rebuild.
    ///
    /// Named apart from the [`needs_rebuild`](Self::needs_rebuild)
    /// constructor, which creates flags with this bit set.
    #[inline]
    pub const fn rebuild_needed(&self) -> bool {
        self.needs_rebuild
    }

    /// Whether at least one descendant needs a rebuild.
    #[inline]
    pub const fn descendant_dirty(&self) -> bool {
        self.descendant_dirty
    }

    /// Whether this element's size or position may have changed.
    #[inline]
    pub const fn needs_layout(&self) -> bool {
        self.needs_layout
    }

    /// Whether this element's primitives may have changed.
    #[inline]
    pub const fn needs_paint(&self) -> bool {
        self.needs_paint
    }

    /// Whether at least one descendant needs paint.
    #[inline]
    pub const fn descendant_needs_paint(&self) -> bool {
        self.descendant_needs_paint
    }

    /// Whether at least one descendant needs layout.
    #[inline]
    pub const fn descendant_needs_layout(&self) -> bool {
        self.descendant_needs_layout
    }

    /// Create new clean flags.
    #[inline]
    pub const fn new() -> Self {
        Self {
            needs_rebuild: false,
            descendant_dirty: false,
            needs_layout: false,
            needs_paint: false,
            descendant_needs_paint: false,
            descendant_needs_layout: false,
        }
    }

    /// Create flags marked as needing rebuild.
    ///
    /// Rebuild conservatively implies layout and paint: view data
    /// changed → geometry may have changed → primitives may have changed.
    ///
    /// The paint flag set here is not counted with the `mark_*` calls
    /// (the count the container compares at each paint-flag clear) and has
    /// no ancestor aggregate. That is safe today because fresh
    /// flags only reach the tree through a build, and builds run in a
    /// reconcile, an overlay content update, or a layout pass (layout-time
    /// realization, such as virtualized cells); each of those makes the
    /// frame's paint-flag clear the whole-tree walk, which reaches the new
    /// element. An element built and attached anywhere else would leave
    /// its flag to the scoped clear; debug builds catch that in the check
    /// after each scoped clear.
    #[inline]
    pub const fn needs_rebuild() -> Self {
        Self {
            needs_rebuild: true,
            descendant_dirty: false,
            needs_layout: true,
            needs_paint: true,
            descendant_needs_paint: false,
            descendant_needs_layout: false,
        }
    }

    /// Mark element as needing rebuild.
    ///
    /// Conservatively marks layout and paint as needed as well, mirroring
    /// Flutter's `markNeedsBuild` → implies `markNeedsLayout` → implies
    /// `markNeedsPaint`.
    #[inline]
    pub fn mark_rebuild(&mut self) {
        count_uncovered_paint_mark();
        self.needs_rebuild = true;
        self.needs_layout = true;
        self.needs_paint = true;
    }

    /// Mark this element as having at least one dirty descendant.
    #[inline]
    pub fn mark_descendant_dirty(&mut self) {
        self.descendant_dirty = true;
    }

    /// Set whether this element has any dirty descendants.
    #[inline]
    pub fn set_descendant_dirty(&mut self, dirty: bool) {
        self.descendant_dirty = dirty;
    }

    /// Mark this element as having at least one paint-dirty descendant.
    #[inline]
    pub fn mark_descendant_needs_paint(&mut self) {
        self.descendant_needs_paint = true;
    }

    /// Set whether this element has any paint-dirty descendants.
    #[inline]
    pub fn set_descendant_needs_paint(&mut self, dirty: bool) {
        self.descendant_needs_paint = dirty;
    }

    /// Set whether this element has any layout-dirty descendants.
    #[inline]
    pub fn set_descendant_needs_layout(&mut self, dirty: bool) {
        self.descendant_needs_layout = dirty;
    }

    /// Mark element as needing layout.
    ///
    /// Layout conservatively implies paint: geometry changed → primitives
    /// at that geometry must be re-emitted.
    #[inline]
    pub fn mark_layout(&mut self) {
        count_uncovered_paint_mark();
        self.needs_layout = true;
        self.needs_paint = true;
    }

    /// Mark element as needing paint only.
    ///
    /// Use when visual state changed but layout is unaffected: hover
    /// highlight, focus ring, crosshair overlay, scroll thumb position.
    /// Does NOT imply `needs_layout`.
    ///
    /// An event handler should **NOT** call this for its own repaint:
    /// returning `EventOutcome::redraw()` triggers the framework's
    /// auto-mark path (ADR-016), which also marks the ancestors, so the
    /// frame's paint-flag clear stays the cheap aggregate-gated walk. A
    /// direct call is always correct, wherever it runs (handler, timer,
    /// observable callback, lifecycle hook): it is counted, and the next
    /// clear then walks the whole tree to reach it. That walk is the cost,
    /// O(tree) once per frame that made such a mark.
    #[inline]
    pub fn mark_paint(&mut self) {
        count_uncovered_paint_mark();
        self.needs_paint = true;
    }

    /// [`mark_paint`](Self::mark_paint) for a caller that sets
    /// `descendant_needs_paint` on every ancestor of this element itself,
    /// so the aggregate-gated paint clear reaches the mark. Not counted in
    /// [`uncovered_paint_marks`].
    #[inline]
    pub(crate) fn mark_paint_covered(&mut self) {
        self.needs_paint = true;
    }

    /// Clear the rebuild flag.
    ///
    /// Called after rebuild completes. Does NOT clear layout or paint
    /// flags; those are cleared after their respective passes run.
    #[inline]
    pub fn clear_rebuild(&mut self) {
        self.needs_rebuild = false;
    }

    /// Clear the layout flag.
    ///
    /// Called after this element's layout has been serviced for the frame
    /// (its size computed and re-cached). Symmetric with [`clear_rebuild`]
    /// and [`clear_paint`]: clears ONLY `needs_layout`, leaving rebuild and
    /// paint untouched.
    ///
    /// This is load-bearing for the per-element layout memo. Elements are
    /// built via [`needs_rebuild`](Self::needs_rebuild), which sets
    /// `needs_layout = true`, and [`clear_rebuild`](Self::clear_rebuild)
    /// deliberately leaves it set. If nothing clears it, `needs_layout`
    /// stays true forever and every element re-invalidates its layout cache
    /// on every pass — an O(tree-size) re-measure on any frame that runs
    /// layout. The `LifecycleElement` layout wrapper calls this once an
    /// element's size has been recomputed and cached.
    #[inline]
    pub fn clear_layout(&mut self) {
        self.needs_layout = false;
    }

    /// Clear the paint flag.
    ///
    /// Called by the retained primitive cache after this element has been
    /// re-rendered into its cache slot. Does NOT clear
    /// `descendant_needs_paint` — that's cleared by the paint walk only
    /// after every descendant's `needs_paint` is cleared.
    #[inline]
    pub fn clear_paint(&mut self) {
        self.needs_paint = false;
    }

    /// Clear all dirty flags.
    ///
    /// Called after rebuild, layout, and paint are all complete.
    #[inline]
    pub fn clear_all(&mut self) {
        *self = Self::default();
    }

    /// Check if element is completely clean (no work needed).
    #[inline]
    pub const fn is_clean(&self) -> bool {
        !self.needs_rebuild
            && !self.descendant_dirty
            && !self.needs_layout
            && !self.needs_paint
            && !self.descendant_needs_paint
            && !self.descendant_needs_layout
    }

    /// Check if this element or any descendant needs rebuild.
    #[inline]
    pub const fn any_rebuild_dirty(&self) -> bool {
        self.needs_rebuild || self.descendant_dirty
    }

    /// Check if this element or any descendant needs paint.
    ///
    /// Phase 4's retained primitive cache uses this to decide whether
    /// to descend into a subtree during the paint walk.
    #[inline]
    pub const fn any_paint_dirty(&self) -> bool {
        self.needs_paint || self.descendant_needs_paint
    }

    /// Check if this element or any descendant needs layout.
    ///
    /// The layout walk (`LifecycleElement::layout`) and container child-size
    /// caches use this to decide whether to descend / re-measure, mirroring
    /// how [`any_paint_dirty`](Self::any_paint_dirty) gates the paint walk.
    /// Distinct from [`any_rebuild_dirty`](Self::any_rebuild_dirty): a
    /// rebuild-clean element can still be layout-dirty.
    #[inline]
    pub const fn any_layout_dirty(&self) -> bool {
        self.needs_layout || self.descendant_needs_layout
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_is_clean() {
        let flags = DirtyFlags::default();
        assert!(!flags.needs_rebuild);
        assert!(!flags.descendant_dirty);
        assert!(!flags.needs_layout);
        assert!(!flags.needs_paint);
        assert!(!flags.descendant_needs_paint);
        assert!(flags.is_clean());
    }

    #[test]
    fn test_new_is_clean() {
        let flags = DirtyFlags::new();
        assert!(flags.is_clean());
    }

    #[test]
    fn test_needs_rebuild_constructor_implies_layout_and_paint() {
        let flags = DirtyFlags::needs_rebuild();
        assert!(flags.needs_rebuild);
        assert!(!flags.descendant_dirty);
        assert!(flags.needs_layout);
        assert!(flags.needs_paint);
        assert!(!flags.descendant_needs_paint);
        assert!(!flags.is_clean());
    }

    #[test]
    fn test_mark_rebuild_sets_layout_and_paint() {
        let mut flags = DirtyFlags::new();
        flags.mark_rebuild();
        assert!(flags.needs_rebuild);
        assert!(!flags.descendant_dirty);
        assert!(flags.needs_layout);
        assert!(flags.needs_paint);
        assert!(!flags.is_clean());
    }

    #[test]
    fn test_mark_layout_implies_paint_but_not_rebuild() {
        let mut flags = DirtyFlags::new();
        flags.mark_layout();
        assert!(!flags.needs_rebuild);
        assert!(flags.needs_layout);
        assert!(flags.needs_paint);
        assert!(!flags.is_clean());
    }

    #[test]
    fn test_mark_paint_does_not_imply_layout() {
        let mut flags = DirtyFlags::new();
        flags.mark_paint();
        assert!(!flags.needs_rebuild);
        assert!(!flags.needs_layout);
        assert!(flags.needs_paint);
        assert!(!flags.is_clean());
        assert!(flags.any_paint_dirty());
    }

    #[test]
    fn test_mark_descendant_dirty() {
        let mut flags = DirtyFlags::new();
        flags.mark_descendant_dirty();
        assert!(!flags.needs_rebuild);
        assert!(flags.descendant_dirty);
        assert!(!flags.needs_layout);
        assert!(!flags.needs_paint);
        assert!(!flags.is_clean());
        assert!(flags.any_rebuild_dirty());
    }

    #[test]
    fn test_mark_descendant_needs_paint() {
        let mut flags = DirtyFlags::new();
        flags.mark_descendant_needs_paint();
        assert!(!flags.needs_paint);
        assert!(flags.descendant_needs_paint);
        assert!(flags.any_paint_dirty());
        assert!(!flags.is_clean());
    }

    #[test]
    fn test_set_descendant_dirty() {
        let mut flags = DirtyFlags::new();
        flags.set_descendant_dirty(true);
        assert!(flags.descendant_dirty);
        flags.set_descendant_dirty(false);
        assert!(!flags.descendant_dirty);
        assert!(flags.is_clean());
    }

    #[test]
    fn test_set_descendant_needs_paint() {
        let mut flags = DirtyFlags::new();
        flags.set_descendant_needs_paint(true);
        assert!(flags.descendant_needs_paint);
        flags.set_descendant_needs_paint(false);
        assert!(!flags.descendant_needs_paint);
        assert!(flags.is_clean());
    }

    #[test]
    fn test_clear_rebuild_preserves_layout_and_paint() {
        let mut flags = DirtyFlags::needs_rebuild();
        flags.mark_descendant_dirty();
        flags.clear_rebuild();
        assert!(!flags.needs_rebuild);
        assert!(flags.descendant_dirty);
        assert!(flags.needs_layout);
        assert!(flags.needs_paint);
        assert!(!flags.is_clean());
    }

    #[test]
    fn test_clear_paint_preserves_layout_and_rebuild() {
        let mut flags = DirtyFlags::needs_rebuild();
        flags.mark_descendant_needs_paint();
        flags.clear_paint();
        assert!(flags.needs_rebuild);
        assert!(flags.needs_layout);
        assert!(!flags.needs_paint);
        // descendant_needs_paint is independent and must survive a
        // self-paint clear (the paint walk descends into the descendant
        // separately and clears that flag after).
        assert!(flags.descendant_needs_paint);
        assert!(!flags.is_clean());
    }

    #[test]
    fn test_clear_all() {
        let mut flags = DirtyFlags::needs_rebuild();
        flags.mark_descendant_dirty();
        flags.mark_paint();
        flags.mark_descendant_needs_paint();
        flags.clear_all();
        assert!(flags.is_clean());
    }

    #[test]
    fn test_equality() {
        assert_eq!(DirtyFlags::new(), DirtyFlags::default());
        assert_eq!(DirtyFlags::needs_rebuild(), DirtyFlags::needs_rebuild());
        assert_ne!(DirtyFlags::new(), DirtyFlags::needs_rebuild());
    }

    #[test]
    fn test_any_paint_dirty_distinguishes_self_and_descendant() {
        let mut flags = DirtyFlags::new();
        assert!(!flags.any_paint_dirty());
        flags.mark_paint();
        assert!(flags.any_paint_dirty());
        flags.clear_paint();
        assert!(!flags.any_paint_dirty());
        flags.mark_descendant_needs_paint();
        assert!(flags.any_paint_dirty());
    }

    #[test]
    fn test_any_layout_dirty_distinguishes_self_and_descendant() {
        // Self-layout axis: mark_layout sets needs_layout (and, per the
        // rebuild→layout→paint rule, needs_paint); clear_layout clears only
        // needs_layout, so any_layout_dirty drops back to false.
        let mut flags = DirtyFlags::new();
        assert!(!flags.any_layout_dirty());
        flags.mark_layout();
        assert!(flags.any_layout_dirty());
        flags.clear_layout();
        assert!(!flags.any_layout_dirty());

        // The descendant aggregate is independent of self-layout: a clean
        // element with a layout-dirty descendant must still report dirty so
        // the layout walk descends. Use a fresh value so the assertion isn't
        // confounded by mark_layout's paint side effect above.
        let mut d = DirtyFlags::new();
        d.set_descendant_needs_layout(true);
        assert!(d.any_layout_dirty());
        assert!(!d.needs_layout);
        assert!(!d.is_clean());
        d.set_descendant_needs_layout(false);
        assert!(d.is_clean());
    }

    #[test]
    fn test_clear_rebuild_leaves_layout_residue_but_not_descendant_layout() {
        // The exact bug shape: a reconcile clears rebuild but leaves
        // `needs_layout` set, so the element is layout-dirty + rebuild-clean.
        let mut flags = DirtyFlags::needs_rebuild();
        assert!(!flags.descendant_needs_layout);
        flags.clear_rebuild();
        assert!(!flags.needs_rebuild);
        assert!(flags.needs_layout, "clear_rebuild leaves needs_layout set");
        assert!(flags.any_layout_dirty());
        assert!(
            !flags.any_rebuild_dirty(),
            "rebuild-clean after clear_rebuild — the state that needs a \
             descendant_needs_layout aggregate to stay visible to ancestors"
        );
    }
}
