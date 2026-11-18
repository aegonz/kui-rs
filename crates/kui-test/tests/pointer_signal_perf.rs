//! Regression: pointer-signal hit-testing must scale sub-linearly with
//! sibling count.
//!
//! Every wheel/precision-scroll sample finds the deepest pointer-signal
//! target at its current position through the unified capability-tagged
//! spatial index (filtering `SCROLL | OPAQUE` via
//! `query_point_with_caps`). Lookup remains O(log n) in the number of
//! sibling targets the cursor could land on.
//!
//! The test dispatches stateless samples against a tree
//! whose root is a single `VStack` with a wide sibling band of pointer-
//! signal-participating recorder leaves. The recursive walker had
//! to check each sibling's bounds in reverse z-order until it found one
//! containing the hit point; the spatial index returns the same target
//! in `O(log n)` comparisons regardless of n.
//!
//! Wall-clock time is asserted against a generous bound that the
//! current implementation meets comfortably; the bound exists to lock
//! in the win going forward, not to micro-benchmark individual
//! nanoseconds. The numerical floor is intentionally loose because
//! wall-clock is noisy in shared CI runners; an order-of-magnitude
//! regression is the failure mode this test is designed to catch.

use std::time::{Duration, Instant};
use std::{
    sync::Arc,
    sync::atomic::{AtomicUsize, Ordering},
};

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, EventHandler, EventOutcome, EventTimestamp,
    LayoutCtx, PointerGestureEvent, PointerSignalEvent, VStack, View,
};
use kui::composites::{ScrollView, ScrollbarVisibility};
use kui::event::{
    PointerMomentumEvent, PointerMomentumPhase, WheelSequenceEvent, WheelSequenceId,
    WheelSequenceKind,
};
use kui::input::ScrollDelta;
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Rect, Size};
use kui::render::RenderContext;
use kui::style::Color;
use kui::{Empty, InteractionModifiers, LayoutModifiers, RectView};
use kui_test::Harness;

#[global_allocator]
static ALLOCATOR: kui::alloc_counter::SystemCountingAllocator =
    kui::alloc_counter::SystemCountingAllocator::system();

/// Wall-clock budgets below are calibrated on developer M-class
/// hardware. Shared CI runners (2 cores, noisy neighbors) execute the
/// same steady-state code ~3-5× slower, so the budget is scaled 4×
/// when `CI` is set. The catastrophic signatures these gates exist to
/// catch (linear sibling scan, O(N²) bubble walk) sit 10-100× above
/// steady state and still trip the scaled bound; the finer
/// regression-to-safe-recursive case is only caught at the tight
/// local budget, which is where perf work actually runs.
fn perf_budget(local: Duration) -> Duration {
    if std::env::var_os("CI").is_some() {
        local * 4
    } else {
        local
    }
}

/// Recorder leaf that participates in pointer signals but returns
/// `Ignored` from `on_pointer_signal`. Used by the bubble-walk perf
/// test to force the dispatcher to walk every ancestor (a handled
/// outcome short-circuits the walk; ignored does not).
#[derive(Clone, Debug)]
struct PassThroughSignalView {
    id: ElementId,
    width: f32,
    height: f32,
    deliveries: Arc<AtomicUsize>,
}

struct PassThroughSignalElement {
    id: ElementId,
    width: f32,
    height: f32,
    deliveries: Arc<AtomicUsize>,
    dirty: DirtyFlags,
}

impl View for PassThroughSignalView {
    type Element = PassThroughSignalElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        PassThroughSignalElement {
            id: self.id,
            width: self.width,
            height: self.height,
            deliveries: Arc::clone(&self.deliveries),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.width = self.width;
        element.height = self.height;
        element.deliveries = Arc::clone(&self.deliveries);
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for PassThroughSignalElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(self.width, self.height)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn participates_in_pointer_signals(&self) -> bool {
        true
    }
}

impl EventHandler for PassThroughSignalElement {
    fn on_pointer_signal(&mut self, _event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        self.deliveries.fetch_add(1, Ordering::Relaxed);
        // Return Ignored so the bubble walk visits every ancestor.
        EventOutcome::ignored()
    }
}

/// Build a `depth`-deep chain of `VStack`s wrapping `leaf`. Used by the
/// correctness test below to keep the tree's leaf hit-testable through a
/// deep chain of non-participating ancestors.
fn nest_vstack(depth: usize, leaf: Box<dyn AnyView>) -> Box<dyn AnyView> {
    let mut node = leaf;
    for _ in 0..depth {
        let children: Vec<Box<dyn AnyView>> = vec![node];
        node = Box::new(VStack::new(children));
    }
    node
}

fn stationary_scroll_harness(row_count: usize, deliveries: &Arc<AtomicUsize>) -> Harness {
    let deliveries_for_view = Arc::clone(deliveries);
    let view_factory = move || -> Box<dyn AnyView> {
        let mut rows: Vec<Box<dyn AnyView>> = Vec::with_capacity(row_count);
        for index in 0..row_count {
            let row = PassThroughSignalView {
                id: ElementId::new(),
                width: 200.0,
                height: 1.0,
                deliveries: Arc::clone(&deliveries_for_view),
            };
            if index == 0 {
                rows.push(Box::new(row.key("first-row")));
            } else {
                rows.push(Box::new(row));
            }
        }
        Box::new(
            ScrollView::vertical(VStack::new(rows))
                .scrollbar_visibility(ScrollbarVisibility::Hidden)
                .frame_size(200.0, 100.0),
        )
    };
    Harness::builder()
        .size(200.0, 100.0)
        .record_dispatch(false)
        .build(view_factory)
}

#[test]
fn wheel_sequence_momentum_updates_do_not_allocate_or_clone_the_path() {
    const DEPTH: usize = 32;
    const UPDATES: u64 = 128;

    let view_factory = || -> Box<dyn AnyView> {
        let scroll: Box<dyn AnyView> = Box::new(
            ScrollView::vertical(RectView::new().size(120.0, 5_000.0))
                .scrollbar_visibility(ScrollbarVisibility::Hidden)
                .frame_size(120.0, 200.0),
        );
        nest_vstack(DEPTH, scroll)
    };
    let mut h = Harness::builder()
        .size(120.0, 200.0)
        .record_dispatch(false)
        .build(view_factory);
    h.pump_until_idle();

    let epoch = h.now();
    let timestamp_at = |elapsed_ms: u64| {
        EventTimestamp::new(
            epoch + Duration::from_millis(elapsed_ms),
            epoch + Duration::from_millis(elapsed_ms),
            elapsed_ms,
        )
    };
    let id = WheelSequenceId(1);
    let container = h.container_mut();

    let warm_ordinary = container.handle_pointer_signal_input(PointerSignalEvent::Scroll {
        delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
        x: 20.0,
        y: 20.0,
        timestamp: timestamp_at(0),
    });
    assert!(warm_ordinary.is_handled());
    let ordinary_before = kui::alloc_counter::AllocSnapshot::current_thread();
    for tick in 0..UPDATES {
        let outcome = container.handle_pointer_signal_input(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
            x: 20.0,
            y: 20.0,
            timestamp: timestamp_at(1 + tick),
        });
        assert!(outcome.is_handled());
    }
    let ordinary_delta =
        kui::alloc_counter::AllocSnapshot::current_thread().delta_since(ordinary_before);

    let _ = container.handle_wheel_sequence_input(WheelSequenceEvent {
        id,
        kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomStart {
            x: 20.0,
            y: 20.0,
            timestamp: timestamp_at(200),
        }),
    });
    let direct_update = container.handle_wheel_sequence_input(WheelSequenceEvent {
        id,
        kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomUpdate {
            pan_delta: (0.0, -8.0),
            scale_delta: 0.0,
            x: 20.0,
            y: 20.0,
            timestamp: timestamp_at(210),
        }),
    });
    assert!(direct_update.is_handled());
    let _ = container.handle_wheel_sequence_input(WheelSequenceEvent {
        id,
        kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomEnd {
            x: 20.0,
            y: 20.0,
            timestamp: timestamp_at(220),
        }),
    });
    let momentum_start = container.handle_wheel_sequence_input(WheelSequenceEvent {
        id,
        kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
            signal: PointerSignalEvent::Scroll {
                delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
                x: 20.0,
                y: 20.0,
                timestamp: timestamp_at(230),
            },
            phase: PointerMomentumPhase::Start,
        }),
    });
    assert!(momentum_start.is_handled());

    let before = kui::alloc_counter::AllocSnapshot::current_thread();
    for tick in 0..UPDATES {
        let outcome = container.handle_wheel_sequence_input(WheelSequenceEvent {
            id,
            kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
                signal: PointerSignalEvent::Scroll {
                    delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
                    x: 20.0,
                    y: 20.0,
                    timestamp: timestamp_at(240 + tick),
                },
                phase: PointerMomentumPhase::Update,
            }),
        });
        assert!(outcome.is_handled());
    }
    let delta = kui::alloc_counter::AllocSnapshot::current_thread().delta_since(before);
    // A path this deep intentionally spills the dispatcher's iterative
    // ancestor stack. Momentum must match an equal number of ordinary routed
    // samples: the latched path itself adds no allocation or copy on top of
    // that shared deep-route baseline.
    assert_eq!(delta, ordinary_delta);
}

#[test]
fn pointer_signal_current_hit_test_scales_sub_linear_in_sibling_count() {
    // Wide sibling band: `SIBLINGS` `RectView` rows in a single
    // `VStack`. Every row is an explicit signal probe, so the spatial index
    // has `SIBLINGS`
    // scroll-capable entries. The recursive walker the migration
    // replaced had to check each sibling's bounds in reverse z-order
    // until it found the hit; the spatial R-tree returns the answer in
    // `O(log n)` regardless of sibling count.
    //
    // The cursor lands on the *first* (top-most in the y-axis) row so
    // the recursive walker has to scan all `SIBLINGS` rows in reverse
    // before finding the hit — worst case for the linear search,
    // best case for surfacing the R-tree's algorithmic win.
    const SIBLINGS: usize = 2_000;
    const ROW_HEIGHT: f32 = 1.0;
    const ITERATIONS: u32 = 500;

    let deliveries = Arc::new(AtomicUsize::new(0));
    let deliveries_for_view = Arc::clone(&deliveries);
    let view_factory = move || -> Box<dyn AnyView> {
        let mut children: Vec<Box<dyn AnyView>> = Vec::with_capacity(SIBLINGS);
        for _ in 0..SIBLINGS {
            children.push(Box::new(PassThroughSignalView {
                id: ElementId::new(),
                width: 200.0,
                height: ROW_HEIGHT,
                deliveries: Arc::clone(&deliveries_for_view),
            }));
        }
        Box::new(VStack::new(children))
    };
    let mut h = Harness::builder()
        .size(200.0, (SIBLINGS as f32) * ROW_HEIGHT + 10.0)
        .record_dispatch(false)
        .build(view_factory);
    h.pump_until_idle();

    // Warm up to amortize first-touch allocations (FxHashMap rehash,
    // tracing init, etc.) — we measure the steady state.
    for _ in 0..32 {
        let timestamp = h.next_timestamp();
        let _ = h.dispatch_pointer_signal(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
            x: 100.0,
            // Top-most row → worst case for reverse-z linear scan.
            y: 0.5,
            timestamp,
        });
    }

    let started = Instant::now();
    for _ in 0..ITERATIONS {
        // Every stateless sample performs a current-position hit test —
        // exactly the workload the spatial index exists to optimize.
        let timestamp = h.next_timestamp();
        let _ = h.dispatch_pointer_signal(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
            x: 100.0,
            y: 0.5,
            timestamp,
        });
    }
    let elapsed = started.elapsed();
    let per_event = elapsed / ITERATIONS;
    assert_eq!(
        deliveries.load(Ordering::Relaxed),
        (32 + ITERATIONS) as usize,
        "every measured lookup must reach one real signal participant",
    );

    eprintln!(
        "[pointer-signal-perf] siblings={SIBLINGS} iters={ITERATIONS} \
         total={:.2?} per_event={:.2?}",
        elapsed, per_event,
    );

    // Threshold sized to catch a regression to a linear scan without
    // tripping on routine CI-runner noise. On a typical developer
    // machine the spatial-index implementation finishes each iteration
    // in 150-300 ns end-to-end (the dispatch overhead dominates the
    // tens-of-nanoseconds R-tree query); the recursive walker that
    // this replaced ran at 12-20 µs/iter on the same machine because
    // it had to scan all 2 000 siblings in reverse z-order on the
    // worst-case hit. 5 µs is well clear of the steady-state spatial
    // measurement (≥15× headroom) but ~2-4× tighter than even the
    // best case of the recursive walker, so any change that
    // accidentally reverts to a linear sibling scan trips here.
    assert!(
        per_event < perf_budget(Duration::from_micros(5)),
        "pointer-signal hit-test took {per_event:?} per event with {SIBLINGS} siblings \
         (over {ITERATIONS} iters, {elapsed:.2?} total); algorithmic regression suspected",
    );
}

#[test]
fn handled_scroll_with_stationary_cursor_avoids_wide_live_tree_walks() {
    // This is the production mutation shape the synthetic miss benchmark above
    // did not cover: a real ScrollView changes its offset, returns HIT_TEST,
    // and leaves the cursor stationary while more wheel samples arrive before
    // the next frame. Every sample must discover the newly-visible row and
    // update active/passive hover without scanning the entire content stack.
    const ROWS: usize = 10_000;
    const ITERATIONS: u32 = 128;

    let deliveries = Arc::new(AtomicUsize::new(0));
    let mut h = stationary_scroll_harness(ROWS, &deliveries);
    let initial_frame_started = Instant::now();
    h.pump_until_idle();
    let initial_frame = initial_frame_started.elapsed();
    let (translated_active_entries, translated_passive_entries) =
        h.container_mut().translated_spatial_entry_counts();
    assert!(
        translated_active_entries >= ROWS,
        "the benchmark must index all {ROWS} raw ScrollView row candidates, got {translated_active_entries}",
    );
    assert_eq!(translated_passive_entries, 0);
    h.move_mouse(100.0, 0.5);
    let before = h.find_by_key("first-row").bounds.expect("first row bounds");
    let hovered_before = h
        .container_mut()
        .interaction_state()
        .hovered()
        .expect("the first indexed row must own active hover");

    // Warm only enough to initialize dispatch machinery while retaining a
    // large remaining scroll range.
    for _ in 0..8 {
        let timestamp = h.next_timestamp();
        let outcome = h
            .container_mut()
            .handle_pointer_signal_input(PointerSignalEvent::Scroll {
                delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
                x: 100.0,
                y: 0.5,
                timestamp,
            });
        assert!(
            outcome.is_handled(),
            "the ScrollView must consume each sample"
        );
    }

    let mut previous_hover = h
        .container_mut()
        .interaction_state()
        .hovered()
        .expect("warm translated hover target");
    let allocations_before = kui::alloc_counter::AllocSnapshot::current_thread();
    let started = Instant::now();
    for _ in 0..ITERATIONS {
        let timestamp = h.next_timestamp();
        let container = h.container_mut();
        let outcome = container.handle_pointer_signal_input(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
            x: 100.0,
            y: 0.5,
            timestamp,
        });
        assert!(
            outcome.is_handled(),
            "the ScrollView must consume each sample"
        );
        let current_hover = container
            .interaction_state()
            .hovered()
            .expect("translated scroll must keep a current hover target");
        assert_ne!(
            current_hover, previous_hover,
            "each one-pixel sample must switch the one-pixel row under the stationary cursor",
        );
        previous_hover = current_hover;
    }
    let allocation_delta =
        kui::alloc_counter::AllocSnapshot::current_thread().delta_since(allocations_before);
    let elapsed = started.elapsed();
    let per_event = elapsed / ITERATIONS;
    let after = h
        .find_by_key("first-row")
        .bounds
        .expect("first row remains mounted");
    let hovered_after = h
        .container_mut()
        .interaction_state()
        .hovered()
        .expect("translated-index hover maintenance must retain a live row target");

    eprintln!(
        "[pointer-signal-perf] handled-wide-scroll rows={ROWS} iters={ITERATIONS} \
         raw_entries={translated_active_entries} initial_frame={initial_frame:.2?} \
         total={elapsed:.2?} per_event={per_event:.2?}",
    );
    assert_eq!(
        h.container_mut().interaction_state().cursor_position(),
        Some(kui::layout::Point::new(100.0, 0.5)),
        "the benchmark must exercise stationary-pointer hover maintenance",
    );
    assert_eq!(
        deliveries.load(Ordering::Relaxed),
        (8 + ITERATIONS) as usize,
        "each handled sample must first reach one live row from the translated raw index",
    );
    assert_ne!(
        hovered_after, hovered_before,
        "stationary-pointer hover must follow translated rows instead of retaining stale identity",
    );
    assert!(
        after.top() < before.top() - (ITERATIONS as f32),
        "handled samples must advance the live ScrollView offset",
    );
    assert!(
        initial_frame < perf_budget(Duration::from_millis(40)),
        "initial layout/index build took {initial_frame:?} for {ROWS} static rows; \
         retaining clipped translation candidates regressed frame setup",
    );
    assert!(
        per_event < perf_budget(Duration::from_micros(30)),
        "handled stationary-cursor scroll took {per_event:?} per event across {ROWS} rows; \
         stale-geometry routing likely regressed to an unbounded live-tree walk",
    );
    assert_eq!(
        allocation_delta,
        kui::alloc_counter::AllocSnapshot::default(),
        "stationary-cursor translated scrolling must not allocate or deallocate per hover transition",
    );
}

#[test]
fn pointer_signal_hits_current_target_at_depth() {
    // Correctness companion to the perf test: at depth 200, the
    // spatial-index lookup must still resolve to the inner
    // ScrollView (it's the only element that
    // `participates_in_pointer_signals` in the tree). If the migration
    // accidentally indexes the wrong column or filters incorrectly,
    // this scroll will not consume — the assertion catches that
    // before the perf test even matters.
    const DEPTH: usize = 200;

    let view_factory = move || -> Box<dyn AnyView> {
        let leaf: Box<dyn AnyView> = Box::new(
            ScrollView::vertical(RectView::new().fill(Color::RED).size(120.0, 1200.0))
                .frame_size(120.0, 80.0),
        );
        nest_vstack(DEPTH, leaf)
    };
    let mut h = Harness::builder()
        .size(200.0, 200.0)
        .record_dispatch(false)
        .build(view_factory);
    h.pump_until_idle();

    let timestamp = h.next_timestamp();
    let outcome = h.dispatch_pointer_signal(PointerSignalEvent::Scroll {
        delta: ScrollDelta::Pixels { x: 0.0, y: -64.0 },
        x: 60.0,
        y: 40.0,
        timestamp,
    });

    assert!(
        outcome.is_handled(),
        "deep-nested scroll signal must reach the inner ScrollView",
    );
}

/// Smoke: tree without any pointer-signal targets must return None
/// (no participating element under the cursor), exactly as the
/// recursive walker did.
#[test]
fn pointer_signal_misses_when_no_target_participates() {
    let view_factory = || -> Box<dyn AnyView> {
        // Empty produces no hit-testable / signal-participating
        // element. Wrap an `Empty` in a `VStack` to get a tree with no signal
        // targets at all.
        Box::new(VStack::new(vec![Box::new(Empty) as Box<dyn AnyView>]))
    };
    let mut h = Harness::builder()
        .size(200.0, 200.0)
        .record_dispatch(false)
        .build(view_factory);
    h.pump_until_idle();

    let timestamp = h.next_timestamp();
    let outcome = h.dispatch_pointer_signal(PointerSignalEvent::Scroll {
        delta: ScrollDelta::Pixels { x: 0.0, y: -64.0 },
        x: 100.0,
        y: 100.0,
        timestamp,
    });

    assert!(
        !outcome.is_handled(),
        "scroll over an empty tree must not be handled",
    );
}

/// Regression: the pointer-signal bubble walk must be O(N) in tree
/// depth, not O(N²).
///
/// `route_pointer_signal_along_path` historically walked the cached
/// path from leaf to root by calling `element_at_path_mut(&path[..d])`
/// at every depth `d`. Each lookup is itself O(d) from the root, so
/// the total cost per event is `1 + 2 + … + N = O(N²)`.
///
/// Phase 8 of the input-dispatch refactor replaced the loop with a
/// single recursive descent that dispatches on the way back up — the
/// same leaf-first semantics, but O(N) per event because each node is
/// visited exactly twice (once descending, once on unwind).
///
/// Each sample includes one current-position spatial lookup plus the full
/// leaf-to-root bubble, so the bound covers the complete modern signal path.
#[test]
fn pointer_signal_deep_tree_lookup_and_bubble_scale_linearly() {
    // 300 levels of nesting comfortably exposes the quadratic walker
    // on a developer machine without making the test slow. At
    // depth 300 the O(N²) walker performed ~45 000 path-traversal
    // steps per event; the O(N) walker does ~600.
    //
    // The leaf is a `PassThroughSignalView` that participates in
    // pointer signals (so it is the cached path target) but returns
    // `Ignored` from `on_pointer_signal`, forcing the bubble walk to
    // visit every ancestor — the worst case for the quadratic walker.
    const DEPTH: usize = 300;
    const ITERATIONS: u32 = 500;

    let leaf_id = ElementId::new();
    let view_factory = move || -> Box<dyn AnyView> {
        let leaf: Box<dyn AnyView> = Box::new(PassThroughSignalView {
            id: leaf_id,
            width: 120.0,
            height: 80.0,
            deliveries: Arc::new(AtomicUsize::new(0)),
        });
        nest_vstack(DEPTH, leaf)
    };
    let mut h = Harness::builder()
        .size(200.0, 200.0)
        .record_dispatch(false)
        .build(view_factory);
    h.pump_until_idle();

    // Warm up to amortize first-touch allocations.
    for _ in 0..32 {
        let timestamp = h.next_timestamp();
        let _ = h.dispatch_pointer_signal(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
            x: 60.0,
            y: 40.0,
            timestamp,
        });
    }

    let started = Instant::now();
    for _ in 0..ITERATIONS {
        let timestamp = h.next_timestamp();
        let _ = h.dispatch_pointer_signal(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
            x: 60.0,
            y: 40.0,
            timestamp,
        });
    }
    let elapsed = started.elapsed();
    let per_event = elapsed / ITERATIONS;

    eprintln!(
        "[pointer-signal-perf] depth={DEPTH} iters={ITERATIONS} \
         total={:.2?} per_event={:.2?}",
        elapsed, per_event,
    );

    // Measured after the stateless-signal hard cut on M-class hardware:
    // ~7.55 µs/sample for the current-position lookup plus the full
    // depth-300 bubble. 15 µs leaves roughly 2× local headroom while still
    // catching the original O(N²) walker (~100-400 µs/sample).
    assert!(
        per_event < perf_budget(Duration::from_micros(15)),
        "pointer-signal lookup+bubble took {per_event:?} per event at depth {DEPTH} \
         (over {ITERATIONS} iters, {elapsed:.2?} total); algorithmic regression suspected",
    );
}
