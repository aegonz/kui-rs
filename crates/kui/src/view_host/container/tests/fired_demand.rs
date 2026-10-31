//! Fired Layout targets re-lay only their node's relayout boundary
//! (KUI v2 V1, PERF-06).

use super::*;
use crate::component::{BuildContext, LayoutCtx};
use crate::frame::{Activity, ControlFlow, Lane};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Size};
use crate::render::RenderContext;

#[derive(Clone)]
struct LayoutProbe {
    id: ElementId,
    layouts: Arc<AtomicUsize>,
}

struct LayoutProbeElement {
    id: ElementId,
    layouts: Arc<AtomicUsize>,
}

impl View for LayoutProbe {
    type Element = LayoutProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        LayoutProbeElement {
            id: self.id,
            layouts: Arc::clone(&self.layouts),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.layouts = Arc::clone(&self.layouts);
        false
    }
}

impl Element for LayoutProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        self.layouts.fetch_add(1, Ordering::SeqCst);
        constraints.constrain(Size::new(40.0, 20.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

#[test]
fn a_fired_layout_target_relays_its_node_and_not_its_sibling() {
    let probe_id = ElementId::new();
    let probe_layouts = Arc::new(AtomicUsize::new(0));
    let sibling_layouts = Arc::new(AtomicUsize::new(0));
    let probe = LayoutProbe {
        id: probe_id,
        layouts: Arc::clone(&probe_layouts),
    };
    let sibling = LayoutProbe {
        id: ElementId::new(),
        layouts: Arc::clone(&sibling_layouts),
    };
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory =
        Box::new(move || Box::new(VStack::new((probe.clone(), sibling.clone()))));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    let probe_before = probe_layouts.load(Ordering::SeqCst);
    let sibling_before = sibling_layouts.load(Ordering::SeqCst);
    let full_before = container.full_relayout_passes();

    let _frames =
        container
            .scheduler()
            .on_frame(Lane::Layout, Activity::Essential, Some(probe_id), |_| {
                ControlFlow::Break
            });
    let fired = container
        .scheduler()
        .fire_at(container.scheduler().current_frame_time());
    assert_eq!(fired.layout_targets, vec![probe_id]);
    container.layout();

    assert_eq!(
        probe_layouts.load(Ordering::SeqCst),
        probe_before + 1,
        "the target re-lays"
    );
    assert_eq!(
        sibling_layouts.load(Ordering::SeqCst),
        sibling_before,
        "the clean sibling stays a layout-owner cache hit"
    );
    assert_eq!(
        container.full_relayout_passes(),
        full_before,
        "a fired Layout target is never a full relayout (PERF-06)"
    );
}

#[test]
fn targeted_layout_frames_reuse_dirty_storage_without_allocating() {
    use crate::alloc_counter::AllocSnapshot;
    use crate::frame::{FOREGROUND, FrameInfo, FrameKind, SlotIndex};

    let probe_id = ElementId::new();
    let probe_layouts = Arc::new(AtomicUsize::new(0));
    let probe = LayoutProbe {
        id: probe_id,
        layouts: Arc::clone(&probe_layouts),
    };
    let (handle, wake) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || Box::new(probe.clone()));
    // Construction attaches the same DirtyRegistry that layout drains to the
    // scheduler, so this measures target publication as well as frame firing.
    let mut container = ViewContainer::new(view_factory, handle, wake);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    let scheduler = Arc::clone(container.scheduler());
    let _registration =
        scheduler.on_frame(Lane::Layout, Activity::Essential, Some(probe_id), |_| {
            ControlFlow::Continue
        });
    let begin = scheduler.current_frame_time();
    let period = Duration::from_nanos(8_333_333);
    let frame = |container: &mut ViewContainer, slot: u32| {
        // These generations are process-wide: another window can change them
        // between any two frames. A locally quiet census scan must also reuse
        // its traversal storage, even when no focus request belongs here.
        crate::component::interactive::notify_auto_focus_armed();
        crate::state::notify_focus_request_armed();
        let begin = begin + period * slot;
        let fired = scheduler.fire(
            &FrameInfo {
                slot: SlotIndex(u64::from(slot)),
                begin,
                now: begin,
                target: begin + period,
                deadline: begin + period,
                period,
                native_period: period,
                kind: FrameKind::Animation,
            },
            &FOREGROUND,
        );
        assert_eq!(fired.layout_targets.as_slice(), &[probe_id]);
        assert!(container.dirty_registry.is_layout_changed(probe_id));
        container.layout();
        assert!(!container.dirty_registry.has_layout_changed());
        scheduler.recycle(fired);
    };
    // Warm both halves of the publication/drain buffers and the layout owner.
    for slot in 1..=4 {
        frame(&mut container, slot);
    }
    // Idle maintenance retains these small warm tables, so it does not add
    // allocations to the next run of targeted frames.
    container.shrink_idle_capacity(begin + period * 4);
    let layouts_before = probe_layouts.load(Ordering::SeqCst);
    let full_before = container.full_relayout_passes();
    let before = AllocSnapshot::current_thread();
    for slot in 5..=68 {
        frame(&mut container, slot);
    }
    let delta = AllocSnapshot::current_thread().delta_since(before);

    assert_eq!(probe_layouts.load(Ordering::SeqCst), layouts_before + 64);
    assert_eq!(container.full_relayout_passes(), full_before);
    assert_eq!(
        delta.allocs, 0,
        "64 warm Layout fire/layout frames: {delta:?}"
    );
}

#[test]
fn idle_checks_keep_1500_id_frames_allocation_free_and_capacity_stable() {
    use crate::alloc_counter::AllocSnapshot;

    let probe_id = ElementId::new();
    let probe = LayoutProbe {
        id: probe_id,
        layouts: Arc::new(AtomicUsize::new(0)),
    };
    let (handle, wake) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || Box::new(probe.clone()));
    let mut container = ViewContainer::new(view_factory, handle, wake);
    // Measure dirty-table drains without allocating an accessibility tree
    // response on each frame. Real windows set this latch from the adapter.
    container.set_accessibility_activation(Arc::new(std::sync::atomic::AtomicBool::new(false)));
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    let ids: Vec<_> = (0..1500).map(|_| ElementId::new()).collect();
    let registry = container.dirty_registry();
    let start = Instant::now();
    let period = Duration::from_millis(100);
    let frame = |container: &mut ViewContainer, slot: u32| {
        crate::component::interactive::notify_auto_focus_armed();
        crate::state::notify_focus_request_armed();
        for &id in &ids {
            registry.record_layout_changed(id);
            registry.record_accessibility_changed(id);
        }
        registry.record_layout_changed(probe_id);
        container.layout();
        container.accessibility_update(false, crate::frame::WorkBudget::unbounded());
        container.shrink_idle_capacity(start + period * slot);
    };
    for slot in 0..4 {
        frame(&mut container, slot);
    }
    let capacities = |container: &ViewContainer| {
        [
            container.scratch_layout_changed.capacity(),
            container.accessibility_dirty_scratch.capacity(),
        ]
    };
    let warm_capacities = capacities(&container);
    assert!(warm_capacities.iter().all(|&capacity| capacity >= 1500));
    let before = AllocSnapshot::current_thread();
    // The manual clock crosses three window boundaries during measurement.
    for slot in 4..68 {
        frame(&mut container, slot);
        assert_eq!(capacities(&container), warm_capacities);
    }
    let delta = AllocSnapshot::current_thread().delta_since(before);
    assert_eq!(
        delta.allocs, 0,
        "64 steady frames with idle checks: {delta:?}"
    );
}

#[test]
fn idle_shrink_releases_a_large_frame_before_single_target_layout() {
    use crate::alloc_counter::AllocSnapshot;

    let probe_id = ElementId::new();
    let layouts = Arc::new(AtomicUsize::new(0));
    let probe = LayoutProbe {
        id: probe_id,
        layouts: Arc::clone(&layouts),
    };
    let (handle, wake) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || Box::new(probe.clone()));
    let mut container = ViewContainer::new(view_factory, handle, wake);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    // Warm both producer/consumer halves before the one-frame spike.
    for _ in 0..2 {
        crate::component::interactive::notify_auto_focus_armed();
        crate::state::notify_focus_request_armed();
        container.dirty_registry.record_layout_changed(probe_id);
        container.layout();
    }

    // All consumer windows start at the manual clock's epoch, independent
    // of how long filling the spike tables takes on the test runner.
    let start = Instant::now();
    for peak in [
        &mut container.paint_dirty_scratch_peak,
        &mut container.accessibility_dirty_scratch_peak,
        &mut container.scratch_layout_dirty_peak,
        &mut container.scratch_layout_changed_peak,
    ] {
        *peak = RetainedSetPeak::new(start);
    }
    // One large publication reaches the real layout drain. Unknown retired
    // ids still occupy the table even though they have no live layout target.
    for _ in 0..100_000 {
        container
            .dirty_registry
            .record_layout_changed(ElementId::new());
    }
    container.dirty_registry.record_layout_changed(probe_id);
    container.layout();
    assert!(container.scratch_layout_changed.capacity() >= 100_000);
    assert!(container.scratch_layout_changed.is_empty());
    // The consumed paint/accessibility buffers may still hold the previous
    // frame's ids until their next drain; idle maintenance can discard them.
    for set in [
        &mut container.paint_dirty_scratch,
        &mut container.accessibility_dirty_scratch,
        &mut container.scratch_layout_dirty,
    ] {
        set.extend((0..100_000).map(|_| ElementId::new()));
    }

    container.shrink_idle_capacity(start);
    assert!(container.scratch_layout_changed.capacity() >= 100_000);
    // Advance a manual clock: frequent quiet checks cannot age the spike
    // before the first 2-second window, and the preceding window protects it
    // through the next one.
    for elapsed in [
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(3),
    ] {
        container.shrink_idle_capacity(start + elapsed);
        assert!(container.scratch_layout_changed.capacity() >= 100_000);
    }
    let before_idle = AllocSnapshot::current_thread();
    container.shrink_idle_capacity(start + Duration::from_secs(4));
    let idle = AllocSnapshot::current_thread().delta_since(before_idle);
    assert!(
        idle.dealloc_bytes > 100_000 * std::mem::size_of::<ElementId>(),
        "idle must free the spike tables, not merely hide their capacity: {idle:?}"
    );

    for set in [
        &container.paint_dirty_scratch,
        &container.accessibility_dirty_scratch,
        &container.scratch_layout_dirty,
        &container.scratch_layout_changed,
    ] {
        assert!(set.is_empty());
        assert!(
            set.capacity() <= 128,
            "idle replaces the spike table with a small warm one"
        );
    }
    let layouts_before = layouts.load(Ordering::SeqCst);
    let full_before = container.full_relayout_passes();
    crate::component::interactive::notify_auto_focus_armed();
    crate::state::notify_focus_request_armed();
    let before_frame = AllocSnapshot::current_thread();
    container.dirty_registry.record_layout_changed(probe_id);
    container.layout();
    let frame = AllocSnapshot::current_thread().delta_since(before_frame);
    assert_eq!(
        frame.allocs, 0,
        "the first singleton frame stays warm: {frame:?}"
    );
    assert_eq!(layouts.load(Ordering::SeqCst), layouts_before + 1);
    assert_eq!(container.full_relayout_passes(), full_before);
    assert!(container.scratch_layout_changed.capacity() <= 128);
}

#[test]
fn layout_without_open_overlays_prunes_retired_provider_ids() {
    let (handle, tx) = test_runtime_and_channel();
    // An un-hovered tooltip: a live provider that emits no request.
    let view_factory: ViewFactory = Box::new(|| Box::new(TextView::new("Hover").tooltip("Help")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    assert!(container.declarative_overlays.is_empty());
    let root_id = container
        .reconciler
        .root()
        .expect("mounted root")
        .element_id();
    let mut providers = Vec::new();
    container.overlay_providers.snapshot_into(&mut providers);
    assert_eq!(
        providers.len(),
        1,
        "precondition: the tooltip is the only registered overlay provider"
    );
    let live_id = providers[0];

    for _ in 0..64 {
        // Layout-time virtualizers can retire a mounted provider without a
        // rebuild. Provider deregistration belongs to the next live census.
        let retired_id = ElementId::new();
        container.overlay_providers.register(retired_id);
        container.dirty_registry.record_layout_changed(root_id);
        container.layout();
        container.overlay_providers.snapshot_into(&mut providers);

        assert!(!providers.contains(&retired_id));
        assert!(
            providers.contains(&live_id),
            "the live tooltip stays registered"
        );
        assert_eq!(providers.len(), 1, "retired providers must not accumulate");
    }
}

// Measure steady layout + paint-drain allocations and timing with idle shrinking.
// Run optimized and alone so compile load does not distort timings.
#[test]
#[ignore = "release-mode timing probe; run explicitly with --release --ignored --nocapture"]
fn idle_shrink_steady_workload_timing_probe() {
    use crate::alloc_counter::AllocSnapshot;
    let mut configs = Vec::new();
    for _round in 0..3 {
        for ids in [900_usize, 1500, 4000] {
            configs.push((ids, true));
            configs.push((ids, false));
        }
    }
    for (ids_per_frame, shrink) in configs {
        let probe_id = ElementId::new();
        let layouts = Arc::new(AtomicUsize::new(0));
        let probe = LayoutProbe {
            id: probe_id,
            layouts: Arc::clone(&layouts),
        };
        let (handle, wake) = test_runtime_and_channel();
        let view_factory: ViewFactory = Box::new(move || Box::new(probe.clone()));
        let mut container = ViewContainer::new(view_factory, handle, wake);
        container.resize(Size::new(200.0, 200.0));
        container.rebuild();
        container.layout();
        // A stable set of ids republished every frame (a grid's cells).
        let ids: Vec<ElementId> = (0..ids_per_frame).map(|_| ElementId::new()).collect();
        let registry = Arc::clone(&container.dirty_registry);
        let mut paint_consumer = rustc_hash::FxHashSet::default();
        let simulated_start = Instant::now();
        let period = Duration::from_millis(20);
        let mut paint_consumer_peak = RetainedSetPeak::new(simulated_start);
        let mut one_frame = |container: &mut ViewContainer, slot: u32| {
            crate::component::interactive::notify_auto_focus_armed();
            crate::state::notify_focus_request_armed();
            for id in &ids {
                registry.record_layout_changed(*id);
                registry.mark_lane(*id, Lane::Paint);
            }
            registry.record_layout_changed(probe_id);
            container.layout();
            registry.drain_paint_only_into(&mut paint_consumer);
            paint_consumer_peak.record(paint_consumer.len());
            paint_consumer.clear();
            if shrink {
                // What WindowTask::run does on its Idle decision.
                let now = simulated_start + period * slot;
                container.shrink_idle_capacity(now);
                DirtyRegistry::shrink_idle_set(&mut paint_consumer, &mut paint_consumer_peak, now);
            }
        };
        for slot in 0..8 {
            one_frame(&mut container, slot);
        }
        let before = AllocSnapshot::current_thread();
        let start = std::time::Instant::now();
        // Simulated 50 Hz time spans both retained windows while wall time
        // measures only the actual layout/drain/maintenance work.
        for slot in 8..264 {
            one_frame(&mut container, slot);
        }
        let elapsed = start.elapsed();
        let delta = AllocSnapshot::current_thread().delta_since(before);
        eprintln!(
            "idle shrink ids/frame={ids_per_frame} idle_shrink={shrink}: 256 frames allocs={} alloc_bytes={} per_frame={:?}",
            delta.allocs,
            delta.alloc_bytes,
            elapsed / 256,
        );
        assert_eq!(
            delta.allocs, 0,
            "steady workload must reuse retained tables: ids/frame={ids_per_frame}, idle_shrink={shrink}, {delta:?}"
        );
    }
}
