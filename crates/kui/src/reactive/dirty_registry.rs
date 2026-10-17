//! Thread-safe registry of dirty element IDs.
//!
//! The registry supports push-based rendering by optionally holding a
//! [`RedrawSignal`]. When the first dirty element is marked, it wakes the
//! host so the render loop processes the changes. The wake carries no
//! demand: pending marks are the host's demand, not a lane request, so a
//! mark made during a frame and serviced by that frame never forces another
//! one. Going through `RedrawSignal::wake` (i.e. `SchedulerBinding::wake`)
//! means the registry's wake coalesces in the window's `WakeSlot` bits with
//! every other waker — see [[adr-008-unify-request-a-frame]].

use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use crate::animation::{Transaction, current_transaction};
use crate::component::DirtyKind;
use crate::frame::Lane;
use crate::interaction::ElementId;
use crate::metrics::metrics;
use crate::scheduler::RedrawSignal;

const SHRINK_WINDOW: Duration = Duration::from_secs(2);

/// Allocation-free drain peaks for the current and previous check-driven windows.
/// Checks use the loop's clock sample; drains only update the current maximum.
/// A window lasts at least two seconds. Rotation always preserves its peak,
/// including demand accumulated while a busy link prevented shrink checks.
pub(crate) struct RetainedSetPeak {
    cur_peak: usize,
    prev_peak: usize,
    window_start: Instant,
}

impl RetainedSetPeak {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            cur_peak: 0,
            prev_peak: 0,
            window_start: now,
        }
    }

    pub(crate) fn record(&mut self, len: usize) {
        self.cur_peak = self.cur_peak.max(len);
    }

    fn effective_peak(&mut self, now: Instant) -> usize {
        let elapsed = now.saturating_duration_since(self.window_start);
        if elapsed >= SHRINK_WINDOW {
            self.prev_peak = self.cur_peak;
            self.cur_peak = 0;
            self.window_start = now;
        }
        self.cur_peak.max(self.prev_peak)
    }
}

impl Default for RetainedSetPeak {
    fn default() -> Self {
        Self::new(Instant::now())
    }
}

/// A producer table and its time-windowed drain peak.
/// Both are protected by the lane's existing lock; marks need no extra work.
#[derive(Default)]
struct DirtySet {
    ids: FxHashSet<ElementId>,
    peak: RetainedSetPeak,
}

impl DirtySet {
    fn drain_into(&mut self, drained: &mut FxHashSet<ElementId>) {
        self.peak.record(self.ids.len());
        std::mem::swap(&mut self.ids, drained);
    }

    fn shrink_idle_capacity(&mut self, now: Instant) {
        DirtyRegistry::shrink_idle_set(&mut self.ids, &mut self.peak, now);
    }
}

impl std::ops::Deref for DirtySet {
    type Target = FxHashSet<ElementId>;

    fn deref(&self) -> &Self::Target {
        &self.ids
    }
}

impl std::ops::DerefMut for DirtySet {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.ids
    }
}

/// Thread-safe registry of dirty element IDs.
///
/// Used by reactive state primitives to mark elements dirty from any thread.
/// The UI thread drains this before each reconcile.
///
/// # Push-Based Rendering
///
/// When created with [`with_redraw_signal`](Self::with_redraw_signal), the
/// registry wakes the host (`RedrawSignal::wake`, no demand) when the first
/// dirty element is marked. The wake routes through
/// `SchedulerBinding::wake`, whose request coalesces in the window's
/// `WakeSlot` bits — so a flurry of dirty marks collapses to at most one
/// wake regardless of how many writers fire in the same frame.
///
/// # Thread Safety
///
/// Uses one `RwLock` per dirty set and its drain peak for thread-safe access:
/// - `mark_dirty()` is O(1) average, acquires write lock briefly
/// - `drain()` is O(n), acquires write lock, called once per frame
/// - `has_dirty()` is O(1), acquires read lock
///
/// # Performance
///
/// Uses `FxHashSet` (rustc's fast hash) for better performance than std HashMap.
#[cfg_attr(
    not(feature = "bench-internals"),
    doc = r"
The reusable paint drain is a host internal, exposed only with `bench-internals`:

```compile_fail,E0624
use kui::reactive::DirtyRegistry;
use rustc_hash::FxHashSet;

let registry = DirtyRegistry::new();
registry.drain_paint_only_into(&mut FxHashSet::default());
```
"
)]
pub struct DirtyRegistry {
    inner: Arc<RwLock<DirtySet>>,
    /// Paint-only dirty ids published by subscriber-local exact routes.
    ///
    /// Drained alongside `inner` each frame. The reconciler marks these
    /// elements with `DirtyFlags::mark_paint()` (skipping rebuild + layout)
    /// and tags every ancestor with `descendant_needs_paint` so the paint
    /// walk can descend without the reconciler rebuilding clean subtrees.
    /// An id in both sets in the same frame is served by both. A rebuild
    /// mark paints the element itself but sets no paint aggregate on its
    /// ancestors, so after a rebuild that reports no change the paint half
    /// is what a repaint boundary above the element reads (see
    /// [`Self::mark_rebuild_and_paint`]).
    paint_only: Arc<RwLock<DirtySet>>,
    /// Element ids whose semantic projection changed without requiring a
    /// declarative rebuild, layout, or repaint. This lane is consumed only by
    /// the actual accessibility-tree gate so inactive assistive technology can
    /// defer the O(tree) projection without losing the change.
    accessibility_only: Arc<RwLock<DirtySet>>,
    /// Element ids whose reconcile this frame reported a real change
    /// (`RebuildOutcome::any_change`) — the *precise* set the layout-engine-v2
    /// incremental driver marks into the `LayoutOwner`. Recorded by the
    /// reconciler at each `reconcile_any_with_outcome` (and the root rebuild)
    /// and drained by `ViewContainer::layout`. Distinct from `inner` (which
    /// holds elements *requested* to rebuild, before the diff decides whether
    /// they actually changed) and from `paint_only`.
    layout_changed: Arc<RwLock<DirtySet>>,
    /// Explicit animation transactions attached to individual dirty elements.
    ///
    /// Multiple writes to the same element before the UI frame drains are
    /// preserved and coalesced in write order. This avoids the old
    /// last-write-wins slot where a later transaction could silently discard
    /// a prior disabled/reduced-motion transaction for the same element.
    pending_transactions: Arc<RwLock<FxHashMap<ElementId, Vec<Transaction>>>>,
    /// Optional handle to the per-window scheduler. When Some, a mark wakes
    /// the host on the clean → dirty edge; pending marks are the host's
    /// demand, not a request.
    redraw_signal: Option<RedrawSignal>,
}

impl DirtyRegistry {
    /// Create a new empty registry without redraw signaling.
    ///
    /// Use [`with_redraw_signal`](Self::with_redraw_signal) to enable
    /// push-based rendering.
    #[inline]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(DirtySet::default())),
            paint_only: Arc::new(RwLock::new(DirtySet::default())),
            accessibility_only: Arc::new(RwLock::new(DirtySet::default())),
            layout_changed: Arc::new(RwLock::new(DirtySet::default())),
            pending_transactions: Arc::new(RwLock::new(FxHashMap::default())),
            redraw_signal: None,
        }
    }

    /// Create a new registry that wakes the host whenever the dirty set
    /// transitions from empty to non-empty. The wake carries no demand.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let scheduler = SchedulerBinding::new(clock, wake);
    /// let registry = DirtyRegistry::with_redraw_signal(scheduler.redraw_signal());
    ///
    /// // When state changes, the render loop is automatically notified
    /// registry.mark_dirty(element_id);  // -> scheduler.wake()
    /// ```
    #[inline]
    pub fn with_redraw_signal(signal: RedrawSignal) -> Self {
        Self {
            inner: Arc::new(RwLock::new(DirtySet::default())),
            paint_only: Arc::new(RwLock::new(DirtySet::default())),
            accessibility_only: Arc::new(RwLock::new(DirtySet::default())),
            layout_changed: Arc::new(RwLock::new(DirtySet::default())),
            pending_transactions: Arc::new(RwLock::new(FxHashMap::default())),
            redraw_signal: Some(signal),
        }
    }

    /// Mark an element as needing rebuild (thread-safe).
    ///
    /// This is called by reactive state write paths when a value changes.
    /// Multiple calls with the same ID are deduplicated.
    ///
    /// If the registry has a redraw channel and this is the first dirty element,
    /// a redraw signal is automatically sent to wake up the render loop.
    #[inline]
    pub fn mark_dirty(&self, id: ElementId) {
        metrics().inc_dirty_mark();
        self.record_current_transaction(id);
        self.insert_and_signal(id);
    }

    /// Mark an element dirty with a specific [`DirtyKind`].
    ///
    /// `Rebuild` routes to [`Self::mark_dirty`] (current behaviour, the
    /// conservative default). `Paint` routes to a parallel paint-only set
    /// so the reconciler can skip the rebuild + layout passes and only
    /// invalidate the retained primitive cache.
    #[inline]
    pub fn mark_dirty_with_kind(&self, id: ElementId, kind: DirtyKind) {
        match kind {
            DirtyKind::Rebuild => self.mark_dirty(id),
            DirtyKind::Paint => self.mark_paint_only(id),
        }
    }

    /// Mark an element for rebuild and for paint in one step.
    ///
    /// For a source its owner paints from while the view that describes the
    /// owner stays equal. The rebuild such a write asks for reports no change,
    /// so nothing above the owner learns from it that the owner's paint
    /// differs; the paint mark is what makes a repaint boundary above the
    /// owner capture it again. Both lanes are written under both guards, so
    /// the frame that drains one half drains the other.
    #[inline]
    pub(crate) fn mark_rebuild_and_paint(&self, id: ElementId) {
        metrics().inc_dirty_mark();
        metrics().inc_dirty_mark();
        self.record_current_transaction(id);
        let rebuild_was_clean = {
            // Lock order: inner -> paint_only.
            let mut inner = self.inner.write().unwrap();
            let mut paint = self.paint_only.write().unwrap();
            let was_clean = inner.is_empty();
            inner.insert(id);
            paint.insert(id);
            was_clean
        };
        // The same edge as `mark_dirty`: a pending rebuild mark has already
        // woken the host for the frame that will also drain this paint mark.
        if rebuild_was_clean && let Some(signal) = &self.redraw_signal {
            signal.wake();
        }
    }

    /// Atomically publish visual and semantic damage for one element.
    ///
    /// Direct consumers use this when one source write changes both the
    /// retained visual output and the accessibility projection. Holding the
    /// visual and accessibility lane locks together prevents the frame thread
    /// from draining visual damage before the semantic mark is visible.
    ///
    /// The visual lane keeps its existing wake semantics: rebuild and paint
    /// work arriving behind pending accessibility work still schedules the
    /// next frame because that frame may already have passed its visual phase.
    #[inline]
    pub(crate) fn mark_dirty_with_kind_and_accessibility(&self, id: ElementId, kind: DirtyKind) {
        // This is one source notification projected onto two damage lanes.
        // Count both lane insert attempts just as the former pair of public
        // calls did.
        metrics().inc_dirty_mark();
        metrics().inc_dirty_mark();

        let became_first_visual_dirty = match kind {
            DirtyKind::Rebuild => {
                self.record_current_transaction(id);
                // Lock order: inner -> paint_only -> accessibility_only.
                // A read guard is enough for paint: a paint mark already
                // pending for the id stays and is served beside this one.
                let mut inner = self.inner.write().unwrap();
                let _paint = self.paint_only.read().unwrap();
                let mut accessibility = self.accessibility_only.write().unwrap();
                let visual_was_clean = inner.is_empty();
                let inserted = inner.insert(id);
                accessibility.insert(id);
                visual_was_clean && inserted
            }
            DirtyKind::Paint => {
                // Keep the rebuild set stable across the clean -> pending edge
                // check and the paint insert, then publish semantic damage
                // before releasing either visual guard.
                let inner = self.inner.read().unwrap();
                let mut paint = self.paint_only.write().unwrap();
                let mut accessibility = self.accessibility_only.write().unwrap();
                let visual_was_clean = inner.is_empty() && paint.is_empty();
                let inserted = paint.insert(id);
                accessibility.insert(id);
                visual_was_clean && inserted
            }
        };

        if became_first_visual_dirty && let Some(signal) = &self.redraw_signal {
            signal.wake();
        }
    }

    /// Insert `id` into the paint-only dirty set and wake the render loop
    /// when transitioning from clean to dirty.
    #[inline]
    fn mark_paint_only(&self, id: ElementId) {
        metrics().inc_dirty_mark();
        let became_first_dirty = {
            // Lock order: inner → paint_only. Accessibility is deliberately
            // excluded from this wake edge because its later frame phase must
            // not suppress paint that arrives after paint processing. The
            // inner READ guard is held across the paint insert, so the
            // clean → pending edge below reads both lanes at one instant. A
            // rebuild mark already pending for the id does not stand in for
            // this one: it sets no paint aggregate above the element.
            let inner = self.inner.read().unwrap();
            let mut paint = self.paint_only.write().unwrap();
            let was_clean = inner.is_empty() && paint.is_empty();
            let inserted = paint.insert(id);
            // Signal on the rebuild+paint phase lanes' clean → pending
            // edge. A pending accessibility mark is intentionally irrelevant.
            was_clean && inserted
        };
        if became_first_dirty && let Some(signal) = &self.redraw_signal {
            signal.wake();
        }
    }

    /// Drain BOTH dirty sets — rebuild and paint-only — atomically, in
    /// one combined lock scope. Returns `(rebuild, paint_only)`.
    ///
    /// Used by the reconcile prologue, which previously drained the two
    /// sets in separate lock scopes: a mark landing between the two
    /// drains could have its paint half serviced a frame apart from its
    /// rebuild half. Holding both write locks across the combined take
    /// means any concurrent mark lands either wholly before this drain
    /// (in this frame) or wholly after it (in the next) — never split.
    ///
    /// Lock order: `inner` then `paint_only` — must match every other
    /// site that holds both (see [`Self::mark_paint_only`] and
    /// [`Self::clear`]).
    #[cfg(test)]
    pub(crate) fn drain_all(&self) -> (FxHashSet<ElementId>, FxHashSet<ElementId>) {
        let mut rebuild = FxHashSet::default();
        let mut paint_only = FxHashSet::default();
        self.drain_all_into(&mut rebuild, &mut paint_only);
        (rebuild, paint_only)
    }

    /// Atomically swap both rebuild and paint lanes into caller-owned frame
    /// buffers. Callers retain and clear those buffers for the next frame;
    /// alternating ownership warms both hash-table capacities instead of
    /// dropping and reallocating one bucket table per dirty lane per frame.
    pub(crate) fn drain_all_into(
        &self,
        rebuild: &mut FxHashSet<ElementId>,
        paint_only: &mut FxHashSet<ElementId>,
    ) {
        rebuild.clear();
        paint_only.clear();
        // Lock order: inner → paint_only → accessibility_only. The
        // accessibility guard keeps the transition atomic while deliberately
        // leaving semantic dirt for the accessibility gate.
        let mut inner = self.inner.write().unwrap();
        let mut paint = self.paint_only.write().unwrap();
        let _accessibility = self.accessibility_only.read().unwrap();
        inner.drain_into(rebuild);
        paint.drain_into(paint_only);
        // Mirror the metrics the separate drains recorded.
        metrics().record_dirty_drain(rebuild.len() as u64);
        if !paint_only.is_empty() {
            metrics().record_dirty_drain(paint_only.len() as u64);
        }
    }

    /// Drain the paint-only dirty set, returning the ids the reconciler
    /// should mark with `DirtyFlags::mark_paint()` (no rebuild, no layout).
    ///
    /// Called once per frame by `ViewContainer::apply_paint_only_marks`
    /// on frames with no rebuild-dirty work. That path must NOT use
    /// [`Self::drain_all`]: the frame's no-rebuild decision is already
    /// made, so draining the rebuild set here would discard any rebuild
    /// mark that landed after the decision — those must survive for the
    /// next frame's `evaluate_dirty_triggers`. Taking only the paint
    /// lock is the single atomic acquisition appropriate to that branch.
    /// Idempotent — a second drain returns an empty set.
    #[inline]
    pub fn drain_paint_only(&self) -> FxHashSet<ElementId> {
        let mut drained = FxHashSet::default();
        self.drain_paint_only_into(&mut drained);
        drained
    }

    /// Swap the paint-only lane into reusable caller-owned frame storage.
    #[cfg(feature = "bench-internals")]
    #[inline]
    pub fn drain_paint_only_into(&self, drained: &mut FxHashSet<ElementId>) {
        self.drain_paint_into(drained);
    }

    #[cfg(not(feature = "bench-internals"))]
    #[inline]
    pub(crate) fn drain_paint_only_into(&self, drained: &mut FxHashSet<ElementId>) {
        self.drain_paint_into(drained);
    }

    #[inline]
    fn drain_paint_into(&self, drained: &mut FxHashSet<ElementId>) {
        drained.clear();
        let mut paint = self.paint_only.write().unwrap();
        paint.drain_into(drained);
        if !drained.is_empty() {
            metrics().record_dirty_drain(drained.len() as u64);
        }
    }

    /// Record a semantic-only change for `id` and wake the frame loop when the
    /// whole registry transitions from clean to pending.
    #[inline]
    pub fn record_accessibility_changed(&self, id: ElementId) {
        metrics().inc_dirty_mark();
        let became_first_dirty = {
            let inner = self.inner.read().unwrap();
            let paint = self.paint_only.read().unwrap();
            let mut accessibility = self.accessibility_only.write().unwrap();
            let was_clean = inner.is_empty() && paint.is_empty() && accessibility.is_empty();
            let inserted = accessibility.insert(id);
            was_clean && inserted
        };
        if became_first_dirty && let Some(signal) = &self.redraw_signal {
            signal.wake();
        }
    }

    /// Whether any semantic-only change is pending. Does not consume it.
    #[inline]
    pub fn has_accessibility_changed(&self) -> bool {
        !self.accessibility_only.read().unwrap().is_empty()
    }

    /// Whether `id` has pending semantic-only work. Does not consume it.
    #[inline]
    pub fn is_accessibility_changed(&self, id: ElementId) -> bool {
        self.accessibility_only.read().unwrap().contains(&id)
    }

    /// Drain semantic-only ids at the accessibility-tree gate.
    #[inline]
    #[cfg(test)]
    pub(crate) fn drain_accessibility_changed(&self) -> FxHashSet<ElementId> {
        let mut drained = FxHashSet::default();
        self.drain_accessibility_changed_into(&mut drained);
        drained
    }

    /// Swap semantic-only dirt into reusable caller-owned frame storage.
    #[inline]
    pub(crate) fn drain_accessibility_changed_into(&self, drained: &mut FxHashSet<ElementId>) {
        drained.clear();
        let mut accessibility = self.accessibility_only.write().unwrap();
        accessibility.drain_into(drained);
        if !drained.is_empty() {
            metrics().record_dirty_drain(drained.len() as u64);
        }
    }

    /// Record an element whose reconcile reported a real change this frame
    /// (`RebuildOutcome::any_change`). The layout-engine-v2 incremental driver
    /// (`ViewContainer::layout`) drains this and marks each id into the
    /// `LayoutOwner`, so a content-only frame re-lays exactly the changed
    /// subtrees' relayout boundaries. Called by the reconciler at every
    /// `reconcile_any_with_outcome` (and the root rebuild).
    #[inline]
    pub fn record_layout_changed(&self, id: ElementId) {
        self.layout_changed.write().unwrap().insert(id);
    }

    /// Whether an attributed relayout is waiting for the container's
    /// incremental layout drain. Does not consume the pending ids.
    #[inline]
    pub fn has_layout_changed(&self) -> bool {
        !self.layout_changed.read().unwrap().is_empty()
    }

    /// Whether `id` is waiting in the attributed-layout lane. Does not consume
    /// the pending mark.
    #[inline]
    pub fn is_layout_changed(&self, id: ElementId) -> bool {
        self.layout_changed.read().unwrap().contains(&id)
    }

    /// Drain the precise per-frame layout-changed id set. Idempotent — a
    /// second drain returns empty. Unit fixtures may discard the allocation;
    /// frame consumers retain it through `drain_layout_changed_into`.
    #[cfg(test)]
    #[inline]
    pub(crate) fn drain_layout_changed(&self) -> FxHashSet<ElementId> {
        let mut drained = FxHashSet::default();
        self.drain_layout_changed_into(&mut drained);
        drained
    }

    /// Swap layout-changed ids into reusable caller-owned frame storage.
    /// Both producer and consumer retain their capacity across frames.
    #[inline]
    pub(crate) fn drain_layout_changed_into(&self, drained: &mut FxHashSet<ElementId>) {
        drained.clear();
        let mut changed = self.layout_changed.write().unwrap();
        changed.drain_into(drained);
    }

    /// Release oversized retained dirty tables when parking with the link stopped.
    ///
    /// This maintenance never runs in a frame drain. Each lane is locked and
    /// checked independently, so marks published while the window parks remain
    /// pending and a small warm table survives repeated idle transitions.
    pub(crate) fn shrink_idle_capacity(&self, now: Instant) {
        for lane in [
            &self.inner,
            &self.paint_only,
            &self.accessibility_only,
            &self.layout_changed,
        ] {
            lane.write().unwrap().shrink_idle_capacity(now);
        }
    }

    /// Shared hysteresis for producer and retained consumer dirty-id tables.
    ///
    /// Shrink above 16 times the recent peak (or pending length), with a
    /// 64-id floor. Checks rotate windows after at least two seconds, always
    /// preserving the current peak. Expiry requires a full checked window
    /// without a large drain; a check gap alone never discards that demand.
    pub(crate) fn shrink_idle_set(
        set: &mut FxHashSet<ElementId>,
        peak: &mut RetainedSetPeak,
        now: Instant,
    ) {
        // Drains leave len near zero even under steady load. Remember the
        // recent demand, including any still-pending marks.
        let retained = peak.effective_peak(now).max(set.len()).max(64);
        if set.capacity() > retained.saturating_mul(16) {
            // Release a past spike while retaining capacity for the windowed
            // recent workload.
            set.shrink_to(retained);
        }
    }

    /// Mark an element dirty from an animation-driven path.
    ///
    /// Skips the `current_transaction()` thread-local read that
    /// [`Self::mark_dirty`] does. Animation controller listeners fire
    /// from inside the controller's frame-registration callback, never
    /// inside a `with_animation { … }` scope, so the transaction is always
    /// `None`. Avoiding the read removes a thread-local + Mutex
    /// acquisition from the per-tick hot path.
    ///
    /// Functionally equivalent to [`Self::mark_dirty`] for animation
    /// consumers; **do not** use this from view-modifier paths where
    /// an ambient transaction may be in effect.
    #[inline]
    pub fn mark_dirty_animation(&self, id: ElementId) {
        metrics().inc_dirty_mark();
        self.insert_and_signal(id);
    }

    /// Mark `id` for the work `lane` implies:
    /// - Paint repaints from the retained primitive cache.
    /// - Layout records an attributed relayout, which `ViewContainer::layout`
    ///   walks to the nearest relayout boundary, and repaints.
    /// - Rebuild re-runs the element's rebuild.
    ///
    /// No lane forces the full-tree relayout (PERF-06).
    pub fn mark_lane(&self, id: ElementId, lane: Lane) {
        match lane {
            Lane::Paint => self.mark_dirty_with_kind(id, DirtyKind::Paint),
            Lane::Layout => {
                self.record_layout_changed(id);
                self.mark_dirty_with_kind(id, DirtyKind::Paint);
            }
            Lane::Rebuild => self.mark_dirty_animation(id),
        }
    }

    /// Shared implementation of the lock + insert + redraw-signal
    /// sequence. Inlined so both `mark_dirty` and the fast path
    /// produce identical machine code modulo the transaction-record
    /// call.
    #[inline]
    fn insert_and_signal(&self, id: ElementId) {
        let mut inner = self.inner.write().unwrap();
        // Rebuild is serviced before the accessibility gate. It must wake even
        // when semantic dirt is already pending: the rebuild may have arrived
        // after this frame's rebuild phase and therefore belongs to the next
        // frame. Marks edge-gate their wake here, on clean→dirty; lane
        // requests edge-gate theirs in the scheduler binding, on
        // clear→pending.
        let was_clean = inner.is_empty();
        let inserted = inner.insert(id);

        // Wake the render loop when transitioning from clean to dirty. Going
        // through the scheduler's `wake` (via `RedrawSignal`), the request
        // coalesces in the window's `WakeSlot` bits with every other waker —
        // repeated marks in the same frame cost one wake. The wake is not a
        // request: the pending mark is the host's demand.
        if was_clean
            && inserted
            && let Some(signal) = &self.redraw_signal
        {
            signal.wake();
        }
    }

    /// Drain all dirty IDs (called by UI thread before reconcile).
    ///
    /// Returns all accumulated dirty IDs and clears the registry.
    /// The returned `FxHashSet` can be used for O(1) lookup during tree traversal.
    #[inline]
    pub fn drain(&self) -> FxHashSet<ElementId> {
        let mut inner = self.inner.write().unwrap();
        let len = inner.ids.len();
        inner.peak.record(len);
        let dirty = std::mem::take(&mut inner.ids);
        metrics().record_dirty_drain(dirty.len() as u64);
        dirty
    }

    /// Clone the current dirty ID set without draining it.
    ///
    /// This is the explicit O(n) snapshot operation. Cloning [`DirtyRegistry`]
    /// itself is O(1) and shares live state.
    #[inline]
    pub fn snapshot(&self) -> FxHashSet<ElementId> {
        self.inner.read().unwrap().ids.clone()
    }

    /// Check if any elements are dirty (rebuild or paint-only).
    ///
    /// Used by `WidgetContainer` to decide if reconcile/paint work is
    /// needed at all.
    #[inline]
    pub fn has_dirty(&self) -> bool {
        let inner = self.inner.read().unwrap();
        let paint = self.paint_only.read().unwrap();
        let accessibility = self.accessibility_only.read().unwrap();
        !inner.is_empty() || !paint.is_empty() || !accessibility.is_empty()
    }

    /// Check if any element is **rebuild**-dirty (the `inner` set only),
    /// ignoring the paint-only set.
    ///
    /// The container uses this to decide whether a frame needs a view-factory
    /// recompose + reconcile. Paint-only marks repaint from the retained
    /// primitive cache and must NOT trip a recompose, so they are excluded
    /// here — unlike [`Self::has_dirty`], which stays inclusive for the
    /// producer's clean-frame "did this wake produce any damage" gate.
    #[inline]
    pub fn has_rebuild_dirty(&self) -> bool {
        !self.inner.read().unwrap().is_empty()
    }

    /// Check if a specific element is dirty.
    ///
    /// Used by `WidgetContainer` to check if the view factory needs to run.
    #[inline]
    pub fn is_dirty(&self, id: ElementId) -> bool {
        let inner = self.inner.read().unwrap();
        inner.contains(&id)
    }

    /// Whether `id` is waiting in the paint-only lane. Does not consume it.
    #[inline]
    pub fn is_paint_only(&self, id: ElementId) -> bool {
        self.paint_only.read().unwrap().contains(&id)
    }

    /// Clear ALL registry state without returning it: rebuild, paint-only,
    /// accessibility-only, layout-changed, and pending transactions.
    ///
    /// Total and atomic (audit B7): every guard is held across the full
    /// clear, so a concurrent mark lands either wholly before (and is
    /// cleared) or wholly after (and survives intact) — never half. The
    /// previous version cleared the sets in separate lock scopes and
    /// omitted `layout_changed` entirely.
    #[inline]
    pub fn clear(&self) {
        // Lock order: inner → paint_only → accessibility_only → layout_changed →
        // pending_transactions — the first three must match
        // [`Self::drain_all`] and [`Self::mark_paint_only`].
        let mut inner = self.inner.write().unwrap();
        let mut paint = self.paint_only.write().unwrap();
        let mut accessibility = self.accessibility_only.write().unwrap();
        let mut layout_changed = self.layout_changed.write().unwrap();
        let mut pending = self.pending_transactions.write().unwrap();
        inner.clear();
        paint.clear();
        accessibility.clear();
        layout_changed.clear();
        pending.clear();
    }

    /// Store an explicit transaction for a dirty element's next rebuild.
    #[inline]
    pub fn set_pending_transaction_for(&self, id: ElementId, transaction: Transaction) {
        self.pending_transactions
            .write()
            .unwrap()
            .entry(id)
            .or_default()
            .push(transaction);
    }

    /// Take pending explicit transactions, if any.
    #[inline]
    pub fn take_pending_transactions(&self) -> FxHashMap<ElementId, Transaction> {
        std::mem::take(&mut *self.pending_transactions.write().unwrap())
            .into_iter()
            .map(|(id, transactions)| {
                let transaction = transactions
                    .into_iter()
                    .fold(Transaction::new(), Transaction::merged);
                (id, transaction)
            })
            .collect()
    }

    fn record_current_transaction(&self, id: ElementId) {
        if let Some(transaction) = current_transaction() {
            self.set_pending_transaction_for(id, transaction);
        }
    }

    /// Get the number of dirty elements (for debugging/metrics).
    #[inline]
    pub fn len(&self) -> usize {
        let inner = self.inner.read().unwrap();
        inner.len()
    }

    /// Check if registry is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        !self.has_dirty()
    }
}

impl Default for DirtyRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for DirtyRegistry {
    /// Clone the registry, sharing dirty state and the same redraw signal.
    ///
    /// This is useful when multiple components need to mark elements dirty
    /// and all should trigger the same render loop.
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            paint_only: self.paint_only.clone(),
            accessibility_only: self.accessibility_only.clone(),
            layout_changed: self.layout_changed.clone(),
            pending_transactions: self.pending_transactions.clone(),
            redraw_signal: self.redraw_signal.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::{AnimationSpec, Curve, with_animation};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn test_new_is_empty() {
        let registry = DirtyRegistry::new();
        assert!(!registry.has_dirty());
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn test_mark_dirty() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();

        registry.mark_dirty(id);

        assert!(registry.has_dirty());
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn test_mark_dirty_deduplicates() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();

        registry.mark_dirty(id);
        registry.mark_dirty(id);
        registry.mark_dirty(id);

        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn accessibility_only_marks_are_distinct_and_non_consuming() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();

        registry.record_accessibility_changed(id);
        registry.record_accessibility_changed(id);

        assert!(
            registry.has_dirty(),
            "accessibility work must keep the wake alive"
        );
        assert!(registry.has_accessibility_changed());
        assert!(registry.is_accessibility_changed(id));
        assert!(!registry.has_rebuild_dirty());
        assert!(!registry.is_dirty(id));
        assert!(!registry.is_paint_only(id));
        assert!(!registry.is_layout_changed(id));
        assert!(registry.is_accessibility_changed(id));

        let (rebuild, paint) = registry.drain_all();
        assert!(rebuild.is_empty());
        assert!(paint.is_empty());
        assert!(
            registry.is_accessibility_changed(id),
            "reconcile drains must not consume semantic dirt",
        );

        let changed = registry.drain_accessibility_changed();
        assert_eq!(changed.len(), 1, "duplicate marks coalesce by element id");
        assert!(changed.contains(&id));
        assert!(!registry.has_dirty());
    }

    #[test]
    fn clear_removes_accessibility_layout_paint_and_rebuild_lanes_together() {
        let registry = DirtyRegistry::new();
        let rebuild = ElementId::new();
        let paint = ElementId::new();
        let layout = ElementId::new();
        let accessibility = ElementId::new();
        registry.mark_dirty(rebuild);
        registry.mark_dirty_with_kind(paint, DirtyKind::Paint);
        registry.record_layout_changed(layout);
        registry.record_accessibility_changed(accessibility);

        registry.clear();

        assert!(!registry.is_dirty(rebuild));
        assert!(!registry.is_paint_only(paint));
        assert!(!registry.is_layout_changed(layout));
        assert!(!registry.is_accessibility_changed(accessibility));
        assert!(!registry.has_dirty());
    }

    #[test]
    fn cloned_registry_shares_accessibility_lane() {
        let registry = DirtyRegistry::new();
        let cloned = registry.clone();
        let id = ElementId::new();

        cloned.record_accessibility_changed(id);

        assert!(registry.is_accessibility_changed(id));
        assert!(registry.drain_accessibility_changed().contains(&id));
        assert!(!cloned.has_accessibility_changed());
    }

    #[test]
    fn has_dirty_holds_all_lane_guards_in_declared_order() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Instant;

        let registry = Arc::new(DirtyRegistry::new());
        let accessibility_guard = registry.accessibility_only.write().unwrap();
        let check_completed = Arc::new(AtomicBool::new(false));
        let check_thread = {
            let registry = Arc::clone(&registry);
            let check_completed = Arc::clone(&check_completed);
            thread::spawn(move || {
                let dirty = registry.has_dirty();
                check_completed.store(true, Ordering::Release);
                dirty
            })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while registry.paint_only.try_write().is_ok() {
            assert!(
                Instant::now() < deadline,
                "has_dirty never reached the final lane"
            );
            thread::yield_now();
        }

        let mark_completed = Arc::new(AtomicBool::new(false));
        let mark_thread = {
            let registry = Arc::clone(&registry);
            let mark_completed = Arc::clone(&mark_completed);
            thread::spawn(move || {
                registry.mark_dirty(ElementId::new());
                mark_completed.store(true, Ordering::Release);
            })
        };
        thread::sleep(Duration::from_millis(20));
        assert!(!check_completed.load(Ordering::Acquire));
        assert!(
            !mark_completed.load(Ordering::Acquire),
            "a combined clean check must retain earlier lane guards until it completes",
        );

        drop(accessibility_guard);
        assert!(!check_thread.join().expect("checker thread"));
        mark_thread.join().expect("marker thread");
        assert!(registry.has_dirty());
    }

    #[test]
    fn test_drain() {
        let registry = DirtyRegistry::new();
        let id1 = ElementId::new();
        let id2 = ElementId::new();

        registry.mark_dirty(id1);
        registry.mark_dirty(id2);

        let ids = registry.drain();

        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&id1));
        assert!(ids.contains(&id2));
        assert!(!registry.has_dirty());
    }

    #[test]
    fn test_clear() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();

        registry.mark_dirty(id);
        assert!(registry.has_dirty());

        registry.clear();
        assert!(!registry.has_dirty());
    }

    /// Audit B7 — `clear()` must be total: it previously cleared the
    /// rebuild/paint/transaction state but left `layout_changed` behind,
    /// so a cleared registry could still feed stale ids to the next
    /// incremental layout pass.
    #[test]
    fn clear_is_total_including_layout_changed() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();
        registry.mark_dirty(id);
        registry.mark_dirty_with_kind(ElementId::new(), DirtyKind::Paint);
        registry.record_layout_changed(id);
        registry.set_pending_transaction_for(id, Transaction::disabled());

        registry.clear();

        assert!(!registry.has_dirty());
        assert!(
            registry.drain_layout_changed().is_empty(),
            "clear() must also clear the layout-changed set"
        );
        assert!(registry.take_pending_transactions().is_empty());
    }

    /// Audit B7 — `drain_all` takes both set locks in ONE scope, so a
    /// mark racing the drain lands wholly in the NEXT drain.
    ///
    /// Deterministic setup: the test holds a `paint_only` READ guard,
    /// parking `drain_all` mid-scope (inner write taken, blocked on
    /// paint_only). A concurrent `mark_dirty` then provably cannot
    /// complete while the drain is in flight — with two separate lock
    /// scopes (the old drain + drain_paint_only sequence) the mark
    /// would slip in between. The only probabilistic edge is the
    /// 100ms "still blocked" check: a broken (two-scope) impl could
    /// in principle false-pass if the marker thread stalled >100ms,
    /// but fails deterministically under normal scheduling.
    #[test]
    fn drain_all_takes_both_sets_in_one_lock_scope() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        let registry = Arc::new(DirtyRegistry::new());
        let id_rebuild = ElementId::new();
        let id_paint = ElementId::new();
        registry.mark_dirty(id_rebuild);
        registry.mark_dirty_with_kind(id_paint, DirtyKind::Paint);

        // Park drain_all between its two acquisitions.
        let paint_guard = registry.paint_only.read().unwrap();

        let drainer = {
            let registry = Arc::clone(&registry);
            thread::spawn(move || registry.drain_all())
        };
        // Wait until the drainer holds the inner write lock.
        let deadline = Instant::now() + Duration::from_secs(5);
        while registry.inner.try_write().is_ok() {
            assert!(
                Instant::now() < deadline,
                "drainer never acquired the inner lock"
            );
            thread::sleep(Duration::from_millis(1));
        }

        // A mark landing DURING the drain must block until the combined
        // drain completes…
        let late_id = ElementId::new();
        let mark_landed = Arc::new(AtomicBool::new(false));
        let marker = {
            let registry = Arc::clone(&registry);
            let mark_landed = Arc::clone(&mark_landed);
            thread::spawn(move || {
                registry.mark_dirty(late_id);
                mark_landed.store(true, Ordering::SeqCst);
            })
        };
        thread::sleep(Duration::from_millis(100));
        assert!(
            !mark_landed.load(Ordering::SeqCst),
            "a mark racing drain_all must block until the combined drain \
             completes — two separate lock scopes would let it slip in \
             between the set takes"
        );

        drop(paint_guard);
        let (rebuild, paint) = drainer.join().expect("drainer thread");
        marker.join().expect("marker thread");

        // …and land wholly in the NEXT drain.
        assert!(rebuild.contains(&id_rebuild));
        assert_eq!(
            rebuild.len(),
            1,
            "the racing mark must not appear in the in-flight drain"
        );
        assert!(paint.contains(&id_paint));
        let (rebuild_next, paint_next) = registry.drain_all();
        assert!(
            rebuild_next.contains(&late_id),
            "the racing mark lands wholly in the next drain"
        );
        assert!(paint_next.is_empty());
    }

    #[test]
    fn test_mark_dirty_captures_explicit_animation_transaction() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();
        let animation = AnimationSpec::tween(Duration::from_millis(120), Curve::EaseOut);

        with_animation(animation.clone(), || {
            registry.mark_dirty(id);
        });

        assert_eq!(
            registry
                .take_pending_transactions()
                .get(&id)
                .and_then(|transaction| transaction.animation())
                .cloned(),
            Some(animation)
        );
    }

    #[test]
    fn test_mark_dirty_keeps_transactions_per_element() {
        let registry = DirtyRegistry::new();
        let first = ElementId::new();
        let second = ElementId::new();
        let fast = AnimationSpec::tween(Duration::from_millis(80), Curve::EaseOut);
        let slow = AnimationSpec::tween(Duration::from_millis(220), Curve::EaseInOut);

        with_animation(fast.clone(), || registry.mark_dirty(first));
        with_animation(slow.clone(), || registry.mark_dirty(second));

        let transactions = registry.take_pending_transactions();

        assert_eq!(
            transactions
                .get(&first)
                .and_then(|tx| tx.animation())
                .cloned(),
            Some(fast)
        );
        assert_eq!(
            transactions
                .get(&second)
                .and_then(|tx| tx.animation())
                .cloned(),
            Some(slow)
        );
    }

    #[test]
    fn test_mark_dirty_coalesces_transactions_for_same_element() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();
        let fast = AnimationSpec::tween(Duration::from_millis(80), Curve::EaseOut);
        let slow = AnimationSpec::tween(Duration::from_millis(220), Curve::EaseInOut);

        with_animation(fast, || registry.mark_dirty(id));
        registry.set_pending_transaction_for(id, Transaction::disabled());
        with_animation(slow, || registry.mark_dirty(id));

        let transaction = registry
            .take_pending_transactions()
            .remove(&id)
            .expect("same element should keep a coalesced transaction");

        assert!(transaction.disables_animations());
        assert_eq!(
            transaction.effective_animation(crate::animation::AnimationChannel::Motion),
            None
        );
    }

    #[test]
    fn test_thread_safety() {
        let registry = Arc::new(DirtyRegistry::new());
        let mut handles = vec![];

        // Spawn 10 threads, each marking 100 unique IDs
        for _ in 0..10 {
            let reg = registry.clone();
            handles.push(thread::spawn(move || {
                for _ in 0..100 {
                    reg.mark_dirty(ElementId::new());
                }
            }));
        }

        for handle in handles {
            handle.join().unwrap();
        }

        // Should have 1000 unique IDs
        let ids = registry.drain();
        assert_eq!(ids.len(), 1000);
    }

    #[test]
    fn test_concurrent_mark_and_drain() {
        let registry = Arc::new(DirtyRegistry::new());

        // Writer thread
        let reg_writer = registry.clone();
        let writer = thread::spawn(move || {
            for _ in 0..1000 {
                reg_writer.mark_dirty(ElementId::new());
            }
        });

        // Reader thread (simulating UI thread draining periodically)
        let reg_reader = registry.clone();
        let reader = thread::spawn(move || {
            let mut total = 0;
            for _ in 0..100 {
                total += reg_reader.drain().len();
                thread::yield_now();
            }
            total
        });

        writer.join().unwrap();
        let from_reader = reader.join().unwrap();

        // All IDs should be accounted for (either drained or still in registry)
        let remaining = registry.drain().len();
        assert_eq!(from_reader + remaining, 1000);
    }

    /// Build a `(RedrawSignal, Arc<WakeSlot>)` pair for tests. The slot is
    /// the one the scheduler signals via `wake`, so tests can assert that a
    /// dirty mark surfaces as a host wake.
    fn test_redraw_signal() -> (RedrawSignal, Arc<crate::app::wake::WakeSlot>) {
        let tx = crate::app::wake::WakeSlot::new();
        let clock = Arc::new(crate::animation::SystemAnimationClock)
            as Arc<dyn crate::animation::AnimationClock>;
        let scheduler = crate::scheduler::SchedulerBinding::new(clock, Arc::clone(&tx));
        (scheduler.redraw_signal(), tx)
    }

    #[tokio::test]
    async fn test_redraw_channel_signals_on_first_dirty() {
        let (signal, rx) = test_redraw_signal();
        let registry = DirtyRegistry::with_redraw_signal(signal);

        // Channel should be empty initially
        assert!(rx.take().is_empty());

        // First dirty mark should signal
        registry.mark_dirty(ElementId::new());

        // Should receive exactly one signal
        assert!(!rx.take().is_empty());
        assert!(rx.take().is_empty()); // No more signals
    }

    #[test]
    fn accessibility_mark_signals_only_on_whole_registry_clean_to_pending_edge() {
        let rx = crate::app::wake::WakeSlot::new();
        let clock = Arc::new(crate::animation::SystemAnimationClock)
            as Arc<dyn crate::animation::AnimationClock>;
        let scheduler = crate::scheduler::SchedulerBinding::new(clock, Arc::clone(&rx));
        let registry = DirtyRegistry::with_redraw_signal(scheduler.redraw_signal());

        registry.record_accessibility_changed(ElementId::new());
        assert!(
            !rx.take().is_empty(),
            "first semantic mark must wake the frame loop"
        );

        scheduler.fire_at(std::time::Instant::now());
        registry.record_accessibility_changed(ElementId::new());
        assert!(
            rx.take().is_empty(),
            "another semantic id while the lane is pending must not re-signal",
        );

        registry.clear();
        scheduler.fire_at(std::time::Instant::now());
        registry.mark_dirty(ElementId::new());
        assert!(!rx.take().is_empty());
        scheduler.fire_at(std::time::Instant::now());
        let semantic_behind_rebuild = ElementId::new();
        registry.record_accessibility_changed(semantic_behind_rebuild);
        assert!(
            rx.take().is_empty(),
            "semantic dirt added behind another pending lane must not re-signal",
        );
        assert!(registry.is_accessibility_changed(semantic_behind_rebuild));
        let _ = registry.drain_all();
        assert!(
            registry.is_accessibility_changed(semantic_behind_rebuild),
            "draining another lane must retain semantic dirt",
        );
    }

    #[test]
    fn rebuild_and_paint_arriving_behind_accessibility_each_wake_the_next_frame() {
        for kind in [DirtyKind::Rebuild, DirtyKind::Paint] {
            let rx = crate::app::wake::WakeSlot::new();
            let clock = Arc::new(crate::animation::SystemAnimationClock)
                as Arc<dyn crate::animation::AnimationClock>;
            let scheduler = crate::scheduler::SchedulerBinding::new(clock, Arc::clone(&rx));
            let registry = DirtyRegistry::with_redraw_signal(scheduler.redraw_signal());
            let accessibility = ElementId::new();
            let later = ElementId::new();
            registry.record_accessibility_changed(accessibility);
            assert!(!rx.take().is_empty());

            // The frame has started and its rebuild/paint phase may already
            // have passed, while the later accessibility gate has not drained.
            scheduler.fire_at(std::time::Instant::now());
            registry.mark_dirty_with_kind(later, kind);
            assert!(
                !rx.take().is_empty(),
                "{kind:?} arriving behind semantic dirt must queue the next frame",
            );

            assert!(
                registry
                    .drain_accessibility_changed()
                    .contains(&accessibility)
            );
            match kind {
                DirtyKind::Rebuild => assert!(registry.is_dirty(later)),
                DirtyKind::Paint => assert!(registry.is_paint_only(later)),
            }
        }
    }

    #[tokio::test]
    async fn test_redraw_channel_coalesces_multiple_marks() {
        let (signal, rx) = test_redraw_signal();
        let registry = DirtyRegistry::with_redraw_signal(signal);

        // Multiple marks should only send one signal (the request coalesces
        // in the window's `WakeSlot` bits).
        registry.mark_dirty(ElementId::new());
        registry.mark_dirty(ElementId::new());
        registry.mark_dirty(ElementId::new());

        assert!(!rx.take().is_empty());
        assert!(rx.take().is_empty());
    }

    #[tokio::test]
    async fn test_redraw_channel_signals_after_drain() {
        // The window's `WakeSlot` bits are cleared by the host's take, not
        // by `drain()`. Use a fresh signal per leg so each "first mark after
        // empty" maps to a fresh wake.
        let (signal_a, rx_a) = test_redraw_signal();
        let registry = DirtyRegistry::with_redraw_signal(signal_a);
        registry.mark_dirty(ElementId::new());
        assert!(!rx_a.take().is_empty());

        registry.drain();

        let (signal_b, rx_b) = test_redraw_signal();
        let registry = DirtyRegistry::with_redraw_signal(signal_b);
        registry.mark_dirty(ElementId::new());
        assert!(!rx_b.take().is_empty());
    }

    #[tokio::test]
    async fn test_no_redraw_signal_still_works() {
        // Registry without a signal should work normally
        let registry = DirtyRegistry::new();

        registry.mark_dirty(ElementId::new());
        assert!(registry.has_dirty());

        let ids = registry.drain();
        assert_eq!(ids.len(), 1);
    }

    #[test]
    fn test_clone_shares_redraw_signal() {
        let (signal, _rx) = test_redraw_signal();
        let registry = DirtyRegistry::with_redraw_signal(signal);

        let cloned = registry.clone();

        // Both should have the signal
        assert!(registry.redraw_signal.is_some());
        assert!(cloned.redraw_signal.is_some());
    }

    #[test]
    fn test_clone_shares_dirty_state() {
        let registry = DirtyRegistry::new();
        let cloned = registry.clone();
        let id = ElementId::new();

        cloned.mark_dirty(id);

        assert!(registry.is_dirty(id));
        assert!(registry.has_dirty());
    }

    #[test]
    fn test_clone_shares_pending_transactions() {
        let registry = DirtyRegistry::new();
        let cloned = registry.clone();
        let id = ElementId::new();
        let transaction = Transaction::animated(AnimationSpec::tween(
            Duration::from_millis(80),
            Curve::Linear,
        ));

        cloned.set_pending_transaction_for(id, transaction.clone());

        assert_eq!(
            registry.take_pending_transactions().get(&id).cloned(),
            Some(transaction)
        );
    }

    #[test]
    fn test_snapshot_copies_without_draining() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();
        registry.mark_dirty(id);

        let snapshot = registry.snapshot();

        assert!(snapshot.contains(&id));
        assert!(registry.is_dirty(id));
    }

    #[test]
    fn paint_only_mark_routes_to_paint_set_not_rebuild_set() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();

        registry.mark_dirty_with_kind(id, DirtyKind::Paint);

        let rebuild = registry.drain();
        let paint = registry.drain_paint_only();
        assert!(rebuild.is_empty(), "rebuild set should be untouched");
        assert!(paint.contains(&id), "paint set should hold the id");
    }

    // A rebuild mark sets no paint aggregate above the element, so a rebuild
    // that reports no change leaves every repaint boundary above it replaying.
    // A paint mark that arrives behind it is what such a boundary reads.
    #[test]
    fn a_paint_mark_behind_a_rebuild_mark_is_kept() {
        let registry = DirtyRegistry::new();
        let plain = ElementId::new();
        let semantic = ElementId::new();
        registry.mark_dirty(plain);
        registry.mark_dirty(semantic);

        registry.mark_dirty_with_kind(plain, DirtyKind::Paint);
        registry.mark_dirty_with_kind_and_accessibility(semantic, DirtyKind::Paint);

        let (rebuild, paint) = registry.drain_all();
        for (id, name) in [(plain, "paint"), (semantic, "paint and accessibility")] {
            assert!(rebuild.contains(&id), "{name}");
            assert!(paint.contains(&id), "{name}");
        }
        assert!(registry.is_accessibility_changed(semantic));
    }

    #[tokio::test]
    async fn a_paint_mark_behind_a_rebuild_mark_does_not_wake_again() {
        let (signal, rx) = test_redraw_signal();
        let registry = DirtyRegistry::with_redraw_signal(signal);
        let id = ElementId::new();
        registry.mark_dirty(id);
        assert!(!rx.take().is_empty());

        registry.mark_dirty_with_kind(id, DirtyKind::Paint);
        registry.mark_dirty_with_kind_and_accessibility(id, DirtyKind::Paint);
        assert!(
            rx.take().is_empty(),
            "the rebuild mark has woken the frame that drains the paint mark"
        );
    }

    #[test]
    fn has_dirty_observes_paint_only_marks() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();
        assert!(!registry.has_dirty());
        registry.mark_dirty_with_kind(id, DirtyKind::Paint);
        assert!(
            registry.has_dirty(),
            "registry should treat paint-only marks as dirty"
        );
    }

    #[test]
    fn mark_dirty_with_kind_rebuild_routes_through_existing_path() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();
        registry.mark_dirty_with_kind(id, DirtyKind::Rebuild);
        let rebuild = registry.drain();
        let paint = registry.drain_paint_only();
        assert!(rebuild.contains(&id));
        assert!(paint.is_empty());
    }

    #[test]
    fn combined_visual_and_accessibility_mark_publishes_both_lanes() {
        let registry = DirtyRegistry::new();
        let paint = ElementId::new();
        let rebuild = ElementId::new();

        registry.mark_dirty_with_kind_and_accessibility(paint, DirtyKind::Paint);
        registry.mark_dirty_with_kind_and_accessibility(rebuild, DirtyKind::Rebuild);

        assert!(registry.is_paint_only(paint));
        assert!(!registry.is_dirty(paint));
        assert!(registry.is_dirty(rebuild));
        assert!(registry.is_accessibility_changed(paint));
        assert!(registry.is_accessibility_changed(rebuild));
    }

    #[test]
    fn idle_shrink_releases_spike_tables_and_preserves_pending_marks() {
        let registry = DirtyRegistry::new();
        let pending = ElementId::new();
        let sets = [
            &registry.inner,
            &registry.paint_only,
            &registry.accessibility_only,
            &registry.layout_changed,
        ];
        for set in sets {
            let mut set = set.write().unwrap();
            set.extend((0..100_000).map(|_| ElementId::new()));
            set.clear();
            assert!(set.capacity() >= 100_000);
        }
        registry.record_layout_changed(pending);
        registry.record_accessibility_changed(pending);

        registry.shrink_idle_capacity(Instant::now());

        assert!(registry.inner.read().unwrap().capacity() <= 128);
        assert!(registry.paint_only.read().unwrap().capacity() <= 128);
        for set in [&registry.accessibility_only, &registry.layout_changed] {
            let set = set.read().unwrap();
            assert_eq!(set.len(), 1);
            assert!(
                set.contains(&pending),
                "idle maintenance preserves raced marks"
            );
            assert!(
                set.capacity() <= 128,
                "a singleton must regain small-set scan cost"
            );
        }
    }

    #[test]
    fn idle_shrink_keeps_small_tables_warm_and_applies_hysteresis() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();
        let mut small = registry.paint_only.write().unwrap();
        small.insert(id);
        small.clear();
        let small_capacity = small.capacity();
        drop(small);
        let mut busy = registry.layout_changed.write().unwrap();
        busy.extend((0..100).map(|_| ElementId::new()));
        busy.reserve(500);
        let busy_capacity = busy.capacity();
        assert!(busy_capacity <= 16 * busy.len().max(64));
        drop(busy);

        registry.shrink_idle_capacity(Instant::now());

        assert_eq!(
            registry.paint_only.read().unwrap().capacity(),
            small_capacity
        );
        assert_eq!(
            registry.layout_changed.read().unwrap().capacity(),
            busy_capacity
        );
    }

    #[cfg(feature = "testing")]
    #[derive(Clone, Default)]
    struct CaretLink {
        running: Arc<std::sync::atomic::AtomicBool>,
        armed: Arc<parking_lot::Mutex<Option<Instant>>>,
    }

    #[cfg(feature = "testing")]
    impl kui_frame::link_thread::LinkControl for CaretLink {
        fn start(&self) {
            self.running
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }

        fn stop(&self) {
            self.running
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }

        fn arm_deadline(&self, at: Instant) {
            *self.armed.lock() = Some(at);
        }

        fn disarm_deadline(&self) {
            *self.armed.lock() = None;
        }

        fn set_period(&self, _period: Duration) {}
    }

    #[cfg(feature = "testing")]
    #[test]
    fn a_caret_wait_until_releases_a_dirty_spike_on_the_first_park_after_four_seconds() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::time::Instant;

        use kui_frame::{Activity, ControlFlow, LinkTick, ManualClock};

        use crate::app::testing::{LoopHarness, LoopHarnessConfig};
        use crate::app::wake::WakeSlot;
        use crate::component::{Empty, InteractionModifiers};
        use crate::layout::Size;

        let timeout = Duration::from_secs(5);
        let period = Duration::from_millis(8);
        let base = Instant::now();
        let clock = Arc::new(ManualClock::new(base));
        let link = CaretLink::default();
        let (mounted, registry_rx) = mpsc::channel();
        let mut harness = LoopHarness::start(
            LoopHarnessConfig {
                clock: clock.clone(),
                wake: WakeSlot::new(),
                link: Box::new(link.clone()),
                period,
                size: Size::new(100.0, 100.0),
                park_delay: Duration::ZERO,
            },
            Box::new(move || {
                let mounted = mounted.clone();
                Box::new(Empty.on_mount(move |ctx| {
                    mounted
                        .send(Arc::clone(ctx.dirty_registry().expect("window registry")))
                        .expect("test receives mounted registry");
                }))
            }),
        );
        harness.settle(timeout);
        let registry = registry_rx.recv_timeout(timeout).expect("mounted view");
        let spike_next = Arc::new(AtomicBool::new(false));
        let spike_capacity = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let (marks, spike, capacity, firings) = (
            Arc::clone(&registry),
            Arc::clone(&spike_next),
            Arc::clone(&spike_capacity),
            Arc::clone(&calls),
        );
        let before = harness.probe();
        let registration =
            harness
                .scheduler()
                .on_frame(Lane::Layout, Activity::Essential, None, move |info| {
                    let is_spike = spike.swap(false, Ordering::SeqCst);
                    let count = if is_spike { 100_000 } else { 1 };
                    // This lane does not wake: the active frame consumes these
                    // marks, so each deadline has exactly one stopped-link park.
                    for id in 1..=count {
                        marks.record_layout_changed(ElementId::from_raw(id));
                    }
                    if is_spike {
                        capacity.store(
                            marks.layout_changed.read().unwrap().capacity(),
                            Ordering::SeqCst,
                        );
                    }
                    firings.fetch_add(1, Ordering::SeqCst);
                    ControlFlow::WaitUntil(info.now + Duration::from_millis(500))
                });
        registration.resume_at(base + Duration::from_millis(500));
        harness.wait_until(timeout, |state| state.parked && state.parks > before.parks);

        // Drain startup's link lifetime before exercising the caret. A
        // parked registration stays active throughout, so Idle cannot run.
        for n in 1..=8 {
            let at = base + period * n;
            clock.set(at);
            if link.running.load(Ordering::SeqCst) {
                harness.tick(LinkTick {
                    timestamp: at,
                    target: at + period,
                    period,
                    native_period: period,
                });
                harness.settle(timeout);
            }
        }
        assert!(!link.running.load(Ordering::SeqCst));
        assert!(registration.is_active());

        let before_spike = harness.probe();
        let calls_before = calls.load(Ordering::SeqCst);
        // Anchor retention to the same fake clock as the caret, independently
        // of how long the worker took to construct the registry in real time.
        registry.layout_changed.write().unwrap().peak =
            RetainedSetPeak::new(base + Duration::from_millis(500));
        spike_next.store(true, Ordering::SeqCst);
        for frame in 0..8 {
            let deadline = link.armed.lock().take().expect("caret deadline armed");
            // Delay the final wake by one caret interval. The first park at
            // four quiet seconds then holds the old spike in the producer,
            // so only the real loop's WaitUntil maintenance can release it.
            let at = if frame == 7 {
                deadline + Duration::from_millis(500)
            } else {
                deadline
            };
            clock.set(at);
            harness.fire_deadline(at);
            let after = harness.settle(timeout);
            assert!(!link.running.load(Ordering::SeqCst));
            assert!(registration.is_active());
            assert_eq!(calls.load(Ordering::SeqCst) - calls_before, frame + 1);
            assert_eq!(after.frames.len() - before_spike.frames.len(), frame + 1);
            assert_eq!(after.parks - before_spike.parks, (frame + 1) as u64);
            if frame % 2 == 1 && frame < 7 {
                assert!(
                    registry.layout_changed.read().unwrap().capacity() >= 100_000,
                    "spike expired before four quiet seconds at frame {frame}"
                );
            }
        }
        assert!(spike_capacity.load(Ordering::SeqCst) >= 100_000);
        // The final drain swaps the former 100k consumer table back into
        // the producer at four seconds of quiet. Removing the real loop's
        // stopped-link WaitUntil check leaves capacity >100k here.
        let retained = registry.layout_changed.read().unwrap().capacity();
        assert!(retained <= 128, "caret retained spike capacity {retained}");
        assert_eq!(harness.probe().parks_with_pending_unarmed, 0);
        harness.shutdown();
    }

    #[test]
    fn idle_window_releases_a_100k_spike_after_two_checked_windows() {
        use crate::alloc_counter::AllocSnapshot;

        // Frequent checks expire at four seconds. After a gap without checks,
        // the first check preserves demand until another full quiet window.
        for frequent_checks in [true, false] {
            let base = Instant::now();
            let mut set: FxHashSet<_> = (0..100_000).map(|_| ElementId::new()).collect();
            let mut peak = RetainedSetPeak::new(base);
            peak.record(set.len());
            let spike_capacity = set.capacity();
            set.clear();
            let pending = ElementId::new();
            set.insert(pending);

            let before = AllocSnapshot::current_thread();
            if frequent_checks {
                for check in 0..120 {
                    let now = base + Duration::from_secs(check) / 30;
                    DirtyRegistry::shrink_idle_set(&mut set, &mut peak, now);
                    assert_eq!(
                        set.capacity(),
                        spike_capacity,
                        "spike released before four quiet seconds at check {check}"
                    );
                }
            }
            DirtyRegistry::shrink_idle_set(&mut set, &mut peak, base + Duration::from_secs(4));
            if !frequent_checks {
                assert_eq!(
                    set.capacity(),
                    spike_capacity,
                    "the first check after a gap must preserve the current peak"
                );
                DirtyRegistry::shrink_idle_set(&mut set, &mut peak, base + Duration::from_secs(6));
            }
            let delta = AllocSnapshot::current_thread().delta_since(before);

            assert_eq!(set.len(), 1);
            assert!(set.contains(&pending), "pending marks must survive expiry");
            assert!(
                set.capacity() <= 128,
                "spike retained {} slots",
                set.capacity()
            );
            assert!(
                delta.dealloc_bytes >= 100_000 * std::mem::size_of::<ElementId>(),
                "the original spike allocation must be released: {delta:?}"
            );
        }
    }

    #[test]
    fn busy_64_frames_keep_3000_id_tables_on_first_idle_check_after_ten_seconds() {
        use crate::alloc_counter::AllocSnapshot;

        let registry = DirtyRegistry::new();
        let base = Instant::now();
        registry.layout_changed.write().unwrap().peak = RetainedSetPeak::new(base);
        let ids: Vec<_> = (0..3000).map(|_| ElementId::new()).collect();
        let mut consumer = FxHashSet::default();
        let mut consumer_peak = RetainedSetPeak::new(base);
        let frame = |consumer: &mut FxHashSet<ElementId>, peak: &mut RetainedSetPeak| {
            for &id in &ids {
                registry.record_layout_changed(id);
            }
            registry.drain_layout_changed_into(consumer);
            peak.record(consumer.len());
            consumer.clear();
        };
        for _ in 0..2 {
            frame(&mut consumer, &mut consumer_peak);
        }
        let capacities = |consumer: &FxHashSet<ElementId>| {
            [
                registry.layout_changed.read().unwrap().capacity(),
                consumer.capacity(),
            ]
        };
        let warm = capacities(&consumer);
        assert!(warm.iter().all(|&capacity| capacity >= ids.len()));

        let before = AllocSnapshot::current_thread();
        let mut now = base;
        // A running link takes no shrink checks, even across many windows.
        for _ in 0..64 {
            now += Duration::from_secs(10) / 64;
            frame(&mut consumer, &mut consumer_peak);
        }
        assert_eq!(now.duration_since(base), Duration::from_secs(10));
        registry.shrink_idle_capacity(now);
        DirtyRegistry::shrink_idle_set(&mut consumer, &mut consumer_peak, now);
        assert_eq!(
            capacities(&consumer),
            warm,
            "first idle check must retain both busy-period tables"
        );
        now += SHRINK_WINDOW - Duration::from_nanos(1);
        registry.shrink_idle_capacity(now);
        DirtyRegistry::shrink_idle_set(&mut consumer, &mut consumer_peak, now);
        assert_eq!(capacities(&consumer), warm, "keep a full quiet window");
        // Returning to the busy workload reuses both halves without regrowth.
        for _ in 0..2 {
            frame(&mut consumer, &mut consumer_peak);
        }
        let delta = AllocSnapshot::current_thread().delta_since(before);
        assert_eq!(delta.allocs, 0, "busy/idle/busy must not regrow: {delta:?}");
        assert_eq!(
            delta.deallocs, 0,
            "first idle check must not shrink: {delta:?}"
        );
    }

    #[test]
    fn sparse_2000_id_frames_keep_capacity_and_allocate_nothing_over_twenty_seconds() {
        use crate::alloc_counter::AllocSnapshot;

        // Check both the requested 1 Hz workload and the 0.5 Hz policy edge.
        for frame_interval in [1, 2] {
            let registry = DirtyRegistry::new();
            let base = Instant::now();
            registry.layout_changed.write().unwrap().peak = RetainedSetPeak::new(base);
            let ids: Vec<_> = (0..2000).map(|_| ElementId::new()).collect();
            let mut consumer = FxHashSet::default();
            let mut consumer_peak = RetainedSetPeak::new(base);
            let frame = |consumer: &mut FxHashSet<ElementId>, peak: &mut RetainedSetPeak| {
                for &id in &ids {
                    registry.record_layout_changed(id);
                }
                registry.drain_layout_changed_into(consumer);
                peak.record(consumer.len());
                consumer.clear();
            };
            // Warm both halves of the actual producer/consumer swap before
            // measuring sparse content frames on an otherwise quiet link.
            for _ in 0..2 {
                frame(&mut consumer, &mut consumer_peak);
            }
            let capacities = |consumer: &FxHashSet<ElementId>| {
                [
                    registry.layout_changed.read().unwrap().capacity(),
                    consumer.capacity(),
                ]
            };
            let warm = capacities(&consumer);
            assert!(warm.iter().all(|&capacity| capacity >= ids.len()));
            let mut capacity_changed = false;
            let before = AllocSnapshot::current_thread();
            for check in 1..=20 * 30 {
                let now = base + Duration::from_secs(check) / 30;
                registry.shrink_idle_capacity(now);
                DirtyRegistry::shrink_idle_set(&mut consumer, &mut consumer_peak, now);
                if check % (frame_interval * 30) == 0 {
                    frame(&mut consumer, &mut consumer_peak);
                }
                capacity_changed |= capacities(&consumer) != warm;
            }
            let delta = AllocSnapshot::current_thread().delta_since(before);
            assert!(
                !capacity_changed && delta.allocs == 0,
                "{frame_interval}s frames lost warm capacity {warm:?}: capacity_changed={capacity_changed}, {delta:?}"
            );
        }
    }

    #[test]
    fn idle_checks_preserve_all_producer_lanes_under_steady_drains() {
        let registry = DirtyRegistry::new();
        let rebuild_ids: Vec<_> = (0..1500).map(|_| ElementId::new()).collect();
        let other_ids: Vec<_> = (0..1500).map(|_| ElementId::new()).collect();
        let mut rebuild = FxHashSet::default();
        let mut paint = FxHashSet::default();
        let mut accessibility = FxHashSet::default();
        let mut layout = FxHashSet::default();
        let mut now = Instant::now();
        let mut frame = || {
            for &id in &rebuild_ids {
                registry.mark_dirty_animation(id);
            }
            for &id in &other_ids {
                registry.mark_lane(id, Lane::Paint);
                registry.record_accessibility_changed(id);
                registry.record_layout_changed(id);
            }
            registry.drain_all_into(&mut rebuild, &mut paint);
            registry.drain_accessibility_changed_into(&mut accessibility);
            registry.drain_layout_changed_into(&mut layout);
            registry.shrink_idle_capacity(now);
            now += Duration::from_millis(100);
        };
        for _ in 0..4 {
            frame();
        }
        let capacities = || {
            [
                &registry.inner,
                &registry.paint_only,
                &registry.accessibility_only,
                &registry.layout_changed,
            ]
            .map(|lane| lane.read().unwrap().capacity())
        };
        let warm = capacities();
        assert!(warm.iter().all(|&capacity| capacity >= 1500));
        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        for _ in 0..64 {
            frame();
            assert_eq!(capacities(), warm);
        }
        let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);
        assert_eq!(delta.allocs, 0, "steady producer drain/idle: {delta:?}");
    }

    #[test]
    fn warm_swap_drains_reuse_paint_and_accessibility_lane_capacity() {
        let registry = DirtyRegistry::new();
        let id = ElementId::new();
        let mut paint = FxHashSet::default();
        let mut accessibility = FxHashSet::default();

        // Warm both halves of each ping-pong buffer: one set receives marks
        // while the other is owned by the frame consumer.
        for _ in 0..2 {
            registry.mark_dirty_with_kind(id, DirtyKind::Paint);
            registry.record_accessibility_changed(id);
            registry.drain_paint_only_into(&mut paint);
            registry.drain_accessibility_changed_into(&mut accessibility);
        }

        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        registry.mark_dirty_with_kind(id, DirtyKind::Paint);
        registry.record_accessibility_changed(id);
        registry.drain_paint_only_into(&mut paint);
        registry.drain_accessibility_changed_into(&mut accessibility);
        let allocations = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);

        assert_eq!(paint.len(), 1);
        assert_eq!(accessibility.len(), 1);
        assert_eq!(
            allocations.allocs, 0,
            "steady-state dirty publication and drain must reuse both owned lane buffers",
        );
    }

    #[tokio::test]
    async fn paint_only_first_mark_pings_the_redraw_signal() {
        let (signal, rx) = test_redraw_signal();
        let registry = DirtyRegistry::with_redraw_signal(signal);
        registry.mark_dirty_with_kind(ElementId::new(), DirtyKind::Paint);
        assert!(
            !rx.take().is_empty(),
            "paint-only mark should still wake the render loop"
        );
    }

    #[tokio::test]
    async fn paint_only_does_not_double_signal_when_rebuild_already_dirty() {
        // Rebuild mark fires the signal first; the follow-on paint-only
        // mark on a different id should not re-signal (the frame is
        // already scheduled).
        let (signal, rx) = test_redraw_signal();
        let registry = DirtyRegistry::with_redraw_signal(signal);
        registry.mark_dirty(ElementId::new());
        assert!(!rx.take().is_empty());
        registry.mark_dirty_with_kind(ElementId::new(), DirtyKind::Paint);
        assert!(
            rx.take().is_empty(),
            "paint-only mark should not re-ping when rebuild already did"
        );
    }
}
