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
