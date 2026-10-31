//! A Table scroll frame allocates nothing in `ViewContainer::rebuild`.
//!
//! Production `FrameStep` calls `rebuild()` on every frame it produces, and a
//! scrolled Table frame has nothing to reconcile: the scroll moves the grid
//! window during layout and marks no element rebuild-dirty. This pins the
//! shape of the `frame_steady_state/table/*` benches: a scroll is dispatched,
//! then the frame's `rebuild()` runs (the input frame, with the overlay sync
//! the input requested), then a frame with no input runs `rebuild()` again.
//! Both calls must report no change and allocate nothing.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use kui::RectView;
use kui::alloc_counter::AllocSnapshot;
use kui::component::primitives::TextView;
use kui::component::{AnyView, EventTimestamp, PointerSignalEvent};
use kui::composites::{ScrollPhysics, ScrollbarVisibility, TableIndex};
use kui::input::ScrollDelta;
use kui::layout::Size;
use kui_table::{
    ColumnCapabilities, ColumnWidth, RowHeight, SyntheticTableColumnSource,
    SyntheticTableDataSource, Table, TableColumnDescriptor, TableColumnSource, TableDataSource,
};
use kui_test::Harness;

#[global_allocator]
static TEST_ALLOCATOR: kui::alloc_counter::SystemCountingAllocator =
    kui::alloc_counter::SystemCountingAllocator::system();

const ROWS: u64 = 1_000_000_000;
const COLUMNS: u64 = 1_000_000_000;
const ROW_HEIGHT: f64 = 24.0;
const COLUMN_WIDTH: f64 = 80.0;
const VIEWPORT: Size = Size::new(800.0, 600.0);

/// The source-backed Table the scroll benches drive: synthetic data and
/// column sources, one frozen column, no scroll physics, scrollbars shown.
fn table() -> Table<Arc<str>, u64, u64> {
    let data: Arc<dyn TableDataSource<Arc<str>, u64, u64>> = Arc::new(
        SyntheticTableDataSource::new(TableIndex::new(ROWS), Arc::<str>::from("cell"), |row| {
            row.get()
        }),
    );
    let width = ColumnWidth::fixed(COLUMN_WIDTH).unwrap();
    let columns: Arc<dyn TableColumnSource<Arc<str>, u64>> = Arc::new(
        SyntheticTableColumnSource::new(TableIndex::new(COLUMNS), width, move |column| {
            let label: Arc<str> = Arc::from(format!("Column {}", column.get()));
            let header_label = Arc::clone(&label);
            TableColumnDescriptor::custom(
                column.get(),
                label,
                width,
                ColumnCapabilities::default(),
                Arc::new(move |_| {
                    Box::new(TextView::new(header_label.to_string())) as Box<dyn AnyView>
                }),
                Arc::new(|_| {
                    Box::new(RectView::new().size(COLUMN_WIDTH as f32, ROW_HEIGHT as f32))
                        as Box<dyn AnyView>
                }),
                Arc::new(|input: &Arc<str>| Arc::clone(input)),
            )
        })
        .unwrap(),
    );
    Table::new(data, columns)
        .row_height(RowHeight::uniform(ROW_HEIGHT).unwrap())
        .frozen_columns(TableIndex::new(1))
        .physics(ScrollPhysics::disabled())
        .scrollbar_visibility(ScrollbarVisibility::Always)
}

fn scroll(harness: &mut Harness, dx: f64, dy: f64) {
    let _ = harness
        .container_mut()
        .handle_pointer_signal_input(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: dx, y: dy },
            x: VIEWPORT.width * 0.5,
            y: VIEWPORT.height * 0.5,
            timestamp: EventTimestamp::now(),
        });
}

fn measured_rebuild(harness: &mut Harness) -> (bool, AllocSnapshot) {
    let before = AllocSnapshot::current_thread();
    let rebuilt = harness.container_mut().rebuild();
    (rebuilt, AllocSnapshot::current_thread().delta_since(before))
}

#[test]
fn table_scroll_frames_rebuild_without_allocating() {
    let mut harness = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT.width, VIEWPORT.height)
        .record_dispatch(false)
        .build(|| -> Box<dyn AnyView> { Box::new(table()) });
    // Real windows keep the accessibility adapter inactive until assistive
    // technology connects; the scroll benches measure that state too.
    harness
        .container_mut()
        .set_accessibility_activation(Arc::new(AtomicBool::new(false)));
    harness.pump_until_idle();

    // Warm the grid's recycler and every scratch buffer the scroll path
    // grows, in both directions the measured frames alternate between.
    let mut direction = 1.0;
    for _ in 0..64 {
        harness.scroll_settle_once(
            direction * -COLUMN_WIDTH,
            direction * -ROW_HEIGHT,
            VIEWPORT.width * 0.5,
            VIEWPORT.height * 0.5,
        );
        direction = -direction;
    }

    for frame in 0..8 {
        scroll(
            &mut harness,
            direction * -COLUMN_WIDTH,
            direction * -ROW_HEIGHT,
        );
        direction = -direction;
        let (rebuilt, delta) = measured_rebuild(&mut harness);
        assert!(
            !rebuilt,
            "scroll frame {frame}: a Table scroll must not change the tree or the overlays"
        );
        assert_eq!(
            delta,
            AllocSnapshot::default(),
            "scroll frame {frame}: rebuild() allocated on a scroll frame with \
             nothing to reconcile"
        );
        // The rest of the scroll frame: layout moves the grid window, and
        // render records it.
        harness.pump();

        let (rebuilt, delta) = measured_rebuild(&mut harness);
        assert!(
            !rebuilt,
            "clean frame after scroll {frame} must report no change"
        );
        assert_eq!(
            delta,
            AllocSnapshot::default(),
            "clean frame after scroll {frame}: rebuild() allocated on a frame \
             with nothing to reconcile"
        );
        harness.pump();
    }
}
