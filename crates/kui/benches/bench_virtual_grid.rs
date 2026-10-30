//! Canonical VirtualGrid 2D virtualization performance gates.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use criterion::{Criterion, criterion_group, criterion_main};
use kui::alloc_counter::SystemCountingAllocator;
use kui::component::{
    AnyElement, AnyView, DirtyKind, Element, EventTimestamp, InputEvent, PointerSignalEvent,
};
use kui::composites::{
    AxisExtents, AxisPosition, AxisRange, CellRange, CellVicinity, GridCell, GridChangeSet,
    GridContentUpdate, GridPosition, ScrollPhysics, ScrollbarVisibility, TableIndex, VirtualGrid,
    VirtualGridElement,
};
use kui::input::{Modifiers, MouseButton, ScrollDelta};
use kui::interaction::{ElementId, SessionRouting};
use kui::layout::Size;
use kui::{RectView, ViewContainer, ViewFactory};

mod common;
use common::{BenchIterationPhase, build_view_container, iter_custom_with_fixed_alloc_sample};

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

const SMALL_ROWS: u64 = 100;
const SMALL_COLUMNS: u64 = 100;
const ROWS: u64 = 1_000_000_000;
const COLUMNS: u64 = 1_000_000_000;
const ROW_HEIGHT: f64 = 24.0;
const COLUMN_WIDTH: f64 = 80.0;
const VIEWPORT: Size = Size::new(800.0, 600.0);
const ALLOCATION_SAMPLE_ITERS: u64 = 128;
const MAX_METRIC_NODES_PER_FRAME: usize = 64;
/// First ids of the two whole-window churn rows, far above anything the
/// process mints before them, so each row mints the same ids in a timed run,
/// a `--test` run and a filtered run (see `FIXED_SAMPLE_WARMUP_ITERS` in
/// `common`). The id counter only moves forward, so the row that runs later
/// starts higher.
const DEEP_JUMP_FIRST_ID: u64 = 1 << 40;
const ACTIVE_SCROLLBAR_DRAG_FIRST_ID: u64 = 2 << 40;

fn grid_factory(
    rows: u64,
    columns: u64,
    visibility: ScrollbarVisibility,
    root_factory_runs: Arc<AtomicU64>,
    cell_builds: Arc<AtomicU64>,
) -> ViewFactory {
    Box::new(move || {
        root_factory_runs.fetch_add(1, Ordering::Relaxed);
        let cell_builds = Arc::clone(&cell_builds);
        Box::new(
            VirtualGrid::new(
                AxisExtents::uniform(TableIndex::new(rows), ROW_HEIGHT).unwrap(),
                AxisExtents::uniform(TableIndex::new(columns), COLUMN_WIDTH).unwrap(),
                move |cell: CellVicinity| {
                    cell_builds.fetch_add(1, Ordering::Relaxed);
                    Some(GridCell::coordinate(
                        cell,
                        Box::new(RectView::new().size(COLUMN_WIDTH as f32, ROW_HEIGHT as f32)),
                    ))
                },
            )
            .physics(ScrollPhysics::disabled())
            .scrollbar_visibility(visibility),
        ) as Box<dyn AnyView>
    })
}

fn container(
    rows: u64,
    columns: u64,
    visibility: ScrollbarVisibility,
) -> (
    tokio::runtime::Runtime,
    ViewContainer,
    Arc<AtomicU64>,
    Arc<AtomicU64>,
) {
    let root_factory_runs = Arc::new(AtomicU64::new(0));
    let cell_builds = Arc::new(AtomicU64::new(0));
    let (runtime, container) = build_view_container(
        grid_factory(
            rows,
            columns,
            visibility,
            Arc::clone(&root_factory_runs),
            Arc::clone(&cell_builds),
        ),
        VIEWPORT,
    );
    (runtime, container, root_factory_runs, cell_builds)
}

fn find_grid(node: &dyn AnyElement) -> Option<&VirtualGridElement> {
    if let Some(grid) = node.as_any().downcast_ref::<VirtualGridElement>() {
        return Some(grid);
    }
    node.children()
        .iter()
        .find_map(|child| find_grid(child.as_ref()))
}

fn find_grid_mut(node: &mut dyn AnyElement) -> Option<&mut VirtualGridElement> {
    if node.as_any().is::<VirtualGridElement>() {
        return node.as_any_mut().downcast_mut::<VirtualGridElement>();
    }
    node.children_mut()
        .iter_mut()
        .find_map(|child| find_grid_mut(child.as_mut()))
}

fn grid(container: &ViewContainer) -> &VirtualGridElement {
    container
        .reconciler()
        .root()
        .and_then(find_grid)
        .expect("benchmark tree contains one VirtualGrid")
}

fn with_grid_mut<R>(
    container: &mut ViewContainer,
    mutate: impl FnOnce(&mut VirtualGridElement) -> R,
) -> R {
    let root = container
        .reconciler_mut()
        .root_mut()
        .expect("benchmark tree has a root");
    mutate(find_grid_mut(root).expect("benchmark tree contains one mutable VirtualGrid"))
}

fn prepare_position(container: &mut ViewContainer, position: GridPosition) {
    let (id, result) = with_grid_mut(container, |grid| {
        (Element::element_id(grid), grid.set_position(position))
    });
    result.expect("benchmark position is valid");
    container.dirty_registry().record_layout_changed(id);
    container
        .dirty_registry()
        .mark_dirty_with_kind(id, DirtyKind::Paint);
}

fn set_position(container: &mut ViewContainer, position: GridPosition) {
    prepare_position(container, position);
    container.layout();
    assert_eq!(grid(container).viewport_state().position, position);
}

fn dispatch_scroll(container: &mut ViewContainer, x: f64, y: f64) {
    let _ = container.handle_pointer_signal_input(PointerSignalEvent::Scroll {
        delta: ScrollDelta::Pixels { x, y },
        x: VIEWPORT.width * 0.5,
        y: VIEWPORT.height * 0.5,
        timestamp: EventTimestamp::now(),
    });
    container.layout();
}

fn warm_recycler(container: &mut ViewContainer) {
    for _ in 0..64 {
        dispatch_scroll(container, -COLUMN_WIDTH, -ROW_HEIGHT);
    }
}

fn assert_grid_invariants(
    container: &ViewContainer,
    root_factory_runs: &AtomicU64,
    workload: &str,
) {
    let grid = grid(container);
    let diagnostics = grid.diagnostics_snapshot();
    assert!(
        grid.realized_count() <= grid.retained_cell_capacity(),
        "{workload}: realized cells exceed retained capacity",
    );
    assert_eq!(diagnostics.duplicate_identities, 0, "{workload}");
    assert!(
        diagnostics.metric_nodes_visited
            <= diagnostics
                .window_queries
                .saturating_mul(MAX_METRIC_NODES_PER_FRAME),
        "{workload}: metric work exceeded radix-depth bound",
    );
    assert_eq!(root_factory_runs.load(Ordering::Relaxed), 1, "{workload}");
}

fn exact_position(row: u64, column: u64) -> GridPosition {
    GridPosition {
        rows: AxisPosition::new(TableIndex::new(row), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(column), 0.0).unwrap(),
    }
}

fn assert_scroll_position_delta(
    before: GridPosition,
    after: GridPosition,
    expect_rows: bool,
    expect_columns: bool,
    workload: &str,
) {
    if expect_rows {
        assert_ne!(
            after.rows, before.rows,
            "{workload}: row dispatch was a no-op"
        );
    } else {
        assert_eq!(
            after.rows, before.rows,
            "{workload}: column-only dispatch changed the row anchor",
        );
    }
    if expect_columns {
        assert_ne!(
            after.columns, before.columns,
            "{workload}: column dispatch was a no-op",
        );
    } else {
        assert_eq!(
            after.columns, before.columns,
            "{workload}: row-only dispatch changed the column anchor",
        );
    }
}

#[allow(clippy::too_many_lines)]
fn vertical_scroll(c: &mut Criterion) {
    let mut group = c.benchmark_group("frame_steady_state/virtual_grid");
    group.bench_function("vertical_scroll", |b| {
        let (_runtime, mut container, root_runs, _) =
            container(ROWS, COLUMNS, ScrollbarVisibility::Hidden);
        set_position(&mut container, exact_position(10_000, 10_000));
        warm_recycler(&mut container);
        assert_grid_invariants(&container, &root_runs, "vertical_scroll");
        let mut direction = -1.0;
        let mut position_before = GridPosition::START;
        iter_custom_with_fixed_alloc_sample(
            b,
            "frame_steady_state/virtual_grid/vertical_scroll",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    position_before = grid(&container).viewport_state().position;
                }
                BenchIterationPhase::Measure => {
                    dispatch_scroll(&mut container, 0.0, direction * ROW_HEIGHT);
                }
                BenchIterationPhase::After => {
                    let after = grid(&container).viewport_state().position;
                    assert_scroll_position_delta(
                        position_before,
                        after,
                        true,
                        false,
                        "vertical_scroll",
                    );
                    direction = -direction;
                }
            },
        );
        assert_grid_invariants(&container, &root_runs, "vertical_scroll");
    });

    group.bench_function("horizontal_scroll", |b| {
        let (_runtime, mut container, root_runs, _) =
            container(ROWS, COLUMNS, ScrollbarVisibility::Hidden);
        set_position(&mut container, exact_position(10_000, 10_000));
        warm_recycler(&mut container);
        assert_grid_invariants(&container, &root_runs, "horizontal_scroll");
        let mut direction = -1.0;
        let mut position_before = GridPosition::START;
        iter_custom_with_fixed_alloc_sample(
            b,
            "frame_steady_state/virtual_grid/horizontal_scroll",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    position_before = grid(&container).viewport_state().position;
                }
                BenchIterationPhase::Measure => {
                    dispatch_scroll(&mut container, direction * COLUMN_WIDTH, 0.0);
                }
                BenchIterationPhase::After => {
                    let after = grid(&container).viewport_state().position;
                    assert_scroll_position_delta(
                        position_before,
                        after,
                        false,
                        true,
                        "horizontal_scroll",
                    );
                    direction = -direction;
                }
            },
        );
        assert_grid_invariants(&container, &root_runs, "horizontal_scroll");
    });

    group.bench_function("diagonal", |b| {
        let (_runtime, mut container, root_runs, _) =
            container(ROWS, COLUMNS, ScrollbarVisibility::Hidden);
        set_position(&mut container, exact_position(10_000, 10_000));
        warm_recycler(&mut container);
        assert_grid_invariants(&container, &root_runs, "diagonal");
        let mut direction = -1.0;
        let mut position_before = GridPosition::START;
        iter_custom_with_fixed_alloc_sample(
            b,
            "frame_steady_state/virtual_grid/diagonal",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    position_before = grid(&container).viewport_state().position;
                }
                BenchIterationPhase::Measure => {
                    dispatch_scroll(
                        &mut container,
                        direction * COLUMN_WIDTH,
                        direction * ROW_HEIGHT,
                    );
                }
                BenchIterationPhase::After => {
                    let after = grid(&container).viewport_state().position;
                    assert_scroll_position_delta(position_before, after, true, true, "diagonal");
                    direction = -direction;
                }
            },
        );
        assert_grid_invariants(&container, &root_runs, "diagonal");
    });

    group.bench_function("deep_jump", |b| {
        ElementId::advance_unique_ids_to(DEEP_JUMP_FIRST_ID);
        let (_runtime, mut container, root_runs, _) =
            container(ROWS, COLUMNS, ScrollbarVisibility::Hidden);
        set_position(&mut container, exact_position(100, 100));
        warm_recycler(&mut container);
        assert_grid_invariants(&container, &root_runs, "deep_jump");
        let mut deep = true;
        let mut expected = exact_position(100, 100);
        iter_custom_with_fixed_alloc_sample(
            b,
            "frame_steady_state/virtual_grid/deep_jump",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    let index = if deep { 900_000_000 } else { 100 };
                    expected = exact_position(index, index);
                    prepare_position(&mut container, expected);
                    deep = !deep;
                }
                BenchIterationPhase::Measure => {
                    let _ = container.layout();
                }
                BenchIterationPhase::After => {
                    assert_eq!(grid(&container).viewport_state().position, expected);
                }
            },
        );
        assert_grid_invariants(&container, &root_runs, "deep_jump");
    });

    group.bench_function("active_scrollbar_drag", |b| {
        ElementId::advance_unique_ids_to(ACTIVE_SCROLLBAR_DRAG_FIRST_ID);
        let (_runtime, mut container, root_runs, cell_builds) =
            container(ROWS, COLUMNS, ScrollbarVisibility::Always);
        set_position(&mut container, exact_position(250_000_000, 250_000_000));
        warm_recycler(&mut container);
        let auxiliary_ids = {
            let grid = grid(&container);
            Element::children(grid)[grid.realized_count()..]
                .iter()
                .map(|child| child.element_id())
                .collect::<Vec<_>>()
        };
        let (scrollbar, track) = auxiliary_ids
            .into_iter()
            .filter_map(|id| container.element_bounds(id).map(|bounds| (id, bounds)))
            .find(|(_, bounds)| bounds.height() > bounds.width() * 2.0)
            .expect("vertical scrollbar track is realized");
        let thumb_height = 24.0_f32;
        let center_y = track.top() + (track.height() - thumb_height) * 0.25 + thumb_height * 0.5;
        assert!(container.handle_input(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            modifiers: Modifiers::default(),
            x: track.right() - 2.0,
            y: center_y,
            timestamp: EventTimestamp::now(),
        }));
        let session = container
            .interaction_state()
            .current_session()
            .expect("thumb press must establish a pointer session");
        assert_eq!(session.holder, scrollbar);
        assert_eq!(session.routing, SessionRouting::Exclusive);
        assert_grid_invariants(&container, &root_runs, "active_scrollbar_drag");
        let before = grid(&container).diagnostics_snapshot();
        let builds_before = cell_builds.load(Ordering::Relaxed);
        let mut position_before_move = grid(&container).viewport_state().position;
        let mut direction = 1.0_f32;
        let mut driven_frames = 0_u64;
        iter_custom_with_fixed_alloc_sample(
            b,
            "frame_steady_state/virtual_grid/active_scrollbar_drag",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    position_before_move = grid(&container).viewport_state().position;
                }
                BenchIterationPhase::Measure => {
                    let _ = container.handle_input(InputEvent::MouseMoved {
                        x: track.right() - 2.0,
                        y: center_y + direction,
                        timestamp: EventTimestamp::now(),
                    });
                    container.layout();
                }
                BenchIterationPhase::After => {
                    let position = grid(&container).viewport_state().position;
                    assert_ne!(position, position_before_move);
                    let session = container
                        .interaction_state()
                        .current_session()
                        .expect("active thumb drag lost its pointer session");
                    assert_eq!(session.holder, scrollbar);
                    assert_eq!(session.routing, SessionRouting::Exclusive);
                    direction = -direction;
                    driven_frames = driven_frames.saturating_add(1);
                }
            },
        );
        let after = grid(&container).diagnostics_snapshot();
        let capacity = grid(&container).retained_cell_capacity();
        let mounts = after.mounts.saturating_sub(before.mounts);
        let unmounts = after.unmounts.saturating_sub(before.unmounts);
        let frame_window_bound = usize::try_from(driven_frames)
            .expect("active scrollbar frame count fits usize")
            .saturating_mul(capacity.max(1));
        assert!(
            mounts.abs_diff(unmounts) <= capacity,
            "active_scrollbar_drag: recycler imbalance exceeded one retained window",
        );
        assert!(
            mounts <= frame_window_bound,
            "active_scrollbar_drag: mounts exceeded one retained window per frame",
        );
        assert!(
            unmounts <= frame_window_bound,
            "active_scrollbar_drag: unmounts exceeded one retained window per frame",
        );
        assert_eq!(
            after
                .reconciled_cells
                .saturating_sub(before.reconciled_cells),
            0,
            "active_scrollbar_drag: unchanged retained cells reconciled",
        );
        assert!(
            after.window_queries.saturating_sub(before.window_queries)
                <= usize::try_from(driven_frames).expect("active scrollbar frame count fits usize"),
            "active_scrollbar_drag: window queries exceeded driven frames",
        );
        assert_eq!(
            cell_builds
                .load(Ordering::Relaxed)
                .saturating_sub(builds_before),
            u64::try_from(mounts).expect("mount count fits u64"),
            "active_scrollbar_drag: cell builds diverged from mounts",
        );
        assert_grid_invariants(&container, &root_runs, "active_scrollbar_drag");
    });

    group.bench_function("count_invariance", |b| {
        let (_small_runtime, mut small, small_root, _) =
            container(SMALL_ROWS, SMALL_COLUMNS, ScrollbarVisibility::Hidden);
        let (_medium_runtime, mut medium, medium_root, _) =
            container(1_000_000, 100_000, ScrollbarVisibility::Hidden);
        let (_huge_runtime, mut huge, huge_root, _) =
            container(ROWS, COLUMNS, ScrollbarVisibility::Hidden);
        warm_recycler(&mut small);
        warm_recycler(&mut medium);
        warm_recycler(&mut huge);
        set_position(&mut small, exact_position(50, 50));
        set_position(&mut medium, exact_position(50, 50));
        set_position(&mut huge, exact_position(50, 50));
        assert_eq!(
            grid(&small).diagnostics_snapshot().realized_cells,
            grid(&medium).diagnostics_snapshot().realized_cells,
        );
        assert_eq!(
            grid(&small).diagnostics_snapshot().realized_cells,
            grid(&huge).diagnostics_snapshot().realized_cells,
        );
        assert_eq!(
            grid(&small).retained_cell_capacity(),
            grid(&medium).retained_cell_capacity(),
        );
        assert_eq!(
            grid(&small).retained_cell_capacity(),
            grid(&huge).retained_cell_capacity(),
        );
        assert_grid_invariants(&small, &small_root, "count_invariance/small");
        assert_grid_invariants(&medium, &medium_root, "count_invariance/medium");
        assert_grid_invariants(&huge, &huge_root, "count_invariance/huge");
        iter_custom_with_fixed_alloc_sample(
            b,
            "frame_steady_state/virtual_grid/count_invariance",
            ALLOCATION_SAMPLE_ITERS,
            |phase| {
                if phase == BenchIterationPhase::Measure {
                    small.layout();
                    medium.layout();
                    huge.layout();
                }
            },
        );
        assert_grid_invariants(&small, &small_root, "count_invariance/small");
        assert_grid_invariants(&medium, &medium_root, "count_invariance/medium");
        assert_grid_invariants(&huge, &huge_root, "count_invariance/huge");
    });

    group.bench_function("range_update", |b| {
        let (_runtime, mut container, root_runs, cell_builds) =
            container(ROWS, COLUMNS, ScrollbarVisibility::Hidden);
        warm_recycler(&mut container);
        set_position(&mut container, exact_position(100, 100));
        let before_builds = cell_builds.load(Ordering::Relaxed);
        let publish = |container: &mut ViewContainer,
                       intersecting_revision: u64,
                       remote_revision: u64| {
            let intersecting = GridChangeSet::from_range(CellRange::new(
                AxisRange::from_u64(100, 101).unwrap(),
                AxisRange::from_u64(100, 101).unwrap(),
            ));
            let nonintersecting = GridChangeSet::from_range(CellRange::new(
                AxisRange::from_u64(0, 1).unwrap(),
                AxisRange::from_u64(0, 1).unwrap(),
            ));
            let (id, first, second) = with_grid_mut(container, |grid| {
                let id = Element::element_id(grid);
                let first = grid.apply_content_update(GridContentUpdate::new(
                    intersecting_revision,
                    intersecting,
                ));
                let second = grid
                    .apply_content_update(GridContentUpdate::new(remote_revision, nonintersecting));
                (id, first, second)
            });
            let _ = first;
            let _ = second;
            container.dirty_registry().record_layout_changed(id);
            container
                .dirty_registry()
                .mark_dirty_with_kind(id, DirtyKind::Paint);
            container.layout();
        };
        publish(&mut container, 1, 2);
        assert_eq!(cell_builds.load(Ordering::Relaxed) - before_builds, 1);
        assert_grid_invariants(&container, &root_runs, "range_update");
        let builds_before_timing = cell_builds.load(Ordering::Relaxed);
        let diagnostics_before_timing = grid(&container).diagnostics_snapshot();
        let mut next_revision = 3_u64;
        let mut intersecting_revision = 0_u64;
        let mut remote_revision = 0_u64;
        let mut driven_updates = 0_u64;
        iter_custom_with_fixed_alloc_sample(
            b,
            "frame_steady_state/virtual_grid/range_update",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    intersecting_revision = next_revision;
                    remote_revision = next_revision.saturating_add(1);
                    next_revision = next_revision.saturating_add(2);
                }
                BenchIterationPhase::Measure => {
                    publish(&mut container, intersecting_revision, remote_revision);
                }
                BenchIterationPhase::After => {
                    driven_updates = driven_updates.saturating_add(1);
                }
            },
        );
        let diagnostics_after_timing = grid(&container).diagnostics_snapshot();
        assert_eq!(
            cell_builds
                .load(Ordering::Relaxed)
                .saturating_sub(builds_before_timing),
            driven_updates,
            "range_update: every driven intersecting update must build exactly one cell",
        );
        assert_eq!(
            diagnostics_after_timing
                .reconciled_cells
                .saturating_sub(diagnostics_before_timing.reconciled_cells),
            usize::try_from(driven_updates).expect("range-update count fits usize"),
            "range_update: only the one intersecting cell may reconcile per iteration",
        );
        assert_eq!(
            diagnostics_after_timing
                .range_updates
                .saturating_sub(diagnostics_before_timing.range_updates),
            usize::try_from(driven_updates).expect("range-update count fits usize"),
            "range_update: only the intersecting publication may touch the retained window",
        );
        assert_grid_invariants(&container, &root_runs, "range_update");
    });

    group.finish();
}

criterion_group!(benches, vertical_scroll);
criterion_main!(benches);
