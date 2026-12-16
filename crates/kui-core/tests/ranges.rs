//! Series ranges from `Props`: a plot row holds the box and the map, a
//! range goes up whole only for a new revision or a full frame, a settled
//! chart sends nothing, an unmount frees its ranges, and a broken rule is
//! loud.

use kui_core::cells::Local;
use kui_core::node::{MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{Body, BuildCx, Config, Phases, PropsCx, Rd, StateId, lane};
use kui_core::range::{PlotMap, Points, Revision};
use kui_core::slots::At;
use kui_records::{DeltaCapacity, FrameDelta, RANGE_MAX_POINTS, RowKind};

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
    let mut lease = phases.lease();
    let root = lease.root();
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
            Some(root),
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
