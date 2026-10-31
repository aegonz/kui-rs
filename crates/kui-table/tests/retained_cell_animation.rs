//! An animated change of a retained cell's content runs, in the header and in
//! the body.
//!
//! The header and the body grid describe the cells they retain again while
//! they lay out, each through a build context it makes for itself there. A
//! change a source publishes reaches a retained cell only by that route, so
//! an animated colour in the cell's content has to find a scheduler on it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use kui::RuntimeContext;
use kui::animation::AnimationSpec;
use kui::component::primitives::TextView;
use kui::component::{AnimationModifiers, AnyView};
use kui::composites::{ScrollPhysics, ScrollbarVisibility};
use kui::render::Primitive;
use kui::style::Color;
use kui_table::{
    ColumnCapabilities, ColumnWidth, InMemoryTableColumnSource, InMemoryTableDataSource,
    IntentReceipt, IntentState, IntentToken, Table, TableColumnDescriptor, TableColumnSource,
    TableDataSource,
};
use kui_test::Harness;

const HEADER: &str = "header";
const CELL: &str = "cell";
const RESTING: Color = Color::RED;
const RECOLOURED: Color = Color::BLUE;

/// `label` in the resting colour, or animating to `RECOLOURED` over a tenth
/// of a second once `recoloured` holds.
fn label(label: &'static str, recoloured: bool) -> Box<dyn AnyView> {
    let colour = if recoloured { RECOLOURED } else { RESTING };
    Box::new(TextView::new(label).color(colour).animation(
        AnimationSpec::linear(Duration::from_millis(100)),
        recoloured,
    ))
}

/// One column. Its header is recoloured by the flag, read each time the
/// header is described; its cells are recoloured by their row's value.
fn descriptor(header_recoloured: &Arc<AtomicBool>) -> TableColumnDescriptor<bool, u64> {
    let header_recoloured = Arc::clone(header_recoloured);
    TableColumnDescriptor::custom(
        0,
        HEADER,
        ColumnWidth::fixed(120.0).unwrap(),
        ColumnCapabilities::default(),
        Arc::new(move |_| label(HEADER, header_recoloured.load(Ordering::Relaxed))),
        Arc::new(|context| label(CELL, *context.input)),
        Arc::new(|recoloured: &bool| Arc::from(recoloured.to_string())),
    )
}

fn colour_of(label: &str, primitives: &[Primitive]) -> Option<Color> {
    primitives.iter().find_map(|primitive| match primitive {
        Primitive::Text(text) if &*text.content == label => Some(text.style.color),
        Primitive::Group(group) => colour_of(label, &group.primitives),
        _ => None,
    })
}

/// Mount a one-cell table, let `publish` change `label` through a source, and
/// follow the change: it starts from the resting colour on the window's
/// scheduler, is between the two colours halfway, and ends recoloured with
/// nothing left registered.
fn a_published_recolour_animates(
    label: &str,
    publish: impl FnOnce(
        &Arc<AtomicBool>,
        &InMemoryTableDataSource<bool, u64, u64>,
        &InMemoryTableColumnSource<bool, u64>,
    ) -> Option<IntentReceipt>,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let context = RuntimeContext::new(runtime.handle().clone());
    let header_recoloured = Arc::new(AtomicBool::new(false));
    let columns = Arc::new(
        InMemoryTableColumnSource::new(context.clone(), vec![descriptor(&header_recoloured)])
            .unwrap(),
    );
    let data = Arc::new(InMemoryTableDataSource::new(context, vec![(0, false)]).unwrap());
    let table_data: Arc<dyn TableDataSource<bool, u64, u64>> = data.clone();
    let table_columns: Arc<dyn TableColumnSource<bool, u64>> = columns.clone();
    let mut harness = Harness::builder()
        .legacy_pump()
        .size(320.0, 180.0)
        .build(move || {
            Box::new(
                Table::new(Arc::clone(&table_data), Arc::clone(&table_columns))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden),
            ) as Box<dyn AnyView>
        });
    harness.pump_until_idle();
    assert_eq!(colour_of(label, &harness.render()), Some(RESTING));
    assert_eq!(harness.scheduler().registration_stats().firing(), 0);

    // A data source commits on its worker: drive this runtime until the
    // receipt settles, so the change is published (its listener runs on this
    // thread, inside `block_on`) before the pump.
    if let Some(receipt) = publish(&header_recoloured, &data, &columns) {
        let completion = receipt.completion().expect("the replace is accepted");
        assert_eq!(
            runtime.block_on(completion.settled()),
            IntentState::Committed
        );
    }
    harness.pump();
    assert_eq!(
        colour_of(label, &harness.render()),
        Some(RESTING),
        "the change starts from the resting colour"
    );
    assert_eq!(
        harness.scheduler().registration_stats().firing(),
        1,
        "the change runs on the window's scheduler"
    );

    harness.pump();
    harness.advance_time(Duration::from_millis(50));
    harness.pump();
    let halfway = colour_of(label, &harness.render()).expect("the label is painted");
    assert_ne!(halfway, RESTING);
    assert_ne!(halfway, RECOLOURED);

    harness.advance_time(Duration::from_millis(100));
    harness.pump_until_idle();
    assert_eq!(colour_of(label, &harness.render()), Some(RECOLOURED));
    assert_eq!(harness.scheduler().registration_stats().firing(), 0);
}

#[test]
fn an_animated_header_change_published_by_the_column_source_animates() {
    a_published_recolour_animates(HEADER, |header_recoloured, _, columns| {
        header_recoloured.store(true, Ordering::Relaxed);
        columns
            .controls()
            .replace_descriptors(vec![descriptor(header_recoloured)])
            .unwrap();
        None
    });
}

#[test]
fn an_animated_cell_change_published_by_the_data_source_animates() {
    a_published_recolour_animates(CELL, |_, data, _| {
        Some(data.replace(IntentToken::new(1).unwrap(), vec![(0, true)]))
    });
}
