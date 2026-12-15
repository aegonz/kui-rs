//! Design 1.5 test 14 (`step_allocates_nothing`): a virtual list's step and
//! jump frames, warm, at 1,000, 100,000 and 10,000,000 rows. A step mounts
//! `STEP` rows and unmounts `STEP`; a jump replaces the window.
//!
//! A row that comes takes the boxes of one that went, and the list's own
//! book, its window and its pins allocate nothing.

use std::time::Instant;

use kui_core::node::{MountSpec, NodeKind, SegmentSpec};
use kui_core::phase::{BUILD, Body, Config, Phases, StateId};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::list::{Align, List, ListPos, ListState, STEP};
use kui_widgets::{Component, Ui, Widget};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const PITCH: f32 = 20.0;

#[derive(PartialEq)]
struct Leaf(u32);

struct LeafBody;

impl Body for LeafBody {}

impl Widget for Leaf {
    type Body = LeafBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::new(0)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    }

    fn make() -> LeafBody {
        LeafBody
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

struct Board {
    phases: Phases,
    list: StateId<ListState>,
    delta: FrameDelta,
}

impl Board {
    fn new(count: u32) -> Self {
        let mut unrooted = Phases::unrooted(
            Config {
                nodes: 1_024,
                rows: 256,
                ..Config::default()
            },
            || {},
            |_| {},
        );
        unrooted.set_viewport(800, 1_600, 2.0);
        let at = ListPos {
            row: count / 2,
            within: 0.0,
        };
        let (themes, list) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let list = lease.insert_state(|cx| ListState::at(cx, count, PITCH, 1.0, at));
            (themes, list)
        };
        let phases = unrooted.root(themes.root(Screen(list)));
        let mut board = Self {
            phases,
            list,
            delta: FrameDelta::with_capacity(DeltaCapacity {
                arena_bytes: 1 << 20,
                segments: 1_024,
                runs: 2_048,
                edits: 1_024,
                ids: 2_048,
            }),
        };
        board.frame();
        board
    }

    /// Run a frame; its Build visits.
    fn frame(&mut self) -> u64 {
        self.delta.reset();
        let before = self.phases.visits();
        let frame = self.phases.frame(false, &mut self.delta);
        self.phases.rehover(Instant::now());
        assert_eq!(frame.deferred, 0);
        self.phases.visits().since(before).lane(BUILD)
    }

    fn scroll(&mut self, dy: f32) -> u64 {
        self.phases.lease().update(self.list, |st, m| {
            st.scroll_by(m, dy);
        });
        self.frame()
    }

    /// The rows the window holds now.
    fn window_len(&mut self) -> u64 {
        let lease = self.phases.lease();
        let window = lease.state(self.list).expect("the list").window(&lease);
        u64::from(window.end - window.start)
    }

    fn jump(&mut self, to: u32) -> u64 {
        self.phases
            .lease()
            .update(self.list, |st, m| st.scroll_to(m, to, Align::Top));
        self.frame()
    }
}

/// The allocations of `f`'s frames, and what `f` returned.
fn counted<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

#[test]
fn step_allocates_nothing() {
    for count in [1_000_u32, 100_000, 10_000_000] {
        let mut board = Board::new(count);
        let step = PITCH * STEP as f32;
        // Warm: the step's rows, both ways, and a run forward and back.
        for _ in 0..4 {
            board.scroll(step);
            board.scroll(-step);
        }
        for _ in 0..16 {
            board.scroll(step);
        }
        for _ in 0..16 {
            board.scroll(-step);
        }
        let (allocs, least) = counted(|| {
            let mut least = u64::MAX;
            for _ in 0..8 {
                least = least.min(board.scroll(step));
                least = least.min(board.scroll(-step));
            }
            least
        });
        // The body and its STEP new rows, each a Row and the Row's leaf.
        assert!(
            least > u64::from(STEP),
            "{count} rows: a frame did not step ({least} Build visits)"
        );
        eprintln!("{count} rows: 16 warm step frames allocated {allocs} times");
        assert_eq!(allocs, 0, "{count} rows: 16 warm step frames");

        // Forward 32 steps: 16 over rows the warm-up showed, 16 over rows
        // never shown.
        let (allocs, _) = counted(|| {
            for _ in 0..32 {
                board.scroll(step);
            }
        });
        eprintln!("{count} rows: 32 forward steps allocated {allocs} times");
        assert_eq!(allocs, 0, "{count} rows: 32 forward steps");
    }
}

/// Rows kept above and below the window: a step allocates and builds what it
/// does without them, the first steps that keep them included.
#[test]
fn a_step_beside_kept_rows_costs_what_a_step_does() {
    let step = PITCH * STEP as f32;
    let mut runs = Vec::new();
    for kept in [false, true] {
        let mut board = Board::new(10_000);
        for _ in 0..4 {
            board.scroll(step);
            board.scroll(-step);
        }
        if kept {
            board.phases.lease().update(board.list, |st, m| {
                for p in [4_000, 6_000] {
                    assert!(st.pin(m, u64::from(p), p));
                }
            });
            board.frame();
        }
        runs.push(counted(|| {
            let forward = board.scroll(step);
            let back = board.scroll(-step);
            [forward, back]
        }));
    }
    assert_eq!(runs[0].0, 0, "a warm step allocates nothing");
    assert_eq!(runs[0], runs[1], "with rows kept on both sides");
}

#[test]
fn jump_allocates_nothing() {
    for count in [1_000_u32, 100_000, 10_000_000] {
        let mut board = Board::new(count);
        let (a, b) = (count / 4, count / 4 * 3);
        for _ in 0..3 {
            board.jump(a);
            board.jump(b);
        }
        let rows = board.window_len();
        let (allocs, least) = counted(|| {
            let mut least = u64::MAX;
            for i in 0..8_u32 {
                least = least.min(board.jump(if i.is_multiple_of(2) { a } else { b }));
            }
            least
        });
        assert!(
            least > rows,
            "{count} rows: a frame did not replace the window ({least} Build visits)"
        );
        eprintln!("{count} rows: 8 warm jump frames over {rows} rows allocated {allocs} times");
        assert_eq!(allocs, 0, "{count} rows: 8 warm jump frames");
    }
}
