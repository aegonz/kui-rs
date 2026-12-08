//! The frame step: a kui-core window at the panel's size, through
//! kui-host's real window loop on a scripted clock.

use kui_app::Viewport;
use kui_app::testing::{Env, Harness, Step};
use kui_core::cells::{Latest, Shared};
use kui_core::node::{LaneBits, MountSpec, NodeKind};
use kui_core::phase::lane::{Paint, Props};
use kui_core::phase::{Body, PAINT, PROPS, PaintCx, PropsCx, Rd};
use kui_core::slots::At;
use kui_frame::SlotOutcome;
use kui_host::app::window_loop::UiCore;
use kui_host::event::{WindowEvent, WindowGeometry};

/// A root that reads a level and a list in Paint and draws them: a bar as
/// wide as the level, in the slot of the list's first entry. Its cells
/// are made through the harness, after it.
#[derive(Default)]
struct Gauge {
    level: Option<Latest<f64>>,
    list: Option<Shared<Vec<u32>>>,
    shown: (f64, u32),
}

impl Body for Gauge {
    fn paint(&mut self, rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        let (Some(level), Some(list)) = (&self.level, &self.list) else {
            return;
        };
        let now = (rd.latest(level), rd.shared(list)[0]);
        // Read twice in one frame: the same pinned value.
        assert_eq!(rd.latest(level), now.0);
        self.shown = now;
        cx.fill_rect(
            [0.0, 0.0, now.0 as f32, 8.0],
            kui_records::Paint::slot(now.1 as u16),
        );
    }
}

const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);

/// A settled harness on a `Gauge` reading `level` and `list`, with their
/// writers.
fn gauge(
    level: f64,
    list: Vec<u32>,
) -> (
    Harness,
    kui_core::cells::LatestTx<f64>,
    kui_core::cells::SharedTx<Vec<u32>>,
) {
    let mut harness = Harness::new(Env::PANEL, Gauge::default());
    let (level, level_tx) = harness.latest(level);
    let (list, list_tx) = harness.shared(list);
    let root = harness.root();
    harness.edit_body::<Gauge, _>(root, PAINT_LANE, |gauge| {
        gauge.level = Some(level);
        gauge.list = Some(list);
    });
    (harness, level_tx, list_tx)
}

fn shown(harness: &Harness) -> (f64, u32) {
    harness
        .body::<Gauge>(harness.root())
        .expect("the gauge")
        .shown
}

#[test]
fn a_new_harness_is_a_settled_panel_window() {
    let mut harness = Harness::new(Env::PANEL, ());
    let core = harness.core();
    assert_eq!(core.viewport(), Env::PANEL.viewport);
    assert_eq!((core.builds(), core.clean()), (1, 0), "one full frame");
    assert!(!harness.link_running() && harness.armed().is_none());
    assert_eq!(harness.steps(30), Step::default(), "then nothing");
}

#[test]
fn an_edit_is_one_frame_in_the_next_refresh() {
    let mut harness = Harness::new(Env::PANEL, ());
    let id = harness.edit(|lease| {
        lease
            .mount(None, At::End, MountSpec::new(NodeKind::new(3)), ())
            .expect("a mount")
    });
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 0, 1),
        "{step:?}"
    );
    assert!(harness.core().nodes().contains(id));
    assert_eq!(harness.step().builds, 0, "one edit, one frame");
}

#[test]
fn a_cell_write_wakes_the_window_and_its_frame_reads_the_new_value() {
    let (mut harness, mut level_tx, mut list_tx) = gauge(100.0, vec![7_u32; 64]);
    assert!(level_tx.store(101.5));
    let step = harness.step();
    assert_eq!((step.builds, step.frames), (1, 1), "{step:?}");
    assert_eq!(step.visits.lane(PAINT), 1);
    assert_eq!(step.visits.ingests(), 1, "one changed cell");
    assert_eq!(shown(&harness), (101.5, 7));
    list_tx.store(vec![9; 64]);
    assert!(level_tx.store(102.0));
    let step = harness.step();
    assert_eq!((step.builds, step.frames, step.visits.ingests()), (1, 1, 2));
    assert_eq!(shown(&harness), (102.0, 9));
    // The same level again: no store, no frame.
    assert!(!level_tx.store(102.0));
    assert_eq!(harness.step().builds, 0);
}

#[test]
fn a_pointer_move_is_a_clean_build() {
    let mut harness = Harness::new(Env::PANEL, ());
    harness.pointer_move(400.0, 300.0);
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 1, 0),
        "{step:?}"
    );
}

/// A frame the loop asks for on its own (a redraw, an un-occlusion)
/// presents the window's picture, though the content shows nothing new.
#[test]
fn a_frame_the_loop_asks_for_presents_the_picture() {
    let mut harness = Harness::new(Env::PANEL, ());
    harness.send(WindowEvent::RedrawRequested);
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 1, 1),
        "{step:?}"
    );
    assert_eq!(harness.steps(30), Step::default(), "then nothing");
    harness.send(WindowEvent::Occluded { occluded: true });
    harness.steps(30);
    harness.send(WindowEvent::Occluded { occluded: false });
    let step = harness.steps(30);
    assert_eq!((step.builds, step.frames), (1, 1), "{step:?}");
}

/// A resize and a scale change lay the window out in its new geometry
/// from the next frame, which shows it: the root's rect is the logical
/// size, on the device grid.
#[test]
fn a_resize_lays_the_window_out_again() {
    let mut harness = Harness::new(Env::PANEL, ());
    let root = harness.root();
    let rect = |harness: &Harness| harness.core().phases().rect(root);
    assert_eq!(rect(&harness), Some([0.0, 0.0, 1512.0, 982.0]));
    harness.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(800, 601, 2.0),
    });
    let step = harness.step();
    assert_eq!((step.builds, step.frames), (1, 1), "{step:?}");
    let viewport = Viewport {
        width: 1600,
        height: 1202,
        scale: 2.0,
    };
    assert_eq!(harness.core().viewport(), viewport);
    assert_eq!(rect(&harness), Some([0.0, 0.0, 800.0, 601.0]));
    harness.send(WindowEvent::ScaleFactorChanged {
        geometry: WindowGeometry::from_logical_pixels(801, 601, 1.5),
    });
    let step = harness.step();
    assert_eq!((step.builds, step.frames), (1, 1), "{step:?}");
    assert_eq!(harness.core().phases().scale(), 1.5);
    // 1202 by 902 device pixels at 1.5: 801.33 by 601.33 points, on the
    // grid.
    assert_eq!(rect(&harness), Some([0.0, 0.0, 1202.0 / 1.5, 902.0 / 1.5]));
    assert_eq!(harness.steps(30), Step::default(), "then nothing");
}

/// A frame drawn but never presented (its acquire failed) is presented by
/// the loop's retry, though the retry shows nothing new; a shown frame
/// pays the repaint too.
#[test]
fn a_skipped_frame_is_presented_by_the_next() {
    let mut harness = Harness::new(Env::PANEL, Painted::default());
    let root = harness.root();
    UiCore::<()>::skipped(harness.core_mut(), 1, SlotOutcome::SurfaceLost);
    // The fake surface never fails an acquire: a pointer move stands in
    // for the retry.
    harness.pointer_move(1.0, 1.0);
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 1, 1),
        "{step:?}"
    );
    harness.pointer_move(2.0, 1.0);
    assert_eq!(harness.step().frames, 0, "one repaint owed, one paid");
    UiCore::<()>::skipped(harness.core_mut(), 2, SlotOutcome::SurfaceLost);
    harness.edit_body::<Painted, _>(root, PAINT_LANE, |painted| painted.shade = 2);
    let step = harness.step();
    assert_eq!((step.clean, step.frames), (0, 1), "{step:?}");
    harness.pointer_move(3.0, 1.0);
    assert_eq!(harness.step().frames, 0, "the shown frame paid it");
}

/// A root that paints a tile in its shade, and notes whether each Props
/// was FULL.
#[derive(Default)]
struct Painted {
    shade: u16,
    full: Vec<bool>,
}

impl Body for Painted {
    fn paint(&mut self, _rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        cx.fill_rect([0.0, 0.0, 8.0, 8.0], kui_records::Paint::slot(self.shade));
    }

    fn props(&mut self, _rd: &Rd<'_, Props>, cx: &mut PropsCx<'_>) {
        self.full.push(cx.full());
    }
}

/// The first frame is FULL and shown; an edit that changes the records
/// after it is shown and not FULL; a Paint that records what is stored
/// builds a clean frame (the cutoff), and so does an edit that dirties
/// nothing.
#[test]
fn the_first_frame_is_full_and_shown() {
    let mut harness = Harness::new(Env::PANEL, Painted::default());
    assert_eq!(harness.core().clean(), 0, "the first build is shown");
    let root = harness.root();
    let lanes = LaneBits::from_bits(1 << PAINT | 1 << PROPS);
    harness.edit_body::<Painted, _>(root, lanes, |painted| painted.shade = 1);
    assert_eq!(harness.step().frames, 1);
    harness.edit_body::<Painted, _>(root, PAINT_LANE, |_| ());
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 1, 0),
        "an equal re-record: {step:?}"
    );
    harness.edit(|_| ());
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 1, 0),
        "{step:?}"
    );
    let painted = harness.body::<Painted>(root).expect("the root");
    assert_eq!(painted.full, [true, false]);
}

/// One script: edits, cell writes and pointer moves over 120 refreshes.
fn script() -> Vec<Step> {
    let (mut harness, mut level_tx, mut list_tx) = gauge(0.0, vec![0_u32; 16]);
    (0..120_u32)
        .map(|refresh| {
            match refresh % 4 {
                0 => {
                    level_tx.store(f64::from(refresh) + 0.5);
                }
                1 => {
                    list_tx.store(vec![refresh; 16]);
                }
                2 => harness.pointer_move(f32::from(refresh as u16), 10.0),
                _ => {
                    harness
                        .edit(|lease| {
                            lease.mount(None, At::Start, MountSpec::new(NodeKind::new(1)), ())
                        })
                        .expect("a mount");
                }
            }
            harness.step()
        })
        .collect()
}

#[test]
fn two_runs_of_one_script_step_alike() {
    let first = script();
    assert!(first.iter().all(|step| step.builds == 1), "{first:?}");
    assert_eq!(first, script());
}
