//! A warm Build allocates nothing (w-design §9): a screen of nested
//! containers and a keyed list of components, re-run with everything
//! equal, and re-run after a reorder that looks its keys up in the
//! reconcile's index (warm), counted by `kui-counters`' allocator for this
//! thread. In a debug build that includes the builder's duplicate-site
//! sets. Each measured frame is shown to have run the screen's Build and
//! compared the list.
//!
//! The controls: a planted allocation is counted, the first frame, which
//! mounts everything, allocates, and so does the first reorder, which
//! builds the index cold.

use kui_core::cells::Local;
use kui_core::layout::{EdgeInsets, Flex, Size};
use kui_core::phase::{BUILD, Body, Config, MeasureCx, Phases, Rd, StateId, lane};
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::{Component, Root, Ui, Widget};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Allocations `f` makes on this thread, and its result.
fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

kui_core::state! {
    struct Model {
        tick: Local<u64>,
        ids: Local<Vec<u64>>,
    }
}

#[derive(PartialEq)]
struct Leaf(u64);

struct LeafBody;

impl Body for LeafBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(10.0, 10.0))
    }
}

impl Widget for Leaf {
    type Body = LeafBody;

    fn make() -> LeafBody {
        LeafBody
    }
}

/// A list row: a component of two leaves in a row.
#[derive(PartialEq)]
struct Item(u64);

impl Component for Item {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.row(Flex::row().gap(2.0), |ui| {
            ui.add(Leaf(self.0));
            ui.add(Leaf(self.0 + 1));
        });
    }
}

#[derive(PartialEq)]
struct Screen(Option<StateId<Model>>);

impl Component for Screen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let model = rd.state(self.0.expect("attached"));
        rd.local(&model.tick);
        ui.column(Flex::column().gap(4.0), |ui| {
            ui.padding(EdgeInsets::all(8.0), |ui| {
                ui.row(Flex::row(), |ui| {
                    ui.add(Leaf(1));
                    ui.flex(1).add(Leaf(2));
                });
            });
            ui.flex(1).column(Flex::column(), |ui| {
                for &id in rd.local(&model.ids) {
                    ui.key(id).add(Item(id));
                }
            });
        });
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

#[test]
fn the_counter_counts_a_planted_allocation() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(7_u64))));
    assert_eq!(planted, 1);
}

#[test]
fn a_warm_build_allocates_nothing() {
    let config = Config {
        nodes: 1024,
        rows: 64,
        ..Config::default()
    };
    let mut phases = Phases::new(config, || {}, Root::new(Screen(None)));
    phases.set_viewport(800, 800, 2.0);
    let mut lease = phases.lease();
    let st = lease.insert_state(|cx| Model {
        tick: cx.local(0),
        ids: cx.local((0..64).map(|id| id * 10).collect()),
    });
    let root = lease.root();
    lease
        .body_mut::<Root<Screen>>(root)
        .expect("the root")
        .component
        .0 = Some(st);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut frame = |phases: &mut Phases| -> (u64, Visits) {
        let before = phases.visits();
        let (allocs, _) = allocations(|| phases.frame(false, &mut delta));
        delta.reset();
        (allocs, phases.visits().since(before))
    };
    let (first, _) = frame(&mut phases);
    assert!(first > 0, "the first frame mounts everything: the control");
    let tick = |phases: &mut Phases| {
        phases
            .lease()
            .update(st, |model, marks| model.tick.edit(marks, |tick| *tick += 1));
    };
    // The last id to the front: neither the first old item nor the one
    // after it, so the reconcile builds its index.
    let rotate = |phases: &mut Phases| {
        phases.lease().update(st, |model, marks| {
            model.ids.edit(marks, |ids| ids.rotate_right(1))
        });
    };
    rotate(&mut phases);
    let builds = phases.index_builds();
    let (cold, _) = frame(&mut phases);
    assert_eq!(phases.index_builds(), builds + 1, "the reorder looks up");
    assert!(cold > 0, "a cold index allocates: the control");
    for _ in 0..4 {
        tick(&mut phases);
        frame(&mut phases);
        rotate(&mut phases);
        frame(&mut phases);
    }
    tick(&mut phases);
    let (allocs, visits) = frame(&mut phases);
    assert_eq!(allocs, 0, "an equal re-run of the screen");
    assert_eq!(visits.lane(BUILD), 1, "the screen's Build ran");
    assert!(visits.compares() >= 64, "the list compared: {visits:?}");
    rotate(&mut phases);
    let builds = phases.index_builds();
    let (allocs, visits) = frame(&mut phases);
    assert_eq!(allocs, 0, "a reorder, the index warm");
    assert_eq!(phases.index_builds(), builds + 1, "the reorder looked up");
    assert_eq!(visits.lane(BUILD), 1, "the screen's Build ran");
    assert!(visits.compares() >= 64, "the list compared: {visits:?}");
}
