//! The frame's delta is sized from the window's `Config`
//! (`kui_app::delta_capacity`): a frame that writes every node's segment
//! with two runs each, every row and origin row, and an edit a node (a
//! removal, an order edit or a rekey) fills it without growing it; the
//! renderer has room for its rows.

use kui_app::delta_capacity;
use kui_core::phase::Config;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{
    FrameDelta, Layer, LineRec, Paint, PropId, QuadRec, RowIndex, RowKind, RowLocal, SegmentHeader,
    SegmentId,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

#[test]
fn a_frame_of_the_configured_window_fills_its_delta_without_growing_it() {
    let config = Config {
        nodes: 300,
        rows: 200,
        ..Config::default()
    };
    let mut delta = FrameDelta::with_capacity(delta_capacity(&config));
    let quad = QuadRec::new([0.0, 0.0, 1.0, 1.0], Paint::slot(1), RowIndex::ZERO);
    let line = LineRec::new([0.0, 0.0], [1.0, 1.0], 1.0, Paint::slot(1), RowIndex::ZERO);
    let row = RowLocal::new(None, RowKind::Affine).with_translation(1.0, 2.0);
    let before = Snapshot::now();
    drop(std::hint::black_box(Box::new(0_u64)));
    assert_eq!(
        Snapshot::now().since(before).allocs(),
        1,
        "the counter counts"
    );
    let before = Snapshot::now();
    for index in 0..config.nodes as u32 {
        let id = SegmentId::new(index, 1).unwrap();
        let mut recorder = delta.begin_segment(SegmentHeader {
            id,
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: u64::from(index),
            clip_group: 0,
        });
        recorder.push::<QuadRec>(&[quad]);
        recorder.push::<LineRec>(&[line]);
        recorder.finish();
        delta.set_order_key(SegmentId::new(index, 1).unwrap(), u64::from(index) + 1);
    }
    for index in 0..(config.nodes + config.rows) as u32 {
        delta.write_row(PropId::new(index, 1).unwrap(), row);
    }
    for index in 0..config.nodes as u32 {
        delta.remove_segment(SegmentId::new(index, 0).unwrap());
    }
    let grew = Snapshot::now().since(before).allocs();
    assert_eq!(delta.segments().len(), config.nodes);
    assert_eq!(delta.rows().len(), config.nodes + config.rows);
    assert_eq!(grew, 0, "the delta grew {grew} times");
    // A frame's key edits, a segment each: on segments it does not write,
    // an order edit each, or a rekey each.
    delta.reset();
    let before = Snapshot::now();
    for index in 0..config.nodes as u32 {
        delta.set_order_key(SegmentId::new(index, 1).unwrap(), u64::from(index));
    }
    let edits = delta.order_edits().len();
    delta.reset();
    for index in 0..config.nodes as u32 {
        delta.rekey_keeping_order(SegmentId::new(index, 1).unwrap(), u64::from(index));
    }
    let grew = Snapshot::now().since(before).allocs();
    assert_eq!((edits, delta.rekeys().len()), (config.nodes, config.nodes));
    assert_eq!(grew, 0, "the key edits grew the delta {grew} times");
}

/// The renderer is sized for the window: a segment index a node, and a
/// resolved row each of the table's rows and origin rows (kui-render drops
/// a row past `max_rows`); a larger base is kept.
#[test]
fn the_renderer_has_room_for_every_row_and_origin_row() {
    let config = Config {
        nodes: 5000,
        rows: 3000,
        ..Config::default()
    };
    let base = kui_render::WindowConfig {
        max_rows: 16,
        max_segments: 16,
        ..kui_render::WindowConfig::default()
    };
    let sized = kui_app::renderer_config(&config, base);
    assert_eq!((sized.max_rows, sized.max_segments), (8000, 5000));
    let roomy = kui_render::WindowConfig {
        max_rows: 1 << 16,
        max_segments: 1 << 16,
        ..base
    };
    let kept = kui_app::renderer_config(&config, roomy);
    assert_eq!((kept.max_rows, kept.max_segments), (1 << 16, 1 << 16));
}
