//! Layout-owner retirement: elements unmounted on an INCREMENTAL frame must
//! leave the retained layout owner in the same frame.
//!
//! Layout-time virtualizers (VirtualGrid, the kui-table header recycler)
//! retire cells without advancing `structural_version`, so a scroll frame
//! takes the incremental drain and never reaches `LayoutOwner::clear()`.
//! Before retirement was routed from the unmount walk into the owner, every
//! recycled cell's owner record stayed forever (about four dead records per
//! scrolled row here, one per column).

use super::*;
use crate::component::{AnyElement, PointerSignalEvent};
use crate::composites::{
    AxisExtents, GridCell, GridViewportState, ScrollPhysics, ScrollbarVisibility, TableIndex,
    VirtualGrid, VirtualGridElement,
};
use crate::input::ScrollDelta;
use rustc_hash::FxHashSet;

const ROWS: u64 = 1_000_000;
const COLUMNS: u64 = 4;
const ROW_HEIGHT: f64 = 30.0;
const COLUMN_WIDTH: f64 = 120.0;
const VIEWPORT: Size = Size::new(480.0, 300.0);
const FRAMES: usize = 256;
const PLATEAU_FROM: usize = 32;

fn text_grid() -> VirtualGrid {
    VirtualGrid::new(
        AxisExtents::uniform(TableIndex::new(ROWS), ROW_HEIGHT).unwrap(),
        AxisExtents::uniform(TableIndex::new(COLUMNS), COLUMN_WIDTH).unwrap(),
        |cell| {
            Some(GridCell::coordinate(
                cell,
                Box::new(TextView::new(format!(
                    "{}:{}",
                    cell.row.get(),
                    cell.col.get()
                ))) as Box<dyn AnyView>,
            ))
        },
    )
    .physics(ScrollPhysics::disabled())
    .scrollbar_visibility(ScrollbarVisibility::Hidden)
}

/// One production-shaped frame: rebuild when anything asked for it, then
/// layout (which short-circuits when nothing needs a re-measure).
fn frame(container: &mut ViewContainer) {
    if container.needs_rebuild() || container.dirty_registry().has_dirty() {
        container.rebuild();
    }
    container.layout();
}

fn settle(container: &mut ViewContainer) {
    for _ in 0..64 {
        if !container.needs_rebuild()
            && !container.needs_layout()
            && !container.dirty_registry().has_dirty()
        {
            return;
        }
        frame(container);
    }
    panic!("fixture did not settle");
}

fn grid_viewport(container: &ViewContainer) -> GridViewportState {
    fn find(node: &dyn AnyElement) -> Option<GridViewportState> {
        if let Some(grid) = node.as_any().downcast_ref::<VirtualGridElement>() {
            return Some(grid.viewport_state());
        }
        node.children()
            .iter()
            .find_map(|child| find(child.as_ref()))
    }
    container
        .reconciler
        .root()
        .and_then(find)
        .expect("fixture mounts a VirtualGrid")
}

fn live_ids(container: &ViewContainer) -> FxHashSet<ElementId> {
    fn collect(node: &dyn AnyElement, out: &mut FxHashSet<ElementId>) {
        out.insert(node.element_id());
        for child in node.children() {
            collect(child.as_ref(), out);
        }
    }
    let mut out = FxHashSet::default();
    if let Some(root) = container.reconciler.root() {
        collect(root, &mut out);
    }
    out
}

/// The owner holds exactly the live tree (no record of an unmounted
/// element, none missing) and its relayout queue is drained. Returns the
/// owner census size.
fn assert_owner_matches_live_tree(container: &ViewContainer, frame: usize) -> usize {
    let owner = container.layout_owner_node_ids_snapshot();
    let live = live_ids(container);
    let dead = owner.iter().filter(|id| !live.contains(id)).count();
    assert_eq!(
        dead,
        0,
        "frame {frame}: {dead} layout-owner records belong to unmounted elements \
         (owner {} vs live tree {})",
        owner.len(),
        live.len(),
    );
    assert_eq!(
        owner.len(),
        live.len(),
        "frame {frame}: the owner census must be exactly the live tree",
    );
    assert!(
        container.layout_owner_pending_ids_snapshot().is_empty(),
        "frame {frame}: the owner's relayout queue must drain every frame",
    );
    assert!(
        container.layout_owner_pending_set_snapshot().is_empty(),
        "frame {frame}: the owner's relayout membership set must drain every frame",
    );
    owner.len()
}

#[test]
fn incremental_virtual_grid_recycling_retires_owner_records() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(text_grid()));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(VIEWPORT);
    settle(&mut container);
    let full_passes = container.full_relayout_passes();
    assert_owner_matches_live_tree(&container, 0);

    let mut plateau = None;
    let mut owner_len = 0;
    for frame_index in 1..=FRAMES {
        let before = grid_viewport(&container).position.rows;
        assert!(
            container
                .handle_pointer_signal_input(PointerSignalEvent::Scroll {
                    delta: ScrollDelta::Pixels {
                        x: 0.0,
                        y: -ROW_HEIGHT,
                    },
                    x: VIEWPORT.width * 0.5,
                    y: VIEWPORT.height * 0.5,
                    timestamp: EventTimestamp::now(),
                })
                .is_handled(),
            "frame {frame_index}: the grid must consume the wheel tick",
        );
        frame(&mut container);
        assert_ne!(
            grid_viewport(&container).position.rows,
            before,
            "frame {frame_index}: the wheel tick must scroll one row",
        );
        owner_len = assert_owner_matches_live_tree(&container, frame_index);
        if frame_index == PLATEAU_FROM {
            plateau = Some(owner_len);
        }
    }

    assert_eq!(
        container.full_relayout_passes(),
        full_passes,
        "every scroll frame must take the incremental drain (else the test is vacuous)",
    );
    assert_eq!(
        Some(owner_len),
        plateau,
        "the owner census must plateau under sustained incremental recycling",
    );
}

// ---- Rebuild-only churn ----
//
// The retirement log is fed by every unmount walk, so it must drain on every
// entry point that unmounts, not only in `layout()`: a container that
// rebuilds without laying out (the `reactive_scope/mount_unmount` bench
// fixture) otherwise grows the log by one id per unmounted element per
// rebuild, forever.

const CHURN_CYCLES: usize = 64;
const CHURN_LEAVES: usize = 8;

/// A reactive root that mounts a `CHURN_LEAVES`-leaf subtree while
/// `visible` is true and an empty placeholder otherwise.
fn churn_container(visible: &Observable<bool>) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let view_visible = visible.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let visible = view_visible.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            if ctx.read(&visible) {
                let leaves: Vec<Box<dyn AnyView>> = (0..CHURN_LEAVES)
                    .map(|_| Box::new(RectView::new().size(10.0, 10.0)) as Box<dyn AnyView>)
                    .collect();
                DynView::new(Box::new(VStack::new(leaves)))
            } else {
                DynView::new(Box::new(Empty))
            }
        }))
    });
    ViewContainer::new(view_factory, handle, tx)
}

fn retirement_log(container: &ViewContainer) -> (usize, usize) {
    container
        .state_storage
        .read()
        .retirement_log_len_and_capacity()
        .expect("a ViewContainer turns retirement logging on")
}

#[test]
fn rebuild_only_churn_keeps_retirement_log_and_owner_bounded() {
    let visible = Observable::new(true);
    let mut container = churn_container(&visible);
    // Pre-sized at construction, so steady-state logging never allocates.
    let (_, log_capacity) = retirement_log(&container);
    assert!(
        log_capacity > CHURN_LEAVES,
        "the retirement log must be pre-sized at construction (capacity {log_capacity})",
    );

    // One layout, so the owner holds records the churn must retire.
    container.resize(VIEWPORT);
    container.rebuild();
    container.layout();
    let laid_out = assert_owner_matches_live_tree(&container, 0);
    assert!(laid_out > CHURN_LEAVES, "the subtree must be laid out");

    for cycle in 1..=CHURN_CYCLES {
        visible.set(!visible.peek());
        assert!(
            container.rebuild(),
            "cycle {cycle}: the toggle must rebuild"
        );
        let (log_len, capacity) = retirement_log(&container);
        assert_eq!(
            log_len, 0,
            "cycle {cycle}: rebuild must drain the retirement log (never laid out since)",
        );
        assert_eq!(
            capacity, log_capacity,
            "cycle {cycle}: draining must keep the pre-sized capacity (no regrowth)",
        );
        let owner = container.layout_owner_node_ids_snapshot();
        let live = live_ids(&container);
        let dead = owner.iter().filter(|id| !live.contains(id)).count();
        assert_eq!(
            dead, 0,
            "cycle {cycle}: {dead} layout-owner records belong to elements this rebuild unmounted",
        );
        assert!(
            owner.len() <= laid_out,
            "cycle {cycle}: the owner census ({}) must stay bounded by the last layout ({laid_out})",
            owner.len(),
        );
    }

    // The drained records were stale; the next layout re-records the live
    // tree exactly.
    settle(&mut container);
    assert_owner_matches_live_tree(&container, CHURN_CYCLES + 1);
}

// ---- Re-added ids ----
//
// An `ElementId` can come back after retirement: `VirtualGrid` (like
// `ScrollView`) mints each scrollbar's id once and re-adds the bar under it
// whenever overflow returns. Retiring the bar must forget its record (a
// stale hit would skip the new instance's layout), and the re-added bar's
// first layout must record it afresh without a later drain dropping that
// fresh record.

const TOGGLE_ROWS: u64 = 5;

/// A `VirtualGrid` with `Auto` scrollbars in a frame that is shorter than
/// its rows while `overflow` is true and taller otherwise.
fn overflow_toggling_grid(overflow: &Observable<bool>) -> ViewFactory {
    let view_overflow = overflow.clone();
    Box::new(move || {
        let overflow = view_overflow.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let height = if ctx.read(&overflow) {
                ROW_HEIGHT * 2.0
            } else {
                ROW_HEIGHT * (TOGGLE_ROWS + 1) as f64
            };
            VirtualGrid::new(
                AxisExtents::uniform(TableIndex::new(TOGGLE_ROWS), ROW_HEIGHT).unwrap(),
                AxisExtents::uniform(TableIndex::new(COLUMNS), COLUMN_WIDTH).unwrap(),
                |cell| {
                    Some(GridCell::coordinate(
                        cell,
                        Box::new(RectView::new().size(COLUMN_WIDTH as f32, ROW_HEIGHT as f32))
                            as Box<dyn AnyView>,
                    ))
                },
            )
            .physics(ScrollPhysics::disabled())
            .scrollbar_visibility(ScrollbarVisibility::Auto)
            .frame_height(height as f32)
        }))
    })
}

/// Ids of the grid's mounted scrollbars: its children that are not
/// realized cells.
fn grid_scrollbar_ids(container: &ViewContainer) -> Vec<ElementId> {
    fn find(node: &dyn AnyElement) -> Option<&dyn AnyElement> {
        if node.as_any().downcast_ref::<VirtualGridElement>().is_some() {
            return Some(node);
        }
        node.children()
            .iter()
            .find_map(|child| find(child.as_ref()))
    }
    let node = container
        .reconciler
        .root()
        .and_then(find)
        .expect("fixture mounts a VirtualGrid");
    let grid = node
        .as_any()
        .downcast_ref::<VirtualGridElement>()
        .expect("found by downcast");
    let mut cells = FxHashSet::default();
    grid.visit_realized_cells(|cell, _| {
        cells.insert(
            grid.realized_cell_element_id(cell)
                .expect("a realized cell has an element"),
        );
    });
    node.children()
        .iter()
        .map(|child| child.element_id())
        .filter(|id| !cells.contains(id))
        .collect()
}

#[test]
fn re_added_scrollbar_id_is_forgotten_then_recorded_afresh() {
    const TOGGLES: usize = 16;
    let overflow = Observable::new(true);
    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(overflow_toggling_grid(&overflow), handle, tx);
    container.resize(VIEWPORT);
    settle(&mut container);
    assert_owner_matches_live_tree(&container, 0);
    let [bar] = grid_scrollbar_ids(&container)[..] else {
        panic!("overflowing rows show exactly the vertical Auto bar");
    };
    let full_passes = container.full_relayout_passes();

    for toggle in 1..=TOGGLES {
        overflow.set(!overflow.peek());
        settle(&mut container);
        assert_owner_matches_live_tree(&container, toggle);
        let owner = container.layout_owner_node_ids_snapshot();
        if overflow.peek() {
            assert_eq!(
                grid_scrollbar_ids(&container),
                vec![bar],
                "toggle {toggle}: the bar comes back under the id minted at build",
            );
            assert!(
                owner.contains(&bar),
                "toggle {toggle}: the re-added bar's fresh record must survive the drains",
            );
        } else {
            assert!(
                grid_scrollbar_ids(&container).is_empty(),
                "toggle {toggle}: rows that fit need no bar",
            );
            assert!(
                !owner.contains(&bar),
                "toggle {toggle}: the retired bar's record must be forgotten",
            );
        }
    }

    assert_eq!(
        container.full_relayout_passes(),
        full_passes,
        "every toggle must take the incremental drain (else the owner is simply cleared)",
    );
}
