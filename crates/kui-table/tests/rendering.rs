#![cfg(feature = "test-introspection")]

//! Render-tree coverage for the source-first, two-band Table composition.

pub mod support;

#[cfg(feature = "pixels")]
use std::sync::Arc;
#[cfg(feature = "pixels")]
use std::time::Duration;

use kui::accessibility::AccessibilityRole;
#[cfg(feature = "pixels")]
use kui::component::primitives::{Empty, RectView};
#[cfg(feature = "pixels")]
use kui::component::{AnyElement, AnyView, Element};
use kui::composites::{AxisPosition, GridPosition, TableIndex};
#[cfg(feature = "pixels")]
use kui::composites::{ScrollbarStyle, ScrollbarVisibility, VirtualGridElement};
#[cfg(feature = "pixels")]
use kui::layout::Rect;
use kui::layout::Size;
#[cfg(feature = "pixels")]
use kui::style::Color;
#[cfg(feature = "pixels")]
use kui_table::{
    ColumnCapabilities, ColumnWidth, SyntheticTableColumnSource, SyntheticTableDataSource, Table,
    TableColumnDescriptor, TableColumnSource, TableDataSource, TableStyle,
};
#[cfg(feature = "pixels")]
use kui_test::Harness;

use support::{SourceFixture, TableHarnessExt};

#[test]
fn billion_scale_render_tree_stays_viewport_bounded() {
    let baseline = SourceFixture::new(1_000_000, 1_000_000);
    let mut baseline_harness = baseline.frozen_harness(Size::new(420.0, 240.0), TableIndex::new(2));
    baseline_harness.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(800_000), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(700_000), 0.0).unwrap(),
    });
    baseline_harness.pump();
    let baseline_diagnostics = baseline_harness.table_diagnostics();
    let baseline_text_count = baseline_harness.snapshot().text_primitives().len();

    let billion = SourceFixture::new(1_000_000_000, 1_000_000_000);
    let mut billion_harness = billion.frozen_harness(Size::new(420.0, 240.0), TableIndex::new(2));
    billion_harness.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(800_000_000), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(700_000_000), 0.0).unwrap(),
    });
    billion_harness.pump();

    let diagnostics = billion_harness.table_diagnostics();
    let text_count = billion_harness.snapshot().text_primitives().len();
    assert!(diagnostics.realized_body_cells > 0);
    assert!(diagnostics.realized_body_cells <= diagnostics.retained_window_cell_capacity);
    assert_eq!(
        diagnostics.realized_body_cells,
        baseline_diagnostics.realized_body_cells
    );
    assert_eq!(
        diagnostics.realized_header_cells,
        baseline_diagnostics.realized_header_cells
    );
    assert_eq!(
        diagnostics.source_descriptor_reads,
        baseline_diagnostics.source_descriptor_reads
    );
    assert_eq!(text_count, baseline_text_count);
}

#[test]
fn frozen_content_stays_pinned_and_scrolling_header_aligns_with_its_cells() {
    let fixture = SourceFixture::new(100, 20);
    fixture.publish_cell(TableIndex::ZERO, TableIndex::ZERO, "frozen-cell");
    fixture.publish_cell(TableIndex::ZERO, TableIndex::new(10), "scrolling-cell");
    let mut harness = fixture.frozen_harness(Size::new(320.0, 180.0), TableIndex::new(1));
    harness.pump();
    let frozen_before = harness
        .find_by_label("frozen-cell")
        .bounds
        .expect("frozen cell has bounds")
        .left();

    harness.set_table_position(GridPosition {
        rows: AxisPosition::START,
        columns: AxisPosition::new(TableIndex::new(10), 0.0).unwrap(),
    });
    harness.pump();

    let frozen_after = harness
        .find_by_label("frozen-cell")
        .bounds
        .expect("frozen cell remains realized")
        .left();
    let header_x = harness
        .query()
        .with_role(AccessibilityRole::ColumnHeader)
        .with_label("Column 10")
        .one()
        .bounds
        .expect("scrolling header is realized")
        .left();
    let cell_x = harness
        .find_by_label("scrolling-cell")
        .bounds
        .expect("matching scrolling cell is realized")
        .left();
    assert_eq!(frozen_after, frozen_before);
    assert_eq!(header_x, cell_x);
}

#[cfg(feature = "pixels")]
#[test]
fn source_backed_table_rasterizes_header_frozen_band_and_scrollbars() {
    let data: Arc<dyn TableDataSource<&'static str, u64, u64>> = Arc::new(
        SyntheticTableDataSource::new(TableIndex::new(10_000), "cell", TableIndex::get),
    );
    let width = ColumnWidth::fixed(f64::from(COLUMN_WIDTH)).expect("pixel fixture width is valid");
    let column_source =
        SyntheticTableColumnSource::new(TableIndex::new(20), width, move |column| {
            let body_fill = if column == TableIndex::ZERO {
                FROZEN_BODY_FILL
            } else {
                SCROLLING_BODY_FILL
            };
            TableColumnDescriptor::custom(
                column.get(),
                format!("Column {}", column.get()),
                width,
                ColumnCapabilities::default(),
                Arc::new(|_| Box::new(Empty) as Box<dyn AnyView>),
                Arc::new(move |_| Box::new(RectView::filled(body_fill)) as Box<dyn AnyView>),
                Arc::new(|input: &&'static str| Arc::<str>::from(*input)),
            )
        })
        .expect("pixel fixture columns are valid");
    let columns: Arc<dyn TableColumnSource<&'static str, u64>> = Arc::new(column_source);
    let mut harness =
        Harness::builder()
            .size(TABLE_WIDTH, TABLE_HEIGHT)
            .build(move || -> Box<dyn AnyView> {
                let table = Table::new(Arc::clone(&data), Arc::clone(&columns))
                    .frozen_columns(TableIndex::new(1))
                    .style(TableStyle::default().header_background(HEADER_FILL))
                    .scrollbar_visibility(ScrollbarVisibility::Always);
                Box::new(
                    table
                        .header_height(f64::from(HEADER_HEIGHT))
                        .expect("pixel fixture header height is valid"),
                )
            });
    harness.pump_until_idle();
    let resting = harness.render_to_image();
    assert_single_scrollbar_pair(&mut harness);
    let (horizontal_track, vertical_track) = expected_scrollbar_tracks();

    assert_eq!(resting.width(), TABLE_WIDTH as u32);
    assert_eq!(resting.height(), TABLE_HEIGHT as u32);
    assert_pixel_matches(
        resting.get_pixel(40, 15).0,
        HEADER_FILL,
        "frozen header fill at (40, 15)",
    );
    assert_pixel_matches(
        resting.get_pixel(40, 60).0,
        FROZEN_BODY_FILL,
        "frozen body fill at (40, 60)",
    );
    assert_pixel_matches(
        resting.get_pixel(120, 60).0,
        SCROLLING_BODY_FILL,
        "scrolling body fill at (120, 60)",
    );

    let vertical_x = inside_trailing_edge(vertical_track, 4.0);
    let vertical_thumb_y = inside_leading_edge_y(vertical_track, 12.0);
    let vertical_track_y = inside_leading_edge_y(vertical_track, vertical_track.height() * 0.75);
    let horizontal_y = inside_trailing_edge_y(horizontal_track, 4.0);
    let horizontal_thumb_x = inside_leading_edge(horizontal_track, 12.0);
    let horizontal_track_x = inside_leading_edge(horizontal_track, horizontal_track.width() * 0.75);

    let resting_vertical_track = resting.get_pixel(vertical_x, vertical_track_y).0;
    let resting_horizontal_track = resting.get_pixel(horizontal_track_x, horizontal_y).0;
    assert_rgb_close(
        resting_vertical_track,
        SCROLLING_BODY_FILL,
        "the resting vertical track is transparent over scrolling content",
    );
    assert_rgb_close(
        resting_horizontal_track,
        SCROLLING_BODY_FILL,
        "the resting horizontal track is transparent over scrolling content",
    );

    harness.move_mouse(vertical_x as f32, vertical_track_y as f32);
    harness.advance_time(Duration::from_millis(150));
    harness.pump_until_idle();
    let hovered = harness.render_to_image();
    let hovered_vertical_track = hovered.get_pixel(vertical_x, vertical_track_y).0;
    let hovered_horizontal_track = hovered.get_pixel(horizontal_track_x, horizontal_y).0;
    let vertical_thumb = hovered.get_pixel(vertical_x, vertical_thumb_y).0;
    let horizontal_thumb = hovered.get_pixel(horizontal_thumb_x, horizontal_y).0;

    assert_brighter(
        hovered_vertical_track,
        resting_vertical_track,
        20,
        "hover must reveal the vertical scrollbar track",
    );
    assert_brighter(
        hovered_horizontal_track,
        resting_horizontal_track,
        20,
        "hover must reveal the horizontal scrollbar track",
    );
    assert_brighter(
        vertical_thumb,
        hovered_vertical_track,
        120,
        "the vertical thumb must paint distinctly over its revealed track",
    );
    assert_brighter(
        horizontal_thumb,
        hovered_horizontal_track,
        120,
        "the horizontal thumb must paint distinctly over its revealed track",
    );
}

#[cfg(feature = "pixels")]
const HEADER_FILL: Color = Color::rgba(211, 37, 73, 255);
#[cfg(feature = "pixels")]
const FROZEN_BODY_FILL: Color = Color::rgba(31, 188, 83, 255);
#[cfg(feature = "pixels")]
const SCROLLING_BODY_FILL: Color = Color::rgba(29, 71, 214, 255);
#[cfg(feature = "pixels")]
const TABLE_WIDTH: f32 = 400.0;
#[cfg(feature = "pixels")]
const TABLE_HEIGHT: f32 = 240.0;
#[cfg(feature = "pixels")]
const HEADER_HEIGHT: f32 = 30.0;
#[cfg(feature = "pixels")]
const COLUMN_WIDTH: f32 = 80.0;

#[cfg(feature = "pixels")]
fn assert_single_scrollbar_pair(harness: &mut Harness) {
    let root = harness
        .container_mut()
        .reconciler()
        .root()
        .expect("pixel fixture has a retained root");
    let mut slot_counts = Vec::new();
    collect_scrollbar_slot_counts(root, &mut slot_counts);
    slot_counts.sort_unstable();
    assert_eq!(
        slot_counts,
        [0, 2],
        "the frozen body must suppress scrollbars while the authoritative scrolling body owns one pair",
    );
}

#[cfg(feature = "pixels")]
fn collect_scrollbar_slot_counts(element: &dyn AnyElement, counts: &mut Vec<usize>) {
    if let Some(grid) = element.as_any().downcast_ref::<VirtualGridElement>() {
        counts.push(Element::children(grid).len() - grid.realized_count());
    }
    for child in element.children() {
        collect_scrollbar_slot_counts(child.as_ref(), counts);
    }
}

#[cfg(feature = "pixels")]
fn expected_scrollbar_tracks() -> (Rect, Rect) {
    let body = Rect::from_xywh(
        COLUMN_WIDTH,
        HEADER_HEIGHT,
        TABLE_WIDTH - COLUMN_WIDTH,
        TABLE_HEIGHT - HEADER_HEIGHT,
    );
    let hot_zone = ScrollbarStyle::default().thickness_expanded;
    let horizontal = Rect::from_xywh(
        body.left(),
        body.bottom() - hot_zone,
        body.width(),
        hot_zone,
    );
    let vertical = Rect::from_xywh(body.right() - hot_zone, body.top(), hot_zone, body.height());
    for track in [horizontal, vertical] {
        assert!(
            track.left() >= 0.0
                && track.top() >= 0.0
                && track.right() <= TABLE_WIDTH
                && track.bottom() <= TABLE_HEIGHT,
            "derived scrollbar track must remain inside the raster: {track:?}",
        );
    }
    (horizontal, vertical)
}

#[cfg(feature = "pixels")]
fn inside_leading_edge(bounds: Rect, distance: f32) -> u32 {
    (bounds.left() + distance).floor() as u32
}

#[cfg(feature = "pixels")]
fn inside_leading_edge_y(bounds: Rect, distance: f32) -> u32 {
    (bounds.top() + distance).floor() as u32
}

#[cfg(feature = "pixels")]
fn inside_trailing_edge(bounds: Rect, distance: f32) -> u32 {
    (bounds.right() - distance).floor() as u32
}

#[cfg(feature = "pixels")]
fn inside_trailing_edge_y(bounds: Rect, distance: f32) -> u32 {
    (bounds.bottom() - distance).floor() as u32
}

#[cfg(feature = "pixels")]
fn assert_pixel_matches(actual: [u8; 4], color: Color, layer: &str) {
    let expected = [color.r, color.g, color.b, color.a];
    assert_eq!(actual, expected, "{layer}");
}

#[cfg(feature = "pixels")]
fn assert_rgb_close(actual: [u8; 4], expected: Color, message: &str) {
    let expected = [expected.r, expected.g, expected.b];
    assert!(
        actual[..3]
            .iter()
            .zip(expected)
            .all(|(actual, expected)| actual.abs_diff(expected) <= 1),
        "{message}: actual={actual:?}, expected_rgb={expected:?}",
    );
    assert_eq!(actual[3], 255, "{message}: pixel must stay opaque");
}

#[cfg(feature = "pixels")]
fn assert_brighter(actual: [u8; 4], beneath: [u8; 4], minimum_delta: u16, message: &str) {
    let actual_sum = actual[..3]
        .iter()
        .map(|channel| u16::from(*channel))
        .sum::<u16>();
    let beneath_sum = beneath[..3]
        .iter()
        .map(|channel| u16::from(*channel))
        .sum::<u16>();
    assert!(
        actual_sum >= beneath_sum + minimum_delta,
        "{message}: actual={actual:?}, beneath={beneath:?}, rgb_delta={}",
        actual_sum.saturating_sub(beneath_sum),
    );
    assert_eq!(actual[3], 255, "{message}: pixel must stay opaque");
}
