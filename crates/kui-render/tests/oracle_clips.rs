//! Row clips against `kui-oracle`: quads, shadows and lines under a
//! viewport's device box (a Scroll row's `params`), at 1x and 2x, in the
//! cases of `common::clip_rows`: a box whose edges fall a fraction into
//! pixels, a scrolled viewport (its content moves, its box does not), a
//! viewport inside another (the boxes intersected), a viewport under a
//! turned row, two viewports that share no point, and a box away from
//! every record. Records sit on the clipped row and on a row turned under
//! it, and cross the box's edges.
//!
//! Each clipped frame matches the oracle's under its kind's tolerance, and
//! each of its texels is the open frame's (the same scene with no
//! viewport) times the pixel's share of the box: the clip changes no pixel
//! wholly inside the box, scales each pixel it crosses by the area inside
//! (to the byte), and leaves every pixel outside clear.
//!
//! Clip edges on the damage path: a window that drew a case takes a delta
//! of rows alone (its viewports' edges moved by fractions, and a scrolled
//! viewport's content; the turned row moved under still viewports; the
//! viewports moved and the turned row taken out from under them), draws it
//! in damaged rects, and its frame equals a fresh window's of the new
//! state, byte for byte. Needs the Metal adapter; never skipped.

mod common;

use common::{
    CLIPS, Clip, OracleScene, assert_cut, clip_rows, clip_targets, differing, read_image,
    resolve_rows, root_row,
};
use kui_oracle::{Item, OracleReport, OracleTolerance};
use kui_records::{
    FrameDelta, LineCap, LineRec, Paint, PaletteEntry, QuadRec, RowIndex, RowKind, RowLocal, flags,
};
use kui_render::Outcome;
use kui_types::Color;

const SCALES: [f32; 2] = [1.0, 2.0];

fn palette() -> Vec<PaletteEntry> {
    [
        Color::rgb(0, 0, 0),
        Color::rgb(30, 90, 200),
        Color::rgb(250, 200, 10),
        Color::rgba(200, 40, 160, 160),
    ]
    .map(PaletteEntry::from_color)
    .to_vec()
}

/// A 100 x 64 point scene at `scale` on [`clip_rows`]: `items` takes the
/// rows [`clip_targets`] names.
fn scene(scale: f32, clip: Clip, cut: bool, items: &Items) -> OracleScene {
    let mut scene = OracleScene::new(
        (100.0 * scale) as u32,
        (64.0 * scale) as u32,
        root_row(scale, 0.0, 0.0),
        palette(),
    );
    scene.rows.extend(clip_rows(clip, cut));
    scene.push(items(clip_targets(clip)));
    scene
}

/// `items` at each scale and clip: the clipped frame against the oracle's
/// under `tolerance` and against the open frame cut by the box.
fn clipped(name: &str, tolerance: OracleTolerance, items: &Items) {
    let mut all = OracleReport {
        passed: true,
        ..OracleReport::default()
    };
    for scale in SCALES {
        for clip in CLIPS {
            let label = format!("{name}, {clip:?} at {scale}x");
            let cut = scene(scale, clip, true, items);
            let frame = cut.render();
            let open = scene(scale, clip, false, items).render();
            let oracle = cut.oracle();
            let report = oracle.compare(&frame, tolerance);
            println!("{label}: {report}");
            all.merge(&report);
            assert_eq!(
                oracle.image().pixels().any(|p| p.0[3] > 0),
                clip.draws(),
                "{label}: the oracle's frame"
            );
            let clip_box = resolve_rows(&cut.rows)[3].clip_box;
            assert_cut(&label, &open, &frame, clip_box, clip.draws());
        }
    }
    println!("{name}, every case: {all}");
    assert!(all.passed, "{name}: {all}");
}

/// Quads on a clip case's rows: across the left, top and bottom edges;
/// wholly inside; wholly outside; turned across the right edge.
fn quads([plain, turned]: [RowIndex; 2]) -> Vec<Item> {
    let quad = |rect, fill, row| QuadRec::new(rect, Paint::slot(fill), row);
    [
        quad([4.0, 14.0, 30.0, 30.0], 1, plain).with_radii([4.0; 4]),
        quad([36.0, 4.0, 60.0, 20.0], 2, plain)
            .with_radii([3.0; 4])
            .with_border(Paint::slot(1), 2.5),
        quad([40.0, 44.0, 64.0, 58.0], 3, plain).with_common_flags(flags::SNAP),
        quad([20.0, 36.0, 30.0, 46.0], 2, plain),
        quad([92.0, 55.0, 98.0, 62.0], 1, plain),
        quad([-12.0, -8.0, 8.0, 8.0], 1, turned).with_radii([2.0; 4]),
    ]
    .map(Item::Quad)
    .to_vec()
}

/// Shadows on a clip case's rows, across its edges.
fn shadows([plain, turned]: [RowIndex; 2]) -> Vec<Item> {
    let shadow = |rect, sigma, row| QuadRec::shadow(rect, Paint::slot(1), sigma, 0.0, row);
    [
        shadow([2.0, 16.0, 26.0, 32.0], 3.0, plain),
        shadow([44.0, 2.0, 70.0, 18.0], 2.0, plain).with_radii([4.0; 4]),
        shadow([36.0, 47.0, 58.0, 60.0], 1.5, plain),
        shadow([-8.0, -6.0, 10.0, 6.0], 2.5, turned),
    ]
    .map(Item::Quad)
    .to_vec()
}

/// Lines on a clip case's rows, across its edges: each cap, a dash.
fn lines([plain, turned]: [RowIndex; 2]) -> Vec<Item> {
    let line = |a, b, width, cap, row| LineRec::new(a, b, width, Paint::slot(1), row).with_cap(cap);
    [
        line([2.0, 50.0], [30.0, 20.0], 2.0, LineCap::Round, plain),
        line([62.0, 44.0], [96.0, 44.0], 3.0, LineCap::Square, plain),
        line([50.0, 2.0], [50.0, 24.0], 1.5, LineCap::Butt, plain),
        line([20.0, 47.0], [70.0, 61.0], 2.0, LineCap::Butt, plain).with_dash(1),
        line([-10.0, 0.0], [10.0, 0.0], 2.5, LineCap::Round, turned),
    ]
    .map(Item::Line)
    .to_vec()
}

#[test]
fn quads_are_cut_to_their_rows_clip() {
    clipped("clipped quads", OracleTolerance::SDF_EDGES, &quads);
}

#[test]
fn shadows_are_cut_to_their_rows_clip() {
    clipped("clipped shadows", OracleTolerance::SHADOW, &shadows);
}

#[test]
fn lines_are_cut_to_their_rows_clip() {
    clipped("clipped lines", OracleTolerance::LINE_ENDS, &lines);
}

/// [`clip_rows`] cut, with each viewport's edges moved by fractions of a
/// point (the left and right ones in, the top and bottom ones out), and a
/// scrolled viewport's content moved by fractions too.
fn moved_rows(clip: Clip) -> [RowLocal; 3] {
    let mut rows = clip_rows(clip, true);
    for row in &mut rows {
        let [x0, y0, x1, y1] = row.params;
        if row.row_kind() == Some(RowKind::Scroll) && x0 < x1 && y0 < y1 {
            row.params = [x0 + 1.35, y0 - 0.6, x1 - 2.2, y1 + 0.85];
        }
    }
    if clip == Clip::Scrolled {
        let [x, y] = rows[0].affine[2];
        rows[0].affine[2] = [x + 0.4, y - 1.3];
    }
    rows
}

/// [`clip_rows`] cut, with the turned row (row 3) moved by fractions of a
/// point under its still viewports: its runs at the box's edges are
/// damaged alone, cut to the box.
fn shifted_rows(clip: Clip) -> [RowLocal; 3] {
    let mut rows = clip_rows(clip, true);
    let [x, y] = rows[2].affine[2];
    rows[2].affine[2] = [x + 0.6, y - 0.85];
    rows
}

/// [`moved_rows`], with the turned row (row 3) taken out from under the
/// viewports to the root: its old box is in the moved viewports' boxes,
/// its new one (no clip) is not.
fn taken_out_rows(clip: Clip) -> [RowLocal; 3] {
    let mut rows = moved_rows(clip);
    rows[2] = RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine).with_affine(rows[2].affine);
    rows
}

/// The scene of [`scene`] on a frame twice as wide and tall, so that a
/// viewport's old and new boxes together cover well under half of it and
/// a frame that moves them is drawn in damaged rects.
fn roomy(scale: f32, clip: Clip, rows: [RowLocal; 3], items: &Items) -> OracleScene {
    let mut scene = OracleScene::new(
        (200.0 * scale) as u32,
        (128.0 * scale) as u32,
        root_row(scale, 0.0, 0.0),
        palette(),
    );
    scene.rows.extend(rows);
    scene.push(items(clip_targets(clip)));
    scene
}

type Items = dyn Fn([RowIndex; 2]) -> Vec<Item>;

/// `items` at each scale and clip, in four states of its rows: cut
/// ([`clip_rows`]), its viewports moved ([`moved_rows`]), its turned row
/// moved ([`shifted_rows`]), and its viewports moved with the turned row
/// taken out ([`taken_out_rows`]). A window that drew one state takes
/// another as a delta of rows alone (cut to moved and back, cut to
/// shifted and back, cut to taken out) and draws it in damaged rects (or,
/// when the two frames are the same, submits nothing), and its frame is,
/// byte for byte, the frame a fresh window draws of that state. The cut
/// and moved states' frames differ wherever the case draws.
fn incremental(name: &str, items: &Items) {
    let shared = common::shared();
    for scale in SCALES {
        for clip in CLIPS {
            let states = [
                clip_rows(clip, true),
                moved_rows(clip),
                shifted_rows(clip),
                taken_out_rows(clip),
            ];
            let fresh = states.map(|rows| roomy(scale, clip, rows, items).render());
            assert_eq!(
                fresh[0] != fresh[1],
                clip.draws(),
                "{name}, {clip:?} at {scale}x: the two states' frames differ where the case draws"
            );
            for (from, to) in [(0, 1), (1, 0), (0, 2), (2, 0), (0, 3)] {
                let label = format!("{name}, {clip:?} at {scale}x, state {from} to {to}");
                let start = roomy(scale, clip, states[from], items);
                let (mut window, target) = common::window(&shared, start.width, start.height);
                window.apply(&start.full());
                assert_eq!(
                    window.render(&target).outcome,
                    Outcome::Full,
                    "{label}: the first frame"
                );
                let end = roomy(scale, clip, states[to], items);
                let mut delta = FrameDelta::new();
                for index in 1..4 {
                    end.write_row(&mut delta, index);
                }
                window.apply(&delta);
                // A delta that changes no pixel (a box away from every
                // record, a row moved where its box shows none of it) may
                // submit nothing; any other is drawn in damaged rects.
                let outcome = window.render(&target).outcome;
                let same = fresh[from] == fresh[to];
                assert!(
                    matches!(outcome, Outcome::Damaged(_))
                        || (same && outcome == Outcome::IdenticalComposite),
                    "{label}: drawn {outcome:?}, not in damaged rects"
                );
                let frame = read_image(&shared, &target);
                let differ = differing(frame.as_raw(), fresh[to].as_raw());
                let first = frame
                    .enumerate_pixels()
                    .find(|&(x, y, texel)| texel != fresh[to].get_pixel(x, y))
                    .map(|(x, y, texel)| (x, y, texel.0, fresh[to].get_pixel(x, y).0));
                assert_eq!(
                    differ, 0,
                    "{label}: the damaged frame differs from a fresh one in {differ} pixels, \
                     the first (x, y, damaged, fresh) {first:?}"
                );
            }
        }
    }
}

#[test]
fn quads_under_moved_clip_edges_draw_as_a_fresh_frame() {
    incremental("quads", &quads);
}

#[test]
fn shadows_under_moved_clip_edges_draw_as_a_fresh_frame() {
    incremental("shadows", &shadows);
}

#[test]
fn lines_under_moved_clip_edges_draw_as_a_fresh_frame() {
    incremental("lines", &lines);
}

/// A `RowKind::Clip` row clips quads and lines identically to an axis-aligned
/// viewport (matching `kui-oracle` and `assert_cut`), keeps fractional
/// translations unrounded (unlike `RowKind::Scroll`), and damages cleanly when
/// its edges move or when the clip row is removed via `FrameDelta::remove_row`.
#[test]
fn clip_kind_matches_oracle_and_damages_on_move_and_remove() {
    let shared = common::shared();
    for scale in SCALES {
        let width = (120.0 * scale) as u32;
        let height = (80.0 * scale) as u32;
        let mut scene = OracleScene::new(width, height, root_row(scale, 0.0, 0.0), palette());
        let mut clip =
            RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip).with_translation(0.35, -0.65);
        clip.params = [14.3, 10.4, 96.7, 64.6];
        let child = RowLocal::new(Some(RowIndex::new(1).expect("row 1")), RowKind::Opacity);
        scene.rows.extend([clip, child]);
        let r1 = RowIndex::new(1).expect("row 1");
        let r2 = RowIndex::new(2).expect("row 2");
        scene.push(vec![
            Item::Quad(QuadRec::new([4.0, 12.0, 42.0, 36.0], Paint::slot(1), r1)),
            Item::Quad(
                QuadRec::new([56.0, 40.0, 108.0, 74.0], Paint::slot(2), r2).with_radii([3.0; 4]),
            ),
            Item::Line(LineRec::new(
                [52.0, 4.0],
                [88.0, 30.0],
                2.0,
                Paint::slot(3),
                r2,
            )),
        ]);

        let cut = scene.render();
        let oracle = scene.oracle();
        let report = oracle.compare(&cut, OracleTolerance::LINE_ENDS);
        assert!(report.passed, "RowKind::Clip at {scale}x: {report}");

        let mut open_scene = OracleScene::new(width, height, root_row(scale, 0.0, 0.0), palette());
        let open_clip =
            RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip).with_translation(0.35, -0.65);
        open_scene.rows.extend([open_clip, child]);
        open_scene.segments = scene.segments.clone();
        let open = open_scene.render();
        let clip_box = resolve_rows(&scene.rows)[2].clip_box;
        assert_cut("RowKind::Clip", &open, &cut, clip_box, true);

        // Incremental move + stale write ignored + remove_row restores unclipped scene.
        let (mut window, target) = common::window(&shared, width, height);
        let mut init = scene.full();
        // Rewrite row 1 and row 2 at generation 2 so stale gen 1 writes are tested.
        init.write_row(kui_records::PropId::new(1, 2).expect("p1"), clip);
        init.write_row(kui_records::PropId::new(2, 2).expect("p2"), child);
        window.apply(&init);
        assert_eq!(window.render(&target).outcome, Outcome::Full);

        // Stale write at gen 1 is dropped, counted, and leaves IdenticalComposite.
        let mut stale = FrameDelta::new();
        stale.write_row(
            kui_records::PropId::new(1, 1).expect("p1"),
            RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip).with_translation(50.0, 50.0),
        );
        window.apply(&stale);
        assert_eq!(window.counters().stale_row_writes, 1);
        assert_eq!(
            window.render(&target).outcome,
            Outcome::IdenticalComposite,
            "stale write must not change the picture"
        );

        // Removing row 1 at gen 2 unclips row 1 and row 2 and resets row 1's translation.
        let mut rm = FrameDelta::new();
        rm.remove_row(kui_records::PropId::new(1, 2).expect("p1"));
        window.apply(&rm);
        let outcome = window.render(&target).outcome;
        assert!(
            matches!(outcome, Outcome::Damaged(_) | Outcome::Full),
            "remove_row must redraw: {outcome:?}"
        );
        let after_rm = read_image(&shared, &target);

        let mut fresh_after_rm =
            OracleScene::new(width, height, root_row(scale, 0.0, 0.0), palette());
        // Row 1 is IDENTITY (unwritten), row 2 has parent row 1 (also IDENTITY).
        fresh_after_rm
            .rows
            .extend([RowLocal::new(None, RowKind::Affine), child]);
        fresh_after_rm.segments = scene.segments.clone();
        let expected_after_rm = fresh_after_rm.render();
        assert_eq!(
            differing(after_rm.as_raw(), expected_after_rm.as_raw()),
            0,
            "remove_row at {scale}x must match a fresh window with row 1 removed"
        );
    }
}
