//! The frames of `kui-render-bench ab`'s `list/` workloads (design 1.5
//! §6.1). Not API.
//!
//! Each frame asserts what it did, the positive controls its row rests on:
//! the nodes each lane visited, exactly, and the rows written. A frame that
//! did less stops the run instead of reading as faster.

use std::time::Instant;

use kui_core::node::{MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    BUILD, Body, Config, MEASURE, PAINT, PLACE, PROPS, PaintCx, Phases, Rd, StateId, lane,
};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta};

use super::state::{first_for, sizing, visible_rows, window};
use super::{List, ListBody, ListPos, ListState, STEP, Window};
use crate::look::WidgetProps;
use crate::{Component, Ui, Widget};

/// The rows' pitch and gap, in points.
pub const PITCH: f32 = 20.0;
const GAP: f32 = 1.0;
/// The window: 400 x 800 points at 2x.
const VIEW: (u32, u32, f32) = (800, 1_600, 2.0);
/// The fling's frame rate, its start speed (points a second) and its decay
/// a frame.
const FLING_HZ: f32 = 165.0;
const FLING_START: f32 = 20_000.0;
const FLING_DECAY: f32 = 0.97;
/// The nodes a row mounts: its `Row` and the leaf the row view adds.
const ROW_NODES: u64 = 2;

/// Which list frame a [`ListLoad`] times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListStep {
    /// A scroll that stays inside a step: the port's and the bar's Props.
    InWindow,
    /// A scroll of one step: [`STEP`] rows named, [`STEP`] dropped.
    Step,
    /// A jump to rows never near: the whole window named again.
    Jump,
    /// A decaying fling at 165 Hz, turned at each end of its run.
    Fling,
}

/// A row's leaf: draws (a segment) and reads its props in Paint.
#[derive(PartialEq)]
struct Leaf(u32);

struct LeafBody {
    seen: u32,
}

impl Body for LeafBody {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.seen = rd.widget::<Leaf>().0;
    }
}

impl Widget for Leaf {
    type Body = LeafBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::new(0)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    }

    fn make() -> LeafBody {
        LeafBody { seen: 0 }
    }
}

fn row(ui: &mut Ui<'_>, position: u32, (): ()) {
    let _ = ui.add(Leaf(position));
}

#[derive(PartialEq)]
struct Screen(StateId<ListState>);

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let _ = ui
            .list(List::of(self.0).scrollbar(true))
            .row(row, ())
            .show();
    }
}

/// A frame's visits: Build, Measure, Place, Paint and Props.
fn lanes(v: Visits) -> [u64; 5] {
    [
        v.lane(BUILD),
        v.lane(MEASURE),
        v.lane(PLACE),
        v.lane(PAINT),
        v.lane(PROPS),
    ]
}

/// A list of `count` rows in a window, and the frame it times.
pub struct ListLoad {
    phases: Phases,
    list: StateId<ListState>,
    delta: FrameDelta,
    step: ListStep,
    count: u32,
    frame: u32,
    /// The fling's speed, points a second (signed).
    speed: f32,
    /// The rows the window realizes at rest.
    realized: u64,
    /// The list's body node.
    body: NodeId,
}

impl ListLoad {
    /// Mount a list of `count` rows, at its middle, and run its first frame.
    ///
    /// # Panics
    ///
    /// When the first frame realizes no row.
    #[must_use]
    pub fn new(step: ListStep, count: u32) -> Self {
        let config = Config {
            nodes: 1_024,
            rows: 256,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(VIEW.0, VIEW.1, VIEW.2);
        let at = ListPos {
            row: count / 2 - count / 2 % STEP,
            within: 0.0,
        };
        let (themes, list) = {
            let mut lease = unrooted.lease();
            let themes = crate::probe::THEME.install(&mut lease);
            let list = lease.insert_state(|cx| ListState::at(cx, count, PITCH, GAP, at));
            (themes, list)
        };
        let phases = unrooted.root(themes.root(Screen(list)));
        // Found after the first frame mounts it.
        let body = phases.root();
        let mut load = Self {
            phases,
            list,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            step,
            count,
            frame: 0,
            speed: FLING_START,
            realized: 0,
            body,
        };
        let first = load.run();
        let (v, o) = sizing(Window::LIST, VIEW.1 as f32 / VIEW.2, PITCH);
        let w = window(first_for(at.row, STEP, o), count, v, o);
        load.realized = u64::from(w.end - w.start);
        load.body = load.find_body();
        assert!(
            first.lane(BUILD) > load.realized,
            "the first frame named the window"
        );
        load
    }

    fn run(&mut self) -> Visits {
        self.delta.reset();
        let before = self.phases.visits();
        let frame = self.phases.frame(false, &mut self.delta);
        self.phases.rehover(Instant::now());
        assert_eq!(frame.deferred, 0, "a list frame defers nothing");
        self.phases.visits().since(before)
    }

    fn write(&mut self, f: impl FnOnce(&mut ListState, &mut kui_core::phase::Marks)) {
        self.phases.lease().update(self.list, f);
    }

    /// Run one timed frame and check it.
    ///
    /// # Panics
    ///
    /// When the frame did other work than its kind's.
    pub fn frame(&mut self) -> Visits {
        let i = self.frame;
        self.frame = self.frame.wrapping_add(1);
        match self.step {
            ListStep::InWindow => {
                // +1, -1 point: inside one step.
                let dy = if i.is_multiple_of(2) { 1.0 } else { -1.0 };
                self.write(|st, m| {
                    st.scroll_by(m, dy);
                });
                let v = self.run();
                assert_eq!(
                    [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
                    [0; 4]
                );
                assert_eq!(v.lane(PROPS), 2, "the port's Props and the bar's");
                // The port's row and the bar's: at 10,000,000 rows a point
                // moves the fraction under an `f32` step, so there the bar
                // may write nothing.
                let written = self.delta.rows().len();
                let least = if self.count >= 10_000_000 { 1 } else { 2 };
                assert!(
                    (least..=2).contains(&written),
                    "{} rows: the port's row and the bar's written, not {written}",
                    self.count
                );
                v
            }
            ListStep::Step => {
                let dy = if i.is_multiple_of(2) { 1.0 } else { -1.0 } * PITCH * STEP as f32;
                self.write(|st, m| {
                    st.scroll_by(m, dy);
                });
                let v = self.run();
                let rows = u64::from(STEP) * ROW_NODES;
                assert_eq!(
                    lanes(v),
                    [1 + rows, 1 + rows, 1 + rows, u64::from(STEP), 2 + rows],
                    "a step: the body and {STEP} new rows build, measure and place, the \
                     new leaves paint, the port, the bar and the new rows write"
                );
                v
            }
            ListStep::Jump => {
                let to = if i.is_multiple_of(2) {
                    self.count / 4
                } else {
                    self.count / 4 * 3
                };
                self.write(|st, m| st.scroll_to(m, to, super::Align::Top));
                let v = self.run();
                let rows = self.realized * ROW_NODES;
                assert_eq!(
                    lanes(v),
                    [1 + rows, 1 + rows, 1 + rows, self.realized, 2 + rows],
                    "a jump: the body and the window build, measure and place, the \
                     window's leaves paint, the port, the bar and the new rows write"
                );
                v
            }
            ListStep::Fling => {
                let dy = self.speed / FLING_HZ;
                let mut moved = 0.0;
                self.write(|st, m| moved = st.scroll_by(m, dy));
                self.speed *= FLING_DECAY;
                if self.speed.abs() < 50.0 || moved == 0.0 {
                    self.speed = if self.speed > 0.0 {
                        -FLING_START
                    } else {
                        FLING_START
                    };
                }
                let v = self.run();
                self.check_window();
                v
            }
        }
    }

    /// Every visible row is realized (the fling's control).
    fn check_window(&mut self) {
        let list = self.list;
        let (pos, count) = {
            let lease = self.phases.lease();
            let st = lease.state(list).expect("the list");
            (st.pos(&lease), st.count(&lease))
        };
        let named = &self
            .phases
            .body::<ListBody<StateId<ListState>, ()>>(self.body)
            .expect("body")
            .named;
        let lo = named.first().map_or(0, |n| n.position);
        let hi = named.last().map_or(0, |n| n.position + 1);
        let v = visible_rows(VIEW.1 as f32 / VIEW.2, PITCH);
        let shown_end = (pos.row + v).min(count);
        assert!(
            lo <= pos.row.min(count.saturating_sub(v)) && shown_end <= hi,
            "rows {lo}..{hi} realized, {}..{shown_end} shown",
            pos.row
        );
    }

    fn find_body(&self) -> NodeId {
        let nodes = self.phases.nodes();
        let mut stack = vec![self.phases.root()];
        while let Some(node) = stack.pop() {
            if self
                .phases
                .body::<ListBody<StateId<ListState>, ()>>(node)
                .is_some()
            {
                return node;
            }
            stack.extend(nodes.children(node).expect("mounted").iter());
        }
        panic!("no list body")
    }
}
