//! End-to-end R5 property-table invariants on `WindowRenderer`:
//! - `pan_uploads_only_rows`: panning a container uploads 0 record bytes,
//!   exactly `64 B` per changed row in its dirty subtree, and invokes `geom()`
//!   only for the translated container root (`F-416` Step A), while a scale
//!   change inspects all 31 rows of the subtree.
//! - `palette_change_rewrites_no_record`: rewriting the palette uploads 0
//!   record bytes and 0 row bytes.
//! - `scroll_subpx_does_zero_geom_calls_and_uploads_zero_rows`: a sub-pixel
//!   scroll staying on the same whole device pixel uploads 0 row bytes,
//!   triggers 0 `Containers::update` `geom()` calls, and returns
//!   `Outcome::IdenticalComposite`, whereas two disjoint pure-translation pane
//!   pans invoke `geom()` only for their 2 dirty roots.
//! - `staged_out_of_dfs_rows_coalesce_into_single_upload_copy`: panning a
//!   container whose 32 contiguous child rows were linked in scrambled DFS
//!   order coalesces all 33 changed rows into a single staged copy (`F-416`
//!   Step B) and matches a fresh render byte-for-byte.

mod common;

use kui_records::{
    DeltaFlags, FrameDelta, Layer, Paint, PaletteEntry, PropId, QuadRec, RowIndex, RowKind,
    RowLocal, RowResolved, SegmentHeader, SegmentId, flags,
};
use kui_render::{Outcome, RetainedTarget, WindowConfig, WindowRenderer};
use kui_types::Color;

const ROW_BYTES: u64 = size_of::<RowResolved>() as u64;

fn prop(index: u32, generation: u32) -> PropId {
    PropId::new(index, generation).expect("row fits")
}

fn at(index: u32) -> RowIndex {
    RowIndex::new(index).expect("row fits")
}

fn build_multi_pane_scene(panes: u32) -> (FrameDelta, WindowConfig) {
    // 1 root + `panes` * 31 rows/pane (depth 5), 24 leaf quads per pane.
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.write_row(
        prop(0, 1),
        RowLocal::new(None, RowKind::Affine).with_affine([[2.0, 0.0], [0.0, 2.0], [0.0, 0.0]]),
    );
    let palette = [
        PaletteEntry::from_color(Color::rgb(40, 120, 220)),
        PaletteEntry::from_color(Color::rgb(220, 90, 40)),
    ];
    delta.write_palette(0, &palette).expect("palette fits");

    for pane in 0..panes {
        let base = 1 + pane * 31;
        let col = pane % 12;
        let row = pane / 12;
        delta.write_row(
            prop(base, 1),
            RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine)
                .with_translation(4.0 + col as f32 * 126.0, 4.0 + row as f32 * 88.0),
        );
        let mut scroll =
            RowLocal::new(Some(at(base)), RowKind::Scroll).with_translation(0.0, -10.1);
        scroll.params = [0.0, 0.0, 120.0, 82.0];
        delta.write_row(prop(base + 1, 1), scroll);
        delta.write_row(
            prop(base + 2, 1),
            RowLocal::new(Some(at(base + 1)), RowKind::Affine).with_translation(2.0, 2.0),
        );
        for g in 0..4u32 {
            let mut op = RowLocal::new(Some(at(base + 2)), RowKind::Opacity);
            op.opacity = 0.9 + 0.02 * g as f32;
            delta.write_row(prop(base + 3 + g, 1), op);
            for item in 0..6u32 {
                let leaf = g * 6 + item;
                let leaf_idx = base + 7 + leaf;
                delta.write_row(
                    prop(leaf_idx, 1),
                    RowLocal::new(Some(at(base + 3 + g)), RowKind::Affine)
                        .with_translation(item as f32 * 18.0, g as f32 * 18.0),
                );
                let seg_id = pane * 24 + leaf;
                let r = at(leaf_idx);
                let quad = QuadRec::new([0.5, 0.5, 16.5, 16.5], Paint::slot((leaf % 2) as u16), r)
                    .with_common_flags(flags::SNAP);
                let mut seg = delta.begin_segment(SegmentHeader {
                    id: SegmentId::new(seg_id, 0).expect("seg fits"),
                    layer: Layer::Base,
                    root_row: r,
                    order_key: u64::from(seg_id) * 16,
                    clip_group: 0,
                });
                seg.push(&[quad]);
                seg.finish();
            }
        }
    }

    let config = WindowConfig {
        max_quads: 8192,
        max_lines: 1024,
        max_glyphs: 1024,
        max_rows: 4096,
        max_segments: 4096,
        max_runs: 4096,
        ..WindowConfig::default()
    };
    (delta, config)
}

#[test]
fn pan_uploads_only_rows() {
    let shared = common::shared();
    let (full, config) = build_multi_pane_scene(132);
    let mut window = WindowRenderer::new(&shared, config);
    let target = RetainedTarget::new(&shared, 3024, 1964);
    let _ = window.apply(&full);
    let _ = window.render(&target);

    // Pan pane 0 by 1 pt: uploads 0 record bytes and exactly 31 * 64 B of rows.
    let mut pan = FrameDelta::new();
    pan.write_row(
        prop(1, 1),
        RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine).with_translation(5.0, 4.0),
    );
    let applied = window.apply(&pan);
    assert_eq!(applied.record_bytes, 0);
    assert_eq!(applied.transient_bytes, 0);
    assert_eq!(applied.palette_bytes, 0);
    assert_eq!(applied.row_bytes, 31 * ROW_BYTES);

    let geom_before = window.row_geom_calls();
    let frame = window.render(&target);
    let geom_delta = window.row_geom_calls() - geom_before;
    assert!(matches!(frame.outcome, Outcome::Damaged(_)));
    assert_eq!(
        geom_delta, 1,
        "pure Affine container pan must inspect only the dirty container root (F-416 Step A)"
    );

    // Non-translation (scale) change on pane 0 must still update all 31 rows of its subtree.
    let mut scale = FrameDelta::new();
    scale.write_row(
        prop(1, 1),
        RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine).with_affine([
            [1.25, 0.0],
            [0.0, 1.25],
            [5.0, 4.0],
        ]),
    );
    let applied_scale = window.apply(&scale);
    assert_eq!(applied_scale.row_bytes, 31 * ROW_BYTES);
    let geom_before = window.row_geom_calls();
    let _ = window.render(&target);
    assert_eq!(
        window.row_geom_calls() - geom_before,
        31,
        "container scale change must inspect all 31 rows of its dirty subtree"
    );
}

#[test]
fn palette_change_rewrites_no_record() {
    let shared = common::shared();
    let (full, config) = build_multi_pane_scene(33);
    let mut window = WindowRenderer::new(&shared, config);
    let target = RetainedTarget::new(&shared, 3024, 1964);
    let _ = window.apply(&full);
    let _ = window.render(&target);

    let mut theme = FrameDelta::new();
    theme
        .write_palette(
            0,
            &[
                PaletteEntry::from_color(Color::rgb(10, 200, 120)),
                PaletteEntry::from_color(Color::rgb(200, 30, 180)),
            ],
        )
        .expect("palette fits");
    let geom_before = window.row_geom_calls();
    let applied = window.apply(&theme);
    let _ = window.render(&target);
    assert_eq!(applied.record_bytes, 0);
    assert_eq!(applied.row_bytes, 0);
    assert_eq!(applied.palette_bytes, 32);
    assert_eq!(window.row_geom_calls() - geom_before, 0);
}

#[test]
fn scroll_subpx_does_zero_geom_calls_and_uploads_zero_rows() {
    let shared = common::shared();
    let (full, config) = build_multi_pane_scene(132);
    let mut window = WindowRenderer::new(&shared, config);
    let target = RetainedTarget::new(&shared, 3024, 1964);
    let _ = window.apply(&full);
    let _ = window.render(&target);

    let mut delta = FrameDelta::new();
    for offset in [-10.2f32, -10.1, -10.2, -10.1] {
        delta.reset();
        let mut scroll = RowLocal::new(Some(at(1)), RowKind::Scroll).with_translation(0.0, offset);
        scroll.params = [0.0, 0.0, 120.0, 82.0];
        delta.write_row(prop(2, 1), scroll);

        let geom_before = window.row_geom_calls();
        let applied = window.apply(&delta);
        let frame = window.render(&target);
        assert_eq!(
            applied.row_bytes, 0,
            "sub-pixel no-op must upload 0 row bytes"
        );
        assert_eq!(applied.record_bytes, 0);
        assert_eq!(
            window.row_geom_calls() - geom_before,
            0,
            "sub-pixel no-op must skip Containers::update with 0 geom() calls"
        );
        assert_eq!(frame.outcome, Outcome::IdenticalComposite);
    }

    // Two consecutive applies before a single render must hand both subtrees to Containers::update.
    let geom_before = window.row_geom_calls();
    let mut a = FrameDelta::new();
    a.write_row(
        prop(1, 1),
        RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine).with_translation(5.0, 4.0),
    );
    let mut b = FrameDelta::new();
    b.write_row(
        prop(32, 1),
        RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine).with_translation(131.0, 4.0),
    );
    let _ = window.apply(&a);
    let _ = window.apply(&b);
    let frame = window.render(&target);
    assert!(matches!(frame.outcome, Outcome::Damaged(_)));
    assert_eq!(
        window.row_geom_calls() - geom_before,
        2,
        "two disjoint pure-translation pane pans before one render must accumulate only their 2 dirty roots"
    );
}

#[test]
fn staged_out_of_dfs_rows_coalesce_into_single_upload_copy() {
    common::busy_group();
    common::until_busy(staged_rows_coalesce_once);
}

/// One try of [`staged_out_of_dfs_rows_coalesce_into_single_upload_copy`]:
/// `None` when the busy pass had ended by its check.
fn staged_rows_coalesce_once() -> Option<()> {
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, 20_000);
    let (w, h) = (256u32, 256u32);
    let config = WindowConfig {
        max_quads: 128,
        max_lines: 16,
        max_glyphs: 16,
        max_rows: 128,
        max_segments: 128,
        max_runs: 128,
        ..WindowConfig::default()
    };

    let build_scene = |pan_x: f32| {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        delta.write_row(prop(0, 1), RowLocal::new(None, RowKind::Affine));
        delta.write_row(
            prop(1, 1),
            RowLocal::new(Some(at(0)), RowKind::Affine).with_translation(pan_x, 4.0),
        );
        // Link 32 child rows `2..=33` in scrambled (coprime-stride) order so DFS
        // visits them out of index order; F-416 Step B must coalesce all 33 rows
        // (`1..=33`) into a single contiguous staged copy.
        for step in 0..32u32 {
            let idx = 2 + ((step * 11) % 32);
            let col = (idx - 2) % 8;
            let row = (idx - 2) / 8;
            delta.write_row(
                prop(idx, 1),
                RowLocal::new(Some(at(1)), RowKind::Affine)
                    .with_translation(col as f32 * 24.0, row as f32 * 24.0),
            );
            let mut seg = delta.begin_segment(SegmentHeader {
                id: SegmentId::new(idx - 2, 0).expect("seg fits"),
                layer: Layer::Base,
                root_row: at(idx),
                order_key: u64::from(idx),
                clip_group: 0,
            });
            let quad = QuadRec::new(
                [0.0, 0.0, 16.0, 16.0],
                Paint::Literal(Color::rgb(
                    40 + (col * 25) as u8,
                    80 + (row * 40) as u8,
                    200,
                )),
                at(idx),
            )
            .with_common_flags(flags::SNAP);
            seg.push(&[quad]);
            seg.finish();
        }
        delta
    };

    let mut window = WindowRenderer::new(&shared, config);
    let target = RetainedTarget::new(&shared, w, h);
    window.apply(&build_scene(0.0));
    window.render_full(&target);
    let _ = target.read_pixels(&shared);

    // Keep the GPU busy so the next apply takes the staged upload path.
    assert!(window.begin_frame());
    let lead = common::lead_busy(&shared, &busy, &target);
    window.render_full(&target);

    let copies_before = window.counters().upload.staged_copies;
    let geom_before = window.row_geom_calls();
    let mut pan = FrameDelta::new();
    pan.write_row(
        prop(1, 1),
        RowLocal::new(Some(at(0)), RowKind::Affine).with_translation(18.0, 4.0),
    );
    let applied = window.apply(&pan);
    if !common::running(&shared, &lead) {
        return None;
    }
    window.render_full(&target);

    assert!(
        !applied.in_place,
        "busy GPU must exercise staged row upload"
    );
    assert_eq!(applied.row_bytes, 33 * ROW_BYTES);
    assert_eq!(
        window.counters().upload.staged_copies - copies_before,
        1,
        "33 contiguous out-of-DFS rows must coalesce into 1 staged copy"
    );
    assert_eq!(
        window.row_geom_calls() - geom_before,
        1,
        "pure translation must invoke geom() only for container root 1"
    );

    // Verify rendered pixels match a fresh render at pan_x = 18.0 byte-for-byte.
    let mut fresh_win = WindowRenderer::new(&shared, config);
    let fresh_target = RetainedTarget::new(&shared, w, h);
    fresh_win.apply(&build_scene(18.0));
    fresh_win.render_full(&fresh_target);
    assert_eq!(
        common::differing(
            &target.read_pixels(&shared),
            &fresh_target.read_pixels(&shared),
        ),
        0,
        "coalesced staged row upload must match fresh render byte-for-byte"
    );
    Some(())
}
