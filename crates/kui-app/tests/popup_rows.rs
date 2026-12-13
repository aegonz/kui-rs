//! Pop-ups declared from one call in many rows of a list, each row its
//! own container: a pop-up with no id is keyed by the container it is
//! declared in, one with an id by its id wherever it is declared. A
//! 1k-row list opens and closes its rows' lists apart, and a model of the
//! rows holds over random edits, with motion off, so a closed pop-up
//! leaves in its frame. A row's list hangs from the row's first child, or,
//! in the long list, whose rows run past the window (where an anchor would
//! be gone), from the window's centre. One call reached twice in one
//! container with no id stops a debug build.

use std::collections::{HashMap, HashSet};

use kui_app::testing::{Env, Harness};
use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::layout::Size;
use kui_core::node::NodeId;
use kui_core::phase::{Action, ActionCx, Config, Phases, StateId};
use kui_widgets::popup::{Anchor, Edge};
use kui_widgets::{Component, Dismissed, Popup, PopupState, Spacer, Ui};

/// One row of the list.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Row {
    /// The row's id: its pop-up's content is [`WIDTH`] plus this wide.
    id: u32,
    /// Mixed into the row's container key with its id: a new value
    /// remounts the container.
    boxed: u32,
    /// Its pop-up is keyed by its id (`PopupNode::key`).
    keyed: bool,
    /// Its pop-up is declared in a container inside the row's.
    inner: bool,
    state: PopupState,
}

impl Row {
    const fn new(id: u32) -> Self {
        Self {
            id,
            boxed: 0,
            keyed: false,
            inner: false,
            state: PopupState::new(),
        }
    }
}

kui_core::state! {
    /// The list's rows, in order.
    struct List {
        rows: Local<Vec<Row>>,
    }
}

/// The least width of a pop-up's content: a row's id is added to it.
const WIDTH: f32 = 100.0;

/// The row's list closes when it is dismissed.
fn dismissed(cx: &mut ActionCx<'_>, st: StateId<List>, id: u32, heard: Dismissed) {
    cx.update(st, |list, marks| {
        list.rows.edit(marks, |rows| {
            if let Some(row) = rows.iter_mut().find(|row| row.id == id) {
                row.state.dismissed(heard.generation);
            }
        });
    });
}

#[derive(PartialEq)]
struct ListView {
    st: StateId<List>,
    /// The lists hang from the window's centre, not their rows.
    centred: bool,
    /// Every row's list is declared in the list's own container, from one
    /// call (the rows themselves are not named).
    flat: bool,
}

impl Component for ListView {
    fn view(&self, ui: &mut Ui<'_>) {
        let (st, centred, flat) = (self.st, self.centred, self.flat);
        let rows = ui.read(&ui.state(st).rows).clone();
        ui.column().show(|ui| {
            if flat {
                for row in &rows {
                    declare(ui, st, row, Anchor::Window(Edge::Center));
                }
                return;
            }
            for row in &rows {
                let key = u64::from(row.id) << 32 | u64::from(row.boxed);
                ui.row().key(key).show(|ui| {
                    let Some(node) = ui.add(Spacer::fixed(Size::new(40.0, 4.0))) else {
                        return;
                    };
                    let anchor = if centred {
                        Anchor::Window(Edge::Center)
                    } else {
                        Anchor::node(node)
                    };
                    if row.inner {
                        ui.row().show(|ui| declare(ui, st, row, anchor));
                    } else {
                        declare(ui, st, row, anchor);
                    }
                });
            }
        });
    }
}

/// The row's list, from one call for every row.
fn declare(ui: &mut Ui<'_>, st: StateId<List>, row: &Row, anchor: Anchor) {
    let popup = Popup::list(anchor, Action::new(st, row.id, dismissed));
    let node = ui.popup(&row.state, popup);
    let node = if row.keyed {
        node.key(u64::from(row.id))
    } else {
        node
    };
    node.show(|ui| {
        ui.add(Spacer::fixed(Size::new(WIDTH + row.id as f32, 8.0)));
    });
}

struct Window {
    harness: Harness,
    st: StateId<List>,
}

impl Window {
    fn new(rows: Vec<Row>, centred: bool) -> Self {
        Self::with_view(rows, centred, false)
    }

    fn with_view(rows: Vec<Row>, centred: bool, flat: bool) -> Self {
        let mut made = None;
        let harness = Harness::with_root(Env::PANEL, Config::default(), |cx| {
            let themes = kui_theme_rubber::THEME.install(cx);
            let st = cx.insert_state(|c| List {
                rows: c.local(rows),
            });
            made = Some(st);
            themes.root(ListView { st, centred, flat })
        });
        let mut window = Self {
            harness,
            st: made.expect("the list"),
        };
        window
            .harness
            .core_mut()
            .phases_mut()
            .set_motion_mode(MotionMode::Off);
        window.harness.steps(2);
        window
    }

    fn phases(&self) -> &Phases {
        self.harness.core().phases()
    }

    /// The pop-up roots mounted.
    fn roots(&self) -> Vec<NodeId> {
        self.phases().nodes().roots().iter().skip(1).collect()
    }

    /// Each mounted pop-up's root by its row's id, read from its content's
    /// width. Every root is one row's, and no row has two.
    fn by_row(&self) -> HashMap<u32, NodeId> {
        let phases = self.phases();
        let mut found = HashMap::new();
        for root in self.roots() {
            let mut at = root;
            while let Some(first) = phases.nodes().children(at).expect("mounted").first() {
                at = first;
            }
            let [_, _, width, _] = phases.rect(at).expect("laid out");
            let id = (width - WIDTH).round();
            assert!(id >= 0.0, "a pop-up's content is the row's: {width}");
            let id = id as u32;
            assert!(found.insert(id, root).is_none(), "row {id} has two pop-ups");
        }
        found
    }

    fn rows(&mut self) -> Vec<Row> {
        let st = self.st;
        self.harness
            .edit(|lease| lease.state(st).expect("the list").rows.get(lease).clone())
    }

    fn write(&mut self, write: impl FnOnce(&mut Vec<Row>)) {
        let st = self.st;
        self.harness
            .edit(|lease| lease.update(st, |list, marks| list.rows.edit(marks, write)));
        self.harness.steps(1);
    }

    /// Open (or close) the row with id `id`.
    fn set(&mut self, id: u32, open: bool) {
        self.write(|rows| {
            let row = rows.iter_mut().find(|row| row.id == id).expect("the row");
            if open {
                row.state.open();
            } else {
                row.state.close();
            }
        });
    }
}

/// Two rows' lists from one call with no id are two pop-ups, one each,
/// kept apart by their rows' containers: open at one generation, one
/// closing while the other opens, and both again.
#[test]
fn a_call_with_no_id_declares_one_pop_up_a_row() {
    let mut w = Window::new(vec![Row::new(0), Row::new(1)], false);
    w.set(0, true);
    let first = w.by_row()[&0];
    w.write(|rows| {
        rows[0].state.close();
        rows[1].state.open();
    });
    let rows = w.rows();
    assert_eq!(
        (rows[0].state.generation(), rows[1].state.generation()),
        (1, 1)
    );
    assert_eq!(w.by_row().keys().copied().collect::<Vec<_>>(), [1]);
    assert_ne!(w.by_row()[&1], first, "the second row's own, fresh");
    w.write(|rows| {
        rows[0].state.open();
    });
    let both = w.by_row();
    assert_eq!(both.len(), 2, "one each: {both:?}");
    w.write(|rows| rows.swap(0, 1));
    assert_eq!(
        w.by_row(),
        both,
        "a row moved keeps its container and its pop-up"
    );
}

/// A 1k-row list, each row's list from one call with no id: rows 0, 500
/// and 999 open in turn, each its own; one closing or removed leaves the
/// others as they were.
#[test]
fn a_thousand_rows_open_their_lists_apart() {
    let mut w = Window::new((0..1000).map(Row::new).collect(), true);
    assert!(w.roots().is_empty());
    w.set(0, true);
    let first = w.by_row();
    assert_eq!(first.len(), 1);
    w.set(500, true);
    w.set(999, true);
    let open = w.by_row();
    assert_eq!(open.len(), 3, "{open:?}");
    assert_eq!(open[&0], first[&0], "row 0's stays as the others open");
    w.set(500, false);
    let left = w.by_row();
    assert_eq!(left.len(), 2);
    assert_eq!((left[&0], left[&999]), (open[&0], open[&999]));
    w.write(|rows| {
        rows.retain(|row| row.id != 999);
    });
    let left = w.by_row();
    assert_eq!(left.len(), 1);
    assert_eq!(left[&0], open[&0]);
    w.write(|rows| {
        for row in rows.iter_mut().filter(|row| row.id % 100 == 1) {
            row.state.open();
        }
    });
    assert_eq!(w.by_row().len(), 11, "ten more, each its own");
}

/// One call reached for two open rows in one container, with no id: one
/// key twice, which stops a debug build at the second declaration.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "declared twice in one container")]
fn a_call_reached_twice_in_one_container_stops_a_debug_build() {
    let mut rows = vec![Row::new(0), Row::new(1)];
    for row in &mut rows {
        row.state.open();
    }
    Window::with_view(rows, true, true);
}

/// A pop-up's identity in the model: an id and a generation, or the
/// container it is declared in (a number the model gives each new one)
/// and a generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Ident {
    Id(u32, u32),
    In(u64, u32),
}

/// xorshift64*: the ops' randomness, by seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// What the model expects of the core: each row's container, numbered
/// anew when it remounts or the declaration moves in or out of the inner
/// container, and the pop-ups of the last check.
#[derive(Default)]
struct Model {
    containers: HashMap<u32, u64>,
    next: u64,
    last: HashMap<u32, (Ident, NodeId)>,
    /// Checks reached: pop-ups kept with their identity, kept while a
    /// keyed one's declaration moved, and fresh where a bare one's did.
    kept: u32,
    kept_moved: u32,
    fresh_moved: u32,
}

impl Model {
    fn new_container(&mut self, id: u32) {
        self.next += 1;
        self.containers.insert(id, self.next);
    }

    fn ident(&self, row: &Row) -> Ident {
        if row.keyed {
            Ident::Id(row.id, row.state.generation())
        } else {
            Ident::In(self.containers[&row.id], row.state.generation())
        }
    }

    /// The mounted pop-ups are the open rows', one each; one whose
    /// identity held kept its root, one whose identity changed is fresh.
    fn check(&mut self, w: &Window, rows: &[Row], moved: &HashSet<u32>) {
        let by_row = w.by_row();
        let open: HashSet<u32> = rows
            .iter()
            .filter(|row| row.state.is_open())
            .map(|row| row.id)
            .collect();
        assert_eq!(by_row.keys().copied().collect::<HashSet<_>>(), open);
        let mut now = HashMap::new();
        for row in rows.iter().filter(|row| row.state.is_open()) {
            let ident = self.ident(row);
            let root = by_row[&row.id];
            if let Some(&(was, old)) = self.last.get(&row.id) {
                if was == ident {
                    assert_eq!(root, old, "row {}'s pop-up kept: {ident:?}", row.id);
                    self.kept += 1;
                    self.kept_moved += u32::from(moved.contains(&row.id));
                } else {
                    assert_ne!(
                        root, old,
                        "row {}'s pop-up fresh: {was:?} -> {ident:?}",
                        row.id
                    );
                    self.fresh_moved += u32::from(moved.contains(&row.id) && !row.keyed);
                }
            }
            now.insert(row.id, (ident, root));
        }
        self.last = now;
    }
}

/// One random edit of the rows; the rows whose declaration it moves to
/// another container.
fn op(
    rng: &mut Rng,
    model: &mut Model,
    rows: &mut Vec<Row>,
    ids: &mut u32,
    log: &mut Vec<String>,
) -> HashSet<u32> {
    let mut moved = HashSet::new();
    let open = rows.iter().filter(|row| row.state.is_open()).count();
    let at = rng.below(rows.len().max(1));
    match rng.below(9) {
        0 if open < 6 && !rows.is_empty() => {
            log.push(format!("toggle {}", rows[at].id));
            rows[at].state.toggle();
        }
        1 if !rows.is_empty() && rows[at].state.is_open() => {
            log.push(format!("reopen {}", rows[at].id));
            rows[at].state.close();
            rows[at].state.open();
        }
        2 if rows.len() > 1 => {
            log.push(format!("remove {}", rows[at].id));
            rows.remove(at);
        }
        3 if rows.len() < 10 => {
            let mut row = Row::new(*ids);
            *ids += 1;
            row.keyed = rng.chance(50);
            row.inner = rng.chance(30);
            if open < 6 && rng.chance(50) {
                row.state.open();
            }
            log.push(format!("insert {row:?} at {at}"));
            model.new_container(row.id);
            rows.insert(at.min(rows.len()), row);
        }
        4 if rows.len() > 1 => {
            let other = rng.below(rows.len());
            log.push(format!("swap {} {}", rows[at].id, rows[other].id));
            rows.swap(at, other);
        }
        5 if !rows.is_empty() => {
            log.push(format!("inner {}", rows[at].id));
            rows[at].inner = !rows[at].inner;
            model.new_container(rows[at].id);
            moved.insert(rows[at].id);
        }
        6 if !rows.is_empty() => {
            log.push(format!("rebox {}", rows[at].id));
            rows[at].boxed += 1;
            model.new_container(rows[at].id);
            moved.insert(rows[at].id);
        }
        7 if !rows.is_empty() => {
            log.push(format!("keyed {}", rows[at].id));
            rows[at].keyed = !rows[at].keyed;
        }
        _ => log.push("rebuild".into()),
    }
    moved
}

/// One seed: six rows, then 40 steps of one edit each, each checked.
fn run(seed: u64, log: &mut Vec<String>) -> (u32, u32, u32) {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut model = Model::default();
    let mut rows: Vec<Row> = (0..6).map(Row::new).collect();
    for row in &mut rows {
        row.keyed = rng.chance(50);
        row.inner = rng.chance(30);
        model.new_container(row.id);
    }
    let mut ids = 6;
    let mut w = Window::new(rows.clone(), false);
    for step in 0..40 {
        let moved = op(&mut rng, &mut model, &mut rows, &mut ids, log);
        log.push(format!("step {step}"));
        let next = rows.clone();
        w.write(|rows| *rows = next);
        // Two more frames: a pop-up dismissed behind the model's back has
        // closed its row's state by now.
        w.harness.steps(2);
        assert_eq!(w.rows(), rows, "the app's rows are the model's");
        model.check(&w, &rows, &moved);
    }
    (model.kept, model.kept_moved, model.fresh_moved)
}

/// The model over random edits (open, close, reopen, insert, remove,
/// reorder, a declaration moved in or out of an inner container or its
/// container remounted, an id given or taken): after each, the mounted
/// pop-ups are the open rows', one each; a bare one keeps its root while
/// its container and generation hold, a keyed one while its id and
/// generation hold, wherever it is declared. The runs together must keep
/// a keyed pop-up across a move and mount a bare one fresh after one.
#[test]
fn the_rows_pop_ups_follow_their_keys_over_random_edits() {
    let (mut kept, mut kept_moved, mut fresh_moved) = (0, 0, 0);
    for seed in 0..24 {
        let mut log = Vec::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(seed, &mut log)));
        match result {
            Ok((k, km, fm)) => {
                kept += k;
                kept_moved += km;
                fresh_moved += fm;
            }
            Err(cause) => {
                eprintln!("seed {seed}:\n{}", log.join("\n"));
                std::panic::resume_unwind(cause);
            }
        }
    }
    eprintln!("kept {kept}, kept while moved {kept_moved}, fresh after a move {fresh_moved}");
    assert!(kept > 100 && kept_moved > 0 && fresh_moved > 0);
}
