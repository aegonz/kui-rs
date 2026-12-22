//! Series ranges from `Props`: a plot row holds the box and the map, a
//! range goes up whole only for a new revision or a full frame, a settled
//! chart sends nothing, an unmount frees its ranges, and a broken rule is
//! loud.

use kui_core::cells::Local;
use kui_core::node::{MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::paint::Stroke;
use kui_core::phase::{Body, BuildCx, Config, PaintCx, Phases, PropsCx, Rd, StateId, lane};
use kui_core::range::{Area, Plot, PlotMap, Points, Revision};
use kui_core::slots::At;
use kui_records::{
    DeltaCapacity, FrameDelta, KindId, Paint, RANGE_MAX_POINTS, RowKind, Run, SeriesDrawRec,
};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 64,
    runs: 128,
    edits: 64,
    ids: 64,
};

kui_core::state! {
    struct ChartState {
        /// Which points the body shows: a new value is a new revision.
        data: Local<u8>,
        /// A change Props reads that leaves the points as they are.
        other: Local<u8>,
        /// A rule to break: 1 no plot, 2 a second plot row, 3 another base,
        /// 4 more points than a range holds, 5 other points under the
        /// revision sent, 6 x going backwards.
        misuse: Local<u8>,
        /// The node's row count: a change gives it a new block of rows.
        rows: Local<u8>,
        /// Not 0: the body skips its plot and its points.
        skip: Local<u8>,
        /// Not 0: the plot and its points move to [`REBASE`], the points'
        /// revision kept.
        rebase: Local<u8>,
        /// Not 0: the body sets its plot row and no points.
        bare: Local<u8>,
    }
}

struct Chart {
    st: StateId<ChartState>,
    rows_set: u8,
    shown: Option<(u8, Revision)>,
    points: Vec<[f32; 2]>,
    /// Writes the plot row only on a full frame or a new map, as the
    /// widgets write their rows.
    lazy: bool,
    /// The map last given to `set_plot`.
    plotted: Option<PlotMap>,
}

const BASE: [f32; 2] = [1000.0, 50.0];
const REBASE: [f32; 2] = [1000.0, 60.0];

fn map() -> PlotMap {
    PlotMap {
        rect: [10.0, 20.0, 210.0, 120.0],
        base: BASE,
        x: 1000.0..1100.0,
        y: 0.0..100.0,
    }
}

impl Body for Chart {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let rows = *rd.local(&rd.state(self.st).rows);
        if rows != self.rows_set {
            let node = cx.node();
            cx.set_rows(node, rows).expect("rows");
            self.rows_set = rows;
        }
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let state = rd.state(self.st);
        let data = *rd.local(&state.data);
        let _ = *rd.local(&state.other);
        let misuse = *rd.local(&state.misuse);
        if *rd.local(&state.skip) != 0 {
            return;
        }
        let revision = match self.shown {
            Some((shown, revision)) if shown == data => revision,
            _ => {
                self.points = (0..u32::from(data) * 3)
                    .map(|i| [i as f32, f32::from(data)])
                    .collect();
                let revision = Revision::next();
                self.shown = Some((data, revision));
                revision
            }
        };
        let plot = PlotMap {
            base: if *rd.local(&state.rebase) != 0 {
                REBASE
            } else {
                BASE
            },
            ..map()
        };
        let base = if misuse == 3 { [0.0, 0.0] } else { plot.base };
        if misuse != 1 && (!self.lazy || cx.full() || self.plotted.as_ref() != Some(&plot)) {
            cx.set_plot(0, &plot);
            self.plotted = Some(plot);
        }
        if *rd.local(&state.bare) != 0 {
            return;
        }
        let (long, other);
        let points: &[[f32; 2]] = match misuse {
            4 => {
                long = vec![[0.0; 2]; RANGE_MAX_POINTS as usize + 1];
                &long
            }
            5 => {
                other = self
                    .points
                    .iter()
                    .map(|&[x, y]| [x, y + 1.0])
                    .collect::<Vec<_>>();
                &other
            }
            6 => &[[1.0, 0.0], [0.0, 0.0]],
            _ => &self.points,
        };
        let row = if misuse == 2 {
            cx.set_plot(1, &map());
            1
        } else {
            0
        };
        cx.set_points(
            row,
            0,
            &Points {
                points,
                base,
                revision,
            },
        );
    }
}

fn chart(phases: &mut Phases) -> (NodeId, StateId<ChartState>) {
    chart_in(phases, false)
}

fn chart_in(phases: &mut Phases, overlay: bool) -> (NodeId, StateId<ChartState>) {
    mount_chart(phases, overlay, false)
}

fn mount_chart(phases: &mut Phases, overlay: bool, lazy: bool) -> (NodeId, StateId<ChartState>) {
    let root = phases.lease().root();
    mount_chart_under(phases, root, overlay, lazy)
}

fn mount_chart_under(
    phases: &mut Phases,
    parent: NodeId,
    overlay: bool,
    lazy: bool,
) -> (NodeId, StateId<ChartState>) {
    let mut lease = phases.lease();
    let st = lease.insert_state(|cx| ChartState {
        data: cx.local(1),
        other: cx.local(0),
        misuse: cx.local(0),
        rows: cx.local(2),
        skip: cx.local(0),
        rebase: cx.local(0),
        bare: cx.local(0),
    });
    let node = lease
        .mount(
            Some(parent),
            At::End,
            MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
                overlay,
                root: true,
            }),
            Chart {
                st,
                rows_set: 0,
                shown: None,
                points: Vec::new(),
                lazy,
                plotted: None,
            },
        )
        .expect("mounted");
    (node, st)
}

fn frame(phases: &mut Phases, full: bool, delta: &mut FrameDelta) -> bool {
    delta.reset();
    phases.frame(full, delta).shown
}

/// A full frame writes the range whole; Props run again with the
/// same revision (a change it reads, a whole pass) writes 0 point bytes;
/// a new revision writes it whole again.
#[test]
fn a_range_goes_up_whole_only_for_a_new_revision_or_a_full_frame() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (_, st) = chart(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    assert!(frame(&mut phases, true, &mut delta));
    assert_eq!(delta.ranges().len(), 1);
    let write = delta.ranges()[0];
    assert_eq!(write.count, 3);
    assert_eq!(write.base_y, BASE[1]);
    assert_eq!(
        delta.range_points(&write),
        [[0.0, 1.0], [1.0, 1.0], [2.0, 1.0]]
    );
    let plot = delta
        .rows()
        .iter()
        .find(|row| row.id == write.plot)
        .expect("the plot row is written");
    assert_eq!(plot.row.kind, RowKind::Clip as u32);
    assert_eq!(plot.row.params, map().rect);
    // x: 200 px for 100 units from the base at the box's left; y: 100 px
    // for 100 units, upward, the base (50) at 120 - 50.
    assert_eq!(plot.row.affine, [[2.0, 0.0], [0.0, -1.0], [10.0, 70.0]]);

    phases.lease().update(st, |s, m| s.other.set(m, 1));
    frame(&mut phases, false, &mut delta);
    assert!(delta.ranges().is_empty(), "same revision: nothing written");
    assert!(
        delta.rows().iter().all(|row| row.id != write.plot),
        "same map: the plot row is not written"
    );

    phases.lease().update(st, |_, m| m.request_props_pass());
    frame(&mut phases, false, &mut delta);
    assert!(
        delta.ranges().is_empty(),
        "a whole pass writes 0 point bytes"
    );

    frame(&mut phases, true, &mut delta);
    assert_eq!(delta.ranges().len(), 1, "a full frame writes it all");
    assert!(delta.rows().iter().any(|row| row.id == write.plot));

    phases.lease().update(st, |s, m| s.data.set(m, 2));
    frame(&mut phases, false, &mut delta);
    assert_eq!(delta.ranges().len(), 1);
    assert_eq!(delta.ranges()[0].id, write.id, "the same range");
    assert_eq!(delta.ranges()[0].count, 6);
}

/// A full frame whose Props body skips the chart leaves no range on the
/// drawing thread: the next call writes it again, with the revision last
/// sent.
#[test]
fn a_range_a_full_frame_skipped_is_written_again_with_its_revision() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (_, st) = chart(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    assert_eq!(delta.ranges().len(), 1);
    phases.lease().update(st, |s, m| s.skip.set(m, 1));
    frame(&mut phases, true, &mut delta);
    assert!(delta.ranges().is_empty(), "the body skipped the range");
    phases.lease().update(st, |s, m| s.skip.set(m, 0));
    frame(&mut phases, false, &mut delta);
    assert_eq!(delta.ranges().len(), 1, "the same revision, written again");
    assert_eq!(delta.ranges()[0].count, 3);
    phases.lease().update(st, |s, m| s.other.set(m, 1));
    frame(&mut phases, false, &mut delta);
    assert!(delta.ranges().is_empty(), "then the revision holds again");
}

/// A full frame whose Props body skips the chart leaves no plot row on the
/// drawing thread: the next call writes it again, with the map last sent.
#[test]
fn a_plot_row_a_full_frame_skipped_is_written_again_with_its_map() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (_, st) = chart(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    let plot = delta.ranges()[0].plot;
    let is_plot = |delta: &FrameDelta| {
        delta
            .rows()
            .iter()
            .any(|row| row.id == plot && row.row.params == map().rect)
    };
    assert!(is_plot(&delta));
    phases.lease().update(st, |s, m| s.skip.set(m, 1));
    frame(&mut phases, true, &mut delta);
    assert!(!is_plot(&delta), "the body skipped the plot row");
    phases.lease().update(st, |s, m| s.skip.set(m, 0));
    frame(&mut phases, false, &mut delta);
    assert!(is_plot(&delta), "the same map, written again");
    phases.lease().update(st, |s, m| s.other.set(m, 1));
    frame(&mut phases, false, &mut delta);
    assert!(!is_plot(&delta), "then the map holds again");
}

/// A chart that writes its plot row only on a full frame or a new map, as
/// the widgets write their rows, and skips a full frame: its series' next
/// call writes the plot row again, with the range, so the range never
/// draws under a row the drawing thread lost.
#[test]
fn a_plot_row_a_skipped_full_frame_left_behind_is_written_by_its_series() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (_, st) = mount_chart(&mut phases, false, true);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    let plot = delta.ranges()[0].plot;
    let is_plot = |delta: &FrameDelta| {
        delta
            .rows()
            .iter()
            .any(|row| row.id == plot && row.row.params == map().rect)
    };
    assert!(is_plot(&delta));
    phases.lease().update(st, |s, m| s.skip.set(m, 1));
    frame(&mut phases, true, &mut delta);
    assert!(!is_plot(&delta) && delta.ranges().is_empty(), "skipped");
    phases.lease().update(st, |s, m| s.skip.set(m, 0));
    frame(&mut phases, false, &mut delta);
    assert!(is_plot(&delta), "the series wrote the plot row again");
    assert_eq!(delta.ranges().len(), 1, "and the range");
    phases.lease().update(st, |s, m| s.other.set(m, 1));
    frame(&mut phases, false, &mut delta);
    assert!(
        !is_plot(&delta) && delta.ranges().is_empty(),
        "then both hold"
    );
}

/// A new base under the same revision writes the range again: its points
/// were taken off the old base, which the drawing thread would keep.
#[test]
fn a_range_given_a_new_base_under_its_revision_is_written_again() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (_, st) = chart(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    assert_eq!(delta.ranges()[0].base_y, BASE[1]);
    phases.lease().update(st, |s, m| s.rebase.set(m, 1));
    frame(&mut phases, false, &mut delta);
    assert_eq!(delta.ranges().len(), 1, "the same revision, a new base");
    assert_eq!(delta.ranges()[0].base_y, REBASE[1]);
    phases.lease().update(st, |s, m| s.other.set(m, 1));
    frame(&mut phases, false, &mut delta);
    assert!(delta.ranges().is_empty(), "then the base holds");
}

/// A new block of rows moves the plot row: the range goes up whole under
/// it, with no new revision and no misuse.
#[test]
fn a_new_block_of_rows_moves_the_range_to_the_new_plot_row() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (_, st) = chart(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    let first = delta.ranges()[0];
    phases.lease().update(st, |s, m| s.rows.set(m, 3));
    frame(&mut phases, false, &mut delta);
    assert_eq!(delta.ranges().len(), 1, "written under the new row");
    let moved = delta.ranges()[0];
    assert_eq!(moved.id, first.id);
    assert_ne!(moved.plot, first.plot);
    assert!(delta.rows().iter().any(|row| row.id == moved.plot));
    assert_eq!(phases.range_stats().misuse, 0);
}

/// A plot row left behind under an old row id does not hide a newer
/// plot under the same row index: a chart that moves to a new block of
/// rows and stops plotting keeps its old plot, another chart is given the
/// freed row index at a newer generation, and the first chart's unmount
/// leaves the second's plot found. The second chart sets its plot only on
/// a full frame or a new map, as the widgets do, so its next points find
/// the plot the table kept, not one set again in the same Props.
#[test]
fn an_old_plot_s_unmount_keeps_a_newer_plot_under_its_row_index() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (old, old_st) = chart(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    let old_plot = delta.ranges()[0].plot;
    phases.lease().update(old_st, |s, m| {
        s.skip.set(m, 1);
        s.rows.set(m, 3);
    });
    frame(&mut phases, false, &mut delta);
    let (_, new_st) = mount_chart(&mut phases, false, true);
    frame(&mut phases, false, &mut delta);
    let new_plot = delta.ranges()[0].plot;
    assert_eq!(
        (new_plot.index(), new_plot == old_plot),
        (old_plot.index(), false),
        "the freed row index comes back at a newer generation"
    );
    phases.lease().unmount(old).expect("unmounted");
    frame(&mut phases, false, &mut delta);
    phases.lease().update(new_st, |s, m| s.data.set(m, 2));
    frame(&mut phases, false, &mut delta);
    assert_eq!(delta.ranges().len(), 1, "the newer chart's points go up");
    assert_eq!(delta.ranges()[0].plot, new_plot);
    assert_eq!(phases.range_stats().misuse, 0);
}

/// A node whose rows go 2 -> 3 -> 2 while its Props skips its plot gets
/// its own row block back at a newer generation (a freed block of one
/// length is handed out again first). Its plot row index is the old
/// one, but its id is new: setting the plot again makes a new plot, its
/// clip row is written under the new id, and its points are written
/// under it. Were the old plot found by the index alone, it would stay
/// under the old id, no row would be written for the new one, and a later
/// plot set on another row would drop it (NoPlot on the next points).
#[test]
fn a_node_given_its_own_row_index_back_newer_sets_a_new_plot() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (_, st) = chart(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    let first = delta.ranges()[0].plot;
    phases.lease().update(st, |s, m| {
        s.skip.set(m, 1);
        s.rows.set(m, 3);
    });
    frame(&mut phases, false, &mut delta);
    phases.lease().update(st, |s, m| {
        s.rows.set(m, 2);
        s.skip.set(m, 0);
    });
    frame(&mut phases, false, &mut delta);
    let written: Vec<_> = delta.ranges().iter().map(|write| write.plot).collect();
    assert_eq!(written.len(), 1, "the range is written again: {written:?}");
    let plot = written[0];
    assert_eq!(
        (plot.index(), plot == first),
        (first.index(), false),
        "the same row index at a newer generation: {first:?} then {plot:?}"
    );
    assert!(
        delta
            .rows()
            .iter()
            .any(|write| write.id == plot && write.row.kind == RowKind::Clip as u32),
        "the new plot's clip row is written"
    );
    assert_eq!(phases.range_stats().misuse, 0);
}

/// A plot whose map has no area (an empty data range) writes its row with
/// opacity 0 and no box of its own: the drawing thread draws nothing under
/// it and its ranges damage nothing (kui-render's ranges tests start from
/// that row).
#[test]
fn an_empty_plot_s_row_is_hidden() {
    struct EmptyPlot {
        rows_set: bool,
    }
    impl Body for EmptyPlot {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            if !self.rows_set {
                let node = cx.node();
                cx.set_rows(node, 1).expect("rows");
                self.rows_set = true;
            }
        }

        fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
            cx.set_plot(
                0,
                &PlotMap {
                    x: 1000.0..1000.0,
                    ..map()
                },
            );
        }
    }
    let mut phases = Phases::new(Config::default(), || {}, ());
    let root = phases.lease().root();
    phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
                overlay: false,
                root: true,
            }),
            EmptyPlot { rows_set: false },
        )
        .expect("mounted");
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    let clips: Vec<_> = delta
        .rows()
        .iter()
        .filter(|write| write.row.kind == RowKind::Clip as u32)
        .map(|write| write.row.opacity)
        .collect();
    assert!(
        clips.contains(&0.0),
        "the empty plot's row is hidden: {clips:?}"
    );
}

/// A chart in the overlay band says so in its writes, so the drawing
/// thread marks the band changed; one in the content layer does not.
#[test]
fn a_range_write_says_whether_its_node_is_in_the_overlay_band() {
    for overlay in [false, true] {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let _ = chart_in(&mut phases, overlay);
        let mut delta = FrameDelta::with_capacity(CAP);
        frame(&mut phases, true, &mut delta);
        assert_eq!(delta.ranges()[0].in_band, overlay);
    }
}

/// A settled chart whose Props runs again (a change it reads that leaves
/// its points and map as they were) sends nothing and shows no frame.
#[test]
fn a_settled_chart_s_props_run_shows_no_frame() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (_, st) = chart(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    phases.lease().update(st, |s, m| s.other.set(m, 1));
    assert!(!frame(&mut phases, false, &mut delta), "nothing to show");
    assert!(delta.is_empty());
    assert_eq!(phases.range_stats().unchanged, 1, "its Props ran");
}

/// An unmount frees its range in the next frame, and
/// the index comes back at a newer generation.
#[test]
fn an_unmount_frees_the_range_and_its_index_comes_back_newer() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (node, _) = chart(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    let first = delta.ranges()[0].id;
    phases.lease().unmount(node).expect("unmounted");
    assert!(frame(&mut phases, false, &mut delta), "the free is shown");
    assert_eq!(delta.freed_ranges(), [first]);
    let _ = chart(&mut phases);
    frame(&mut phases, false, &mut delta);
    let again = delta.ranges()[0].id;
    assert_eq!(again.index(), first.index());
    assert!(again.generation() > first.generation());
}

/// A window with no chart never looks at the range table: its frames,
/// full or not, flush nothing. A chart opens it; once the chart is gone and
/// its free has gone out, the table is closed again.
#[test]
fn a_chart_free_frame_touches_no_range_list() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut delta = FrameDelta::with_capacity(CAP);
    for full in [true, false, false, true] {
        frame(&mut phases, full, &mut delta);
    }
    assert_eq!(phases.range_stats().flushes, 0, "no chart: no flush");
    let (node, _) = chart(&mut phases);
    frame(&mut phases, true, &mut delta);
    frame(&mut phases, false, &mut delta);
    let open = phases.range_stats().flushes;
    assert_eq!(open, 2, "a chart: each frame flushes");
    phases.lease().unmount(node).expect("unmounted");
    frame(&mut phases, false, &mut delta);
    assert_eq!(delta.freed_ranges().len(), 1, "the free goes out");
    let closed = phases.range_stats().flushes;
    assert_eq!(
        closed,
        open + 1,
        "the frame after the unmount flushes the free"
    );
    for full in [false, true, false] {
        frame(&mut phases, full, &mut delta);
    }
    assert_eq!(
        phases.range_stats().flushes,
        closed,
        "the table is closed again"
    );
}

/// A plot row with no range yet opens the table as a range does: its
/// frames look at it (a full frame there moves the rows the next call
/// writes again), and its unmount closes the table.
#[test]
fn a_plot_row_with_no_range_opens_the_table() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (node, st) = chart(&mut phases);
    phases.lease().update(st, |s, m| s.bare.set(m, 1));
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    assert!(delta.ranges().is_empty(), "no range");
    assert!(
        delta.rows().iter().any(|row| row.row.params == map().rect),
        "the plot row"
    );
    assert_eq!(phases.range_stats().flushes, 1, "the frame looked");
    phases.lease().unmount(node).expect("unmounted");
    frame(&mut phases, false, &mut delta);
    frame(&mut phases, true, &mut delta);
    assert_eq!(phases.range_stats().flushes, 1, "the unmount closed it");
}

/// A plot's affine is worked in `f64`: with data x near 1.7e9 (seconds
/// since 1970) and the base near it, points stored less the base land
/// within 0.01 px of their exact place when the shader maps them in `f32`.
#[test]
fn a_plot_s_affine_places_far_data_within_a_hundredth_of_a_pixel() {
    let start = 1_700_000_000.0_f64;
    let map = PlotMap {
        rect: [10.0, 20.0, 810.0, 420.0],
        // 1.7e9 is a multiple of 128: an f32 holds it exactly.
        base: [1_700_000_000.0, 0.0],
        x: start + 0.5..start + 3600.5,
        y: -1.0..1.0,
    };
    let [[kx, _], _, [tx, _]] = map.affine().expect("a box and data");
    for t in [0.5, 1.25, 1800.75, 3599.0, 3600.5] {
        // What a series stores, and what the shader computes from it.
        let point = (start + t - f64::from(map.base[0])) as f32;
        let x = kx * point + tx;
        let exact = 10.0 + (t - 0.5) / 3600.0 * 800.0;
        assert!(
            (f64::from(x) - exact).abs() < 0.01,
            "t {t}: {x} for {exact}"
        );
    }
}

/// A node that draws nothing.
struct Plain;

impl Body for Plain {}

/// A plain node under `parent`.
fn plain(phases: &mut Phases, parent: NodeId) -> NodeId {
    phases
        .lease()
        .mount(
            Some(parent),
            At::End,
            MountSpec::new(NodeKind::new(2)),
            Plain,
        )
        .expect("mounted")
}

/// An unmount frees the ranges of every node of the subtree it removes,
/// however deep (a chart one level under the removed node, and a chart
/// under that chart), and keeps a sibling chart's: its range stays live and
/// is not written again.
#[test]
fn an_unmount_frees_the_ranges_under_the_removed_node_and_no_other() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let root = phases.lease().root();
    let panel = plain(&mut phases, root);
    let (inner, _) = mount_chart_under(&mut phases, panel, false, false);
    let _deep = mount_chart_under(&mut phases, inner, false, false);
    let (_, sibling) = chart(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    let written: Vec<_> = delta.ranges().iter().map(|write| write.id).collect();
    assert_eq!(written.len(), 3);
    assert_eq!(phases.range_stats().live, 3);

    phases.lease().unmount(panel).expect("unmounted");
    assert!(frame(&mut phases, false, &mut delta), "the free is shown");
    let freed = delta.freed_ranges().to_vec();
    assert_eq!(freed.len(), 2, "the inner and the deep chart's");
    assert!(freed.iter().all(|id| written.contains(id)));
    assert!(
        delta.ranges().is_empty(),
        "the sibling is not written again"
    );
    assert_eq!(phases.range_stats().live, 1, "the sibling's stays live");

    // The sibling's range is still its own: a new revision writes it
    // under the id it had.
    phases.lease().update(sibling, |s, m| s.data.set(m, 2));
    frame(&mut phases, false, &mut delta);
    assert_eq!(delta.ranges().len(), 1);
    let kept = delta.ranges()[0].id;
    assert!(written.contains(&kept) && !freed.contains(&kept));
}

/// A window with a chart takes its delta's range room on every frame,
/// one that writes no range too: that delta then folds a later frame's
/// range write with no overflow.
#[test]
fn a_frame_that_writes_no_range_leaves_room_to_fold_one() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (_, st) = chart(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    // A frame with nothing new: no range written, in a fresh shell.
    let mut quiet = FrameDelta::with_capacity(CAP);
    frame(&mut phases, false, &mut quiet);
    assert!(quiet.ranges().is_empty());
    phases.lease().update(st, |s, m| s.data.set(m, 2));
    let mut newer = FrameDelta::with_capacity(CAP);
    frame(&mut phases, false, &mut newer);
    assert_eq!(newer.ranges().len(), 1);
    let report = quiet.absorb_newer(&newer);
    assert!(
        !report.overflowed,
        "the quiet frame's shell held range room"
    );
    assert_eq!(quiet.ranges().len(), 1);
}

/// The painted chart's plot box: 208 points wide, a whole number of
/// 16-column chunks at any whole scale, so a chunk count that leaves out
/// the box's fractional first column shows.
const PAINTED_RECT: [f32; 4] = [10.0, 20.0, 218.0, 120.0];

/// A chart that paints its series: a line of range 0 and an area of
/// range 1 in its plot, whose points its Props sets.
struct Painted {
    rows_set: bool,
    points: Vec<[f32; 2]>,
    revision: Revision,
    rect: [f32; 4],
}

impl Body for Painted {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if !self.rows_set {
            let node = cx.node();
            cx.set_rows(node, 1).expect("rows");
            self.rows_set = true;
        }
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let plot = Plot {
            row: 0,
            rect: self.rect,
        };
        cx.series_line(plot, 0, Stroke::new(2.0), Paint::slot(1));
        cx.series_area(
            plot,
            1,
            Area::new(0.0, Paint::slot(2)).line(Stroke::new(1.0), Paint::slot(1)),
        );
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        cx.set_plot(
            0,
            &PlotMap {
                rect: self.rect,
                ..map()
            },
        );
        for slot in 0..2 {
            cx.set_points(
                0,
                slot,
                &Points {
                    points: &self.points,
                    base: BASE,
                    revision: self.revision,
                },
            );
        }
    }
}

fn painted(phases: &mut Phases) -> NodeId {
    painted_in(phases, PAINTED_RECT)
}

/// A painted chart whose plot box is `rect`.
fn painted_in(phases: &mut Phases, rect: [f32; 4]) -> NodeId {
    let mut lease = phases.lease();
    let root = lease.root();
    lease
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(3)).segment(SegmentSpec {
                overlay: false,
                root: true,
            }),
            Painted {
                rows_set: false,
                points: vec![[0.0, 1.0], [1.0, 2.0]],
                revision: Revision::next(),
                rect,
            },
        )
        .expect("mounted")
}

/// A chart's first frame paints each series as a run of its own under
/// its plot row, one record per 16 device columns of the plot's box (208
/// points at scale 2: `ceil((416 + 1) / 16)` = 27), its line as wide as
/// its stroke at that scale, naming the range Props writes in the same
/// frame; the line's run is of the line class, and the area's (a line on
/// top) of the general one.
#[test]
fn a_chart_s_first_frame_paints_each_series_under_the_range_props_writes() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(800, 600, 2.0);
    let _ = painted(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    let written: Vec<_> = delta.ranges().iter().map(|write| write.id).collect();
    assert_eq!(written.len(), 2);
    let plot = delta.ranges()[0].plot;
    let runs: Vec<_> = delta
        .segments()
        .iter()
        .flat_map(|segment| delta.runs_of(segment))
        .filter(|run| run.kind == KindId::SeriesDraw)
        .collect();
    assert_eq!(runs.len(), 2, "one run a series");
    let classes: Vec<u8> = runs.iter().map(|run| run.flags).collect();
    assert_eq!(
        classes,
        [Run::SERIES_LINE, 0],
        "a line, and an area with a line on top (the general class)"
    );
    for ((run, slot), width) in runs.iter().zip(0..).zip([4.0, 2.0]) {
        assert_eq!(run.row, plot.index(), "drawn in the plot row");
        let draws = delta
            .run_records::<SeriesDrawRec>(run)
            .expect("series records");
        let chunks: Vec<u32> = draws.iter().map(|draw| draw.chunk).collect();
        assert_eq!(chunks, (0..27).collect::<Vec<_>>());
        assert!(draws.iter().all(|draw| draw.range == written[slot].index()));
        assert!(draws.iter().all(|draw| draw.width == width), "slot {slot}");
    }
    assert_eq!(phases.range_stats().paint_lookups, 2);
    assert_eq!(phases.range_stats().live, 2);
}

/// A plot box of any finite width records a bounded count: one record per
/// 16 columns of at most 16,384 device pixels (1,025), so a huge box
/// neither aborts on its room nor wraps the scratch's length.
#[test]
fn a_huge_plot_box_records_a_bounded_count() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(800, 600, 2.0);
    let _ = painted_in(&mut phases, [0.0, 0.0, 1e30, 100.0]);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    let counts: Vec<usize> = delta
        .segments()
        .iter()
        .flat_map(|segment| delta.runs_of(segment))
        .filter(|run| run.kind == KindId::SeriesDraw)
        .map(|run| {
            delta
                .run_records::<SeriesDrawRec>(run)
                .expect("series records")
                .len()
        })
        .collect();
    assert_eq!(counts, [1_025, 1_025], "one run a series");
    assert_eq!(phases.range_stats().misuse, 0);
}

/// A node that paints a quad and a line, in a segment of its own.
struct Filled;

impl Body for Filled {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.fill_rect([0.0, 0.0, 40.0, 20.0], Paint::slot(1));
        cx.draw_hairline([0.0, 10.0], [40.0, 10.0], Paint::slot(2));
    }
}

/// A painting segment root under `parent`.
fn filled(phases: &mut Phases, parent: NodeId) -> NodeId {
    phases
        .lease()
        .mount(
            Some(parent),
            At::End,
            MountSpec::new(NodeKind::new(4)).segment(SegmentSpec {
                overlay: false,
                root: true,
            }),
            Filled,
        )
        .expect("mounted")
}

/// A window with no chart never looks a range up when it paints, and
/// never looks at the range table: its segments paint quads and lines,
/// and the table counts no lookup, no live range and no flush.
#[test]
fn a_window_with_no_chart_paints_with_no_range_lookup() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let root = phases.lease().root();
    let panel = filled(&mut phases, root);
    let _ = filled(&mut phases, panel);
    let mut delta = FrameDelta::with_capacity(CAP);
    for full in [true, false, true] {
        frame(&mut phases, full, &mut delta);
    }
    let runs = delta
        .segments()
        .iter()
        .map(|segment| delta.runs_of(segment).len())
        .sum::<usize>();
    assert!(runs >= 2, "the segments painted: {runs} runs");
    let stats = phases.range_stats();
    assert_eq!((stats.paint_lookups, stats.live, stats.flushes), (0, 0, 0));
}

/// A broken rule panics in a debug build (a release build counts
/// it and writes nothing).
#[cfg(debug_assertions)]
mod misuse {
    use super::*;

    fn break_rule(rule: u8) {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let (_, st) = chart(&mut phases);
        let mut delta = FrameDelta::with_capacity(CAP);
        frame(&mut phases, true, &mut delta);
        phases.lease().update(st, |s, m| s.misuse.set(m, rule));
        frame(&mut phases, false, &mut delta);
    }

    #[test]
    #[should_panic(expected = "breaks a series range rule: NoPlot")]
    fn points_without_a_plot_row() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let (_, st) = chart(&mut phases);
        phases.lease().update(st, |s, m| s.misuse.set(m, 1));
        let mut delta = FrameDelta::with_capacity(CAP);
        frame(&mut phases, true, &mut delta);
    }

    #[test]
    #[should_panic(expected = "breaks a series range rule: OtherPlot")]
    fn a_second_plot_row() {
        break_rule(2);
    }

    #[test]
    #[should_panic(expected = "breaks a series range rule: OtherBase")]
    fn another_base() {
        break_rule(3);
    }

    #[test]
    #[should_panic(expected = "breaks a series range rule: TooLong")]
    fn more_points_than_a_range_holds() {
        break_rule(4);
    }

    #[test]
    #[should_panic(expected = "sends other points under revision")]
    fn other_points_under_the_revision_sent() {
        break_rule(5);
    }

    #[test]
    #[should_panic(expected = "whose x goes backwards")]
    fn points_whose_x_goes_backwards() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let (_, st) = chart(&mut phases);
        phases.lease().update(st, |s, m| s.misuse.set(m, 6));
        let mut delta = FrameDelta::with_capacity(CAP);
        frame(&mut phases, true, &mut delta);
    }
}

/// In a release build a broken rule is counted and empties the range, so
/// the series draws nothing; the next call that keeps the rules writes it
/// whole again.
#[cfg(not(debug_assertions))]
#[test]
fn a_broken_rule_is_counted_and_empties_the_range() {
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (_, st) = chart(&mut phases);
    phases.lease().update(st, |s, m| s.misuse.set(m, 1));
    frame(&mut phases, true, &mut delta);
    assert!(delta.ranges().is_empty(), "no plot row: nothing written");
    assert_eq!(phases.range_stats().misuse, 1);

    let mut phases = Phases::new(Config::default(), || {}, ());
    let (_, st) = chart(&mut phases);
    frame(&mut phases, true, &mut delta);
    let id = delta.ranges()[0].id;
    // The first broken rule empties the range; the second finds it empty.
    for (rule, count, emptied) in [(2, 1, true), (3, 2, false)] {
        phases.lease().update(st, |s, m| {
            s.misuse.set(m, rule);
            s.data.set(m, rule);
        });
        frame(&mut phases, false, &mut delta);
        let counts: Vec<_> = delta.ranges().iter().map(|w| (w.id, w.count)).collect();
        let want = if emptied { vec![(id, 0)] } else { vec![] };
        assert_eq!(counts, want, "rule {rule}");
        assert_eq!(phases.range_stats().misuse, count);
    }
    phases.lease().update(st, |s, m| s.misuse.set(m, 0));
    frame(&mut phases, false, &mut delta);
    let counts: Vec<_> = delta.ranges().iter().map(|w| (w.id, w.count)).collect();
    assert_eq!(counts, [(id, 9)], "kept rules write it whole");
}

/// The ranges a [`Wide`] chart sets: one per slot.
const WIDE_SLOTS: u8 = 100;

/// A chart of [`WIDE_SLOTS`] series of two points each, set once.
struct Wide {
    rows_set: bool,
    revision: Revision,
}

impl Body for Wide {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if !self.rows_set {
            let node = cx.node();
            cx.set_rows(node, 1).expect("rows");
            self.rows_set = true;
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        cx.set_plot(0, &map());
        for slot in 0..WIDE_SLOTS {
            cx.set_points(
                0,
                slot,
                &Points {
                    points: &[[0.0, 1.0], [1.0, 2.0]],
                    base: BASE,
                    revision: self.revision,
                },
            );
        }
    }
}

/// Advisory instruction row: the frame that unmounts one small node with
/// no range, in a window whose charts hold 10,000 ranges (100 charts of
/// 100). Its cost follows the nodes the unmount removes, not the window's
/// ranges. Prints the calling thread's instructions per unmount frame;
/// asserts nothing (no machine-dependent bound). The same test, with the
/// same text, builds at a base whose unmount reads every range, for a
/// before and after read in a quiet window.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "timed: run with --release --ignored --nocapture --test-threads=1"]
fn an_unmount_beside_ten_thousand_ranges_frame_bench() {
    use kui_counters::cpu::CpuReading;
    use std::hint::black_box;

    const CHARTS: usize = 100;
    const WARM: u64 = 50;
    const MEAS: u64 = 400;

    let mut phases = Phases::new(Config::default(), || {}, ());
    let root = phases.lease().root();
    for _ in 0..CHARTS {
        let mut lease = phases.lease();
        lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(4)).segment(SegmentSpec {
                    overlay: false,
                    root: true,
                }),
                Wide {
                    rows_set: false,
                    revision: Revision::next(),
                },
            )
            .expect("mounted");
    }
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 4 << 20,
        segments: CHARTS + 16,
        runs: 2 * CHARTS + 16,
        edits: 4 * CHARTS * usize::from(WIDE_SLOTS),
        ids: 4 * CHARTS * usize::from(WIDE_SLOTS),
    });
    phases.frame(true, &mut delta);
    delta.reset();
    assert_eq!(
        phases.range_stats().live as usize,
        CHARTS * usize::from(WIDE_SLOTS)
    );
    let mut total = 0;
    for round in 0..WARM + MEAS {
        let leaf = plain(&mut phases, root);
        black_box(phases.frame(false, &mut delta));
        delta.reset();
        let start = CpuReading::start();
        phases.lease().unmount(leaf).expect("unmounted");
        black_box(phases.frame(false, &mut delta));
        let spent = CpuReading::end().since(start).thread_instructions;
        delta.reset();
        if round >= WARM {
            total += spent;
        }
    }
    assert_eq!(
        phases.range_stats().live as usize,
        CHARTS * usize::from(WIDE_SLOTS)
    );
    println!(
        "[insn] core ranges unmount_beside_10k: {} instructions/frame (thread, {MEAS} frames)",
        total / MEAS
    );
}

kui_core::state! {
    struct TwoRowsState {
        /// The plot row Paint draws range 0 under.
        paint_row: Local<u8>,
        /// The node's row count: a change gives it a new block of rows.
        rows: Local<u8>,
    }
}

/// A chart with two plot rows: Props writes range 0 under row 0, and Paint
/// draws it under the row its state names.
struct TwoRows {
    st: StateId<TwoRowsState>,
    rows_set: u8,
    revision: Revision,
}

impl Body for TwoRows {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let rows = *rd.local(&rd.state(self.st).rows);
        if rows != self.rows_set {
            let node = cx.node();
            cx.set_rows(node, rows).expect("rows");
            self.rows_set = rows;
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let state = rd.state(self.st);
        let _ = *rd.local(&state.rows);
        let plot = Plot {
            row: usize::from(*rd.local(&state.paint_row)),
            rect: PAINTED_RECT,
        };
        cx.series_line(plot, 0, Stroke::new(2.0), Paint::slot(1));
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let _ = *rd.local(&rd.state(self.st).rows);
        let plot = PlotMap {
            rect: PAINTED_RECT,
            ..map()
        };
        cx.set_plot(0, &plot);
        cx.set_plot(1, &plot);
        cx.set_points(
            0,
            0,
            &Points {
                points: &[[0.0, 1.0], [1.0, 2.0]],
                base: BASE,
                revision: self.revision,
            },
        );
    }
}

/// A [`TwoRows`] chart whose Paint starts under `paint_row`.
fn two_rows(paint_row: u8) -> (Phases, StateId<TwoRowsState>) {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let st = {
        let mut lease = phases.lease();
        let root = lease.root();
        let st = lease.insert_state(|cx| TwoRowsState {
            paint_row: cx.local(paint_row),
            rows: cx.local(2),
        });
        lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(4)).segment(SegmentSpec {
                    overlay: false,
                    root: true,
                }),
                TwoRows {
                    st,
                    rows_set: 0,
                    revision: Revision::next(),
                },
            )
            .expect("mounted");
        st
    };
    (phases, st)
}

/// The series runs a frame painted.
fn series_runs(delta: &FrameDelta) -> usize {
    delta
        .segments()
        .iter()
        .flat_map(|segment| delta.runs_of(segment))
        .filter(|run| run.kind == KindId::SeriesDraw)
        .count()
}

/// Paint runs before Props in a frame, so after the node's rows are given
/// a new block, Paint finds its range under a row of the old block. That
/// breaks no rule: the node no longer has the row, and Props writes the
/// range under the new one in the same frame.
#[test]
fn a_series_painted_after_new_rows_breaks_no_rule() {
    let (mut phases, st) = two_rows(0);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    assert_eq!(series_runs(&delta), 1);
    phases.lease().update(st, |s, m| s.rows.set(m, 3));
    frame(&mut phases, false, &mut delta);
    assert_eq!(phases.range_stats().misuse, 0);
    assert_eq!(series_runs(&delta), 1, "the series still draws");
    assert_eq!(delta.ranges().len(), 1, "written again under the new row");
}

/// One range draws under one plot row, whichever of Paint and Props made
/// it.
#[cfg(debug_assertions)]
mod other_plot {
    use super::*;

    #[test]
    #[should_panic(expected = "breaks a series range rule: OtherPlot")]
    fn painted_under_another_row_than_props_wrote() {
        let (mut phases, st) = two_rows(0);
        let mut delta = FrameDelta::with_capacity(CAP);
        frame(&mut phases, true, &mut delta);
        phases.lease().update(st, |s, m| s.paint_row.set(m, 1));
        frame(&mut phases, false, &mut delta);
    }

    #[test]
    #[should_panic(expected = "breaks a series range rule: OtherPlot")]
    fn written_under_another_row_than_paint_drew() {
        let (mut phases, _) = two_rows(1);
        let mut delta = FrameDelta::with_capacity(CAP);
        frame(&mut phases, true, &mut delta);
    }
}

/// In a release build a series painted under another plot row than its
/// range's is counted and draws nothing.
#[cfg(not(debug_assertions))]
#[test]
fn a_series_painted_under_another_row_is_counted_and_draws_nothing() {
    let (mut phases, st) = two_rows(0);
    let mut delta = FrameDelta::with_capacity(CAP);
    frame(&mut phases, true, &mut delta);
    phases.lease().update(st, |s, m| s.paint_row.set(m, 1));
    frame(&mut phases, false, &mut delta);
    assert_eq!(phases.range_stats().misuse, 1);
    assert_eq!(series_runs(&delta), 0);
}

/// A series too dense for its pixel columns: one whose column, as the
/// series shader reads it, may hold more segments than the shader reads
/// (`SeriesDrawRec::COLUMN_SEGMENTS`, 4,096). A debug build panics; a
/// release build counts it (`RangeStats::dense`) and still writes and
/// draws it. A plot 200 points wide at scale 1, its map 1:1 at first, and
/// 4,400 points with 4,096 in a row spanning `span` / 1,000 of x: a 2 px
/// line reaches 6 px a column, an area with no line 4 px.
mod dense {
    use super::*;

    kui_core::state! {
        struct DenseState {
            /// 1,000 times the x that 4,096 points in a row span.
            span: Local<u16>,
            /// The x the plot shows, from 0.
            extent: Local<u16>,
            /// 10 times the line's width.
            width: Local<u8>,
            /// Not 0: an area with no line instead of the line.
            area: Local<u8>,
            /// Not 0: a second line (range 1) under the same plot, its
            /// points the first's as they were drawn at first, never sent
            /// again with another revision.
            second: Local<u8>,
            /// Not 0: Props asks for a Paint after it, in the same frame.
            repaint: Local<u8>,
            /// Bit `n`: Paint draws no line `n`. Props does not read it, and
            /// sends the hidden line's points as before.
            hidden: Local<u8>,
            /// As `hidden`, but Paint learns it from Props, which asks for
            /// a Paint after it, in the same frame.
            late_hidden: Local<u8>,
            /// The node's row count: a change gives it a new block of rows.
            rows: Local<u8>,
            /// Not 0: 10 times the width of a second draw of the first
            /// line, under it.
            halo: Local<u8>,
            /// Not 0: Props sends no points, as a body must not.
            silent: Local<u8>,
        }
    }

    const RECT: [f32; 4] = [0.0, 0.0, 200.0, 100.0];
    const POINTS: usize = 4400;

    struct Dense {
        st: StateId<DenseState>,
        rows_set: u8,
        /// `late_hidden` as Props last read it.
        late_hidden: u8,
        shown: Option<(u16, Revision)>,
        points: Vec<[f32; 2]>,
        /// The second line's points and their one revision.
        kept: Option<(Vec<[f32; 2]>, Revision)>,
    }

    impl Body for Dense {
        fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let rows = *rd.local(&rd.state(self.st).rows);
            if rows != self.rows_set {
                let node = cx.node();
                cx.set_rows(node, rows).expect("rows");
                self.rows_set = rows;
            }
        }

        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let state = rd.state(self.st);
            let plot = Plot { row: 0, rect: RECT };
            if *rd.local(&state.area) != 0 {
                cx.series_area(plot, 0, Area::new(0.0, Paint::slot(2)));
            } else {
                let width = f32::from(*rd.local(&state.width)) / 10.0;
                let hidden = *rd.local(&state.hidden) | self.late_hidden;
                let halo = f32::from(*rd.local(&state.halo)) / 10.0;
                if halo > 0.0 {
                    cx.series_line(plot, 0, Stroke::new(halo), Paint::slot(2));
                }
                if hidden & 1 == 0 {
                    cx.series_line(plot, 0, Stroke::new(width), Paint::slot(1));
                }
                if *rd.local(&state.second) != 0 && hidden & 2 == 0 {
                    cx.series_line(plot, 1, Stroke::new(width), Paint::slot(3));
                }
            }
        }

        fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
            let state = rd.state(self.st);
            let span = *rd.local(&state.span);
            let extent = f64::from(*rd.local(&state.extent));
            let late_hidden = *rd.local(&state.late_hidden);
            if *rd.local(&state.repaint) != 0 || late_hidden != self.late_hidden {
                self.late_hidden = late_hidden;
                cx.request_paint();
            }
            cx.set_plot(
                0,
                &PlotMap {
                    rect: RECT,
                    base: [0.0, 0.0],
                    x: 0.0..extent,
                    y: 0.0..1.0,
                },
            );
            if *rd.local(&state.silent) != 0 {
                return;
            }
            let revision = match self.shown {
                Some((shown, revision)) if shown == span => revision,
                _ => {
                    let step = f32::from(span) / 1000.0 / 4095.0;
                    self.points = (0..POINTS).map(|i| [i as f32 * step, 0.5]).collect();
                    let revision = Revision::next();
                    self.shown = Some((span, revision));
                    revision
                }
            };
            cx.set_points(
                0,
                0,
                &Points {
                    points: &self.points,
                    base: [0.0, 0.0],
                    revision,
                },
            );
            if *rd.local(&state.second) != 0 {
                let (points, revision) = self
                    .kept
                    .get_or_insert_with(|| (self.points.clone(), Revision::next()));
                cx.set_points(
                    0,
                    1,
                    &Points {
                        points,
                        base: [0.0, 0.0],
                        revision: *revision,
                    },
                );
            }
        }
    }

    /// A drawn chart: 4,096 points in a row span `span` / 1,000, and an
    /// area with no line when `area`.
    fn drawn(span: u16, area: bool) -> (Phases, StateId<DenseState>, FrameDelta) {
        drawn_with(span, area, false)
    }

    /// [`drawn`], with a second line under the same plot when `second`.
    fn drawn_with(
        span: u16,
        area: bool,
        second: bool,
    ) -> (Phases, StateId<DenseState>, FrameDelta) {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(400, 200, 1.0);
        let st = chart(&mut phases, span, area, second);
        let mut delta = room();
        frame(&mut phases, true, &mut delta);
        assert_eq!(
            delta.ranges().len(),
            1 + usize::from(second),
            "the points went up"
        );
        assert_eq!(phases.range_stats().dense, 0, "not dense at first");
        (phases, st, delta)
    }

    fn room() -> FrameDelta {
        FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 1 << 20,
            ..CAP
        })
    }

    /// Mounts a chart: its state.
    fn chart(phases: &mut Phases, span: u16, area: bool, second: bool) -> StateId<DenseState> {
        let mut lease = phases.lease();
        let st = lease.insert_state(|cx| DenseState {
            span: cx.local(span),
            extent: cx.local(200),
            width: cx.local(20),
            area: cx.local(u8::from(area)),
            second: cx.local(u8::from(second)),
            repaint: cx.local(0),
            hidden: cx.local(0),
            late_hidden: cx.local(0),
            rows: cx.local(1),
            halo: cx.local(0),
            silent: cx.local(0),
        });
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(4)).segment(SegmentSpec {
                    overlay: false,
                    root: true,
                }),
                Dense {
                    st,
                    rows_set: 0,
                    late_hidden: 0,
                    shown: None,
                    points: Vec::new(),
                    kept: None,
                },
            )
            .expect("mounted");
        st
    }

    /// In a release build (a debug build panicked before): the series was
    /// counted, and its points were written whole all the same.
    fn counted(phases: &Phases, delta: &FrameDelta, wrote: bool) {
        assert!(phases.range_stats().dense > 0, "counted as too dense");
        let counts: Vec<_> = delta.ranges().iter().map(|w| w.count).collect();
        let want = if wrote { vec![POINTS as u32] } else { vec![] };
        assert_eq!(counts, want, "written as they are");
    }

    /// 4,096 points in a row over 6.03 px under a 2 px line's 6 px reach,
    /// and over 4.03 px under an area's 4 px: every column fits, frame
    /// after frame, and nothing is counted.
    #[test]
    fn a_series_just_under_the_limit_draws() {
        for (span, area) in [(6030, false), (4030, true)] {
            let (mut phases, st, mut delta) = drawn(span, area);
            phases.lease().update(st, |s, m| s.extent.set(m, 199));
            frame(&mut phases, false, &mut delta);
            frame(&mut phases, true, &mut delta);
            assert_eq!(phases.range_stats().dense, 0);
        }
    }

    /// New points, 4,096 of them within 5.8 px (about 700 a pixel): stopped
    /// once the frame's Props are done.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn denser_points() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| s.span.set(m, 5800));
        frame(&mut phases, false, &mut delta);
        counted(&phases, &delta, true);
    }

    /// The same points under a map that shows 210 x over the 200 px: the
    /// 6.2 x are 5.9 px, and the plot's new map stops them, once the
    /// frame's Props are done. In a release build one finding is counted
    /// once, frames that change nothing check nothing again, and the next
    /// such zoom is another finding.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn a_map_that_shows_more_x() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| s.extent.set(m, 210));
        frame(&mut phases, false, &mut delta);
        counted(&phases, &delta, false);
        assert_eq!(phases.range_stats().dense, 1, "one finding, one count");
        frame(&mut phases, false, &mut delta);
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 1, "not checked again");
        assert_eq!(phases.recheck_paint(), []);
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 1, "nor by a test's re-check");
        // Zoomed in and out once more: another finding.
        for extent in [200, 210] {
            phases.lease().update(st, |s, m| s.extent.set(m, extent));
            frame(&mut phases, false, &mut delta);
        }
        assert_eq!(phases.range_stats().dense, 2, "the next zoom's");
    }

    /// A map that shows 10 times more x, and the points thinned again for
    /// it in the same Props run (`set_plot` first, then `set_points`, as
    /// their docs ask): 4,096 of the new points in a row span 62 x, 6.2
    /// px under the new map. The old points under the new map (0.62 px)
    /// are never drawn, so nothing is stopped or counted. The same for a
    /// zoom in by 10 with the points thinned for it (0.62 x, 6.2 px).
    #[test]
    fn a_new_map_and_points_thinned_for_it_in_one_run() {
        for (extent, span) in [(2000, 62_000), (20, 620)] {
            let (mut phases, st, mut delta) = drawn(6200, false);
            phases.lease().update(st, |s, m| {
                s.extent.set(m, extent);
                s.span.set(m, span);
            });
            frame(&mut phases, false, &mut delta);
            let counts: Vec<_> = delta.ranges().iter().map(|w| w.count).collect();
            assert_eq!(counts, vec![POINTS as u32], "the new points went up");
            assert_eq!(phases.range_stats().dense, 0, "extent {extent}");
            frame(&mut phases, true, &mut delta);
            assert_eq!(phases.range_stats().dense, 0, "extent {extent}, full");
        }
    }

    /// A map that shows 10 times more x, and points thinned for it that
    /// are still too dense (4,096 in a row span 58 x, 5.8 px under the
    /// new map): stopped, and counted once in a release build.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn a_new_map_and_points_still_too_dense_for_it() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| {
            s.extent.set(m, 2000);
            s.span.set(m, 58_000);
        });
        frame(&mut phases, false, &mut delta);
        counted(&phases, &delta, true);
        assert_eq!(phases.range_stats().dense, 1, "one finding, one count");
    }

    /// Two lines under one plot, and a map that shows 10 times more x:
    /// the first is thinned for it in the same run (6.2 px), the second
    /// keeps its points (0.62 px). The write of the first answers its own
    /// check only: the second is stopped once the frame's Props are done,
    /// and counted once in a release build.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "series range 1 is too dense for its pixel columns")
    )]
    fn a_new_map_with_one_of_two_series_thinned_for_it() {
        let (mut phases, st, mut delta) = drawn_with(6200, false, true);
        phases.lease().update(st, |s, m| {
            s.extent.set(m, 2000);
            s.span.set(m, 62_000);
        });
        frame(&mut phases, false, &mut delta);
        assert!(phases.range_stats().dense > 0, "counted as too dense");
        let counts: Vec<_> = delta.ranges().iter().map(|w| w.count).collect();
        assert_eq!(
            counts,
            vec![POINTS as u32],
            "the first line's points went up"
        );
        assert_eq!(phases.range_stats().dense, 1, "the second line, once");
    }

    /// The same points under a map that shows 210 x, and a Paint that
    /// Props asks for after it in the same frame: both find the points too
    /// dense, and a release build counts the finding once.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn a_new_map_and_a_paint_after_props() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| {
            s.extent.set(m, 210);
            s.repaint.set(m, 1);
        });
        frame(&mut phases, false, &mut delta);
        counted(&phases, &delta, false);
        assert_eq!(phases.range_stats().dense, 1, "one finding, one count");
    }

    /// A plot that showed no x shows 200 again, over points 4,096 of
    /// which in a row span 1 x (1 px): stopped once the frame's Props are
    /// done, though the points were sent while the plot showed nothing.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn a_plot_that_shows_x_again_over_dense_points() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| {
            s.extent.set(m, 0);
            s.span.set(m, 1000);
        });
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 0, "an empty plot stops nothing");
        phases.lease().update(st, |s, m| s.extent.set(m, 200));
        frame(&mut phases, false, &mut delta);
        counted(&phases, &delta, false);
    }

    /// The same points under a 2.4 px line, whose columns reach 6.4 px:
    /// stopped, though Props sent nothing.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn a_wider_line() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| s.width.set(m, 24));
        frame(&mut phases, false, &mut delta);
        counted(&phases, &delta, false);
    }

    /// A 2.4 px line, whose columns reach 6.4 px, and the points thinned for
    /// it in the same frame (4,096 in a row over 6.6 px): Paint draws the
    /// wider line before Props sends the points, and the old points under it
    /// are never shown, so nothing is stopped or counted.
    #[test]
    fn a_wider_line_and_points_thinned_for_it_in_one_frame() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| {
            s.width.set(m, 24);
            s.span.set(m, 6600);
        });
        frame(&mut phases, false, &mut delta);
        assert_eq!(delta.ranges().len(), 1, "the new points went up");
        assert_eq!(phases.range_stats().dense, 0);
        frame(&mut phases, true, &mut delta);
        assert_eq!(phases.range_stats().dense, 0, "full");
    }

    /// Two lines, the second hidden, and a map that shows 10 times more x
    /// with only the first thinned for it: the second's points (0.62 px)
    /// are drawn by no column, so nothing is stopped or counted, then or on
    /// a full frame. `one_frame`: hidden in the frame of the new map, else
    /// the frame before. `rows`: the node's rows in the frame of the new
    /// map (2: a new block, so the hidden line's points go up again).
    fn hidden_under_more_x(one_frame: bool, rows: u8) {
        let (mut phases, st, mut delta) = drawn_with(6200, false, true);
        phases.lease().update(st, |s, m| s.hidden.set(m, 2));
        if !one_frame {
            frame(&mut phases, false, &mut delta);
            assert_eq!(phases.range_stats().dense, 0, "hidden, the map as it was");
        }
        phases.lease().update(st, |s, m| {
            s.extent.set(m, 2000);
            s.span.set(m, 62_000);
            s.rows.set(m, rows);
        });
        frame(&mut phases, false, &mut delta);
        assert_eq!(delta.ranges().len(), usize::from(rows), "written ranges");
        assert_eq!(phases.range_stats().dense, 0, "hidden, under the new map");
        frame(&mut phases, true, &mut delta);
        assert_eq!(phases.range_stats().dense, 0, "hidden, on a full frame");
    }

    #[test]
    fn a_hidden_series_under_a_map_that_shows_more_x() {
        hidden_under_more_x(false, 1);
    }

    #[test]
    fn a_series_hidden_in_the_frame_of_a_map_that_shows_more_x() {
        hidden_under_more_x(true, 1);
    }

    #[test]
    fn a_hidden_series_moved_to_new_rows_under_a_map_that_shows_more_x() {
        hidden_under_more_x(true, 2);
    }

    /// Every line hidden, so the node draws no series at all, and a map that
    /// shows 10 times more x over the same points: nothing is stopped.
    #[test]
    fn a_plot_with_every_series_hidden_shows_more_x() {
        let (mut phases, st, mut delta) = drawn_with(6200, false, true);
        phases.lease().update(st, |s, m| s.hidden.set(m, 3));
        frame(&mut phases, false, &mut delta);
        phases.lease().update(st, |s, m| s.extent.set(m, 2000));
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 0);
    }

    /// A hidden line sent new points, 4,096 of them within 5.8 px: they go
    /// up, and stop nothing, frame after frame.
    #[test]
    fn a_hidden_series_sent_denser_points() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| s.hidden.set(m, 1));
        frame(&mut phases, false, &mut delta);
        for span in [5800, 1000] {
            phases.lease().update(st, |s, m| s.span.set(m, span));
            frame(&mut phases, false, &mut delta);
            let counts: Vec<_> = delta.ranges().iter().map(|w| w.count).collect();
            assert_eq!(counts, vec![POINTS as u32], "the points went up");
            assert_eq!(phases.range_stats().dense, 0, "span {span}");
        }
    }

    /// A line hidden by the Paint that Props asks for, in the frame of a map
    /// that shows 210 x: that Paint's records are the ones shown, and they
    /// hold no line, so nothing is stopped.
    #[test]
    fn a_series_hidden_by_a_paint_after_props_under_a_new_map() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| {
            s.extent.set(m, 210);
            s.late_hidden.set(m, 1);
        });
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 0);
    }

    /// A line hidden while the map comes to show 10 times more x, then shown
    /// again with nothing else changed: stopped by that Paint, and counted
    /// once in a release build.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn a_hidden_series_shown_again_over_dense_points() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| s.hidden.set(m, 1));
        frame(&mut phases, false, &mut delta);
        phases.lease().update(st, |s, m| s.extent.set(m, 2000));
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 0, "hidden");
        phases.lease().update(st, |s, m| s.hidden.set(m, 0));
        frame(&mut phases, false, &mut delta);
        counted(&phases, &delta, false);
        assert_eq!(phases.range_stats().dense, 1, "one finding, one count");
    }

    /// A hidden line's points left dense (1 px), then the line shown again
    /// with its points thinned in the same frame: Paint draws it before
    /// Props sends them, and the dense ones are never shown, so nothing is
    /// stopped.
    #[test]
    fn a_hidden_series_shown_again_with_points_thinned_for_it() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| s.hidden.set(m, 1));
        frame(&mut phases, false, &mut delta);
        phases.lease().update(st, |s, m| s.span.set(m, 1000));
        frame(&mut phases, false, &mut delta);
        phases.lease().update(st, |s, m| {
            s.hidden.set(m, 0);
            s.span.set(m, 6200);
        });
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 0);
    }

    /// A hidden line shown again in the frame that sends it points 4,096 of
    /// which lie within 5.8 px: stopped, and counted once in a release
    /// build.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn a_hidden_series_shown_again_with_denser_points() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| s.hidden.set(m, 1));
        frame(&mut phases, false, &mut delta);
        phases.lease().update(st, |s, m| {
            s.hidden.set(m, 0);
            s.span.set(m, 5800);
        });
        frame(&mut phases, false, &mut delta);
        counted(&phases, &delta, true);
        assert_eq!(phases.range_stats().dense, 1, "one finding, one count");
    }

    /// A test's re-check of Paint between frames changes no check: a drawn
    /// line under a map that shows 210 x is still stopped after one.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn a_map_that_shows_more_x_after_a_re_check() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        assert_eq!(phases.recheck_paint(), []);
        phases.lease().update(st, |s, m| s.extent.set(m, 210));
        frame(&mut phases, false, &mut delta);
        counted(&phases, &delta, false);
    }

    /// A map that shows no x empties the plot: its series draw nothing, and
    /// points however dense stop nothing.
    #[test]
    fn a_plot_with_no_x_range_stops_nothing() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| {
            s.extent.set(m, 0);
            s.span.set(m, 1000);
        });
        frame(&mut phases, false, &mut delta);
        frame(&mut phases, true, &mut delta);
        assert_eq!(phases.range_stats().dense, 0);
    }

    /// An area with no line reaches 4 px a column: 4,096 points in a row
    /// within 3.8 px stop it.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn an_area_with_no_line() {
        let (mut phases, st, mut delta) = drawn(4200, true);
        phases.lease().update(st, |s, m| s.span.set(m, 3800));
        frame(&mut phases, false, &mut delta);
        counted(&phases, &delta, true);
    }
    /// A chart mounted with points too dense for it: its first frame, a full
    /// one, is stopped.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn a_chart_mounted_too_dense() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(400, 200, 1.0);
        chart(&mut phases, 5800, false, false);
        let mut delta = room();
        frame(&mut phases, true, &mut delta);
        assert_eq!(phases.range_stats().dense, 1, "counted once");
    }

    /// Two charts, each with one range: the one at `drawn` is zoomed out
    /// after the other, whose line is hidden. It is stopped, by its own
    /// records, and the hidden one is not.
    fn one_drawn_of_two(drawn: usize) {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(400, 200, 1.0);
        let charts = [(); 2].map(|()| chart(&mut phases, 6200, false, false));
        let (drawn, other) = (charts[drawn], charts[1 - drawn]);
        let mut delta = room();
        frame(&mut phases, true, &mut delta);
        phases.lease().update(other, |s, m| s.hidden.set(m, 1));
        frame(&mut phases, false, &mut delta);
        phases.lease().update(other, |s, m| s.extent.set(m, 210));
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 0, "the hidden one");
        phases.lease().update(drawn, |s, m| s.extent.set(m, 210));
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 1, "the drawn one");
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn a_map_that_shows_more_x_on_the_first_of_two_charts() {
        one_drawn_of_two(0);
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn a_map_that_shows_more_x_on_the_second_of_two_charts() {
        one_drawn_of_two(1);
    }

    /// One range drawn twice in a Paint, a wide soft line under a thin one:
    /// the wide one is judged. 4,096 points in a row over 6.2 px fit the thin
    /// line's 5 px reach, and not the wide one's 6.4 px.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "under the 6.400 one column reaches")
    )]
    fn a_wide_line_under_a_thin_one() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| {
            s.halo.set(m, 24);
            s.width.set(m, 10);
        });
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 1, "counted once");
    }

    /// The same two lines over 6.5 px, and a zoom out in a frame with no
    /// Paint: 6.19 px, stopped for the wide one.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "under the 6.400 one column reaches")
    )]
    fn a_map_that_shows_more_x_under_a_wide_line_and_a_thin_one() {
        let (mut phases, st, mut delta) = drawn(6500, false);
        phases.lease().update(st, |s, m| {
            s.halo.set(m, 24);
            s.width.set(m, 10);
        });
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 0, "both fit");
        phases.lease().update(st, |s, m| s.extent.set(m, 210));
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 1, "counted once");
    }

    /// A line made thinner is judged at its new width: 5.9 px under a map
    /// that shows 210 x fit a 1 px line's 5 px reach.
    #[test]
    fn a_line_made_thinner_under_a_map_that_shows_more_x() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| s.width.set(m, 10));
        frame(&mut phases, false, &mut delta);
        phases.lease().update(st, |s, m| s.extent.set(m, 210));
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 0);
    }

    /// At 2x a 2-point line reaches 4 points a column: 4.5 fit, and 3.9 are
    /// stopped.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "under the 4.000 one column reaches")
    )]
    fn denser_points_at_2x() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(800, 400, 2.0);
        let st = chart(&mut phases, 4500, false, false);
        let mut delta = room();
        frame(&mut phases, true, &mut delta);
        assert_eq!(phases.range_stats().dense, 0, "4.5 points fit");
        phases.lease().update(st, |s, m| s.span.set(m, 3900));
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 1, "counted once");
    }

    /// The same 4.5 points on a window that moves to a 1x display: under
    /// the 6 that a column reaches there, so stopped.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "under the 6.000 one column reaches")
    )]
    fn a_window_that_moves_from_2x_to_1x() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(800, 400, 2.0);
        chart(&mut phases, 4500, false, false);
        let mut delta = room();
        frame(&mut phases, true, &mut delta);
        assert_eq!(phases.range_stats().dense, 0, "at 2x they fit");
        phases.set_viewport(400, 200, 1.0);
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 1, "counted once");
    }

    /// A body that breaks the rule to send its points on every Props run,
    /// on new rows under a map that shows 10 times more x: its next Paint
    /// draws the old points under the new map, and is stopped.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "too dense for its pixel columns")
    )]
    fn old_points_drawn_under_the_map_of_new_rows() {
        let (mut phases, st, mut delta) = drawn(6200, false);
        phases.lease().update(st, |s, m| {
            s.rows.set(m, 2);
            s.silent.set(m, 1);
            s.extent.set(m, 2000);
        });
        frame(&mut phases, false, &mut delta);
        phases.lease().update(st, |s, m| s.width.set(m, 21));
        frame(&mut phases, false, &mut delta);
        assert_eq!(phases.range_stats().dense, 1, "counted once");
    }
}
