//! Row lifecycle: deep mount on scroll-in / rebuild (audit A2), deep
//! teardown on item-set replacement (audit A3) and scroll-out
//! recycling (audit A4), and in-place row reconciliation on
//! same-length item swaps (audit H1).

use super::support::*;

use crate::component::data::LifecycleScope;
use crate::component::primitives::RectView;
use crate::reactive::dependency::{DirectDependency, SubscriberTarget};

// ====================================================================
// Row lifecycle: deep mount on scroll-in / rebuild (audit A2)
// ====================================================================

const ITEM_HEIGHT: f32 = 32.0;

/// `(probe's own id, ctx.current_element_id())` pairs recorded by each
/// leaf probe's `on_mount`.
type MountIdLog = Arc<Mutex<Vec<(ElementId, Option<ElementId>)>>>;

/// Shared per-row probe instrumentation, cloned into every probe row.
#[derive(Clone, Default)]
struct ProbeCounters {
    /// `on_mount` calls observed by the NESTED leaf probes.
    mounts: Arc<AtomicUsize>,
    /// `on_unmount` calls observed by the NESTED leaf probes. The row
    /// root has no `Lifecycle`, so only a DEEP teardown walk moves
    /// this — a root-only `on_unmount` cannot.
    unmounts: Arc<AtomicUsize>,
    /// Id pairs from each probe's `on_mount` — pins that the mount
    /// walk stamps every element's OWN id, not an ancestor's.
    mount_ids: MountIdLog,
}

/// Leaf probe counting `on_mount` calls. It lives NESTED under
/// [`ProbeRowElement`], whose root has no `Lifecycle` of its own —
/// so the counter only moves when the mount walk recurses into row
/// descendants. A shallow root-only `on_mount` cannot increment it.
struct MountProbeElement {
    id: ElementId,
    counters: ProbeCounters,
    _price_dependency: Option<DirectDependency>,
}

impl Element for MountProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::ZERO)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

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

impl Lifecycle for MountProbeElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        self.counters.mounts.fetch_add(1, Ordering::SeqCst);
        self.counters
            .mount_ids
            .lock()
            .unwrap()
            .push((self.id, ctx.current_element_id()));
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.counters.unmounts.fetch_add(1, Ordering::SeqCst);
    }
}

/// Row view whose element root holds the probe as a child.
#[derive(Clone)]
struct ProbeRowView {
    counters: ProbeCounters,
    /// When `Some`, each built row subscribes its NESTED probe's id
    /// to this observable — modelling a live-data label whose build
    /// reads it. Teardown must unhook exactly these ids.
    price: Option<Observable<i64>>,
}

struct ProbeRowElement {
    id: ElementId,
    children: Vec<ElementNode>,
}

impl View for ProbeRowView {
    type Element = ProbeRowElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let probe_id = ElementId::new();
        let price_dependency = self.price.as_ref().map(|price| {
            let target =
                SubscriberTarget::for_element(probe_id, ctx, crate::component::DirtyKind::Rebuild);
            DirectDependency::subscribe(price, target).1
        });
        let probe = MountProbeElement {
            id: probe_id,
            counters: self.counters.clone(),
            _price_dependency: price_dependency,
        };
        ProbeRowElement {
            id: ElementId::new(),
            children: vec![ElementNode::new(probe)],
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for ProbeRowElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(100.0, ITEM_HEIGHT))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

fn probe_view_fn(
    counters: &ProbeCounters,
) -> impl Fn(&i32) -> ProbeRowView + Clone + Send + 'static {
    let counters = counters.clone();
    move |_item: &i32| ProbeRowView {
        counters: counters.clone(),
        price: None,
    }
}

/// Like [`probe_view_fn`], but every row's nested probe subscribes
/// to `price` at build time.
fn watch_view_fn(
    counters: &ProbeCounters,
    price: &Observable<i64>,
) -> impl Fn(&i32) -> ProbeRowView + Clone + Send + 'static {
    let counters = counters.clone();
    let price = price.clone();
    move |_item: &i32| ProbeRowView {
        counters: counters.clone(),
        price: Some(price.clone()),
    }
}

fn hook_view_fn(
    counters: &ProbeCounters,
) -> impl Fn(&i32) -> LifecycleScope<RectView> + Clone + Send + 'static {
    let counters = counters.clone();
    move |_item: &i32| {
        let mount_counter = Arc::clone(&counters.mounts);
        let unmount_counter = Arc::clone(&counters.unmounts);
        LifecycleScope::new(RectView::new())
            .on_mount(move |_| {
                mount_counter.fetch_add(1, Ordering::SeqCst);
            })
            .on_unmount(move |_| {
                unmount_counter.fetch_add(1, Ordering::SeqCst);
            })
    }
}

fn probe_mount_context(
    harness: &crate::test_redraw::TestRedrawHarness,
    runtime: &tokio::runtime::Runtime,
) -> MountContext {
    MountContext::new(runtime.handle().clone(), harness.scheduler.clone())
        .with_dirty_registry(harness.registry.clone())
}

/// One bounded layout pass at a viewport showing 5 of the rows —
/// the path a live scroll drives `update_visible_range` through.
fn layout_once<T, V, F>(
    element: &mut LazyVStackElement<T, V, F>,
    env: &Environment,
    harness: &crate::test_redraw::TestRedrawHarness,
    runtime: &tokio::runtime::Runtime,
) where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let runtime_ctx = RuntimeContext::new(runtime.handle().clone());
    let mut layout_ctx = LayoutCtx::new(
        &mut owner,
        env,
        &transaction,
        Instant::now(),
        None,
        Some(&runtime_ctx),
        Some(&harness.storage),
        crate::layout::EdgeInsets::ZERO,
        false,
    );
    Element::layout(
        element,
        BoxConstraints::tight(Size::new(200.0, 5.0 * ITEM_HEIGHT)),
        &mut layout_ctx,
    );
}

/// Self-contained LazyVStack fixture bundling the env, redraw
/// harness, tokio runtime, and the built element, generic over the
/// row view the stack renders. Tests drive layout / mount / rebuild
/// through the methods below.
struct StackRig<V, F>
where
    V: View,
    F: Fn(&i32) -> V + Clone + Send + 'static,
{
    env: Environment,
    harness: crate::test_redraw::TestRedrawHarness,
    runtime: tokio::runtime::Runtime,
    element: LazyVStackElement<i32, V, F>,
}

/// Build a stack of `item_count` items rendered through `view_fn`
/// (not yet laid out or mounted).
fn probe_stack<V, F>(item_count: i32, view_fn: F) -> StackRig<V, F>
where
    V: View,
    F: Fn(&i32) -> V + Clone + Send + 'static,
{
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let view = LazyVStack::new((0..item_count).collect::<Vec<i32>>(), ITEM_HEIGHT, view_fn);
    let mut build_ctx = harness.build_context(&env);
    build_ctx.set_runtime_context(Some(RuntimeContext::new(runtime.handle().clone())));
    let element = view.build(&mut build_ctx);
    StackRig {
        env,
        harness,
        runtime,
        element,
    }
}

impl<V, F> StackRig<V, F>
where
    V: View,
    F: Fn(&i32) -> V + Clone + Send + 'static,
{
    fn layout_once(&mut self) {
        layout_once(&mut self.element, &self.env, &self.harness, &self.runtime);
    }

    fn mount_context(&self) -> MountContext {
        probe_mount_context(&self.harness, &self.runtime)
    }

    /// Mount the LazyVStack through the real recursive mount walk,
    /// exactly like the reconciler does for a live tree.
    fn mount(&mut self) {
        let mut mount_ctx = self.mount_context();
        Reconciler::mount_tree(&mut self.element, &mut mount_ctx);
    }

    /// Number of rows in the element's current visible range.
    fn visible_count(&self) -> usize {
        self.element.last_visible - self.element.first_visible
    }

    /// Rebuild against a view holding `item_count` items — the
    /// `View::rebuild` BuildContext entry point.
    fn rebuild_with_items(&mut self, item_count: i32, view_fn: F) {
        self.rebuild_with_item_values((0..item_count).collect(), view_fn);
    }

    /// Rebuild against a view holding exactly `items` — the
    /// same-length-swap entry point. Returns `View::rebuild`'s
    /// changed bit.
    fn rebuild_with_item_values(&mut self, items: Vec<i32>, view_fn: F) -> bool {
        let view = LazyVStack::new(items, ITEM_HEIGHT, view_fn);
        let mut build_ctx = self.harness.build_context(&self.env);
        build_ctx.set_runtime_context(Some(RuntimeContext::new(self.runtime.handle().clone())));
        View::rebuild(&view, &mut self.element, &mut build_ctx)
    }

    /// Element id of the leaf probe nested under the rendered row
    /// for `item_index`.
    fn probe_id_for_item(&self, item_index: usize) -> ElementId {
        let slot = self.element.item_to_slot[&item_index];
        self.element.rendered_elements[slot].as_ref().children()[0]
            .as_ref()
            .element_id()
    }
}

#[test]
fn reconciler_is_sole_recursive_owner_for_lazy_vstack_rows() {
    let counters = ProbeCounters::default();
    let mut rig = probe_stack(20, hook_view_fn(&counters));
    rig.layout_once();

    let mut mount_ctx = rig.mount_context();
    Lifecycle::on_mount(&mut rig.element, &mut mount_ctx);
    let lifecycle_ctx = LifecycleContext::new(
        Instant::now(),
        RuntimeContext::new(rig.runtime.handle().clone()),
    )
    .with_state_storage(Some(Arc::clone(&rig.harness.storage)));
    Lifecycle::on_unmount(&mut rig.element, &lifecycle_ctx);

    assert_eq!(counters.mounts.load(Ordering::SeqCst), 0);
    assert_eq!(counters.unmounts.load(Ordering::SeqCst), 0);
}

#[test]
fn scrolled_in_rows_are_mounted_deep() {
    let counters = ProbeCounters::default();
    let mut rig = probe_stack(50, probe_view_fn(&counters));

    // Rows built before the stack's own mount remain ordinary, unmounted
    // children for the reconciler's upcoming recursive walk.
    rig.layout_once();
    assert_eq!(
        counters.mounts.load(Ordering::SeqCst),
        0,
        "rows must not mount before the stack itself mounts"
    );

    rig.mount();

    let initial = counters.mounts.load(Ordering::SeqCst);
    assert_eq!(
        initial,
        rig.visible_count(),
        "exactly the visible rows mount, once each — more is a double mount, fewer a skip"
    );

    // Scroll far enough that every visible row is a fresh build,
    // then re-run layout (runs update_visible_range).
    let first_range = rig.element.first_visible..rig.element.last_visible;
    rig.element.set_scroll_offset(20.0 * ITEM_HEIGHT);
    rig.layout_once();

    let newly_visible = (rig.element.first_visible..rig.element.last_visible)
        .filter(|index| !first_range.contains(index))
        .count();
    assert!(newly_visible > 0, "scroll must bring fresh rows into view");
    let after = counters.mounts.load(Ordering::SeqCst);
    assert_eq!(
        after,
        initial + newly_visible,
        "each scrolled-in row mounts exactly once (initial {initial}, newly visible {newly_visible})"
    );
}

#[test]
fn rows_rebuilt_after_mount_are_mounted_deep() {
    let counters = ProbeCounters::default();
    let view_fn = probe_view_fn(&counters);
    let mut rig = probe_stack(50, view_fn.clone());

    rig.layout_once();
    rig.mount();
    let initial = counters.mounts.load(Ordering::SeqCst);
    assert_eq!(
        initial,
        rig.visible_count(),
        "exactly the visible rows mount, once each — more is a double mount, fewer a skip"
    );

    // An items.len() change clears every rendered row;
    // update_visible_range then rebuilds the visible ones inside
    // View::rebuild — the BuildContext entry point.
    rig.rebuild_with_items(60, view_fn);

    let rebuilt = rig.visible_count();
    let after = counters.mounts.load(Ordering::SeqCst);
    assert_eq!(
        after,
        initial + rebuilt,
        "each rebuilt visible row mounts exactly once (initial {initial}, rebuilt {rebuilt})"
    );
}

/// Rows built before the stack mounts remain ordinary children. The
/// reconciler's normal recursive walk reaches them and stamps each
/// descendant's own id on the context.
#[test]
fn premount_lazy_rows_mount_in_normal_walk() {
    let counters = ProbeCounters::default();
    let mut rig = probe_stack(50, probe_view_fn(&counters));

    // Layout before mounting realizes rows without invoking lifecycle.
    rig.layout_once();
    assert_eq!(counters.mounts.load(Ordering::SeqCst), 0);

    rig.mount();

    let expected = rig.visible_count();
    assert_eq!(
        counters.mounts.load(Ordering::SeqCst),
        expected,
        "the normal reconciler walk must mount every realized row"
    );
    let seen = counters.mount_ids.lock().unwrap();
    assert_eq!(seen.len(), expected);
    for (own_id, ctx_id) in seen.iter() {
        assert_eq!(
            Some(*own_id),
            *ctx_id,
            "each probe must observe its own element id during the reconciler walk"
        );
    }
}

// ====================================================================
// Row teardown on item-set replacement (audit A3)
// ====================================================================

/// An `items.len()` change drops every rendered row. Each dropped
/// row's WHOLE subtree must go through the blessed deep teardown:
/// nested `on_unmount` fires and `use_state` slots drop.
/// `ElementId`s are never recycled, so anything skipped leaks for
/// the life of the process (and keeps getting dirty-marked by every
/// later observable write).
#[test]
fn item_count_change_unmounts_previous_rows() {
    let counters = ProbeCounters::default();
    let view_fn = probe_view_fn(&counters);
    let mut rig = probe_stack(10, view_fn.clone());
    rig.layout_once();
    rig.mount();

    let visible = rig.element.rendered_elements.len();
    assert!(visible > 0, "precondition: rows rendered");
    // Seed a use_state slot for a row DESCENDANT, like any
    // interactive row child would hold.
    let probe_id = rig.probe_id_for_item(rig.element.first_visible);
    let _ = crate::state::get_or_init_state(
        &rig.harness.storage,
        probe_id,
        crate::state::StateSlot::Positional(0),
        crate::state::OwnerInvalidation::Never,
        || 0_u32,
    );
    assert!(rig.harness.storage.read().has_state_for(probe_id));

    // Length change replaces the item set.
    rig.rebuild_with_items(7, view_fn);

    assert_eq!(
        counters.unmounts.load(Ordering::SeqCst),
        visible,
        "every rendered row must be deep-unmounted when the item set is replaced"
    );
    assert!(
        !rig.harness.storage.read().has_state_for(probe_id),
        "replaced rows' descendants must drop their state slots"
    );
}

/// Replacing the item set before mount must leave only the current rows in the
/// child tree consumed by the normal reconciler walk.
#[test]
fn premount_item_set_replacement_mounts_only_current_rows() {
    let counters = ProbeCounters::default();
    let view_fn = probe_view_fn(&counters);
    let mut rig = probe_stack(50, view_fn.clone());

    // Pre-mount layout realizes the initial rows.
    rig.layout_once();

    // Swap to a smaller item set before the reconciler's mount walk.
    rig.rebuild_with_items(7, view_fn);
    let expected = rig.visible_count();
    rig.mount();
    assert_eq!(
        counters.mounts.load(Ordering::SeqCst),
        expected,
        "only rows retained after the pre-mount replacement may mount"
    );
}

// ====================================================================
// Row teardown on scroll-out recycling (audit A4)
// ====================================================================

/// A row scrolled out of the buffer is recycled. Its WHOLE subtree
/// must go through the blessed deep teardown — a root-only
/// `on_unmount` leaves every interactive descendant subscribed to
/// its observables (each leaked id then re-marked dirty on every
/// later write) and its state slots stranded forever.
#[test]
fn recycled_row_descendants_unsubscribe_from_observables() {
    let counters = ProbeCounters::default();
    let price = Observable::new(0_i64);
    let mut rig = probe_stack(50, watch_view_fn(&counters, &price));
    rig.layout_once();
    rig.mount();

    let old_rows = rig.element.rendered_elements.len();
    assert_eq!(
        price.subscriber_count(),
        old_rows,
        "precondition: each rendered row holds one subscribed descendant"
    );
    // Seed a use_state slot for a row descendant about to scroll out.
    let probe_id = rig.probe_id_for_item(rig.element.first_visible);
    let _ = crate::state::get_or_init_state(
        &rig.harness.storage,
        probe_id,
        crate::state::StateSlot::Positional(0),
        crate::state::OwnerInvalidation::Never,
        || 0_u32,
    );

    // Scroll far past the buffer: every old row leaves the window
    // and the next layout pass recycles it.
    rig.element.set_scroll_offset(30.0 * ITEM_HEIGHT);
    rig.layout_once();

    assert_eq!(
        counters.unmounts.load(Ordering::SeqCst),
        old_rows,
        "every scrolled-out row must be deep-unmounted"
    );
    assert_eq!(
        price.subscriber_count(),
        rig.element.rendered_elements.len(),
        "scrolled-out rows' descendants must be unsubscribed — only live rows may remain"
    );
    assert!(
        !rig.harness.storage.read().has_state_for(probe_id),
        "recycled rows' descendants must drop their state slots"
    );
}

/// A recycle batch drops exactly the removed rows' retained leases even when
/// 100,000 unrelated publishers are live. There is no source registry to scan.
#[test]
fn recycle_batch_is_invariant_to_unrelated_live_sources() {
    let unrelated = (0..100_000)
        .map(|index| Observable::new(index as u64))
        .collect::<Vec<_>>();
    let counters = ProbeCounters::default();
    let price = Observable::new(0_i64);
    let mut rig = probe_stack(50, watch_view_fn(&counters, &price));
    rig.layout_once();
    rig.mount();
    let old_rows = rig.element.rendered_elements.len();
    assert!(old_rows > 1, "fixture must recycle several rows");

    // Scroll far past the buffer: every old row leaves the window and
    // the next layout pass recycles the whole batch.
    rig.element.set_scroll_offset(30.0 * ITEM_HEIGHT);
    rig.layout_once();

    assert_eq!(
        counters.unmounts.load(Ordering::SeqCst),
        old_rows,
        "precondition: the scroll must recycle every old row"
    );
    assert_eq!(
        price.subscriber_count(),
        rig.element.rendered_elements.len(),
        "only current rows may retain exact price edges",
    );
    assert!(
        unrelated
            .iter()
            .all(|source| source.subscriber_count() == 0),
        "unrelated publishers must remain untouched by row teardown",
    );
}

// ====================================================================
// In-place row reconciliation on same-length item swaps (audit H1)
// ====================================================================

/// Minimal data-bearing row: the element stores the item value it
/// was last built / rebuilt from — the stand-in for "what the row
/// displays on screen".
#[derive(Clone)]
struct ValueRowView {
    value: i32,
}

struct ValueRowElement {
    id: ElementId,
    value: i32,
}

impl View for ValueRowView {
    type Element = ValueRowElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ValueRowElement {
            id: ElementId::new(),
            value: self.value,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.value != self.value;
        element.value = self.value;
        changed
    }
}

impl Element for ValueRowElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(100.0, ITEM_HEIGHT))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

fn value_view_fn() -> impl Fn(&i32) -> ValueRowView + Clone + Send + 'static {
    |item: &i32| ValueRowView { value: *item }
}

impl<F> StackRig<ValueRowView, F>
where
    F: Fn(&i32) -> ValueRowView + Clone + Send + 'static,
{
    /// Value the rendered row for `item_index` currently holds —
    /// the observable stand-in for what the row displays.
    fn displayed_value(&self, item_index: usize) -> i32 {
        let slot = self.element.item_to_slot[&item_index];
        self.element.rendered_elements[slot]
            .as_ref()
            .as_any()
            .downcast_ref::<ValueRowElement>()
            .expect("value stack rows are ValueRowElement")
            .value
    }

    /// ElementId of the rendered row for `item_index` (identity probe).
    fn row_id_for_item(&self, item_index: usize) -> ElementId {
        let slot = self.element.item_to_slot[&item_index];
        self.element.rendered_elements[slot].as_ref().element_id()
    }
}

/// H1 regression: change detection was length-only. A same-length
/// item replacement (in-place update, sort, equal-count filter —
/// the standard streaming-watchlist shape) updated `element.items`
/// but never reconciled the retained rows — `update_visible_range`
/// builds only indices absent from `item_to_slot`, so every visible
/// row kept displaying the OLD item forever.
#[test]
fn same_length_item_swap_reconciles_visible_rows_in_place() {
    let view_fn = value_view_fn();
    let mut rig = probe_stack(50, view_fn.clone());
    rig.layout_once();
    rig.mount();

    let visible: Vec<usize> = (rig.element.first_visible..rig.element.last_visible).collect();
    assert!(!visible.is_empty(), "precondition: rows rendered");
    for &index in &visible {
        assert_eq!(
            rig.displayed_value(index),
            index as i32,
            "precondition: rows display the original items"
        );
    }
    let ids_before: Vec<ElementId> = visible.iter().map(|&i| rig.row_id_for_item(i)).collect();

    // Same-length replacement: every value shifts by +1000.
    let changed = rig.rebuild_with_item_values((0..50).map(|v| v + 1000).collect(), view_fn);

    for &index in &visible {
        assert_eq!(
            rig.displayed_value(index),
            index as i32 + 1000,
            "visible rows must reconcile to the swapped item data, not display stale items"
        );
    }
    assert!(
        changed,
        "a content-bearing swap must report changed so layout is re-requested"
    );

    // Reconcile-in-place, not teardown + rebuild: row element
    // identity (state slots, subscriptions, in-flight animations)
    // survives a same-item update.
    let ids_after: Vec<ElementId> = visible.iter().map(|&i| rig.row_id_for_item(i)).collect();
    assert_eq!(
        ids_before, ids_after,
        "retained rows must keep their element identity across the swap"
    );
}

/// Guard for the H1 fix: a rebuild with IDENTICAL same-length items
/// must not report a change — the per-row reconcile diffs, so a
/// no-op parent rebuild must not trigger a spurious layout pass.
#[test]
fn identical_item_rebuild_reports_unchanged() {
    let view_fn = value_view_fn();
    let mut rig = probe_stack(50, view_fn.clone());
    rig.layout_once();
    rig.mount();

    let changed = rig.rebuild_with_item_values((0..50).collect(), view_fn);
    assert!(
        !changed,
        "an identical same-length item set must not report a structural change"
    );
}

/// Dirty-tracked twin of [`ValueRowView`]: the element root carries
/// [`DirtyFlags`], so [`Reconciler::reconcile_any`]'s dirty-skip
/// applies to it. (`ValueRowElement` has no dirty tracking, so the
/// skip can never fire for it.)
#[derive(Clone)]
struct TrackedValueRowView {
    value: i32,
}

struct TrackedValueRowElement {
    id: ElementId,
    value: i32,
    dirty: DirtyFlags,
}

impl View for TrackedValueRowView {
    type Element = TrackedValueRowElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        TrackedValueRowElement {
            id: ElementId::new(),
            value: self.value,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.value != self.value;
        element.value = self.value;
        changed
    }
}

impl Element for TrackedValueRowElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(100.0, ITEM_HEIGHT))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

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

fn tracked_value_view_fn() -> impl Fn(&i32) -> TrackedValueRowView + Clone + Send + 'static {
    |item: &i32| TrackedValueRowView { value: *item }
}

impl<F> StackRig<TrackedValueRowView, F>
where
    F: Fn(&i32) -> TrackedValueRowView + Clone + Send + 'static,
{
    /// Value the rendered dirty-tracked row for `item_index` holds.
    fn displayed_value(&self, item_index: usize) -> i32 {
        let slot = self.element.item_to_slot[&item_index];
        self.element.rendered_elements[slot]
            .as_ref()
            .as_any()
            .downcast_ref::<TrackedValueRowElement>()
            .expect("tracked stack rows are TrackedValueRowElement")
            .value
    }
}

/// Documented framework semantic, inherited as-is from
/// [`Reconciler::reconcile_any`] (ForEach parity —
/// `test_for_each_dirty_skip_with_reconcile_any`): a retained row
/// whose dirty-tracked root is fully CLEAN skips its rebuild, even
/// when the same-length swap changed the item value feeding it — the
/// row keeps displaying the stale value and reports no change.
/// Prop-fed rows under clean dirty-tracked roots are NOT refreshed by
/// an item swap; observable-driven rows are the blessed pattern for
/// live row data. This pin makes any future change to the skip rule
/// a loud, deliberate decision rather than a silent behavior shift.
#[test]
fn dirty_tracked_clean_rows_skip_same_length_item_swap() {
    let view_fn = tracked_value_view_fn();
    let mut rig = probe_stack(50, view_fn.clone());
    rig.layout_once();
    rig.mount();

    let visible: Vec<usize> = (rig.element.first_visible..rig.element.last_visible).collect();
    assert!(!visible.is_empty(), "precondition: rows rendered");

    // Fresh rows are born rebuild-dirty; clear every rendered row's
    // flags so the per-row reconcile sees fully clean dirty-tracked
    // roots — the steady state after a serviced frame.
    for node in &mut rig.element.rendered_elements {
        node.as_mut()
            .dirty_flags_mut()
            .expect("tracked rows expose dirty flags")
            .clear_rebuild();
    }

    // Same-length replacement: every value shifts by +1000, but every
    // clean dirty-tracked row legitimately SKIPS its reconcile.
    let changed = rig.rebuild_with_item_values((0..50).map(|v| v + 1000).collect(), view_fn);

    for &index in &visible {
        assert_eq!(
            rig.displayed_value(index),
            index as i32,
            "a clean dirty-tracked row skips the swap and keeps its stale value — \
             if this fires, the dirty-skip rule changed; re-decide the semantic deliberately"
        );
    }
    assert!(
        !changed,
        "skipped rows must not report a change to the parent rebuild"
    );
}

// ====================================================================
// Scroll-realized rows resolve the scoped environment (audit C-023)
// ====================================================================

/// Audit C-023: rows realized by SCROLLING are built on the layout path
/// (`update_visible_range` from `Element::layout`), so a styling scope
/// above the stack must be live during layout. Before the layout-time
/// env threading, scrolled-in rows baked in the ROOT env's color/font
/// until a later rebuild healed them.
#[test]
fn scroll_realized_rows_resolve_styling_scope_env_at_layout() {
    use crate::component::primitives::{TextElement, TextView};

    type Row = fn(&i32) -> TextView;
    type Stack = LazyVStackElement<i32, TextView, Row>;

    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let runtime_ctx = RuntimeContext::new(runtime.handle().clone());
    let row: Row = |item| TextView::new(format!("row {item}"));
    let view = crate::component::layout::StylingScope::new(
        LazyVStack::new((0..50).collect::<Vec<i32>>(), ITEM_HEIGHT, row),
        crate::environment::ForegroundColor(crate::style::Color::RED),
    );
    let mut build_ctx = harness.build_context(&env);
    build_ctx.set_runtime_context(Some(runtime_ctx.clone()));
    let mut scope = View::build(&view, &mut build_ctx);

    let transaction = Transaction::default();
    {
        let mut owner = LayoutOwner::new();
        let mut layout_ctx = LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            Instant::now(),
            None,
            Some(&runtime_ctx),
            Some(&harness.storage),
            crate::layout::EdgeInsets::ZERO,
            false,
        );
        Element::layout(
            &mut scope,
            BoxConstraints::tight(Size::new(200.0, 5.0 * ITEM_HEIGHT)),
            &mut layout_ctx,
        );
    }

    let stack = scope.children_mut()[0]
        .as_element_mut()
        .as_any_mut()
        .downcast_mut::<Stack>()
        .expect("scope wraps the stack");
    assert!(
        !stack.item_to_slot.contains_key(&32),
        "precondition: row 32 must not be realized before the scroll"
    );
    stack.set_scroll_offset(30.0 * ITEM_HEIGHT);
    {
        let mut owner = LayoutOwner::new();
        let mut layout_ctx = LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            Instant::now(),
            None,
            Some(&runtime_ctx),
            Some(&harness.storage),
            crate::layout::EdgeInsets::ZERO,
            false,
        );
        Element::layout(
            &mut scope,
            BoxConstraints::tight(Size::new(200.0, 5.0 * ITEM_HEIGHT)),
            &mut layout_ctx,
        );
    }

    let stack = scope.children()[0]
        .as_any()
        .downcast_ref::<Stack>()
        .expect("scope wraps the stack");
    let slot = stack.item_to_slot[&32];
    let text = stack.rendered_elements[slot]
        .as_any()
        .downcast_ref::<TextElement>()
        .expect("row is a text element");
    assert_eq!(
        text.style().color,
        crate::style::Color::RED,
        "scroll-realized rows must resolve the scoped foreground color at \
         layout, without waiting for a rebuild (audit C-023)"
    );
}
